//! The hurl contract unit tests (moved out of `mod.rs` for the #751 file
//! budget).

use super::*;
use codegraph_core::mock::MockEngine;
use codegraph_core::traits::GraphQuerier;

mod constrained_fixtures;

fn task_schema() -> SchemaNode {
    SchemaNode {
        namespace: None,
        schema_id: "work/json/TaskType.json".to_string(),
        title: "TaskType".to_string(),
        description: None,
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some("work".to_string()),
        rel_path: "work/json/TaskType.json".to_string(),
        name: "Task".to_string(),
        table_name: None,
        api_path_segment: "task".to_string(),
        parent_schema: None,
        is_entity: true,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: false,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    }
}

fn text_prop(name: &str, required: bool) -> PropertyNode {
    PropertyNode {
        is_id: false,
        name: name.to_string(),
        prop_type: "string".to_string(),
        description: None,
        format: None,
        is_required: required,
        is_nullable: !required,
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        render_strategy: "direct_column".to_string(),
        ref_target: None,
        classification: Some("primitive_wrapper".to_string()),
        projection: None,
        classification_kind: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling("TEXT", "String"),
        stores_key: false,
        open_end: false,
    }
}

fn status_prop() -> PropertyNode {
    let mut prop = text_prop("status", true);
    prop.ref_target = Some("TaskStatusList".to_string());
    prop.classification_kind =
        Some(codegraph_type_contracts::RefClassificationKind::CodelistReference);
    prop
}

/// The dual-status pattern: a second workflow-managed field.
fn approval_status_prop() -> PropertyNode {
    let mut prop = text_prop("approval_status", true);
    prop.ref_target = Some("TaskStatusList".to_string());
    prop.classification_kind =
        Some(codegraph_type_contracts::RefClassificationKind::CodelistReference);
    prop
}

fn workflow_config(status_field: &str, approval_field: Option<&str>) -> DomainConfig {
    let approval_line = approval_field
        .map(|f| format!("approval_status_field = \"{f}\"\n"))
        .unwrap_or_default();
    toml::from_str(&format!(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.work]
label = "Work"
schema_dir = "work"
postgres_schema = "work"
entities = ["TaskType"]

[domains.work.entity_config.TaskType.workflow]
status_field = "{status_field}"
{approval_line}states = ["Draft", "Posted"]
initial_state = "Draft"
terminal_states = ["Posted"]
"#,
    ))
    .unwrap()
}

fn plain_config() -> DomainConfig {
    toml::from_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.work]
label = "Work"
schema_dir = "work"
postgres_schema = "work"
entities = ["TaskType"]
"#,
    )
    .unwrap()
}

async fn task_db(with_approval: bool) -> MockEngine {
    let mut props = vec![text_prop("title", true), status_prop()];
    if with_approval {
        props.push(approval_status_prop());
    }
    MockEngine::builder()
        .with_schema(task_schema())
        .with_properties("TaskType", props)
        .with_enum_values(
            "TaskStatusList",
            vec![
                codegraph_core::types::EnumValue {
                    value: "Draft".to_string(),
                    display_name: Some("Draft".to_string()),
                    sort_order: 0,
                },
                codegraph_core::types::EnumValue {
                    value: "Posted".to_string(),
                    display_name: Some("Posted".to_string()),
                    sort_order: 1,
                },
            ],
        )
        .build()
}

/// A required VALUE-OBJECT `$ref` that resolves to a generated ENTITY
/// (the `RsvpType.event -> EventBaseType` shape) projects as a `{name}_id`
/// FK on the create DTO. The contract must seed the parent and carry the
/// capture — the pre-fix generator only seeded `EntityReference` props, so
/// the body omitted `event_id` and every create 422s (`missing field`).
#[tokio::test]
async fn required_value_object_ref_resolving_to_an_entity_is_seeded() {
    let mut rsvp = task_schema();
    rsvp.title = "RsvpType".to_string();
    rsvp.schema_id = "rsvp/json/RsvpType.json".to_string();
    rsvp.rel_path = "rsvp/json/RsvpType.json".to_string();
    rsvp.table_name = Some("rsvp".to_string());
    rsvp.api_path_segment = "rsvp".to_string();
    rsvp.name = "Rsvp".to_string();

    let mut event = task_schema();
    event.title = "EventBaseType".to_string();
    event.schema_id = "common/json/EventBaseType.json".to_string();
    event.rel_path = "common/json/EventBaseType.json".to_string();
    event.table_name = Some("event_base".to_string());
    event.api_path_segment = "event-base".to_string();
    event.name = "EventBase".to_string();
    // A cross-domain FK: the parent lives in `common`, the child in `work`.
    event.domain = Some("common".to_string());

    let mut event_ref = text_prop("event", true);
    // The JSON pipeline stores the RAW `$ref` path (not the title) — the
    // exact shape that made the pre-fix resolver skip the FK.
    event_ref.ref_target = Some("../../common/json/EventBaseType.json".to_string());
    event_ref.classification_kind =
        Some(codegraph_type_contracts::RefClassificationKind::ValueObject);
    event_ref.logical_type = Some(codegraph_type_contracts::TypeExpr::Scalar(
        codegraph_type_contracts::ScalarType::Uuid,
    ));

    let db = MockEngine::builder()
        .with_schema(rsvp.clone())
        .with_schema(event)
        .with_properties("RsvpType", vec![event_ref])
        .with_properties("EventBaseType", vec![text_prop("title", true)])
        .build();
    let config = plain_config();

    let parents = resolve_fk_parents(&db, &config, "work", &rsvp, "v1", 0)
        .await
        .expect("fk parents");
    assert_eq!(parents.len(), 1, "{parents:?}");
    assert_eq!(parents[0].json_name, "event_id");
    assert_eq!(parents[0].capture, "parent_event_id");
    assert_eq!(parents[0].module, "event_base");
    assert_eq!(
        parents[0].domain, "common",
        "the preamble URL must use the PARENT's domain, not the child's"
    );

    let captures = vec![("event_id".to_string(), "parent_event_id".to_string())];
    let (create, echo, update, update_echo) =
        payload_fields(&db, &config, "work", &rsvp, &captures, None)
            .await
            .expect("payload fields");
    assert!(
        create
            .iter()
            .any(|line| line.contains(r#""event_id": "{{parent_event_id}}""#)),
        "the create body must carry the seeded FK: {create:?}"
    );
    assert!(
        echo.iter().any(|line| line.contains("$.data.event_id")),
        "the echo must assert the FK: {echo:?}"
    );
    assert!(
        update.iter().any(|line| line.contains(r#""event_id""#)),
        "the update body must carry the FK: {update:?}"
    );
    assert!(
        update_echo
            .iter()
            .any(|line| line.contains("$.data.event_id")),
        "the update echo must assert the FK: {update_echo:?}"
    );
}

/// Bug fix (WS2 live-gate finding): the hurl create/PUT payloads must
/// exclude workflow-managed status fields — the generated Create/Update
/// DTOs carry `deny_unknown_fields` and the status field is excluded
/// there, so a contract body carrying it 422s on every consumer with a
/// `domains.toml` workflow.
#[tokio::test]
async fn payload_fields_exclude_workflow_managed_status_fields() {
    let db = task_db(false).await;
    let schema = db.get_schema("TaskType").await.unwrap().unwrap();
    let config = workflow_config("status", None);

    let (create, _echo, update, _update_echo) =
        payload_fields(&db, &config, "work", &schema, &[], None)
            .await
            .unwrap();
    let create = create.join("\n");
    let update = update.join("\n");

    // The workflow-managed status field is absent from BOTH payloads.
    assert!(
        !create.contains("\"status\""),
        "the create body must not carry the workflow-managed status field:\n{create}"
    );
    assert!(
        !update.contains("\"status\""),
        "the update body must not carry the workflow-managed status field:\n{update}"
    );
    // The non-workflow required field survives.
    assert!(create.contains("\"title\""), "{create}");
    assert!(update.contains("\"title\""), "{update}");
}

/// The approval-status field (dual-status pattern) is excluded too.
#[tokio::test]
async fn payload_fields_exclude_approval_status_fields() {
    let db = task_db(true).await;
    let schema = db.get_schema("TaskType").await.unwrap().unwrap();
    let config = workflow_config("status", Some("approval_status"));

    let (create, _echo, update, _update_echo) =
        payload_fields(&db, &config, "work", &schema, &[], None)
            .await
            .unwrap();
    let create = create.join("\n");
    let update = update.join("\n");
    assert!(
        !create.contains("\"approval_status\""),
        "the approval status field must be excluded from create:\n{create}"
    );
    assert!(
        !update.contains("\"approval_status\""),
        "the approval status field must be excluded from update:\n{update}"
    );
    assert!(create.contains("\"title\""), "{create}");
}

/// Without a configured workflow the codelist status field stays in the
/// payloads (the machine-bound create body convention — the initial
/// state rides the create body).
#[tokio::test]
async fn payload_fields_keep_codelist_fields_without_a_workflow() {
    let db = task_db(false).await;
    let schema = db.get_schema("TaskType").await.unwrap().unwrap();
    let config = plain_config();

    let (create, echo, update, _update_echo) =
        payload_fields(&db, &config, "work", &schema, &[], None)
            .await
            .unwrap();
    let create = create.join("\n");
    assert!(
        create.contains("\"status\": \"Draft\""),
        "no workflow ⇒ the codelist field stays (first enum code):\n{create}"
    );
    assert!(
        echo.join("\n").contains("\"$.data.status\" == \"Draft\""),
        "{create}"
    );
    assert!(
        update.join("\n").contains("\"status\": \"Posted\""),
        "the PUT roundtrip moves to the second enum code"
    );
}
/// Issue #752: the machine-bound field seeds the machine's DECLARED
/// initial state, not the codelist's first value — and the UPDATE body
/// keeps it (the CRUD PUT must not desync the action simulation, which
/// starts from the same initial).
#[tokio::test]
async fn machine_bound_field_seeds_the_declared_initial_not_the_first_enum_value() {
    let db = task_db(false).await;
    let schema = db.get_schema("TaskType").await.unwrap().unwrap();
    let config = plain_config();

    // "Posted" is values[1] — the classic mis-seed the issue describes.
    let (create, echo, update, update_echo) = payload_fields(
        &db,
        &config,
        "work",
        &schema,
        &[],
        Some(("status", "Posted")),
    )
    .await
    .unwrap();
    let create = create.join("\n");
    let echo = echo.join("\n");
    let update = update.join("\n");
    let update_echo = update_echo.join("\n");
    assert!(
        create.contains(r#""status": "Posted""#),
        "the create body must seed the machine's initial state:\n{create}"
    );
    assert!(
        echo.contains(r#"jsonpath "$.data.status" == "Posted""#),
        "the echo must assert the seeded initial:\n{echo}"
    );
    assert!(
        update.contains(r#""status": "Posted""#),
        "the PUT must keep the initial (the action simulation starts there):\n{update}"
    );
    assert!(
        update_echo.contains(r#"jsonpath "$.data.status" == "Posted""#),
        "the PUT echo must keep the initial:\n{update_echo}"
    );
    assert!(
        !create.contains(r#""status": "Draft""#),
        "the codelist's first value must not win over the initial:\n{create}"
    );
}

/// Issue #767: a child op that binds a modeled boundary sends THE
/// BOUNDARY's sample — its own `deny_unknown_fields` would reject the
/// child's generated request-DTO body whenever the two shapes differ, so
/// the contract must follow the handler's binding, not the entity's.
#[test]
fn child_op_boundary_payload_drives_the_contract_body() {
    let plan = crate::ddd::service_ops::BoundaryPayloadPlan {
        dto_prefix: "Create".to_string(),
        extraction: String::new(),
        construct: String::new(),
        defaulted: Vec::new(),
        server_defaults: Vec::new(),
        request_body: None,
        sample: serde_json::json!({"marker": "boundary-shape"}),
        required_class_refs: Vec::new(),
    };
    let route = crate::ddd::service_ops::ServiceOpRoute {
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
            payload: Some(plan),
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
        all_in: false,
        decide_block: String::new(),
        doc: Default::default(),
    };
    let legs = actions::child_action_legs(
        &route,
        crate::ddd::service_ops::ChildAction::Add,
        true,
        ("{\"entity_body\":true}", "{}"),
        "{{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/pay-run-line",
    );
    let add = legs.first().expect("the add leg");
    assert!(
        add.body.contains("boundary-shape"),
        "the boundary sample must drive the body: {}",
        add.body
    );
    assert!(
        !add.body.contains("entity_body"),
        "the child's request-DTO body must NOT be sent beside a boundary: {}",
        add.body
    );
}
/// Issue #806: a required `*_id` column with NO `$ref`/graph edge (the
/// model spells the reference as a plain column) is a name-convention FK.
/// The contract must seed the parent through the shared resolver and carry
/// its capture — the pre-fix generator skipped it, the `_` arm scaffolded a
/// literal uuid, and the create 4xx'd on the FK.
#[tokio::test]
async fn required_convention_fk_seeds_the_parent_and_carries_the_capture() {
    let mut order = task_schema();
    order.title = "VendorOrderType".to_string();
    order.schema_id = "vendors/json/VendorOrderType.json".to_string();
    order.rel_path = "vendors/json/VendorOrderType.json".to_string();
    order.table_name = Some("vendor_order".to_string());
    order.api_path_segment = "vendor-order".to_string();
    order.name = "VendorOrder".to_string();

    let mut vendor = task_schema();
    vendor.title = "VendorType".to_string();
    vendor.schema_id = "vendors/json/VendorType.json".to_string();
    vendor.rel_path = "vendors/json/VendorType.json".to_string();
    vendor.table_name = Some("vendor".to_string());
    vendor.api_path_segment = "vendor".to_string();
    vendor.name = "Vendor".to_string();

    // The FK as the model declares it: a plain required column, no `$ref`.
    let mut vendor_ref = text_prop("vendorId", true);
    vendor_ref.logical_type =
        codegraph_type_contracts::TypeExpr::from_legacy_spelling("TEXT", "String");
    let mut title = text_prop("purpose", true);

    let db = MockEngine::builder()
        .with_schema(order.clone())
        .with_schema(vendor)
        .with_properties("VendorOrderType", vec![title.clone(), vendor_ref])
        .with_properties("VendorType", vec![text_prop("label", true)])
        .build();
    let config = plain_config();

    let parents = resolve_fk_parents(&db, &config, "work", &order, "v1", 0)
        .await
        .expect("fk parents");
    assert_eq!(parents.len(), 1, "{parents:?}");
    assert_eq!(parents[0].json_name, "vendor_id");
    assert_eq!(parents[0].capture, "parent_vendor_id");
    assert_eq!(parents[0].module, "vendor");

    let captures = vec![("vendor_id".to_string(), "parent_vendor_id".to_string())];
    let (create, _, _, _) = payload_fields(&db, &config, "work", &order, &captures, None)
        .await
        .expect("payload fields");
    let body = create.join("\n");
    assert!(
        body.contains(r#""vendor_id": "{{parent_vendor_id}}""#),
        "the FK must carry the parent capture: {body}"
    );
    assert!(
        !body.contains("00000000-0000-0000-0000-000000000001"),
        "a scaffolded uuid would fail the FK it must satisfy: {body}"
    );
    // The identity-shaped business field is NOT a convention FK (#479) —
    // `purpose` has no `_id` stem, and a required `*Id` business value on
    // the entity itself never resolves to its own carrier.
    title.name = "vendorOrderId".to_string();
    let own = MockEngine::builder()
        .with_schema(order.clone())
        .with_properties("VendorOrderType", vec![title])
        .build();
    let parents = resolve_fk_parents(&own, &config, "work", &order, "v1", 0)
        .await
        .expect("fk parents");
    assert!(
        parents.iter().all(|p| p.json_name != "vendor_order_id"),
        "the entity's own natural-key field is never its own FK: {parents:?}"
    );
}

/// Issue #767 review: a create-shaped payload whose boundary carries a
/// REQUIRED entity reference emits NO create leg (the contract cannot seed
/// an arbitrary target row — the leg would post the nil uuid and 500).
#[test]
fn create_payload_with_a_required_entity_ref_emits_no_create_leg() {
    let plan = crate::ddd::service_ops::BoundaryPayloadPlan {
        dto_prefix: "Create".to_string(),
        extraction: String::new(),
        construct: String::new(),
        defaulted: Vec::new(),
        server_defaults: Vec::new(),
        request_body: None,
        sample: serde_json::json!({"author_id": "00000000-0000-0000-0000-000000000000"}),
        required_class_refs: vec!["author_id".to_string()],
    };
    let route = crate::ddd::service_ops::ServiceOpRoute {
        service: "Catalog".to_string(),
        op_name: "registerBook".to_string(),
        snake: "register_book".to_string(),
        fn_name: "service_op_register_book".to_string(),
        capabilities: Vec::new(),
        authorize_fn: None,
        execution: crate::ddd::service_ops::ExecutionKind::Create { plan },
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
        all_in: false,
        decide_block: String::new(),
        doc: Default::default(),
    };
    let legs = actions::state_aware_legs(
        &[route],
        ("{}", "{}"),
        "{{base_url}}/api/v1/library/book",
        "{{book_id}}",
    );
    assert!(
        legs.iter().all(|leg| leg.expect != 201),
        "no create leg may be emitted for an unseedable payload: {names:?}",
        names = legs
            .iter()
            .map(|l| (l.op_name.as_str(), l.expect))
            .collect::<Vec<_>>()
    );
}

/// The same rule for an aggregate child `add`: the payload-driven success
/// and read-back legs are omitted, while the ownership / unknown-field
/// failure legs stay (they do not need the payload to be valid).
#[test]
fn child_payload_with_a_required_entity_ref_keeps_the_failure_footprint() {
    let plan = crate::ddd::service_ops::BoundaryPayloadPlan {
        dto_prefix: "Create".to_string(),
        extraction: String::new(),
        construct: String::new(),
        defaulted: Vec::new(),
        server_defaults: Vec::new(),
        request_body: None,
        sample: serde_json::json!({"line_id": "x", "approver_id": "00000000-0000-0000-0000-000000000000"}),
        required_class_refs: vec!["approver_id".to_string()],
    };
    let route = crate::ddd::service_ops::ServiceOpRoute {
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
            payload: Some(plan),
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
        all_in: false,
        decide_block: String::new(),
        doc: Default::default(),
    };
    let legs = actions::child_action_legs(
        &route,
        crate::ddd::service_ops::ChildAction::Add,
        true,
        ("{\"entity_body\":true}", "{}"),
        "{{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/pay-run-line",
    );
    assert!(
        legs.iter().all(|leg| leg.expect != 200),
        "an unseedable payload emits no 200 leg: {names:?}",
        names = legs
            .iter()
            .map(|l| (l.op_name.as_str(), l.expect))
            .collect::<Vec<_>>()
    );
    assert!(
        legs.iter()
            .any(|leg| leg.expect == 404 && leg.full_url.contains("00000000")),
        "the bogus-parent 404 leg (which never reads the body) stays: {names:?}",
        names = legs
            .iter()
            .map(|l| (l.op_name.as_str(), l.expect))
            .collect::<Vec<_>>()
    );
}
