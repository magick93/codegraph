//! Issue #876 runtime drive (compiled into the scratch crate by
//! `case_events_runtime_tests`): the emitted case events plane over real
//! Postgres + pgmq.

use case_events_plane::cases::events::{
    aggregate_change_sql, aggregate_created_sql, aggregate_transition_sql, machine_state_sql,
    start_instance_id, CaseSignal, DLQ, EVENTS_QUEUE,
};
use case_events_plane::cases::{latest_definition, CaseRuntime};
use cmmn_core::ids::{CaseFileItemId, CaseId};
use cmmn_engine::CaseAction;
use uuid::Uuid;

/// The drives share ONE queue: they run one at a time (a drive asserts on
/// the queue's exact contents).
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Run a synchronous `postgres` call from the async test (the sync client
/// drives its own runtime, which must not nest inside tokio's).
fn sync<T>(body: impl FnOnce(&mut postgres::Client) -> T) -> T {
    tokio::task::block_in_place(|| {
        let url = std::env::var("CASE_EVENTS_DB_URL").expect("CASE_EVENTS_DB_URL");
        let mut client = postgres::Client::connect(&url, postgres::NoTls).expect("connect");
        body(&mut client)
    })
}

fn count(sql: &str) -> i64 {
    sync(|client| client.query_one(sql, &[]).expect(sql).get(0))
}

/// Run `sql` as the app does: one transaction, `app_user`, the tenant GUC.
fn as_tenant(org: Uuid, sql: &str) {
    let bundle = format!(
        "BEGIN; SET LOCAL ROLE app_user; \
         SELECT set_config('app.organization_id', '{org}', true); {sql} COMMIT;"
    );
    sync(|client| client.batch_execute(&bundle).unwrap_or_else(|e| panic!("{sql}: {e:?}")));
}

/// The command plane's update transaction: the write, then the emitted
/// trigger statement, in ONE transaction.
fn update_ticket(org: Uuid, ticket: Uuid, set: &str) {
    as_tenant(
        org,
        &format!(
            "UPDATE support.ticket SET {set}, updated_at = clock_timestamp() WHERE id = '{ticket}'; {};",
            aggregate_change_sql("Ticket", ticket, org)
        ),
    );
}

fn insert_ticket(org: Uuid, ticket: Uuid) {
    as_tenant(
        org,
        &format!(
            "INSERT INTO support.ticket \
               (id, platform_organization_id, internal, refund_cents, state, ticket_no, title) \
             VALUES ('{ticket}', '{org}', false, 100, 'Open', '{}', 'Broken');",
            Uuid::new_v4()
        ),
    );
}

fn queued() -> i64 {
    count(&format!("SELECT count(*) FROM pgmq.q_{EVENTS_QUEUE}"))
}

fn milestone_state(case: &cmmn_core::runtime::CaseInstance, name: &str) -> Option<String> {
    case.plan_items
        .values()
        .find(|item| item.definition_id.0 == name)
        .map(|item| format!("{:?}", item.state()))
}

fn refund_cents(case: &cmmn_core::runtime::CaseInstance) -> serde_json::Value {
    case.case_file
        .item(&CaseFileItemId::new("ticket"))
        .and_then(|item| item.value.as_ref())
        .map(|value| value["refundCents"].clone())
        .unwrap_or_default()
}

async fn start_holding(runtime: &CaseRuntime, org: Uuid, ticket: Uuid) -> CaseId {
    let case_id = CaseId::new(Uuid::new_v4().to_string());
    runtime.start_case(org, "RefundDesk", case_id.clone()).await.expect("start");
    runtime
        .apply_case(
            org,
            "RefundDesk",
            case_id.clone(),
            CaseAction::CaseFileCreate(
                CaseFileItemId::new("ticket"),
                Some(serde_json::json!({ "id": ticket.to_string(), "state": "Open" })),
            ),
        )
        .await
        .expect("create the ticket item");
    case_id
}

#[tokio::test(flavor = "multi_thread")]
async fn transition_milestone_outbox_replay() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let url = std::env::var("CASE_EVENTS_DB_URL").expect("CASE_EVENTS_DB_URL");
    let runtime = CaseRuntime::new(url).expect("definitions validate");
    let org = Uuid::new_v4();
    let ticket = Uuid::new_v4();
    insert_ticket(org, ticket);
    let case_id = start_holding(&runtime, org, ticket).await;
    // A second case holding the same ticket, TERMINATED: a closed case is
    // never updated (the consumer targets ACTIVE cases only).
    let closed = start_holding(&runtime, org, ticket).await;
    runtime
        .apply_case(org, "RefundDesk", closed.clone(), CaseAction::TerminateCase)
        .await
        .expect("terminate the second case");
    let closed_history = runtime.load_case(org, closed.clone()).await.unwrap().unwrap().history().len();
    let before = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_ne!(milestone_state(&before, "TicketSettled").as_deref(), Some("Completed"));
    let emissions = "SELECT count(*) FROM pgmq.q_case_emissions \
                     WHERE message->>'event' = 'TicketResolved' \
                       AND message->'case'->>'milestone' = 'TicketSettled' \
                       AND message->>'emission' = 'outbox'";
    assert_eq!(count(emissions), 0);

    // (1) The `resolve` transition, enqueued in the command transaction:
    // identity + tenant + version only; the consumer re-reads the row.
    update_ticket(org, ticket, "state = 'Resolved'");
    let message = sync(|client| {
        client
            .query_one(&format!("SELECT message FROM pgmq.q_{EVENTS_QUEUE}"), &[])
            .expect("the trigger enqueued")
            .get::<_, serde_json::Value>(0)
    });
    assert!(message.get("value").is_none(), "no payload rides the message: {message}");
    assert!(message["version"].is_string(), "the version rides it: {message}");
    let report = runtime.drain_case_events(32).await.expect("drain");
    println!("first drain: {report:?}");
    assert_eq!((report.applied, report.deleted, report.failed), (1, 1, 0));
    let after = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(milestone_state(&after, "TicketSettled").as_deref(), Some("Completed"));
    assert_eq!(count(emissions), 1, "the milestone's emission is in the outbox");
    assert!(
        count(&format!(
            "SELECT count(*) FROM platform.case_sentry_history \
              WHERE instance_id = '{}' AND actor = 'system:event:Ticket'",
            case_id.0
        )) > 0,
        "history is stamped with the system event actor"
    );
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM platform.event_consumption WHERE consumer = '{EVENTS_QUEUE}:{}'",
            case_id.0
        )),
        1,
        "the ledger row committed with the update"
    );
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM platform.case_file_version WHERE instance_id = '{}'",
            case_id.0
        )),
        1,
        "the version marker committed with the update"
    );
    assert_eq!(
        runtime.load_case(org, closed.clone()).await.unwrap().unwrap().history().len(),
        closed_history,
        "the terminated case is untouched"
    );
    assert_eq!(queued(), 0, "handled ⇒ deleted");

    // (2) Replay: the same save re-enqueued (a fresh msg_id, the same
    // version) changes nothing.
    let history = after.history().len();
    as_tenant(org, &format!("{};", aggregate_change_sql("Ticket", ticket, org)));
    let report = runtime.drain_case_events(32).await.expect("replay drain");
    println!("replay drain: {report:?}");
    assert_eq!((report.applied, report.unchanged, report.deleted), (0, 1, 1));
    let replayed = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(replayed.history().len(), history, "no history appended");
    assert_eq!(count(emissions), 1, "no second emission");

    // (2b) The domain-event signal (pherolang#452): `raiseRefund`'s handler
    // sends it once the operation succeeded (`signal_domain_event`); the
    // consumer raises the host-raised listener and `RefundRaised` occurs.
    // A redelivery raises nothing twice; the terminated case is untouched.
    let signal = serde_json::json!({
        "aggregate": "Ticket",
        "id": ticket,
        "tenant_id": org,
        "signal": CaseSignal::DomainEvent {
            event: "RefundRequested".to_string(),
            operation: "TicketService.raiseRefund".to_string(),
        },
    });
    let send_signal = || {
        sync(|client| {
            client
                .execute("SELECT pgmq.send($1::text, $2::jsonb)", &[&EVENTS_QUEUE, &signal])
                .expect("send the signal")
        })
    };
    assert_ne!(milestone_state(&replayed, "RefundRaised").as_deref(), Some("Completed"));
    send_signal();
    let report = runtime.drain_case_events(32).await.expect("signal drain");
    println!("signal drain: {report:?}");
    assert_eq!((report.applied, report.deleted, report.failed), (1, 1, 0));
    let raised = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(milestone_state(&raised, "RefundRaised").as_deref(), Some("Completed"));
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM platform.event_consumption \
              WHERE consumer = '{EVENTS_QUEUE}:{}:on_domain_event_ticket_RefundRequested'",
            case_id.0
        )),
        1,
        "the ledger row committed with the raise"
    );
    let raised_history = raised.history().len();
    send_signal();
    let report = runtime.drain_case_events(32).await.expect("signal replay drain");
    println!("signal replay drain: {report:?}");
    assert_eq!((report.applied, report.unchanged, report.deleted), (0, 1, 1));
    assert_eq!(
        runtime.load_case(org, case_id.clone()).await.unwrap().unwrap().history().len(),
        raised_history,
        "a raised listener is not raised again"
    );
    assert_eq!(
        runtime.load_case(org, closed.clone()).await.unwrap().unwrap().history().len(),
        closed_history,
        "the terminated case is untouched"
    );

    // (3) Out-of-order delivery: m1 (cents 200) is held back, m2 (cents
    // 300) applies, then m1 arrives late — its older version is skipped.
    update_ticket(org, ticket, "refund_cents = 200");
    let m1 = sync(|client| {
        let row = client
            .query_one(&format!("SELECT msg_id, message FROM pgmq.q_{EVENTS_QUEUE}"), &[])
            .expect("m1");
        let id: i64 = row.get(0);
        client
            .execute(&format!("DELETE FROM pgmq.q_{EVENTS_QUEUE} WHERE msg_id = $1"), &[&id])
            .expect("hold m1 back");
        row.get::<_, serde_json::Value>(1)
    });
    update_ticket(org, ticket, "refund_cents = 300");
    let report = runtime.drain_case_events(32).await.expect("m2 drain");
    println!("m2 drain: {report:?}");
    assert_eq!(report.applied, 1);
    sync(|client| {
        client
            .execute("SELECT pgmq.send($1::text, $2::jsonb)", &[&EVENTS_QUEUE, &m1])
            .expect("deliver m1 late")
    });
    let report = runtime.drain_case_events(32).await.expect("late m1 drain");
    println!("late m1 drain: {report:?}");
    assert_eq!((report.applied, report.unchanged, report.deleted), (0, 1, 1));
    let current = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(refund_cents(&current), serde_json::json!(300), "no stale overwrite");

    // (4) Redelivery: the ledger already holds (msg_id, instance) — skipped
    // even though the row changed, then deleted.
    update_ticket(org, ticket, "refund_cents = 400");
    let msg_id: i64 = sync(|client| {
        client
            .query_one(&format!("SELECT msg_id FROM pgmq.q_{EVENTS_QUEUE}"), &[])
            .expect("queued")
            .get(0)
    });
    sync(|client| {
        client
            .execute(
                "INSERT INTO platform.event_consumption (msg_id, consumer) VALUES ($1, $2)",
                &[&msg_id, &format!("{EVENTS_QUEUE}:{}", case_id.0)],
            )
            .expect("pre-record the delivery")
    });
    let report = runtime.drain_case_events(32).await.expect("redelivery drain");
    println!("redelivery drain: {report:?}");
    assert_eq!((report.applied, report.unchanged, report.deleted), (0, 1, 1));
    let current = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(refund_cents(&current), serde_json::json!(300));
    assert_eq!(queued(), 0);

    // (5) Poison: a nil organization and an aggregate no case observes are
    // dead-lettered at once, with the failure metadata.
    sync(|client| {
        for message in [
            serde_json::json!({ "aggregate": "Ticket", "id": ticket, "tenant_id": Uuid::nil() }),
            serde_json::json!({ "aggregate": "Nope", "id": ticket, "tenant_id": org }),
        ] {
            client
                .execute("SELECT pgmq.send($1::text, $2::jsonb)", &[&EVENTS_QUEUE, &message])
                .expect("send poison");
        }
    });
    let report = runtime.drain_case_events(32).await.expect("poison drain");
    println!("poison drain: {report:?}");
    assert_eq!((report.dead_lettered, report.deleted), (2, 0));
    assert_eq!(queued(), 0);
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM pgmq.q_{DLQ} \
              WHERE message->'_dlq'->'errors'->>0 LIKE '%nil session organization%'"
        )),
        1
    );

    // (6) The attempt budget: a case whose stored body cannot load fails
    // every attempt; once `read_ct` reaches the budget the message is
    // dead-lettered instead of redelivered forever. The instance carries a
    // REAL pin (the latest definition): the failure is the body, which is
    // transient — only an unresolvable pin is permanent (leg 7).
    std::env::set_var("CASE_EVENTS_MAX_ATTEMPTS", "2");
    let pin = latest_definition("RefundDesk")
        .expect("RefundDesk is embedded")
        .version;
    let broken_ticket = Uuid::new_v4();
    insert_ticket(org, broken_ticket);
    let broken = Uuid::new_v4();
    as_tenant(
        org,
        &format!(
            "INSERT INTO platform.case_instance \
               (id, case_name, definition_version, tenant_id, case_state, sequence, body, created_at) \
             VALUES ('{broken}', 'RefundDesk', '{pin}', '{org}', 'Active', 0, '{{}}', now()); \
             INSERT INTO platform.case_file_item (instance_id, item_id, definition_id, value, state) \
             VALUES ('{broken}', 'ticket', 'ticket', '{{\"id\": \"{broken_ticket}\"}}', 'Available');"
        ),
    );
    update_ticket(org, broken_ticket, "refund_cents = 1");
    let report = runtime.drain_case_events(32).await.expect("attempt 1");
    println!("attempt 1: {report:?}");
    assert_eq!((report.failed, report.dead_lettered), (1, 0), "within budget: redelivered");
    sync(|client| {
        client
            .execute(&format!("UPDATE pgmq.q_{EVENTS_QUEUE} SET vt = now()"), &[])
            .expect("expire the visibility timeout")
    });
    let report = runtime.drain_case_events(32).await.expect("attempt 2");
    println!("attempt 2: {report:?}");
    assert_eq!(report.dead_lettered, 1, "budget spent: dead-lettered");
    assert_eq!(queued(), 0);
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM pgmq.q_{DLQ} \
              WHERE message->'_dlq'->'errors'->>0 LIKE '%attempt budget (2) spent%'"
        )),
        1
    );

    // (7) An instance pinned to a definition this binary does not embed
    // (issue #881) is PERMANENT: dead-lettered at once, naming the pin —
    // never redelivered, never applied on the latest.
    let orphan_ticket = Uuid::new_v4();
    insert_ticket(org, orphan_ticket);
    let orphan = Uuid::new_v4();
    as_tenant(
        org,
        &format!(
            "INSERT INTO platform.case_instance \
               (id, case_name, definition_version, tenant_id, case_state, sequence, body, created_at) \
             VALUES ('{orphan}', 'RefundDesk', 'not-deployed', '{org}', 'Active', 0, '{{}}', now()); \
             INSERT INTO platform.case_file_item (instance_id, item_id, definition_id, value, state) \
             VALUES ('{orphan}', 'ticket', 'ticket', '{{\"id\": \"{orphan_ticket}\"}}', 'Available');"
        ),
    );
    update_ticket(org, orphan_ticket, "refund_cents = 1");
    let report = runtime.drain_case_events(32).await.expect("unknown pin");
    println!("unknown pin: {report:?}");
    assert_eq!(
        (report.failed, report.dead_lettered),
        (0, 1),
        "an unresolvable pin is permanent"
    );
    assert_eq!(queued(), 0);
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM pgmq.q_{DLQ} \
              WHERE message->'_dlq'->'errors'->>0 LIKE '%no embedded definition version ''not-deployed''%'"
        )),
        1
    );

    // The pooled sync clients must not drop on a tokio worker.
    tokio::task::block_in_place(move || drop(runtime));
}

/// Issue #910: creating a `Ticket` (the create transaction enqueues the
/// `created` message beside the insert) STARTS exactly one `RefundDesk`
/// (`start on ticket.create`), as the System principal, holding the ticket
/// by identity; a redelivery starts nothing more.
#[tokio::test(flavor = "multi_thread")]
async fn creating_the_aggregate_starts_exactly_one_case() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let url = std::env::var("CASE_EVENTS_DB_URL").expect("CASE_EVENTS_DB_URL");
    let runtime = CaseRuntime::new(url).expect("definitions validate");
    let org = Uuid::new_v4();
    let ticket = Uuid::new_v4();
    let created = aggregate_created_sql("Ticket", ticket, org);
    assert!(created.contains("'created', true"), "{created}");
    as_tenant(
        org,
        &format!(
            "INSERT INTO support.ticket \
               (id, platform_organization_id, internal, refund_cents, state, ticket_no, title) \
             VALUES ('{ticket}', '{org}', false, 100, 'Open', '{}', 'Broken'); {created};",
            Uuid::new_v4()
        ),
    );
    let instance = start_instance_id("RefundDesk", ticket);
    let started = format!(
        "SELECT count(*) FROM platform.case_instance \
          WHERE case_name = 'RefundDesk' AND tenant_id = '{org}'"
    );
    // Drain until the start lands (other tests share the queue).
    for _ in 0..10 {
        runtime.drain_case_events(50).await.expect("drain");
        if count(&started) > 0 {
            break;
        }
    }
    assert_eq!(count(&started), 1, "exactly one case starts");
    let case = runtime
        .load_case(org, CaseId::new(instance.to_string()))
        .await
        .expect("load")
        .expect("the case is stored at its deterministic id");
    let held = case
        .case_file
        .item(&CaseFileItemId::new("ticket"))
        .and_then(|item| item.value.as_ref())
        .and_then(|value| value["id"].as_str().map(str::to_string));
    assert_eq!(held.as_deref(), Some(ticket.to_string().as_str()), "the ticket is held by identity");
    let actor = count(&format!(
        "SELECT count(*) FROM platform.case_sentry_history \
          WHERE instance_id = '{instance}' AND actor = 'system:event:Ticket' AND action = 'start_case'"
    ));
    assert!(actor > 0, "the start is stamped as the System principal");

    // A redelivery (the same message again) starts nothing more.
    as_tenant(org, &format!("{created};"));
    for _ in 0..3 {
        runtime.drain_case_events(50).await.expect("drain");
    }
    assert_eq!(count(&started), 1, "a redelivery never starts a second case");
    // The pooled sync clients run their own runtime: drop them off the
    // async worker.
    tokio::task::block_in_place(move || drop(runtime));
}

/// Pherolang#452: `ticket.claim` is a transition the case file cannot
/// observe (a `reassign` self-loop also enters `InProgress`), so the case
/// waits on the host-raised listener `on_transition_ticket_claim`. The
/// update transaction captures the machine field before its write and runs
/// the emitted transition statement after it: a real move raises the
/// listener (`Claimed` occurs); a self-loop sends no signal at all.
#[tokio::test(flavor = "multi_thread")]
async fn a_transition_signal_raises_its_listener() {
    let _serial = SERIAL.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let url = std::env::var("CASE_EVENTS_DB_URL").expect("CASE_EVENTS_DB_URL");
    let runtime = CaseRuntime::new(url).expect("definitions validate");
    let org = Uuid::new_v4();
    let ticket = Uuid::new_v4();
    insert_ticket(org, ticket);
    let case_id = start_holding(&runtime, org, ticket).await;
    let signals = || {
        count(&format!(
            "SELECT count(*) FROM pgmq.q_{EVENTS_QUEUE} WHERE message ? 'signal'"
        ))
    };
    // The command plane's update: capture, write, trigger, transition.
    let transition = |set: &str| {
        let from: Option<String> = sync(|client| {
            client
                .query_one(machine_state_sql("Ticket", "state", ticket).as_str(), &[])
                .expect("capture")
                .get(0)
        });
        as_tenant(
            org,
            &format!(
                "UPDATE support.ticket SET {set}, updated_at = clock_timestamp() WHERE id = '{ticket}'; \
                 {}; {};",
                aggregate_change_sql("Ticket", ticket, org),
                aggregate_transition_sql("Ticket", "state", ticket, org, from.as_deref())
            ),
        );
    };
    let before = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_ne!(milestone_state(&before, "Claimed").as_deref(), Some("Completed"));

    transition("state = 'InProgress'");
    assert_eq!(signals(), 1, "the move is signalled");
    let report = runtime.drain_case_events(32).await.expect("claim drain");
    println!("claim drain: {report:?}");
    assert_eq!((report.applied, report.deleted, report.failed), (2, 2, 0));
    let claimed = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(milestone_state(&claimed, "Claimed").as_deref(), Some("Completed"));

    // The self-loop (`reassign`) leaves the field unchanged: no signal.
    transition("state = 'InProgress', refund_cents = 7");
    assert_eq!(signals(), 0, "an unchanged machine field sends no signal");
    let report = runtime.drain_case_events(32).await.expect("reassign drain");
    println!("reassign drain: {report:?}");
    assert_eq!(report.deleted, 1);
    assert_eq!(queued(), 0);
    // The pool holds sync clients: drop them off the async worker.
    tokio::task::block_in_place(move || drop(runtime));
}
