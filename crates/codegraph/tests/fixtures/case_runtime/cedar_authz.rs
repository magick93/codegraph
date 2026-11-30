//! Issue #877 (epic #872 C5): the emitted Cedar case gate, evaluated by the
//! REAL `cedar-policy` engine over the emitted `policies.cedar` — every
//! denied path (an unheld capability, the wrong role, a grant `when` that is
//! false or cannot be evaluated, separation of duties statically and across
//! the instance's history, an action the System principal is not
//! permitted) plus the admitted twin of each.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use case_runtime_plane::cases::authz::{
    authorize_as, authorize_system, validate_policies, CaseFacts, CaseVerb, Principal,
    SystemAction, POLICIES,
};
use case_runtime_plane::cases::store::HistoryRow;
use case_runtime_plane::cases::CaseRuntime;
use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseRepository, RepoError};
use serde_json::{json, Value};

fn principal(id: &str, types: &[&str], granted: &[&str]) -> Principal {
    Principal {
        id: id.to_string(),
        types: types.iter().map(|t| t.to_string()).collect(),
        granted: granted.iter().map(|c| c.to_string()).collect(),
        bypass: false,
    }
}

fn ticket(refund_cents: i64) -> BTreeMap<String, Value> {
    BTreeMap::from([(
        "ticket".to_string(),
        json!({"ticketNo": "T-1", "title": "Broken", "internal": false,
               "refundCents": refund_cents, "state": "open", "needsRefund": true}),
    )])
}

fn status(result: Result<(), case_runtime_plane::error::AppError>) -> StatusCode {
    match result {
        Ok(()) => StatusCode::OK,
        Err(error) => error.status,
    }
}

/// Asserts a 403 and returns its message.
fn denied(result: Result<(), case_runtime_plane::error::AppError>) -> String {
    match result {
        Ok(()) => panic!("expected a 403, the gate admitted"),
        Err(error) => {
            assert_eq!(error.status, StatusCode::FORBIDDEN, "{}", error.message);
            error.message
        }
    }
}

#[test]
fn the_embedded_policy_set_parses_and_carries_both_layers() {
    validate_policies().expect("policies.cedar parses");
    // Layer 1: the upstream actor policy, verbatim (a `when` guard).
    assert!(POLICIES.contains("action == Support::Action::\"RaiseRefund\""), "{POLICIES}");
    // Layer 2: the case-action policies codegraph emits.
    assert!(POLICIES.contains("resource == Cases::Item::\"RefundDesk/ApproveRefund\""));
}

#[test]
fn an_unheld_capability_is_denied() {
    // `Customer` holds no `RaiseRefund` grant at all.
    let customer = principal("user:c", &["Support::Customer"], &["ReadTicket"]);
    let facts = CaseFacts::of_case_file(ticket(100));
    let result = authorize_as(&customer, CaseVerb::StartCase, "RefundDesk", None, &facts);
    let why = denied(result);
    assert!(why.contains("capability `RaiseRefund` required"));
}

#[test]
fn a_grant_when_is_evaluated_over_the_bound_record() {
    let agent = principal("user:a", &["Support::Agent"], &["RaiseRefund"]);
    // `permit RaiseRefund when (refundCents > 0 && refundCents <= 5000)`.
    let admitted = CaseFacts::of_case_file(ticket(100));
    assert_eq!(
        status(authorize_as(&agent, CaseVerb::StartCase, "RefundDesk", None, &admitted)),
        StatusCode::OK
    );
    // Inherited along `extends`: `Manager extends Agent`.
    let manager = principal("user:m", &["Support::Manager"], &["RaiseRefund"]);
    assert_eq!(
        status(authorize_as(&manager, CaseVerb::StartCase, "RefundDesk", None, &admitted)),
        StatusCode::OK
    );
    for bad in [ticket(0), ticket(6000)] {
        let facts = CaseFacts::of_case_file(bad);
        let result = authorize_as(&agent, CaseVerb::StartCase, "RefundDesk", None, &facts);
        let why = denied(result);
        assert!(why.contains("conditional grant (when)"));
    }
    // FAIL CLOSED: no record to evaluate the condition over.
    let empty = CaseFacts::default();
    let result = authorize_as(&agent, CaseVerb::StartCase, "RefundDesk", None, &empty);
    assert_eq!(status(result), StatusCode::FORBIDDEN);
    // FAIL CLOSED: the attribute the condition reads is not a Cedar
    // primitive (a fractional number is left out of the entity).
    let mut odd = ticket(100);
    odd.insert(
        "ticket".to_string(),
        json!({"ticketNo": "T-1", "refundCents": 12.5}),
    );
    let result = authorize_as(&agent, CaseVerb::StartCase, "RefundDesk", None, &CaseFacts::of_case_file(odd));
    assert_eq!(status(result), StatusCode::FORBIDDEN);
}

#[test]
fn the_wrong_role_is_denied() {
    // An agent holds `RaiseRefund`, but `ApproveRefund` is finance's.
    let agent = principal("user:a", &["Support::Agent"], &["RaiseRefund"]);
    let facts = CaseFacts::of_case_file(ticket(500));
    let result = authorize_as(&agent, CaseVerb::Complete, "RefundDesk", Some("ApproveRefund"), &facts);
    let why = denied(result);
    assert!(why.contains("does not perform role `finance`"));
    // Finance performs it and holds it (`when (refundCents <= 100000)`).
    let finance = principal("user:f", &["Support::Finance"], &["ApproveRefund"]);
    assert_eq!(
        status(authorize_as(&finance, CaseVerb::Complete, "RefundDesk", Some("ApproveRefund"), &facts)),
        StatusCode::OK
    );
}

#[test]
fn never_both_denies_a_session_holding_both_sides() {
    let both = principal("api_key:k", &["Support::Finance"], &["ApproveRefund", "RaiseRefund"]);
    let facts = CaseFacts::of_case_file(ticket(500));
    let result = authorize_as(&both, CaseVerb::Complete, "RefundDesk", Some("ApproveRefund"), &facts);
    let why = denied(result);
    assert!(why.contains("separation of duties: the session holds `RaiseRefund`"));
}

#[derive(Default)]
struct Cases(Mutex<BTreeMap<String, CaseInstance>>);

impl CaseRepository for Cases {
    fn load(&self, id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self.0.lock().unwrap().get(&id.0).cloned())
    }
    fn save(&self, case: &CaseInstance, _: Option<u64>) -> Result<(), RepoError> {
        self.0.lock().unwrap().insert(case.id.0.clone(), case.clone());
        Ok(())
    }
    fn delete(&self, id: &CaseId) -> Result<bool, RepoError> {
        Ok(self.0.lock().unwrap().remove(&id.0).is_some())
    }
    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        Ok(self.0.lock().unwrap().keys().map(|id| CaseId::new(id.clone())).collect())
    }
}

/// Opening a refund desk IS raising the refund (`requires: RaiseRefund`):
/// the session that started the case EXERCISED `RaiseRefund`, so it cannot
/// complete `ApproveRefund` (`never_both { RaiseRefund, ApproveRefund }`)
/// on the same case — read from the instance's sentry history.
#[test]
fn separation_of_duties_is_enforced_across_the_instance_history() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions + policies validate");
    let repository: Arc<dyn CaseRepository> = Arc::new(Cases::default());
    let service = runtime.service_with("RefundDesk", repository).unwrap();
    let instance = service
        .start_case(CaseId::new("sod-1"), chrono::Utc::now())
        .unwrap()
        .case;
    let started = |actor: &str| HistoryRow {
        sequence: 0,
        event_type: "CaseStarted".to_string(),
        occurred_at: chrono::Utc::now(),
        actor: Some(actor.to_string()),
        action: Some("start_case".to_string()),
        detail: json!({"CaseStarted": {"case_id": "sod-1"}}),
    };
    let completed = |actor: &str| HistoryRow {
        sequence: 7,
        event_type: "PlanItemCompleted".to_string(),
        occurred_at: chrono::Utc::now(),
        actor: Some(actor.to_string()),
        action: Some("complete".to_string()),
        detail: json!({"PlanItemCompleted": {
            "case_id": "sod-1", "item": "x", "definition": "ApproveRefund"}}),
    };
    let history = vec![started("user:raiser"), completed("user:approver")];
    let mut facts = CaseFacts::of_instance("RefundDesk", &instance, &history, "user:raiser");
    assert!(facts.completed.contains("RaiseRefund"), "{:?}", facts.completed);
    facts.case_file = ticket(500);
    let raiser = principal("user:raiser", &["Support::Finance"], &["ApproveRefund"]);
    let result = authorize_as(&raiser, CaseVerb::Complete, "RefundDesk", Some("ApproveRefund"), &facts);
    let why = denied(result);
    assert!(why.contains("separation of duties: this session completed"));
    // Claiming it is refused too.
    assert_eq!(
        status(authorize_as(&raiser, CaseVerb::Claim, "RefundDesk", Some("ApproveRefund"), &facts)),
        StatusCode::FORBIDDEN
    );
    // Another session — whose history holds no `RaiseRefund` — completes it.
    let mut other = CaseFacts::of_instance("RefundDesk", &instance, &history, "user:other");
    assert!(other.completed.is_empty());
    // A completed item exercises its own `requires`.
    let approver = CaseFacts::of_instance("RefundDesk", &instance, &history, "user:approver");
    assert!(approver.completed.contains("ApproveRefund"), "{:?}", approver.completed);
    other.case_file = ticket(500);
    let other_finance = principal("user:other", &["Support::Finance"], &["ApproveRefund"]);
    assert_eq!(
        status(authorize_as(&other_finance, CaseVerb::Complete, "RefundDesk", Some("ApproveRefund"), &other)),
        StatusCode::OK
    );
}

#[test]
fn the_system_principal_has_only_its_enumerated_permits() {
    // The decision task: capability-free, the System principal runs it.
    authorize_system(SystemAction::Invoke, "RefundDesk", "AssessAuthority")
        .expect("a decision task is invoked by the System principal");
    authorize_system(SystemAction::Settle, "RefundDesk", "AssessRefund")
        .expect("a bound task is settled");
    // The generation copy's `raiseRefund` delegation declares no capability.
    authorize_system(SystemAction::Invoke, "RefundDesk", "AssessRefund")
        .expect("a capability-free operation is invoked by the System principal");
    // A human task is no task the System principal acts on.
    let refused = authorize_system(SystemAction::Invoke, "RefundDesk", "ReviewTicket").unwrap_err();
    assert!(refused.contains("not permitted to invoke"), "{refused}");
    let refused =
        authorize_system(SystemAction::CaseFileUpdate, "RefundDesk", "requested_cents").unwrap_err();
    assert!(refused.contains("not permitted to case_file_update"), "{refused}");
}
