//! Approval chain orchestration (client-generic).

use uuid::Uuid;

use crate::engine::ApprovalRequest;
use crate::error::WorkflowError;
use crate::tx::{WfParam, WorkflowTx};
use crate::types::{ApprovalAuthority, Approver, PendingApproval};

/// What a caller wants to do with an awaited approval step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StepAction {
    Approve,
    Reject,
    Delegate,
}

/// The approval rules, all of them. Every decision and delegation passes here
/// before it writes anything.
///
/// - The step's role or a higher one decides, and so does whoever was given
///   the step.
/// - The requester may always reject (that withdraws the request), but not
///   approve or delegate it, unless the chain allows own approval.
pub(crate) async fn authorize(
    tx: &dyn WorkflowTx,
    approver: &Approver,
    request: &ApprovalRequest,
    action: StepAction,
) -> Result<(), WorkflowError> {
    let role = match &approver.authority {
        ApprovalAuthority::Any => return Ok(()),
        ApprovalAuthority::Role(role) => role,
    };

    if request.requested_by == Some(approver.id) {
        if action == StepAction::Reject {
            return Ok(());
        }
        if !approver
            .policy
            .allows_own_approval(&request.from, &request.to)
        {
            return Err(WorkflowError::OwnRequest);
        }
    }

    if approver.policy.role_reaches(role, &request.step.role)
        || is_delegate(tx, request, approver.id).await?
    {
        return Ok(());
    }
    Err(WorkflowError::ApproverRoleRequired {
        role: request.step.role.clone(),
    })
}

/// Whether the awaited step was delegated to `actor` in the current request
/// (see [`get_pending_step`] for why the time decides that).
async fn is_delegate(
    tx: &dyn WorkflowTx,
    request: &ApprovalRequest,
    actor: Uuid,
) -> Result<bool, WorkflowError> {
    let row = tx
        .query_one(
            r#"SELECT d.id
               FROM platform.approval_decision d
               JOIN platform.workflow_instance i ON i.id = d.instance_id
               WHERE d.instance_id = $1
                 AND d.step_id = $2
                 AND d.actor_id = $3
                 AND d.decision = 'delegated'
                 AND d.decided_at >= i.updated_at
               LIMIT 1"#,
            &[
                WfParam::Uuid(request.instance_id),
                WfParam::Uuid(request.step.step_id),
                WfParam::Uuid(actor),
            ],
        )
        .await?;
    Ok(row.is_some())
}

/// Get the next pending approval step for a workflow instance.
///
/// Only approvals of the current request count. Asking for approval stamps
/// the instance's `updated_at`, and nothing else updates the instance while
/// it waits, so an earlier decision belongs to an earlier request (one that
/// was rejected, or a transition the record has since come back to).
pub async fn get_pending_step(
    conn: &dyn WorkflowTx,
    definition_id: Uuid,
    instance_id: Uuid,
    from: &str,
    to: &str,
) -> Result<Option<PendingApproval>, WorkflowError> {
    let row = conn
        .query_one(
            r#"SELECT s.id, s.step_order, s.role, s.is_required, s.timeout_hours,
                      (SELECT t.fires_at FROM platform.workflow_timer t
                       WHERE t.instance_id = $4 AND NOT t.is_fired
                         AND t.timer_type = 'approval_step_timeout'
                       LIMIT 1) AS deadline
               FROM platform.approval_step s
               WHERE s.definition_id = $1
                 AND s.transition_from = $2
                 AND s.transition_to = $3
                 AND NOT EXISTS (
                     SELECT 1 FROM platform.approval_decision d
                     JOIN platform.workflow_instance i ON i.id = d.instance_id
                     WHERE d.step_id = s.id
                       AND d.instance_id = $4
                       AND d.decision = 'approved'
                       AND d.decided_at >= i.updated_at
                 )
               ORDER BY s.step_order ASC
               LIMIT 1"#,
            &[
                WfParam::Uuid(definition_id),
                WfParam::Str(from.to_string()),
                WfParam::Str(to.to_string()),
                WfParam::Uuid(instance_id),
            ],
        )
        .await?;

    match row {
        Some(r) => {
            let step_id = r.get_uuid("id")?;
            let step_order = r.get_i32("step_order")?;
            let role = r.get_string("role")?;
            let is_required = r.get_bool("is_required")?;
            let timeout_hours = r.get_opt_i32("timeout_hours")?;
            let deadline = r.get_opt_datetime("deadline")?;
            Ok(Some(PendingApproval {
                step_id,
                step_order,
                role,
                is_required,
                timeout_hours,
                deadline,
            }))
        }
        None => Ok(None),
    }
}

/// Check if all required approval steps are complete.
pub async fn is_chain_complete(
    conn: &dyn WorkflowTx,
    definition_id: Uuid,
    instance_id: Uuid,
    from: &str,
    to: &str,
) -> Result<bool, WorkflowError> {
    let pending = get_pending_step(conn, definition_id, instance_id, from, to).await?;
    match pending {
        None => Ok(true),
        Some(step) => Ok(!step.is_required),
    }
}
