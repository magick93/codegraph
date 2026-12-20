use std::collections::{HashMap, HashSet};

use codegraph_config::{IfmlComponentMapping, IfmlComponentMappings, SemanticRole};
use codegraph_core::types::PropertyNode;
use phero_ifml::{
    BinOp, ChartKind, ChartSpec, ColumnDef, ComponentSpec, Expression, FormSpec, TableSpec, UnaryOp,
};

use crate::forms::{ZodCheck, ZodField, ZodKind, ZodObject, ts_string_literal};
use crate::ifml::api_paths::ResolvedApi;
use crate::ifml::context::{IfmlAction, IfmlComponent, IfmlEvent, IfmlViewContainer};
use crate::ifml::control_core;
use crate::project_config::DtoKeyCasing;

use super::context::{
    RenderButton, RenderChart, RenderColumn, RenderContainer, RenderEvent, RenderForm,
    RenderFormTanstack, RenderImport, RenderInputField, RenderModal, RenderNavItem, RenderShellNav,
    RenderSubmit, RenderTable, RenderTanstackField, RenderTanstackImport, TableLayout,
};
use super::roles::{event_role, input_field_role, is_form_component};
use crate::ifml::zod_glue::lower_field_checks;

/// Build the submit wiring for a form component: POST for create views, PUT
/// for edit views (view carries an id param); success navigates per the
/// view's save event.
pub(super) fn build_submit(
    c: &IfmlComponent,
    api: Option<&ResolvedApi>,
    id_param: Option<&str>,
    events: &[RenderEvent],
) -> Option<RenderSubmit> {
    if !is_form_component(c) {
        return None;
    }
    let handler_name = format!("submit_{}", sanitize_ident(&c.name));
    let navigate_url = events
        .iter()
        .find(|e| {
            e.action_kind == "navigate" && (e.event_type == "save" || e.event_type == "submit")
        })
        .map(|e| e.url_expr.clone());
    // A declared form with no schema-backed API still gets a submit control:
    // a validation-only submit is a legitimate contract (P2), and the POM
    // targets `{component}-submit` for every form.
    let Some(api) = api else {
        return Some(RenderSubmit {
            handler_name,
            url_expr: String::new(),
            method: "POST".to_string(),
            create_url_expr: None,
            edit_param: None,
            remote_command: None,
            navigate_url,
            client_validate: form_has_messages(c),
            validation_only: true,
            if_match: None,
            child_add: None,
            refresh_js: String::new(),
        });
    };
    let (url_expr, method, create_url_expr, edit_param) = match id_param {
        Some(param) if api.has_update => (
            format!("`{}/${{viewParams.{param}}}`", api.base_path),
            "PUT".to_string(),
            Some(format!("\"{}\"", api.base_path)),
            Some(param.to_string()),
        ),
        _ => (
            format!("\"{}\"", api.base_path),
            "POST".to_string(),
            None,
            None,
        ),
    };
    // Issue #1091: an edit of a versioned entity sends the loaded row's
    // lock_version back as If-Match (the form state is the loaded row).
    let if_match = (edit_param.is_some() && api.optimistic_lock).then(|| {
        let state = format!("{}_form_state", sanitize_ident(&c.name));
        format!("({state}.lockVersion ?? {state}.lock_version ?? null) as number | null")
    });
    Some(RenderSubmit {
        handler_name,
        url_expr,
        method,
        create_url_expr,
        edit_param,
        remote_command: None,
        navigate_url,
        client_validate: form_has_messages(c),
        validation_only: false,
        if_match,
        child_add: None,
        refresh_js: String::new(),
    })
}

/// True when any typed form field pairs a validation with a message —
/// the signal for the submit handler's client-side message check.
fn form_has_messages(c: &IfmlComponent) -> bool {
    matches!(&c.spec, Some(ComponentSpec::Form(spec)) if spec.fields.iter().any(|f| {
        !f.validations.is_empty() && !f.messages.is_empty()
    }))
}

pub(super) fn render_event(evt: &IfmlEvent, modal_targets: &HashSet<String>) -> RenderEvent {
    let (action_kind, target, binding) = match &evt.action {
        IfmlAction::Navigate { target, binding } => ("navigate", target.clone(), binding),
        IfmlAction::Refresh { target, binding } => ("refresh", target.clone(), binding),
        IfmlAction::Action(name) => ("action", name.clone(), &HashMap::new()),
        IfmlAction::Stay => ("stay", String::new(), &HashMap::new()),
    };
    let url_expr = if action_kind == "navigate" {
        let expr = nav_url_expr(&target, binding);
        if modal_targets.contains(&target) {
            with_dialog_param(&expr)
        } else {
            expr
        }
    } else {
        String::new()
    };
    RenderEvent {
        handler_name: sanitize_ident(&evt.name),
        event_type: evt.event_type.clone(),
        action_kind: action_kind.to_string(),
        target,
        url_expr,
        requires: evt.requires.clone(),
        role: event_role(&evt.event_type),
    }
}

/// Append the `dialog=open` query param marking navigation into a modal
/// view: template-literal URLs get `&dialog=open`, plain literals get
/// `?dialog=open`.
fn with_dialog_param(url_expr: &str) -> String {
    if let Some(inner) = url_expr.strip_prefix('`').and_then(|s| s.strip_suffix('`')) {
        format!("`{inner}&dialog=open`")
    } else if let Some(inner) = url_expr.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        format!("\"{inner}?dialog=open\"")
    } else {
        url_expr.to_string()
    }
}

/// Whether a `modal: true` view renders a modal wrapper: a mapped
/// `modal-view` component when one resolves, else the built-in div fallback
/// whenever a non-empty mapping pack is present. Without mappings the view
/// renders as a plain page (byte-identical output).
pub(crate) fn modal_wrapper_active(
    is_modal: bool,
    _view: &str,
    mappings: Option<&IfmlComponentMappings>,
) -> bool {
    is_modal && mappings.is_some_and(|m| !m.components.is_empty())
}

/// The modal wrapper's `data-testid`: the resolved modal-view mapping's
/// `testids.root`, else `{view}-modal`.
pub(crate) fn modal_wrapper_testid(view: &str, mappings: Option<&IfmlComponentMappings>) -> String {
    mappings
        .and_then(|m| m.resolve_by_role(view, SemanticRole::ModalView))
        .and_then(|m| m.testid("root").map(str::to_string))
        .unwrap_or_else(|| format!("{}-modal", view.to_lowercase()))
}

/// Modal wrapper context for a view container; `None` renders the plain page.
pub(super) fn modal_context(
    vc: &IfmlViewContainer,
    mappings: Option<&IfmlComponentMappings>,
) -> Option<RenderModal> {
    if !modal_wrapper_active(vc.is_modal, &vc.name, mappings) {
        return None;
    }
    let view_lower = vc.name.to_lowercase();
    let close_testid = format!("{view_lower}-modal-close");
    let mapping = mappings.and_then(|m| m.resolve_by_role(&vc.name, SemanticRole::ModalView));
    let (open_line, close_line, import) = match mapping {
        Some(m) => {
            let export = m.export_name();
            let testid = modal_wrapper_testid(&vc.name, mappings);
            (
                format!("<{export} bind:open={{dialog_open}} testid=\"{testid}\">"),
                format!("</{export}>"),
                Some(RenderImport {
                    export_name: export.to_string(),
                    import_path: m.path.clone(),
                }),
            )
        }
        None => (
            format!("<div class=\"modal\" role=\"dialog\" data-testid=\"{view_lower}-modal\">"),
            "</div>".to_string(),
            None,
        ),
    };
    Some(RenderModal {
        open_line,
        close_line,
        close_testid,
        import,
    })
}

/// Whether an xor view container renders a presentation-container wrapper:
/// a mapped `presentation-container` component when one resolves, else the
/// built-in section fallback whenever a non-empty mapping pack is present.
/// Without mappings the view renders as a plain page (byte-identical output).
pub(crate) fn container_wrapper_active(
    is_xor: bool,
    mappings: Option<&IfmlComponentMappings>,
) -> bool {
    is_xor && mappings.is_some_and(|m| !m.components.is_empty())
}

/// Resolve the presentation-container mapping for an xor view container:
/// name tier first (the container name), then the role tier.
fn resolve_container_mapping<'m>(
    vc: &IfmlViewContainer,
    mappings: Option<&'m IfmlComponentMappings>,
) -> Option<&'m IfmlComponentMapping> {
    mappings.and_then(|m| {
        m.resolve_slot(
            &vc.name,
            &vc.name,
            "",
            "",
            Some(SemanticRole::PresentationContainer),
        )
    })
}

/// The mapped container wrapper's `data-testid`: the resolved mapping's
/// `testids.root`, else `{view}-container`. `None` when the view is not xor
/// or no `presentation-container` mapping resolves (the e2e assertion gate).
pub(crate) fn mapped_container_testid(
    vc_name: &str,
    is_xor: bool,
    mappings: Option<&IfmlComponentMappings>,
) -> Option<String> {
    if !is_xor {
        return None;
    }
    let fallback = format!("{}-container", vc_name.to_lowercase());
    mappings
        .and_then(|m| {
            m.resolve_slot(
                vc_name,
                vc_name,
                "",
                "",
                Some(SemanticRole::PresentationContainer),
            )
        })
        .map(|m| m.testid("root").map(str::to_string).unwrap_or(fallback))
}

/// Presentation-container wrapper context for an xor view container; `None`
/// renders the plain page. Also active (without a label heading) when the
/// view nests xor containers that share the one wrapper.
pub(super) fn container_context(
    vc: &IfmlViewContainer,
    mappings: Option<&IfmlComponentMappings>,
) -> Option<RenderContainer> {
    let has_xor_children = vc.containers.iter().any(|c| c.is_xor);
    if !container_wrapper_active(vc.is_xor || has_xor_children, mappings) {
        return None;
    }
    let view_lower = vc.name.to_lowercase();
    let section_testid = format!("{view_lower}-container");
    let label_heading = vc.is_xor.then(|| {
        let label = vc.label.clone().unwrap_or_else(|| vc.name.clone());
        format!("<h2 class=\"container-label\" data-testid=\"{section_testid}-label\">{label}</h2>")
    });
    match resolve_container_mapping(vc, mappings) {
        Some(m) => {
            let export = m.export_name();
            let testid = m
                .testid("root")
                .map(str::to_string)
                .unwrap_or_else(|| section_testid.clone());
            Some(RenderContainer {
                open_line: format!("<{export} testid=\"{testid}\">"),
                close_line: format!("</{export}>"),
                testid,
                import: Some(RenderImport {
                    export_name: export.to_string(),
                    import_path: m.path.clone(),
                }),
                label_heading,
            })
        }
        None => Some(RenderContainer {
            open_line: format!("<section data-testid=\"{section_testid}\">"),
            close_line: "</section>".to_string(),
            testid: section_testid,
            import: None,
            label_heading,
        }),
    }
}

/// Root identifier of a binding value expression (`row` in `row.id`);
/// `None` for literals and empty expressions.
fn binding_root_ident(expr: &str) -> Option<&str> {
    let root: String = expr
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if root.is_empty() || root.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        None
    } else {
        Some(&expr[..root.len()])
    }
}

/// Whether a binding value expression is rooted in an event parameter —
/// such identifiers are out of scope in the landmark layout, so the nav
/// link must drop the pair instead of rendering a dead reference.
fn references_event_param(expr: &str, params: &[String]) -> bool {
    binding_root_ident(expr).is_some_and(|root| params.iter().any(|p| p == root))
}

/// Shell nav context for the landmark layout: resolves the `shell` mapping
/// against the landmark views and builds nav items from their navigate
/// events (same URL resolution as the page goto handlers, minus bindings
/// rooted in event params). `None` when no landmark views exist or no
/// `shell` mapping resolves — no layout is emitted then.
pub(crate) fn shell_nav(
    vcs: &[IfmlViewContainer],
    mappings: Option<&IfmlComponentMappings>,
) -> Option<RenderShellNav> {
    let labels: HashMap<&str, &str> = vcs
        .iter()
        .map(|vc| (vc.name.as_str(), vc.label.as_deref().unwrap_or(&vc.name)))
        .collect();
    let landmarks = vcs.iter().filter(|vc| vc.is_landmark && !vc.is_modal);
    let mapping = mappings.and_then(|m| {
        landmarks
            .clone()
            .find_map(|vc| m.resolve_by_role(&vc.name, SemanticRole::Shell))
    })?;
    let mut items: Vec<RenderNavItem> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for vc in landmarks {
        for evt in vc
            .events
            .iter()
            .chain(vc.components.iter().flat_map(|c| c.events.iter()))
        {
            if let IfmlAction::Navigate { target, binding } = &evt.action {
                let scoped: HashMap<String, String> = binding
                    .iter()
                    .filter(|(_, expr)| !references_event_param(expr, &evt.params))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                let url_expr = nav_url_expr(target, &scoped);
                let label = labels.get(target.as_str()).copied().unwrap_or(target);
                if seen.insert((label.to_string(), url_expr.clone())) {
                    items.push(RenderNavItem {
                        label: label.to_string(),
                        href_attr: format!("href={{{url_expr}}}"),
                    });
                }
            }
        }
    }
    Some(RenderShellNav {
        import: RenderImport {
            export_name: mapping.export_name().to_string(),
            import_path: mapping.path.clone(),
        },
        testid: mapping.testid("root").map(str::to_string),
        items,
    })
}

/// Mapped action-control buttons for a component's fallback markup: the
/// form's save/submit button plus cancel/back/click buttons. A `None`
/// mapping keeps the hardcoded fallback markup (byte-identical output).
pub(super) fn button_context(
    c: &IfmlComponent,
    mapping: Option<&IfmlComponentMapping>,
    submit: Option<&RenderSubmit>,
    events: &[RenderEvent],
) -> (Option<RenderButton>, Vec<RenderButton>) {
    let Some(m) = mapping else {
        return (None, Vec::new());
    };
    let export = m.export_name().to_string();
    let import_path = m.path.clone();
    let testid_prop = |fallback: String| {
        let testid = m.testid("root").map(str::to_string).unwrap_or(fallback);
        format!("testid=\"{testid}\"")
    };
    let onclick_prop = |handler: &str| format!("onclick={{{handler}}}");
    let submit_button = RenderButton {
        import_name: export.clone(),
        import_path: import_path.clone(),
        label: primary_button_label(events),
        onclick_prop: submit.map(|s| onclick_prop(&s.handler_name)),
        disabled_prop: submit
            .is_some()
            .then(|| "disabled={submitting}".to_string()),
        testid_prop: testid_prop(format!("{}-submit", c.name)),
        event_requires: primary_event_requires(events),
        gate_open: String::new(),
        gate_close: String::new(),
    };
    let buttons = events
        .iter()
        .filter(|e| {
            e.action_kind == "navigate"
                && matches!(e.event_type.as_str(), "cancel" | "back" | "click")
        })
        .map(|e| {
            // Secondary buttons must not share the submit button's root
            // testid (duplicate selectors); prefer a per-event mapping key,
            // else the component-scoped slot name the fallback markup uses.
            let testid = m
                .testid(&e.event_type)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{}-{}", c.name, e.event_type));
            RenderButton {
                import_name: export.clone(),
                import_path: import_path.clone(),
                label: humanize_event_label(&e.event_type),
                onclick_prop: Some(onclick_prop(&e.handler_name)),
                disabled_prop: None,
                testid_prop: format!("testid=\"{testid}\""),
                event_requires: e.requires.clone(),
                gate_open: String::new(),
                gate_close: String::new(),
            }
        })
        .collect();
    (Some(submit_button), buttons)
}

/// Capability requirements of the save/submit event driving the primary
/// form button; empty when unguarded.
pub(super) fn primary_event_requires(events: &[RenderEvent]) -> Vec<String> {
    events
        .iter()
        .find(|e| e.event_type == "save" || e.event_type == "submit")
        .map(|e| e.requires.clone())
        .unwrap_or_default()
}

/// Label for the primary form button: the save/submit event's humanized
/// action, else "Submit".
fn primary_button_label(events: &[RenderEvent]) -> String {
    events
        .iter()
        .find(|e| e.event_type == "save" || e.event_type == "submit")
        .map(|e| humanize_event_label(&e.event_type))
        .unwrap_or_else(|| "Submit".to_string())
}

pub(super) fn humanize_event_label(event_type: &str) -> String {
    let mut chars = event_type.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

/// Build a JS template-literal URL for a navigation target: the target view's
/// generated route (`/{name-lowercase}`) plus query params from the binding
/// map (`?key=${expr}`). Binding expressions are emitted verbatim from the
/// model; keys are sorted for deterministic output.
pub(super) fn nav_url_expr(target: &str, binding: &HashMap<String, String>) -> String {
    let path = format!("/{}", target.to_lowercase());
    if binding.is_empty() {
        return format!("\"{path}\"");
    }
    let mut pairs: Vec<(&String, &String)> = binding.iter().collect();
    pairs.sort();
    // `params.<x>` in a DSL binding names the VIEW's param block — rendered
    // verbatim it would resolve to SvelteKit ROUTE params (always empty for
    // query-param views), landing every navigation on `?id=undefined`
    // (issue #572 journey-arrival failure). Page context exposes the view
    // params as `viewParams`; the landmark layout drops such pairs before
    // this point (they are out of scope there).
    let query: Vec<String> = pairs
        .iter()
        .map(|(k, v)| {
            let lowered = if binding_root_ident(v) == Some("params") {
                format!("viewParams.{}", &v["params.".len()..])
            } else {
                v.to_string()
            };
            format!("{k}=${{{lowered}}}")
        })
        .collect();
    format!("`{path}?{}`", query.join("&"))
}

/// Pascal-cased component name for remote-function export names
/// (`grid` → `getGrid`, `home_grid` → `getHomeGrid`).
pub(super) fn remote_pascal(name: &str) -> String {
    codegraph_naming::to_pascal_case(name)
}

/// camel-cased op name for remote-function export names
/// (`request_filing` → `requestFiling`).
pub(super) fn remote_camel(op_snake: &str) -> String {
    let pascal = codegraph_naming::to_pascal_case(op_snake);
    let mut chars = pascal.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().collect::<String>() + chars.as_str(),
        None => pascal,
    }
}

pub(super) fn sanitize_ident(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' })
        .collect();
    if cleaned.is_empty() {
        "component".to_string()
    } else if cleaned.chars().next().is_some_and(|ch| ch.is_ascii_digit()) {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

pub(super) fn render_table(spec: &TableSpec) -> RenderTable {
    RenderTable {
        pagination: spec.pagination,
        role: if spec.pagination {
            Some(SemanticRole::Pagination)
        } else {
            None
        },
        columns: spec.columns.iter().map(render_column).collect(),
        layout: TableLayout::Table,
    }
}

fn render_column(col: &ColumnDef) -> RenderColumn {
    match col {
        ColumnDef::Field { label, field } => RenderColumn {
            label: label.clone(),
            kind: "field".to_string(),
            binding: field.property.clone(),
            lookup: String::new(),
            expr: String::new(),
            ux: None,
        },
        ColumnDef::Lookup {
            label,
            field,
            lookup,
        } => RenderColumn {
            label: label.clone(),
            kind: "lookup".to_string(),
            binding: field.property.clone(),
            lookup: lookup.clone(),
            expr: String::new(),
            ux: None,
        },
        ColumnDef::Expression { label, expr } => RenderColumn {
            label: label.clone(),
            kind: "expr".to_string(),
            binding: render_expression(expr),
            lookup: String::new(),
            expr: render_expression(expr),
            ux: None,
        },
    }
}

pub(super) fn render_form(spec: &FormSpec) -> RenderForm {
    RenderForm {
        fields: spec
            .fields
            .iter()
            .map(|field| {
                let html = control_core::html_input_for_dsl(&field.input);
                let validations: Vec<String> =
                    field.validations.iter().map(render_expression).collect();
                let message = if validations.is_empty() {
                    None
                } else {
                    field.messages.first().cloned()
                };
                let is_file = html.input_type == "file";
                RenderInputField {
                    name: field.name.clone(),
                    input_role: input_field_role(&html.input_type),
                    input_type: html.input_type,
                    is_textarea: html.is_textarea,
                    is_select: html.is_select,
                    is_radio: html.is_radio,
                    required: field.required,
                    values: field.values.clone(),
                    // Escaped for the double-quoted HTML attribute (model
                    // expressions carry quotes; issue #468 W1b).
                    data_validate: validations.join(" && ").replace('"', "&quot;"),
                    message,
                    is_file,
                    // Filled by the page context when the field resolves to
                    // a media route (the wiring needs the entity id param).
                    file_markup: String::new(),
                    // Filled by the page context from the bound entity's
                    // properties (issue #1048).
                    placeholder_ts: String::new(),
                }
            })
            .collect(),
    }
}

/// The TS-literal placeholder of a text-like input (issue #1048): the bound
/// property's first scalar `.mox` `example` (`crate::examples`). Empty for
/// selection, checkbox, temporal and file inputs, and without an example.
pub(super) fn input_placeholder_ts(
    input_type: &str,
    is_choice: bool,
    prop: Option<&codegraph_core::types::PropertyNode>,
) -> String {
    const TEXT_LIKE: &[&str] = &[
        "text", "email", "url", "tel", "number", "search", "textarea",
    ];
    if is_choice || !TEXT_LIKE.contains(&input_type) {
        return String::new();
    }
    prop.filter(|p| !p.is_array)
        .and_then(|p| crate::examples::placeholder_text(&p.examples))
        .map(|text| ts_string_literal(&text))
        .unwrap_or_default()
}

/// The zod kind for a DSL form field: the control kind mapped onto the
/// shared zod IR. Closed dropdown/radio value sets lower to `z.enum`.
/// `datetime-local` values (`2020-01-01T10:00`) are not full ISO
/// datetimes — `z.iso.datetime()` would reject the picker's local form —
/// so they validate as strings and the payload layer keeps the ISO
/// coercion (the hand-rolled path's semantics).
fn tanstack_zod_kind(field: &phero_ifml::FieldDef) -> ZodKind {
    let html = control_core::html_input_for_dsl(&field.input);
    if !field.values.is_empty() && (html.is_select || html.is_radio) {
        return ZodKind::Enum(field.values.clone());
    }
    match html.input_type.as_str() {
        "email" => ZodKind::Email,
        "number" => ZodKind::Number,
        "date" => ZodKind::Date,
        "checkbox" => ZodKind::Boolean,
        _ => ZodKind::String,
    }
}

/// The field-component export a control kind renders through (the
/// `$lib/forms/fields/*` scaffold's exports).
fn tanstack_component(html: &control_core::HtmlInput) -> &'static str {
    if html.is_select {
        "SelectField"
    } else if html.is_radio {
        "RadioField"
    } else if html.is_textarea {
        "TextAreaField"
    } else if html.input_type == "checkbox" {
        "CheckboxField"
    } else if html.input_type == "datetime-local" {
        "DatetimeField"
    } else if html.input_type == "email" {
        "EmailField"
    } else if html.input_type == "number" {
        "NumberField"
    } else {
        "TextField"
    }
}

/// Build the TanStack form context for a typed, unmapped form (issue
/// #580). `props` carries the bound entity's schema properties keyed by
/// field name (schema wins for required/bounds when resolvable; DSL
/// `required:` otherwise) — empty when the entity is not schema-backed.
/// `workflow_status` (the workflow-managed field, when any) is excluded
/// from schema, defaults, payload, and slots: the create/update DTOs
/// reject it (`deny_unknown_fields`, #539).
#[allow(clippy::too_many_arguments)]
pub(super) fn render_form_tanstack(
    component_name: &str,
    form_state_var: &str,
    spec: &FormSpec,
    props: &HashMap<String, PropertyNode>,
    workflow_status: Option<&str>,
    casing: DtoKeyCasing,
    mappings: Option<&IfmlComponentMappings>,
    view: &str,
) -> RenderFormTanstack {
    // The field-component variant (issue #582 deferral): a `field`-role
    // mapping carrying `field_props` wiring replaces the built-in
    // text-field slots. Resolved ONCE per form — every text slot shares
    // the role. A mapping without wiring is skipped (never an un-wired
    // slot).
    let field_mapping = mappings
        .and_then(|m| m.resolve_slot(view, component_name, "form", "", Some(SemanticRole::Field)));
    let field_wiring = field_mapping.and_then(|m| {
        let wiring = m.field_props.as_ref()?;
        Some((wiring, m.export_name().to_string(), m.path.clone()))
    });
    // The selection-field variant (issue #574 ledger): the `selection
    // -field`-role mapping's wiring replaces the built-in SELECT slots —
    // the generator owns name/testid/required/options around the declared
    // value/onchange wiring (options come from the field's closed value
    // set). The pack's entry points at the generator-emitted NativeSelect
    // wrapper (`select-variant.svelte`): a REAL shadcn Select is not
    // slot-compatible (snippet-rendered items) AND would break the POM's
    // `selectOption` fill — the wrapper renders a native `<select>`, so
    // the fill contract holds verbatim. A mapping without wiring is
    // skipped; radio/checkbox slots keep their built-ins.
    let select_wiring = mappings.and_then(|m| {
        let mapping = m.resolve_by_role(view, SemanticRole::SelectionField)?;
        let wiring = mapping.field_props.as_ref()?;
        Some((
            wiring,
            mapping.export_name().to_string(),
            mapping.path.clone(),
        ))
    });
    // File fields (issue #633) are NOT form-plane fields: the TanStack
    // AppField slots own value bindings and a File value would be
    // JSON-stringified into the submit payload. They render through the
    // wired file slot (`file_markup`) instead, so the value-bound slots
    // skip them entirely.
    let (file_fields, fields): (Vec<&phero_ifml::FieldDef>, Vec<&phero_ifml::FieldDef>) = spec
        .fields
        .iter()
        .filter(|f| Some(f.name.as_str()) != workflow_status)
        .partition(|f| control_core::html_input_for_dsl(&f.input).input_type == "file");

    let mut schema_fields = Vec::new();
    let mut slots = Vec::new();
    let mut mapped_import: Option<RenderTanstackImport> = None;
    let mut mapped_select_import: Option<RenderTanstackImport> = None;
    let mut default_lines = Vec::new();
    let mut payload_lines = Vec::new();

    for field in &fields {
        let kind = tanstack_zod_kind(field);
        let prop_required = props
            .get(&field.name)
            .map(|p| p.is_required)
            .unwrap_or(field.required);
        let mut checks = lower_field_checks(&kind, &field.validations, &field.messages);
        // #261 array bounds ride the schema property when the field is a
        // junction/array (typed DSL inputs are scalar today, so the path
        // is latent).
        if let ZodKind::Array(_) = kind
            && let Some(prop) = props.get(&field.name)
        {
            if let Some(min) = prop.min_items {
                checks.push(ZodCheck::MinItems {
                    value: min as usize,
                    message: None,
                });
            }
            if let Some(max) = prop.max_items {
                checks.push(ZodCheck::MaxItems {
                    value: max as usize,
                    message: None,
                });
            }
        }
        schema_fields.push(ZodField {
            name: field.name.clone(),
            kind: kind.clone(),
            required: prop_required,
            checks,
        });

        let html = control_core::html_input_for_dsl(&field.input);
        let component = tanstack_component(&html);
        let testid = format!("{}-{}", sanitize_ident(component_name), field.name);
        let placeholder = input_placeholder_ts(
            if html.is_textarea {
                "textarea"
            } else {
                &html.input_type
            },
            html.is_select || html.is_radio,
            props.get(&field.name),
        );
        let invocation = if component == "TextField"
            && let Some((wiring, export, path)) = &field_wiring
        {
            let mut invocation = format!(
                "<{export} name={} data-testid={}",
                ts_string_literal(&field.name),
                ts_string_literal(&testid)
            );
            if html.input_type != "text" {
                invocation.push_str(&format!(" type={}", ts_string_literal(&html.input_type)));
            }
            if prop_required {
                invocation.push_str(" required");
            }
            if !placeholder.is_empty() {
                invocation.push_str(&format!(" placeholder={{{placeholder}}}"));
            }
            for (k, v) in wiring.iter() {
                invocation.push_str(&format!(" {k}={{{v}}}"));
            }
            invocation.push_str(" />");
            mapped_import = Some(RenderTanstackImport {
                export: export.clone(),
                path: path.clone(),
            });
            invocation
        } else if component == "SelectField"
            && html.is_select
            && let Some((wiring, export, path)) = &select_wiring
        {
            // The mapped select slot (issue #574 ledger): the generator
            // owns name/testid/required and the closed option set around
            // the declared value/onchange wiring — the POM's
            // selectOption/toHaveValue fill holds on the native select.
            let items: Vec<String> = field.values.iter().map(|v| ts_string_literal(v)).collect();
            let mut invocation = format!(
                "<{export} name={} data-testid={} options={{[{}]}}",
                ts_string_literal(&field.name),
                ts_string_literal(&testid),
                items.join(", ")
            );
            if prop_required {
                invocation.push_str(" required");
            }
            for (k, v) in wiring.iter() {
                invocation.push_str(&format!(" {k}={{{v}}}"));
            }
            invocation.push_str(" />");
            mapped_select_import = Some(RenderTanstackImport {
                export: export.clone(),
                path: path.clone(),
            });
            invocation
        } else {
            let mut invocation = format!(
                "<{component} name={} testid={}",
                ts_string_literal(&field.name),
                ts_string_literal(&testid)
            );
            if component == "TextField" && html.input_type != "text" {
                invocation.push_str(&format!(" type={}", ts_string_literal(&html.input_type)));
            }
            if prop_required {
                invocation.push_str(" required");
            }
            if !field.values.is_empty() && (html.is_select || html.is_radio) {
                let items: Vec<String> =
                    field.values.iter().map(|v| ts_string_literal(v)).collect();
                invocation.push_str(&format!(" values={{[{}]}}", items.join(", ")));
            }
            if let Some(message) = field.messages.first() {
                invocation.push_str(&format!(" message={}", ts_string_literal(message)));
            }
            invocation.push_str(&format!(" serverMessage={{fieldErrors.{}}}", field.name));
            if !placeholder.is_empty() {
                invocation.push_str(&format!(" placeholder={{{placeholder}}}"));
            }
            invocation.push_str(" />");
            invocation
        };
        slots.push(RenderTanstackField {
            name: field.name.clone(),
            component: component.to_string(),
            invocation,
        });

        // Optional fields default to `undefined` — an optional email/enum
        // zod branch REJECTS `''`, so a `?? ''` default would leave the
        // form permanently invalid (`canSubmit` never true). `|| undefined`
        // also folds an empty-string load value to undefined for the
        // string family; `false`/`0` stay meaningful for bool/number.
        default_lines.push(match (&kind, prop_required) {
            (ZodKind::Boolean, true) => format!(
                "\t\t\t{0}: ({form_state_var}.{0} ?? false) as boolean,",
                field.name
            ),
            (ZodKind::Boolean, false) => format!(
                "\t\t\t{0}: ({form_state_var}.{0} ?? undefined) as boolean | undefined,",
                field.name
            ),
            (ZodKind::Number, true) => format!(
                "\t\t\t{0}: ({form_state_var}.{0} ?? undefined) as number | undefined,",
                field.name
            ),
            (ZodKind::Number, false) => format!(
                "\t\t\t{0}: ({form_state_var}.{0} ?? undefined) as number | undefined,",
                field.name
            ),
            (_, true) => format!(
                "\t\t\t{0}: ({form_state_var}.{0} ?? '') as string,",
                field.name
            ),
            (_, false) => format!(
                "\t\t\t{0}: (({form_state_var}.{0} || undefined)) as string | undefined,",
                field.name
            ),
        });

        // Payload lines keep the hand-rolled path's coercions (#539 wire
        // keys + temporal ISO conversion) but read the TanStack values.
        let wire = super::load::dto_wire_key(&field.name, casing);
        let is_temporal_input =
            matches!(html.input_type.as_str(), "datetime-local" | "date" | "time");
        let payload_expr = if html.input_type == "checkbox" {
            format!("value.{} === true", field.name)
        } else if is_temporal_input {
            format!(
                "value.{0} === '' || value.{0} === undefined ? null : new Date(String(value.{0})).toISOString()",
                field.name
            )
        } else {
            format!("value.{}", field.name)
        };
        payload_lines.push(format!("\t\t\tpayload.{wire} = {payload_expr};"));
    }

    let schema_name = format!("{}Schema", form_state_var.trim_end_matches("_form_state"));
    let schema_src = ZodObject {
        name: schema_name.clone(),
        fields: schema_fields,
    }
    .render_schema();
    let schema_src = schema_src
        .strip_prefix("export ")
        .unwrap_or(&schema_src)
        .replace("  ", "\t");

    let mut payload = String::new();
    if !payload_lines.is_empty() {
        payload.push_str("\t\t\tconst payload: Record<string, unknown> = {};\n");
        payload.push_str(&payload_lines.join("\n"));
    }

    RenderFormTanstack {
        schema_name,
        schema_src,
        defaults: default_lines.join("\n"),
        payload,
        fields: slots,
        file_fields: file_fields.iter().map(|f| f.name.clone()).collect(),
        file_markup: String::new(),
        mapped_import,
        mapped_select_import,
        submit_testid: String::new(),
    }
}

pub(super) fn render_chart(spec: &ChartSpec) -> RenderChart {
    RenderChart {
        kind: match spec.kind {
            ChartKind::Bar => "bar",
            ChartKind::Line => "line",
            ChartKind::Pie => "pie",
            ChartKind::Radar => "radar",
            ChartKind::Metric => "metric",
            ChartKind::Org => "org",
        }
        .to_string(),
        label_field: spec.label_field.clone(),
        value_fields: spec.value_fields.clone(),
    }
}

/// Render an IFML expression as a plain-text placeholder binding
/// (not evaluated — the generated markup keeps it verbatim).
pub(super) fn render_expression(expr: &Expression) -> String {
    match expr {
        Expression::Ident(name) => name.clone(),
        Expression::StringLit(value) => format!("\"{}\"", value.replace('"', "\\\"")),
        Expression::NumLit(value) => format!("{}", value.value()),
        Expression::BoolLit(value) => value.to_string(),
        Expression::FieldExpr { object, field } => {
            format!("{}.{}", render_expression(object), field)
        }
        Expression::BinOp { left, op, right } => format!(
            "{} {} {}",
            render_expression(left),
            bin_op_symbol(op),
            render_expression(right)
        ),
        Expression::UnaryOp { op, operand } => match op {
            UnaryOp::Not => format!("!{}", render_expression(operand)),
            UnaryOp::Neg => format!("-{}", render_expression(operand)),
        },
        Expression::Group(inner) => format!("({})", render_expression(inner)),
        Expression::Call { name, args } => {
            let rendered: Vec<String> = args.iter().map(render_expression).collect();
            format!("{name}({})", rendered.join(", "))
        }
    }
}

fn bin_op_symbol(op: &BinOp) -> &'static str {
    match op {
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::RegexMatch => "=~",
        BinOp::NegRegex => "!~",
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Mod => "%",
        BinOp::And => "&&",
        BinOp::Or => "||",
    }
}
