use std::collections::{HashMap, HashSet};

use codegraph_config::ux::{Align, Dimension, Display, ToneMap};
use codegraph_config::{DomainConfig, IfmlComponentMappings, SemanticRole};
use codegraph_core::traits::GraphQuerier;
use phero_ifml::ComponentSpec;
use serde::Serialize;

use crate::ProjectConfig;
use crate::ifml::api_paths::{ResolvedApi, id_param_from, resolve_entity_api};
use crate::ifml::context::{IfmlComponent, IfmlViewContainer};
use crate::project_config::DtoKeyCasing;

use super::load::form_payload_block;
use super::render::{
    build_submit, button_context, container_context, humanize_event_label, modal_context,
    primary_event_requires, remote_camel, remote_pascal, render_chart, render_event, render_form,
    render_table, sanitize_ident,
};
use super::roles::{
    component_role, is_collection, is_form_component, kind_of, mapped_fields, mapping_context,
    semantic_container_role, semantic_view_role,
};
use super::ux::{
    UxGeneration, apply_table_ux, page_ux_context, resolve_column_ux, timeline_from_plan,
    ux_props_for_entity,
};
use super::workflow::{component_workflow, js_quote, machine_surface_for, workflow_for_entity};

#[derive(Debug, Clone, Serialize)]
pub struct PageSvelteContext {
    pub api_version: String,
    pub(super) name: String,
    pub(super) label: String,
    pub(super) components: Vec<PageComponentContext>,
    /// Body render groups: the view's own components first, then one group
    /// per nested view container. Each xor group renders its container label
    /// heading before its content (only when the presentation wrapper is
    /// active — no-pack output stays byte-identical).
    pub(super) groups: Vec<RenderGroup>,
    pub(super) params: Vec<crate::ifml::context::ParameterDef>,
    pub(super) view_events: Vec<RenderEvent>,
    pub(super) imports: Vec<RenderImport>,
    pub(super) needs_goto: bool,
    pub(super) needs_on_mount: bool,
    /// Whether any component carries a transition handler (`invalidateAll`
    /// import).
    pub(super) needs_invalidate: bool,
    pub(super) has_submit: bool,
    /// Whether the page reaches the API at all (submit handler or workflow
    /// transition posts) — gates the PUBLIC_API_URL/auth-header block
    /// (issue #557).
    pub(super) has_api_surface: bool,
    /// Media file-field wiring (issue #633): the page-script blocks (state
    /// and upload handlers) and the `data.remote.ts` command exports the
    /// page imports. Empty without a wired file field — every other page is
    /// byte-identical.
    #[serde(default)]
    pub(super) file_scripts: String,
    #[serde(default)]
    pub(super) file_imports: Vec<String>,
    /// The media upload commands the page's file slots call (issue #633):
    /// the colocated `data.remote.ts` module emits one export per entry.
    #[serde(default)]
    pub(super) file_media: Vec<RenderFileMedia>,
    /// Remote-functions data plane (issue #557): when true the page's
    /// loads/posts call the view's server-executed `data.remote.ts` exports
    /// instead of client `fetch` — the API origin and its credentials never
    /// reach the browser. Flag off keeps the PUBLIC_API_URL/apiHeaders
    /// client plane byte-identical.
    pub(super) remote_api: bool,
    /// The auth-surface flag (`ifml_e2e_auth`, issue #463): when true the
    /// page body wraps in a `data-view="{kebab}"` root so the POM's
    /// denial-presentation assertion can scope its locators to THIS view —
    /// the denial target legitimately renders its own mapped root with the
    /// same testid, so an unscoped "not visible" can never pass (#572).
    pub(super) auth_surface: bool,
    /// Whether any component carries action-event controls (issue #559):
    /// gates the shared `actionError` state + the op handlers.
    pub(super) has_action_buttons: bool,
    /// TanStack form layer (issue #580): gates the zod/createAppForm
    /// imports and the shared `fieldErrors` state on pages carrying at
    /// least one TanStack-typed form.
    pub(super) tanstack_forms: bool,
    /// Component-level awaits (issue #571): under the remote plane the
    /// components await their queries directly (Svelte experimental
    /// async). Gates the `page`/query/redirect imports, the local
    /// viewParams resolution, and the load-key markup branches.
    pub(super) remote_awaits: bool,
    /// The live workflow stream needs the `browser` instance guard
    /// (issue #574 S4c parity) — gates the `$app/env` import.
    pub(super) needs_browser: bool,
    /// Whether any component renders from a machine read model (issue
    /// #817) — gates the shared transition-button helpers (one per page,
    /// never per component).
    pub(super) has_machine: bool,
    /// Whether any component's loader carries the auth-surface denial
    /// catch — gates the `redirect` import.
    pub(super) needs_redirect: bool,
    /// The view's query params resolved from `page.url.searchParams`
    /// (prebuilt const source — never assembled in Tera, the #560 rule).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) view_params_src: String,
    /// The denial target the loaders redirect to on a 401/403 (#572).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) denial_target: String,
    /// The shared `.catch(on_denied)` handler source (issue #571) — one
    /// per page when any loader carries the denial catch.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) denial_helper_src: String,
    /// Semantic slot role of the view: `modal-view` for modals, else
    /// `shell` for landmarks.
    pub(super) view_role: Option<SemanticRole>,
    /// Semantic slot role of the container grouping: `presentation-container`
    /// for xor/wizard containers.
    pub(super) container_role: Option<SemanticRole>,
    /// Roles allowed to view this page; empty when unrestricted. v1 keeps a
    /// single enforcement point in `+page.ts` — markup is role-agnostic.
    pub roles: Vec<String>,
    /// Capabilities required to view this page; empty when unrestricted.
    pub requires: Vec<String>,
    /// View-level markup gate for interactive controls; empty (no gate)
    /// for unguarded views — byte-identical output.
    pub(super) control_gate: ControlGateContext,
    /// Modal wrapper for `modal: true` views with a resolved mapping or a
    /// non-empty mapping pack; `None` renders the plain page.
    pub(super) modal: Option<RenderModal>,
    /// Presentation-container wrapper for xor view containers with a
    /// resolved mapping or a non-empty mapping pack; `None` renders the
    /// plain page.
    pub(super) container: Option<RenderContainer>,
    /// View parameter names; non-empty emits the page-level `viewParams`
    /// derived const (query-param resolution — SvelteKit views have no
    /// dynamic segments here, so route params are always empty).
    pub(super) view_params: Vec<String>,
    /// View-level guard lowered from the persisted expression AST
    /// (issue #278). `None` — and therefore no rendered guard — unless the
    /// `expr_ir` feature flag is ON and the condition lowers cleanly.
    pub(super) guard_expr: Option<String>,
    /// ux-rules page-level formatting baseline (issue #300): locale + money
    /// `Intl.NumberFormat` options for the fallback-table script helpers.
    /// `None` when the `ux_rules` plane is off — the key is skipped so
    /// flag-off output stays byte-identical. IFML page templates render
    /// with the component context only (no `project` in scope — see
    /// `render_template`), so the format baseline is threaded explicitly.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ux: Option<PageUxContext>,
}

/// Locale/currency baseline for the fallback-table formatting helpers
/// (issue #300), threaded from `ProjectConfig.ux.format`.
#[derive(Debug, Clone, Serialize)]
pub struct PageUxContext {
    /// BCP-47 locale for the page's `Intl` formatters.
    pub locale: String,
    /// Ready-to-render `Intl.NumberFormat` options object literal for money
    /// cells (`{ style: 'currency', currency: 'NZD' }`), or `{}` when no
    /// currency is configured (money degrades to grouped decimals).
    pub money_options: String,
}

/// Markup gate for a view's interactive controls (form submit/cancel buttons
/// and mapped action-control buttons): unauthorized users see nothing
/// instead of a dead button. Mirrors the `+page.ts` load guard exactly —
/// the requires-check AND the roles-check, each skipped when empty. The
/// load guard stays authoritative (it redirects); this is cosmetic hiding.
/// Whole-component mapped invocations are never wrapped — the mapped
/// component owns its internals.
#[derive(Debug, Default, Clone, Serialize)]
pub struct ControlGateContext {
    /// `$lib/roles` import names the gate needs (`currentRoles`, `can`).
    pub imports: Vec<String>,
    /// Ready-to-render const declarations injected into the script
    /// (`const viewRequires = [...];`, `const viewRoles = [...];`,
    /// `const roles = currentRoles();`).
    pub consts: String,
    /// Ready-to-render opening marker `{#if <expr>}`; empty when inactive.
    pub open: String,
    /// Ready-to-render closing marker `{/if}`; empty when inactive.
    pub close: String,
    /// An action button carries a caller guard (issue #1113): the page
    /// imports `callerMayAct` from `$lib/caller`.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub caller_import: bool,
}

impl ControlGateContext {
    /// The gate for a view: inactive unless the view is guarded AND a
    /// fallback form branch will render (mapped components own their
    /// internals and are never wrapped).
    fn for_view(vc: &IfmlViewContainer, components: &[PageComponentContext]) -> Self {
        let gateable = components.iter().any(|comp| {
            (comp.form.is_some() || comp.component_type == "form") && comp.mapping.is_none()
        });
        if !gateable {
            return Self::default();
        }
        Self::for_guards(&vc.requires, &vc.roles)
    }

    /// The gate for a guard pair: requires-check first, roles-check second,
    /// ANDed — mirroring the load guard's evaluation order and semantics.
    pub(super) fn for_guards(requires: &[String], roles: &[String]) -> Self {
        if requires.is_empty() && roles.is_empty() {
            return Self::default();
        }
        let mut consts: Vec<String> = Vec::new();
        let mut checks: Vec<String> = Vec::new();
        if !requires.is_empty() {
            let list = requires
                .iter()
                .map(|c| js_quote(c))
                .collect::<Vec<_>>()
                .join(", ");
            consts.push(format!("const viewRequires = [{list}];"));
            checks.push("viewRequires.some((c) => can(c))".to_string());
        }
        if !roles.is_empty() {
            let list = roles
                .iter()
                .map(|r| js_quote(r))
                .collect::<Vec<_>>()
                .join(", ");
            consts.push(format!("const viewRoles = [{list}];"));
            consts.push("const roles = currentRoles();".to_string());
            checks.push("roles.some((r) => viewRoles.includes(r))".to_string());
        }
        // Import order mirrors the load template: currentRoles first, can second.
        let mut imports = Vec::new();
        if !roles.is_empty() {
            imports.push("currentRoles".to_string());
        }
        if !requires.is_empty() {
            imports.push("can".to_string());
        }
        Self {
            imports,
            consts: consts.join("\n\t"),
            open: format!("{{#if {}}}", checks.join(" && ")),
            close: "{/if}".to_string(),
            caller_import: false,
        }
    }

    /// This gate AND-composed with an event-level `requires` check:
    /// `{#if viewChecks && ['Cap'].some((c) => can(c))}`. An empty requires
    /// list clones the gate unchanged; an inactive view gate yields the
    /// event check alone.
    fn compose_with_event(&self, requires: &[String]) -> Self {
        if requires.is_empty() {
            return self.clone();
        }
        let list = requires
            .iter()
            .map(|c| js_quote(c))
            .collect::<Vec<_>>()
            .join(", ");
        let check = format!("[{list}].some((c) => can(c))");
        let inner = if self.open.is_empty() {
            check
        } else {
            let view_expr = self
                .open
                .strip_prefix("{#if ")
                .and_then(|s| s.strip_suffix('}'))
                .unwrap_or_default();
            format!("{view_expr} && {check}")
        };
        let mut imports = self.imports.clone();
        if !imports.iter().any(|name| name == "can") {
            imports.push("can".to_string());
        }
        Self {
            imports,
            consts: self.consts.clone(),
            open: format!("{{#if {inner}}}"),
            close: "{/if}".to_string(),
            caller_import: self.caller_import,
        }
    }
}

/// One body render group: an optional container label heading followed by
/// the group's components. Group 0 is the view's own components (no
/// heading); further groups are the view's nested containers in
/// declaration order.
#[derive(Debug, Clone, Serialize)]
pub struct RenderGroup {
    pub heading: Option<String>,
    pub components: Vec<PageComponentContext>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderImport {
    pub export_name: String,
    pub import_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PageComponentContext {
    pub(crate) name: String,
    /// Sanitized JS identifier (const/handler names).
    pub(crate) js_name: String,
    pub(crate) component_type: String,
    /// Semantic slot role of the whole component (`collection`, `display`,
    /// `selection-field`); forms keep `None` — their inputs carry roles.
    pub(crate) role: Option<SemanticRole>,
    pub(crate) entity: String,
    pub(crate) fields: Vec<String>,
    pub(crate) fields_with_types: Vec<(String, String)>,
    pub(crate) filter: String,
    pub(crate) table: Option<RenderTable>,
    pub(crate) form: Option<RenderForm>,
    pub(crate) chart: Option<RenderChart>,
    pub(crate) mapping: Option<RenderMapping>,
    pub(crate) events: Vec<RenderEvent>,
    /// Ready-to-render event callback props for mapped components,
    /// e.g. `onselect={comp_grid_select}` (Svelte 5 event-property form —
    /// `on:select` directives are not forwarded to components).
    pub(crate) event_props: Vec<String>,
    /// Ready-to-render data prop for mapped components, e.g. `data={data.items}`.
    pub(crate) data_prop: String,
    /// Ready-to-render fields prop for mapped components.
    pub(crate) fields_prop: String,
    /// Ready-to-render submit callback prop for mapped form components.
    pub(crate) submit_prop: Option<String>,
    /// Joined validation expressions for mapped form components
    /// (`data-validate` attribute).
    pub(crate) data_validate: Option<String>,
    /// First validation message for mapped form components
    /// (`data-validate-message` attribute).
    pub(crate) data_validate_message: Option<String>,
    pub(crate) api: Option<ResolvedApi>,
    /// View parameter carrying the entity id (edit mode), when any.
    pub(crate) id_param: Option<String>,
    /// Fields passed to a mapped component: declared fields when present,
    /// else derived from the typed spec (table columns / form fields).
    pub(crate) mapped_fields: Vec<String>,
    /// Handler for row-click navigation on list/table fallback markup.
    pub(crate) row_handler: Option<String>,
    pub(crate) submit: Option<RenderSubmit>,
    pub(crate) submit_handler: Option<String>,
    /// Mapped submit button replacing the hardcoded fallback `<button>`.
    pub(crate) submit_button: Option<RenderButton>,
    /// Mapped cancel/back/click buttons rendered after the form.
    pub(crate) buttons: Vec<RenderButton>,
    /// IFML action-event controls (issue #559): fallback buttons + their
    /// generated POST handlers. Empty when the component carries no action
    /// events (or no API surface / id param) — byte-identical markup.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) action_buttons: Vec<RenderActionButton>,
    /// Workflow state display for the bound entity, resolved from the
    /// owning domain's config; `None` renders no badge (byte-identical).
    pub(crate) workflow: Option<RenderWorkflow>,
    /// Load fetch wiring for this component (mirrors the `+page.ts`
    /// contract: first list/details/form wins, details/form need an id
    /// param). Gates mapped-branch badges and transition buttons on the
    /// component's value path actually being fetch-backed.
    pub(crate) fetch_list: bool,
    pub(crate) fetch_item: bool,
    pub(crate) fetch_form: bool,
    /// Load-result keys this component's markup binds (issue #574 S4b):
    /// bare for the first claimant of a kind, js_name-prefixed for later
    /// claimants — `data.sidebar_items` etc.
    pub(crate) items_key: String,
    pub(crate) item_key: String,
    pub(crate) form_data_key: String,
    /// The view's query export this component awaits (issue #571): minted
    /// under the remote plane exactly when a fetch kind is claimed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) remote_query: Option<String>,
    /// The statement refreshing this component's remote query (issue
    /// #1107: a child-add submit refreshes the page's data).
    #[serde(skip)]
    pub(crate) remote_refresh: Option<String>,
    /// The component-await TS (loader fn + `$derived(await …)` line),
    /// prebuilt in Rust (the #560 rule). Empty outside the remote plane.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) await_block: String,
    /// The derived variable the component's markup binds under the
    /// component-await plane (`grid_data`); empty outside it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(crate) data_var: String,
    /// The live workflow stream (issue #574 S4c parity): `Some` for a
    /// workflow-bound by-id claimant under `ui_live_queries` + the remote
    /// plane — the badge and the transition buttons read the derived live
    /// state; `None` keeps the raw fetched-state paths (byte-identical).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) workflow_live: Option<RenderWorkflowLive>,
    /// Fetch URL (JS template literal) for the component's transition
    /// handler: `{base}/${id}/actions/transition`; `None` when the component
    /// carries no transition buttons.
    pub(crate) transition_url_expr: Option<String>,
    /// Remote-functions transition command (issue #557): `Some` when the
    /// `ifml_remote_functions` flag routes the transition post through the
    /// view's server-executed `data.remote.ts` export instead of a client
    /// fetch. Set exactly when [`Self::transition_url_expr`] is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) remote_transition: Option<RemoteCommand>,
    /// Markup gate for the submit control: the view gate AND-composed with
    /// the primary save/submit event's `requires` check. Equals the view
    /// gate (byte-identical) when no event-level requires exist.
    pub(crate) submit_gate: ControlGateContext,
    /// Whether the fallback form branch renders: emits the typed
    /// `{js_name}_form_state` const used by value bindings and the
    /// workflow badge.
    pub(crate) form_state: bool,
    /// Ready-to-render typed payload construction lines for the submit
    /// handler (`const payload: ...` + per-field coercions); empty keeps
    /// the untyped `formData` body (byte-identical).
    pub(crate) form_payload: String,
    /// Whether the component belongs to a nested view container: suppresses
    /// the page-level `<h1>` heading inside the group.
    pub(crate) in_container: bool,
    /// Whether this component renders the view's `<h1>` (P2): a
    /// multi-component view emits ONE view-level heading — the first
    /// top-level component carries it; single-component views keep the
    /// historical per-component heading.
    pub(crate) show_heading: bool,
    /// ux-resolved columns for a spec-less list component (issue #300):
    /// the same [`RenderColumn`] shape as typed tables, keyed aligned with
    /// `fields`. Empty (and skipped from the context) when the ux plane is
    /// off — the template keeps its `comp.fields` loop, byte-identical.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) ux_list_columns: Vec<RenderColumn>,
    /// Uniform timeline view of the collection layout (issue #301):
    /// `Some` exactly when the active fallback branch renders a timeline —
    /// typed tables project their `RenderTable::layout` timeline here,
    /// spec-less lists resolve theirs directly. Mapped components never
    /// resolve one (whole-component mappings replace the fallback by
    /// design). `None` (skipped) renders the table — flag-off and
    /// rule-less pages stay byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) timeline: Option<RenderTimeline>,
    /// TanStack form context (issue #580): `Some` exactly when the
    /// `ifml_tanstack_forms` flag is on and the component carries a typed,
    /// unmapped form spec. `None` renders the hand-rolled form branch —
    /// flag-off pages stay byte-identical.
    pub(crate) tanstack: Option<RenderFormTanstack>,
    /// Secondary navigate events (issue #301) for fallback collections
    /// carrying more than one: the first navigate event stays inline (the
    /// row/item click handler), the rest disclose into the per-row actions
    /// menu. Empty (and skipped from the context) when the component has
    /// at most one navigate event, is mapped, or the ux plane is off —
    /// single-event markup stays byte-identical.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) row_menu_events: Vec<RenderRowMenuEvent>,
}

/// Workflow config for a component's bound entity, pre-rendered into the
/// state badge markup for the component's markup context.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderWorkflow {
    pub status_field: String,
    pub states: Vec<String>,
    pub terminal_states: Vec<String>,
    pub initial_state: String,
    /// Raw from → [targets] edges from the config; `None` targets resolve
    /// per the empty-map rule (any non-terminal state). Skipped in output.
    #[serde(skip_serializing)]
    pub transition_map: HashMap<String, Vec<String>>,
    /// Whether the config generates workflow action endpoints: gates the
    /// transition buttons and handler (the POST target must exist).
    #[serde(skip_serializing)]
    pub generate_action_endpoints: bool,
    /// Ready-to-render transition buttons for details/form components:
    /// one per valid (from → to) edge, disabled client-side unless the
    /// current state matches the from-state (empty map: unless terminal).
    /// EMPTY for machine-bearing components — their buttons render from
    /// the read model's runtime edge set (issue #817).
    pub transitions: Vec<RenderTransition>,
    /// The machine read model the component renders from (issue #817).
    /// `Some` only when the entity's design binds an artifact machine;
    /// the buttons then come from `machine.available_transitions` —
    /// never from a declared-edge list — and the badge reads the read
    /// model's `current_state`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<RenderMachine>,
    /// Ready-to-render badge: `<span class="workflow-state"
    /// data-testid="{component}-state" data-workflow-state={...}>...</span>`
    /// plus the terminal marker attribute when terminal states are known.
    pub badge_html: String,
    /// Whether the badge reads a per-row `item` binding (collections): the
    /// mapped-component sibling renders inside `{#each data.items as item}`.
    pub each: bool,
}

/// The live workflow stream for one component (issue #574 S4c parity):
/// everything the page template needs to declare the browser-only
/// `query.live` instance and the derived state the badge and transitions
/// read. `fallback_expr` is the raw fetched-state path — the SSR/no-stream
/// fallback (kit does not start streams during SSR).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderWorkflowLive {
    /// `get{Pascal}WorkflowLive` — the module's `query.live` export.
    pub export: String,
    /// The view param whose value is the record id.
    pub id_param: String,
    /// The browser-only instance (`{js_name}_wf_live`).
    pub live_var: String,
    /// The derived state (`{js_name}_workflow_state`) the badge and the
    /// transition buttons read instead of the raw fetched path.
    pub state_var: String,
    /// The fetched-state path (`{data_var}?.workflow_state?.current_state`
    /// / `{js_name}_form_state.workflow_state?.current_state`).
    pub fallback_expr: String,
}

/// One workflow transition button: humanized target label, e2e testid
/// (`{component}-transition-{target}`), the (from → to) edge, the
/// client-side disabled expression over the component's state value path,
/// and the ready-to-render `<button>` markup.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderTransition {
    pub label: String,
    pub testid: String,
    pub from: String,
    pub to: String,
    pub disabled_expr: String,
    pub html: String,
}

/// The machine read model a component renders from (issue #817): the UI
/// never runs a machine — buttons come from the DERIVED edge set.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderMachine {
    /// The machine's registry id (provenance in the page source).
    pub machine_id: String,
    /// FNV-1a drift hash over the canonical IR — a stale render is
    /// detectable client-side.
    pub machine_hash: String,
    /// The read-model route segment the data comes from: `"machine"` for
    /// machine-only entities (`GET …/{id}/machine`) or `"workflow"` for
    /// dual entities (the merged `/workflow` payload's `machine` object).
    pub route: String,
    /// The JS expression yielding the available edges
    /// (`{live}?.current?.machine?.available_transitions ?? {fallback}
    /// ?.workflow_state?.machine?.available_transitions ?? []`) —
    /// substituted with the component's data paths.
    pub transitions_expr: String,
}

/// Submit wiring for a form component: fetch + success navigation.
#[derive(Debug, Clone, Serialize)]
pub struct RenderSubmit {
    pub(super) handler_name: String,
    /// URL expression (JS literal) passed to fetch. Edit views PUT here;
    /// create views POST here directly.
    pub(super) url_expr: String,
    pub(super) method: String,
    /// Create-mode collection URL expression. Views carrying an id param
    /// branch at runtime: `isEdit` PUTs [`Self::url_expr`] (item), otherwise
    /// POSTs this (collection). `None` for views without an id param, which
    /// always POST the collection.
    pub(super) create_url_expr: Option<String>,
    /// Remote-functions command (issue #557): `Some` when the
    /// `ifml_remote_functions` flag routes the post through the view's
    /// server-executed `data.remote.ts` export instead of a client fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) remote_command: Option<RemoteCommand>,
    /// Name of the id param gating the edit branch (`!!viewParams.<name>`).
    pub(super) edit_param: Option<String>,
    /// Navigation target URL expression from the view's save event.
    pub(super) navigate_url: Option<String>,
    /// Emit the conservative client-side check that surfaces the first
    /// failing validation message before the network request.
    pub(super) client_validate: bool,
    /// No schema-backed API: the submit runs validation only (no fetch).
    pub(super) validation_only: bool,
    /// The edit-mode `If-Match` value of a versioned entity (issue #1091):
    /// a JS expression reading the loaded row's `lock_version` (either DTO
    /// casing). `None` ⇒ no header, byte-identical pages.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) if_match: Option<String>,
    /// Issue #1107: the form's action targets an aggregate child `add`; the
    /// submit posts the nested collection route (the parent id read from
    /// the view's parameters) and refreshes the page on success.
    #[serde(skip_serializing)]
    pub(super) child_add: Option<super::child_actions::ChildAddBinding>,
    /// The JS run after a successful child-add submit to refresh the page's
    /// data (`await invalidateAll();`, or the remote queries' refreshes).
    /// Empty ⇒ nothing rendered, byte-identical.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) refresh_js: String,
}

/// Remote-functions command wiring (issue #557): one server-executed
/// mutation export in the view's `data.remote.ts`. The client calls the
/// export; the server performs the actual API post through
/// `$lib/server/api` (origin + credentials never reach the browser).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RemoteCommand {
    /// Export name in the view's `data.remote.ts`
    /// (`submitGrid` / `transitionGrid` / `requestFiling`).
    pub export: String,
    /// Collection path including version + domain
    /// (e.g. `/api/v1/sales/customer`).
    pub base_path: String,
    /// The `viewParams` key the caller reads the row id from. `None`
    /// passes `null` (create-mode submit: the server POSTs the collection).
    pub(super) id_param: Option<String>,
    /// What the server-side handler posts:
    /// `Create` → POST `{base}`; `Update` → PUT `{base}/{id}`;
    /// `Transition` → POST `{base}/{id}/actions/transition` with
    /// `{ target_state }`; `Op` → POST `{base}/{id}/actions/{op}`.
    #[serde(skip_serializing)]
    pub kind: RemoteCommandKind,
    /// The command forwards the caller's `version` as `If-Match` (an edit of
    /// a versioned entity, issue #1091).
    #[serde(skip_serializing)]
    pub(super) if_match: bool,
}

/// The server-side HTTP shape a [`RemoteCommand`] export performs.
#[derive(Debug, Clone, PartialEq)]
pub enum RemoteCommandKind {
    /// POST the collection (form create mode).
    Create,
    /// PUT the item (form edit mode).
    Update,
    /// POST `{base}/{id}/actions/transition` with `{ target_state }`.
    Transition,
    /// POST `{base}/{id}/actions/{op}` (issue #559 action events).
    Op(String),
    /// POST a nested child collection route with the form's data (issue
    /// #1107): the path is a JS template literal over `args.id`, the
    /// parent id.
    ChildAdd(String),
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderMapping {
    pub(super) import_name: String,
    pub(super) import_path: String,
    pub(super) testid: Option<String>,
    pub(super) row_testid: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderEvent {
    pub handler_name: String,
    pub event_type: String,
    /// "navigate" | "refresh" | "action" | "stay"
    pub action_kind: String,
    pub target: String,
    /// JS string expression evaluating to the navigation target URL.
    pub url_expr: String,
    /// Capability requirements on the event (`requires: [Cap]`); empty when
    /// unguarded. Gates the event's control behind `can(...)`.
    pub requires: Vec<String>,
    /// Semantic slot role: `action-control` for save/submit/cancel/back/click
    /// button-style events.
    pub role: Option<SemanticRole>,
}

/// Modal wrapper for a `modal: true` view: a mapped `modal-view` component
/// (`<Dialog bind:open={dialog_open}>`) or the built-in div fallback.
#[derive(Debug, Clone, Serialize)]
pub struct RenderModal {
    /// Full opening markup line, e.g.
    /// `<Dialog bind:open={dialog_open} testid="x-modal">` or
    /// `<div class="modal" role="dialog" data-testid="x-modal">`.
    pub open_line: String,
    /// Full closing markup, e.g. `</Dialog>` or `</div>`.
    pub close_line: String,
    /// Testid of the generated close button.
    pub close_testid: String,
    /// Component import when the wrapper is a mapped dialog; `None` for the
    /// built-in div fallback.
    pub import: Option<RenderImport>,
}

/// Presentation-container wrapper for an xor view container: a mapped
/// `presentation-container` component (`<Card testid="...">`) or the
/// built-in section fallback. Children render inline inside the wrapper.
#[derive(Debug, Clone, Serialize)]
pub struct RenderContainer {
    /// Full opening markup line, e.g. `<Card testid="card">` or
    /// `<section data-testid="checkout-container">`.
    pub open_line: String,
    /// Full closing markup, e.g. `</Card>` or `</section>`.
    pub close_line: String,
    /// Testid carried by the wrapper.
    pub testid: String,
    /// Component import when the wrapper is a mapped container; `None` for
    /// the built-in section fallback.
    pub import: Option<RenderImport>,
    /// Ready-to-render container label heading rendered right after the
    /// opening line (`<h2 class="container-label" …>`); `None` when the
    /// wrapper groups nested containers that carry their own headings.
    pub label_heading: Option<String>,
}

/// One navigation entry in the landmark shell layout: `href_attr` is the
/// ready-to-render `href={...}` attribute using the same URL expression the
/// page goto handlers emit.
#[derive(Debug, Clone, Serialize)]
pub struct RenderNavItem {
    pub label: String,
    pub href_attr: String,
}

/// Landmark shell nav context: a mapped `shell` component wrapping nav
/// items built from the landmark views' navigate events.
#[derive(Debug, Clone, Serialize)]
pub struct RenderShellNav {
    pub import: RenderImport,
    pub testid: Option<String>,
    pub items: Vec<RenderNavItem>,
}

/// Render context for the framework layout shell
/// (`ifml/{fw}/layout.tera` → `src/routes/+layout.svelte`).
#[derive(Debug, Clone, Serialize)]
pub struct LayoutSvelteContext {
    pub shell: RenderShellNav,
}

/// A mapped action-control button replacing the hardcoded fallback `<button>`
/// (form submit) or rendering a cancel/back/click action.
#[derive(Debug, Clone, Serialize)]
pub struct RenderButton {
    pub import_name: String,
    pub import_path: String,
    /// Humanized event action: Save / Cancel / Submit / Back.
    pub label: String,
    /// Ready-to-render `onclick={handler}` prop; `None` when no handler fn
    /// is generated.
    pub onclick_prop: Option<String>,
    /// Ready-to-render `disabled={submitting}` prop for submit buttons.
    pub disabled_prop: Option<String>,
    /// Ready-to-render `testid="..."` prop.
    pub testid_prop: String,
    /// Capability requirements of the source event; composed with the view
    /// gate into `gate_open`/`gate_close` by the page post-pass.
    pub event_requires: Vec<String>,
    /// Ready-to-render gate markers around the button: the view gate
    /// AND-composed with the event's `requires` check; empty when no gate
    /// applies.
    pub gate_open: String,
    pub gate_close: String,
}

/// An IFML action-event control (issue #559): the fallback-markup button
/// plus its generated POST handler for the conventional
/// `{base}/{id}/actions/{op}` route — the same wire shape the service-op
/// plane mounts in every topology (issue #590), pinned end to end by
/// `ifml_559_regression_tests`.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RenderActionButton {
    /// Humanized op name ("RequestFiling" → "Request filing").
    pub label: String,
    /// The generated script handler (`call_request_filing`).
    pub handler_name: String,
    /// `{comp}-action-{op-kebab}`.
    pub testid: String,
    /// JS template literal for the op URL (`` `{base}/${viewParams.id}/actions/{op}` ``).
    pub url_expr: String,
    /// The snake_cased op the event targets (`request_filing`).
    pub(super) op: String,
    /// Capability requirements of the source event.
    pub requires: Vec<String>,
    /// Remote-functions command (issue #557): `Some` when the
    /// `ifml_remote_functions` flag routes the op post through the view's
    /// server-executed `data.remote.ts` export instead of a client fetch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) remote_command: Option<RemoteCommand>,
    /// Ready-to-render gate markers around the button: the view gate
    /// AND-composed with the event's `requires` check; empty when no gate
    /// applies.
    pub gate_open: String,
    pub gate_close: String,
    /// The op's own-record `when` guard as TypeScript over the
    /// [`crate::ddd::service_ops::client_guard::RECORD`] placeholder
    /// (issue #1113): the button renders only while the guard holds.
    #[serde(skip)]
    pub(super) guard_ts: Option<String>,
    /// The op's caller guard as TypeScript over the same placeholder
    /// (`callerMayAct(…)` from `$lib/caller`, issue #1113): the button is
    /// hidden while the signed-in user is the record's subject and holds no
    /// exempt role.
    #[serde(skip)]
    pub(super) caller_guard_ts: Option<String>,
}

/// Typed-table render context derived from a `ComponentSpec::Table`
#[derive(Debug, Clone, Serialize)]
pub struct RenderTable {
    pub(super) pagination: bool,
    /// `pagination` when the list spec enables pagination.
    pub(super) role: Option<SemanticRole>,
    pub(super) columns: Vec<RenderColumn>,
    /// Collection layout (issue #301): the default `Table`, or a timeline
    /// resolved ONLY from an explicit matching `[[collection]]`
    /// `display = "timeline"` rule through the shared plan machinery
    /// ([`crate::ux::plan`]). The `Table` variant is skipped from the
    /// serialized context, so flag-off / rule-less rendering never sees
    /// the key and stays byte-identical (a single template gate).
    #[serde(skip_serializing_if = "TableLayout::is_table")]
    pub(super) layout: TableLayout,
}

/// Collection layout for a fallback table/list (issue #301).
///
/// Timeline is strictly opt-in: only an explicit matching `[[collection]]`
/// rule produces it. The plan output is reused verbatim — order_by was
/// already validated against the entity's TimePoint fields by
/// [`crate::ux::plan::build_ux_plan`], so this type never re-validates.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "layout", rename_all = "kebab-case")]
pub enum TableLayout {
    /// The default table rendering (skipped from the serialized context).
    Table,
    /// Chronological rendering replacing the table block: newest-first
    /// `<ol>` items with a `<time>` head, title, preview fields and the
    /// workflow badge per item.
    Timeline {
        /// Data path each item sorts by (the rule's `order_by`).
        order_binding: String,
        /// Title field per item (rule value or the plan's column-order
        /// first field); `None` renders no title line.
        title_binding: Option<String>,
        /// Extra fields shown per item, resolved through the SAME
        /// per-column ux tier as #300 table cells.
        preview: Vec<RenderColumn>,
    },
}

impl TableLayout {
    /// True for the default table layout — the skip-serialization gate.
    pub fn is_table(&self) -> bool {
        matches!(self, TableLayout::Table)
    }
}

/// Template-facing timeline payload for a fallback collection (issue
/// #301). Typed tables project their [`RenderTable::layout`] timeline
/// here; spec-less lists resolve theirs directly — one uniform component
/// field renders both branches.
#[derive(Debug, Clone, Serialize)]
pub struct RenderTimeline {
    /// Data path each item sorts by (newest first).
    pub order_binding: String,
    /// Title field per item; `None` renders no title line.
    pub title_binding: Option<String>,
    /// Preview fields rendered through the same per-column ux resolution
    /// as #300 cells (chips/copy/money/quantity/date helpers).
    pub preview: Vec<RenderColumn>,
}

/// One secondary event disclosed into the per-row actions menu (issue
/// #301, IFML Pass-3 flavor). The menu item calls the SAME named handler
/// function the inline placement would call — parity by construction.
#[derive(Debug, Clone, Serialize)]
pub struct RenderRowMenuEvent {
    /// The shared handler fn name (`comp_grid_archive`).
    pub handler_name: String,
    /// Humanized event-type label (`Archive`).
    pub label: String,
}

/// One typed table column; `binding` is the ready-to-emit data path
/// (`property` for field/lookup columns, the rendered expression for
/// expression columns)
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderColumn {
    pub(super) label: String,
    pub(super) kind: String,
    pub(super) binding: String,
    pub(super) lookup: String,
    pub(super) expr: String,
    /// ux-rules resolved presentation (issue #300). `None` when the plane
    /// is off — the key is skipped so flag-off contexts and rendered
    /// markup stay byte-identical (the template's ux branches are then
    /// never taken).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ux: Option<RenderColumnUx>,
}

/// ux-rules resolved presentation for one fallback-table column (issue
/// #300), carried as the shared ux vocabulary (`codegraph_config::ux`)
/// serialized kebab-case for the template's cell branches.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RenderColumnUx {
    /// Resolved dimension, kebab-case (`text`, `quantity`, `money`,
    /// `time-point`, `status-category`, `identifier`, `reference`, `flag`).
    pub dimension: String,
    /// Resolved display, kebab-case (`raw`, `chip`, `copy-chip`, `link`).
    pub display: String,
    /// Cell/header alignment, kebab-case (`left`, `right`).
    pub align: String,
    /// Status keyword → badge-variant map driving `toneFor`; skipped when
    /// empty so templates treat absence as "no tone entries".
    #[serde(skip_serializing_if = "ToneMap::is_empty")]
    pub tone: ToneMap,
}

impl RenderColumnUx {
    /// The fixed presentation for a `lookup` column (tier 0): the DSL
    /// names the rendering explicitly (`via status_labels`), so the column
    /// is a StatusCategory chip with the pack keyword tone map — closing
    /// the gap where lookup columns rendered raw. Deliberately ABOVE the
    /// rule tier: no `[[column]]` rule downgrades an explicit lookup.
    pub(super) fn for_lookup() -> Self {
        Self {
            dimension: Dimension::StatusCategory.as_str().to_string(),
            display: "chip".to_string(),
            align: "left".to_string(),
            tone: ToneMap::default(),
        }
    }

    /// Project a resolved [`ColumnPlan`] onto the render context.
    pub(super) fn from_plan(plan: &crate::ux::plan::ColumnPlan) -> Self {
        Self {
            dimension: plan.dimension.as_str().to_string(),
            display: match plan.display {
                Display::Raw => "raw",
                Display::Chip => "chip",
                Display::CopyChip => "copy-chip",
                Display::Link => "link",
            }
            .to_string(),
            align: match plan.align {
                Align::Left => "left",
                Align::Right => "right",
            }
            .to_string(),
            tone: plan.tone.clone(),
        }
    }
}

/// Typed-form render context derived from a `ComponentSpec::Form`
#[derive(Debug, Clone, Serialize)]
pub struct RenderForm {
    pub(super) fields: Vec<RenderInputField>,
}

/// The wired file slot for one `input file` form field (issue #633).
///
/// The slot is what makes a DSL file field REAL: a single non-value-bound
/// `<input type="file">` (a value binding would JSON-stringify a `File`
/// into the submit body — the dead behaviour #633 fixes) plus the
/// control's testids and the page-script upload handler that posts
/// multipart FormData through the colocated `data.remote.ts` command (the
/// media route `PUT …/{id}/{field}`). `upload_command` is empty when the
/// field does not resolve to a media route (or the remote plane is off):
/// the markup still renders a plain file input, never a value-bound one.
#[derive(Debug, Clone, Default)]
pub(super) struct FileSlot {
    /// The media field snake — the testid namespace.
    pub media_field: String,
    /// The remote command export (`upload{Field}`).
    pub upload_command: String,
    /// The page-script handler name (`handleFile{Field}`).
    pub handler: String,
    /// `accept` attribute value (comma-joined mimes).
    pub accept: String,
}

/// The rendered pieces of one file slot: the markup that replaces the
/// generic input, the page-script block (state + handler), and the remote
/// command export the page must import (`None` when unwired).
#[derive(Debug, Clone, Default)]
pub(super) struct FileSlotRender {
    pub markup: String,
    pub script: String,
    pub import: Option<String>,
}

/// Render the file slot for one DSL `input file` field (issue #633).
///
/// Svelte block syntax (`{#if}`) is avoided deliberately: the markup uses
/// the `hidden={!state}` form, so the slot needs only expression braces
/// (single braces are literal text to Tera) — no `{% raw %}` gymnastics in
/// the two page templates that render it.
pub(super) fn render_file_slot(
    field_name: &str,
    slot: Option<&FileSlot>,
    id_param: Option<&str>,
) -> FileSlotRender {
    let mut markup = String::new();
    let mut script = String::new();
    let mut import = None;

    markup.push_str("<label>\n");
    markup.push_str(&format!("\t\t\t\t{field_name}\n"));
    match slot {
        Some(slot) if !slot.upload_command.is_empty() => {
            let (url, busy, err) = file_state_vars(&slot.media_field);
            markup.push_str(&format!(
                "\t\t\t\t<input type=\"file\" data-testid=\"media-{m}-input\" accept=\"{accept}\" onchange={{{handler}}} />\n",
                m = slot.media_field,
                accept = slot.accept,
                handler = slot.handler,
            ));
            markup.push_str(&format!(
                "\t\t\t\t<img data-testid=\"media-{m}-display\" src={{{url} ?? ''}} alt=\"{field_name}\" hidden={{!{url}}} />\n",
                m = slot.media_field,
                url = url,
            ));
            markup.push_str(&format!(
                "\t\t\t\t<span data-testid=\"media-{m}-busy\" hidden={{!{busy}}}>Uploading…</span>\n",
                m = slot.media_field,
                busy = busy,
            ));
            markup.push_str(&format!(
                "\t\t\t\t<span data-testid=\"media-{m}-error\" role=\"alert\" hidden={{!{err}}}>{{{err} ?? ''}}</span>\n",
                m = slot.media_field,
                err = err,
            ));

            let id_expr = id_param
                .map(|p| format!("String(viewParams.{p})"))
                .unwrap_or_else(|| "String(viewParams.id)".to_string());
            script.push_str(&format!(
                "\t// Media file field '{field_name}' (issue #633): the upload posts\n\
                 \t// multipart FormData through the colocated data.remote.ts command —\n\
                 \t// the submit payload never carries the File object.\n\
                 \tlet {url} = $state<string | null>(null);\n\
                 \tlet {busy} = $state(false);\n\
                 \tlet {err} = $state<string | null>(null);\n\n\
                 \tasync function {handler}(event: Event) {{\n\
                 \t\tconst input = event.currentTarget as HTMLInputElement;\n\
                 \t\tconst file = input.files?.[0];\n\
                 \t\tinput.value = '';\n\
                 \t\tif (!file) return;\n\
                 \t\t{busy} = true;\n\
                 \t\t{err} = null;\n\
                 \t\ttry {{\n\
                 \t\t\tconst result = await {command}({{ id: {id_expr}, file }});\n\
                 \t\t\tif (!result.ok) {{\n\
                 \t\t\t\t{err} = result.message ?? 'Upload failed';\n\
                 \t\t\t\treturn;\n\
                 \t\t\t}}\n\
                 \t\t\t{url} = result.url ?? null;\n\
                 \t\t}} finally {{\n\
                 \t\t\t{busy} = false;\n\
                 \t\t}}\n\
                 \t}}\n",
                url = url,
                busy = busy,
                err = err,
                handler = slot.handler,
                command = slot.upload_command,
                id_expr = id_expr,
            ));
            import = Some(slot.upload_command.clone());
        }
        Some(slot) => {
            // A media field whose route is not reachable from this view
            // (no id param, or the remote plane is off): a real file input
            // with no value binding, never the dead value-bound form.
            markup.push_str(&format!(
                "\t\t\t\t<input type=\"file\" data-testid=\"media-{m}-input\" accept=\"{accept}\" />\n",
                m = slot.media_field,
                accept = slot.accept,
            ));
        }
        None => {
            markup.push_str("\t\t\t\t<input type=\"file\" />\n");
        }
    }
    markup.push_str("\t\t\t</label>\n");
    FileSlotRender {
        markup,
        script,
        import,
    }
}

/// Resolve every media field the entity carries an upload route for
/// (issue #633), keyed by the media field snake name.
///
/// Resolution: the entity's schema (exact, then `+type_suffix`, the api
/// resolver's chain) → its domain → that domain's `[media]` plan
/// (`media_route_fields` — empty for client-direct, which has no app-plane
/// route) → one [`FileSlot`] per field. Graph or config trouble resolves to
/// an EMPTY map: the field keeps a plain file input rather than failing a
/// page over a media wiring detail (the media plan's own validation is the
/// hard-error authority).
async fn resolve_entity_file_slots(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    entity: &str,
) -> HashMap<String, FileSlot> {
    let schema = match db.get_schema(entity).await.ok().flatten() {
        Some(schema) => schema,
        None => {
            let suffixed = format!("{entity}{}", config.defaults.type_suffix);
            match db.get_schema(&suffixed).await.ok().flatten() {
                Some(schema) => schema,
                None => return HashMap::new(),
            }
        }
    };
    let Some(domain) = schema.domain.clone() else {
        return HashMap::new();
    };
    let Some(media) = config.domains.get(&domain).and_then(|d| d.media.as_ref()) else {
        return HashMap::new();
    };
    let Ok(fields) =
        crate::media::plan::media_route_fields(db, config, &domain, &schema.title).await
    else {
        return HashMap::new();
    };
    let accept = media.accept.join(",");
    fields
        .into_iter()
        .map(|field| {
            let pascal = codegraph_naming::to_pascal_case(&field);
            (
                field.clone(),
                FileSlot {
                    upload_command: format!("upload{pascal}"),
                    handler: format!("handleFile{pascal}"),
                    accept: accept.clone(),
                    media_field: field,
                },
            )
        })
        .collect()
}

/// The three Svelte state variable names a media field's slot drives.
pub(super) fn file_state_vars(media_field: &str) -> (String, String, String) {
    let stem = media_field.replace(['-', '.'], "_");
    (
        format!("media_url_{stem}"),
        format!("media_busy_{stem}"),
        format!("media_error_{stem}"),
    )
}

/// TanStack form render context for a typed form (issue #580): the zod
/// schema lowered from the DSL validations (source prebuilt in Rust via
/// [`crate::forms`] + `zod_glue` — never assembled in Tera), the
/// defaultValues/payload construction lines, and the ready-to-render
/// field-component invocations. `None` renders the hand-rolled form
/// (byte-identical).
#[derive(Debug, Clone, Serialize)]
pub struct RenderFormTanstack {
    /// The schema const name (`editorSchema`).
    pub schema_name: String,
    /// The full zod schema source (`const editorSchema = z.object({…});`)
    /// with tab indentation matching the template style.
    pub schema_src: String,
    /// defaultValues lines (one per field, reading the view's form state).
    pub defaults: String,
    /// Typed payload construction lines for the submit transport
    /// (`const payload …` + per-field wire-key assignments), workflow
    /// status excluded — empty falls back to passing `value` directly.
    pub payload: String,
    /// One slot per form field, in declaration order.
    pub fields: Vec<RenderTanstackField>,
    /// The DSL file fields the value-bound plane skips (issue #633) — the
    /// page context resolves their slots.
    pub file_fields: Vec<String>,
    /// The rendered file-slot markup (filled by the page context; empty
    /// until then).
    pub file_markup: String,
    /// The mapped field-component import when the `field`-role mapping
    /// carried `field_props` wiring; `None` keeps the built-in slots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapped_import: Option<RenderTanstackImport>,
    /// The mapped select-slot import when the `selection-field`-role
    /// mapping carried `field_props` wiring (issue #574 ledger) — the
    /// generator-emitted NativeSelect wrapper. `None` keeps the built-in
    /// SelectField slots.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapped_select_import: Option<RenderTanstackImport>,
    /// The submit button's testid — the SAME value the POM's
    /// `ComponentSelectors::for_component` resolves (mapping tier first,
    /// action-control slot, `{comp}-submit` fallback), so the TanStack
    /// page and the page class can never drift.
    pub submit_testid: String,
}

/// One media upload command wiring (issue #633): the export name the page
/// script calls, the entity collection path the route hangs off, and the
/// media field.
#[derive(Debug, Clone, Serialize)]
pub struct RenderFileMedia {
    /// `upload{Field}` — the remote module export + the page import.
    pub export: String,
    /// The entity collection path (`/api/v1/sales/customer`).
    pub base_path: String,
    /// The media field snake (the route's last segment).
    pub field: String,
    /// The view's id param name.
    pub id_param: String,
}

/// One TanStack field slot: the DSL name (the `<form.AppField name>` slot),
/// the field-component export (for the `$lib/forms/fields/*` import), and
/// the ready-to-render invocation (all escaping applied in Rust — the
/// #560 rule for the flag-ON path).
/// The mapped field-component import (issue #582 deferral): when a
/// `field`-role mapping carries `field_props` wiring, the mapped slots
/// render the mapped component and the page imports it.
#[derive(Debug, Clone, Serialize)]
pub struct RenderTanstackImport {
    pub export: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderTanstackField {
    pub name: String,
    pub component: String,
    pub invocation: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RenderInputField {
    pub(super) name: String,
    pub(super) input_type: String,
    /// Per-input slot role: `selection-field` for dropdown/radio inputs.
    pub(super) input_role: Option<SemanticRole>,
    pub(super) is_textarea: bool,
    pub(super) is_select: bool,
    pub(super) is_radio: bool,
    pub(super) required: bool,
    pub(super) values: Vec<String>,
    /// Validation expressions joined for a `data-validate` attribute.
    pub(super) data_validate: String,
    /// Message positionally paired with the first validation; rendered as
    /// `data-validate-message` next to `data-validate`.
    pub(super) message: Option<String>,
    /// A DSL `input file` field (issue #633): the template renders
    /// `file_markup` instead of the generic value-bound input.
    pub(super) is_file: bool,
    /// The pre-rendered file slot markup (`<label>…</label>`), empty for
    /// non-file fields.
    pub(super) file_markup: String,
    /// The input placeholder as a TS string literal (issue #1048): the bound
    /// property's first scalar `.mox` `example`; empty otherwise.
    pub(super) placeholder_ts: String,
}

/// Typed-chart render context derived from a `ComponentSpec::Chart`
#[derive(Debug, Clone, Serialize)]
pub struct RenderChart {
    pub(super) kind: String,
    pub(super) label_field: Option<String>,
    pub(super) value_fields: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PageLoadContext {
    pub api_version: String,
    pub(super) name: String,
    pub(super) components: Vec<PageLoadComponentContext>,
    pub(super) has_fetch: bool,
    /// Whether any component carries a workflow: the load result types its
    /// values `any` instead of `unknown` so workflow value paths in the
    /// page markup typecheck. Absent for byte-identical non-workflow loads.
    pub(super) has_workflow: bool,
    /// All view parameters, resolved from `url.searchParams` (views have no
    /// dynamic route segments); entries with a DSL default carry the JS
    /// literal as the final `??` fallback. Resolved params are returned to
    /// the page as `result.params`.
    pub(super) view_params: Vec<RenderViewParam>,
    /// Roles allowed to view this page; non-empty emits the load-level
    /// role guard plus the `$lib/roles` helper import.
    pub(super) view_roles: Vec<String>,
    /// Capabilities required to view this page; non-empty emits the
    /// load-level `can()` guard.
    pub(super) view_requires: Vec<String>,
    /// Ready-to-render guard const declarations (`const viewRoles = ...;`),
    /// emitted between the imports and the load function.
    pub(super) guard_consts: String,
    /// Integrated route-tree mode (issue #468 W1b/W-a): the view lives in
    /// the ui app's `(views)` group and the `(views)/+layout.server.ts`
    /// load resolves the session's role tokens — so the guard decides
    /// SERVER-side via `parent()` roles (a denied persona is redirected
    /// during SSR, before any data fetch). Standalone keeps the
    /// browser-gated guard (no layout provides server roles).
    pub(super) integrated: bool,
    /// Component-level awaits (issue #571): under the remote plane the
    /// load is GUARD-ONLY — the data awaits live in the components, so
    /// the load renders its guards + `result.params` and nothing else
    /// (and only views carrying requires/roles emit one at all).
    pub(super) guard_only: bool,
    /// Remote-functions data plane (issue #557): when true the load awaits
    /// the view's server-executed `data.remote.ts` query instead of
    /// client-fetching the API. Flag off keeps the PUBLIC_API_URL/apiHeaders
    /// client plane byte-identical.
    pub(super) remote_api: bool,
    /// The auth-surface flag (`ifml_e2e_auth`, issue #463): when true a
    /// denied load fetch (401/403) redirects to the denial target instead
    /// of rendering the kit error page (issue #572 — the garbage-key denial
    /// flow on fetching views).
    pub(super) auth_surface: bool,
    /// Redirect target when a guard fails: the first unguarded view's
    /// route, else `/`.
    pub(super) denial_target: String,
}

/// A view parameter resolved in the load function from the query string.
#[derive(Debug, Clone, Serialize)]
pub struct RenderViewParam {
    pub(super) name: String,
    /// JS literal emitted as the final `??` fallback.
    pub(super) default: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PageLoadComponentContext {
    /// Sanitized JS identifier for local variable names.
    pub(super) name: String,
    pub(super) component_type: String,
    pub(super) entity: String,
    /// Legacy lowercase entity route (used by frameworks without a resolved
    /// API model).
    pub(super) route_name: String,
    pub(super) api: Option<ResolvedApi>,
    pub(super) id_param: Option<String>,
    /// Whether the bound entity carries a workflow: the load merges the
    /// `/workflow` state into the payload so badges can read the
    /// authoritative current state. TRUE only when the `/workflow` route
    /// exists (a config workflow with action endpoints); machine-ONLY
    /// entities (issue #817) carry [`Self::machine`] instead — their read
    /// model lives on `/machine`.
    pub(super) workflow: bool,
    /// Machine-only entity (issue #817): the read model lives on the
    /// `/machine` route; the load merges it through
    /// [`Self::machine_query`].
    pub(super) machine: bool,
    /// The machine read-model query export (`get{Pascal}Machine`) this
    /// load awaits for machine-only entities. `Some` only under the
    /// remote plane with a by-id claimant.
    pub(super) machine_query: Option<String>,
    pub(super) paginate: bool,
    pub(super) fetch_list: bool,
    pub(super) fetch_item: bool,
    pub(super) fetch_form: bool,
    /// Remote-functions query export (issue #557): the `data.remote.ts`
    /// export name (`getGrid`) this load awaits instead of client-fetching.
    /// `Some` exactly when any fetch kind is active under the
    /// `ifml_remote_functions` flag; `None` renders no import/call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) remote_query: Option<String>,
    /// Load-result keys this component's data lands under (issue #574
    /// S4b): bare for the first claimant of a kind, js_name-prefixed for
    /// later claimants of the same kind.
    pub(super) items_key: String,
    pub(super) item_key: String,
    pub(super) form_data_key: String,
}

/// The lowered TypeScript guard for a view's `condition:`, or `None`.
///
/// Gated on the `expr_ir` feature flag: OFF (default) always yields `None`
/// so generated output stays byte-identical. ON, the guard is lowered from
/// the persisted expression AST (`expr_json`); a condition outside the
/// closed subset is a hard error naming the view (pherolang philosophy —
/// no silent passthrough).
pub(crate) fn page_guard_expr(
    vc: &IfmlViewContainer,
    project: &ProjectConfig,
) -> crate::error::Result<Option<String>> {
    if !project.codegen.expr_ir {
        return Ok(None);
    }
    let Some(expr_json) = vc.conditional_expr_json.as_deref() else {
        return Ok(None);
    };
    crate::ifml::expr_ts::lower_ifml_json(expr_json, &vc.name)
        .map(Some)
        .map_err(|e| crate::error::Error::Config(e.to_string()))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn build_page_context(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    api_version: &str,
    vc: &IfmlViewContainer,
    mappings: Option<&IfmlComponentMappings>,
    modal_targets: &HashSet<String>,
    ux: Option<&UxGeneration<'_>>,
    project: &ProjectConfig,
    denial_target: &str,
) -> crate::error::Result<PageSvelteContext> {
    let id_param = id_param_from(&vc.params);
    // Remote-functions data plane (issue #557): flag-driven — commands
    // replace the client fetch/`apiHeaders` posts when on.
    let remote = project.codegen.ifml_remote_functions;
    // The live-query plane (issue #574 S4c parity): workflow badges stream
    // when the entity plane's live flag rides the remote one.
    let live = remote && project.codegen.ui_live_queries;
    // TanStack form layer (issue #580): typed forms render the TanStack
    // variant when on. Svelte-only (the form-creator scaffold is the
    // SvelteKit `$lib/forms` convention); other frameworks warn and keep
    // the hand-rolled plane.
    let tanstack = project.codegen.ifml_tanstack_forms;
    let mut api_cache: HashMap<String, Option<ResolvedApi>> = HashMap::new();
    let container = container_context(vc, mappings);

    // Component contexts, body render groups, and the P2 heading dedup
    // (issue #751 split). `api_cache` fills as a side effect in the same
    // pass order the inline code ran.
    let inputs = PageContextInputs {
        db,
        config,
        api_version,
        vc,
        mappings,
        modal_targets,
        ux,
        project,
    };
    let mut groups = page_component_groups(
        &inputs,
        &container,
        id_param.as_deref(),
        tanstack,
        &mut api_cache,
    )
    .await;
    let components: Vec<PageComponentContext> = groups
        .iter()
        .flat_map(|group| group.components.iter().cloned())
        .collect();

    let view_events: Vec<RenderEvent> = vc
        .events
        .iter()
        .map(|e| render_event(e, modal_targets))
        .collect();

    // View-level imports + goto/submit/on-mount flags (issue #751 split).
    let modal = modal_context(vc, mappings);
    let PageRenderFlags {
        imports,
        needs_goto,
        has_submit,
        needs_on_mount,
    } = build_imports_and_flags(&components, &view_events, &modal, &container);
    let mut control_gate = ControlGateContext::for_view(vc, &components);

    let id_param = id_param_from(&vc.params);
    let auth_surface = project.codegen.ifml_e2e_auth;
    let file_slots =
        resolve_view_file_slots(db, config, &groups, id_param.as_deref(), remote).await;
    // Load fetch wiring + the remote/command/gate plane (issue #751
    // split): the per-component pass over the render groups, verbatim.
    let ComponentPlaneOutputs {
        file_scripts,
        file_imports,
        file_media,
        needs_denial_helper,
        needs_browser,
    } = wire_fetch_and_command_plane(
        &mut groups,
        &file_slots,
        &id_param,
        remote,
        live,
        auth_surface,
        &mut control_gate,
    );
    // Issue #1107: a child-add submit refreshes the page's data on success
    // so the new element shows: the client plane re-runs the loads, the
    // remote plane refreshes every query the page awaits.
    let refresh_js = if remote {
        groups
            .iter()
            .flat_map(|group| group.components.iter())
            .filter_map(|comp| comp.remote_refresh.clone())
            .collect::<Vec<_>>()
            .join("\n\t\t\t")
    } else {
        "await invalidateAll();".to_string()
    };
    for comp in groups
        .iter_mut()
        .flat_map(|group| group.components.iter_mut())
    {
        if let Some(submit) = &mut comp.submit
            && submit.child_add.is_some()
            && submit.navigate_url.is_none()
        {
            submit.refresh_js = refresh_js.clone();
        }
    }
    let components: Vec<PageComponentContext> = groups
        .iter()
        .flat_map(|group| group.components.iter().cloned())
        .collect();
    let needs_invalidate = (!remote
        && components
            .iter()
            .any(|comp| comp.transition_url_expr.is_some() || !comp.action_buttons.is_empty()))
        || components.iter().any(|comp| {
            comp.submit
                .as_ref()
                .is_some_and(|s| s.refresh_js.contains("invalidateAll"))
        });

    let has_api_surface = has_submit
        || components
            .iter()
            .any(|comp| comp.transition_url_expr.is_some() || !comp.action_buttons.is_empty());
    let has_action_buttons = components
        .iter()
        .any(|comp| !comp.action_buttons.is_empty());
    // Component-level awaits (issue #571): the prebuilt viewParams const
    // reads `page.url.searchParams` with the DSL defaults — the load's
    // `result.params` is not on the component-await plane.
    let has_awaits = remote
        && groups.iter().any(|group| {
            group
                .components
                .iter()
                .any(|comp| !comp.await_block.is_empty())
        });
    let view_params_src = build_view_params_src(vc, has_awaits);

    Ok(PageSvelteContext {
        api_version: api_version.to_string(),
        name: vc.name.clone(),
        label: vc.label.clone().unwrap_or_else(|| vc.name.clone()),
        components,
        params: vc.params.clone(),
        view_params: {
            let mut seen: HashSet<String> = HashSet::new();
            vc.params
                .iter()
                .filter(|p| seen.insert(p.name.clone()))
                .map(|p| p.name.clone())
                .collect()
        },
        view_events,
        imports,
        needs_goto,
        needs_on_mount,
        needs_invalidate,
        has_submit,
        has_api_surface,
        remote_api: remote,
        auth_surface: project.codegen.ifml_e2e_auth,
        remote_awaits: has_awaits,
        // needs_browser gates the `browser` instance guard the live
        // workflow stream requires (issue #574 S4c parity).
        needs_browser,
        has_machine: groups
            .iter()
            .flat_map(|group| group.components.iter())
            .any(|comp| {
                comp.workflow
                    .as_ref()
                    .map(|wf| wf.machine.is_some())
                    .unwrap_or(false)
            }),
        needs_redirect: has_awaits && project.codegen.ifml_e2e_auth,
        denial_helper_src: if needs_denial_helper {
            remote_denial_helper(denial_target)
        } else {
            String::new()
        },
        view_params_src,
        denial_target: denial_target.to_string(),
        has_action_buttons,
        file_scripts,
        file_imports,
        file_media,
        tanstack_forms: groups
            .iter()
            .flat_map(|group| group.components.iter())
            .any(|comp| comp.tanstack.is_some()),
        groups,
        view_role: semantic_view_role(vc),
        container_role: semantic_container_role(vc),
        roles: vc.roles.clone(),
        requires: vc.requires.clone(),
        control_gate,
        modal,
        container,
        ux: ux.map(|uxg| page_ux_context(uxg.rules)),
        guard_expr: page_guard_expr(vc, project)?,
    })
}

/// Shared inputs threaded through the [`build_page_context`] seams
/// (issue #751 split): everything the per-concern helpers read without
/// owning. The derived flag locals (`remote`/`live`/`tanstack`) stay in
/// `build_page_context` — only `project` is shared here.
struct PageContextInputs<'a> {
    db: &'a dyn GraphQuerier,
    config: &'a DomainConfig,
    api_version: &'a str,
    vc: &'a IfmlViewContainer,
    mappings: Option<&'a IfmlComponentMappings>,
    modal_targets: &'a HashSet<String>,
    ux: Option<&'a UxGeneration<'a>>,
    project: &'a ProjectConfig,
}

/// The view-level import surface + goto/submit/on-mount flags the
/// imports region derives (issue #751 split).
struct PageRenderFlags {
    imports: Vec<RenderImport>,
    needs_goto: bool,
    has_submit: bool,
    needs_on_mount: bool,
}

/// Outputs of the per-component fetch/command wiring pass (issue #751
/// split): the media page-script surfaces and the page-level flags the
/// final context consumes. `needs_can_import` stays internal — it feeds
/// the control gate's import list inside the pass.
struct ComponentPlaneOutputs {
    file_scripts: String,
    file_imports: Vec<String>,
    file_media: Vec<RenderFileMedia>,
    needs_denial_helper: bool,
    needs_browser: bool,
}

/// Component contexts, body render groups, and the P2 heading dedup
/// (issue #751 split). `api_cache` is populated as a side effect — the
/// SAME pass order (top-level components first, then one group per
/// nested container in declaration order) the inline code ran.
async fn page_component_groups(
    inputs: &PageContextInputs<'_>,
    container: &Option<RenderContainer>,
    id_param: Option<&str>,
    tanstack: bool,
    api_cache: &mut HashMap<String, Option<ResolvedApi>>,
) -> Vec<RenderGroup> {
    let mut components = Vec::new();
    for c in &inputs.vc.components {
        let ctx = page_component_context(
            inputs.db,
            inputs.config,
            inputs.api_version,
            inputs.vc,
            c,
            id_param,
            inputs.mappings,
            api_cache,
            inputs.modal_targets,
            inputs.ux,
            inputs.project.codegen.dto_key_casing,
            tanstack,
        )
        .await;
        components.push(ctx);
    }

    // Body render groups: the view's own components, then one group per
    // nested container in declaration order. Headings (and the in-container
    // h1 suppression) are gated on the presentation wrapper being active —
    // without a mapping pack the page stays plain (byte-identical with
    // pre-nesting output).
    let mut groups = vec![RenderGroup {
        heading: None,
        components,
    }];
    if container.is_some() {
        for group_decl in &inputs.vc.containers {
            let heading = group_decl.is_xor.then(|| {
                let lower = group_decl.name.to_lowercase();
                let label = group_decl
                    .label
                    .clone()
                    .unwrap_or_else(|| group_decl.name.clone());
                format!("<h2 class=\"container-label\" data-testid=\"{lower}-label\">{label}</h2>")
            });
            let mut group_components = Vec::new();
            for c in &group_decl.components {
                let mut ctx = page_component_context(
                    inputs.db,
                    inputs.config,
                    inputs.api_version,
                    inputs.vc,
                    c,
                    id_param,
                    inputs.mappings,
                    api_cache,
                    inputs.modal_targets,
                    inputs.ux,
                    inputs.project.codegen.dto_key_casing,
                    tanstack,
                )
                .await;
                ctx.in_container = true;
                group_components.push(ctx);
            }
            groups.push(RenderGroup {
                heading,
                components: group_components,
            });
        }
    }
    // P2 (issue #808): exactly ONE view-level heading, on the first
    // top-level component whose markup can actually carry it. The previous
    // rule handed it to the first top-level component of ANY type, so a
    // view leading with a details/form/chart rendered no `<h1>` at all
    // while the e2e plane asserted one. A page with no heading-capable
    // component (`page_heading::page_heading_owner` == None) renders none,
    // and the e2e specs fall back to the primary root they already assert.
    let owner = crate::ifml::page_heading::page_heading_owner(inputs.vc, inputs.mappings);
    for group in &mut groups {
        for comp in &mut group.components {
            comp.show_heading = !comp.in_container && Some(comp.name.as_str()) == owner.as_deref();
        }
    }
    groups
}

/// The view-level import surface (modal, TanStack field components,
/// container, mapped components, buttons) plus the goto/submit/on-mount
/// flags (issue #751 split). Reads the PRE-loop component flatten — the
/// same snapshot the inline code read.
fn build_imports_and_flags(
    components: &[PageComponentContext],
    view_events: &[RenderEvent],
    modal: &Option<RenderModal>,
    container: &Option<RenderContainer>,
) -> PageRenderFlags {
    let mut imports: Vec<RenderImport> = Vec::new();
    let mut seen_imports: HashMap<String, String> = HashMap::new();
    if let Some(imp) = modal.as_ref().and_then(|m| m.import.as_ref()) {
        seen_imports.insert(imp.import_path.clone(), imp.export_name.clone());
        imports.push(RenderImport {
            export_name: imp.export_name.clone(),
            import_path: imp.import_path.clone(),
        });
    }
    // TanStack form layer (issue #580): every used field component imports
    // from the `$lib/forms/fields/*` scaffold through the shared import
    // loop in the template.
    for comp in components {
        let Some(ts) = &comp.tanstack else {
            continue;
        };
        for field in &ts.fields {
            let Some((export, path)) = super::forms_plane::component_import(&field.component)
            else {
                continue;
            };
            if seen_imports
                .insert(path.to_string(), export.to_string())
                .is_none()
            {
                imports.push(RenderImport {
                    export_name: export.to_string(),
                    import_path: path.to_string(),
                });
            }
        }
    }
    if let Some(imp) = container.as_ref().and_then(|c| c.import.as_ref()) {
        let export = imp.export_name.clone();
        if seen_imports
            .insert(imp.import_path.clone(), export.clone())
            .is_none()
        {
            imports.push(RenderImport {
                export_name: export,
                import_path: imp.import_path.clone(),
            });
        }
    }
    let mut needs_goto = view_events.iter().any(|e| e.action_kind == "navigate");
    let mut has_submit = false;
    for comp in components {
        for evt in &comp.events {
            if evt.action_kind == "navigate" {
                needs_goto = true;
            }
        }
        if let Some(ref submit) = comp.submit {
            has_submit = true;
            if submit.navigate_url.is_some() {
                needs_goto = true;
            }
        }
        if let Some(ref mapping) = comp.mapping {
            let export = mapping.import_name.clone();
            if seen_imports
                .insert(mapping.import_path.clone(), export.clone())
                .is_none()
            {
                imports.push(RenderImport {
                    export_name: export,
                    import_path: mapping.import_path.clone(),
                });
            }
        }
        for btn in comp.submit_button.iter().chain(comp.buttons.iter()) {
            if seen_imports
                .insert(btn.import_path.clone(), btn.import_name.clone())
                .is_none()
            {
                imports.push(RenderImport {
                    export_name: btn.import_name.clone(),
                    import_path: btn.import_path.clone(),
                });
            }
        }
    }
    let needs_on_mount = view_events
        .iter()
        .any(|e| e.action_kind == "navigate" && e.event_type == "load");
    PageRenderFlags {
        imports,
        needs_goto,
        has_submit,
        needs_on_mount,
    }
}

/// Media file slots (issue #633): resolved BEFORE the mutable component
/// loop (async graph reads cannot run inside it). One entity read per
/// distinct entity; a field that is not a media field keeps `None`
/// (a plain file input — never a value-bound one).
async fn resolve_view_file_slots(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    groups: &[RenderGroup],
    id_param: Option<&str>,
    remote: bool,
) -> HashMap<(String, String), Option<FileSlot>> {
    let mut file_slots: HashMap<(String, String), Option<FileSlot>> = HashMap::new();
    if remote && id_param.is_some() {
        for comp in groups.iter().flat_map(|g| g.components.iter()) {
            let entity = comp.entity.as_str();
            if entity.is_empty() {
                continue;
            }
            let mut names: Vec<String> = Vec::new();
            if let Some(form) = &comp.form {
                names.extend(
                    form.fields
                        .iter()
                        .filter(|f| f.is_file)
                        .map(|f| f.name.clone()),
                );
            }
            if let Some(ts) = &comp.tanstack {
                names.extend(ts.file_fields.iter().cloned());
            }
            names.sort();
            names.dedup();
            if names.is_empty() {
                continue;
            }
            let resolved = resolve_entity_file_slots(db, config, entity).await;
            for name in names {
                let slot = resolved
                    .get(&codegraph_naming::to_snake_case(&name))
                    .cloned();
                file_slots.insert((entity.to_string(), name), slot);
            }
        }
    }
    file_slots
}

/// Load fetch wiring (same rules the load context applies) plus
/// event-level capability gates (issue #751 split). Fetch flags gate the
/// mapped-branch badge and transition buttons on the component's value
/// path actually being fetch-backed; the transition handler URL resolves
/// from the component's API path and the view's id param. Event gates
/// compose the view gate with each component's save/submit requires
/// (submit control) and each secondary button's event requires; buttons
/// without requires reuse the view gate verbatim (byte-identical).
fn wire_fetch_and_command_plane(
    groups: &mut [RenderGroup],
    file_slots: &HashMap<(String, String), Option<FileSlot>>,
    id_param: &Option<String>,
    remote: bool,
    live: bool,
    auth_surface: bool,
    control_gate: &mut ControlGateContext,
) -> ComponentPlaneOutputs {
    let mut file_scripts = String::new();
    let mut file_imports: Vec<String> = Vec::new();
    let mut file_media: Vec<RenderFileMedia> = Vec::new();
    let mut fetch_state = FetchState::default();
    let mut needs_can_import = false;
    let mut needs_caller_import = false;
    let mut needs_denial_helper = false;
    let mut needs_browser = false;
    for group in groups {
        for comp in &mut group.components {
            let is_list = comp.table.is_some() || comp.component_type == "list";
            let is_details = comp.component_type == "details";
            let is_form = comp.form.is_some() || comp.component_type == "form";
            let has_api = comp.api.is_some() && !comp.entity.is_empty();
            let claim = fetch_state.next(
                is_list,
                is_details,
                is_form,
                has_api,
                id_param.as_deref(),
                &comp.js_name,
            );
            let (fetch_list, fetch_item, fetch_form) =
                (claim.fetch_list, claim.fetch_item, claim.fetch_form);
            comp.fetch_list = fetch_list;
            comp.fetch_item = fetch_item;
            comp.fetch_form = fetch_form;
            comp.items_key = claim.items_key;
            comp.item_key = claim.item_key;
            comp.form_data_key = claim.form_data_key;
            // Mapped-component props and workflow badges were rendered with
            // the bare load keys; a prefixed claimant rebinds them.
            if comp.items_key != "items" {
                comp.data_prop = comp
                    .data_prop
                    .replace("data.items", &format!("data.{}", comp.items_key));
            }
            if comp.item_key != "item" {
                comp.data_prop = comp
                    .data_prop
                    .replace("data.item", &format!("data.{}", comp.item_key));
                if let Some(workflow) = &mut comp.workflow {
                    workflow.badge_html = workflow
                        .badge_html
                        .replace("data.item?", &format!("data.{}?", comp.item_key));
                }
            }
            if comp.form_data_key != "formData" {
                comp.data_prop = comp
                    .data_prop
                    .replace("data.formData", &format!("data.{}", comp.form_data_key));
            }

            // Component-level awaits (issue #571): under the remote plane
            // the component awaits its query directly — the load's data
            // plane retires from the page. Components that don't claim a
            // fetch (a details without an id param) still BIND `data.*` in
            // their mapped props/badges — under the component plane there
            // is no load payload at all, so those bindings become
            // `undefined` (the runtime shape they always had).
            let claimant = fetch_list || fetch_item || fetch_form;
            if remote {
                if claimant {
                    let query = format!("get{}", remote_pascal(&comp.name));
                    comp.remote_query = Some(query.clone());
                    comp.data_var = format!("{}_data", comp.js_name);
                    let paginate =
                        fetch_list && comp.table.as_ref().map(|t| t.pagination).unwrap_or(true);
                    comp.remote_refresh = Some(format!(
                        "void {}.refresh();",
                        remote_query_call(&query, fetch_list, paginate, id_param.as_deref())
                    ));
                    comp.await_block = remote_await_block(
                        &comp.js_name,
                        &query,
                        fetch_list,
                        fetch_item || fetch_form,
                        paginate,
                        id_param.as_deref(),
                        auth_surface,
                    );
                    comp.data_prop = comp
                        .data_prop
                        .replace("data.items", &comp.data_var)
                        .replace("data.item", &comp.data_var)
                        .replace("data.formData", &comp.data_var);
                } else {
                    comp.data_prop = comp
                        .data_prop
                        .replace("data.items", "undefined")
                        .replace("data.item", "undefined")
                        .replace("data.formData", "undefined");
                }
                if let Some(workflow) = &mut comp.workflow {
                    let workflow_ref = if claimant {
                        format!("{}?", comp.data_var)
                    } else {
                        "undefined?".to_string()
                    };
                    workflow.badge_html = workflow.badge_html.replace("data.item?", &workflow_ref);
                    for t in &mut workflow.transitions {
                        t.html = t.html.replace("data.item?", &workflow_ref);
                    }
                    // The machine read model's edges (issue #817): the
                    // button set derives from the merged read model — the
                    // same needle substitution the badge went through,
                    // with the LIVE stream preferred (browser) and the
                    // load payload as the SSR fallback.
                    if let Some(machine) = &mut workflow.machine {
                        let base = if is_form {
                            format!(
                                "{}_form_state.workflow_state?.machine?.available_transitions",
                                comp.js_name
                            )
                        } else {
                            format!(
                                "{}?.workflow_state?.machine?.available_transitions",
                                comp.data_var
                            )
                        };
                        machine.transitions_expr = format!("{base} ?? []");
                    }
                    // The live workflow stream (issue #574 S4c parity): a
                    // workflow-bound by-id claimant under `ui_live_queries`
                    // reads the derived live state; everything else keeps
                    // the raw fetched paths (byte-identical).
                    if live && (fetch_item || fetch_form) {
                        // Two distinct strings: the NEEDLE the badge/transition
                        // markup carries (workflow_value_path's output — forms
                        // read the form-state derived; details already had
                        // `data.item?` substituted to `data_var` above), and
                        // the DERIVED's SSR fallback — which must reference a
                        // variable declared BEFORE this block (data_var; the
                        // TanStack form-state derived lives in the markup
                        // region and would be used-before-declared).
                        let badge_needle = if is_form {
                            format!("{}_form_state.workflow_state?.current_state", comp.js_name)
                        } else {
                            format!("{}?.workflow_state?.current_state", comp.data_var)
                        };
                        let fallback_expr =
                            format!("{}?.workflow_state?.current_state", comp.data_var);
                        let state_var = format!("{}_workflow_state", comp.js_name);
                        let live_var = format!("{}_wf_live", comp.js_name);
                        workflow.badge_html =
                            workflow.badge_html.replace(&badge_needle, &state_var);
                        for t in &mut workflow.transitions {
                            t.html = t.html.replace(&badge_needle, &state_var);
                        }
                        // The machine edges prefer the live stream's current
                        // read model (the poll yields the whole payload, so
                        // `machine` rides it — one stream, never duplicated).
                        if let Some(machine) = &mut workflow.machine {
                            machine.transitions_expr = format!(
                                "{live_var}?.current?.machine?.available_transitions ?? {}",
                                machine.transitions_expr
                            );
                        }
                        // The machine-only route streams the read-model
                        // route; dual entities stream the merged /workflow.
                        let machine_route = workflow
                            .machine
                            .as_ref()
                            .map(|m| m.route.as_str() == "machine")
                            .unwrap_or(false);
                        comp.workflow_live = Some(RenderWorkflowLive {
                            export: if machine_route {
                                format!("get{}MachineLive", remote_pascal(&comp.name))
                            } else {
                                format!("get{}WorkflowLive", remote_pascal(&comp.name))
                            },
                            id_param: id_param.clone().unwrap_or_default(),
                            live_var,
                            state_var,
                            fallback_expr,
                        });
                        needs_browser = true;
                    }
                }
            }
            needs_denial_helper = auth_surface;

            // Media file slots (issue #633): wire the pre-resolved slot
            // into the form markup + collect the page-script handler.
            wire_media_file_slots(
                comp,
                file_slots,
                id_param,
                &mut file_scripts,
                &mut file_imports,
                &mut file_media,
            );

            if let Some(workflow) = &comp.workflow {
                let fetch_backed = match comp.component_type.as_str() {
                    "form" => fetch_form,
                    "details" => fetch_item,
                    _ => fetch_list,
                };
                // Machine-bearing components carry NO static buttons (the
                // runtime loop renders from the read model), so the gate
                // admits them by their machine surface, not the static
                // transition list (issue #817).
                let has_buttons = !workflow.transitions.is_empty() || workflow.machine.is_some();
                if fetch_backed
                    && workflow.generate_action_endpoints
                    && has_buttons
                    && let Some(api) = &comp.api
                    && let Some(param) = &id_param
                {
                    comp.transition_url_expr = Some(format!(
                        "`{}/${{viewParams.{param}}}/actions/transition`",
                        api.base_path
                    ));
                    if remote {
                        comp.remote_transition = Some(RemoteCommand {
                            export: format!("transition{}", remote_pascal(&comp.name)),
                            base_path: api.base_path.clone(),
                            id_param: Some(param.clone()),
                            kind: RemoteCommandKind::Transition,
                            if_match: false,
                        });
                    }
                }
            }

            // Issue #1107: a child-add submit's command posts the nested
            // collection route, the parent id riding as `args.id`.
            if remote
                && let Some(submit) = &mut comp.submit
                && let Some(binding) = submit.child_add.clone()
            {
                submit.remote_command = Some(RemoteCommand {
                    export: format!("submit{}", remote_pascal(&comp.name)),
                    base_path: String::new(),
                    id_param: Some(binding.parent_param.clone()),
                    kind: RemoteCommandKind::ChildAdd(binding.remote_path()),
                    if_match: false,
                });
            } else if remote
                && let Some(submit) = &mut comp.submit
                && let Some(api) = &comp.api
            {
                submit.remote_command = Some(RemoteCommand {
                    export: format!("submit{}", remote_pascal(&comp.name)),
                    base_path: api.base_path.clone(),
                    id_param: submit.edit_param.clone(),
                    kind: if submit.edit_param.is_some() {
                        RemoteCommandKind::Update
                    } else {
                        RemoteCommandKind::Create
                    },
                    if_match: submit.if_match.is_some(),
                });
                // Post-submit navigation prefers the CREATED row's id over
                // the view param — the param is empty in create mode, so
                // `?id=undefined` was the only reachable target (issue
                // #572 journey-arrival failure). The command returns the
                // row id; the handler binds it as `result`.
                if let (Some(param), Some(navigate)) =
                    (&submit.edit_param, &mut submit.navigate_url)
                {
                    *navigate = navigate.replace(
                        &format!("${{viewParams.{param}}}"),
                        &format!("${{result.id ?? viewParams.{param}}}"),
                    );
                }
            }

            if remote {
                for btn in &mut comp.action_buttons {
                    if let Some(api) = &comp.api {
                        btn.remote_command = Some(RemoteCommand {
                            export: remote_camel(&btn.op),
                            base_path: api.base_path.clone(),
                            id_param: id_param.clone(),
                            kind: RemoteCommandKind::Op(btn.op.clone()),
                            if_match: false,
                        });
                    }
                }
            }

            let primary = primary_event_requires(&comp.events);
            comp.submit_gate = control_gate.compose_with_event(&primary);
            if !primary.is_empty() {
                needs_can_import = true;
            }
            for btn in &mut comp.buttons {
                if btn.event_requires.is_empty() {
                    btn.gate_open = control_gate.open.clone();
                    btn.gate_close = control_gate.close.clone();
                } else {
                    needs_can_import = true;
                    let gate = control_gate.compose_with_event(&btn.event_requires);
                    btn.gate_open = gate.open;
                    btn.gate_close = gate.close;
                }
            }
            // Issue #1113: the record the details component holds — the
            // action's own-record guard reads it.
            // A form holds its record only in edit mode, so its guard first
            // checks that the record is there (the action needs its id).
            let guard_record = if fetch_item {
                Some(if remote {
                    comp.data_var.clone()
                } else {
                    format!("data.{}", comp.item_key)
                })
            } else if fetch_form {
                Some(if remote {
                    comp.data_var.clone()
                } else {
                    format!("data.{}", comp.form_data_key)
                })
            } else {
                None
            };
            for btn in &mut comp.action_buttons {
                if btn.requires.is_empty() {
                    btn.gate_open = control_gate.open.clone();
                    btn.gate_close = control_gate.close.clone();
                } else {
                    needs_can_import = true;
                    let gate = control_gate.compose_with_event(&btn.requires);
                    btn.gate_open = gate.open;
                    btn.gate_close = gate.close;
                }
                let parts: Vec<&String> = btn
                    .guard_ts
                    .iter()
                    .chain(btn.caller_guard_ts.iter())
                    .collect();
                if btn.caller_guard_ts.is_some() && guard_record.is_some() {
                    needs_caller_import = true;
                }
                if let (false, Some(record)) = (parts.is_empty(), &guard_record) {
                    let mut guard = parts
                        .iter()
                        .map(|part| {
                            part.replace(crate::ddd::service_ops::client_guard::RECORD, record)
                        })
                        .collect::<Vec<_>>()
                        .join(" && ");
                    if !fetch_item {
                        guard = format!("{record} && {guard}");
                    }
                    btn.gate_open = match btn
                        .gate_open
                        .strip_prefix("{#if ")
                        .and_then(|s| s.strip_suffix('}'))
                    {
                        Some(gate) => format!("{{#if {gate} && {guard}}}"),
                        None => format!("{{#if {guard}}}"),
                    };
                    btn.gate_close = "{/if}".to_string();
                }
            }
        }
    }
    if needs_can_import && !control_gate.imports.iter().any(|name| name == "can") {
        control_gate.imports.push("can".to_string());
    }
    control_gate.caller_import = needs_caller_import;
    ComponentPlaneOutputs {
        file_scripts,
        file_imports,
        file_media,
        needs_denial_helper,
        needs_browser,
    }
}

/// Media file slots (issue #633): wire the pre-resolved slot into the
/// form markup + collect the page-script handler. The slot is rendered
/// HERE (not in `render_form`) because the upload route needs the view's
/// id param and the remote plane, both known only at this point.
fn wire_media_file_slots(
    comp: &mut PageComponentContext,
    file_slots: &HashMap<(String, String), Option<FileSlot>>,
    id_param: &Option<String>,
    file_scripts: &mut String,
    file_imports: &mut Vec<String>,
    file_media: &mut Vec<RenderFileMedia>,
) {
    let comp_entity = comp.entity.clone();
    // The TanStack plane renders the file slots when it is active —
    // wiring the hand-rolled form as well would emit the script
    // block twice (the unused copy fails svelte-check).
    if comp.tanstack.is_none()
        && let Some(form) = comp.form.as_mut()
    {
        for field in form.fields.iter_mut().filter(|f| f.is_file) {
            let slot = file_slots
                .get(&(comp_entity.clone(), field.name.clone()))
                .cloned()
                .flatten();
            let rendered = render_file_slot(&field.name, slot.as_ref(), id_param.as_deref());
            field.file_markup = rendered.markup;
            file_scripts.push_str(&rendered.script);
            if let Some(import) = rendered.import
                && !file_imports.contains(&import)
            {
                file_imports.push(import.clone());
                if let (Some(api), Some(param), Some(slot)) =
                    (comp.api.as_ref(), id_param.as_ref(), slot.as_ref())
                {
                    file_media.push(RenderFileMedia {
                        export: import,
                        base_path: api.base_path.clone(),
                        field: slot.media_field.clone(),
                        id_param: param.clone(),
                    });
                }
            }
        }
    }
    if let Some(ts) = comp.tanstack.as_mut() {
        let names = ts.file_fields.clone();
        for name in names {
            let slot = file_slots
                .get(&(comp_entity.clone(), name.clone()))
                .cloned()
                .flatten();
            let rendered = render_file_slot(&name, slot.as_ref(), id_param.as_deref());
            ts.file_markup.push_str(&rendered.markup);
            file_scripts.push_str(&rendered.script);
            if let Some(import) = rendered.import
                && !file_imports.contains(&import)
            {
                file_imports.push(import.clone());
                if let (Some(api), Some(param), Some(slot)) =
                    (comp.api.as_ref(), id_param.as_ref(), slot.as_ref())
                {
                    file_media.push(RenderFileMedia {
                        export: import,
                        base_path: api.base_path.clone(),
                        field: slot.media_field.clone(),
                        id_param: param.clone(),
                    });
                }
            }
        }
    }
}

/// The prebuilt `viewParams` const source (issue #571): reads
/// `page.url.searchParams` with the DSL defaults — the load's
/// `result.params` is not on the component-await plane.
fn build_view_params_src(vc: &IfmlViewContainer, has_awaits: bool) -> String {
    if !has_awaits {
        return String::new();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let entries: Vec<String> = vc
        .params
        .iter()
        .filter(|p| seen.insert(p.name.clone()))
        .map(|p| {
            format!(
                "		{}: page.url.searchParams.get('{}'){}",
                p.name,
                p.name,
                match &p.default {
                    Some(d) => format!(" ?? {}", crate::forms::ts_string_literal(d)),
                    None => " ?? ''".to_string(),
                }
            )
        })
        .collect();
    if entries.is_empty() {
        String::new()
    } else {
        format!(
            "	const viewParams = $derived({{
{}
	}});",
            entries.join(
                ",
"
            )
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn page_component_context(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    api_version: &str,
    vc: &IfmlViewContainer,
    c: &IfmlComponent,
    id_param: Option<&str>,
    mappings: Option<&IfmlComponentMappings>,
    api_cache: &mut HashMap<String, Option<ResolvedApi>>,
    modal_targets: &HashSet<String>,
    ux: Option<&UxGeneration<'_>>,
    dto_casing: DtoKeyCasing,
    tanstack: bool,
) -> PageComponentContext {
    let (mut table, mut form, chart) = match c.spec {
        Some(ComponentSpec::Table(ref spec)) => (Some(render_table(spec)), None, None),
        Some(ComponentSpec::Form(ref spec)) => (None, Some(render_form(spec)), None),
        Some(ComponentSpec::Chart(ref spec)) => (None, None, Some(render_chart(spec))),
        // A modeled-chart placement (`type: chart; chart: "name";`): the
        // payload lives on the model graph (the #577 ChartDefinition
        // plane) — resolving it against the chart registry is the
        // recorded ChartSpec/ChartDefinition unification deferral, so the
        // control stays inert here.
        Some(ComponentSpec::ChartRef(_)) => (None, None, None),
        None => (None, None, None),
    };
    // `.mox` `example` placeholders (issue #1048) on the hand-rolled form's
    // text-like inputs, from the bound entity's graph properties.
    if let Some(form) = form.as_mut()
        && let Some(entity) = c.entity.as_deref().filter(|e| !e.is_empty())
    {
        let props = ux_props_for_entity(db, config, entity).await;
        for field in &mut form.fields {
            field.placeholder_ts = super::render::input_placeholder_ts(
                &field.input_type,
                field.is_select || field.is_radio,
                props.get(&field.name),
            );
        }
    }

    // ux-rules fallback-table resolution (issue #300): only when the plane
    // is active — otherwise the ux context keys stay absent and the
    // rendered page is byte-identical. Field columns resolve through the
    // bound property's graph metadata (mirroring
    // `ifml_control_inference.rs`), then the shared Pass-1 + rule tier in
    // `crate::ux::plan`; lookup columns pin StatusCategory + chip above
    // both tiers; expression columns stay Text (the IFML AST carries no
    // return type).
    //
    // Issue #301 adds the collection layout: the plan for the bound entity
    // (resolved ONCE per generation, see `resolve_generation_ux`)
    // contributes a Timeline layout ONLY from an explicit matching
    // `[[collection]] display = "timeline"` rule. Plan output is reused
    // verbatim — never re-validated here.
    let (ux_list_columns, timeline) = match ux {
        Some(uxg) => {
            let rules = uxg.rules;
            let props =
                ux_props_for_entity(db, config, c.entity.as_deref().unwrap_or_default()).await;
            let status_field = c
                .entity
                .as_deref()
                .and_then(|entity| workflow_for_entity(config, entity))
                .map(|wf| wf.status_field);
            let status_field = status_field.as_deref();
            if let Some(table) = table.as_mut() {
                apply_table_ux(table, rules, &props, &c.fields_with_types, status_field);
            }
            let ux_list_columns = if c.spec.is_none() && c.component_type == "list" {
                c.fields
                    .iter()
                    .map(|field| RenderColumn {
                        label: field.clone(),
                        kind: "field".to_string(),
                        binding: field.clone(),
                        lookup: String::new(),
                        expr: String::new(),
                        ux: Some(resolve_column_ux(
                            rules,
                            "field",
                            field,
                            &props,
                            &c.fields_with_types,
                            status_field,
                        )),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let timeline = timeline_from_plan(
                uxg,
                c.entity.as_deref().unwrap_or_default(),
                rules,
                &props,
                &c.fields_with_types,
                status_field,
            );
            if let Some(payload) = &timeline
                && let Some(table) = table.as_mut()
            {
                table.layout = TableLayout::Timeline {
                    order_binding: payload.order_binding.clone(),
                    title_binding: payload.title_binding.clone(),
                    preview: payload.preview.clone(),
                };
            }
            (ux_list_columns, timeline)
        }
        None => (Vec::new(), None),
    };

    let kind = kind_of(c);
    let slot_role = component_role(c);
    // The mapped-component branch (and its `<h1>`) resolves through the
    // SHARED page-heading predicate (issue #808), so the markup and the
    // heading/assertion planes cannot disagree about what "mapped" means.
    let mapping =
        crate::ifml::page_heading::component_mapping(&vc.name, c, mappings).map(mapping_context);
    // Mapped components replace the fallback wholesale (issue #301): no
    // timeline layout, no row-actions menu — the mapped component owns its
    // presentation.
    let mut timeline = timeline;
    if mapping.is_some() {
        if let Some(table) = table.as_mut() {
            table.layout = TableLayout::Table;
        }
        timeline = None;
    }
    let events: Vec<RenderEvent> = c
        .events
        .iter()
        .map(|e| render_event(e, modal_targets))
        .collect();
    // IFML Pass-3 event tiering (issue #301): the first navigate event
    // stays inline (the row/item click handler, exactly as before);
    // additional secondary events disclose into the per-row actions menu.
    // Handler functions are emitted once per event regardless, so every
    // menu item calls the identical body its inline placement would.
    let row_menu_events = if ux.is_some() && mapping.is_none() && is_collection(c) {
        events
            .iter()
            .filter(|e| e.action_kind == "navigate")
            .skip(1)
            .map(|e| RenderRowMenuEvent {
                handler_name: e.handler_name.clone(),
                label: humanize_event_label(&e.event_type),
            })
            .collect()
    } else {
        Vec::new()
    };
    let event_props: Vec<String> = events
        .iter()
        .filter(|e| {
            e.action_kind == "navigate" && e.event_type != "submit" && e.event_type != "save"
        })
        .map(|e| format!("on{}={{{}}}", e.event_type, e.handler_name))
        .collect();

    let entity = c.entity.clone().unwrap_or_default();
    let api = match api_cache.get(&entity) {
        Some(resolved) => resolved.clone(),
        None => {
            let resolved = if entity.is_empty() {
                None
            } else {
                resolve_entity_api(db, config, &entity, api_version).await
            };
            api_cache.insert(entity.clone(), resolved.clone());
            resolved
        }
    };

    let mapped_fields = mapped_fields(c, table.as_ref(), form.as_ref(), chart.as_ref());

    let row_handler = if is_collection(c) {
        events
            .iter()
            .find(|e| e.action_kind == "navigate")
            .map(|e| e.handler_name.clone())
    } else {
        None
    };

    let submit = build_submit(c, api.as_ref(), id_param, &events);
    let submit_handler = submit.as_ref().map(|s| s.handler_name.clone());
    // Issue #559: IFML action events (`on request -> action("RequestFiling",
    // ...)`) render an action-control button POSTing the conventional
    // `{base}/{id}/actions/{op}` route. Gated on the component's API
    // surface + the view's id param — row-scoped op routes stay deferred.
    // Issue #767: a create-shaped service op is COLLECTION-level, and THIS
    // surface is item-addressed — a button bound to one would POST
    // `/{id}/actions/{op}` at a route that no longer exists (the #559
    // dead-button class). Skip those ops until the POM/action surface gains a
    // collection-add mode (the recorded #661 follow-up). A refusal here is
    // already a hard error in the validation pass, so swallowing it only
    // avoids a duplicate diagnostic.
    let entity_routes: Vec<crate::ddd::service_ops::ServiceOpRoute> = {
        let has_actions = events
            .iter()
            .any(|e| e.action_kind == "action" && !e.target.is_empty());
        match (c.entity.as_deref(), has_actions) {
            (Some(entity), true) => {
                let domain = db
                    .get_schema(entity)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|schema| schema.domain);
                match domain {
                    Some(domain) => crate::ddd::service_ops::routes_for_entity(
                        db,
                        config,
                        &domain,
                        entity,
                        &crate::ddd::service_ops::BodyRenderContext {
                            dto_casing,
                            ..Default::default()
                        },
                    )
                    .await
                    .unwrap_or_default(),
                    None => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    };
    // Issue #1107: a form whose action targets an aggregate child `add`
    // posts the nested collection route instead.
    let child_add = if is_form_component(c) {
        super::child_actions::child_add_binding(
            db,
            config,
            api_version,
            c,
            &vc.params,
            id_param,
            &entity_routes,
        )
        .await
    } else {
        None
    };
    let mut submit = submit;
    if let (Some(binding), Some(submit)) = (&child_add, submit.as_mut()) {
        submit.url_expr = binding.client_url();
        submit.method = "POST".to_string();
        submit.create_url_expr = None;
        submit.edit_param = None;
        submit.validation_only = false;
        submit.if_match = None;
        submit.child_add = Some(binding.clone());
    }
    let mut collection_level_ops: std::collections::HashSet<String> = entity_routes
        .iter()
        .filter(|route| {
            matches!(
                route.execution,
                crate::ddd::service_ops::ExecutionKind::Create { .. }
            )
        })
        // `.ifml` action targets are PascalCase while the modeled op is not
        // (`action("RegisterBook")` → `registerBook`), and the binding
        // convention is ASCII-case-insensitive — so the membership probe
        // normalizes both sides.
        .map(|route| action_target_key(&route.op_name))
        .collect();
    // The child-add action rides the form submit (issue #1107), never an
    // item-addressed button.
    if let Some(binding) = &child_add {
        collection_level_ops.insert(binding.op_snake.clone());
    }
    let action_buttons: Vec<RenderActionButton> = if api.is_some() && id_param.is_some() {
        events
            .iter()
            .filter(|e| {
                e.action_kind == "action"
                    && !e.target.is_empty()
                    && !collection_level_ops.contains(&codegraph_naming::to_snake_case(&e.target))
            })
            .map(|e| {
                let op_snake = codegraph_naming::to_snake_case(&e.target);
                let op_kebab = codegraph_naming::to_kebab_case(&e.target);
                RenderActionButton {
                    label: humanize_event_label(&e.target),
                    handler_name: format!("call_{}", op_snake),
                    testid: format!("{}-action-{}", c.name, op_kebab),
                    url_expr: format!(
                        "`{}/${{viewParams.{}}}/actions/{op_snake}`",
                        api.as_ref().expect("api checked").base_path,
                        id_param.as_ref().expect("id_param checked"),
                    ),
                    guard_ts: entity_routes
                        .iter()
                        .find(|route| action_target_key(&route.op_name) == op_snake)
                        .and_then(|route| route.client_guard.clone()),
                    caller_guard_ts: entity_routes
                        .iter()
                        .find(|route| action_target_key(&route.op_name) == op_snake)
                        .and_then(|route| route.client_caller_guard.clone()),
                    op: op_snake.clone(),
                    requires: e.requires.clone(),
                    remote_command: None,
                    gate_open: String::new(),
                    gate_close: String::new(),
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let submit_prop = submit_handler
        .as_ref()
        .map(|handler| format!("onsubmit={{{handler}}}"));
    let button_mapping = if mapping.is_none() {
        mappings.and_then(|m| {
            m.resolve_slot(
                &vc.name,
                &c.name,
                &c.component_type,
                &kind,
                Some(SemanticRole::ActionControl),
            )
        })
    } else {
        None
    };
    let (submit_button, buttons) = button_context(c, button_mapping, submit.as_ref(), &events);
    // Validation expressions carry model-authored quotes (`code != ""`);
    // emitted into a double-quoted HTML attribute they must be escaped or
    // the attribute terminates mid-expression (issue #468 W1b: the
    // ruleregistryeditor page did exactly that).
    let escape_attr = |s: String| s.replace('"', "&quot;");
    let data_validate = form.as_ref().map(|form| {
        escape_attr(
            form.fields
                .iter()
                .filter(|f| !f.data_validate.is_empty())
                .map(|f| f.data_validate.clone())
                .collect::<Vec<_>>()
                .join(" && "),
        )
    });
    let data_validate_message = form.as_ref().and_then(|form| {
        form.fields
            .iter()
            .find(|f| !f.data_validate.is_empty())
            .and_then(|f| f.message.clone())
            .map(escape_attr)
    });
    let data_prop = if is_collection(c) || chart.is_some() {
        "data={data.items}".to_string()
    } else if is_form_component(c) {
        "item={data.formData}".to_string()
    } else {
        "item={data.item}".to_string()
    };
    let fields_prop = format!(
        "fields={{[{}]}}",
        mapped_fields
            .iter()
            .map(|f| format!("'{f}'"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let machine = match c.entity.as_deref() {
        Some(entity) => machine_surface_for(db, config, entity).await,
        None => None,
    };
    let workflow = component_workflow(config, c, machine.as_ref());
    let form_state = is_form_component(c) && mapping.is_none();
    // TanStack form context (issue #580): typed, unmapped forms only —
    // mapped components replace the fallback wholesale and spec-less
    // forms keep the hand-rolled markup (zod needs typed fields).
    let tanstack_form = match (tanstack, form_state, c.spec.as_ref()) {
        (true, true, Some(ComponentSpec::Form(spec))) => {
            let props = if c.entity.as_deref().is_none_or(str::is_empty) {
                HashMap::new()
            } else {
                super::ux::ux_props_for_entity(db, config, c.entity.as_deref().unwrap_or_default())
                    .await
            };
            let js_name = sanitize_ident(&c.name);
            Some(super::render::render_form_tanstack(
                &c.name,
                &format!("{js_name}_form_state"),
                spec,
                &props,
                workflow.as_ref().map(|w| w.status_field.as_str()),
                dto_casing,
                mappings,
                &vc.name,
            ))
        }
        _ => None,
    };
    // The TanStack submit button must carry the SAME testid the POM's
    // selector resolution produces (mapping tier > action-control slot >
    // `{comp}-submit` fallback) — the specs drive the view through the
    // page class, so the page and the class cannot drift.
    let tanstack_form = tanstack_form.map(|mut t| {
        t.submit_testid =
            crate::ifml::selectors::ComponentSelectors::for_component(mappings, &vc.name, c)
                .submit
                .unwrap_or_else(|| format!("{}-submit", c.name));
        t
    });
    // The workflow status field is WORKFLOW-MANAGED: the create/update DTOs
    // exclude it and `deny_unknown_fields` (#539) rejects the key — the
    // typed submit payload must not carry it (the DDL default materializes
    // the initial state).
    let form_payload = if form_state {
        form_payload_block(
            c,
            form.as_ref(),
            workflow.as_ref().map(|w| w.status_field.as_str()),
            dto_casing,
        )
    } else {
        String::new()
    };

    PageComponentContext {
        name: c.name.clone(),
        js_name: sanitize_ident(&c.name),
        component_type: c.component_type.clone(),
        role: slot_role,
        entity,
        fields: c.fields.clone(),
        fields_with_types: c.fields_with_types.clone(),
        filter: c.filter.clone().unwrap_or_default(),
        mapped_fields,
        mapping,
        events,
        event_props,
        data_prop,
        fields_prop,
        submit_prop,
        data_validate,
        data_validate_message,
        api,
        id_param: id_param.map(str::to_string),
        row_handler,
        submit,
        submit_handler,
        submit_button,
        buttons,
        action_buttons,
        workflow,
        fetch_list: false,
        fetch_item: false,
        fetch_form: false,
        items_key: "items".to_string(),
        item_key: "item".to_string(),
        form_data_key: "formData".to_string(),
        remote_query: None,
        remote_refresh: None,
        await_block: String::new(),
        data_var: String::new(),
        workflow_live: None,
        transition_url_expr: None,
        remote_transition: None,
        submit_gate: ControlGateContext::default(),
        form_state,
        form_payload,
        in_container: false,
        show_heading: true,
        table,
        form,
        chart,
        tanstack: tanstack_form,
        ux_list_columns,
        timeline,
        row_menu_events,
    }
}

/// The component-await TS for one fetch claim (issue #571): the
/// `$derived(await …)` line the markup binds, awaiting the QUERY PROXY
/// DIRECTLY. Kit's proxy tracks its reactive promise — a single-flight
/// refresh (S4a) replaces it and the derived re-awaits. Wrapping the call
/// in an async `function` would detach that tracking (the wrapper's own
/// promise never changes), which the nightly gate caught as stale
/// post-transition badges. The auth-surface denial rides a `.catch`
/// helper — it reads the proxy's promise synchronously, so the tracking
/// survives; a 401/403 redirects to the denial target (#572).
#[allow(clippy::too_many_arguments)]
fn remote_await_block(
    js_name: &str,
    query: &str,
    fetch_list: bool,
    _fetch_item: bool,
    paginate: bool,
    id_param: Option<&str>,
    auth_surface: bool,
) -> String {
    let call = remote_query_call(query, fetch_list, paginate, id_param);
    let catch = if auth_surface {
        ".catch(on_denied)".to_string()
    } else {
        String::new()
    };
    let conditional = if !fetch_list {
        let p = id_param.unwrap_or_default();
        format!("viewParams.{p} ? ")
    } else {
        String::new()
    };
    let tail = if !fetch_list { " : undefined" } else { "" };
    format!("\tconst {js_name}_data = $derived({conditional}await {call}{catch}{tail});\n")
}

/// The call a component's remote query is awaited (and refreshed) with.
fn remote_query_call(
    query: &str,
    fetch_list: bool,
    paginate: bool,
    id_param: Option<&str>,
) -> String {
    if fetch_list {
        if paginate {
            format!(
                "{query}({{ page: page.url.searchParams.get('page') ?? '0', pageSize: page.url.searchParams.get('page_size') ?? '20' }})"
            )
        } else {
            format!("{query}()")
        }
    } else {
        let p = id_param.unwrap_or_default();
        format!("{query}(viewParams.{p})")
    }
}

/// The shared denial handler for the component-await plane (issue #571):
/// a 401/403 loader failure redirects to the denial target (#572);
/// anything else rethrows.
pub(super) fn remote_denial_helper(denial_target: &str) -> String {
    format!(
        "\tfunction on_denied(e: unknown): never {{\n\t\tconst status = (e as {{ status?: number }})?.status;\n\t\tif (status === 401 || status === 403) {{\n\t\t\tredirect(303, '{denial_target}');\n\t\t}}\n\t\tthrow e;\n\t}}\n"
    )
}

/// One component's load-fetch claim: the fetch flags plus the load-result
/// keys the component's data lands under. The FIRST claimant of a kind
/// keeps the bare key (`items`/`item`/`formData`) — byte-identical with
/// every pre-#574 view; SUBSEQUENT claimants of the same kind get a
/// js_name-prefixed key (`sidebar_items`) so a multi-component view can
/// fetch every component without colliding (issue #574 S4b).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct FetchClaim {
    pub fetch_list: bool,
    pub fetch_item: bool,
    pub fetch_form: bool,
    pub items_key: String,
    pub item_key: String,
    pub form_data_key: String,
}

impl FetchClaim {
    fn bare() -> Self {
        Self {
            fetch_list: false,
            fetch_item: false,
            fetch_form: false,
            items_key: "items".to_string(),
            item_key: "item".to_string(),
            form_data_key: "formData".to_string(),
        }
    }
}

/// Running view-level fetch state: which component kinds have already
/// claimed the load's fetch per kind (and how many times — the ordinal
/// drives the prefixed result keys).
#[derive(Default)]
pub(super) struct FetchState {
    list_count: usize,
    details_count: usize,
    form_count: usize,
}

impl FetchState {
    /// The load fetch claim for one component: EVERY api-backed component
    /// claims its kind (the pre-#574 first-wins gate left second
    /// components with no fetch at all — issue #574 S4b); details and
    /// form fetches additionally require an id param.
    pub(super) fn next(
        &mut self,
        is_list: bool,
        is_details: bool,
        is_form: bool,
        has_api: bool,
        id_param: Option<&str>,
        js_name: &str,
    ) -> FetchClaim {
        let mut claim = FetchClaim::bare();
        if has_api {
            if is_list {
                claim.fetch_list = true;
                self.list_count += 1;
                if self.list_count > 1 {
                    claim.items_key = format!("{js_name}_items");
                }
            } else if is_details && id_param.is_some() {
                claim.fetch_item = true;
                self.details_count += 1;
                if self.details_count > 1 {
                    claim.item_key = format!("{js_name}_item");
                }
            } else if is_form && id_param.is_some() {
                claim.fetch_form = true;
                self.form_count += 1;
                if self.form_count > 1 {
                    claim.form_data_key = format!("{js_name}_formData");
                }
            }
        }
        claim
    }
}

/// The one spelling an `.ifml` action target and a modeled op name are
/// compared by (issue #767 review): `.ifml` authors PascalCase targets
/// (`action("RegisterBook")`) while the modeled op is `registerBook`, and the
/// binding convention is ASCII-case-insensitive — so a raw set probe would
/// miss and re-emit a dead button.
pub(super) fn action_target_key(name: &str) -> String {
    codegraph_naming::to_snake_case(name)
}

#[cfg(test)]
mod action_target_key_tests {
    use super::action_target_key;

    #[test]
    fn ifml_pascal_case_targets_match_the_modeled_op_spelling() {
        assert_eq!(
            action_target_key("RegisterBook"),
            action_target_key("registerBook")
        );
        assert_eq!(action_target_key("Inspect"), action_target_key("inspect"));
        assert_ne!(
            action_target_key("RegisterBook"),
            action_target_key("ImportBook")
        );
    }
}
