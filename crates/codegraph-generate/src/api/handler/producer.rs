//! Handler-side producer wiring (issue #820 slice b, split from `mod.rs` for
//! the #751 file budget): attach the outgoing-event argument to publishing
//! Update routes before the execution blocks are re-rendered.

use std::sync::Arc;

use crate::ddd::service_ops::{ExecutionKind, ServiceOpRoute};
use crate::events::producer::ProducerPlanIndex;
use crate::events::producer::render::render_handler_call;

/// Attach `route.publish_arg` for every Update route (and single-write
/// statement body, issue #844) whose operation owns a
/// planned event. A no-op without a plan index (the flag is off, or no
/// entity publishes), so the route set stays byte-identical.
pub(super) fn attach_publish_args(
    service_ops: &mut [ServiceOpRoute],
    plans: Option<&Arc<ProducerPlanIndex>>,
    domain: &str,
    schema_title: &str,
    module_name: &str,
    entity_name: &str,
) {
    let Some(index) = plans else {
        return;
    };
    let plans = index.for_entity(domain, schema_title);
    for route in service_ops.iter_mut() {
        // A composite (issue #1104) publishes in its own handler, after its
        // last step, from the steps' records.
        if let ExecutionKind::Composite { plan } = &mut route.execution {
            let op_plans: Vec<_> = plans
                .iter()
                .filter(|p| {
                    p.service == route.service
                        && p.op == route.op_name
                        && matches!(p.arm, crate::events::producer::ProducerArm::Composite)
                })
                .cloned()
                .collect();
            let first = plan
                .steps
                .first()
                .map(|step| step.local.clone())
                .unwrap_or_default();
            plan.publish = crate::events::producer::render::render_composite_publish(
                &op_plans,
                &plan.publish_conn,
                module_name,
                &format!("{first}.id"),
            );
        }
    }
    for route in service_ops {
        // Update routes publish through the command; a statement body only
        // through its single write site (issue #844) — a multi-write body
        // never plans, so it never reaches here with a plan either.
        let publishes = match &route.execution {
            ExecutionKind::Update { .. } => true,
            ExecutionKind::Body { plan } => plan.publishing_block.is_some(),
            _ => false,
        };
        if !publishes {
            continue;
        }
        let op_plans: Vec<_> = plans
            .iter()
            .filter(|plan| plan.service == route.service && plan.op == route.op_name)
            .cloned()
            .collect();
        if !op_plans.is_empty() {
            route.publish_arg = Some(render_handler_call(
                &op_plans,
                domain,
                module_name,
                entity_name,
            ));
        }
    }
}
