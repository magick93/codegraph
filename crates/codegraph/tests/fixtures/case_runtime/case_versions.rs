//! Scratch-crate test of case versioning and the admin plane (issues #881
//! and #879, epic #872 C9/C7), copied into the `case_runtime_compile_tests`
//! scratch crate as `tests/case_versions.rs`.
//!
//! The scratch generation ran TWICE over one output: `CommercialLoan` at
//! `version "1.0.0"`, then at `version "2.0.0"` — a BREAKING change that
//! renames the human task `CreditAssessment` (-> `CreditReview`) and the
//! service task `ScoreApplication` (-> `ScoreLoan`) and adds an optional
//! milestone (`Funded`) — with a declared 1.0.0 -> 2.0.0 migration — so the
//! emitted runtime embeds BOTH definitions:
//!
//! - an instance started on v1 keeps running on the v1 engine while a new
//!   instance starts on v2 (side by side, one runtime);
//! - the case routes act on an instance through the engine of the version
//!   the store says it is PINNED to (a pin no embedded version carries is a
//!   named error, never a silent fallback);
//! - the write-once migration hook maps a v1 instance onto v2;
//! - the admin endpoints answer only a session holding `CaseAdmin`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use case_runtime_plane::cases::routes::{
    case_audit_on, inspect_sentry_on, item_action_on, stuck_cases_on, worklist_on, CaseContext,
};
use case_runtime_plane::cases::store::{CaseStamp, CaseStore, ClaimOutcome, HistoryRow, WorkRow};
use case_runtime_plane::cases::{migrations, CaseRuntime, DEFINITIONS};
use case_runtime_plane::middleware::ApiKeyInfo;
use cmmn_core::ids::{CaseFileItemId, CaseId};
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseAction, CaseRepository, RepoError};
use uuid::Uuid;

#[derive(Default)]
struct Cases {
    cases: Mutex<BTreeMap<String, CaseInstance>>,
}

impl CaseRepository for Cases {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self.cases.lock().unwrap().get(&case_id.0).cloned())
    }

    fn save(&self, case: &CaseInstance, expected: Option<u64>) -> Result<(), RepoError> {
        let mut cases = self.cases.lock().unwrap();
        let stored = cases.get(&case.id.0).map(|stored| stored.history().len() as u64);
        if expected != stored {
            return Err(RepoError::Conflict {
                case_id: case.id.to_string(),
                expected,
                actual: stored,
            });
        }
        cases.insert(case.id.0.clone(), case.clone());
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

/// A store whose instances are pinned explicitly (the Postgres store reads
/// `case_instance.definition_version`).
#[derive(Default)]
struct Store {
    cases: Arc<Cases>,
    pins: Mutex<BTreeMap<Uuid, String>>,
}

impl CaseStore for Store {
    fn repository(&self, _org: Uuid, _stamp: Option<CaseStamp>) -> Arc<dyn CaseRepository> {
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
        let cases = self.cases.cases.lock().unwrap();
        let mut rows = Vec::new();
        for case in cases.values() {
            let Ok(instance_id) = Uuid::parse_str(&case.id.0) else {
                continue;
            };
            for plan_item in case.plan_items.values() {
                let state = format!("{:?}", plan_item.state());
                if state == "Enabled" || state == "Active" {
                    rows.push(WorkRow {
                        instance_id,
                        case_name: case.definition_id.0.clone(),
                        item_instance: plan_item.id.0.clone(),
                        item: plan_item.definition_id.0.clone(),
                        state,
                        claimed_by: None,
                    });
                }
            }
        }
        Ok(rows)
    }

    fn record_pin(&self, _: Uuid, instance: Uuid, version: &str) -> Result<(), RepoError> {
        self.pins.lock().unwrap().insert(instance, version.to_string());
        Ok(())
    }

    fn history(&self, _: Uuid, instance: Uuid) -> Result<Vec<HistoryRow>, RepoError> {
        let cases = self.cases.cases.lock().unwrap();
        Ok(cases
            .get(&instance.to_string())
            .map(|case| {
                case.history()
                    .iter()
                    .map(|record| HistoryRow {
                        sequence: record.sequence as i64,
                        event_type: "event".to_string(),
                        occurred_at: record.timestamp,
                        actor: None,
                        action: None,
                        detail: serde_json::to_value(&record.event).unwrap(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn pinned_version(&self, _: Uuid, instance: Uuid) -> Result<Option<String>, RepoError> {
        Ok(self.pins.lock().unwrap().get(&instance).cloned())
    }
}

fn session(role: &str) -> ApiKeyInfo {
    ApiKeyInfo {
        organization_id: Uuid::nil(),
        api_key_id: Uuid::nil(),
        user_id: Uuid::new_v4(),
        role: role.to_string(),
    }
}

fn loan_versions() -> (
    &'static case_runtime_plane::cases::EmbeddedDefinition,
    &'static case_runtime_plane::cases::EmbeddedDefinition,
) {
    let loans: Vec<_> = DEFINITIONS
        .iter()
        .filter(|definition| definition.name == "CommercialLoan")
        .collect();
    assert_eq!(loans.len(), 2, "both deployed CommercialLoan versions embedded");
    (loans[0], loans[1])
}

fn has_item(case: &CaseInstance, item: &str) -> bool {
    case.plan_items
        .values()
        .any(|plan_item| plan_item.definition_id.0 == item)
}

fn item_id(case: &CaseInstance, item: &str) -> cmmn_core::ids::PlanItemInstanceId {
    case.plan_items
        .values()
        .find(|plan_item| plan_item.definition_id.0 == item)
        .unwrap_or_else(|| panic!("no {item}"))
        .id
        .clone()
}

#[test]
fn two_definition_versions_run_side_by_side() {
    let runtime = CaseRuntime::new("postgres://unused").expect("every version validates");
    let (old, new) = loan_versions();
    assert_eq!((old.release, old.latest), (Some("1.0.0"), false));
    assert_eq!((new.release, new.latest), (Some("2.0.0"), true));
    assert_ne!(old.version, new.version);
    assert_eq!(runtime.definition_version("CommercialLoan"), Some(new.version));
    assert_eq!(
        DEFINITIONS.iter().filter(|definition| definition.latest).count(),
        2,
        "one latest per case"
    );

    let repository = Arc::new(Cases::default());
    let now = chrono::Utc::now();
    // An instance pinned to v1 starts and runs on the v1 engine...
    let v1 = runtime
        .service_at("CommercialLoan", old.version, repository.clone())
        .expect("the v1 engine");
    let pinned = v1.start_case(CaseId::new("loan-v1"), now).unwrap().case;
    assert!(!has_item(&pinned, "Funded"), "v1 has no Funded milestone");
    // ...while a new instance starts on the latest, in the same runtime.
    let v2 = runtime
        .service_with("CommercialLoan", repository.clone())
        .expect("the latest engine");
    let fresh = v2.start_case(CaseId::new("loan-v2"), now).unwrap().case;
    assert!(has_item(&fresh, "Funded"), "v2 instantiates the Funded milestone");
    // The v1 instance keeps acting on its own engine.
    let intake = item_id(&pinned, "Intake");
    let updated = v1
        .apply_case(&CaseId::new("loan-v1"), CaseAction::Start(intake), now)
        .expect("the pinned instance acts on v1");
    assert_eq!(
        format!(
            "{:?}",
            updated
                .case
                .plan_items
                .values()
                .find(|item| item.definition_id.0 == "Intake")
                .unwrap()
                .state()
        ),
        "Active"
    );
    assert!(!has_item(&updated.case, "Funded"));
    // An unknown pinned version is a named error.
    let error = runtime
        .service_at("CommercialLoan", "deadbeefdeadbeef", repository)
        .err()
        .expect("no such version");
    assert!(error.to_string().contains("deadbeefdeadbeef"), "{error}");
}

#[test]
fn the_declared_migration_maps_a_pinned_instance_onto_the_latest() {
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let (old, new) = loan_versions();
    let hook = migrations::hook("CommercialLoan", old.version).expect("the declared hook");
    assert_eq!((hook.from, hook.to), ("1.0.0", "2.0.0"));
    assert_eq!(hook.to_version, new.version);
    let repository = Arc::new(Cases::default());
    let v1 = runtime
        .service_at("CommercialLoan", old.version, repository.clone())
        .unwrap();
    let pinned = v1
        .start_case(CaseId::new("loan-1"), chrono::Utc::now())
        .unwrap()
        .case;
    let migrated = (hook.migrate)(pinned.clone()).expect("the scaffold maps the plan items");
    // The scaffold drops the items v2 renamed away (a reviewed hook maps
    // them onto `CreditReview` / `ScoreLoan`).
    assert!(has_item(&pinned, "CreditAssessment"));
    assert!(!has_item(&migrated, "CreditAssessment"));
    assert!(!has_item(&migrated, "ScoreApplication"));
    assert!(has_item(&migrated, "VerifyBorrower"), "kept items map onto themselves");
    // The migrated instance acts on the TARGET engine.
    let v2 = runtime
        .service_at("CommercialLoan", hook.to_version, repository)
        .unwrap();
    let mut instance = migrated;
    v2.engine()
        .apply(
            &mut instance,
            CaseAction::CaseFileCreate(
                CaseFileItemId::new("borrower"),
                Some(serde_json::json!({ "name": "Acme" })),
            ),
            chrono::Utc::now(),
        )
        .expect("the v2 engine acts on the migrated instance");
}

#[test]
fn the_admin_endpoints_need_the_case_admin_capability() {
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    let (old, _) = loan_versions();
    let owner = session("owner");
    let employee = session("employee");
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &owner };
    let denied = CaseContext { runtime: &runtime, store: &store, info: &employee };

    // An instance pinned to v1 in the store; the routes act through its pin.
    let id = Uuid::new_v4();
    let v1 = runtime
        .service_at("CommercialLoan", old.version, store.cases.clone())
        .unwrap();
    let started = v1
        .start_case(CaseId::new(id.to_string()), chrono::Utc::now())
        .unwrap()
        .case;
    let intake = item_id(&started, "Intake");
    v1.apply_case(&CaseId::new(id.to_string()), CaseAction::Start(intake), chrono::Utc::now())
        .unwrap();
    store.pins.lock().unwrap().insert(id, old.version.to_string());

    assert!(stuck_cases_on(&ctx, None).expect("the owner holds CaseAdmin").is_empty());
    let refused = stuck_cases_on(&denied, None).unwrap_err();
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert!(refused.message.contains("CaseAdmin"), "{}", refused.message);
    assert_eq!(
        stuck_cases_on(&ctx, Some(-1)).unwrap_err().status,
        StatusCode::BAD_REQUEST
    );

    let sentry = inspect_sentry_on(&ctx, "CommercialLoan", id, "sentry_ApplicationReady_entry_0")
        .expect("the sentry inspects");
    assert_eq!(sentry.definition_version, old.version, "the PINNED definition");
    assert!(
        sentry
            .guards
            .iter()
            .any(|guard| guard.item == "ApplicationReady" && guard.criterion == "entry"),
        "{:?}",
        sentry.guards
    );
    assert!(sentry.watched.iter().any(|watch| watch.item == "VerifyBorrower"));
    assert_eq!(
        inspect_sentry_on(&ctx, "CommercialLoan", id, "no_such_sentry")
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        inspect_sentry_on(&denied, "CommercialLoan", id, "sentry_ApplicationReady_entry_0")
            .unwrap_err()
            .status,
        StatusCode::FORBIDDEN
    );
    // The audit read rides the HISTORY gate, not the admin one (an API-key
    // session in the fixture's bypass mode; the in-memory store has none).
    let reader = ApiKeyInfo {
        api_key_id: Uuid::new_v4(),
        ..session("api_key")
    };
    let read = CaseContext { runtime: &runtime, store: &store, info: &reader };
    assert!(case_audit_on(&read, "CommercialLoan", id).unwrap().is_empty());
    assert_eq!(
        case_audit_on(&ctx, "CommercialLoan", id).unwrap_err().status,
        StatusCode::FORBIDDEN,
        "CaseAdmin alone is not a case participant"
    );

    // The routes act on the PINNED engine: a pin no embedded version
    // carries is a named error, never a silent fallback to the latest. (An
    // API-key session: the fixture profile's bypass mode admits the item.)
    let key = ApiKeyInfo {
        api_key_id: Uuid::new_v4(),
        ..session("api_key")
    };
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &key };
    store.pins.lock().unwrap().insert(id, "deadbeefdeadbeef".to_string());
    let unpinned = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "start").unwrap_err();
    assert_eq!(unpinned.status, StatusCode::CONFLICT, "{}", unpinned.message);
    assert!(unpinned.message.contains("deadbeefdeadbeef"), "{}", unpinned.message);
    store.pins.lock().unwrap().insert(id, old.version.to_string());
    let acted = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "start")
        .expect("the pinned engine acts");
    assert!(acted.items.iter().all(|item| item.item != "Funded"));
}

/// Issue #881 review H2: the static surfaces are PINNED, not only the
/// engine. v2 renamed `CreditAssessment` (human) and `ScoreApplication`
/// (service) away; a v1 instance must still be served by v1's items,
/// performers and bindings — through the route, the worklist and the
/// dispatcher's binding + settle — while a v2 instance is not.
#[test]
fn a_pinned_v1_instance_keeps_its_removed_items() {
    use case_runtime_plane::cases::executor::{self, DispatchBuffer, TaskOutcome};
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    let (old, new) = loan_versions();
    let key = ApiKeyInfo {
        api_key_id: Uuid::new_v4(),
        ..session("api_key")
    };
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &key };

    // A v1 instance, pinned in the store, driven to CreditAssessment.
    let id = Uuid::new_v4();
    let case_id = CaseId::new(id.to_string());
    runtime
        .service_at("CommercialLoan", old.version, store.cases.clone())
        .unwrap()
        .start_case(case_id.clone(), chrono::Utc::now())
        .unwrap();
    store.record_pin(Uuid::nil(), id, old.version).unwrap();
    for (item, action) in [
        ("Intake", "activate"),
        ("VerifyBorrower", "start"),
        ("VerifyBorrower", "complete"),
        ("Assessment", "activate"),
    ] {
        item_action_on(&ctx, "CommercialLoan", id, item, action)
            .unwrap_or_else(|e| panic!("{item} {action}: {}", e.message));
    }
    // The worklist serves the v1-only item from v1's surface.
    let work = worklist_on(&ctx).unwrap();
    assert!(
        work.iter().any(|w| w.case_id == id.to_string() && w.item == "CreditAssessment"),
        "the worklist offers v1's CreditAssessment: {work:?}"
    );
    // The route completes it (v2 no longer declares it).
    item_action_on(&ctx, "CommercialLoan", id, "CreditAssessment", "start").unwrap();
    let done = item_action_on(&ctx, "CommercialLoan", id, "CreditAssessment", "complete")
        .expect("a pinned v1 instance completes its v1-only item");
    assert!(done.items.iter().any(|i| i.item == "CreditAssessment" && i.state == "Completed"));

    // The dispatcher's surface: v1's binding is under v1's surface key.
    let (reference, item) = executor::TASK_BINDINGS
        .iter()
        .find(|binding| binding.case == old.surface)
        .map(|binding| (binding.reference, binding.item))
        .expect("v1's task binding is generated under its surface key");
    assert_eq!(item, "ScoreApplication");
    assert_eq!(executor::binding(new.surface, reference).map(|b| b.item), Some("ScoreLoan"));
    // The v1 engine LAUNCHES ScoreApplication (its v1 binding) into the
    // buffer, and the settle (store pin -> v1) completes it.
    let buffer: Arc<DispatchBuffer> = Arc::default();
    let v1 = runtime
        .service_with_dispatch_at("CommercialLoan", Some(old.version), store.cases.clone(), Arc::clone(&buffer))
        .unwrap();
    // ScoreApplication's sentry: financials created AND updated, non-empty;
    // it then waits Enabled (manual activation) until started.
    for action in [
        CaseAction::CaseFileCreate(
            CaseFileItemId::new("financials"),
            Some(serde_json::json!([{ "year": 2025 }])),
        ),
        CaseAction::CaseFileUpdate(
            CaseFileItemId::new("financials"),
            Some(serde_json::json!([{ "year": 2025 }, { "year": 2026 }])),
        ),
    ] {
        v1.apply_case(&case_id, action, chrono::Utc::now())
            .expect("the v1 engine applies the case-file change");
    }
    let enabled = store
        .cases
        .load(&case_id)
        .unwrap()
        .unwrap()
        .plan_items
        .values()
        .find(|i| i.definition_id.0 == "ScoreApplication")
        .map(|i| (i.id.clone(), format!("{:?}", i.state())))
        .expect("v1 instantiates ScoreApplication");
    if enabled.1 == "Enabled" {
        v1.apply_case(&case_id, CaseAction::Start(enabled.0), chrono::Utc::now())
            .expect("start the v1 service task");
    }
    let launched = buffer.drain();
    let task = launched
        .iter()
        .find(|dispatch| dispatch.reference == reference)
        .expect("the v1 service task launched");
    assert_eq!(task.case, "CommercialLoan", "the outbox row names the real case");
    runtime
        .settle_on_store(
            &store,
            Uuid::nil(),
            "CommercialLoan",
            &case_id,
            &task.plan_item_instance,
            None,
            |_| TaskOutcome::Completed { outputs: Vec::new() },
        )
        .expect("the settle runs on the pinned v1 engine");
    let settled = store.cases.load(&case_id).unwrap().unwrap();
    assert!(
        settled.plan_items.values().any(|i| i.definition_id.0 == "ScoreApplication"
            && format!("{:?}", i.state()) == "Completed"),
        "ScoreApplication completed on v1"
    );

    // A v2 instance has no CreditAssessment: the route 404s it.
    let fresh = Uuid::new_v4();
    runtime
        .service_with("CommercialLoan", store.cases.clone())
        .unwrap()
        .start_case(CaseId::new(fresh.to_string()), chrono::Utc::now())
        .unwrap();
    store.record_pin(Uuid::nil(), fresh, new.version).unwrap();
    assert_eq!(
        item_action_on(&ctx, "CommercialLoan", fresh, "CreditAssessment", "start")
            .unwrap_err()
            .status,
        StatusCode::NOT_FOUND
    );
    // An instance with NO pin, for a case with two deployed versions, is a
    // named 409 — never a silent fallback to the latest.
    let unpinned = Uuid::new_v4();
    runtime
        .service_with("CommercialLoan", store.cases.clone())
        .unwrap()
        .start_case(CaseId::new(unpinned.to_string()), chrono::Utc::now())
        .unwrap();
    let error = item_action_on(&ctx, "CommercialLoan", unpinned, "Intake", "activate").unwrap_err();
    assert_eq!(error.status, StatusCode::CONFLICT, "{}", error.message);
    assert!(error.message.contains("no pin"), "{}", error.message);
}

/// Issue #881 × #878: the timer worker is PINNED. The locked v1
/// `CommercialLoan` carries a `Reminder` timer (PT1H) and a `Reminded`
/// milestone on its occurrence; v2 (the latest) carries neither. The timer
/// table and the System principal's `timer_fired` permit are generated
/// under v1's surface key, and a v1 instance fires its timer on the v1
/// engine — while a v2 instance has nothing to fire and an unpinned
/// instance of the two-version case is a named error.
#[test]
fn a_pinned_v1_instance_fires_its_timer_on_v1() {
    use case_runtime_plane::cases::authz::{authorize_system, SystemAction};
    use case_runtime_plane::cases::timers::TIMERS;
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    let (old, new) = loan_versions();
    assert!(
        TIMERS.contains(&(old.surface, "Reminder")),
        "v1's timer is generated under its surface key: {TIMERS:?}"
    );
    // v2 (the latest lending case) carries its own `AssessmentSla` timer
    // since the pherolang 04dad98 fixtures, but not v1's `Reminder`.
    assert!(
        !TIMERS.contains(&(new.surface, "Reminder")),
        "v2 does not carry v1's timer"
    );
    authorize_system(SystemAction::TimerFired, old.surface, "Reminder")
        .expect("the System principal may fire v1's timer");
    assert!(
        authorize_system(SystemAction::TimerFired, "CommercialLoan", "Reminder").is_err(),
        "no permit on the latest surface for a timer only v1 declares"
    );

    let now = chrono::Utc::now();
    let id = Uuid::new_v4();
    let case_id = CaseId::new(id.to_string());
    runtime
        .service_at("CommercialLoan", old.version, store.cases.clone())
        .unwrap()
        .start_case(case_id.clone(), now)
        .unwrap();
    store.record_pin(Uuid::nil(), id, old.version).unwrap();
    let early = runtime
        .fire_due_timers_on(&store, Uuid::nil(), "CommercialLoan", &case_id, now)
        .expect("the pass runs");
    assert!(early.fired.is_empty(), "not due yet: {early:?}");
    let pass = runtime
        .fire_due_timers_on(
            &store,
            Uuid::nil(),
            "CommercialLoan",
            &case_id,
            now + chrono::Duration::hours(2),
        )
        .expect("the pass runs on the pinned v1 engine");
    assert_eq!(pass.fired, vec!["Reminder".to_string()], "{pass:?}");
    let fired = store.cases.load(&case_id).unwrap().unwrap();
    assert!(
        fired.plan_items.values().any(|item| item.definition_id.0 == "Reminded"
            && format!("{:?}", item.state()) == "Completed"),
        "the v1 milestone on the timer's occurrence completed"
    );

    // A v2 instance: nothing to fire.
    let fresh = Uuid::new_v4();
    let fresh_id = CaseId::new(fresh.to_string());
    runtime
        .service_with("CommercialLoan", store.cases.clone())
        .unwrap()
        .start_case(fresh_id.clone(), now)
        .unwrap();
    store.record_pin(Uuid::nil(), fresh, new.version).unwrap();
    let none = runtime
        .fire_due_timers_on(
            &store,
            Uuid::nil(),
            "CommercialLoan",
            &fresh_id,
            now + chrono::Duration::hours(2),
        )
        .unwrap();
    assert!(none.fired.is_empty() && none.denied.is_empty(), "{none:?}");

    // An unpinned instance of the two-version case: named, never the latest.
    let unpinned = Uuid::new_v4();
    let unpinned_id = CaseId::new(unpinned.to_string());
    runtime
        .service_at("CommercialLoan", old.version, store.cases.clone())
        .unwrap()
        .start_case(unpinned_id.clone(), now)
        .unwrap();
    let error = runtime
        .fire_due_timers_on(
            &store,
            Uuid::nil(),
            "CommercialLoan",
            &unpinned_id,
            now + chrono::Duration::hours(2),
        )
        .unwrap_err();
    assert!(error.to_string().contains("no pin"), "{error}");
}
