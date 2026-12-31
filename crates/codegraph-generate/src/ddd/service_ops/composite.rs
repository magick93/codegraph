//! Composite service operations (issue #1104, pherolang#525).
//!
//! `hire => [PersonService.enrol, WorkerService.register]` runs several
//! public body operations of injected services in ONE unit of work. Each step
//! already lowers on its own as a collection-level create (Phase B, the #767
//! plane); the composite route calls each step's non-committing `_exec_in`
//! callable on the request's unit, fills a later step's bound members from an
//! earlier step's record id, and answers 201 with one record per step.
//!
//! The route is collection-level on the FIRST step's entity. Every shape this
//! module cannot lower is a named refusal — the walker
//! [`super::composite_refusals`] runs the planner before any tree is written.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DddModelGraph, DddServiceOperation, DddStepRef};
use codegraph_naming::to_snake_case;

use super::policy::{PolicySurface, render_authorize_fn_with_injected};
use super::routes::{BodyRenderContext, bind_entity, routes_for_entity_inner};
use super::transitions::dto_wire_key;
use super::types::{
    CompositeBinding, CompositePlan, CompositeStep, ExecutionKind, ExecutionRenderFacts, FieldInfo,
    ServiceOpRoute,
};

/// What the composite planner reads from the entity's route pass.
pub(super) struct CompositeCtx<'a> {
    pub db: &'a dyn GraphQuerier,
    pub config: &'a DomainConfig,
    pub domain: &'a str,
    pub entity_title: &'a str,
    pub body: &'a BodyRenderContext,
    pub type_suffix: &'a str,
    pub surface: Option<&'a PolicySurface>,
    pub fields: &'a std::collections::HashMap<String, FieldInfo>,
    pub response_type: &'a str,
    pub machine_states: &'a [String],
    pub render_facts: &'a ExecutionRenderFacts,
}

/// Whether `service.op` is a step of some composite operation of `models`.
pub(super) fn is_composite_step(models: &[DddModelGraph], service: &str, op: &str) -> bool {
    models.iter().any(|model| {
        model.services.iter().any(|s| {
            s.operations.iter().any(|composite| {
                composite
                    .steps
                    .iter()
                    .any(|step| step.service == service && step.operation == op)
            })
        })
    })
}

/// The step's operation in `model`, by the authored `Service.operation`.
pub(crate) fn step_operation<'m>(
    model: &'m DddModelGraph,
    step: &DddStepRef,
) -> Option<&'m DddServiceOperation> {
    model
        .services
        .iter()
        .find(|service| service.name == step.service)?
        .operations
        .iter()
        .find(|op| op.name == step.operation)
}

/// The composite routes whose FIRST step binds `ctx.entity_title`.
pub(super) async fn composite_routes(
    ctx: CompositeCtx<'_>,
    models: &[DddModelGraph],
    own_routes: &[ServiceOpRoute],
    seen: &mut std::collections::HashSet<String>,
) -> Result<Vec<ServiceOpRoute>, String> {
    let mut routes = Vec::new();
    for model in models {
        for service in &model.services {
            for op in &service.operations {
                if !op.is_composite() || op.is_protected {
                    continue;
                }
                let first = &op.steps[0];
                let Some(first_op) = step_operation(model, first) else {
                    continue;
                };
                let Some(bound) = bind_entity(model, first_op, ctx.db, ctx.type_suffix).await
                else {
                    continue;
                };
                if bound != ctx.entity_title || !seen.insert(op.name.clone()) {
                    continue;
                }
                routes.push(composite_route(&ctx, model, &service.name, op, own_routes).await?);
            }
        }
    }
    Ok(routes)
}

/// Plan one composite route, refusing by name what does not lower.
async fn composite_route(
    ctx: &CompositeCtx<'_>,
    model: &DddModelGraph,
    service: &str,
    op: &DddServiceOperation,
    own_routes: &[ServiceOpRoute],
) -> Result<ServiceOpRoute, String> {
    let label = format!("composite service op `{service}::{}`", op.name);
    if op.condition.is_some() {
        return Err(format!(
            "{label} carries a `when` guard, but a composite creates its records and \
             loads none, so there is no record to evaluate the guard over — move the \
             condition onto a step"
        ));
    }
    let mut steps: Vec<CompositeStep> = Vec::with_capacity(op.steps.len());
    let mut begin_unit = false;
    for step in &op.steps {
        let step_label = format!("{}.{}", step.service, step.operation);
        let Some(step_op) = step_operation(model, step) else {
            return Err(format!(
                "{label}: step `{step_label}` names no operation of the design"
            ));
        };
        let Some(title) = bind_entity(model, step_op, ctx.db, ctx.type_suffix).await else {
            return Err(format!(
                "{label}: step `{step_label}` binds no entity, so it has no route to run"
            ));
        };
        let schema = ctx
            .db
            .get_schema(&title)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| {
                format!("{label}: step `{step_label}` binds `{title}`, not in the graph")
            })?;
        let step_domain = schema
            .domain
            .clone()
            .unwrap_or_else(|| ctx.domain.to_string());
        if ctx.body.workers_topology && step_domain != ctx.domain {
            return Err(format!(
                "{label}: step `{step_label}` lives in domain `{step_domain}`, but the \
                 composite runs in domain `{}` and the deployment topology is `workers`: \
                 each domain runs in its own worker, so one transaction cannot span both \
                 (a cross-domain composite needs the monolith topology)",
                ctx.domain
            ));
        }
        let step_routes;
        let routes: &[ServiceOpRoute] = if title == ctx.entity_title {
            own_routes
        } else {
            step_routes = Box::pin(routes_for_entity_inner(
                ctx.db,
                ctx.config,
                &step_domain,
                &title,
                ctx.body,
                false,
            ))
            .await?;
            &step_routes
        };
        let Some(route) = routes
            .iter()
            .find(|route| route.service == step.service && route.op_name == step.operation)
        else {
            return Err(format!(
                "{label}: step `{step_label}` emits no route on `{title}`"
            ));
        };
        let ExecutionKind::Create { plan } = &route.execution else {
            return Err(format!(
                "{label}: step `{step_label}` does not lower as a create (a composite step \
                 must be a create body, `let x = self.create(input); return x;`), so the \
                 composite cannot run it"
            ));
        };
        if route.render_facts.nested_child {
            return Err(format!(
                "{label}: step `{step_label}` creates `{title}`, which is nested under a \
                 parent; its create needs the parent's id from the path, which a composite \
                 does not carry"
            ));
        }
        let mut sample = plan.sample.clone();
        let mut bindings = Vec::with_capacity(step.bindings.len());
        for binding in &step.bindings {
            let Some(from) = steps.get(binding.from_step) else {
                return Err(format!(
                    "{label}: step `{step_label}` binds `{}` from step {}, which does not \
                     run before it",
                    binding.member, binding.from_step
                ));
            };
            let member = dto_wire_key(&to_snake_case(&binding.member), ctx.body.dto_casing);
            let is_id = sample
                .get(&member)
                .and_then(serde_json::Value::as_str)
                .is_some_and(uuid_shaped);
            if !is_id {
                return Err(format!(
                    "{label}: step `{step_label}` binds member `{}` from step `{}`, but \
                     `{}` is not an entity-id member of the step's input boundary",
                    binding.member, from.key, binding.member
                ));
            }
            if let Some(object) = sample.as_object_mut() {
                object.remove(&member);
            }
            bindings.push(CompositeBinding {
                member,
                from: from.key.clone(),
                from_local: from.local.clone(),
            });
        }
        let bound_fields: Vec<String> = step
            .bindings
            .iter()
            .map(|b| to_snake_case(&b.member))
            .collect();
        let required_class_refs = plan
            .required_class_refs
            .iter()
            .filter(|field| {
                !bound_fields
                    .iter()
                    .any(|b| *field == b || **field == format!("{b}_id"))
            })
            .cloned()
            .collect();
        let facts = &route.render_facts;
        begin_unit |= facts.create_returning;
        steps.push(CompositeStep {
            key: step.operation.clone(),
            local: format!("step_{}", to_snake_case(&step.operation)),
            label: step_label,
            exec_in: format!(
                "crate::api::{}::{}_handler::{}_exec_in",
                facts.domain, facts.entity_table, route.fn_name
            ),
            response_type: format!(
                "crate::domain::{}::{}::dto_response::{}Response",
                facts.domain, facts.entity_table, facts.entity_name
            ),
            request_body: plan
                .request_body
                .clone()
                .unwrap_or_else(|| "serde_json::Value".to_string()),
            entity_title: title,
            domain: step_domain.clone(),
            bindings,
            sample,
            required_class_refs,
        });
    }
    let snake = to_snake_case(&op.name);
    let authorize_fn = render_authorize_fn_with_injected(
        &snake,
        &op.name,
        service,
        &op.capabilities,
        None,
        ctx.response_type,
        ctx.surface,
        ctx.fields,
        ctx.entity_title,
        false,
        ctx.machine_states,
        &[],
    )?;
    let throws: Vec<String> = op
        .throws
        .iter()
        .filter_map(|json| json.get("name").and_then(serde_json::Value::as_str))
        .map(str::to_string)
        .collect();
    let mut route = ServiceOpRoute {
        service: service.to_string(),
        op_name: op.name.clone(),
        fn_name: format!("service_op_{snake}"),
        snake: snake.clone(),
        capabilities: op.capabilities.clone(),
        authorize_fn,
        execution: ExecutionKind::Composite {
            plan: CompositePlan {
                steps,
                request_struct: format!(
                    "{}CompositeRequest",
                    codegraph_naming::to_pascal_case(&op.name)
                ),
                begin_unit,
                publish_conn: ctx.body.unit_conn.clone(),
                publish: String::new(),
            },
        },
        record_load: false,
        record_unread: false,
        authorize_async: false,
        authorize_unit: false,
        self_guard_block: String::new(),
        separation: None,
        client_guard: None,
        client_caller_guard: None,
        api_key: super::policy::api_key_gate(ctx.surface, &op.capabilities),
        injected_guard: None,
        invariant_block: None,
        create_guard_block: String::new(),
        create_invariant_block: String::new(),
        throws,
        raise_responses: Vec::new(),
        render_facts: ctx.render_facts.clone(),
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
    // Issue #968: refused by name — a composite writes several records.
    super::separation::attach(
        &mut route,
        &super::separation::AttachInput {
            rbac: ctx.config.rbac.as_ref(),
            record_type: "",
            row_lock: ctx.body.row_lock,
            key_bypass: true,
        },
    )?;
    route.execution_block = super::render::render_execution_block(&route);
    Ok(route)
}

/// `8-4-4-4-12` hex digits: the boundary sample of a `uuid::Uuid` member.
fn uuid_shaped(value: &str) -> bool {
    let parts: Vec<&str> = value.split('-').collect();
    parts.len() == 5
        && [8usize, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(len, part)| part.len() == *len && part.chars().all(|c| c.is_ascii_hexdigit()))
}

#[cfg(test)]
mod tests {
    use super::uuid_shaped;

    #[test]
    fn a_uuid_sample_is_recognised() {
        assert!(uuid_shaped("00000000-0000-0000-0000-000000000000"));
        assert!(!uuid_shaped("contract-sample"));
        assert!(!uuid_shaped("2026-01-01"));
    }
}
