//! Scratch-crate test of the emitted case executor plane (issue #875, epic
//! #872 C3), copied into the `case_runtime_compile_tests` scratch crate as
//! `tests/execute_tasks.rs` and run against the REAL cmmn-rs engine and the
//! REAL dsntk decision evaluator over an in-memory repository:
//!
//! - a service task LAUNCHES (stays `Active`, one pending dispatch) and
//!   completes only when settled with the operation's success;
//! - a declared `throws` code faults the task with the DECLARED error name
//!   recorded at the fault's history sequence;
//! - a decision task evaluates the embedded `.dmn` service against the case
//!   file and writes its outcome to the `outputs` item.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use case_runtime_plane::cases::CaseRuntime;
use case_runtime_plane::cases::executor::{
    self, DispatchBuffer, OperationFailure, OperationVerdict, Settlement, TaskOutcome, TaskTarget,
};
use cmmn_core::ids::{CaseFileItemId, CaseId, PlanItemDefinitionId, PlanItemInstanceId};
use cmmn_core::runtime::{CaseInstance, PlanItemState};
use cmmn_engine::{CaseAction, CaseEngine, CaseRepository, CaseService, RepoError};

const TICKET: &str = "7d1a3f4e-2b6c-4d8e-9f01-23456789abcd";

#[derive(Default)]
struct InMemory {
    cases: Mutex<BTreeMap<String, (CaseInstance, u64)>>,
    /// When set, the NEXT save answers a compare-and-swap conflict (another
    /// writer moved the case).
    conflict_once: std::sync::atomic::AtomicBool,
}

impl CaseRepository for InMemory {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self
            .cases
            .lock()
            .unwrap()
            .get(&case_id.0)
            .map(|(case, _)| case.clone()))
    }

    fn save(&self, case: &CaseInstance, expected: Option<u64>) -> Result<(), RepoError> {
        if self
            .conflict_once
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            return Err(RepoError::Conflict {
                case_id: case.id.to_string(),
                expected,
                actual: expected.map(|sequence| sequence + 1),
            });
        }
        let mut cases = self.cases.lock().unwrap();
        let stored = cases.get(&case.id.0).map(|(_, sequence)| *sequence);
        if expected != stored {
            return Err(RepoError::Conflict {
                case_id: case.id.to_string(),
                expected,
                actual: stored,
            });
        }
        cases.insert(case.id.0.clone(), (case.clone(), case.history().len() as u64));
        Ok(())
    }

    fn delete(&self, case_id: &CaseId) -> Result<bool, RepoError> {
        Ok(self.cases.lock().unwrap().remove(&case_id.0).is_some())
    }

    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        Ok(self
            .cases
            .lock()
            .unwrap()
            .keys()
            .map(|id| CaseId::new(id.clone()))
            .collect())
    }
}

fn instance(case: &CaseInstance, name: &str) -> PlanItemInstanceId {
    CaseEngine::find_instance(case, &PlanItemDefinitionId::new(name))
        .unwrap_or_else(|| panic!("no `{name}` instance"))
}

fn state(case: &CaseInstance, name: &str) -> PlanItemState {
    case.plan_item(&instance(case, name)).unwrap().state()
}

/// Start (activate) an `Enabled` plan item — the case worker's activation
/// the reference lowering requires for a non-`auto` task; a Process task's
/// executor runs on that transition.
fn activate(service: &CaseService, case_id: &CaseId, name: &str) {
    let case = service.load(case_id).unwrap().unwrap();
    assert_eq!(state(&case, name), PlanItemState::Enabled, "`{name}` awaits activation");
    service
        .apply_case(case_id, CaseAction::Start(instance(&case, name)), chrono::Utc::now())
        .unwrap_or_else(|error| panic!("activate `{name}`: {error}"));
}

/// Start a refund desk, fill the case file, complete the human review, and
/// activate the `AssessRefund` service task — which LAUNCHES it.
fn launch_assessment(
    runtime: &CaseRuntime,
    repository: &Arc<InMemory>,
    buffer: &Arc<DispatchBuffer>,
) -> (CaseId, CaseService) {
    let service = runtime
        .service_with_dispatch("RefundDesk", repository.clone(), Arc::clone(buffer))
        .expect("the refund desk service");
    let case_id = CaseId::new("2f6b0c1d-5e4a-4b3c-8d2e-1f0a9b8c7d6e");
    let now = chrono::Utc::now();
    service.start_case(case_id.clone(), now).expect("the case starts");
    for (item, value) in [
        ("ticket", serde_json::json!({"id": TICKET, "ticketNo": TICKET, "needsRefund": true})),
        ("helper", serde_json::json!({"active": true})),
        ("requested_cents", serde_json::json!(2500)),
    ] {
        service
            .apply_case(
                &case_id,
                CaseAction::CaseFileCreate(CaseFileItemId::new(item), Some(value)),
                now,
            )
            .unwrap_or_else(|error| panic!("create case-file item {item}: {error}"));
    }
    let case = repository.load(&case_id).unwrap().unwrap();
    let review = instance(&case, "ReviewTicket");
    if state(&case, "ReviewTicket") != PlanItemState::Active {
        service
            .apply_case(&case_id, CaseAction::Start(review.clone()), now)
            .expect("start the review");
    }
    service
        .apply_case(&case_id, CaseAction::Complete(review), now)
        .expect("complete the review");
    assert!(buffer.drain().is_empty(), "nothing launches before activation");
    activate(&service, &case_id, "AssessRefund");
    (case_id, service)
}

fn only_pending(buffer: &DispatchBuffer, reference: &str) -> executor::PendingDispatch {
    let pending = buffer.drain();
    assert_eq!(pending.len(), 1, "exactly one launched task: {pending:?}");
    assert_eq!(pending[0].reference, reference);
    pending[0].clone()
}

#[test]
fn a_service_task_completes_only_when_its_operation_succeeded() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions and models load");
    let repository = Arc::new(InMemory::default());
    let buffer: Arc<DispatchBuffer> = Arc::default();
    let (case_id, service) = launch_assessment(&runtime, &repository, &buffer);

    // Launched, NOT completed: the executor never runs the op inline.
    let case = repository.load(&case_id).unwrap().unwrap();
    assert_eq!(state(&case, "AssessRefund"), PlanItemState::Active);
    let pending = only_pending(&buffer, "support.TicketService.raiseRefund");

    // The bound call reads the record id and the parameters off the case file.
    let binding = executor::binding("RefundDesk", &pending.reference).expect("bound");
    let TaskTarget::Operation(target) = binding.target else {
        panic!("a service task binds an operation");
    };
    let call = executor::operation_call(&case, &target).expect("the case file supplies the call");
    assert_eq!(call.record_id.map(|id| id.to_string()).as_deref(), Some(TICKET));
    // The verbatim `raiseRefund(String ticketNo, int cents)` takes its
    // parameters from the task's `inputs` mappings: `ticketNo` read off the
    // ticket (`value.ticketNo`), `cents` from `requested_cents`.
    assert_eq!(
        call.body,
        Some(serde_json::json!({ "ticketNo": TICKET, "cents": 2500 }))
    );

    // The op committed → settle: the task completes, the decision launches.
    let OperationVerdict::Settle(outcome) = executor::operation_verdict(&target, Ok(())) else {
        panic!("success settles");
    };
    let settled = runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &pending.plan_item_instance,
            move |_| outcome.clone(),
        )
        .expect("the settle saves");
    let Settlement::Settled { case, fault_sequence } = settled else {
        panic!("an active task settles");
    };
    assert_eq!(fault_sequence, None);
    assert_eq!(state(&case, "AssessRefund"), PlanItemState::Completed);
    // The completion enables the decision task; its activation launches it.
    assert!(buffer.drain().is_empty());
    activate(&service, &case_id, "AssessAuthority");
    only_pending(&buffer, "RefundDecisions.AssessRefund");

    // Re-dispatch is idempotent: the task is no longer active.
    let again = runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &pending.plan_item_instance,
            |_| TaskOutcome::Completed { outputs: Vec::new() },
        )
        .expect("an idempotent settle");
    assert!(matches!(again, Settlement::AlreadySettled));
}

#[test]
fn a_declared_error_faults_the_task_with_the_declared_name() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions and models load");
    let repository = Arc::new(InMemory::default());
    let buffer: Arc<DispatchBuffer> = Arc::default();
    let (case_id, _service) = launch_assessment(&runtime, &repository, &buffer);
    let pending = only_pending(&buffer, "support.TicketService.raiseRefund");
    let binding = executor::binding("RefundDesk", &pending.reference).expect("bound");
    let TaskTarget::Operation(target) = binding.target else {
        panic!("a service task binds an operation");
    };

    // A transient (undeclared 5xx) failure is retried, never faulted.
    let transient = executor::operation_verdict(
        &target,
        Err(OperationFailure {
            status: 500,
            code: "INTERNAL_ERROR".to_string(),
            message: "pool exhausted".to_string(),
        }),
    );
    assert!(matches!(transient, OperationVerdict::Retry(_)));

    // The op's declared `throws NotFound` (envelope code NOT_FOUND).
    let verdict = executor::operation_verdict(
        &target,
        Err(OperationFailure {
            status: 404,
            code: "NOT_FOUND".to_string(),
            message: "Ticket not found".to_string(),
        }),
    );
    let OperationVerdict::Settle(outcome) = verdict else {
        panic!("a declared error settles");
    };
    assert_eq!(
        outcome,
        TaskOutcome::Faulted {
            error: "NotFound".to_string(),
            message: "Ticket not found".to_string(),
            declared: true,
        }
    );
    let before = repository.load(&case_id).unwrap().unwrap().history().len() as u64;
    let Settlement::Settled { case, fault_sequence } = runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &pending.plan_item_instance,
            move |_| outcome.clone(),
        )
        .expect("the fault saves")
    else {
        panic!("an active task settles");
    };
    assert_eq!(state(&case, "AssessRefund"), PlanItemState::Failed);
    assert_eq!(fault_sequence, Some(before), "the fault's history sequence is recorded");
    assert!(buffer.drain().is_empty(), "a faulted task launches nothing");
}

#[test]
fn a_decision_task_writes_its_outcome_to_the_case_file() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions and models load");
    let repository = Arc::new(InMemory::default());
    let buffer: Arc<DispatchBuffer> = Arc::default();
    let (case_id, service) = launch_assessment(&runtime, &repository, &buffer);
    let service_task = only_pending(&buffer, "support.TicketService.raiseRefund");
    runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &service_task.plan_item_instance,
            |_| TaskOutcome::Completed { outputs: Vec::new() },
        )
        .expect("the service task settles");
    activate(&service, &case_id, "AssessAuthority");
    let decision = only_pending(&buffer, "RefundDecisions.AssessRefund");
    let binding = executor::binding("RefundDesk", &decision.reference).expect("bound");
    let TaskTarget::Decision(target) = binding.target else {
        panic!("a decision task binds a decision service");
    };
    let Settlement::Settled { case, .. } = runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &decision.plan_item_instance,
            move |case| {
                let inputs = executor::decision_inputs(case, &target);
                let result = case_runtime_plane::cases::decisions::evaluate(
                    target.model,
                    target.service,
                    &inputs,
                )
                .expect("the embedded decision service evaluates");
                TaskOutcome::Completed {
                    outputs: executor::decision_outputs(&target, &result),
                }
            },
        )
        .expect("the decision settles")
    else {
        panic!("an active task settles");
    };
    assert_eq!(state(&case, "AssessAuthority"), PlanItemState::Completed);
    let assessment = executor::case_file_value(&case, "assessment")
        .expect("the decision outcome lands in the `assessment` case-file item");
    // The composed assessment: an active helper, a ticket needing a refund
    // and 2500 cents (≤ 5000, the desk's table row 1) — eligible without
    // finance approval.
    assert_eq!(assessment, &serde_json::json!("approved at the desk"));
}

/// A compare-and-swap conflict on the settle save reloads the case and
/// re-applies the SAME outcome (the operation is never re-invoked): the
/// outcome closure runs once per attempt and the task still completes.
#[test]
fn a_settle_conflict_reloads_and_reapplies_the_outcome() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions and models load");
    let repository = Arc::new(InMemory::default());
    let buffer: Arc<DispatchBuffer> = Arc::default();
    let (case_id, _service) = launch_assessment(&runtime, &repository, &buffer);
    let pending = only_pending(&buffer, "support.TicketService.raiseRefund");
    repository
        .conflict_once
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // A launch the conflicting apply recorded must be discarded (that save
    // never happened) before the outcome is re-applied.
    buffer.push(executor::PendingDispatch {
        case: "RefundDesk".to_string(),
        case_id: case_id.clone(),
        plan_item_instance: cmmn_core::ids::PlanItemInstanceId::new("stale-launch"),
        reference: "support.TicketService.raiseRefund".to_string(),
    });
    let applied = std::sync::atomic::AtomicUsize::new(0);
    let settled = runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &pending.plan_item_instance,
            |_| {
                applied.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                TaskOutcome::Completed { outputs: Vec::new() }
            },
        )
        .expect("the conflict is absorbed");
    let Settlement::Settled { case, .. } = settled else {
        panic!("an active task settles");
    };
    assert_eq!(state(&case, "AssessRefund"), PlanItemState::Completed);
    assert!(
        buffer.drain().iter().all(|pending| pending.plan_item_instance.0 != "stale-launch"),
        "the conflicting apply's launches are discarded"
    );
    assert_eq!(
        applied.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "the stored outcome is re-applied over the reloaded case"
    );
}

/// The outcome round-trips through the outbox's JSON column.
#[test]
fn the_outcome_round_trips_through_its_stored_json() {
    for outcome in [
        TaskOutcome::Completed {
            outputs: vec![("assessment".to_string(), serde_json::json!("ok"))],
        },
        TaskOutcome::Faulted {
            error: "NotFound".to_string(),
            message: "gone".to_string(),
            declared: true,
        },
    ] {
        let value = serde_json::to_value(&outcome).unwrap();
        assert_eq!(serde_json::from_value::<TaskOutcome>(value).unwrap(), outcome);
    }
}

#[test]
fn backoff_is_exponential_and_capped() {
    use case_runtime_plane::cases::dispatch::RETRY;
    let delays = [0, 1, 2, 3, 7, 40, i32::MAX].map(|attempts| RETRY.delay_secs(attempts));
    assert_eq!(delays, [5, 5, 10, 20, 300, 300, 300]);
}

/// What a claim does with a job an earlier run left behind. An operation a
/// case task began is never begun again; a job whose work commits with its
/// success mark is.
#[test]
fn a_job_whose_run_died_is_repeated_only_when_that_is_safe() {
    use case_runtime_plane::cases::dispatch::RETRY;
    use case_runtime_plane::jobs::{Claimed, Replay, RetryPolicy, Step};
    let claim = |attempts, started, reported| Claimed { attempts, started, reported };
    for (job, never, safe) in [
        (claim(1, false, false), Step::Run, Step::Run),
        (claim(5, false, false), Step::Run, Step::Run),
        (claim(6, false, false), Step::Exhausted, Step::Exhausted),
        (claim(2, true, false), Step::Lost, Step::Run),
        // Whatever the budget says, what may have happened is not repeated…
        (claim(6, true, false), Step::Lost, Step::Exhausted),
        // …and what did happen is finished.
        (claim(9, true, true), Step::Finish, Step::Finish),
    ] {
        assert_eq!(RETRY.step(&job), never, "{job:?}");
        let repeatable = RetryPolicy { replay: Replay::Safe, ..RETRY };
        assert_eq!(repeatable.step(&job), safe, "{job:?}");
    }
    assert!(!RETRY.spent(4) && RETRY.spent(5));
}

/// The operation runs AS the recorded launcher; only a task no acting
/// session launched falls back to the system session (#877).
#[test]
fn the_invocation_principal_is_the_launcher() {
    use case_runtime_plane::cases::executor::{TaskLauncher, invocation_principal};
    let org = uuid::Uuid::new_v4();
    let launcher = TaskLauncher {
        actor: "user:1".to_string(),
        user_id: uuid::Uuid::new_v4(),
        api_key_id: uuid::Uuid::nil(),
        role: "member".to_string(),
    };
    let principal = invocation_principal(org, Some(&launcher));
    assert!(!principal.system);
    assert_eq!(principal.organization_id, org);
    assert_eq!(principal.user_id, launcher.user_id);
    assert_eq!(principal.api_key_id, launcher.api_key_id);
    assert_eq!(principal.role, "member");
    let system = invocation_principal(org, None);
    assert!(system.system);
    assert!(system.user_id.is_nil() && system.api_key_id.is_nil());
    assert_eq!(system.role, "api_key");
}

/// A launcher lacking the op's capability gets the route's 403: the task
/// FAULTS with the recorded code — it never succeeds.
#[test]
fn a_launcher_without_the_capability_faults_the_task() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions and models load");
    let repository = Arc::new(InMemory::default());
    let buffer: Arc<DispatchBuffer> = Arc::default();
    let (case_id, _service) = launch_assessment(&runtime, &repository, &buffer);
    let pending = only_pending(&buffer, "support.TicketService.raiseRefund");
    let binding = executor::binding("RefundDesk", &pending.reference).expect("bound");
    let TaskTarget::Operation(target) = binding.target else {
        panic!("a service task binds an operation");
    };
    let OperationVerdict::Settle(outcome) = executor::operation_verdict(
        &target,
        Err(OperationFailure {
            status: 403,
            code: "FORBIDDEN".to_string(),
            message: "capability `RaiseRefund` is not granted".to_string(),
        }),
    ) else {
        panic!("a 403 settles (never retried)");
    };
    assert!(
        matches!(&outcome, TaskOutcome::Faulted { error, declared: false, .. } if error == "FORBIDDEN"),
        "{outcome:?}"
    );
    let Settlement::Settled { case, fault_sequence } = runtime
        .settle_with(
            "RefundDesk",
            repository.as_ref(),
            Arc::clone(&buffer),
            &case_id,
            &pending.plan_item_instance,
            move |_| outcome.clone(),
        )
        .expect("the fault saves")
    else {
        panic!("an active task settles");
    };
    assert_eq!(state(&case, "AssessRefund"), PlanItemState::Failed);
    assert!(fault_sequence.is_some());
}
