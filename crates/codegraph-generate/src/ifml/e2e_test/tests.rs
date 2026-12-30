//! Generator unit tests (carried from the pre-split `e2e_test.rs`, #317).
//! Behavior pins (url-pattern helpers, fixture values, suffix cleanup
//! ordering, workflow-pin semantics) are unchanged; spec-content assertions
//! churn with the POM rewiring (specs now drive the emitted page classes
//! and carry zero raw testid construction).

use crate::project_config::DtoKeyCasing;
use codegraph_config::DomainConfig;
use codegraph_config::ux::Display;
use codegraph_core::mock::MockEngine;
use codegraph_core::types::{EnumValue, PropertyNode, SchemaNode};
use codegraph_type_contracts::RefClassificationKind;

use super::super::context::{IfmlComponent, IfmlViewContainer, ParameterDef};
use super::super::route_generator::RenderWorkflow;
use super::fixtures::{
    binding_value_pattern, entry_inner, escape_regex, js_literal_inner, js_value_for_type,
    url_pattern, url_pattern_with_dialog,
};
use super::render::{render_spec, render_ux_spec, ux_column_checks, ux_menu_event};
use super::spec_payload::{
    ClickThroughTest, Fixture, ModalCloseAssertions, RenderTest, UxCellFormat, UxChipCheck,
    UxColumnCheck, UxMenuCheck, UxTimelineCheck, UxViewTest, ViewTestSpec,
};
use crate::ux::plan::{UxPlanInput, build_ux_plan};
use std::collections::{BTreeMap, HashMap, HashSet};

#[test]
fn url_pattern_sorts_bindings_and_substitutes_expressions() {
    let mut binding = HashMap::new();
    binding.insert("region".to_string(), "\"eu\"".to_string());
    binding.insert("customerId".to_string(), "row.id".to_string());
    assert_eq!(
        url_pattern("/customerdetail", &binding),
        "/customerdetail\\?customerId=[^&]+&region=eu"
    );
    assert_eq!(
        url_pattern("/customerlist", &HashMap::new()),
        "/customerlist$"
    );
}

#[test]
fn url_pattern_with_dialog_appends_marker_last() {
    let mut binding = HashMap::new();
    binding.insert("customerId".to_string(), "row.id".to_string());
    assert_eq!(
        url_pattern_with_dialog("/customerdialog", &binding),
        "/customerdialog\\?customerId=[^&]+&dialog=open"
    );
    assert_eq!(
        url_pattern_with_dialog("/customerdialog", &HashMap::new()),
        "/customerdialog\\?dialog=open"
    );
}

#[test]
fn modal_click_through_renders_wrapper_and_close_assertions() {
    let spec = ViewTestSpec {
        view_name: "CustomerList".to_string(),
        label: "Customer Management".to_string(),
        route: "/customerlist".to_string(),
        render: None,
        click_throughs: vec![ClickThroughTest {
            title: "comp_grid_select navigates to CustomerDialog".to_string(),
            source_route: "/customerlist".to_string(),
            source_component: "grid".to_string(),
            target_view: "CustomerDialog".to_string(),
            row_testid: "grid-row".to_string(),
            fixture: Fixture {
                casing: DtoKeyCasing::default(),
                base_path: "/api/v1/sales/customer".to_string(),
                entries: vec![],
                deps: Vec::new(),
                gaps: Vec::new(),
            },
            target_pattern: "/customerdialog\\?dialog=open".to_string(),
            modal: Some(ModalCloseAssertions {
                wrapper_testid: "customer-modal".to_string(),
                close_testid: "customerdialog-modal-close".to_string(),
                back_pattern: "/customerlist$".to_string(),
            }),
        }],
        validations: Vec::new(),
        round_trips: Vec::new(),
        personas: Vec::new(),
        media_fields: Vec::new(),
    };

    let rendered = render_spec(&spec, true, false);
    // The flow (and its modal close) is a page-class method; the spec body
    // carries no raw testid construction (#317).
    assert!(
        rendered.contains("await ui.navigateToCustomerDialog();"),
        "{rendered}"
    );
    assert!(
        rendered.contains("await ui.closeCustomerDialogModal();"),
        "{rendered}"
    );
    assert!(!rendered.contains("getByTestId("), "{rendered}");
    assert!(!rendered.contains("waitForURL"), "{rendered}");
}

#[test]
fn binding_value_pattern_handles_literals_and_expressions() {
    assert_eq!(binding_value_pattern("\"eu\""), "eu");
    assert_eq!(binding_value_pattern("row.id"), "[^&]+");
    assert_eq!(binding_value_pattern("a.b(c)"), "[^&]+");
}

#[test]
fn escape_regex_escapes_metacharacters() {
    assert_eq!(escape_regex("/customer-detail"), "/customer-detail");
    assert_eq!(escape_regex("a.b*c"), "a\\.b\\*c");
}

#[test]
fn js_value_follows_rust_types() {
    assert_eq!(js_value_for_type("active", "bool"), "true");
    assert_eq!(js_value_for_type("age", "Option< i32 >"), "42");
    assert_eq!(js_value_for_type("age", "i32"), "42");
    assert_eq!(js_value_for_type("name", "String"), "'Test name'");
    assert_eq!(
        js_value_for_type("submittedAt", "Option< DateTime < Utc > >"),
        "'2024-01-15T10:30:00Z'"
    );
}

#[test]
fn spec_render_includes_all_test_kinds() {
    let spec = ViewTestSpec {
        view_name: "CustomerList".to_string(),
        label: "Customer Management".to_string(),
        route: "/customerlist".to_string(),
        render: Some(RenderTest {
            label: "Customer Management".to_string(),
            route: "/customerlist".to_string(),
            primary_testid: "grid-table".to_string(),
            assert_heading: true,
            nav_testid: Some("navigation-menu".to_string()),
            container_testid: Some("card".to_string()),
        }),
        click_throughs: vec![ClickThroughTest {
            title: "comp_grid_select navigates to CustomerDetail".to_string(),
            source_route: "/customerlist".to_string(),
            source_component: "grid".to_string(),
            target_view: "CustomerDetail".to_string(),
            row_testid: "grid-row".to_string(),
            fixture: Fixture {
                casing: DtoKeyCasing::default(),
                base_path: "/api/v1/sales/customer".to_string(),
                entries: vec![("name".to_string(), "'Test name'".to_string())],
                deps: Vec::new(),
                gaps: Vec::new(),
            },
            target_pattern: "/customerdetail\\?customerId=[^&]+".to_string(),
            modal: None,
        }],
        validations: Vec::new(),
        round_trips: Vec::new(),
        personas: Vec::new(),
        media_fields: Vec::new(),
    };

    let rendered = render_spec(&spec, true, false);
    assert!(rendered.contains("import { test, expect } from '@playwright/test';"));
    assert!(
        rendered.contains("import { CustomerListPage } from '../pages/customer-list-page';"),
        "{rendered}"
    );
    assert!(rendered.contains("test.describe('Customer Management'"));
    assert!(
        rendered.contains("const ui = new CustomerListPage(page);"),
        "{rendered}"
    );
    assert!(rendered.contains("await ui.open();"), "{rendered}");
    assert!(
        rendered.contains("await expect(ui.heading()).toBeVisible();"),
        "{rendered}"
    );
    assert!(
        rendered.contains("await expect(ui.primaryRoot()).toBeVisible();"),
        "{rendered}"
    );
    assert!(
        rendered.contains("await expect(ui.navRoot()).toBeVisible();"),
        "{rendered}"
    );
    assert!(
        rendered.contains("await expect(ui.containerRoot()).toBeVisible();"),
        "{rendered}"
    );
    assert!(rendered.contains("request.post(apiUrl('/api/v1/sales/customer')"));
    assert!(
        rendered.contains("await ui.navigateToCustomerDetail();"),
        "{rendered}"
    );
    assert!(!rendered.contains("getByTestId("), "{rendered}");
    assert!(rendered.ends_with("});\n"));
}

fn ux_test_fixture() -> UxViewTest {
    UxViewTest {
        component_name: "grid".to_string(),
        route: "/refundrequestlist".to_string(),
        fixture: Fixture {
            casing: DtoKeyCasing::default(),
            base_path: "/api/v1/refunds/refund-request".to_string(),
            entries: vec![
                ("title".to_string(), "'Test title'".to_string()),
                ("status".to_string(), "'draft'".to_string()),
                ("amount".to_string(), "42".to_string()),
                ("urgent".to_string(), "true".to_string()),
                (
                    "submittedAt".to_string(),
                    "'2024-01-15T10:30:00Z'".to_string(),
                ),
            ],
            deps: Vec::new(),
            gaps: Vec::new(),
        },
        table_testid: "grid-table".to_string(),
        row_testid: "grid-row".to_string(),
        chip_checks: vec![
            UxChipCheck {
                field: "status".to_string(),
                override_literal: Some("'draft'".to_string()),
                text: "draft".to_string(),
                variant: "secondary".to_string(),
            },
            UxChipCheck {
                field: "status".to_string(),
                override_literal: Some("'approved'".to_string()),
                text: "approved".to_string(),
                variant: "default".to_string(),
            },
        ],
        column_checks: vec![
            UxColumnCheck {
                header: Some("amount".to_string()),
                cell_index: 2,
                format: UxCellFormat::Money {
                    literal: "42".to_string(),
                },
                assert_right: true,
            },
            UxColumnCheck {
                header: None,
                cell_index: 4,
                format: UxCellFormat::Date {
                    literal: "2024-01-15T10:30:00Z".to_string(),
                },
                assert_right: false,
            },
        ],
        copy_check: None,
        menu: Some(UxMenuCheck {
            trigger_testid: "grid-actions".to_string(),
            menu_testid: "grid-actions-menu".to_string(),
            target_pattern: "/refundrequestdetail\\?id=[^&]+".to_string(),
        }),
        timeline: None,
        locale: "en-NZ".to_string(),
        money_options: "{ style: 'currency', currency: 'NZD' }".to_string(),
    }
}

#[test]
fn ux_spec_renders_chip_tone_and_intl_assertions() {
    let rendered = render_ux_spec("RefundRequestList", &ux_test_fixture());
    assert!(rendered.ends_with("});\n"), "{rendered}");
    // Pinned title prefixes — the gate's `ux` category matches these.
    assert!(
        rendered.contains("test('ux chips render with tone variants'"),
        "{rendered}"
    );
    assert!(
        rendered.contains("test('ux numeric columns align and format through Intl'"),
        "{rendered}"
    );
    assert!(
        rendered.contains("test('ux row actions open the overflow menu'"),
        "{rendered}"
    );
    // Fixture + in-spec Intl computation.
    assert!(
        rendered.contains("const UX_BASE = apiUrl('/api/v1/refunds/refund-request');"),
        "{rendered}"
    );
    assert!(
        rendered.contains("const UX_LOCALE = 'en-NZ';"),
        "{rendered}"
    );
    assert!(
        rendered.contains("const UX_MONEY_OPTS: Intl.NumberFormatOptions = { style: 'currency', currency: 'NZD' };"),
        "{rendered}"
    );
    assert!(
        rendered.contains("new Intl.NumberFormat(UX_LOCALE, UX_MONEY_OPTS)"),
        "{rendered}"
    );
    assert!(
        rendered.contains("new Intl.DateTimeFormat(UX_LOCALE, { dateStyle: 'medium' })"),
        "{rendered}"
    );
    // Balanced parens on the Intl text assertions (regression pin).
    assert!(
        rendered.contains("await expect(td).toHaveText(fmt.format(42));"),
        "{rendered}"
    );
    // Chip variant + visibility through the POM component object (#317).
    assert!(rendered.contains("ui.grid.chipFor('draft')"), "{rendered}");
    assert!(
        rendered.contains("toHaveAttribute('data-chip-variant', 'secondary')"),
        "{rendered}"
    );
    assert!(
        rendered.contains("toHaveAttribute('data-chip-variant', 'default')"),
        "{rendered}"
    );
    // Numeric alignment classes + nth cell addressing within the POM row.
    assert!(rendered.contains("toHaveClass(/text-right/)"), "{rendered}");
    assert!(
        rendered.contains("toHaveClass(/tabular-nums/)"),
        "{rendered}"
    );
    assert!(rendered.contains("row.locator('td').nth(2)"), "{rendered}");
    assert!(rendered.contains("row.locator('td').nth(4)"), "{rendered}");
    // Overflow menu open + first item navigation, through the kernel.
    assert!(
        rendered.contains("await ui.grid.openActions();"),
        "{rendered}"
    );
    assert!(
        rendered.contains("waitForURL(new RegExp('/refundrequestdetail\\\\?id=[^&]+'))"),
        "{rendered}"
    );
    // Zero raw testid construction in the spec body.
    assert!(!rendered.contains("getByTestId("), "{rendered}");
    assert!(!rendered.contains("data-testid="), "{rendered}");
}

#[test]
fn ux_spec_omits_absent_features_and_renders_timeline() {
    let mut test = ux_test_fixture();
    test.chip_checks.clear();
    test.column_checks.clear();
    test.menu = None;
    test.timeline = Some(UxTimelineCheck {
        root_testid: "grid-timeline".to_string(),
        item_testid: "grid-timeline-item".to_string(),
        order_literal: Some("2024-01-15T10:30:00Z".to_string()),
    });
    let rendered = render_ux_spec("RefundRequestList", &test);
    assert!(!rendered.contains("ux chips render"), "{rendered}");
    assert!(!rendered.contains("ux numeric columns"), "{rendered}");
    assert!(!rendered.contains("overflow menu"), "{rendered}");
    assert!(!rendered.contains("UX_MONEY_OPTS)"), "{rendered}");
    assert!(
        rendered.contains("test('ux timeline renders entries newest-first'"),
        "{rendered}"
    );
    assert!(rendered.contains("ui.grid.timelineItems()"), "{rendered}");
    assert!(
        rendered.contains("expect(times).toContain(fmt.format(new Date('2024-01-15T10:30:00Z')))"),
        "{rendered}"
    );
    assert!(
        rendered.contains("expect(parsed[i]).toBeLessThanOrEqual(parsed[i - 1]);"),
        "{rendered}"
    );
}

#[tokio::test]
async fn ux_spec_seeds_required_fk_parents_before_create() {
    // Schema-backed ChildType carries a REQUIRED entity-ref FK (`group` ->
    // GroupType). The ux spec must keep the view's spec AND seed the parent
    // row through the FixtureDep machinery before `createUxRow` posts — an
    // FK-less body would 422 on the required column (#551-family contract:
    // every emitted spec must run against the real API).
    fn dep_schema(title: &str, segment: &str) -> SchemaNode {
        SchemaNode {
            namespace: None,
            schema_id: format!("id:{title}"),
            title: title.to_string(),
            description: None,
            schema_type: "object".to_string(),
            classification: "entity".to_string(),
            access: None,
            annotations: None,
            domain: Some("hr".to_string()),
            rel_path: format!("{title}.json"),
            name: title.to_string(),
            table_name: Some(segment.to_string()),
            api_path_segment: segment.to_string(),
            parent_schema: None,
            is_entity: true,
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
        }
    }
    let mut title = ux_test_prop("title");
    title.is_required = true;
    let mut group = ux_test_prop("group");
    group.is_required = true;
    group.stores_key = true;
    group.ref_target = Some("hr/json/group.schema.json".to_string());
    group.classification_kind = Some(RefClassificationKind::EntityReference);
    let mut status = ux_test_prop("status");
    status.is_required = true;
    status.classification_kind = Some(RefClassificationKind::CodelistReference);
    status.ref_target = Some("codelist/RefundStatusCodeList.json".to_string());
    let engine = MockEngine::builder()
        .with_schema(dep_schema("GroupType", "group"))
        .with_properties(
            "GroupType",
            vec![{
                let mut name = ux_test_prop("name");
                name.is_required = true;
                name
            }],
        )
        .with_schema(dep_schema("ChildType", "child"))
        .with_properties("ChildType", vec![title, group, status])
        .build();
    let config: DomainConfig = toml::from_str(
        r#"
[domains.hr]
label = "HR"
schema_dir = "hr"
postgres_schema = "hr"
entities = ["GroupType", "ChildType"]
"#,
    )
    .unwrap();
    let rules = codegraph_config::builtin_ux_rules().unwrap().rules;
    let c = super::super::context::IfmlComponent {
        name: "grid".to_string(),
        component_type: "list".to_string(),
        mode: None,
        entity: Some("ChildType".to_string()),
        fields: vec!["title".to_string(), "status".to_string()],
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: None,
    };
    let vc = IfmlViewContainer {
        name: "ChildList".to_string(),
        label: None,
        is_xor: false,
        is_default: false,
        is_landmark: false,
        is_modal: false,
        conditional_expression: None,
        conditional_expr_json: None,
        roles: Vec::new(),
        requires: Vec::new(),
        params: Vec::new(),
        components: vec![c],
        events: Vec::new(),
        containers: Vec::new(),
    };
    // The chip column is what keeps the spec alive (a plan must produce at
    // least one check); built the same way the chip pin above builds one.
    let status_prop = {
        let mut prop = ux_test_prop("status");
        prop.classification_kind = Some(RefClassificationKind::CodelistReference);
        prop.ref_target = Some("codelist/RefundStatusCodeList.json".to_string());
        prop
    };
    let field = super::ux_plans::ux_ui_field(&status_prop);
    let plan = build_ux_plan(
        Some(&rules),
        &UxPlanInput {
            entity_title: "ChildType",
            fields: std::slice::from_ref(&field),
            prop_by_name: BTreeMap::from([("status", &status_prop)]),
            workflow_status_field: None,
            workflow_terminal_states: &[],
            has_soft_delete: false,
            user_pinned_list_order: false,
        },
    )
    .unwrap()
    .expect("codelist column planned");
    let plans = HashMap::from([("ChildType".to_string(), plan)]);
    let generator = super::IfmlE2eTestGenerator::new(
        std::path::Path::new("/tmp/codegraph-ws3-ux-deps"),
        "svelte",
    );
    let test = generator
        .build_view_ux_test(&engine, &config, "v1", &vc, &rules, &plans)
        .await
        .expect("a required-FK entity keeps its ux spec (dep-aware, not dropped)");
    assert!(
        !test.fixture.deps.is_empty(),
        "the required FK must seed a parent dep: {:?}",
        test.fixture.deps
    );
    assert_eq!(test.fixture.deps[0].base_path, "/api/v1/hr/group");
    assert!(
        test.fixture
            .entries
            .iter()
            .any(|(field, value)| field == "group_id" && value == "dep_0_id"),
        "the create body must wire the seeded parent id: {:?}",
        test.fixture.entries
    );
    let rendered = render_ux_spec("ChildList", &test);
    let dep_post = rendered
        .find("apiUrl('/api/v1/hr/group')")
        .expect("parent seed POST present");
    let create = rendered
        .find("await request.post(UX_BASE")
        .expect("createUxRow posts the row");
    assert!(
        dep_post < create,
        "the parent seed must run BEFORE the create:\n{rendered}"
    );
    // UX_DATA is a describe-level const: it must NOT carry the `dep_*_id`
    // placeholder (a module-level reference to a function-local binding is
    // a ReferenceError). The FK is wired inside createUxRow instead.
    assert!(
        rendered.contains("const UX_DATA = { 'title': 'Test title', 'status': 'Test status' };"),
        "UX_DATA must exclude the dep placeholder:\n{rendered}"
    );
    assert!(
        rendered.contains(
            "const response = await request.post(UX_BASE, { data: { ...UX_DATA, 'group_id': row_dep_0_id, ...overrides } });"
        ),
        "the create must wire the seeded id:\n{rendered}"
    );
}

#[test]
fn ux_menu_event_requires_a_second_navigate() {
    let navigate = |target: &str| super::super::context::IfmlEvent {
        name: String::new(),
        event_type: "select".to_string(),
        params: Vec::new(),
        requires: Vec::new(),
        action: super::super::context::IfmlAction::Navigate {
            target: target.to_string(),
            binding: HashMap::new(),
        },
    };
    let single = vec![navigate("Detail")];
    assert!(ux_menu_event(&single).is_none());
    let mut second = navigate("Review");
    second.event_type = "review".to_string();
    let pair = vec![navigate("Detail"), second];
    let menu = ux_menu_event(&pair).expect("second navigate discloses into the menu");
    match &menu.action {
        super::super::context::IfmlAction::Navigate { target, .. } => assert_eq!(target, "Review"),
        _ => panic!("expected a navigate action"),
    }
}

#[test]
fn ux_chip_checks_pin_the_workflow_status_to_the_initial_state() {
    fn schema(title: &str, is_codelist: bool) -> SchemaNode {
        SchemaNode {
            namespace: None,
            schema_id: format!("id:{title}"),
            title: title.to_string(),
            description: None,
            schema_type: "object".to_string(),
            classification: "entity".to_string(),
            access: None,
            annotations: None,
            domain: Some("refunds".to_string()),
            rel_path: format!("{title}.json"),
            name: title.to_string(),
            table_name: Some(codegraph_naming::to_snake_case(title)),
            api_path_segment: codegraph_naming::to_kebab_case(title),
            parent_schema: None,
            is_entity: !is_codelist,
            is_codelist,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
        }
    }

    let rules = codegraph_config::builtin_ux_rules().unwrap().rules;
    let mut status_prop = ux_test_prop("status");
    status_prop.classification_kind = Some(RefClassificationKind::CodelistReference);
    status_prop.ref_target = Some("codelist/RefundStatusCodeList.json".to_string());
    let field = super::ux_plans::ux_ui_field(&status_prop);
    let input = UxPlanInput {
        entity_title: "RefundRequest",
        fields: std::slice::from_ref(&field),
        prop_by_name: BTreeMap::from([("status", &status_prop)]),
        workflow_status_field: None,
        workflow_terminal_states: &[],
        has_soft_delete: false,
        user_pinned_list_order: false,
    };
    let plan = build_ux_plan(Some(&rules), &input)
        .unwrap()
        .expect("codelist column planned");
    assert!(
        matches!(plan.columns.get("status"), Some(col) if col.display == Display::Chip),
        "precondition: the codelist column resolves to a chip"
    );

    let c = super::super::context::IfmlComponent {
        name: "grid".to_string(),
        component_type: "list".to_string(),
        mode: None,
        entity: Some("RefundRequest".to_string()),
        fields: vec!["status".to_string()],
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: None,
    };
    let entries = vec![("status".to_string(), "'draft'".to_string())];
    let db = MockEngine::builder()
        .with_schema(schema("RefundRequestType", false))
        .with_properties("RefundRequestType", vec![status_prop])
        .with_schema(schema("RefundStatusCodeList", true))
        .with_enum_values(
            "RefundStatusCodeList",
            vec![
                EnumValue {
                    value: "draft".to_string(),
                    display_name: None,
                    sort_order: 0,
                },
                EnumValue {
                    value: "approved".to_string(),
                    display_name: None,
                    sort_order: 1,
                },
            ],
        )
        .build();

    // Control: without a workflow the codelist chip is exercised with
    // distinct expected variants and per-check overrides.
    let config = heading_test_config();
    let control = futures::executor::block_on(super::render::ux_chip_checks(
        &db, &config, &c, &plan, &entries, None,
    ));
    assert!(
        control.len() >= 2 && control.iter().all(|check| check.override_literal.is_some()),
        "control: the codelist chip column is exercised with overrides without a workflow"
    );
    // With a workflow the status column pins ONE check to the initial
    // state, WITHOUT an override (issue #311): the create payload cannot
    // set the status field, and the DDL default materializes it, so the
    // created row's chip shows the initial state and its tone variant.
    let workflow = RenderWorkflow {
        machine: None,
        status_field: "status".to_string(),
        states: vec!["draft".to_string(), "approved".to_string()],
        terminal_states: vec!["approved".to_string()],
        initial_state: "draft".to_string(),
        transition_map: Default::default(),
        generate_action_endpoints: true,
        transitions: Vec::new(),
        badge_html: String::new(),
        each: false,
    };
    let pinned = futures::executor::block_on(super::render::ux_chip_checks(
        &db,
        &config,
        &c,
        &plan,
        &entries,
        Some(&workflow),
    ));
    assert_eq!(pinned.len(), 1, "one initial-state chip check: {pinned:?}");
    let check = &pinned[0];
    assert_eq!(check.field, "status");
    assert_eq!(check.text, "draft");
    assert_eq!(check.override_literal, None);
    assert_eq!(
        check.variant,
        control
            .iter()
            .find(|chk| chk.text == "draft")
            .map(|chk| chk.variant.as_str())
            .unwrap_or_default(),
        "the pinned variant is the same ToneMap lookup the override path uses"
    );
}

fn ux_test_prop(name: &str) -> PropertyNode {
    PropertyNode {
        name: name.to_string(),
        prop_type: "string".into(),
        description: None,
        format: None,
        is_required: false,
        is_nullable: false,
        is_id: false,
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling("TEXT", "String"),
        stores_key: false,
        open_end: false,
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        render_strategy: "scalar".into(),
        ref_target: None,
        classification: None,
        projection: None,
        classification_kind: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
    }
}

#[test]
fn ux_column_checks_pin_dimensions_and_alignment() {
    let rules = codegraph_config::parse_ux_rules_str(
        "[[column]]\nname_pattern = \"amount\"\ndimension = \"money\"\n",
    )
    .unwrap()
    .rules;
    let c = super::super::context::IfmlComponent {
        name: "grid".to_string(),
        component_type: "list".to_string(),
        mode: None,
        entity: Some("RefundRequest".to_string()),
        fields: vec!["title".to_string(), "amount".to_string()],
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: None,
    };
    let field = crate::ui::page::UiField {
        name: "amount".to_string(),
        label: String::new(),
        ts_type: "number".to_string(),
        input_type: String::new(),
        is_required: false,
        is_array: false,
        is_entity_ref: false,
        is_immutable: false,
        is_codelist: false,
        is_range: false,
        codelist_values: Vec::new(),
        description: String::new(),
        pg_type: "BIGINT".to_string(),
        open_end: false,
        ref_api_path: None,
        structured_sub_fields: Vec::new(),
        nested_type_name: None,
        collection: Default::default(),
        placeholder_ts: String::new(),
    };
    let input = UxPlanInput {
        entity_title: "RefundRequest",
        fields: std::slice::from_ref(&field),
        prop_by_name: BTreeMap::new(),
        workflow_status_field: None,
        workflow_terminal_states: &[],
        has_soft_delete: false,
        user_pinned_list_order: false,
    };
    let plan = build_ux_plan(Some(&rules), &input)
        .unwrap()
        .expect("rules on → plan");
    let checks = ux_column_checks(&c, &plan, &[("amount".to_string(), "42".to_string())]);
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].cell_index, 1);
    assert_eq!(checks[0].header.as_deref(), Some("amount"));
    assert!(checks[0].assert_right);
    assert!(matches!(checks[0].format, UxCellFormat::Money { .. }));
}

#[test]
fn stale_cleanup_removes_ux_specs_by_suffix() {
    // Mirrors the suffix ordering in generate(): ux specs must be
    // matched BEFORE the generic `.spec.ts` fallback or active ux files
    // would be deleted as stale plain specs.
    let name = "refund-request-list.ux.spec.ts";
    assert!(name.strip_suffix(".workflow.spec.ts").is_none());
    assert!(name.strip_suffix(".ux.spec.ts").is_some());
    let plain = "refund-request-list.spec.ts";
    assert!(plain.strip_suffix(".ux.spec.ts").is_none());
    assert!(plain.strip_suffix(".workflow.spec.ts").is_none());
}

#[test]
fn pom_denied_redirect_has_explicit_timeout() {
    let pom = super::pom::ViewPom {
        view_name: "CustomerList".to_string(),
        class_name: "CustomerListPage".to_string(),
        route: "/customerlist".to_string(),
        denial_target: Some("/access-denied".to_string()),
        ..Default::default()
    };
    let rendered = super::pom_render::render_pom_page(&pom);
    let body = rendered
        .split_once("  async expectDenied(): Promise<void> {\n")
        .expect("denial helper must be emitted")
        .1
        .split_once("\n  }\n")
        .expect("denial helper must end")
        .0;
    let waits: Vec<_> = body
        .lines()
        .filter(|line| line.contains("waitForURL("))
        .collect();
    assert_eq!(
        waits,
        ["    await this.page.waitForURL('/access-denied', { timeout: 5000 });"],
        "{rendered}"
    );
}

#[test]
fn pom_page_imports_resolve_to_emitted_kernel_files() {
    // The gate caught this class of bug (#318): a page class importing
    // `./support/pom` while the kernel emits `base-page.ts`/`ux-table.ts`
    // typechecks NOWHERE (svelte-check fails, Playwright cannot transpile).
    // Pin the contract structurally: every relative `./support/…` import
    // specifier in an emitted page class must resolve, as
    // `tests/pages/support/<name>.ts`, to a file in the SAME emission set.
    use super::super::context::{IfmlComponent, IfmlViewContainer};
    use super::pom::pom_file_set;
    use codegraph_config::ux::UxRules;

    let view = || IfmlViewContainer {
        name: "CustomerList".to_string(),
        label: Some("Customer Management".to_string()),
        is_xor: false,
        is_default: false,
        is_landmark: false,
        is_modal: false,
        conditional_expr_json: None,
        conditional_expression: None,
        roles: Vec::new(),
        requires: Vec::new(),
        params: Vec::new(),
        components: vec![IfmlComponent {
            name: "grid".to_string(),
            component_type: "list".to_string(),
            mode: None,
            entity: Some("Customer".to_string()),
            fields: vec!["name".to_string()],
            fields_with_types: Vec::new(),
            filter: None,
            properties: HashMap::new(),
            events: Vec::new(),
            parts: Vec::new(),
            spec: None,
        }],
        events: Vec::new(),
        containers: Vec::new(),
    };
    let config: DomainConfig = toml::from_str(
        r#"
[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = []
"#,
    )
    .unwrap();

    for (label, rules) in [
        ("no-ux-rules", None),
        ("ux-rules-on", Some(UxRules::default())),
    ] {
        let pom = super::pom::build_view_pom(
            &config,
            None,
            &view(),
            None,
            rules.as_ref(),
            &HashMap::new(),
            false,
            &[],
            Vec::new(),
            &HashSet::new(),
        );
        let files = pom_file_set(&[("customer-list", &pom)]);
        let paths: Vec<String> = files
            .iter()
            .map(|(p, _)| p.to_string_lossy().into_owned())
            .collect();
        for (path, content) in &files {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with("-page.ts") {
                continue;
            }
            for (at, _) in content.match_indices("from './support/") {
                let rest = &content[at + "from './support/".len()..];
                let module = rest.split('\'').next().unwrap_or("");
                assert!(!module.is_empty(), "{label}: empty support import");
                let resolved = format!("tests/pages/support/{module}.ts");
                assert!(
                    paths.iter().any(|p| p == &resolved),
                    "{label}: {name} imports './support/{module}' but the emission set \
                     carries no {resolved}: {paths:?}"
                );
            }
        }
        // The kernel files themselves are always in the set.
        assert!(
            paths.contains(&"tests/pages/support/base-page.ts".to_string()),
            "{label}: kernel base-page.ts missing: {paths:?}"
        );
        assert!(
            paths.contains(&"tests/pages/support/ux-table.ts".to_string()),
            "{label}: kernel ux-table.ts missing: {paths:?}"
        );
    }
}

#[test]
fn js_literal_inner_strips_quotes() {
    assert_eq!(js_literal_inner("'draft'"), "draft");
    assert_eq!(js_literal_inner("42"), "42");
    assert_eq!(js_literal_inner("true"), "true");
    assert_eq!(
        entry_inner(&[("a".into(), "'x y'".into())], "a"),
        Some("x y".into())
    );
    assert_eq!(entry_inner(&[("a".into(), "''".into())], "a"), None);
}

#[test]
fn view_journey_spec_walks_hops_and_arrivals() {
    use super::fixtures::view_route;
    use super::spec_payload::{JourneyHop, JourneyHopKind, JourneyPath, JourneyStep, ViewJourney};

    let hop = |target: &str| JourneyHop {
        source_component: "grid".to_string(),
        kind: JourneyHopKind::Row,
        target_view: target.to_string(),
        target_pattern: format!("{}$", escape_regex(&view_route(target))),
        seed: Some(Fixture {
            casing: DtoKeyCasing::default(),
            base_path: "/api/v1/sales/customer".to_string(),
            entries: vec![("name".to_string(), "'Test name'".to_string())],
            deps: Vec::new(),
            gaps: Vec::new(),
        }),
        fills: Vec::new(),
    };
    let journey = ViewJourney {
        view_name: "CustomerList".to_string(),
        label: "Customer Management".to_string(),
        persona: Some("admin".to_string()),
        open_param: None,
        open_seed: None,
        seeds: vec![Fixture {
            casing: DtoKeyCasing::default(),
            base_path: "/api/v1/sales/customer".to_string(),
            entries: vec![("name".to_string(), "'Test name'".to_string())],
            deps: Vec::new(),
            gaps: Vec::new(),
        }],
        paths: vec![JourneyPath {
            views: vec![
                "CustomerList".to_string(),
                "CustomerDetail".to_string(),
                "CustomerEdit".to_string(),
            ],
            steps: vec![
                JourneyStep {
                    method: "journeyToCustomerDetail".to_string(),
                    hop: hop("CustomerDetail"),
                    arrival: true,
                    arrival_heading: false,
                    target_steps: Vec::new(),
                },
                JourneyStep {
                    method: "journeyToCustomerEdit".to_string(),
                    hop: hop("CustomerEdit"),
                    arrival: false,
                    arrival_heading: false,
                    target_steps: vec!["Plan".to_string()],
                },
            ],
        }],
    };

    let rendered = super::auth::render_view_journey(&journey, "../e2e/personas");
    assert!(
        rendered.contains("import { apiKeyFor, asPersona, admin } from '../e2e/personas';")
            && rendered.contains("import { apiUrl } from '../pages/support/api';"),
    );
    assert!(rendered.contains("asPersona(admin);"));
    assert!(rendered.contains("test('journey: CustomerList → CustomerDetail → CustomerEdit'"));
    // Seeds + open through the source page class.
    assert!(
        rendered.contains("const rowSeed0 = await request.post(apiUrl('/api/v1/sales/customer')")
    );
    assert!(rendered.contains("let ui = new CustomerListPage(page);"));
    assert!(rendered.contains("await ui.open();"));
    // Hop 1: drive + assert URL + arrival surface.
    assert!(rendered.contains("await ui.journeyToCustomerDetail();"));
    assert!(rendered.contains("await expect(page).toHaveURL(new RegExp('/customerdetail$'));"));
    assert!(rendered.contains("const customer_detail = new CustomerDetailPage(page);"));
    assert!(rendered.contains("await expect(customer_detail.primaryRoot()).toBeVisible();"));
    // Hop 2 departs from the CURRENT view — ui rebinds, and the xor target
    // asserts its wizard steps.
    assert!(rendered.contains("ui = new CustomerDetailPage(page);"));
    assert!(rendered.contains("await ui.journeyToCustomerEdit();"));
    assert!(rendered.contains("await expect(customer_edit.step('Plan')).toBeVisible();"));
    // Zero raw testids in the spec body.
    assert!(!rendered.contains("getByTestId("), "{rendered}");
}

#[test]
fn auth_spec_renders_gating_family_and_skip_comment() {
    use super::spec_payload::PersonaTest;

    let personas = |permitted: bool| PersonaTest {
        actor: if permitted { "Admin" } else { "Agent" }.to_string(),
        permitted,
        route: "/reviewqueue".to_string(),
        label: "Review Queue".to_string(),
        assert_heading: true,
        primary_testid: None,
        denial_target: "/requestlist".to_string(),
        capabilities: None,
        control_testid: None,
        control_component: None,
    };
    let spec = |personas: Vec<PersonaTest>, gate: bool| super::auth::AuthTestSpec {
        view_name: "ReviewQueue".to_string(),
        label: "Review Queue".to_string(),
        denial_presentation: true,
        required_capabilities: vec!["ApproveRequest".to_string()],
        gate: gate.then_some(super::auth::GatePlan {
            denied: personas
                .iter()
                .filter(|p| !p.permitted)
                .map(|p| (super::auth::persona_id(&p.actor), p.actor.clone()))
                .collect(),
        }),
        personas,
        open_param: None,
        open_seed: None,
    };

    // Differing access: the gating describe drives the denied persona.
    let rendered = super::auth::render_auth_spec(
        &spec(vec![personas(true), personas(false)], true),
        "../e2e/personas",
    );
    assert!(
        rendered.contains("test.describe('Review Queue gated from agent'"),
        "{rendered}"
    );
    assert!(rendered.contains("asPersona(agent);"));
    assert!(rendered.contains("await ui.expectDenied();"));
    assert!(rendered.contains(
        "await ui.expectDeniedPresentation('actor Agent is denied — ApproveRequest gating');"
    ));

    // No differing access: the skip comment, never a gating describe.
    let skipped =
        super::auth::render_auth_spec(&spec(vec![personas(true)], false), "../e2e/personas");
    assert!(
        skipped.contains("Gating coverage (issue #468 W5) skipped"),
        "{skipped}"
    );
    assert!(!skipped.contains("gated from"));
}

#[test]
fn pom_primary_root_scopes_through_the_view_wrapper() {
    use super::pom::{ViewPom, build_view_pom};
    use super::pom_render::render_pom_page;
    use codegraph_config::ux::UxRules;

    let vc = IfmlViewContainer {
        name: "AdminConsole".to_string(),
        label: None,
        is_xor: false,
        is_default: false,
        is_landmark: false,
        is_modal: false,
        conditional_expression: None,
        conditional_expr_json: None,
        roles: Vec::new(),
        requires: Vec::new(),
        params: Vec::new(),
        components: vec![],
        events: Vec::new(),
        containers: Vec::new(),
    };
    let config: DomainConfig = toml::from_str(
        r#"
[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = ["CustomerType"]
"#,
    )
    .unwrap();
    let pom: ViewPom = build_view_pom(
        &config,
        None,
        &vc,
        None,
        Some(&UxRules::default()),
        &std::collections::HashMap::new(),
        true,
        &[],
        Vec::new(),
        &std::collections::HashSet::new(),
    );
    // The plan carries no components — inject the primary root the way the
    // assembler does for mapped details views.
    let mut pom = pom;
    pom.primary_root = Some("card".to_string());
    pom.auth_enabled = true;
    pom.denial_target = Some("/helpmodal".to_string());
    let rendered = render_pom_page(&pom);
    assert!(
        rendered.contains(
            "return this.page.locator('[data-view=\"adminconsole\"]').getByTestId('card');"
        ),
        "the primary root must scope through the view wrapper:\n{rendered}"
    );

    // Auth off: unscoped (the wrapper is not emitted).
    let mut pom_off = pom;
    pom_off.auth_enabled = false;
    let rendered_off = render_pom_page(&pom_off);
    assert!(
        rendered_off.contains("return this.page.getByTestId('card');"),
        "{rendered_off}"
    );
}

#[test]
fn detail_auth_specs_are_seeded_or_explicitly_omitted() {
    let list_vc = auth_vc("RequestList", vec!["Admin".to_string()], Vec::new());
    let detail_vc = auth_vc(
        "RequestForm",
        vec!["Admin".to_string()],
        vec![ParameterDef {
            name: "id".to_string(),
            type_ref: "Uuid".to_string(),
            default: None,
        }],
    );
    let spec = ViewTestSpec {
        view_name: "RequestList".to_string(),
        label: "Requests".to_string(),
        route: "/requestlist".to_string(),
        render: None,
        click_throughs: Vec::new(),
        validations: Vec::new(),
        round_trips: Vec::new(),
        personas: Vec::new(),
        media_fields: Vec::new(),
    };
    let pom = super::pom::ViewPom {
        denial_target: Some("/".to_string()),
        ..Default::default()
    };
    assert!(
        super::auth::build_auth_spec(&list_vc, &spec, &pom, None).is_some(),
        "an unparam'd guarded view keeps its auth spec"
    );
    assert!(
        super::auth::build_auth_spec(&detail_vc, &spec, &pom, None).is_none(),
        "an unseeded detail/edit route is omitted (and recorded in the manifest)"
    );
    let seed = Fixture {
        base_path: "/api/v1/sales/request".to_string(),
        entries: vec![("title".to_string(), "'Test title'".to_string())],
        casing: DtoKeyCasing::default(),
        deps: Vec::new(),
        gaps: Vec::new(),
    };
    let seeded = super::auth::build_auth_spec(
        &detail_vc,
        &spec,
        &pom,
        Some((Some("id".to_string()), Some(seed))),
    )
    .expect("a seeded detail route keeps its auth spec");
    assert_eq!(seeded.open_param.as_deref(), Some("id"));
    assert!(seeded.open_seed.is_some());
}

fn auth_vc(name: &str, roles: Vec<String>, params: Vec<ParameterDef>) -> IfmlViewContainer {
    IfmlViewContainer {
        name: name.to_string(),
        label: Some(name.to_string()),
        is_xor: false,
        is_default: false,
        is_landmark: false,
        is_modal: false,
        conditional_expression: None,
        conditional_expr_json: None,
        roles,
        requires: Vec::new(),
        params,
        components: Vec::new(),
        events: Vec::new(),
        containers: Vec::new(),
    }
}

// ── WS6: action POM surface + action spec family ────────────────────────────

#[test]
fn action_plan_renders_pom_action_methods() {
    use super::pom::{PomAction, ViewPom};
    use super::pom_render::render_pom_page;

    let mut pom = ViewPom {
        view_name: "RefundRequestDetail".to_string(),
        class_name: "RefundRequestDetailPage".to_string(),
        route: "/refundrequestdetail".to_string(),
        ..Default::default()
    };
    pom.actions.push(PomAction {
        component: "info".to_string(),
        pascal: "Info".to_string(),
        op_snake: "escalate".to_string(),
        op_kebab: "escalate".to_string(),
        collection: None,
    });

    let rendered = render_pom_page(&pom);
    // The button accessor names the #559 testid, the click method drives it,
    // and the shared error span carries accessor + expect helper.
    assert!(
        rendered.contains("infoActionEscalate(): Locator"),
        "button accessor missing:\n{rendered}"
    );
    assert!(
        rendered.contains("return this.page.getByTestId('info-action-escalate');"),
        "{rendered}"
    );
    assert!(
        rendered.contains("async actionInfoEscalate(): Promise<void>"),
        "click method missing:\n{rendered}"
    );
    // Issue #809: the click waits out hydration first — a control replaced
    // under the cursor is Playwright's "element was detached from the DOM,
    // retrying" loop.
    let click_body = rendered
        .split("async actionInfoEscalate(): Promise<void> {")
        .nth(1)
        .expect("click body");
    let click_body = click_body.split("\n  }").next().unwrap_or_default();
    assert!(
        click_body.contains("waitForSelector('body.hydrated'"),
        "the action drive must wait out hydration:\n{rendered}"
    );
    assert!(
        click_body.contains("this.infoActionEscalate().click()"),
        "{rendered}"
    );
    assert!(
        rendered.contains("infoActionError(): Locator"),
        "error-span accessor missing:\n{rendered}"
    );
    assert!(
        rendered.contains("async expectInfoActionError(text: string): Promise<void>"),
        "error expect helper missing:\n{rendered}"
    );

    // No actions ⇒ no action surface (payload gating, byte-identical
    // flag-off): the same page class renders nothing action-shaped.
    let mut bare = pom;
    bare.actions.clear();
    let rendered_bare = render_pom_page(&bare);
    assert!(
        !rendered_bare.contains("Action"),
        "action surface must be payload-gated:\n{rendered_bare}"
    );
}

#[test]
fn action_spec_renders_legs_through_the_pom() {
    use super::spec_payload::{ActionAct, ActionActKind, ActionSpec, ActionTest};

    let spec = ActionSpec {
        view_name: "RefundRequestDetail".to_string(),
        label: "Refund Request".to_string(),
        route: "/refundrequestdetail".to_string(),
        id_param: Some("id".to_string()),
        persona: None,
        tests: vec![ActionTest {
            title: "action escalate on info: 200 then 409".to_string(),
            component: "info".to_string(),
            op_snake: "escalate".to_string(),
            fixture: Fixture {
                casing: DtoKeyCasing::default(),
                base_path: "/api/v1/refunds/refund_request".to_string(),
                entries: vec![
                    ("title".to_string(), "'Seed title'".to_string()),
                    ("escalation".to_string(), "'none'".to_string()),
                ],
                deps: Vec::new(),
                gaps: Vec::new(),
            },
            acts: vec![
                ActionAct {
                    kind: ActionActKind::Ok,
                    round_trip: Some(("escalation".to_string(), "escalated".to_string())),
                },
                ActionAct {
                    kind: ActionActKind::Conflict,
                    round_trip: None,
                },
            ],
            collection_add: None,
            client_guarded: false,
        }],
    };

    let rendered = render_spec_action(&spec);
    assert!(
        rendered.contains("test('action escalate on info: 200 then 409'"),
        "leg statuses must ride the title:\n{rendered}"
    );
    assert!(
        rendered.contains("await ui.actionInfoEscalate();"),
        "legs drive the POM click method:\n{rendered}"
    );
    assert!(
        rendered.contains(
            "await ui.expectInfoActionError('has no transition from the current state');"
        ),
        "the conflict leg asserts the server's message through the POM:\n{rendered}"
    );
    assert!(
        rendered.contains("await expect(ui.infoActionError()).toHaveCount(0);"),
        "the ok leg asserts the error span absent:\n{rendered}"
    );
    assert!(
        rendered.contains("(persisted.data ?? persisted).escalation")
            && rendered.contains("}).toBe('escalated');"),
        "the ok leg round-trips the mutated field:\n{rendered}"
    );
    // Zero raw testid construction in the spec body (the POM contract).
    assert!(
        !rendered.contains("getByTestId("),
        "spec bodies must not carry raw testids:\n{rendered}"
    );
}

fn render_spec_action(spec: &super::spec_payload::ActionSpec) -> String {
    super::render::render_action_spec(spec, "./support/personas")
}

// ── Issue #809: guarded action views seed the persona ───────────────────────

/// An action spec for a GUARDED view binds the permitted persona at describe
/// scope: the view's client-side guard denies a sessionless context and
/// redirects to the denial target — the redirect races the action click and
/// Playwright reports "element was detached from the DOM, retrying" until
/// the timeout (issue #809). The persona also authenticates the spec's
/// fixture seeds (the `request` fixture inherits `asPersona`'s headers).
///
/// The unguarded shape stays byte-identical: no import, no `asPersona`.
#[test]
fn guarded_action_specs_seed_the_permitted_persona() {
    use super::spec_payload::{ActionAct, ActionActKind, ActionSpec, ActionTest};

    let base = |persona: Option<&str>| ActionSpec {
        view_name: "PositionDetail".to_string(),
        label: "Position Detail".to_string(),
        route: "/positiondetail".to_string(),
        id_param: Some("positionId".to_string()),
        persona: persona.map(str::to_string),
        tests: vec![ActionTest {
            title: "action activate_position on position: 200 then 403".to_string(),
            component: "position".to_string(),
            op_snake: "activate_position".to_string(),
            fixture: Fixture {
                casing: DtoKeyCasing::default(),
                base_path: "/api/v1/core/position".to_string(),
                entries: vec![("title".to_string(), "'Seed title'".to_string())],
                deps: Vec::new(),
                gaps: Vec::new(),
            },
            acts: vec![
                ActionAct {
                    kind: ActionActKind::Ok,
                    round_trip: None,
                },
                ActionAct {
                    kind: ActionActKind::Forbidden,
                    round_trip: None,
                },
            ],
            collection_add: None,
            client_guarded: false,
        }],
    };

    let guarded = super::render::render_action_spec(&base(Some("hrAdmin")), "./support/personas");
    assert!(
        guarded.contains("import { asPersona, hrAdmin } from './support/personas';"),
        "a guarded action spec must import the persona + asPersona (issue #809):\n{guarded}"
    );
    assert!(
        guarded.contains("asPersona(hrAdmin);"),
        "the describe must bind the permitted persona before the tests:\n{guarded}"
    );

    let unguarded = super::render::render_action_spec(&base(None), "./support/personas");
    assert!(
        !unguarded.contains("asPersona") && !unguarded.contains("personas"),
        "an unguarded action spec must not gain persona scaffolding:\n{unguarded}"
    );
}

// ── Issue #692: the collection-add POM method + action legs ─────────────────

/// The planner's collection-add legs are SOUND: a lowered `ChildOp add`
/// plans exactly `[200, 404]` — the created id is capturable under the
/// seeded parent, and a bogus parent provably answers 404 through the
/// parent load (never a guessed status).
#[tokio::test]
async fn collection_add_plans_ok_then_not_found_legs() {
    use super::spec_payload::ActionActKind;

    let db = MockEngine::builder().build();
    let route = crate::ddd::service_ops::ServiceOpRoute {
        all_in: false,
        decide_block: String::new(),
        service: "PayRunType".to_string(),
        op_name: "addLine".to_string(),
        snake: "add_line".to_string(),
        fn_name: "service_op_add_line".to_string(),
        capabilities: Vec::new(),
        authorize_fn: None,
        execution: crate::ddd::service_ops::ExecutionKind::ChildOp {
            action: crate::ddd::service_ops::ChildAction::Add,
            feature: "lines".to_string(),
            child_class: "payroll.PayRunLineType".to_string(),
            read_back: true,
            parent_load: None,
            payload: None,
            root_guard: None,
        },
        record_load: false,
        record_unread: false,
        authorize_async: false,
        authorize_unit: false,
        self_guard_block: String::new(),
        separation: None,
        client_guard: None,
        client_caller_guard: None,
        api_key: Default::default(),
        injected_guard: None,
        invariant_block: None,
        throws: Vec::new(),
        raise_responses: Vec::new(),
        create_guard_block: String::new(),
        create_invariant_block: String::new(),
        render_facts: Default::default(),
        execution_block: String::new(),
        publish_arg: None,
        decision_calls: Vec::new(),
        gather: None,
        composite_step: false,
        exec_in_block: String::new(),
        in_block: String::new(),
        job_fns: String::new(),
        doc: Default::default(),
    };
    let legs = super::assembly::plan_action_legs(&db, "PayRunLineType", &route).await;
    let kinds: Vec<ActionActKind> = legs.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(
        kinds,
        vec![ActionActKind::Ok, ActionActKind::NotFound],
        "the collection add must plan the ok leg and the bogus-parent 404 leg"
    );
    assert_eq!(ActionActKind::NotFound.status(), "404");
}

/// The POM gains a collection-add method (`add{Child}(payload, parentId)`)
/// that POSTs the child payload to the COLLECTION route through
/// `page.request` — alongside (never instead of) the item-addressed button
/// methods, which render unchanged.
#[test]
fn collection_add_renders_a_pom_method_posting_the_collection_route() {
    use super::pom::{PomAction, ViewPom};
    use super::pom_render::render_pom_page;

    let mut pom = ViewPom {
        view_name: "PayRunLineDetail".to_string(),
        class_name: "PayRunLineDetailPage".to_string(),
        route: "/payrunlinedetail".to_string(),
        ..Default::default()
    };
    pom.actions.push(PomAction {
        component: "lines".to_string(),
        pascal: "Lines".to_string(),
        op_snake: "add_line".to_string(),
        op_kebab: "add_line".to_string(),
        collection: Some(super::pom::PomCollectionAdd {
            method: "addPayRunLine".to_string(),
            route_expr:
                "apiUrl(`/api/v1/payroll/pay-run/${parentId}/pay-run-line/actions/add_line`)"
                    .to_string(),
        }),
    });
    pom.actions.push(PomAction {
        component: "lines".to_string(),
        pascal: "Lines".to_string(),
        op_snake: "save_line".to_string(),
        op_kebab: "save_line".to_string(),
        collection: None,
    });

    let rendered = render_pom_page(&pom);
    // The collection-add method posts through the POM's page request and
    // returns the ok/status/id triple the specs assert.
    assert!(
        rendered
            .contains("async addPayRunLine(payload: Record<string, unknown>, parentId: string)"),
        "the collection-add method must take the payload + parent id:\n{rendered}"
    );
    assert!(
        rendered.contains("this.page.request.post(apiUrl(`/api/v1/payroll/pay-run/${parentId}/pay-run-line/actions/add_line`)"),
        "the method must POST the collection route through page.request:\n{rendered}"
    );
    // The apiUrl import rides the helper's use (gated — never on flag-off).
    assert!(
        rendered.contains("import { apiUrl } from './support/api';"),
        "the collection-add method needs the apiUrl helper:\n{rendered}"
    );
    // The item-addressed button surface is UNCHANGED (alongside, not instead).
    assert!(
        rendered.contains("linesActionSaveLine(): Locator")
            && rendered.contains("async actionLinesSaveLine(): Promise<void>"),
        "item-addressed action methods must keep rendering:\n{rendered}"
    );
    // No button accessor for the collection add — there is no button.
    assert!(
        !rendered.contains("linesActionAddLine(): Locator"),
        "a collection add has no rendered button:\n{rendered}"
    );

    // Bare page (no actions) stays byte-identical — no apiUrl import.
    let mut bare = pom;
    bare.actions.clear();
    let rendered_bare = render_pom_page(&bare);
    assert!(
        !rendered_bare.contains("apiUrl"),
        "the apiUrl import is payload-gated:\n{rendered_bare}"
    );
}

/// The action spec drives the collection add through the POM method: seed
/// the parent fixture via the API, POST the add under the seeded parent
/// (200 + created id), then the bogus-parent POST (404) — zero raw testids.
#[test]
fn collection_add_spec_drives_the_pom_method_with_the_parent_fixture() {
    use super::spec_payload::{ActionAct, ActionActKind, ActionSpec, ActionTest};

    let spec = ActionSpec {
        view_name: "PayRunLineDetail".to_string(),
        label: "Pay Run Line".to_string(),
        route: "/payrunlinedetail".to_string(),
        id_param: Some("id".to_string()),
        persona: None,
        tests: vec![ActionTest {
            title: "action add_line on lines: 200 then 404".to_string(),
            component: "lines".to_string(),
            op_snake: "add_line".to_string(),
            fixture: Fixture {
                casing: DtoKeyCasing::default(),
                base_path: "/api/v1/payroll/pay-run".to_string(),
                entries: vec![("pay_run_id".to_string(), "'ws692-parent'".to_string())],
                deps: Vec::new(),
                gaps: Vec::new(),
            },
            acts: vec![
                ActionAct {
                    kind: ActionActKind::Ok,
                    round_trip: None,
                },
                ActionAct {
                    kind: ActionActKind::NotFound,
                    round_trip: None,
                },
            ],
            collection_add: Some(super::spec_payload::ActionCollectionAdd {
                method: "addPayRunLine".to_string(),
                route_expr:
                    "apiUrl(`/api/v1/payroll/pay-run/${parentId}/pay-run-line/actions/add_line`)"
                        .to_string(),
                child_dep_setup: String::new(),
                child_body: "{ 'line_id': 'ws692-line', 'quantity': 3 }".to_string(),
                bogus_parent_id: "00000000-0000-0000-0000-000000000000".to_string(),
            }),
            client_guarded: false,
        }],
    };

    let rendered = render_spec_action(&spec);
    // The PARENT fixture is seeded through the API first.
    assert!(
        rendered.contains("request.post(apiUrl('/api/v1/payroll/pay-run')"),
        "the spec must seed the parent fixture before the add:\n{rendered}"
    );
    // The ok leg drives the POM method under the seeded parent.
    assert!(
        rendered.contains(
            "await ui.addPayRunLine({ 'line_id': 'ws692-line', 'quantity': 3 }, parentId);"
        ),
        "the ok leg must drive the collection-add method under the seeded parent:\n{rendered}"
    );
    assert!(
        rendered
            .contains("expect(added.status, 'the collection add creates the element').toBe(200);")
            && rendered
                .contains("expect(added.id, 'the created element carries an id').toBeTruthy();"),
        "the ok leg must assert the status and the created id:\n{rendered}"
    );
    // The failure leg posts under the bogus parent and pins 404.
    assert!(
        rendered.contains(
            "await ui.addPayRunLine({ 'line_id': 'ws692-line', 'quantity': 3 }, '00000000-0000-0000-0000-000000000000');"
        ),
        "the failure leg must POST under the bogus parent:\n{rendered}"
    );
    assert!(
        rendered.contains(
            "expect(denied.status, 'a bogus parent answers 404, never a 500').toBe(404);"
        ),
        "the failure leg must pin the 404:\n{rendered}"
    );
    // Zero raw testids in the spec body (the POM contract).
    assert!(
        !rendered.contains("getByTestId("),
        "spec bodies must not carry raw testids:\n{rendered}"
    );
}

// ── Page heading alignment (issue #808) ────────────────────────────────────
//
// The page templates render the view `<h1>` only from the mapped / timeline /
// typed-table / list branches. The specs must assert a heading exactly when
// the page renders one, and fall back to the primary root they already assert
// otherwise.

/// The guarded details+table shape (the consumer's `FindingsView`): a
/// `details` component followed by a typed `table`, no view label.
fn findings_shaped_view() -> IfmlViewContainer {
    let check = IfmlComponent {
        name: "check".to_string(),
        component_type: "details".to_string(),
        mode: None,
        entity: Some("ComplianceCheck".to_string()),
        fields: vec!["checkId".to_string()],
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: None,
    };
    let table = IfmlComponent {
        name: "findings".to_string(),
        component_type: "table".to_string(),
        mode: None,
        entity: Some("ComplianceResult".to_string()),
        fields: Vec::new(),
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: Some(phero_ifml::ComponentSpec::Table(phero_ifml::TableSpec {
            columns: Vec::new(),
            pagination: true,
        })),
    };
    IfmlViewContainer {
        name: "FindingsView".to_string(),
        label: None,
        is_xor: false,
        is_default: false,
        is_landmark: false,
        is_modal: false,
        conditional_expression: None,
        conditional_expr_json: None,
        roles: Vec::new(),
        requires: vec!["ReadResults".to_string()],
        params: Vec::new(),
        components: vec![check, table],
        events: Vec::new(),
        containers: Vec::new(),
    }
}

fn heading_test_config() -> DomainConfig {
    toml::from_str(
        r#"
[defaults]
api_version = "v1"

[domains.compliance]
label = "Compliance"
schema_dir = "compliance"
postgres_schema = "compliance"
entities = ["ComplianceCheckType"]
"#,
    )
    .unwrap()
}

fn heading_test_generator() -> super::IfmlE2eTestGenerator {
    super::IfmlE2eTestGenerator::new(std::path::Path::new("/tmp/codegraph-808-heading"), "svelte")
}

#[test]
fn guarded_findings_shaped_view_asserts_the_heading_its_page_renders() {
    // Issue #808: the route plane gives the details+table page its single
    // `<h1>` on the TABLE (its first heading-capable component — pinned by
    // `route_generator::tests::heading_moves_to_the_first_component_that_can_render_it`),
    // so the persona spec asserts that heading and the POM exposes it beside
    // the primary root.
    use super::super::context::PolicyContext;
    use super::pom::build_view_pom;
    use super::pom_render::render_pom_page;

    let vc = findings_shaped_view();
    assert!(
        super::super::page_heading::page_renders_heading(&vc, None),
        "the table renders the page heading"
    );
    let policy = PolicyContext {
        actors: vec![("Auditor".to_string(), vec!["ReadResults".to_string()])],
        capabilities: vec!["ReadResults".to_string()],
        role_actors: Default::default(),
    };
    let personas = heading_test_generator().build_persona_tests(
        &policy,
        &["Auditor".to_string()],
        &vc,
        "/compliancepanel",
    );
    assert_eq!(personas.len(), 1);
    assert!(personas[0].permitted);
    assert_eq!(
        personas[0].primary_testid.as_deref(),
        Some("findings-table")
    );
    assert!(
        personas[0].assert_heading,
        "the page renders the heading, so the persona asserts it"
    );

    let spec = ViewTestSpec {
        view_name: vc.name.clone(),
        label: vc.name.clone(),
        route: "/findingsview".to_string(),
        render: None,
        click_throughs: Vec::new(),
        validations: Vec::new(),
        round_trips: Vec::new(),
        personas,
        media_fields: Vec::new(),
    };
    let rendered = render_spec(&spec, true, false);
    assert!(
        rendered.contains("await expect(ui.heading()).toBeVisible();"),
        "the heading the page renders must be asserted:\n{rendered}"
    );

    let pom = build_view_pom(
        &heading_test_config(),
        None,
        &vc,
        Some(&spec),
        None,
        &HashMap::new(),
        true,
        &[],
        Vec::new(),
        &HashSet::new(),
    );
    let page = render_pom_page(&pom);
    assert!(page.contains("heading(): Locator"), "{page}");
    assert!(page.contains("primaryRoot(): Locator"), "{page}");
}

#[test]
fn collection_without_a_rendered_heading_asserts_the_primary_root() {
    // Issue #808: a `type: table` component with no typed spec renders NO
    // markup at all (the table branch needs the resolved payload), so the
    // page carries no `<h1>` — the spec must assert the primary root
    // instead of a heading that can never be found.
    let bare_table = IfmlComponent {
        name: "grid".to_string(),
        component_type: "table".to_string(),
        mode: None,
        entity: Some("ComplianceResult".to_string()),
        fields: vec!["ruleCode".to_string()],
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: None,
    };
    let vc = IfmlViewContainer {
        name: "FindingsView".to_string(),
        label: None,
        is_xor: false,
        is_default: false,
        is_landmark: false,
        is_modal: false,
        conditional_expression: None,
        conditional_expr_json: None,
        roles: Vec::new(),
        requires: Vec::new(),
        params: Vec::new(),
        components: vec![bare_table],
        events: Vec::new(),
        containers: Vec::new(),
    };
    assert!(!super::super::page_heading::page_renders_heading(&vc, None));

    let render = heading_test_generator()
        .build_render_test(&vc, None)
        .expect("the collection still has a primary root");
    assert_eq!(render.primary_testid, "grid-table");
    assert!(
        !render.assert_heading,
        "no heading is rendered, so none is asserted"
    );

    let spec = ViewTestSpec {
        view_name: vc.name.clone(),
        label: vc.name.clone(),
        route: "/findingsview".to_string(),
        render: Some(render),
        click_throughs: Vec::new(),
        validations: Vec::new(),
        round_trips: Vec::new(),
        personas: Vec::new(),
        media_fields: Vec::new(),
    };
    let rendered = render_spec(&spec, false, false);
    assert!(
        !rendered.contains("ui.heading()"),
        "a heading-less page must not assert a heading:\n{rendered}"
    );
    assert!(
        rendered.contains("await expect(ui.primaryRoot()).toBeVisible();"),
        "the primary root is the asserted surface:\n{rendered}"
    );
}

#[test]
fn pom_heading_fallback_requires_a_page_heading() {
    // Issue #808: the POM's root-less heading fallback (persona-only
    // payloads) must not invent a `heading()` locator for a page that
    // renders no `<h1>`.
    use super::super::context::PolicyContext;
    use super::pom::build_view_pom;
    use super::pom_render::render_pom_page;

    let chart = IfmlComponent {
        name: "plot".to_string(),
        component_type: "chart".to_string(),
        mode: None,
        entity: Some("ComplianceResult".to_string()),
        fields: Vec::new(),
        fields_with_types: Vec::new(),
        filter: None,
        properties: HashMap::new(),
        events: Vec::new(),
        parts: Vec::new(),
        spec: Some(phero_ifml::ComponentSpec::Chart(phero_ifml::ChartSpec {
            kind: phero_ifml::ChartKind::Pie,
            label_field: None,
            value_fields: vec!["total".to_string()],
            hierarchy_field: None,
            label_fields: Vec::new(),
            detail_fields: Vec::new(),
            max_depth: None,
            aggregate: None,
        })),
    };
    let mut vc = findings_shaped_view();
    vc.roles = vec!["Admin".to_string()];
    vc.requires.clear();
    vc.components = vec![chart];
    assert!(!super::super::page_heading::page_renders_heading(&vc, None));

    // Every persona is denied (none holds the view's role), so the POM has
    // no permitted surface to derive a root from — the fallback is the only
    // heading candidate.
    let policy = PolicyContext {
        actors: vec![("Intern".to_string(), Vec::new())],
        capabilities: Vec::new(),
        role_actors: Default::default(),
    };
    let personas = heading_test_generator().build_persona_tests(
        &policy,
        &["Intern".to_string()],
        &vc,
        "/compliancepanel",
    );
    assert!(personas.iter().all(|p| !p.permitted), "{personas:?}");
    let spec = ViewTestSpec {
        view_name: vc.name.clone(),
        label: vc.name.clone(),
        route: "/findingsview".to_string(),
        render: None,
        click_throughs: Vec::new(),
        validations: Vec::new(),
        round_trips: Vec::new(),
        personas,
        media_fields: Vec::new(),
    };
    let pom = build_view_pom(
        &heading_test_config(),
        None,
        &vc,
        Some(&spec),
        None,
        &HashMap::new(),
        true,
        &[],
        Vec::new(),
        &HashSet::new(),
    );
    let page = render_pom_page(&pom);
    assert!(
        !page.contains("heading(): Locator"),
        "a heading-less page exposes no heading method:\n{page}"
    );
    assert!(!page.contains("primaryRoot(): Locator"), "{page}");
}
