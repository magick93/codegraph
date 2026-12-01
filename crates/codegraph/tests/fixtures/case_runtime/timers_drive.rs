//! Issue #878 — the timer worker over REAL Postgres (compiled into the
//! `case_timers_runtime_tests` scratch crate; `CASE_TIMERS_DB_URL` is a
//! per-run database carrying the generated band plus `024300`).
//!
//! `RefundDesk` is synthesized with `FollowUpTimer` + `SecondTimer` (PT1S,
//! System-permitted) and `UnpermittedTimer` (PT1S, no permit). Two tenants
//! start one case each; the start save indexes the instance; once the
//! deadline passes, ONE `fire_once` fires both permitted timers of both
//! tenants (cross-tenant), a second `fire_once` fires nothing (exactly
//! once), the denied listener stays armed, the due rows are gone, and the
//! history rows carry `system:timer`.

use std::sync::Arc;
use std::time::Duration;

use case_events_plane::app_state::AppState;
use case_events_plane::cases::timers::{SYSTEM_TIMER_ACTOR, fire_once};
use case_events_plane::cases::CaseRuntime;
use cmmn_core::ids::CaseId;
use uuid::Uuid;

fn db_url() -> String {
    std::env::var("CASE_TIMERS_DB_URL").expect("CASE_TIMERS_DB_URL is set by the outer gate")
}

/// The sync client runs its own runtime: off the async worker thread.
fn query_one(sql: &str, params: &[&(dyn postgres::types::ToSql + Sync)]) -> postgres::Row {
    tokio::task::block_in_place(|| {
        let mut client = postgres::Client::connect(&db_url(), postgres::NoTls).expect("connect");
        client.query_one(sql, params).expect(sql)
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn fire_once_fires_due_timers_exactly_once_across_tenants() {
    let runtime = Arc::new(CaseRuntime::new(db_url()).expect("the runtime boots"));
    let state = AppState {
        case_runtime: Some(Arc::clone(&runtime)),
    };
    let tenants = [Uuid::new_v4(), Uuid::new_v4()];
    let mut cases = Vec::new();
    for tenant in tenants {
        let case_id = Uuid::new_v4();
        runtime
            .start_case(tenant, "RefundDesk", CaseId::new(case_id.to_string()))
            .await
            .expect("the case starts");
        cases.push((tenant, case_id));
    }
    // The start save indexed each instance at its earliest permitted deadline.
    for (_, case_id) in &cases {
        let row = query_one(
            "SELECT count(*), bool_and(next_due > now() - interval '1 minute') \
               FROM platform.case_timer_due WHERE instance_id = $1",
            &[case_id],
        );
        assert_eq!(row.get::<_, i64>(0), 1, "the start save indexes {case_id}");
    }
    // Not yet due: nothing is leased or fired.
    assert_eq!(fire_once(&state).await.expect("poll"), 0);
    tokio::time::sleep(Duration::from_millis(1500)).await;

    let fired = fire_once(&state).await.expect("poll");
    assert_eq!(fired, 4, "both permitted timers of both tenants fire in one poll");
    assert_eq!(fire_once(&state).await.expect("poll"), 0, "exactly once");

    for (tenant, case_id) in &cases {
        let case = runtime
            .load_case(*tenant, CaseId::new(case_id.to_string()))
            .await
            .expect("load")
            .expect("stored");
        let state_of = |item: &str| {
            case.plan_items
                .values()
                .find(|p| p.definition_id.0 == item)
                .map(|p| format!("{:?}", p.state()))
                .unwrap_or_default()
        };
        assert_eq!(state_of("FollowUpTimer"), "Completed");
        assert_eq!(state_of("SecondTimer"), "Completed");
        assert_eq!(state_of("FollowedUp"), "Completed");
        assert_eq!(state_of("UnpermittedTimer"), "Available", "the denied timer stays armed");
        // Nothing permitted is armed any more: the due row is gone.
        let row = query_one(
            "SELECT count(*) FROM platform.case_timer_due WHERE instance_id = $1",
            &[case_id],
        );
        assert_eq!(row.get::<_, i64>(0), 0);
        let row = query_one(
            "SELECT count(*) FROM platform.case_sentry_history \
              WHERE instance_id = $1 AND actor = $2 AND action = 'timer_fired'",
            &[case_id, &SYSTEM_TIMER_ACTOR],
        );
        assert!(row.get::<_, i64>(0) > 0, "the fires are stamped system:timer");
    }
    println!("timers drive: 4 fired across 2 tenants, exactly once, denied stays armed");
    // The pooled sync clients run their own runtime: drop them off the
    // async worker thread (production keeps the runtime for the process).
    tokio::task::block_in_place(move || drop((state, runtime)));
}
