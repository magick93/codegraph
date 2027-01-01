//! The workers webhook plane under a Hyperdrive query cache (issue #1082).
//!
//! Hyperdrive caches every read it does not recognise as a write (default
//! `max_age` 60 s), finds uncacheable functions by matching the query text
//! against PostgreSQL's STABLE/VOLATILE names, and never invalidates on a
//! write. `pgmq.read(..)` claims messages from inside a SELECT and is on no
//! list, so a cached drain got the same claimed message back for about a
//! minute: one event became many delivery rows (and POSTs), later events
//! stayed hidden behind the cached result, and the consumer read a stale
//! `attempt`. A second source of duplicates: rows were re-dispatched 10 s
//! after the insert, while hosted Queues often take longer than that to
//! reach the consumer.
//!
//! The generated fix, pinned here:
//!
//! 1. every drain and consumer statement runs on `fresh_client_source`, the
//!    cache-disabled `<binding>_NOCACHE` Hyperdrive binding (the cached one
//!    keeps serving the API);
//! 2. a dispatched row carries a lease (`DISPATCH_LEASE_SECS`), and the
//!    re-dispatch is a claiming `UPDATE … RETURNING … SKIP LOCKED`;
//! 3. every POST carries `X-Webhook-Id: <delivery id>` (both topologies).
//!
//! Node-free legs run in PR CI. The live leg replays the EMITTED statements
//! against real Postgres twice — once through a stand-in that caches reads
//! the way Hyperdrive does (it reproduces the duplicate rows and the hidden
//! events), once the way the generated dispatcher routes them (exactly one
//! row and one POST per event, nothing re-dispatched while in flight):
//!
//! ```bash
//! cargo test -p codegraph --test webhook_hyperdrive_cache_tests -- --ignored --nocapture
//! ```

use std::collections::HashMap;
use std::path::Path;

use codegraph::generate::ProjectConfig;
use test_framework::hyperdrive_cache::{Replay, hyperdrive_would_cache, sql_statements};
use test_framework::postgres::{GateDb, resolve_base_target};
use tokio_postgres::types::Type;

#[path = "test_framework/mod.rs"]
mod test_framework;

fn render(template: &str, extra: serde_json::Value) -> String {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = codegraph::generate::template_engine::create_tera(&template_dir)
        .unwrap_or_else(|e| panic!("load templates: {e}"));
    let project = ProjectConfig::default();
    let mut ctx = extra;
    ctx.as_object_mut().expect("a JSON object context").insert(
        "project".to_string(),
        serde_json::to_value(&project).unwrap(),
    );
    let ctx = tera::Context::from_serialize(&ctx).expect("tera context");
    tera.render(template, &ctx)
        .unwrap_or_else(|e| panic!("render {template} failed: {e}"))
}

fn workers_dispatcher() -> String {
    render(
        "webhook/dispatch_worker.tera",
        serde_json::json!({
            "name": "orders",
            "queue_max_retries": 5,
            "has_events": false,
            "extra_event_queues": [],
        }),
    )
}

fn monolith_dispatcher() -> String {
    render(
        "webhook/dispatch.tera",
        serde_json::json!({ "evt_events": false }),
    )
}

fn statement<'a>(statements: &'a [String], needle: &str) -> &'a str {
    statements
        .iter()
        .find(|s| s.contains(needle))
        .unwrap_or_else(|| panic!("the workers dispatcher has no statement containing `{needle}`"))
}

// ── Node-free (PR CI) ────────────────────────────────────────────────────

/// Every connection the workers dispatcher opens is on the fresh source;
/// no statement can reach the cached binding.
#[test]
fn every_drain_statement_runs_on_the_cache_disabled_source() {
    let rendered = workers_dispatcher();
    let code: String = rendered
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !code.contains("state.client_source"),
        "the dispatcher must not open the cached source"
    );
    assert!(code.contains("state.fresh_client_source.client()"));
}

/// Why it matters: the stand-in's Hyperdrive rule caches exactly the drain
/// claim and the consumer's row read, and the re-dispatch claim is a write.
#[test]
fn the_reads_that_claim_work_would_be_cached_by_hyperdrive() {
    let statements = sql_statements(&workers_dispatcher());
    assert!(hyperdrive_would_cache(statement(&statements, "pgmq.read(")));
    assert!(hyperdrive_would_cache(statement(
        &statements,
        "SELECT d.event_payload, d.attempt"
    )));
    let claim = statement(&statements, "RETURNING d.id, d.tenant_id");
    assert!(!hyperdrive_would_cache(claim));
    assert!(claim.contains("FOR UPDATE OF r SKIP LOCKED"), "{claim}");
}

/// A dispatched row is leased: no 10 s window, and the consumer skips a row
/// an earlier job already delivered.
#[test]
fn a_dispatched_delivery_carries_the_lease() {
    let rendered = workers_dispatcher();
    assert!(!rendered.contains("interval '10 seconds'"));
    assert!(rendered.contains("pub const DISPATCH_LEASE_SECS: i32 = 300;"));
    let statements = sql_statements(&rendered);
    let insert = statement(&statements, "INSERT INTO platform.webhook_delivery");
    assert!(
        insert.contains("now() + make_interval(secs => $6)"),
        "{insert}"
    );
    let read = statement(&statements, "SELECT d.event_payload, d.attempt");
    assert!(read.contains("d.delivered_at IS NULL"), "{read}");
}

/// A cycle takes batch after batch: a cron that took one batch a minute kept
/// every tenant's webhooks behind one large write for hours. It stops before a
/// message whose consumer failed is visible again, so a cycle never tries one
/// twice.
#[test]
fn a_cycle_empties_the_queue() {
    let rendered = workers_dispatcher();
    let read = "pgmq.read($1, 30, 100)";
    assert!(rendered.contains(read), "{read}");
    assert!(rendered.contains("const DRAIN_BATCH: usize = 100;"));
    assert!(rendered.contains("const VISIBILITY_SECS: i32 = 30;"));
    assert!(rendered.contains("more |= events.len() == DRAIN_BATCH;"));
    // Both the Workers cycle and the native one.
    assert_eq!(
        rendered
            .matches("if !more || out_of_time(started) {")
            .count(),
        2
    );
    // The messages go in one call, after their delivery rows are saved.
    let statements = sql_statements(&rendered);
    assert!(
        statement(&statements, "pgmq.delete($1::text, $2::bigint[])").starts_with("SELECT"),
        "the array overload"
    );
}

/// Both dispatchers send a stable delivery id on every POST.
#[test]
fn every_post_carries_a_stable_delivery_id() {
    let workers = workers_dispatcher();
    assert!(
        workers.contains(r#"headers.push(("X-Webhook-Id".to_string(), delivery_id.to_string()));"#)
    );
    assert!(workers.contains("outbound_headers(job.delivery_id,"));
    let monolith = monolith_dispatcher();
    assert!(monolith.contains(r#"req = req.header("X-Webhook-Id", delivery_id.to_string());"#));
}

/// The worker's wrangler.toml binds the cache-disabled config beside the
/// cached one exactly when the worker drains webhooks or events.
#[test]
fn wrangler_binds_the_cache_disabled_config_for_draining_workers() {
    let base = serde_json::json!({
        "worker_name": "app-orders",
        "name": "orders",
        "compatibility_date": "2026-11-01",
        "hyperdrive_binding": "HYPERDRIVE",
        "postgres_schema": "orders",
        "has_events": false,
        "queue_binding": "WEBHOOK_QUEUE",
        "queue_name": "app-orders-webhooks",
        "queue_max_retries": 5,
        "cf_event_producers": [],
        "cf_event_consumers": [],
        "service_bindings": [],
        "cron_triggers": [],
        "observability": false,
        "env_sections": "",
    });
    let mut with = base.clone();
    with["has_webhooks"] = true.into();
    let mut without = base;
    without["has_webhooks"] = false.into();
    let with = render("scaffold/worker_wrangler.tera", with);
    let without = render("scaffold/worker_wrangler.tera", without);
    assert!(with.contains("binding = \"HYPERDRIVE_NOCACHE\""), "{with}");
    assert!(with.contains("--caching-disabled"));
    assert!(!without.contains("HYPERDRIVE_NOCACHE"));
}

// ── Live: the emitted SQL through a caching stand-in ─────────────────────

const WEBHOOK_TABLES: &str = r#"
CREATE SCHEMA IF NOT EXISTS platform;
CREATE TABLE platform.webhook_endpoint (
    id uuid PRIMARY KEY, url text NOT NULL, hmac_secret text,
    headers jsonb NOT NULL DEFAULT '{}', is_active boolean NOT NULL DEFAULT true);
CREATE TABLE platform.webhook_delivery (
    id uuid PRIMARY KEY, tenant_id uuid NOT NULL, endpoint_id uuid NOT NULL,
    subscription_id uuid NOT NULL, event_payload jsonb NOT NULL,
    attempt int NOT NULL DEFAULT 1, next_retry_at timestamptz,
    response_status int, response_body text, delivered_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now());
"#;

/// The outcome of one replay: delivery rows per event, POSTs per event.
struct Outcome {
    rows: HashMap<String, i64>,
    posts: HashMap<String, i64>,
}

/// Three events sent one per drain over the first three of ten drains, the
/// consumer running after every drain: the crewbase#203 flow (three updates,
/// the dispatch pump hit repeatedly).
/// Each drain first claims due rows (the re-dispatch), then reads the queue,
/// inserts a row per message and deletes the messages; the consumer reads
/// each job's row and records the delivery.
async fn replay(url: &str, cached: bool, statements: &[String]) -> Outcome {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(test_framework::pgmq::PGMQ_FUNCTIONAL_SHIM)
        .await
        .expect("pgmq stand-in");
    client
        .batch_execute(WEBHOOK_TABLES)
        .await
        .expect("webhook tables");
    client
        .batch_execute("SELECT pgmq.create('events_orders')")
        .await
        .expect("queue");
    let endpoint = uuid::Uuid::from_u128(1);
    let tenant = uuid::Uuid::from_u128(2);
    let subscription = uuid::Uuid::from_u128(3);
    let mut next_delivery: u128 = 100;
    client
        .execute(
            "INSERT INTO platform.webhook_endpoint (id, url) VALUES ($1, 'https://receiver.test')",
            &[&endpoint],
        )
        .await
        .expect("endpoint");

    let read = statement(statements, "pgmq.read(");
    let insert = statement(statements, "INSERT INTO platform.webhook_delivery");
    let delete = statement(statements, "pgmq.delete(");
    let claim = statement(statements, "RETURNING d.id, d.tenant_id");
    let row_read = statement(statements, "SELECT d.event_payload, d.attempt");
    let delivered = statement(
        statements,
        "SET response_status = $1, response_body = $2, delivered_at",
    );

    let mut db = Replay {
        client,
        cache: cached.then(HashMap::new),
    };
    let queue = "events_orders".to_string();
    let max_retries: i32 = 5;
    let lease: i32 = 300;
    let mut posts: HashMap<String, i64> = HashMap::new();
    for drain in 0..10 {
        // An update lands between drains, as in crewbase#203 (three updates
        // while the dispatch pump runs).
        if drain < 3 {
            let message = serde_json::json!({
                "event_type": "updated",
                "correlation_id": format!("event-{}", drain + 1),
            });
            db.client
                .execute_typed(
                    "SELECT pgmq.send('events_orders', $1)",
                    &[(&message, Type::JSONB)],
                )
                .await
                .expect("send");
        }
        let mut jobs: Vec<uuid::Uuid> = Vec::new();
        for row in db
            .query(
                claim,
                String::new(),
                &[(&max_retries, Type::INT4), (&lease, Type::INT4)],
            )
            .await
        {
            jobs.push(row.get(0));
        }
        let mut done: Vec<i64> = Vec::new();
        let messages = db.query(read, queue.clone(), &[(&queue, Type::TEXT)]).await;
        for message in messages {
            let msg_id: i64 = message.get(0);
            let payload: serde_json::Value = message.get(1);
            next_delivery += 1;
            let delivery = uuid::Uuid::from_u128(next_delivery);
            db.client
                .execute_typed(
                    insert,
                    &[
                        (&delivery, Type::UUID),
                        (&tenant, Type::UUID),
                        (&endpoint, Type::UUID),
                        (&subscription, Type::UUID),
                        (&payload, Type::JSONB),
                        (&lease, Type::INT4),
                    ],
                )
                .await
                .expect("insert delivery");
            done.push(msg_id);
            jobs.push(delivery);
        }
        if !done.is_empty() {
            db.client
                .execute_typed(delete, &[(&queue, Type::TEXT), (&done, Type::INT8_ARRAY)])
                .await
                .expect("delete the messages");
        }
        // The consumer.
        for job in jobs {
            let rows = db
                .query(row_read, job.to_string(), &[(&job, Type::UUID)])
                .await;
            let Some(row) = rows.first() else { continue };
            let payload: serde_json::Value = row.get(0);
            let attempt: i32 = row.get(1);
            let id = payload["correlation_id"].as_str().unwrap_or("").to_string();
            *posts.entry(id).or_default() += 1;
            let status: i32 = 200;
            let body = "ok".to_string();
            db.client
                .execute_typed(
                    delivered,
                    &[
                        (&status, Type::INT4),
                        (&body, Type::TEXT),
                        (&attempt, Type::INT4),
                        (&job, Type::UUID),
                    ],
                )
                .await
                .expect("record delivery");
        }
    }

    let mut rows = HashMap::new();
    for row in db
        .client
        .query(
            "SELECT event_payload->>'correlation_id', count(*) FROM platform.webhook_delivery GROUP BY 1",
            &[],
        )
        .await
        .expect("count rows")
    {
        rows.insert(row.get::<_, String>(0), row.get::<_, i64>(1));
    }
    Outcome { rows, posts }
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL); the test-ops-integration lane"]
async fn one_event_gives_one_delivery_and_one_post_under_a_query_cache() {
    let statements = sql_statements(&workers_dispatcher());
    let base = resolve_base_target().await.expect("a Postgres base target");

    // The stand-in reproduces the staging failure when the drain reads
    // through the cache: the first event is inserted on every drain, and
    // the next two are never seen.
    let db = GateDb::create(base.clone()).await.expect("database");
    let stale = replay(&db.url(), true, &statements).await;
    db.cleanup().await;
    assert!(
        stale.rows.get("event-1").copied().unwrap_or(0) > 1,
        "the caching stand-in must reproduce the duplicate rows: {:?}",
        stale.rows
    );
    assert!(!stale.rows.contains_key("event-3"), "{:?}", stale.rows);

    // The generated dispatcher reads through the cache-disabled binding.
    let db = GateDb::create(base).await.expect("database");
    let fresh = replay(&db.url(), false, &statements).await;
    db.cleanup().await;
    for event in ["event-1", "event-2", "event-3"] {
        assert_eq!(fresh.rows.get(event), Some(&1), "rows: {:?}", fresh.rows);
        assert_eq!(fresh.posts.get(event), Some(&1), "posts: {:?}", fresh.posts);
    }
}

// ── Live: a delivery that keeps failing ──────────────────────────────────

/// One dispatcher's emitted statements, driven by hand.
struct Failing<'a> {
    client: &'a tokio_postgres::Client,
    claim: &'a str,
    failed: &'a str,
    deactivate: &'a str,
    retry: &'a str,
    /// The claim takes the lease as a second parameter.
    leases: bool,
}

impl Failing<'_> {
    async fn sql(&self, sql: &str) {
        self.client.batch_execute(sql).await.expect(sql);
    }

    async fn claimed(&self) -> Vec<uuid::Uuid> {
        let (tries, lease) = (5_i32, 0_i32);
        let mut params: Vec<(&(dyn tokio_postgres::types::ToSql + Sync), Type)> =
            vec![(&tries, Type::INT4)];
        if self.leases {
            params.push((&lease, Type::INT4));
        }
        let rows = self
            .client
            .query_typed(self.claim, &params)
            .await
            .expect("claim");
        rows.iter().map(|row| row.get(0)).collect()
    }

    /// Fail try number `attempt` of `delivery`; the next one is due at once.
    async fn fail(&self, delivery: uuid::Uuid, attempt: i32) {
        assert_eq!(self.claimed().await, [delivery], "try {attempt}");
        let (status, body, next) = (503_i32, "down", attempt + 1);
        let due = std::time::SystemTime::now() - std::time::Duration::from_secs(1);
        self.client
            .execute_typed(
                self.failed,
                &[
                    (&status, Type::INT4),
                    (&body, Type::TEXT),
                    (&next, Type::INT4),
                    (&due, Type::TIMESTAMPTZ),
                    (&delivery, Type::UUID),
                ],
            )
            .await
            .expect("record the failure");
    }

    async fn deactivate(&self, delivery: uuid::Uuid) -> u64 {
        self.client
            .execute_typed(
                self.deactivate,
                &[
                    (&uuid::Uuid::from_u128(1), Type::UUID),
                    (&delivery, Type::UUID),
                ],
            )
            .await
            .expect("deactivate")
    }
}

/// A delivery gets five tries, then its endpoint goes off, unless something
/// got through meanwhile. Retry starts over, and what an older version left
/// one try short is not suddenly sent.
#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL); the test-ops-integration lane"]
async fn an_endpoint_that_stays_down_is_switched_off_after_its_last_try() {
    let base = resolve_base_target().await.expect("a Postgres base target");
    for (dispatcher, api, leases) in [
        (
            workers_dispatcher(),
            "webhook/api_endpoints_cornucopia.tera",
            true,
        ),
        (monolith_dispatcher(), "webhook/api_endpoints.tera", false),
    ] {
        let statements = sql_statements(&dispatcher);
        let api = sql_statements(&render(api, serde_json::json!({})));
        let db = GateDb::create(base.clone()).await.expect("database");
        let (client, connection) = tokio_postgres::connect(&db.url(), tokio_postgres::NoTls)
            .await
            .expect("connect");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let run = Failing {
            client: &client,
            claim: statement(&statements, ".attempt < $1"),
            failed: statement(&statements, "attempt = $3, next_retry_at = $4"),
            deactivate: statement(&statements, "is_active = false"),
            retry: statement(&api, "attempt = 1, next_retry_at = now()"),
            leases,
        };
        run.sql(WEBHOOK_TABLES).await;
        // The monolith's claim joins the subscription.
        run.sql(
            "CREATE TABLE platform.event_subscription ( \
                 id uuid PRIMARY KEY, event_domain text, event_entity text, event_type text); \
             INSERT INTO platform.event_subscription (id) \
                 VALUES ('00000000-0000-0000-0000-000000000003'); \
             INSERT INTO platform.webhook_endpoint (id, url) \
                 VALUES ('00000000-0000-0000-0000-000000000001', 'x');",
        )
        .await;
        let add = |id: u32, attempt: i32, due: &str, delivered: &str| {
            format!(
                "INSERT INTO platform.webhook_delivery \
                 (id, tenant_id, endpoint_id, subscription_id, event_payload, attempt, next_retry_at, delivered_at) \
                 VALUES ('00000000-0000-0000-0000-{id:012}', '00000000-0000-0000-0000-000000000002', \
                 '00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000003', \
                 '{{}}', {attempt}, {due}, {delivered});"
            )
        };
        let id = |id: u32| format!("00000000-0000-0000-0000-{id:012}").parse().unwrap();
        let (left_behind, failing): (uuid::Uuid, uuid::Uuid) = (id(10), id(11));
        run.sql(&add(10, 5, "now() - interval '2 days'", "NULL"))
            .await;
        run.sql(&add(11, 1, "now()", "NULL")).await;

        for attempt in 1..=5 {
            run.fail(failing, attempt).await;
        }
        assert!(run.claimed().await.is_empty(), "five tries, then none");

        // Something got through while it was failing: the endpoint works.
        run.sql(&add(12, 1, "NULL", "now() + interval '1 second'"))
            .await;
        assert_eq!(run.deactivate(failing).await, 0);
        run.sql("DELETE FROM platform.webhook_delivery WHERE delivered_at IS NOT NULL")
            .await;
        assert_eq!(run.deactivate(failing).await, 1);
        assert_eq!(run.deactivate(failing).await, 0, "only once");

        // Switched on again, Retry gives either delivery all its tries.
        run.sql("UPDATE platform.webhook_endpoint SET is_active = true")
            .await;
        for delivery in [failing, left_behind] {
            assert!(run.claimed().await.is_empty());
            let updated = client
                .execute_typed(
                    run.retry,
                    &[
                        (&delivery, Type::UUID),
                        (&uuid::Uuid::from_u128(1), Type::UUID),
                        (&uuid::Uuid::from_u128(2), Type::UUID),
                    ],
                )
                .await
                .expect("retry");
            assert_eq!(updated, 1);
            for attempt in 1..=5 {
                run.fail(delivery, attempt).await;
            }
        }
        drop(client);
        db.cleanup().await;
    }
}

/// A delivered webhook loses its payload and is deleted later; one that was
/// given up is kept longer, with its payload, because it can be retried. The
/// domain's own ages apply, and one that may still be sent stays.
#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL); the test-ops-integration lane"]
async fn old_deliveries_are_cleared_and_deleted() {
    let base = resolve_base_target().await.expect("a Postgres base target");
    for dispatcher in [workers_dispatcher(), monolith_dispatcher()] {
        let statements = sql_statements(&dispatcher);
        let db = GateDb::create(base.clone()).await.expect("database");
        let (client, connection) = tokio_postgres::connect(&db.url(), tokio_postgres::NoTls)
            .await
            .expect("connect");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let indexes = render("db/webhook_retention_migration.tera", serde_json::json!({}));
        client
            .batch_execute(&format!(
                "{WEBHOOK_TABLES} \
                 CREATE TABLE platform.event_subscription (id uuid PRIMARY KEY, event_domain text); \
                 INSERT INTO platform.event_subscription VALUES \
                     ('00000000-0000-0000-0000-000000000003', 'orders'), \
                     ('00000000-0000-0000-0000-000000000004', 'other'); \
                 INSERT INTO platform.webhook_endpoint (id, url, is_active) VALUES \
                     ('00000000-0000-0000-0000-000000000001', 'on', true), \
                     ('00000000-0000-0000-0000-000000000002', 'off', false); \
                 {indexes} {indexes}"
            ))
            .await
            .expect("tables and indexes");
        // name, endpoint, subscription, tries, finished or last due, delivered
        for (id, endpoint, subscription, attempt, days, delivered) in [
            (10, 1, 3, 1, 6, true),   // recent
            (11, 1, 3, 1, 8, true),   // cleared
            (12, 1, 3, 1, 31, true),  // deleted
            (13, 1, 4, 1, 31, true),  // another domain's
            (14, 1, 3, 6, 31, false), // given up, kept
            (15, 1, 3, 6, 91, false), // given up, deleted
            (16, 1, 3, 2, 91, false), // still has tries
            (17, 2, 3, 2, 91, false), // its endpoint is off
        ] {
            let at = format!("now() - interval '{days} days'");
            let (due, delivered) = if delivered {
                ("NULL", at.as_str())
            } else {
                (at.as_str(), "NULL")
            };
            client
                .batch_execute(&format!(
                    "INSERT INTO platform.webhook_delivery (id, tenant_id, endpoint_id, subscription_id, \
                         event_payload, response_body, attempt, created_at, next_retry_at, delivered_at) \
                     VALUES ('00000000-0000-0000-0000-{id:012}', gen_random_uuid(), \
                         '00000000-0000-0000-0000-{endpoint:012}', '00000000-0000-0000-0000-{subscription:012}', \
                         '{{\"a\":1}}', 'ok', {attempt}, {at}, {due}, {delivered})"
                ))
                .await
                .expect("a delivery");
        }
        for (needle, days, rows) in [
            ("d.delivered_at IS NULL AND d.created_at", 90_i32, 2),
            ("s.event_domain = $1            AND d.delivered_at <", 30, 1),
            ("SET event_payload = 'null'", 7, 1),
        ] {
            let squeeze = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
            let sql = statements
                .iter()
                .find(|sql| squeeze(sql).contains(&squeeze(needle)))
                .unwrap_or_else(|| panic!("no statement with `{needle}`"));
            let changed = client
                .execute_typed(
                    sql,
                    &[
                        (&"orders", Type::TEXT),
                        (&days, Type::INT4),
                        (&100_i32, Type::INT4),
                    ],
                )
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e:?}"));
            assert_eq!(changed, rows, "{sql}");
        }
        let left: String = client
            .query_one(
                "SELECT string_agg(right(id::text, 2) || CASE WHEN event_payload = 'null' \
                     AND response_body IS NULL THEN ' cleared' ELSE '' END, ',' ORDER BY id) \
                   FROM platform.webhook_delivery",
                &[],
            )
            .await
            .expect("what is left")
            .get(0);
        assert_eq!(left, "10,11 cleared,13,14,16");
        drop(client);
        db.cleanup().await;
    }
}
