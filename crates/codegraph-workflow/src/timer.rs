//! Workflow timers: deadlines, reminders and approval timeouts.
//!
//! A timer starts when a record enters the state it is configured on, or when
//! an approval step with `timeout_hours` starts to wait. Leaving the state
//! cancels it. `is_fired` means "done": fired, cancelled or refused.
//!
//! [`process_pending_timers`] is client-generic: the Cloudflare Worker slice
//! runs it from its scheduled handler for its own domain; the monolith runs the
//! host-only [`TimerService`] tokio loop for every domain.
//!
//! **Each timer fires in one transaction of its own** ([`fire`]), which locks
//! the workflow instance first, as every transition does. A sweep that held a
//! timer row while another transaction made the transition blocked itself: that
//! transition cancels the instance's timers.

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::definition::WorkflowDefinition;
use crate::error::WorkflowError;
use crate::machine_runtime::MachineGuards;
use crate::service::WorkflowService;
use crate::tx::{WfParam, WorkflowTx};
use crate::types::{
    ApprovalContext, ApprovalDecision, Approver, PendingApproval, TransitionContext, TriggerSource,
};

/// The timer of a waiting approval step (`timeout_hours`). A configured
/// `approval_timeout` timer does the same, counted from entering its state.
pub const STEP_TIMEOUT: &str = "approval_step_timeout";

/// How long a timer waits after a server fault, so one that keeps failing does
/// not hold up the others.
const RETRY_MINUTES: i64 = 5;

/// Start one timer; when it fires.
async fn start(
    tx: &dyn WorkflowTx,
    tenant_id: Uuid,
    instance_id: Uuid,
    timer_type: &str,
    hours: i64,
    target_state: Option<&str>,
) -> Result<DateTime<Utc>, WorkflowError> {
    let fires_at = Utc::now() + chrono::Duration::hours(hours);
    tx.execute(
        r#"INSERT INTO platform.workflow_timer
           (tenant_id, instance_id, timer_type, fires_at, target_state)
           VALUES ($1, $2, $3, $4, $5)"#,
        &[
            WfParam::Uuid(tenant_id),
            WfParam::Uuid(instance_id),
            WfParam::Str(timer_type.to_string()),
            WfParam::DateTime(fires_at),
            target_state
                .map(|state| WfParam::Str(state.to_string()))
                .unwrap_or(WfParam::Null("text")),
        ],
    )
    .await?;
    Ok(fires_at)
}

/// The record entered `state`: cancel the timers of the state it left and
/// start this one's. Every way into a state calls it.
pub(crate) async fn enter_state(
    tx: &dyn WorkflowTx,
    tenant_id: Uuid,
    instance_id: Uuid,
    definition: &WorkflowDefinition,
    state: &str,
) -> Result<(), WorkflowError> {
    tx.execute(
        "UPDATE platform.workflow_timer SET is_fired = true \
         WHERE instance_id = $1 AND NOT is_fired",
        &[WfParam::Uuid(instance_id)],
    )
    .await?;
    for timer in definition.timers_for_state(state) {
        start(
            tx,
            tenant_id,
            instance_id,
            &timer.timer_type,
            timer.duration_hours,
            timer.target_state.as_deref(),
        )
        .await?;
    }
    Ok(())
}

/// The instance now waits for `step`, or no longer for any: cancel the last
/// step's timeout and start this one's. The timers of the state the record is
/// still in run on.
pub(crate) async fn await_step(
    tx: &dyn WorkflowTx,
    tenant_id: Uuid,
    instance_id: Uuid,
    step: Option<&mut PendingApproval>,
) -> Result<(), WorkflowError> {
    tx.execute(
        "UPDATE platform.workflow_timer SET is_fired = true \
         WHERE instance_id = $1 AND NOT is_fired AND timer_type = $2",
        &[
            WfParam::Uuid(instance_id),
            WfParam::Str(STEP_TIMEOUT.to_string()),
        ],
    )
    .await?;
    if let Some(step) = step {
        step.deadline = match step.timeout_hours {
            Some(hours) => Some(
                start(
                    tx,
                    tenant_id,
                    instance_id,
                    STEP_TIMEOUT,
                    i64::from(hours),
                    None,
                )
                .await?,
            ),
            None => None,
        };
    }
    Ok(())
}

/// Fire the due timers of `domain`, or of every domain. `tx` only lists them
/// and is committed before the first one fires. A timer that fails is logged
/// and does not stop the others.
///
/// The list crosses organizations. A worker may be connected as `app_user`,
/// whose row-level security hides other organizations, so for one domain it
/// asks `platform.due_workflow_timers` (0019), which returns ids only. The
/// monolith's timer service has the owner's connection.
pub async fn process_pending_timers(
    tx: &mut dyn WorkflowTx,
    domain: Option<&str>,
    workflow_service: &dyn WorkflowService,
) -> Result<(), WorkflowError> {
    let rows = match domain {
        Some(domain) => {
            tx.query_all(
                "SELECT id, tenant_id FROM platform.due_workflow_timers($1, 100)",
                &[WfParam::Str(domain.to_string())],
            )
            .await
        }
        None => {
            tx.query_all(
                "SELECT id, tenant_id FROM platform.workflow_timer \
                 WHERE fires_at <= now() AND NOT is_fired \
                 ORDER BY fires_at LIMIT 100",
                &[],
            )
            .await
        }
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            let _ = tx.rollback().await;
            return Err(error);
        }
    };
    tx.commit().await?;

    for row in rows {
        let timer_id = row.get_uuid("id")?;
        let tenant_id = row.get_uuid("tenant_id")?;
        if let Err(error) = workflow_service.fire_timer(tenant_id, timer_id).await {
            tracing::warn!(%timer_id, "workflow timer failed: {error}");
        }
    }
    Ok(())
}

/// Fire one timer, in the caller's transaction, which it commits. Nothing
/// happens when the timer was cancelled or fired since it was listed.
pub(crate) async fn fire(
    tx: &mut dyn WorkflowTx,
    tenant_id: Uuid,
    timer_id: Uuid,
    app_guards: Option<&dyn MachineGuards>,
) -> Result<(), WorkflowError> {
    crate::engine::set_rls_org(tx, tenant_id, None, None).await?;

    // The instance before the timer: the order every transition takes them in.
    let instance = tx
        .query_one(
            r#"SELECT i.id, i.entity_id, i.current_state, d.domain, d.entity_table
               FROM platform.workflow_instance i
               JOIN platform.workflow_definition d ON d.id = i.definition_id
               WHERE i.id = (SELECT instance_id FROM platform.workflow_timer WHERE id = $1)
               FOR UPDATE OF i"#,
            &[WfParam::Uuid(timer_id)],
        )
        .await?;
    let timer = tx
        .query_one(
            r#"SELECT timer_type, target_state FROM platform.workflow_timer
               WHERE id = $1 AND NOT is_fired"#,
            &[WfParam::Uuid(timer_id)],
        )
        .await?;
    let (Some(instance), Some(timer)) = (instance, timer) else {
        return tx.commit().await;
    };
    mark_done(tx, timer_id).await?;

    let instance_id = instance.get_uuid("id")?;
    let entity_id = instance.get_uuid("entity_id")?;
    let current_state = instance.get_string("current_state")?;
    let domain = instance.get_string("domain")?;
    let entity_table = instance.get_string("entity_table")?;
    let timer_type = timer.get_string("timer_type")?;
    let awaited = crate::engine::awaited_transition(&current_state);

    match timer_type.as_str() {
        "deadline" => {
            let Some(target_state) = timer.get_opt_string("target_state")? else {
                tracing::warn!("deadline of {domain}.{entity_table} {entity_id} has no target");
                return tx.commit().await;
            };
            // A record that waits for approval is still in the state the
            // deadline is about: the deadline ends the request.
            if let Some((from, _)) = awaited {
                tx.execute(
                    r#"UPDATE platform.workflow_instance
                       SET current_state = $1, updated_at = now() WHERE id = $2"#,
                    &[WfParam::Str(from.to_string()), WfParam::Uuid(instance_id)],
                )
                .await?;
            }
            let ctx = TransitionContext {
                tenant_id,
                entity_id,
                domain,
                entity_table,
                target_state,
                actor_id: None,
                correlation_id: Uuid::new_v4(),
                idempotency_key: None,
                comment: Some("auto-transition by timer".to_string()),
                entity_data: serde_json::Value::Null,
                trigger_source: TriggerSource::Timer,
                session_user_id: None,
                session_api_key_id: None,
            };
            crate::engine::transition_with_guards(tx, &ctx, app_guards)
                .await
                .map(|_| ())
        }
        STEP_TIMEOUT | "approval_timeout" => {
            if awaited.is_none() {
                return tx.commit().await;
            }
            let step =
                crate::engine::awaited_approval(tx, tenant_id, &domain, &entity_table, entity_id)
                    .await?
                    .request
                    .step;
            let (decision, comment) = if step.is_required {
                (
                    ApprovalDecision::Rejected,
                    "auto-rejected: approval timeout",
                )
            } else {
                (
                    ApprovalDecision::Approved,
                    "auto-approved: optional step timeout",
                )
            };
            let ctx = ApprovalContext {
                tenant_id,
                entity_id,
                domain,
                entity_table,
                approver: Approver::system(),
                decision,
                correlation_id: Uuid::new_v4(),
                idempotency_key: None,
                comment: Some(comment.to_string()),
                session_user_id: None,
                session_api_key_id: None,
            };
            crate::engine::approval_action(tx, &ctx).await.map(|_| ())
        }
        "reminder" => {
            tracing::info!("reminder fired for entity {entity_id} in {domain}.{entity_table}");
            tx.commit().await
        }
        other => {
            tracing::warn!("unknown timer type: {other}");
            tx.commit().await
        }
    }
}

async fn mark_done(tx: &dyn WorkflowTx, timer_id: Uuid) -> Result<(), WorkflowError> {
    tx.execute(
        "UPDATE platform.workflow_timer SET is_fired = true WHERE id = $1",
        &[WfParam::Uuid(timer_id)],
    )
    .await
    .map(|_| ())
}

/// After [`fire`] failed and its transaction was rolled back: drop a timer the
/// workflow refuses (it would be refused again), and put one that met a server
/// fault back for later.
pub(crate) async fn settle_refused(
    tx: &mut dyn WorkflowTx,
    tenant_id: Uuid,
    timer_id: Uuid,
    error: &WorkflowError,
) -> Result<(), WorkflowError> {
    crate::engine::set_rls_org(tx, tenant_id, None, None).await?;
    let refused = match error {
        WorkflowError::ConcurrentModification => false,
        // The record itself is gone.
        WorkflowError::WriteBothFailed(_) => true,
        other => other.http().0 < 500,
    };
    if refused {
        mark_done(tx, timer_id).await?;
    } else {
        tx.execute(
            "UPDATE platform.workflow_timer SET fires_at = $2 WHERE id = $1 AND NOT is_fired",
            &[
                WfParam::Uuid(timer_id),
                WfParam::DateTime(Utc::now() + chrono::Duration::minutes(RETRY_MINUTES)),
            ],
        )
        .await?;
    }
    tx.commit().await
}

#[cfg(not(target_arch = "wasm32"))]
mod host {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::tx::WorkflowClient;

    pub struct TimerService {
        client: Arc<dyn WorkflowClient>,
        workflow_service: Arc<dyn WorkflowService>,
        poll_interval: Duration,
    }

    impl TimerService {
        pub fn new(
            db: sea_orm::DatabaseConnection,
            workflow_service: Arc<dyn WorkflowService>,
            poll_interval: Duration,
        ) -> Self {
            Self {
                client: Arc::new(crate::engine::SeaOrmWorkflowClient::new(db)),
                workflow_service,
                poll_interval,
            }
        }

        pub async fn run(&self, shutdown: tokio_util::sync::CancellationToken) {
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(self.poll_interval) => {
                        if let Err(e) = self.sweep_all_domains().await {
                            tracing::error!("timer service error: {e}");
                        }
                    }
                    _ = shutdown.cancelled() => {
                        tracing::info!("timer service shutting down");
                        return;
                    }
                }
            }
        }

        /// The monolith sweeps every domain it owns (no per-domain worker).
        async fn sweep_all_domains(&self) -> Result<(), WorkflowError> {
            let mut tx = self.client.begin().await?;
            process_pending_timers(tx.as_mut(), None, self.workflow_service.as_ref()).await
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use host::TimerService;
