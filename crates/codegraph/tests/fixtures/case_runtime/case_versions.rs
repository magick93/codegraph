//! Scratch-crate test of case versioning and the admin plane (issues #881
//! and #879, epic #872 C9/C7), copied into the `case_runtime_compile_tests`
//! scratch crate as `tests/case_versions.rs`.
//!
//! The scratch generation ran TWICE over one output: `CommercialLoan` at
//! `version "1.0.0"`, then at `version "1.1.0"` with an added optional
//! milestone (`Funded`) and a declared 1.0.0 -> 1.1.0 migration — so the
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
    case_audit_on, inspect_sentry_on, item_action_on, stuck_cases_on, CaseContext,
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
        Ok(Vec::new())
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
    assert_eq!((new.release, new.latest), (Some("1.1.0"), true));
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
    assert_eq!((hook.from, hook.to), ("1.0.0", "1.1.0"));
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
    assert_eq!(migrated.plan_items.len(), pinned.plan_items.len());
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
    assert_eq!(unpinned.status, StatusCode::INTERNAL_SERVER_ERROR, "{}", unpinned.message);
    assert!(unpinned.message.contains("deadbeefdeadbeef"), "{}", unpinned.message);
    store.pins.lock().unwrap().insert(id, old.version.to_string());
    let acted = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "start")
        .expect("the pinned engine acts");
    assert!(acted.items.iter().all(|item| item.item != "Funded"));
}
