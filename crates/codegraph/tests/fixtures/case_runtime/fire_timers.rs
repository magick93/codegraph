//! Issue #878 (epic #872 C6): the emitted timer worker over the real engine
//! and the real Cedar gate.
//!
//! The scratch crate's `RefundDesk` definition is SYNTHESIZED with two timer
//! event listeners (`.cmmn` has no timer syntax upstream yet): `FollowUpTimer`
//! (PT1H, the System principal is permitted to fire it — the generator's
//! `timer_fired` permit, injected the way `collect_versioned_timers` would emit it) and
//! `UnpermittedTimer` (PT1H, NO permit). `FollowedUp` is a milestone on
//! `FollowUpTimer.occur`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use case_runtime_plane::cases::store::{CaseStamp, CaseStore, ClaimOutcome, HistoryRow, WorkRow};
use case_runtime_plane::cases::timers::{SYSTEM_TIMER_ACTOR, TIMERS};
use case_runtime_plane::cases::CaseRuntime;
use chrono::{Duration, Utc};
use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseRepository, RepoError};
use uuid::Uuid;

#[derive(Default)]
struct Cases {
    cases: Mutex<BTreeMap<String, CaseInstance>>,
    /// Fail the next N saves with a backend error (a failing timer).
    fail_saves: Mutex<usize>,
}

impl CaseRepository for Cases {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self.cases.lock().unwrap().get(&case_id.0).cloned())
    }

    fn save(&self, case: &CaseInstance, expected: Option<u64>) -> Result<(), RepoError> {
        {
            let mut fail = self.fail_saves.lock().unwrap();
            if *fail > 0 {
                *fail -= 1;
                return Err(RepoError::Backend { message: "injected save failure".into() });
            }
        }
        let mut cases = self.cases.lock().unwrap();
        let stored = cases.get(&case.id.0).map(|stored| stored.history().len() as u64);
        match (expected, stored) {
            (None, Some(_)) => Err(RepoError::AlreadyExists { case_id: case.id.to_string() }),
            (Some(_), None) => Err(RepoError::NotFound { case_id: case.id.to_string() }),
            (Some(expected), Some(actual)) if expected != actual => Err(RepoError::Conflict {
                case_id: case.id.to_string(),
                expected: Some(expected),
                actual: Some(actual),
            }),
            _ => {
                cases.insert(case.id.0.clone(), case.clone());
                Ok(())
            }
        }
    }

    fn delete(&self, case_id: &CaseId) -> Result<bool, RepoError> {
        Ok(self.cases.lock().unwrap().remove(&case_id.0).is_some())
    }

    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        Ok(self.cases.lock().unwrap().keys().map(|id| CaseId::new(id.clone())).collect())
    }
}

#[derive(Default)]
struct Store {
    cases: Arc<Cases>,
    stamps: Mutex<Vec<CaseStamp>>,
}

impl CaseStore for Store {
    fn repository(&self, _org: Uuid, stamp: Option<CaseStamp>) -> Arc<dyn CaseRepository> {
        if let Some(stamp) = stamp {
            self.stamps.lock().unwrap().push(stamp);
        }
        self.cases.clone()
    }

    fn upsert_definition(&self, _: Uuid, _: &str, _: &str, _: &str) -> Result<(), RepoError> {
        Ok(())
    }

    fn claim(&self, _: Uuid, _: Uuid, _: &str, _: &str) -> Result<ClaimOutcome, RepoError> {
        Ok(ClaimOutcome::Missing)
    }

    fn claims(&self, _: Uuid, _: Uuid) -> Result<BTreeMap<String, String>, RepoError> {
        Ok(BTreeMap::new())
    }

    fn worklist(&self, _: Uuid) -> Result<Vec<WorkRow>, RepoError> {
        Ok(Vec::new())
    }

    fn history(&self, _: Uuid, _: Uuid) -> Result<Vec<HistoryRow>, RepoError> {
        Ok(Vec::new())
    }
}

fn state(store: &Store, case_id: &CaseId, item: &str) -> String {
    let cases = store.cases.cases.lock().unwrap();
    let case = cases.get(&case_id.0).expect("the case is stored");
    case.plan_items
        .values()
        .find(|p| p.definition_id.0 == item)
        .map(|p| format!("{:?}", p.state()))
        .unwrap_or_else(|| "<absent>".to_string())
}

fn started() -> (CaseRuntime, Store, Uuid, CaseId, chrono::DateTime<Utc>) {
    let runtime = CaseRuntime::new("postgres://unused@127.0.0.1:1/none").expect("the runtime boots");
    let store = Store::default();
    let org = Uuid::new_v4();
    let case_id = CaseId::new(Uuid::new_v4().to_string());
    let service = runtime
        .service_with("RefundDesk", store.cases.clone())
        .expect("the RefundDesk engine");
    let at = Utc::now();
    service.start_case(case_id.clone(), at).expect("the case starts");
    (runtime, store, org, case_id, at)
}

#[test]
fn the_synthesized_timers_are_the_embedded_timer_table() {
    assert!(TIMERS.contains(&("RefundDesk", "FollowUpTimer")));
    assert!(TIMERS.contains(&("RefundDesk", "UnpermittedTimer")));
    assert!(TIMERS.contains(&("RefundDesk", "SecondTimer")));
}

#[test]
fn a_timer_is_not_fired_before_its_deadline() {
    let (runtime, store, org, case_id, at) = started();
    let pass = runtime
        .fire_due_timers_on(&store, org, "RefundDesk", &case_id, at + Duration::minutes(59))
        .expect("the pass runs");
    assert!(pass.fired.is_empty(), "{pass:?}");
    assert_eq!(state(&store, &case_id, "FollowUpTimer"), "Available");
    assert_eq!(state(&store, &case_id, "FollowedUp"), "Available");
}

#[test]
fn a_due_timer_fires_as_the_system_principal_and_cascades() {
    let (runtime, store, org, case_id, at) = started();
    let pass = runtime
        .fire_due_timers_on(&store, org, "RefundDesk", &case_id, at + Duration::minutes(61))
        .expect("the pass runs");
    let mut fired = pass.fired.clone();
    fired.sort();
    assert_eq!(fired, vec!["FollowUpTimer".to_string(), "SecondTimer".to_string()], "{pass:?}");
    assert_eq!(state(&store, &case_id, "FollowUpTimer"), "Completed");
    // The occurrence flows through the ordinary sentry machinery.
    assert_eq!(state(&store, &case_id, "FollowedUp"), "Completed");
    // The save is stamped with the timer worker's System actor.
    let stamps = store.stamps.lock().unwrap();
    assert!(stamps
        .iter()
        .any(|stamp| stamp.actor == SYSTEM_TIMER_ACTOR && stamp.action == "timer_fired"));
    drop(stamps);
    // A second pass finds nothing due (the listener completed).
    let again = runtime
        .fire_due_timers_on(&store, org, "RefundDesk", &case_id, at + Duration::minutes(62))
        .expect("the pass runs");
    assert!(again.fired.is_empty(), "{again:?}");
}

#[test]
fn a_timer_without_a_system_permit_is_denied_and_stays_armed() {
    let (runtime, store, org, case_id, at) = started();
    let pass = runtime
        .fire_due_timers_on(&store, org, "RefundDesk", &case_id, at + Duration::minutes(61))
        .expect("the pass runs");
    assert_eq!(pass.denied.len(), 1, "{pass:?}");
    assert!(
        pass.denied[0].contains("not permitted to timer_fired `RefundDesk.UnpermittedTimer`"),
        "{pass:?}"
    );
    assert_eq!(state(&store, &case_id, "UnpermittedTimer"), "Available");
}

#[test]
fn one_failing_timer_does_not_block_its_sibling() {
    let (runtime, store, org, case_id, at) = started();
    *store.cases.fail_saves.lock().unwrap() = 1;
    let pass = runtime
        .fire_due_timers_on(&store, org, "RefundDesk", &case_id, at + Duration::minutes(61))
        .expect("the pass runs");
    assert_eq!(pass.failed.len(), 1, "{pass:?}");
    assert!(pass.failed[0].1.contains("injected save failure"), "{pass:?}");
    assert_eq!(pass.fired.len(), 1, "the sibling still fires: {pass:?}");
    assert!(!pass.conflicted);
    // The failed one stays armed for the next poll.
    let failed = &pass.failed[0].0;
    assert_eq!(state(&store, &case_id, failed), "Available");
}
