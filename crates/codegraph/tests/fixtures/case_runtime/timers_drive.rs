//! Issue #878 — the timer worker over REAL Postgres (compiled into the
//! `case_timers_runtime_tests` scratch crate; `CASE_TIMERS_DB_URL` is a
//! per-run database carrying the generated band plus `024300`).
//!
//! `RefundDesk` is authored (issue #911) with `FollowUpTimer` + `SecondTimer` (PT5S,
//! System-permitted) and `UnpermittedTimer` (PT5S, no permit). Two tenants
//! start one case each; the start save indexes the instance; once the
//! deadline passes, ONE `fire_once` fires both permitted timers of both
//! tenants (cross-tenant), a second `fire_once` fires nothing (exactly
//! once), the denied listener stays armed, the due rows are gone, and the
//! history rows carry `system:timer`.
//!
//! Issue #881 (PR #927 review): the lock also deploys an OLDER `RefundDesk`
//! 0.9.0 whose only timer is `OldReminder` (PT12S). An instance pinned to it
//! is indexed by the in-save refresh at ITS deadline (read from the pin in
//! the save transaction — not the latest's PT5S), is NOT fired by the first
//! poll, and fires `OldReminder` on its own engine once that deadline
//! passes.

use std::sync::Arc;
use std::time::{Duration, Instant};

use case_events_plane::app_state::AppState;
use case_events_plane::cases::timers::{SYSTEM_TIMER_ACTOR, fire_once};
use case_events_plane::cases::{CaseRuntime, DEFINITIONS};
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

/// Sleep until `deadline` (no-op once it has passed).
async fn sleep_until(deadline: Instant) {
    tokio::time::sleep(deadline.saturating_duration_since(Instant::now())).await;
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
    // Every latest-version deadline is at most PT5S from here (the starts
    // above are done), so sleeping until this point + PT5S is past them; the
    // "not yet due" poll keeps the whole PT5S of margin on a slow runner.
    let latest_started_by = Instant::now();
    // An instance pinned to the OLD 0.9.0 definition (as a pre-upgrade
    // instance would be): started on that version's engine through a store
    // that pins its insert to it.
    let old = DEFINITIONS
        .iter()
        .find(|definition| definition.name == "RefundDesk" && !definition.latest)
        .expect("the old RefundDesk version is embedded");
    let pinned = Uuid::new_v4();
    {
        let runtime = Arc::clone(&runtime);
        let tenant = tenants[0];
        tokio::task::spawn_blocking(move || {
            let repository = runtime
                .repository(tenant)
                .with_definition_version(old.version);
            repository
                .upsert_definition("RefundDesk", old.version, old.definition_json)
                .expect("the old definition row");
            let service = runtime
                .service_at("RefundDesk", old.version, Arc::new(repository))
                .expect("the old engine");
            service
                .start_case(CaseId::new(pinned.to_string()), chrono::Utc::now())
                .expect("the pinned case starts");
        })
        .await
        .expect("join");
    }
    // The pinned instance's PT12S deadline is at most PT12S from here.
    let pinned_started_by = Instant::now();
    let row = query_one(
        "SELECT i.definition_version, \
                d.next_due > i.created_at + interval '8 seconds' \
           FROM platform.case_instance i \
           JOIN platform.case_timer_due d ON d.instance_id = i.id \
          WHERE i.id = $1",
        &[&pinned],
    );
    assert_eq!(row.get::<_, String>(0), old.version, "pinned to 0.9.0");
    assert!(
        row.get::<_, bool>(1),
        "the refresh indexes the PINNED version's PT12S deadline, not the latest's PT5S"
    );
    // The start save indexed each instance at its earliest permitted deadline.
    for (_, case_id) in &cases {
        let row = query_one(
            "SELECT count(*), bool_and(next_due > now() - interval '1 minute') \
               FROM platform.case_timer_due WHERE instance_id = $1",
            &[case_id],
        );
        assert_eq!(row.get::<_, i64>(0), 1, "the start save indexes {case_id}");
    }
    // Issue #920: an instance with NO due row (started before its
    // definition gained a timer — simulated by deleting the row) is indexed
    // by the worker's startup backfill, without any save.
    let (_, unindexed) = cases[0];
    tokio::task::block_in_place(|| {
        let mut client = postgres::Client::connect(&db_url(), postgres::NoTls).expect("connect");
        client
            .execute("DELETE FROM platform.case_timer_due WHERE instance_id = $1", &[&unindexed])
            .expect("drop the due row");
    });
    let inspected = runtime.backfill_timer_index().await.expect("backfill");
    assert!(inspected >= 1, "the unindexed instance is a backfill candidate");
    let row = query_one(
        "SELECT count(*) FROM platform.case_timer_due WHERE instance_id = $1",
        &[&unindexed],
    );
    assert_eq!(row.get::<_, i64>(0), 1, "the backfill re-indexes the instance");
    assert_eq!(
        runtime.backfill_timer_index().await.expect("backfill"),
        0,
        "an indexed instance is no candidate"
    );
    // Not yet due: nothing is leased or fired.
    assert_eq!(fire_once(&state).await.expect("poll"), 0);
    sleep_until(latest_started_by + Duration::from_millis(5500)).await;

    let fired = fire_once(&state).await.expect("poll");
    assert_eq!(
        fired, 4,
        "both permitted timers of both tenants fire in one poll; the 0.9.0-pinned instance is not due yet"
    );
    assert_eq!(fire_once(&state).await.expect("poll"), 0, "exactly once");
    sleep_until(pinned_started_by + Duration::from_millis(12500)).await;
    assert_eq!(
        fire_once(&state).await.expect("poll"),
        1,
        "the pinned instance fires OldReminder on its own engine"
    );
    let case = runtime
        .load_case(tenants[0], CaseId::new(pinned.to_string()))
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
    assert_eq!(state_of("OldReminder"), "Completed");
    assert_eq!(state_of("OldReminded"), "Completed");
    assert_eq!(state_of("FollowUpTimer"), "", "the latest's timer never reaches v0.9.0");
    let row = query_one(
        "SELECT count(*) FROM platform.case_timer_due WHERE instance_id = $1",
        &[&pinned],
    );
    assert_eq!(row.get::<_, i64>(0), 0, "nothing armed: the due row is gone");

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
