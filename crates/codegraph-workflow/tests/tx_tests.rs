//! Parity tests for the client-generic workflow engine.
//!
//! Uses an in-memory [`WorkflowTx`]/[`WorkflowClient`] pair (the `Memory` row
//! backend) to prove the transition state machine behaves identically to the
//! pre-refactor SeaORM engine without needing a live Postgres. Since #816 the
//! definition row carries the machine kernel envelope (machine + hash +
//! status field), and the kernel decides the transition.

use std::sync::{Arc, Mutex};

use codegraph_workflow::{
    ApprovalAuthority, ApprovalContext, ApprovalDecision, ApprovalPolicy, Approver,
    DelegationContext, GenericWorkflowService, TransitionContext, TriggerSource, WfParam, WfRow,
    WfValue, WorkflowClient, WorkflowError, WorkflowService, WorkflowTx,
};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Default)]
struct FakeState {
    definition: Option<(Uuid, String, Vec<String>, Value, String)>,
    instance: Option<(Uuid, String, bool)>,
    /// Undecided approval steps: `(step, transition from, transition to)`.
    steps: Vec<(Uuid, String, String)>,
    /// Who asked for the awaited approval.
    requested_by: Option<Uuid>,
    /// The awaited step's delegate in the current request.
    delegate: Option<Uuid>,
    /// The user a delegation may name.
    member: Option<Uuid>,
    /// The parameters of the update that parked the instance.
    parked: Vec<WfParam>,
    /// Another request moved the instance first: its updates match no row.
    lost_race: bool,
    executed: Vec<String>,
    /// The parameters of the recorded approval decisions.
    decisions: Vec<Vec<WfParam>>,
    committed: bool,
    rolled_back: bool,
}

struct FakeTx {
    state: Arc<Mutex<FakeState>>,
}

impl FakeTx {
    fn new(state: Arc<Mutex<FakeState>>) -> Self {
        Self { state }
    }
}

/// A two-edge machine envelope (draft → active → closed) — the seeded shape.
fn machine_envelope(initial: &str) -> Value {
    let machine = json!({
        "context": {"fields": []},
        "id": "test",
        "initial": initial,
        "setup": null,
        "states": [
            {
                "children": [], "description": null, "entry": [], "exit": [],
                "initial": null, "invoke": null, "name": "draft",
                "on_done": [], "output": null, "tags": [],
                "transitions": [{
                    "actions": [], "description": null, "event": "active",
                    "guard": null, "target": "active", "targets": []
                }],
                "type": "atomic"
            },
            {
                "children": [], "description": null, "entry": [], "exit": [],
                "initial": null, "invoke": null, "name": "active",
                "on_done": [], "output": null, "tags": [],
                "transitions": [{
                    "actions": [], "description": null, "event": "closed",
                    "guard": null, "target": "closed", "targets": []
                }],
                "type": "atomic"
            },
            {
                "children": [], "description": null, "entry": [], "exit": [],
                "initial": null, "invoke": null, "name": "closed",
                "on_done": [], "output": null, "tags": [],
                "transitions": [],
                "type": "final"
            }
        ]
    });
    json!({
        "machine": machine,
        "machine_hash": codegraph_workflow::fnv1a_64_hex(
            codegraph_workflow::canonical_json(&machine).as_bytes()
        ),
    })
}

#[async_trait::async_trait]
impl WorkflowTx for FakeTx {
    async fn execute(
        &self,
        sql: &str,
        params: &[WfParam],
    ) -> Result<u64, codegraph_workflow::WorkflowError> {
        let mut state = self.state.lock().unwrap();
        state.executed.push(sql.to_string());
        if sql.contains("INSERT INTO platform.approval_decision") {
            state.decisions.push(params.to_vec());
        }
        if sql.contains("approval_requested_by") {
            state.parked = params.to_vec();
        }
        if state.lost_race && sql.contains("UPDATE platform.workflow_instance") {
            return Ok(0);
        }
        Ok(1)
    }

    async fn query_one(
        &self,
        sql: &str,
        params: &[WfParam],
    ) -> Result<Option<WfRow>, codegraph_workflow::WorkflowError> {
        let state = self.state.lock().unwrap();
        if sql.contains("d.decision = 'delegated'") {
            assert!(
                sql.contains("d.decided_at >= i.updated_at"),
                "only a delegation of the current request counts: {sql}"
            );
            let [_, WfParam::Uuid(step), WfParam::Uuid(actor)] = params else {
                panic!("the delegate lookup must name the step and the caller: {params:?}");
            };
            let awaited = state.steps.last().map(|(id, _, _)| id) == Some(step);
            return Ok((awaited && state.delegate == Some(*actor))
                .then(|| WfRow::Memory(vec![("id".to_string(), WfValue::Uuid(Uuid::new_v4()))])));
        }
        if sql.contains("resolve_jwt_context_for_org") {
            let WfParam::Uuid(user) = &params[0] else {
                panic!("the membership lookup must name the user first: {params:?}");
            };
            return Ok(Some(WfRow::Memory(vec![(
                "is_member".to_string(),
                WfValue::Bool(state.member == Some(*user)),
            )])));
        }
        if sql.contains("FROM platform.approval_step") {
            let [_, WfParam::Str(from), WfParam::Str(to), _] = params else {
                panic!("the step lookup must name the awaited transition: {params:?}");
            };
            return Ok(state
                .steps
                .iter()
                .find(|(_, f, t)| f == from && t == to)
                .map(|(id, _, _)| {
                    WfRow::Memory(vec![
                        ("id".to_string(), WfValue::Uuid(*id)),
                        ("step_order".to_string(), WfValue::I32(1)),
                        ("role".to_string(), WfValue::String("manager".to_string())),
                        ("is_required".to_string(), WfValue::Bool(true)),
                        ("timeout_hours".to_string(), WfValue::Null),
                        ("deadline".to_string(), WfValue::Null),
                    ])
                }));
        }
        if sql.contains("FROM platform.workflow_definition") {
            if let Some((id, initial, terminal, sm, status_field)) = &state.definition {
                return Ok(Some(WfRow::Memory(vec![
                    ("id".to_string(), WfValue::Uuid(*id)),
                    (
                        "initial_state".to_string(),
                        WfValue::String(initial.clone()),
                    ),
                    (
                        "terminal_states".to_string(),
                        WfValue::StringVec(terminal.clone()),
                    ),
                    ("state_machine".to_string(), WfValue::Json(sm.clone())),
                    (
                        "status_field".to_string(),
                        WfValue::String(status_field.clone()),
                    ),
                ])));
            }
            return Ok(None);
        }
        if sql.contains("FROM platform.workflow_instance") && sql.contains("definition_id") {
            if let Some((id, current, terminal)) = &state.instance {
                return Ok(Some(WfRow::Memory(vec![
                    ("id".to_string(), WfValue::Uuid(*id)),
                    (
                        "current_state".to_string(),
                        WfValue::String(current.clone()),
                    ),
                    ("is_terminal".to_string(), WfValue::Bool(*terminal)),
                    ("approval_state".to_string(), WfValue::Null),
                    (
                        "requested_by".to_string(),
                        state.requested_by.map_or(WfValue::Null, WfValue::Uuid),
                    ),
                ])));
            }
            return Ok(None);
        }
        Ok(None)
    }

    async fn query_all(
        &self,
        _sql: &str,
        _params: &[WfParam],
    ) -> Result<Vec<WfRow>, codegraph_workflow::WorkflowError> {
        Ok(Vec::new())
    }

    async fn commit(&mut self) -> Result<(), codegraph_workflow::WorkflowError> {
        self.state.lock().unwrap().committed = true;
        Ok(())
    }

    async fn rollback(&mut self) -> Result<(), codegraph_workflow::WorkflowError> {
        self.state.lock().unwrap().rolled_back = true;
        Ok(())
    }
}

struct FakeClient {
    state: Arc<Mutex<FakeState>>,
}

#[async_trait::async_trait]
impl WorkflowClient for FakeClient {
    async fn begin(&self) -> Result<Box<dyn WorkflowTx>, codegraph_workflow::WorkflowError> {
        Ok(Box::new(FakeTx::new(self.state.clone())))
    }
}

fn ctx(target_state: &str) -> TransitionContext {
    TransitionContext {
        tenant_id: Uuid::new_v4(),
        entity_id: Uuid::new_v4(),
        domain: "recruiting".to_string(),
        entity_table: "candidate".to_string(),
        target_state: target_state.to_string(),
        actor_id: None,
        correlation_id: Uuid::new_v4(),
        idempotency_key: None,
        comment: None,
        entity_data: serde_json::Value::Null,
        trigger_source: TriggerSource::User,
        session_user_id: None,
        session_api_key_id: None,
    }
}

#[test]
fn transition_commits_and_advances_state() {
    let def_id = Uuid::new_v4();
    let instance_id = Uuid::new_v4();
    let state = Arc::new(Mutex::new(FakeState {
        definition: Some((
            def_id,
            "draft".to_string(),
            vec!["closed".to_string()],
            machine_envelope("draft"),
            "status".to_string(),
        )),
        instance: Some((instance_id, "draft".to_string(), false)),
        ..Default::default()
    }));

    let service = GenericWorkflowService::new(FakeClient {
        state: state.clone(),
    });

    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(service.transition(ctx("active")))
        .expect("transition should succeed");

    assert_eq!(result.current_state, "active");
    assert!(!result.is_terminal);
    assert_eq!(result.available_transitions, vec!["closed".to_string()]);

    let state = state.lock().unwrap();
    assert!(state.committed, "transition must commit on success");
    assert!(!state.rolled_back);
    assert!(
        state
            .executed
            .iter()
            .any(|s| s.contains("INSERT INTO platform.workflow_transition")),
        "transition row must be recorded"
    );
    assert!(
        state
            .executed
            .iter()
            .any(|s| s.contains("UPDATE platform.workflow_instance")),
        "instance must be updated"
    );
}

#[test]
fn invalid_transition_rolls_back() {
    let def_id = Uuid::new_v4();
    let instance_id = Uuid::new_v4();
    let state = Arc::new(Mutex::new(FakeState {
        definition: Some((
            def_id,
            "draft".to_string(),
            vec!["closed".to_string()],
            machine_envelope("draft"),
            "status".to_string(),
        )),
        instance: Some((instance_id, "draft".to_string(), false)),
        ..Default::default()
    }));

    let service = GenericWorkflowService::new(FakeClient {
        state: state.clone(),
    });

    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(service.transition(ctx("closed")))
        .expect_err("draft -> closed must be invalid");

    assert!(
        matches!(
            result,
            codegraph_workflow::WorkflowError::InvalidTransition { .. }
        ),
        "expected InvalidTransition, got {result:?}"
    );

    let state = state.lock().unwrap();
    assert!(!state.committed, "invalid transition must not commit");
    assert!(state.rolled_back, "invalid transition must roll back");
}

#[test]
fn already_terminal_is_conflict() {
    let def_id = Uuid::new_v4();
    let instance_id = Uuid::new_v4();
    let state = Arc::new(Mutex::new(FakeState {
        definition: Some((
            def_id,
            "closed".to_string(),
            vec!["closed".to_string()],
            machine_envelope("closed"),
            "status".to_string(),
        )),
        instance: Some((instance_id, "closed".to_string(), true)),
        ..Default::default()
    }));

    let service = GenericWorkflowService::new(FakeClient {
        state: state.clone(),
    });

    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(service.transition(ctx("active")))
        .expect_err("terminal instance must reject transition");

    assert!(matches!(
        result,
        codegraph_workflow::WorkflowError::AlreadyTerminal
    ));
    assert!(state.lock().unwrap().rolled_back);
}

// ── Approval (issue #1137) ────────────────────────────────────────────────

/// `draft -> active` needs approval, and so does `active -> closed`. The
/// instance is in `current` (`None`: the record never entered its workflow).
fn approval_state(current: Option<&str>) -> Arc<Mutex<FakeState>> {
    let mut envelope = machine_envelope("draft");
    envelope["approval_chains"] = json!([
        {"transition_from": "draft", "transition_to": "active",
         "steps": [{"order": 1, "role": "manager", "is_required": true}]},
        {"transition_from": "active", "transition_to": "closed",
         "steps": [{"order": 1, "role": "manager", "is_required": true}]},
    ]);
    Arc::new(Mutex::new(FakeState {
        definition: Some((
            Uuid::new_v4(),
            "draft".to_string(),
            vec!["closed".to_string()],
            envelope,
            "status".to_string(),
        )),
        instance: current.map(|state| (Uuid::new_v4(), state.to_string(), false)),
        steps: vec![
            (Uuid::new_v4(), "draft".to_string(), "active".to_string()),
            (Uuid::new_v4(), "active".to_string(), "closed".to_string()),
        ],
        ..Default::default()
    }))
}

const MEMBER: Uuid = Uuid::from_u128(1);

fn service(state: &Arc<Mutex<FakeState>>) -> GenericWorkflowService<FakeClient> {
    GenericWorkflowService::new(FakeClient {
        state: state.clone(),
    })
}

fn delegation() -> DelegationContext {
    DelegationContext {
        tenant_id: Uuid::new_v4(),
        entity_id: Uuid::new_v4(),
        domain: "recruiting".to_string(),
        entity_table: "candidate".to_string(),
        approver: Approver::system(),
        to_actor_id: MEMBER,
        correlation_id: Uuid::new_v4(),
        reason: None,
        session_user_id: None,
        session_api_key_id: None,
    }
}

fn approval(decision: ApprovalDecision) -> ApprovalContext {
    ApprovalContext {
        tenant_id: Uuid::new_v4(),
        entity_id: Uuid::new_v4(),
        domain: "recruiting".to_string(),
        entity_table: "candidate".to_string(),
        approver: Approver::system(),
        decision,
        correlation_id: Uuid::new_v4(),
        idempotency_key: None,
        comment: None,
        session_user_id: None,
        session_api_key_id: None,
    }
}

/// The committed move to `pending_approval` is a success, and the entity
/// keeps its status until the step is decided.
#[tokio::test]
async fn a_transition_that_needs_approval_succeeds_and_waits() {
    let state = approval_state(Some("draft"));
    let result = service(&state)
        .transition(ctx("active"))
        .await
        .expect("asking for approval is not a failure");

    assert_eq!(result.current_state, "pending_approval:draft->active");
    assert_eq!(result.approval_state.as_deref(), Some("awaiting_step_1"));
    assert_eq!(result.pending_approvals.len(), 1);
    assert_eq!(result.pending_approvals[0].role, "manager");

    let state = state.lock().unwrap();
    assert!(state.committed && !state.rolled_back);
    assert!(
        !state.executed.iter().any(|sql| sql.contains("\"status\"")
            || sql.contains("INSERT INTO platform.workflow_transition")),
        "nothing moved yet: {:?}",
        state.executed
    );
}

#[tokio::test]
async fn a_lost_race_for_approval_is_a_conflict() {
    let state = approval_state(Some("draft"));
    state.lock().unwrap().lost_race = true;
    let error = service(&state)
        .transition(ctx("active"))
        .await
        .expect_err("another request moved the record first");
    assert!(matches!(error, WorkflowError::ConcurrentModification));
    let state = state.lock().unwrap();
    assert!(!state.committed && state.rolled_back);
}

/// Approve, reject and delegate tell a record without a workflow from one
/// that waits for nothing, and both from a server fault.
#[tokio::test]
async fn deciding_without_a_pending_approval_is_the_callers_error() {
    for (current, status) in [(None, 404), (Some("draft"), 409)] {
        let state = approval_state(current);
        let service = service(&state);
        let errors = [
            service
                .approval_action(approval(ApprovalDecision::Approved))
                .await
                .expect_err("approve"),
            service
                .approval_action(approval(ApprovalDecision::Rejected))
                .await
                .expect_err("reject"),
            service.delegate(delegation()).await.expect_err("delegate"),
        ];
        for error in errors {
            assert_eq!(error.http().0, status, "{current:?}: {error}");
        }
        assert!(state.lock().unwrap().decisions.is_empty());
    }
}

/// The definition's first step belongs to `draft -> active`; the record waits
/// on `active -> closed`.
#[tokio::test]
async fn a_delegation_names_the_step_the_record_waits_for() {
    let state = approval_state(Some("pending_approval:active->closed"));
    state.lock().unwrap().member = Some(MEMBER);
    service(&state).delegate(delegation()).await.unwrap();
    let state = state.lock().unwrap();
    let awaited = state.steps[1].0;
    assert!(state.committed);
    assert!(
        matches!(&state.decisions[0][2], WfParam::Uuid(step) if *step == awaited),
        "{:?}",
        state.decisions
    );
}

// ── Who may decide (issue #1137) ──────────────────────────────────────────

const REQUESTER: Uuid = Uuid::from_u128(2);
const CALLER: Uuid = Uuid::from_u128(3);
const HIERARCHY: &[&str] = &["owner", "manager", "member", "employee"];

/// A caller with an organization role; `own` allows approving one's own
/// request for the awaited transition.
fn person(id: Uuid, role: &str, own: bool) -> Approver {
    Approver {
        id,
        authority: ApprovalAuthority::Role(role.to_string()),
        policy: ApprovalPolicy {
            roles_hierarchy: HIERARCHY,
            own_approval: if own { &[("active", "closed")] } else { &[] },
        },
    }
}

/// The HTTP status of approving, rejecting and delegating as `approver`, each
/// on its own record that waits for a manager. Nothing is written when it is
/// refused.
async fn answers(approver: &Approver, delegate: Option<Uuid>) -> [u16; 3] {
    let mut statuses = [0; 3];
    for (i, status) in statuses.iter_mut().enumerate() {
        let state = approval_state(Some("pending_approval:active->closed"));
        {
            let mut state = state.lock().unwrap();
            state.requested_by = Some(REQUESTER);
            state.delegate = delegate;
            state.member = Some(MEMBER);
        }
        let service = service(&state);
        let approver = approver.clone();
        let result = match i {
            0 | 1 => {
                let decision = [ApprovalDecision::Approved, ApprovalDecision::Rejected][i];
                let ctx = ApprovalContext {
                    approver,
                    ..approval(decision)
                };
                service.approval_action(ctx).await.map(|_| ())
            }
            _ => {
                let ctx = DelegationContext {
                    approver,
                    ..delegation()
                };
                service.delegate(ctx).await
            }
        };
        *status = result.as_ref().map_or_else(|e| e.http().0, |()| 200);
        let state = state.lock().unwrap();
        assert_eq!(state.committed, result.is_ok());
        assert_eq!(state.executed.is_empty(), result.is_err());
    }
    statuses
}

#[tokio::test]
async fn the_approval_rules() {
    const YES: [u16; 3] = [200; 3];
    const NO: [u16; 3] = [403; 3];
    const WITHDRAW_ONLY: [u16; 3] = [403, 200, 403];

    let cases = [
        (
            "the step's role",
            person(CALLER, "manager", false),
            None,
            YES,
        ),
        ("a higher role", person(CALLER, "owner", false), None, YES),
        ("a lower role", person(CALLER, "member", false), None, NO),
        ("an agent key", person(CALLER, "api_key", false), None, NO),
        (
            "a delegate",
            person(CALLER, "employee", false),
            Some(CALLER),
            YES,
        ),
        (
            "someone else's delegate",
            person(CALLER, "employee", false),
            Some(MEMBER),
            NO,
        ),
        (
            "the requester",
            person(REQUESTER, "owner", false),
            None,
            WITHDRAW_ONLY,
        ),
        (
            "the requester, without the role",
            person(REQUESTER, "employee", false),
            None,
            WITHDRAW_ONLY,
        ),
        (
            "the requester, as a delegate",
            person(REQUESTER, "employee", false),
            Some(REQUESTER),
            WITHDRAW_ONLY,
        ),
        (
            "the requester, where the chain allows it",
            person(REQUESTER, "manager", true),
            None,
            YES,
        ),
        (
            "the requester, where the chain allows it but the role does not",
            person(REQUESTER, "member", true),
            None,
            WITHDRAW_ONLY,
        ),
        ("the system or a bypass key", Approver::system(), None, YES),
    ];
    for (who, approver, delegate, wanted) in cases {
        assert_eq!(answers(&approver, delegate).await, wanted, "{who}");
    }
}

#[tokio::test]
async fn a_step_goes_to_a_member_who_did_not_ask_for_it() {
    for (to, own, wanted) in [
        (CALLER, false, Some(422)),
        (REQUESTER, false, Some(422)),
        (REQUESTER, true, None),
    ] {
        let state = approval_state(Some("pending_approval:active->closed"));
        {
            let mut state = state.lock().unwrap();
            state.requested_by = Some(REQUESTER);
            state.member = Some(REQUESTER);
        }
        let result = service(&state)
            .delegate(DelegationContext {
                approver: person(MEMBER, "manager", own),
                to_actor_id: to,
                ..delegation()
            })
            .await;
        assert_eq!(result.err().map(|e| e.http().0), wanted, "{to} {own}");
    }
}

/// The request remembers who asked, and a timer's request forgets the last
/// person who did.
#[tokio::test]
async fn asking_for_approval_records_the_requester() {
    for actor_id in [Some(REQUESTER), None] {
        let state = approval_state(Some("draft"));
        service(&state)
            .transition(TransitionContext {
                actor_id,
                ..ctx("active")
            })
            .await
            .unwrap();
        let state = state.lock().unwrap();
        let recorded = match &state.parked[3] {
            WfParam::Str(id) => Some(id.parse().unwrap()),
            WfParam::Null("text") => None,
            other => panic!("unexpected requester: {other:?}"),
        };
        assert_eq!(recorded, actor_id);
    }
}

#[test]
fn each_error_has_its_http_answer() {
    let text = || "x".to_string();
    let answers = [
        (WorkflowError::NotFound, 404),
        (WorkflowError::NoPendingApproval, 409),
        (WorkflowError::ApproverRoleRequired { role: text() }, 403),
        (WorkflowError::OwnRequest, 403),
        (WorkflowError::InvalidDelegate("x"), 422),
        (WorkflowError::AlreadyTerminal, 409),
        (WorkflowError::ConcurrentModification, 409),
        (WorkflowError::IdempotencyConflict { key: Uuid::nil() }, 409),
        (
            WorkflowError::InvalidTransition {
                current: text(),
                target: text(),
            },
            409,
        ),
        (
            WorkflowError::GuardFailed {
                rule: text(),
                message: text(),
            },
            409,
        ),
        (
            WorkflowError::DualStatusGuardFailed {
                status: text(),
                required_approval: text(),
            },
            409,
        ),
        (WorkflowError::UnimplementedGuard(text()), 501),
        (WorkflowError::WriteBothFailed(text()), 500),
        (WorkflowError::Internal("x".into()), 500),
        (
            WorkflowError::DefinitionNotMachineShaped {
                domain: text(),
                entity_table: text(),
            },
            500,
        ),
        (
            WorkflowError::MachineDrift {
                machine_id: text(),
                stored: text(),
                computed: text(),
            },
            500,
        ),
    ];
    for (error, status) in answers {
        assert_eq!(error.http().0, status, "{error:?}");
    }
}
