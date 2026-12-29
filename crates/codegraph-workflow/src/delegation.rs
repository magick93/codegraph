//! Delegation operations (client-generic).

use uuid::Uuid;

use crate::approval::{StepAction, authorize};
use crate::error::WorkflowError;
use crate::tx::{WfParam, WorkflowTx};
use crate::types::DelegationContext;

/// Give the awaited approval step to another member of the organization, who
/// may then decide it whatever their role. It lasts for this step of this
/// request. Runs inside the caller's transaction, with RLS session variables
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

    let request = crate::engine::awaited_approval(
        tx,
        ctx.tenant_id,
        &ctx.domain,
        &ctx.entity_table,
        ctx.entity_id,
    )
    .await?
    .request;
    authorize(tx, &ctx.approver, &request, StepAction::Delegate).await?;

    if request.requested_by == Some(ctx.to_actor_id)
        && !ctx
            .approver
            .policy
            .allows_own_approval(&request.from, &request.to)
    {
        return Err(WorkflowError::InvalidDelegate(
            "the delegate asked for this approval",
        ));
    }
    if !is_member(tx, ctx.tenant_id, ctx.to_actor_id).await? {
        return Err(WorkflowError::InvalidDelegate(
            "the delegate is not a member of the organization",
        ));
    }

    tx.execute(
        r#"INSERT INTO platform.approval_decision
           (tenant_id, instance_id, step_id, actor_id, delegated_from, decision, correlation_id, comment)
           VALUES ($1, $2, $3, $4, $5, 'delegated', $6, $7)"#,
        &[
            WfParam::Uuid(ctx.tenant_id),
            WfParam::Uuid(request.instance_id),
            WfParam::Uuid(request.step.step_id),
            WfParam::Uuid(ctx.to_actor_id),
            WfParam::Uuid(ctx.approver.id),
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

/// Whether `user` belongs to the organization, asked of the function the auth
/// middleware resolves sessions with: the serving role cannot read the
/// membership tables.
async fn is_member(
    tx: &dyn WorkflowTx,
    tenant_id: Uuid,
    user: Uuid,
) -> Result<bool, WorkflowError> {
    tx.query_one(
        "SELECT (public.resolve_jwt_context_for_org($1, $2) ->> 'forbidden') IS NULL AS is_member",
        &[WfParam::Uuid(user), WfParam::Uuid(tenant_id)],
    )
    .await?
    .map_or(Ok(false), |row| row.get_bool("is_member"))
}
