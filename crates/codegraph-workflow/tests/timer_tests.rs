//! Workflow timers, repeated requests and approval states over a real Postgres
//! (ignored; `DATABASE_URL`).
//!
//! The tables, the row-level security and the timer function are the generated
//! migrations' own text. Every leg runs twice, as the generated apps do: the
//! monolith sweeps every domain on the owner's connection, and a worker sweeps
//! its own domain as `app_user`.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::Arc;
use std::time::Duration;

use codegraph_workflow::engine::{SeaOrmWorkflowClient, SeaOrmWorkflowService};
use codegraph_workflow::{
    ApprovalContext, ApprovalDecision, Approver, TransitionContext, TriggerSource, WorkflowClient,
    WorkflowError, WorkflowService, WorkflowState, timer,
};
use sea_orm::{ConnectionTrait, Database, DatabaseBackend, DatabaseConnection, Statement};
use serde_json::{Value, json};
use uuid::Uuid;

const PLATFORM: &str = include_str!("../../codegraph-generate/templates/db/platform_schema.tera");
const TIMERS: &str = include_str!("../../codegraph-generate/templates/db/workflow_timers.tera");
/// `Active` needs an approval state (`dual_status_guards`).
const REQUIRED: Option<&str> = Some("dual_status:Active");
const PASSWORD: &str = "timer_gate_pw";

fn between<'a>(text: &'a str, from: &str, to: &str) -> &'a str {
    let start = text.find(from).unwrap_or_else(|| panic!("no `{from}`"));
    let end = start
        + text[start..]
            .find(to)
            .unwrap_or_else(|| panic!("no `{to}`"));
    &text[start..end]
}

/// The generated DDL of the workflow tables, with their policies.
fn ddl() -> String {
    [
        "CREATE FUNCTION public.get_current_org_id() RETURNS uuid LANGUAGE sql STABLE AS \
         $$ SELECT nullif(current_setting('app.organization_id', true), '')::uuid $$;",
        between(PLATFORM, "CREATE SCHEMA", "-- App registry"),
        between(
            PLATFORM,
            "ALTER TABLE platform.workflow_transition\n",
            "{% if",
        ),
        between(
            PLATFORM,
            "ALTER TABLE platform.workflow_definition ENABLE",
            "ALTER TABLE platform.installed_app ENABLE",
        ),
        // 0018's policy: the steps are shared.
        "CREATE POLICY shared_approval_step ON platform.approval_step FOR SELECT \
         USING (tenant_id = '00000000-0000-0000-0000-000000000000'::uuid);",
        &TIMERS.replace("{{ project.generator_name }}", "the gate"),
        "CREATE SCHEMA hr; CREATE TABLE hr.leave (id uuid PRIMARY KEY, status text NOT NULL);",
        "GRANT USAGE ON SCHEMA platform, hr TO app_user;",
        "GRANT SELECT, INSERT, UPDATE ON ALL TABLES IN SCHEMA platform, hr TO app_user;",
    ]
    .join("\n")
}

/// Draft -> Review (one hour, then Expired) -> Approved -> Active or Draft.
/// Review -> Approved needs an optional step (24 h), then a manager's (48 h).
/// Approved expires too, and Active requires an approval.
fn definition() -> Value {
    let state = |name: &str, to: &[(&str, Option<&str>)]| {
        let transitions: Vec<Value> = to
            .iter()
            .map(|(target, guard)| {
                json!({"actions": [], "description": null, "event": target,
                       "guard": guard.map(|g| json!({"name": g, "params": null})),
                       "target": target, "targets": []})
            })
            .collect();
        json!({"children": [], "description": null, "entry": [], "exit": [], "initial": null,
               "invoke": null, "name": name, "on_done": [], "output": null, "tags": [],
               "transitions": transitions, "type": "atomic"})
    };
    let timer = |on: &str, target: &str, hours: i64| {
        json!({"trigger_on_enter": on, "type": "deadline",
               "duration_hours": hours, "target_state": target})
    };
    json!({
        "machine": {"context": {"fields": []}, "id": "hr.leave", "initial": "Draft",
            "setup": null, "states": [
                state("Draft", &[("Review", None)]),
                state("Review", &[("Approved", None), ("Expired", None), ("Active", REQUIRED)]),
                state("Approved", &[("Active", REQUIRED), ("Review", None), ("Expired", None)]),
                state("Active", &[]),
                state("Expired", &[]),
            ]},
        "dual_status_guards": {"Active": "approved"},
        "timers": [timer("Review", "Expired", 1), timer("Approved", "Expired", 5)],
        "approval_chains": [{"transition_from": "Review", "transition_to": "Approved", "steps": [
            {"order": 1, "role": "lead", "is_required": false, "timeout_hours": 24},
            {"order": 2, "role": "manager", "is_required": true, "timeout_hours": 48},
        ]}],
    })
}

struct Gate {
    owner: DatabaseConnection,
    /// What the leg serves with: the owner, or `app_user`.
    serving: DatabaseConnection,
    service: Arc<SeaOrmWorkflowService>,
    domain: Option<&'static str>,
    tenant: Uuid,
}

struct Leave<'a> {
    gate: &'a Gate,
    id: Uuid,
}

impl Gate {
    async fn sql(&self, sql: &str) {
        self.owner
            .execute_unprepared(sql)
            .await
            .unwrap_or_else(|e| panic!("{e}: {sql}"));
    }

    async fn leave(&self) -> Leave<'_> {
        let id = Uuid::new_v4();
        self.sql(&format!("INSERT INTO hr.leave VALUES ('{id}', 'Draft')"))
            .await;
        Leave { gate: self, id }
    }

    /// One sweep. A sweep that waits for itself never ends.
    async fn sweep(&self) {
        let client = SeaOrmWorkflowClient::new(self.serving.clone());
        let mut tx = client.begin().await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(10),
            timer::process_pending_timers(tx.as_mut(), self.domain, self.service.as_ref()),
        )
        .await
        .expect("the timer sweep must not wait for its own transaction")
        .unwrap();
    }
}

impl Leave<'_> {
    async fn go(&self, to: &str, key: Option<Uuid>) -> Result<WorkflowState, WorkflowError> {
        self.gate
            .service
            .transition(TransitionContext {
                tenant_id: self.gate.tenant,
                entity_id: self.id,
                domain: "hr".into(),
                entity_table: "leave".into(),
                target_state: to.into(),
                actor_id: None,
                correlation_id: Uuid::new_v4(),
                idempotency_key: key,
                comment: None,
                entity_data: json!({}),
                trigger_source: TriggerSource::User,
                session_user_id: None,
                session_api_key_id: None,
            })
            .await
    }

    async fn decide(
        &self,
        decision: ApprovalDecision,
        key: Option<Uuid>,
    ) -> Result<WorkflowState, WorkflowError> {
        self.gate
            .service
            .approval_action(ApprovalContext {
                tenant_id: self.gate.tenant,
                entity_id: self.id,
                domain: "hr".into(),
                entity_table: "leave".into(),
                approver: Approver::system(),
                decision,
                correlation_id: Uuid::new_v4(),
                idempotency_key: key,
                comment: None,
                session_user_id: None,
                session_api_key_id: None,
            })
            .await
    }

    async fn approve(&self) -> WorkflowState {
        self.decide(ApprovalDecision::Approved, None).await.unwrap()
    }

    async fn state(&self) -> WorkflowState {
        self.gate
            .service
            .get_state(self.gate.tenant, "hr", "leave", self.id)
            .await
            .unwrap()
    }

    /// The record's own column, which every transition also writes.
    async fn status(&self) -> String {
        self.text(&format!(
            "SELECT status FROM hr.leave WHERE id = '{}'",
            self.id
        ))
        .await
    }

    async fn text(&self, sql: &str) -> String {
        self.gate
            .owner
            .query_one_raw(Statement::from_string(DatabaseBackend::Postgres, sql))
            .await
            .unwrap()
            .expect("a row")
            .try_get_by_index(0)
            .unwrap()
    }

    /// The open timers, `type->target` in order.
    async fn timers(&self) -> String {
        self.text(&format!(
            "SELECT coalesce(string_agg(t.timer_type || '->' || coalesce(t.target_state, '-'), ' ' \
             ORDER BY t.fires_at), '') FROM platform.workflow_timer t \
             JOIN platform.workflow_instance i ON i.id = t.instance_id \
             WHERE i.entity_id = '{}' AND NOT t.is_fired",
            self.id
        ))
        .await
    }

    /// Make this record's open timers of one type due.
    async fn due(&self, timer_type: &str) {
        self.gate
            .sql(&format!(
                "UPDATE platform.workflow_timer SET fires_at = now() - interval '1 minute' \
                 WHERE NOT is_fired AND timer_type = '{timer_type}' AND instance_id IN \
                 (SELECT id FROM platform.workflow_instance WHERE entity_id = '{}')",
                self.id
            ))
            .await;
    }

    /// In Review, waiting for the first step.
    async fn waiting(self) -> Self {
        self.go("Review", None).await.unwrap();
        self.go("Approved", None).await.unwrap();
        self
    }
}

async fn deadlines(gate: &Gate) {
    let late = gate.leave().await;
    let other = gate.leave().await;
    late.go("Review", None).await.unwrap();
    other.go("Review", None).await.unwrap();
    late.due("deadline").await;
    gate.sweep().await;
    assert_eq!(late.status().await, "Expired");
    assert_eq!(late.timers().await, "");
    assert_eq!(other.status().await, "Review", "its deadline is not due");

    // Two servers sweep at once: the timer fires once.
    let raced = gate.leave().await;
    raced.go("Review", None).await.unwrap();
    raced.due("deadline").await;
    tokio::join!(gate.sweep(), gate.sweep());
    let moves = raced
        .text(&format!(
            "SELECT count(*)::text FROM platform.workflow_transition t \
             JOIN platform.workflow_instance i ON i.id = t.instance_id \
             WHERE i.entity_id = '{}' AND t.to_state = 'Expired'",
            raced.id
        ))
        .await;
    assert_eq!(moves, "1");

    // The record left the state after the sweep listed its timer.
    let left = gate.leave().await.waiting().await;
    let timer: Uuid = left
        .text(&format!(
            "SELECT t.id::text FROM platform.workflow_timer t JOIN platform.workflow_instance i \
             ON i.id = t.instance_id WHERE i.entity_id = '{}' AND t.timer_type = 'deadline'",
            left.id
        ))
        .await
        .parse()
        .unwrap();
    left.approve().await;
    left.approve().await;
    gate.service.fire_timer(gate.tenant, timer).await.unwrap();
    assert_eq!(left.status().await, "Approved");

    // A deadline the workflow refuses is dropped, not retried.
    let refused = gate.leave().await;
    refused.go("Review", None).await.unwrap();
    gate.sql("UPDATE platform.workflow_timer SET target_state = 'Active' WHERE NOT is_fired AND timer_type = 'deadline'")
        .await;
    refused.due("deadline").await;
    gate.sweep().await;
    assert_eq!(refused.status().await, "Review");
    assert_eq!(refused.timers().await, "");
}

async fn approval_timers(gate: &Gate) {
    let leave = gate.leave().await.waiting().await;
    let waiting = leave.state().await;
    let step = &waiting.pending_approvals[0];
    assert_eq!((step.step_order, step.role.as_str()), (1, "lead"));
    assert!(
        step.deadline.is_some(),
        "the read shows when the step times out"
    );
    assert_eq!(waiting.approval_state.as_deref(), Some("awaiting_step_1"));
    assert_eq!(
        leave.timers().await,
        "deadline->Expired approval_step_timeout->-"
    );

    // An optional step that times out is approved; the required one's own
    // timeout starts, and rejects.
    leave.due(timer::STEP_TIMEOUT).await;
    gate.sweep().await;
    let waiting = leave.state().await;
    assert_eq!(waiting.pending_approvals[0].step_order, 2);
    assert_eq!(
        leave.timers().await,
        "deadline->Expired approval_step_timeout->-"
    );
}

async fn required_step_times_out(gate: &Gate) {
    let leave = gate.leave().await.waiting().await;
    leave.approve().await;
    assert_eq!(leave.state().await.pending_approvals[0].step_order, 2);
    leave.due(timer::STEP_TIMEOUT).await;
    gate.sweep().await;
    let rejected = leave.state().await;
    assert_eq!(rejected.current_state, "Review");
    assert_eq!(rejected.approval_state.as_deref(), Some("Rejected"));
    assert_eq!(
        leave.timers().await,
        "deadline->Expired",
        "the record never left Review, so its deadline runs on"
    );

    // Approved through approval: Review's deadline ends, Approved's starts.
    leave.go("Approved", None).await.unwrap();
    leave.approve().await;
    leave.approve().await;
    assert_eq!(leave.status().await, "Approved");
    assert_eq!(leave.timers().await, "deadline->Expired");
    leave.due("deadline").await;
    gate.sweep().await;
    assert_eq!(leave.status().await, "Expired");

    // A deadline ends a request that still waits.
    let expired = gate.leave().await.waiting().await;
    expired.due("deadline").await;
    gate.sweep().await;
    assert_eq!(expired.state().await.current_state, "Expired");
    assert_eq!(expired.timers().await, "");
}

async fn repeated_requests(gate: &Gate) {
    let (review, ask, approve) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let leave = gate.leave().await;
    assert!(!leave.go("Review", Some(review)).await.unwrap().replayed);
    let again = leave.go("Review", Some(review)).await.unwrap();
    assert!(again.replayed && again.current_state == "Review");

    leave.go("Approved", Some(ask)).await.unwrap();
    let again = leave.go("Approved", Some(ask)).await.unwrap();
    assert!(again.replayed && again.pending_approvals[0].step_order == 1);

    // Repeating the approval of step 1 must not approve step 2, even at once.
    let (a, b) = tokio::join!(
        leave.decide(ApprovalDecision::Approved, Some(approve)),
        leave.decide(ApprovalDecision::Approved, Some(approve)),
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.replayed, b.replayed, "one of the two did it");
    assert_eq!(leave.state().await.pending_approvals[0].step_order, 2);

    // The same key for something else.
    for conflict in [
        leave
            .decide(ApprovalDecision::Rejected, Some(approve))
            .await,
        gate.leave().await.go("Review", Some(review)).await,
        leave.go("Expired", Some(ask)).await,
    ] {
        assert!(
            matches!(conflict, Err(WorkflowError::IdempotencyConflict { .. })),
            "{conflict:?}"
        );
    }
}

/// `Active` requires an approval that still counts.
async fn required_approval(gate: &Gate) {
    let leave = gate.leave().await.waiting().await;
    leave.approve().await;
    leave.approve().await;
    assert_eq!(
        leave.state().await.approval_state.as_deref(),
        Some("Approved")
    );
    // Reopened: the approval is spent.
    leave.go("Review", None).await.unwrap();
    let refused = leave.go("Active", None).await;
    assert!(
        matches!(refused, Err(WorkflowError::DualStatusGuardFailed { .. })),
        "{refused:?}"
    );

    leave.go("Approved", None).await.unwrap();
    leave.approve().await;
    leave.approve().await;
    leave.go("Active", None).await.unwrap();
}

async fn run(root: &str, name: &str, worker: bool) {
    let owner = Database::connect(format!("{root}/{name}")).await.unwrap();
    let serving = if worker {
        let (_, host) = root.rsplit_once('@').expect("credentials in DATABASE_URL");
        Database::connect(format!("postgres://app_user:{PASSWORD}@{host}/{name}"))
            .await
            .unwrap()
    } else {
        owner.clone()
    };
    let gate = Gate {
        service: Arc::new(SeaOrmWorkflowService::new(serving.clone())),
        owner,
        serving,
        domain: worker.then_some("hr"),
        tenant: Uuid::new_v4(),
    };
    gate.sql(&ddl()).await;
    gate.sql(&format!(
        "INSERT INTO platform.workflow_definition \
           (tenant_id, name, domain, entity_table, status_field, initial_state, state_machine) \
         VALUES ('{nil}', 'hr.leave', 'hr', 'leave', 'status', 'Draft', '{definition}'); \
         INSERT INTO platform.approval_step (tenant_id, definition_id, transition_from, \
           transition_to, step_order, role, is_required, timeout_hours) \
         SELECT '{nil}', d.id, 'Review', 'Approved', s.* FROM platform.workflow_definition d, \
           (VALUES (1, 'lead', false, 24), (2, 'manager', true, 48)) s;",
        nil = Uuid::nil(),
        definition = definition(),
    ))
    .await;

    deadlines(&gate).await;
    approval_timers(&gate).await;
    required_step_times_out(&gate).await;
    repeated_requests(&gate).await;
    required_approval(&gate).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn timers_fire_and_repeats_change_nothing() {
    let base = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@127.0.0.1:5432/postgres".to_string());
    let (root, _) = base.rsplit_once('/').expect("a database in DATABASE_URL");
    let admin = Database::connect(&base).await.unwrap();
    admin
        .execute_unprepared(&format!(
            "DO $$ BEGIN CREATE ROLE app_user LOGIN; \
             EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$; \
             ALTER ROLE app_user PASSWORD '{PASSWORD}'"
        ))
        .await
        .unwrap();
    for worker in [false, true] {
        let name = format!("wf_timers_{}", Uuid::new_v4().simple());
        admin
            .execute_unprepared(&format!("CREATE DATABASE {name}"))
            .await
            .unwrap();
        let result = tokio::spawn({
            let (root, name) = (root.to_string(), name.clone());
            async move { run(&root, &name, worker).await }
        })
        .await;
        admin
            .execute_unprepared(&format!("DROP DATABASE {name} WITH (FORCE)"))
            .await
            .unwrap();
        result
            .unwrap_or_else(|e| panic!("{} leg: {e}", if worker { "worker" } else { "monolith" }));
    }
}
