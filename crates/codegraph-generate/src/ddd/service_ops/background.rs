//! Hand-written operations that run in the background (issue #1115, item 5).
//!
//! `[service_ops."Service.op"] run = "background"` splits a hand-written
//! operation in two. The REQUEST runs the route's gates, applies the declared
//! `transition` and records a job, all in one transaction, and answers 202.
//! The job then runs the consumer's body on a unit of work that installs the
//! recorded session — the request's own tenant, principal and role, never a
//! service identity — and a job that cannot finish moves the record along
//! `on_failure.transition` with the reason (`crate::operation_jobs` in the
//! generated app).
//!
//! This module resolves the plan (every gap is a named refusal) and renders
//! the handler half: the enqueue arm, the `{fn}_job` callable that runs the
//! body, and the `{fn}_failed` callable that records a failure.

use codegraph_config::{DomainConfig, ServiceOpRun};
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DddModelGraph, DddServiceOperation, DddTransitionRef};
use codegraph_naming::to_snake_case;

use super::RouteShape;
use super::render::{load_call, manual_call, update_write};
use super::self_guard::{config_key, manual_config};
use super::transitions::{resolve_transition_binding, state_field_is_dto_updatable, wire_key};
use super::types::{FieldKind, ServiceOpRoute, ServiceOpState, StateName, WireKey};
use crate::rust_literal;

/// The generated module every enqueue and callable is reached through.
pub const JOBS_MODULE: &str = "operation_jobs";

/// How a background operation records a run that cannot finish.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BackgroundPlan {
    /// The job's operation key (`PayRunService.calculate`).
    pub operation: String,
    /// The state the failure transition moves the record to.
    pub failed_state: StateName,
    /// The states it applies from (the ones the request's transition enters);
    /// a record found in another state is left alone.
    pub running_states: Vec<StateName>,
    /// The wire key of the field that receives the reason.
    pub reason_key: WireKey,
}

/// Whether the operation is configured to run in the background.
pub(super) fn is_background(config: &DomainConfig, service: &str, op: &str) -> bool {
    config
        .service_ops
        .get(&config_key(service, op))
        .is_some_and(|entry| entry.run == ServiceOpRun::Background)
}

/// Resolve a manual operation's background plan; `None` for one that runs in
/// its request.
pub(super) fn background_plan(
    op: &DddServiceOperation,
    model: &DddModelGraph,
    config: &DomainConfig,
    service: &str,
    shape: &RouteShape<'_>,
    state: Option<&ServiceOpState>,
) -> Result<Option<BackgroundPlan>, String> {
    if !is_background(config, service, &op.name) {
        return Ok(None);
    }
    let refuse = |reason: String| {
        Err(format!(
            "service op `{service}.{}` is `run = \"background\"`, but {reason}",
            op.name
        ))
    };
    if shape.scoped.is_some() {
        return refuse(format!(
            "`{}` is nested under a parent: a background operation runs on a top-level entity",
            shape.entity_title
        ));
    }
    let (Some(state), Some(machine)) = (state, shape.machine) else {
        return refuse(
            "it declares no `transition`: the record must show that the work is running (add \
             `transition <EnumType>.<Trigger>` to its `save` delegation)"
                .to_string(),
        );
    };
    let Some(failure) = config
        .service_ops
        .get(&config_key(service, &op.name))
        .and_then(|entry| entry.on_failure.as_ref())
    else {
        return refuse(
            "it has no `on_failure`: a run that cannot finish must leave the record in a failed \
             state with a reason (`on_failure = { transition = \"Fail\", reason = \
             \"failureReason\" }`)"
                .to_string(),
        );
    };

    let (qualifier, trigger) = match failure.transition.split_once('.') {
        Some((machine, trigger)) => (Some(machine.to_string()), trigger.to_string()),
        // One entity, one machine: the bound machine's own enum is meant.
        None => (
            op.transition.as_ref().and_then(|t| t.machine.clone()),
            failure.transition.clone(),
        ),
    };
    let edges = resolve_transition_binding(
        op,
        &DddTransitionRef {
            trigger,
            machine: qualifier,
        },
        model,
        machine,
        shape.entity_title,
    )
    .map_err(|reason| format!("`on_failure.transition`: {reason}"))?;
    let mut running: Vec<StateName> = Vec::new();
    let mut failed: Option<StateName> = None;
    for entered in &state.op {
        let Some(edge) = edges.iter().find(|edge| edge.from == entered.to) else {
            return refuse(format!(
                "`on_failure.transition = \"{}\"` does not leave `{}`, the state the operation \
                 moves the record to",
                failure.transition,
                entered.to.as_str()
            ));
        };
        if failed.as_ref().is_some_and(|to| *to != edge.to) {
            return refuse(format!(
                "`on_failure.transition = \"{}\"` reaches more than one state",
                failure.transition
            ));
        }
        failed = Some(edge.to.clone());
        if !running.contains(&entered.to) {
            running.push(entered.to.clone());
        }
    }
    let Some(failed_state) = failed else {
        return refuse("its transition moves the record to no state".to_string());
    };

    let reason = shape
        .fields
        .get(&failure.reason)
        .or_else(|| shape.fields.get(&to_snake_case(&failure.reason)));
    let reason = match reason {
        Some(field)
            if field.kind == FieldKind::String
                && field.optional
                && state_field_is_dto_updatable(
                    config,
                    shape.domain,
                    shape.entity_title,
                    &field.rust_name,
                ) =>
        {
            field
        }
        Some(_) => {
            return refuse(format!(
                "`on_failure.reason = \"{}\"` must be an optional `String` the update can write",
                failure.reason
            ));
        }
        None => {
            return refuse(format!(
                "`on_failure.reason = \"{}\"` is not a field of `{}`",
                failure.reason, shape.entity_title
            ));
        }
    };
    Ok(Some(BackgroundPlan {
        operation: config_key(service, &op.name),
        failed_state,
        running_states: running,
        reason_key: wire_key(&reason.rust_name, shape.dto_casing),
    }))
}

/// Config-only refusals: a background setting on an operation that is not
/// hand-written, an `on_failure` nothing reads, and a target without the job
/// table.
pub fn background_config_refusals(config: &DomainConfig, postgres: bool) -> Vec<String> {
    let mut keys: Vec<&String> = config.service_ops.keys().collect();
    keys.sort();
    let mut refusals = Vec::new();
    for key in keys {
        let entry = &config.service_ops[key];
        let background = entry.run == ServiceOpRun::Background;
        if background && entry.implemented.is_none() {
            refusals.push(format!(
                "`[service_ops.\"{key}\"]` sets `run = \"background\"` without \
                 `implemented = \"manual\"`: only a hand-written operation runs in the background"
            ));
        }
        if !background && entry.on_failure.is_some() {
            refusals.push(format!(
                "`[service_ops.\"{key}\"]` sets `on_failure` without `run = \"background\"`: an \
                 operation that runs in its request rolls back and answers the error"
            ));
        }
        if background && !postgres {
            refusals.push(format!(
                "`[service_ops.\"{key}\"]` sets `run = \"background\"`, which needs a Postgres \
                 target (the job table is tenant-scoped by row-level security)"
            ));
        }
    }
    refusals
}

/// One background operation as the generated job runner dispatches it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct JobTarget {
    pub domain: String,
    /// `PayRunService.calculate`.
    pub operation: String,
    /// The handler module (`crate::api::payroll::pay_run_handler`).
    pub module: String,
    /// The callable stem (`service_op_calculate`).
    pub fn_name: String,
    /// The record's table, quoted for SQL (`"payroll"."pay_run"`).
    pub table: String,
    /// The record's collection segment (`pay-run`).
    pub path_segment: String,
}

/// The segment a domain mounts its background operations under:
/// `GET /api/{v}/{domain}/operations/{id}`.
pub const OPERATIONS_SEGMENT: &str = "operations";

/// An entity mounted where its domain's background operations are read. Both
/// would claim `/operations/{id}`, which axum refuses at boot.
pub async fn operations_route_refusals(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
) -> crate::error::Result<Vec<String>> {
    let domains: std::collections::BTreeSet<String> = job_targets(db, config)
        .await
        .into_iter()
        .map(|target| target.domain)
        .collect();
    let mut refusals = Vec::new();
    for domain in domains {
        for schema in db.list_schemas(Some(&domain)).await? {
            if schema.is_entity
                && crate::api::api_model::resolve_path_segment_with_config(None, &schema, config)
                    == OPERATIONS_SEGMENT
            {
                refusals.push(format!(
                    "`{}` is served at `/{domain}/{OPERATIONS_SEGMENT}`, where the domain's \
                     background operations are read: set another `path_segment` for it",
                    schema.title
                ));
            }
        }
    }
    Ok(refusals)
}

/// Every background operation of the graph, by domain then operation.
pub async fn job_targets(db: &dyn GraphQuerier, config: &DomainConfig) -> Vec<JobTarget> {
    if !config
        .service_ops
        .values()
        .any(|entry| entry.run == ServiceOpRun::Background)
    {
        return Vec::new();
    }
    let Ok(models) = db.get_ddd_models().await else {
        return Vec::new();
    };
    let mut targets = Vec::new();
    for model in &models {
        for service in &model.services {
            for op in &service.operations {
                if op.is_protected
                    || !is_background(config, &service.name, &op.name)
                    || !manual_config(config, &service.name, &op.name)
                {
                    continue;
                }
                let Some(title) =
                    super::bind_entity(model, op, db, &config.defaults.type_suffix).await
                else {
                    continue;
                };
                let Ok(Some(schema)) = db.get_schema(&title).await else {
                    continue;
                };
                let Some(domain) = crate::entity_domain::entity_domain(db, config, &title).await
                else {
                    continue;
                };
                targets.push(JobTarget {
                    module: format!("crate::api::{domain}::{}_handler", schema.pg_table_name()),
                    fn_name: format!("service_op_{}", to_snake_case(&op.name)),
                    operation: config_key(&service.name, &op.name),
                    table: format!("\"{domain}\".\"{}\"", schema.pg_table_name()),
                    path_segment: crate::api::api_model::resolve_path_segment_with_config(
                        config
                            .domains
                            .get(&domain)
                            .and_then(|entry| entry.get_entity_config(&title)),
                        &schema,
                        config,
                    ),
                    domain,
                });
            }
        }
    }
    targets.sort_by(|a, b| (&a.domain, &a.operation).cmp(&(&b.domain, &b.operation)));
    targets.dedup();
    targets
}

/// The request's last arm: record the job in the request's transaction and
/// answer 202 with the moved record.
pub(super) fn enqueue_block(op: &ServiceOpRoute, plan: &BackgroundPlan) -> String {
    format!(
        concat!(
            "    // Background operation (issue #1115): the job is recorded in this\n",
            "    // request's transaction, so the transition above and the job commit\n",
            "    // together. It runs the hand-written body under this session.\n",
            "    let job_id = crate::{jobs}::enqueue(\n",
            "        &unit,\n",
            "        &state,\n",
            "        {domain},\n",
            "        {operation},\n",
            "        {id},\n",
            "        body.map(|axum::Json(value)| value),\n",
            "    )\n",
            "    .await\n",
            "    .map_err(|e| e.with_correlation_id(correlation_id))?;\n",
            "    let status_url = crate::{jobs}::status_url({domain}, job_id);\n",
            "    let headers = [\n",
            "        (axum::http::header::LOCATION, status_url.clone()),\n",
            "        (axum::http::header::RETRY_AFTER, crate::{jobs}::POLL_AFTER_SECS.to_string()),\n",
            "    ];\n",
            "    Ok((axum::http::StatusCode::ACCEPTED, headers, axum::Json(serde_json::json!({{\n",
            "        \"data\": response,\n",
            "        \"meta\": {{ \"correlation_id\": correlation_id.to_string(), \"op\": \"{op}\", \"job_id\": job_id, \"status_url\": status_url }}\n",
            "    }}))).into_response())",
        ),
        jobs = JOBS_MODULE,
        domain = rust_literal::string(&op.render_facts.domain),
        operation = rust_literal::string(&plan.operation),
        id = op.render_facts.id_param,
        op = op.op_name,
    )
}

/// The two callables the job runner reaches the handler module through.
pub(super) fn job_fns(
    op: &ServiceOpRoute,
    plan: &BackgroundPlan,
    function: &str,
    module: &str,
) -> String {
    let facts = &op.render_facts;
    let record = format!(
        "crate::domain::{}::{}::dto_response::{}Response",
        facts.domain, facts.entity_table, facts.entity_name
    );
    let running = plan
        .running_states
        .iter()
        .map(|state| rust_literal::string(state.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    let (state_key, current) = match &op.execution {
        super::types::ExecutionKind::Manual {
            state: Some(state), ..
        } => (state.wire_key.as_str(), state.current_expr.as_str()),
        _ => return String::new(),
    };
    format!(
        concat!(
            "\n",
            "/// Background operation `{op}` (issue #1115): the job runner calls this on\n",
            "/// a unit of work carrying the session of the request that started it. The\n",
            "/// request already ran the gates and the transition; this loads the record\n",
            "/// under that session and runs the hand-written body.\n",
            "pub async fn {fn_name}_job(\n",
            "    unit: &crate::uow::Tx<'_>,\n",
            "    state: &AppState,\n",
            "    api_key_info: &ApiKeyInfo,\n",
            "    headers: &HeaderMap,\n",
            "    {id}: Uuid,\n",
            "    body: Option<serde_json::Value>,\n",
            ") -> Result<{record}, AppError> {{\n",
            "    let correlation_id = extract_correlation_id(headers);\n",
            "    let body = body.map(Json);\n",
            "{load}",
            "{call}",
            "    Ok(saved)\n",
            "}}\n",
            "\n",
            "/// Record that background operation `{op}` could not finish (issue #1115):\n",
            "/// move the record out of its running state and store the reason. A record\n",
            "/// that is no longer in that state is left alone.\n",
            "pub async fn {fn_name}_failed(\n",
            "    unit: &crate::uow::Tx<'_>,\n",
            "    state: &AppState,\n",
            "    api_key_info: &ApiKeyInfo,\n",
            "    headers: &HeaderMap,\n",
            "    {id}: Uuid,\n",
            "    reason: &str,\n",
            ") -> Result<(), AppError> {{\n",
            "    let correlation_id = extract_correlation_id(headers);\n",
            "{load}",
            "    let current_state = {current};\n",
            "    if ![{running}].contains(&current_state.as_str()) {{\n",
            "        return Ok(());\n",
            "    }}\n",
            "    let value = serde_json::json!({{ {state_key}: {failed}, {reason_key}: reason }});\n",
            "{write}",
            "    let _ = updated;\n",
            "    Ok(())\n",
            "}}\n",
        ),
        op = plan.operation,
        fn_name = op.fn_name,
        id = facts.id_param,
        record = record,
        load = load_call(facts),
        call = manual_call(function, module),
        current = current,
        running = running,
        state_key = rust_literal::string(state_key),
        failed = rust_literal::string(plan.failed_state.as_str()),
        reason_key = rust_literal::string(plan.reason_key.as_str()),
        write = update_write(op),
    )
}
