//! Delegation operations (client-generic).

use crate::error::WorkflowError;
use crate::tx::{WfParam, WorkflowTx};
use crate::types::DelegationContext;

/// Execute a delegation: record a 'delegated' decision from one actor to
/// another. Runs inside the caller's transaction, with RLS session variables
/// set so the per-request worker connection can reach `platform.*` rows.
pub async fn execute_delegation(
    tx: &mut dyn WorkflowTx,
    ctx: &DelegationContext,
) -> Result<(), WorkflowError> {
    crate::engine::set_rls_org(
        tx,
        ctx.tenant_id,
        ctx.session_user_id,
        ctx.session_api_key_id,
    )
    .await?;

    let awaited = crate::engine::awaited_approval(
        tx,
        ctx.tenant_id,
        &ctx.domain,
        &ctx.entity_table,
        ctx.entity_id,
    )
    .await?;

    tx.execute(
        r#"INSERT INTO platform.approval_decision
           (tenant_id, instance_id, step_id, actor_id, delegated_from, decision, correlation_id, comment)
           VALUES ($1, $2, $3, $4, $5, 'delegated', $6, $7)"#,
        &[
            WfParam::Uuid(ctx.tenant_id),
            WfParam::Uuid(awaited.instance_id),
            WfParam::Uuid(awaited.step.step_id),
            WfParam::Uuid(ctx.to_actor_id),
            WfParam::Uuid(ctx.from_actor_id),
            WfParam::Uuid(ctx.correlation_id),
            ctx.reason
                .clone()
                .map(WfParam::Str)
                .unwrap_or(WfParam::Null("text")),
        ],
    )
    .await?;

    tx.commit().await?;

    Ok(())
}
