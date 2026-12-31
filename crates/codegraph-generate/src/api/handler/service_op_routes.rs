//! The service-op route post-pass of the handler generator (split from
//! `mod.rs` for the #751 function budget): attach the handler-level invariant
//! and guard blocks, the publish arguments and the case signals, then
//! re-render every route's execution block once.

use std::sync::Arc;

use codegraph_core::traits::GraphQuerier;

use super::guards::GuardBlocks;
use super::invariants::{InvariantBlocks, build_transition_invariant_block};
use super::producer;
use crate::ProjectConfig;
use crate::ddd::service_ops::ServiceOpRoute;
use crate::error::Result;
use crate::events::producer::ProducerPlanIndex;

/// What the post-pass reads besides the routes.
pub(super) struct FinishCtx<'a> {
    pub db: &'a dyn GraphQuerier,
    pub project: &'a ProjectConfig,
    pub producer_plans: Option<&'a Arc<ProducerPlanIndex>>,
    pub domain: &'a str,
    pub schema_title: &'a str,
    pub module_name: &'a str,
    pub entity_name: &'a str,
    pub param_name: &'a str,
    /// The template's 409 line is gated on the PRE-RENDERED create block
    /// (which a members-only root also carries): the dedup follows the SAME
    /// predicate, not the entity's own plans.
    pub documents_invariant_409: bool,
    pub invariant_enforcement: &'a crate::ddd::invariants::InvariantEnforcement,
    pub guard_blocks: &'a GuardBlocks,
    pub invariant_blocks: &'a InvariantBlocks,
    /// The domain holds a hand-written body (issue #1115).
    pub composable: bool,
}

/// Finish the routes in place.
pub(super) async fn finish_routes(
    service_ops: &mut [ServiceOpRoute],
    ctx: &FinishCtx<'_>,
) -> Result<()> {
    let FinishCtx {
        db,
        project,
        producer_plans,
        domain,
        schema_title,
        module_name,
        entity_name,
        param_name,
        documents_invariant_409,
        invariant_enforcement,
        guard_blocks,
        invariant_blocks,
        composable,
    } = *ctx;
    // The two arms run INDEPENDENTLY: a root with no own invariants whose
    // aggregate MEMBERS carry them still renders the create block (and its
    // 409), and a members-only root has no transition block to attach.
    for route in service_ops.iter_mut() {
        // Issue #767: a create-shaped action splices the same create
        // invariant block, and the template documents the 409 beside
        // the 201 — so a declared `throws Conflict` must not
        // double-document it (the Update arm's rule, one plane over).
        if documents_invariant_409
            && matches!(
                route.execution,
                crate::ddd::service_ops::ExecutionKind::Create { .. }
            )
        {
            route.raise_responses.retain(|raise| raise.status != 409);
        }
        if !invariant_enforcement.is_empty()
            && matches!(
                route.execution,
                crate::ddd::service_ops::ExecutionKind::Update { .. }
                    | crate::ddd::service_ops::ExecutionKind::Manual { state: Some(_), .. }
            )
            && route.record_load
        {
            route.invariant_block = Some(build_transition_invariant_block(
                domain,
                entity_name,
                invariant_enforcement,
            ));
            // The invariant 409 is now part of the surface's base
            // set (the template documents it beside the machine
            // arm), so a declared `throws Conflict` on this route
            // must NOT double-document 409 (issue #665 review M2 —
            // the routes-level `covered_statuses` cannot see the
            // block, which attaches only here).
            route.raise_responses.retain(|raise| raise.status != 409);
        }
        // The create-shaped arm splices the same two handler-level
        // blocks the CRUD create handler carries (the #338
        // create-eligibility guards and the #666 slice-4d create
        // invariants) — they are rendered from `guard_blocks` /
        // `invariant_blocks`, which the routes plane cannot see.
        if matches!(
            route.execution,
            crate::ddd::service_ops::ExecutionKind::Create { .. }
        ) {
            route.create_guard_block = guard_blocks.create_guard_block.clone();
            route.create_invariant_block = invariant_blocks.create_block.clone();
        }
    }
    producer::attach_publish_args(
        service_ops,
        producer_plans,
        domain,
        schema_title,
        module_name,
        entity_name,
    );
    // Issue #778: the execution blocks are pre-rendered from the
    // route, so every route is re-rendered ONCE here — after the
    // post-pass attached the invariant/guard slots above, before
    // `service_ops` moves into the template context.
    for route in service_ops.iter_mut() {
        route.execution_block = crate::ddd::service_ops::render::render_execution_block(route);
        // Issue #1104: a composite step also gets its non-committing
        // `_exec_in` callable.
        if route.composite_step {
            route.exec_in_block = crate::ddd::service_ops::render::render_exec_in_block(route);
        }
        route.job_fns = crate::ddd::service_ops::render::render_job_fns(route);
        route.doc = crate::ddd::service_ops::operation_doc(route);
        // Issue #1115: a hand-written body composes the domain's operations
        // through their `{fn}_in` callables.
        if composable {
            route.in_block =
                crate::ddd::service_ops::render::render_in_block(route).unwrap_or_default();
            route.decide_block =
                crate::ddd::service_ops::render::render_decide_block(route).unwrap_or_default();
        }
    }
    // Host-raised case listeners (pherolang#452): an operation a
    // case listens for signals its domain event once it succeeded.
    if !project.is_workers_topology() {
        for route in service_ops.iter_mut() {
            let events = crate::cases::events::signalled_events(db, &route.service, &route.op_name)
                .await
                .map_err(|e| crate::error::Error::Config(e.to_string()))?;
            if !events.is_empty() && route.record_load && !route.render_facts.nested_child {
                route.execution_block = crate::cases::events::wrap_with_signals(
                    &route.execution_block,
                    schema_title,
                    param_name,
                    &format!("{}.{}", route.service, route.op_name),
                    &events,
                    crate::cases::events::SignalledAnswer::Response,
                );
                // Each record's success would have to signal its own event.
                route.decide_block = String::new();
                if !route.in_block.is_empty() {
                    route.in_block = crate::cases::events::wrap_with_signals(
                        &route.in_block,
                        schema_title,
                        param_name,
                        &format!("{}.{}", route.service, route.op_name),
                        &events,
                        crate::cases::events::SignalledAnswer::Record(&format!(
                            "crate::domain::{domain}::{module_name}::dto_response::{entity_name}Response"
                        )),
                    );
                }
            }
        }
    }
    // The exec fn binds the loaded record for its authorize gate
    // and execution block; a route whose gate and block read
    // neither keeps the load (it is the 404 existence check) under
    // the conventional unused spelling.
    for route in service_ops.iter_mut() {
        route.record_unread = route.authorize_fn.as_deref().is_none_or(str::is_empty)
            && !crate::rust_usage::uses_ident(&route.execution_block, "response");
    }
    Ok(())
}
