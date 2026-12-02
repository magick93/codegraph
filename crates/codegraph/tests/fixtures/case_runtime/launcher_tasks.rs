//! Scratch-crate test (issue #875 × #874): a task launched through the case
//! API records the LAUNCHING session — the store's save receives the
//! route's stamp (its `launcher`) together with the dispatch buffer the
//! executor launched into, so the outbox row written in that save carries
//! the launcher the dispatcher later runs the operation as.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use case_runtime_plane::cases::executor::{DispatchBuffer, TaskLauncher};
use case_runtime_plane::cases::routes::{item_action_on, start_case_on, CaseContext};
use case_runtime_plane::cases::store::{CaseStamp, CaseStore, ClaimOutcome, HistoryRow, WorkRow};
use case_runtime_plane::cases::CaseRuntime;
use case_runtime_plane::middleware::ApiKeyInfo;
use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseRepository, RepoError};
use uuid::Uuid;

#[derive(Default)]
struct Cases {
    cases: Mutex<BTreeMap<String, CaseInstance>>,
}

impl CaseRepository for Cases {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self.cases.lock().unwrap().get(&case_id.0).cloned())
    }

    fn save(&self, case: &CaseInstance, _expected: Option<u64>) -> Result<(), RepoError> {
        self.cases
            .lock()
            .unwrap()
            .insert(case.id.0.clone(), case.clone());
        Ok(())
    }

    fn delete(&self, case_id: &CaseId) -> Result<bool, RepoError> {
        Ok(self.cases.lock().unwrap().remove(&case_id.0).is_some())
    }

    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        Ok(Vec::new())
    }
}

/// A store recording every executing repository it hands out: the stamp
/// (whose launcher the outbox row records) and the launch buffer.
#[derive(Default)]
struct Store {
    cases: Arc<Cases>,
    executing: Mutex<Vec<(Option<CaseStamp>, Arc<DispatchBuffer>)>>,
}

impl CaseStore for Store {
    fn repository(&self, _org: Uuid, _stamp: Option<CaseStamp>) -> Arc<dyn CaseRepository> {
        self.cases.clone()
    }

    fn executing_repository(
        &self,
        _org: Uuid,
        stamp: Option<CaseStamp>,
        buffer: Arc<DispatchBuffer>,
    ) -> Arc<dyn CaseRepository> {
        self.executing.lock().unwrap().push((stamp, buffer));
        self.cases.clone()
    }

    fn upsert_definition(&self, _: Uuid, _: &str, _: &str, _: &str) -> Result<(), RepoError> {
        Ok(())
    }

    fn claim(&self, _: Uuid, _: Uuid, _: &str, _: &str) -> Result<ClaimOutcome, RepoError> {
        Ok(ClaimOutcome::Claimed)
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

#[test]
fn a_launched_task_records_the_launching_session() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions validate");
    let store = Store::default();
    let info = ApiKeyInfo {
        organization_id: Uuid::new_v4(),
        api_key_id: Uuid::new_v4(),
        user_id: Uuid::nil(),
        role: "api_key".to_string(),
    };
    let ctx = CaseContext {
        runtime: &runtime,
        store: &store,
        info: &info,
    };
    let body = format!(
        r#"{{"case_file": {{"ticket": {{"id": "{0}", "ticketNo": "{0}", "needsRefund": true}}, "requested_cents": 100}}}}"#,
        Uuid::new_v4()
    );
    let started = start_case_on(&ctx, "RefundDesk", body.as_bytes()).expect("start");
    let id = Uuid::parse_str(&started.id).unwrap();
    for (item, verb) in [
        ("Assessment", "activate"),
        ("ReviewTicket", "start"),
        ("ReviewTicket", "complete"),
        ("AssessRefund", "activate"),
    ] {
        if let Err(error) = item_action_on(&ctx, "RefundDesk", id, item, verb) {
            // `ReviewTicket` may already be Active (no manual activation).
            assert!(
                item == "ReviewTicket" && verb == "start",
                "{item}/{verb}: {} {}",
                error.status,
                error.message
            );
        }
    }
    let executing = store.executing.lock().unwrap();
    let launched: Vec<(&Option<CaseStamp>, Vec<_>)> = executing
        .iter()
        .map(|(stamp, buffer)| (stamp, buffer.drain()))
        .filter(|(_, pending)| !pending.is_empty())
        .collect();
    assert_eq!(launched.len(), 1, "exactly one action launched a task");
    let (stamp, pending) = &launched[0];
    assert_eq!(pending[0].reference, "support.TicketService.raiseRefund");
    let launcher = stamp
        .as_ref()
        .and_then(|stamp| stamp.launcher.clone())
        .expect("the launching action's stamp carries the launcher");
    assert_eq!(
        launcher,
        TaskLauncher {
            actor: ctx.actor(),
            user_id: info.user_id,
            api_key_id: info.api_key_id,
            role: info.role.clone(),
        }
    );
}

/// Start a refund desk through the routes as `info` and drive it to the
/// launched `AssessRefund` task; returns the case id and the task instance.
fn launch_through_routes(ctx: &CaseContext<'_>, store: &Store) -> (Uuid, String) {
    let body = format!(
        r#"{{"case_file": {{"ticket": {{"id": "{0}", "ticketNo": "{0}", "needsRefund": true}}, "requested_cents": 100}}}}"#,
        Uuid::new_v4()
    );
    let started = start_case_on(ctx, "RefundDesk", body.as_bytes()).expect("start");
    let id = Uuid::parse_str(&started.id).unwrap();
    for (item, verb) in [
        ("Assessment", "activate"),
        ("ReviewTicket", "start"),
        ("ReviewTicket", "complete"),
        ("AssessRefund", "activate"),
    ] {
        if let Err(error) = item_action_on(ctx, "RefundDesk", id, item, verb) {
            assert!(item == "ReviewTicket" && verb == "start", "{item}/{verb}: {}", error.message);
        }
    }
    let executing = store.executing.lock().unwrap();
    let pending = executing
        .iter()
        .flat_map(|(_, buffer)| buffer.drain())
        .find(|pending| pending.reference == "support.TicketService.raiseRefund")
        .expect("AssessRefund launched");
    (id, pending.plan_item_instance.0)
}

fn api_key_session() -> ApiKeyInfo {
    ApiKeyInfo {
        organization_id: Uuid::new_v4(),
        api_key_id: Uuid::new_v4(),
        user_id: Uuid::nil(),
        role: "api_key".to_string(),
    }
}

/// H2: the dispatcher's settle is stamped with the task's launcher, so a
/// task the settle ACTIVATES records the same launcher (a chain runs as its
/// launcher, never silently as the system session).
#[test]
fn a_settle_carries_the_launcher_into_the_tasks_it_activates() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions validate");
    let store = Store::default();
    let info = api_key_session();
    let ctx = CaseContext {
        runtime: &runtime,
        store: &store,
        info: &info,
    };
    let (id, task) = launch_through_routes(&ctx, &store);
    let launcher = TaskLauncher {
        actor: ctx.actor(),
        user_id: info.user_id,
        api_key_id: info.api_key_id,
        role: info.role.clone(),
    };
    store.executing.lock().unwrap().clear();
    runtime
        .settle_on_store(
            &store,
            info.organization_id,
            "RefundDesk",
            &CaseId::new(id.to_string()),
            &cmmn_core::ids::PlanItemInstanceId::new(task),
            Some(&launcher),
            |_| case_runtime_plane::cases::executor::TaskOutcome::Completed {
                outputs: Vec::new(),
            },
        )
        .expect("the settle saves");
    let executing = store.executing.lock().unwrap();
    let (stamp, _) = executing.last().expect("the settle used an executing repository");
    let stamp = stamp.as_ref().expect("the settle save is stamped");
    assert_eq!(stamp.launcher.as_ref(), Some(&launcher), "chained launches inherit the launcher");
    assert_eq!(stamp.actor, launcher.actor);
    // No launcher anywhere in the chain: the system stamp (#877).
    let system = case_runtime_plane::cases::dispatch::settle_stamp(None);
    assert_eq!(system.actor, "system");
    assert_eq!(system.launcher, None);
}

/// M3: an automated task is completed or faulted by its executor alone —
/// the case API refuses `complete` and `terminate` on it with 409.
#[test]
fn the_case_api_refuses_to_complete_or_terminate_an_automated_task() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions validate");
    let store = Store::default();
    let info = api_key_session();
    let ctx = CaseContext {
        runtime: &runtime,
        store: &store,
        info: &info,
    };
    let (id, _task) = launch_through_routes(&ctx, &store);
    for verb in ["complete", "terminate"] {
        let refused = item_action_on(&ctx, "RefundDesk", id, "AssessRefund", verb).unwrap_err();
        assert_eq!(refused.status, axum::http::StatusCode::CONFLICT, "{verb}: {}", refused.message);
        assert!(refused.message.contains("automated task"), "{}", refused.message);
    }
}
