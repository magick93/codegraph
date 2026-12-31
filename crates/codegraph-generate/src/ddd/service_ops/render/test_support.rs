//! Shared `ServiceOpRoute` fixtures for the arm KATs (issue #778).
//!
//! Each arm's tests build routes from these: the fields the renderer never
//! reads are fixed here, so a KAT states only what its own arm consumes.

use crate::ddd::service_ops::types::{ExecutionKind, ExecutionRenderFacts, ServiceOpRoute};

/// The render facts one route's execution block renders with.
pub(in crate::ddd::service_ops) fn facts(
    domain: &str,
    entity_name: &str,
    entity_table: &str,
    id_param: &str,
    nested_child: bool,
    auditable: bool,
) -> ExecutionRenderFacts {
    ExecutionRenderFacts {
        domain: domain.to_string(),
        entity_name: entity_name.to_string(),
        entity_table: entity_table.to_string(),
        id_param: id_param.to_string(),
        domain_types_crate: "domain_types".to_string(),
        nested_child,
        auditable,
        // The arm KATs that exercise the sort arity set it explicitly.
        ux_sort_fields: false,
        pipelined_reads: false,
        ..ExecutionRenderFacts::default()
    }
}

/// A `ServiceOpRoute` fixture: the renderer reads `execution`, `record_load`
/// (the seam arm) and `render_facts`, so those are the parameters; every
/// other field is a fixed plausible value.
pub(in crate::ddd::service_ops) fn route(
    service: &str,
    op_name: &str,
    render_facts: ExecutionRenderFacts,
    execution: ExecutionKind,
    record_load: bool,
) -> ServiceOpRoute {
    let snake = codegraph_naming::to_snake_case(op_name);
    ServiceOpRoute {
        service: service.to_string(),
        op_name: op_name.to_string(),
        snake: snake.clone(),
        fn_name: format!("service_op_{snake}"),
        capabilities: Vec::new(),
        authorize_fn: None,
        execution,
        record_load,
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
        create_guard_block: String::new(),
        create_invariant_block: String::new(),
        throws: Vec::new(),
        raise_responses: Vec::new(),
        render_facts,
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
    }
}

/// The `payroll` (`basic` arm) facts.
pub(in crate::ddd::service_ops) fn payroll_facts() -> ExecutionRenderFacts {
    facts(
        "payroll",
        "PayRunType",
        "pay_run",
        "pay_run_id",
        false,
        false,
    )
}

/// The handler-matrix `root_service_ops` (`common`/`task`) facts.
pub(in crate::ddd::service_ops) fn matrix_facts() -> ExecutionRenderFacts {
    facts("common", "Task", "task", "task_id", false, false)
}

/// The handler-matrix `service_ops_child_roles` (`common`/`task_note`) facts.
pub(in crate::ddd::service_ops) fn child_facts() -> ExecutionRenderFacts {
    facts(
        "common",
        "TaskNote",
        "task_note",
        "task_note_id",
        true,
        false,
    )
}
