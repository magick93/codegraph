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

/// Every SQL string literal in rendered Rust source (the reading rules of
/// `webhook_dispatch_pgmq_tests::pgmq_statements`: comments skipped, `\"`
/// and backslash-newline continuations read as the compiler reads them).
fn sql_statements(rendered: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    let (mut in_string, mut in_char, mut skip_leading_ws) = (false, false, false);
    for line in rendered.lines() {
        let mut chars = line.chars().peekable();
        if in_string && skip_leading_ws {
            while matches!(chars.peek(), Some(' ' | '\t')) {
                chars.next();
            }
            skip_leading_ws = false;
        }
        while let Some(ch) = chars.next() {
            if in_char {
                if ch == '\\' {
                    chars.next();
                } else if ch == '\'' {
                    in_char = false;
                }
                continue;
            }
            if !in_string && ch == '/' && chars.peek() == Some(&'/') {
                break;
            }
            if in_string && ch == '\\' {
                match chars.next() {
                    Some('"') => current.push('"'),
                    Some('\\') => current.push('\\'),
                    Some(other) => {
                        current.push('\\');
                        current.push(other);
                    }
                    None => skip_leading_ws = true,
                }
                continue;
            }
            if ch == '"' {
                if in_string {
                    in_string = false;
                    let text = std::mem::take(&mut current);
                    let head = text.trim_start().to_ascii_uppercase();
                    if ["SELECT ", "INSERT ", "UPDATE ", "DELETE ", "WITH "]
                        .iter()
                        .any(|k| head.starts_with(k))
                    {
                        statements.push(text);
                    }
                } else {
                    in_string = true;
                }
                continue;
            }
            if !in_string && ch == '\'' {
                in_char = true;
                continue;
            }
            if in_string {
                current.push(ch);
            }
        }
    }
    statements
}

/// The stand-in's model of Hyperdrive's rule: a statement is cached when it
/// is a read (not a write by its leading keyword) and its text names none of
/// PostgreSQL's STABLE/VOLATILE functions. Text matching, as Hyperdrive does
/// it, so `pgmq.read(..)` — a write hidden in a SELECT — is cached.
fn hyperdrive_would_cache(sql: &str) -> bool {
    let upper = sql.to_ascii_uppercase();
    let head = upper.trim_start();
    if !(head.starts_with("SELECT ") || head.starts_with("WITH ")) {
        return false;
    }
    const UNCACHEABLE: &[&str] = &[
        "NOW()",
        "CURRENT_TIMESTAMP",
        "CURRENT_DATE",
        "CURRENT_TIME",
        "LOCALTIMESTAMP",
        "CLOCK_TIMESTAMP(",
        "STATEMENT_TIMESTAMP(",
        "RANDOM(",
        "LASTVAL(",
        "CURRVAL(",
        "NEXTVAL(",
        "GEN_RANDOM_UUID(",
    ];
    !UNCACHEABLE.iter().any(|f| upper.contains(f))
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

/// A client that caches reads by text + parameters, as Hyperdrive does
/// within one `max_age` (the whole replay runs inside one).
struct Replay {
    client: tokio_postgres::Client,
    cache: Option<HashMap<String, Vec<tokio_postgres::Row>>>,
}

impl Replay {
    async fn query(
        &mut self,
        sql: &str,
        key: String,
        params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)],
    ) -> Vec<tokio_postgres::Row> {
        let cacheable = hyperdrive_would_cache(sql);
        if let (true, Some(cache)) = (cacheable, self.cache.as_ref()) {
            let cache_key = format!("{sql}|{key}");
            if let Some(rows) = cache.get(&cache_key) {
                return rows.clone();
            }
        }
        let rows = self
            .client
            .query_typed(sql, params)
            .await
            .unwrap_or_else(|e| panic!("`{sql}` failed: {e:?}"));
        if let (true, Some(cache)) = (cacheable, self.cache.as_mut()) {
            cache.insert(format!("{sql}|{key}"), rows.clone());
        }
        rows
    }
}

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
/// inserts a row per message and deletes the message; the consumer reads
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
            db.client
                .execute_typed(delete, &[(&queue, Type::TEXT), (&msg_id, Type::INT8)])
                .await
                .expect("delete message");
            jobs.push(delivery);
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
