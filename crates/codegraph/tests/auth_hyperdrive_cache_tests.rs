//! The workers auth middleware under a Hyperdrive query cache (issue #1106).
//!
//! The auth calls `SELECT public.verify_api_key($1)`,
//! `SELECT public.resolve_jwt_context_for_org($1, $2)` and
//! `SELECT public.log_api_key_usage(..)` are reads by Hyperdrive's rule, so
//! on the cached binding a revoked key stayed valid for up to a minute and
//! an identical repeat of the usage log was answered without running (one
//! row for many requests). The generated fix, pinned here:
//!
//! 1. every auth statement runs on `fresh_client_source` (the cache-disabled
//!    `<binding>_NOCACHE` binding; the gateway's `PLATFORM_DB_NOCACHE`);
//! 2. the usage log is written after the response (`ctx.wait_until` on
//!    Workers, its own task natively), never in front of it;
//! 3. `verify_api_key` looks the key up by its SHA-256 digest, so moving off
//!    the cache does not put a bcrypt comparison on every request.
//!
//! Node-free legs run in PR CI. The live leg replays the emitted statements
//! against real Postgres through a stand-in that caches reads the way
//! Hyperdrive does (it reproduces the lost usage rows and the revoked key
//! that still verifies), then as the generated middleware routes them:
//!
//! ```bash
//! cargo test -p codegraph --test auth_hyperdrive_cache_tests -- --ignored --nocapture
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
    let mut project = ProjectConfig::default();
    project.database.persistence_provider =
        codegraph::generate::profile::PersistenceProvider::Cornucopia;
    let mut ctx = extra;
    ctx.as_object_mut().expect("a JSON object context").insert(
        "project".to_string(),
        serde_json::to_value(&project).unwrap(),
    );
    let ctx = tera::Context::from_serialize(&ctx).expect("tera context");
    tera.render(template, &ctx)
        .unwrap_or_else(|e| panic!("render {template} failed: {e}"))
}

fn worker_middleware() -> String {
    render(
        "scaffold/worker_middleware.tera",
        serde_json::json!({ "admin_roles": ["owner"] }),
    )
}

fn code_only(rendered: &str) -> String {
    rendered
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn statement<'a>(statements: &'a [String], needle: &str) -> &'a str {
    statements
        .iter()
        .find(|s| s.contains(needle))
        .unwrap_or_else(|| panic!("the worker middleware has no statement containing `{needle}`"))
}

// ── Node-free (PR CI) ────────────────────────────────────────────────────

/// Every connection the auth middleware opens is on the fresh source.
#[test]
fn every_auth_statement_runs_on_the_cache_disabled_source() {
    let code = code_only(&worker_middleware());
    assert!(
        !code.contains("state\n        .client_source") && !code.contains("state.client_source"),
        "the auth middleware must not open the cached source:\n{code}"
    );
    assert_eq!(
        code.matches(".fresh_client_source").count(),
        3,
        "the API-key check, the JWT lookup and the usage log ride the fresh source:\n{code}"
    );
}

/// Why it matters: the stand-in's Hyperdrive rule caches all three.
#[test]
fn the_auth_statements_would_be_cached_by_hyperdrive() {
    let statements = sql_statements(&worker_middleware());
    for needle in [
        "public.verify_api_key(",
        "public.resolve_jwt_context_for_org(",
        "public.log_api_key_usage(",
    ] {
        assert!(
            hyperdrive_would_cache(statement(&statements, needle)),
            "`{needle}` is a read by Hyperdrive's rule"
        );
    }
}

/// The usage log is handed off, never awaited in front of the response: on
/// Workers it rides the response and the fetch handler writes it in
/// `ctx.wait_until`; natively it is spawned.
#[test]
fn the_usage_log_is_written_after_the_response() {
    let code = code_only(&worker_middleware());
    let middleware = &code[code.find("pub async fn auth_middleware(").unwrap()..];
    let middleware = &middleware[..middleware.find("\n}\n").unwrap()];
    assert!(
        middleware.contains("response.extensions_mut().insert(log);")
            && middleware.contains("tokio::spawn(log.write());")
            && !middleware.contains(".await;\n    }\n\n    Ok(response)"),
        "the middleware hands the log off:\n{middleware}"
    );
    // The fetch handlers that drain it into `ctx.wait_until` are pinned over a
    // generated tree (`auth_api_routes_tests ::
    // workers_auth_reads_the_cache_disabled_source`).
}

/// The fast key check: the digest lookup comes before the bcrypt fallback.
#[test]
fn verify_api_key_looks_the_key_up_by_its_digest_first() {
    let sql = render("db/api_key_digest_migration.tera", serde_json::json!({}));
    let lookup = sql
        .find("WHERE key_digest = v_digest AND is_active = TRUE")
        .unwrap();
    let bcrypt = sql.find("crypt(p_api_key, v_key_record.key_hash)").unwrap();
    assert!(lookup < bcrypt, "{sql}");
}

// ── Live: the emitted SQL through a caching stand-in ─────────────────────

struct Outcome {
    usage_rows: i64,
    revoked_still_valid: bool,
}

/// Five identical authenticated requests (verify, then the usage log), then
/// the key is revoked and a sixth request verifies it again.
async fn replay(url: &str, cached: bool, key: &str, statements: &[String]) -> Outcome {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let verify = statement(statements, "public.verify_api_key(");
    let log = statement(statements, "public.log_api_key_usage(");
    let mut db = Replay {
        client,
        cache: cached.then(HashMap::new),
    };
    let key = key.to_string();
    let endpoint = "/api/v1/payroll/pay-run".to_string();
    let method = "GET".to_string();
    let status: i32 = 200;
    let empty = String::new();
    let mut api_key_id = uuid::Uuid::nil();
    for _ in 0..5 {
        let rows = db.query(verify, key.clone(), &[(&key, Type::TEXT)]).await;
        let value: serde_json::Value = rows[0].get(0);
        assert_eq!(value["valid"], true, "{value}");
        api_key_id = value["api_key_id"].as_str().unwrap().parse().unwrap();
        db.query(
            log,
            format!("{api_key_id}|{endpoint}|{method}|{status}"),
            &[
                (&api_key_id, Type::UUID),
                (&endpoint, Type::TEXT),
                (&method, Type::TEXT),
                (&status, Type::INT4),
                (&empty, Type::TEXT),
                (&empty, Type::TEXT),
            ],
        )
        .await;
    }
    db.client
        .execute(
            "UPDATE api_keys_private.api_keys SET is_active = false WHERE id = $1",
            &[&api_key_id],
        )
        .await
        .expect("revoke");
    let rows = db.query(verify, key.clone(), &[(&key, Type::TEXT)]).await;
    let value: serde_json::Value = rows[0].get(0);
    let usage_rows: i64 = db
        .client
        .query_one(
            "SELECT count(*) FROM api_keys_private.api_key_logs WHERE api_key_id = $1",
            &[&api_key_id],
        )
        .await
        .expect("count")
        .get(0);
    Outcome {
        usage_rows,
        revoked_still_valid: value["valid"] == true,
    }
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL); the test-ops-integration lane"]
async fn every_request_is_logged_and_a_revoked_key_is_refused_under_a_query_cache() {
    let base = resolve_base_target()
        .await
        .expect("a Postgres to test against");
    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    db.exec_as_admin("CREATE EXTENSION IF NOT EXISTS pgcrypto;")
        .await
        .expect("pgcrypto");
    // 0002 grants on the BaseJump tables; a minimal stand-in carries them.
    db.exec_as_admin(
        "CREATE SCHEMA IF NOT EXISTS basejump; \
         CREATE TABLE IF NOT EXISTS basejump.accounts (id uuid PRIMARY KEY, \
           personal_account boolean NOT NULL DEFAULT false, \
           created_at timestamptz NOT NULL DEFAULT now()); \
         CREATE TABLE IF NOT EXISTS basejump.account_user (account_id uuid, user_id uuid, \
           account_role text);",
    )
    .await
    .expect("BaseJump stand-in");
    let grant_ctx = serde_json::json!({ "grant_schemas": ["platform"] });
    db.exec_as_admin(&render("db/api_key_migration.tera", grant_ctx))
        .await
        .expect("0002");
    db.exec_as_admin(&render(
        "db/api_key_digest_migration.tera",
        serde_json::json!({}),
    ))
    .await
    .expect("0017");
    let statements = sql_statements(&worker_middleware());

    let result = async {
        let cached_key = db.provision_api_key().await?;
        let cached = replay(&db.url(), true, &cached_key, &statements).await;
        // The stand-in reproduces the fault: one usage row for five
        // requests, and the revoked key still verifies.
        if cached.usage_rows != 1 || !cached.revoked_still_valid {
            return Err(format!(
                "the caching stand-in should reproduce the fault (1 row, revoked key valid), \
                 got {} row(s), revoked valid = {}",
                cached.usage_rows, cached.revoked_still_valid
            ));
        }
        let fresh_key = db.provision_api_key().await?;
        let fresh = replay(&db.url(), false, &fresh_key, &statements).await;
        if fresh.usage_rows != 5 || fresh.revoked_still_valid {
            return Err(format!(
                "on the cache-disabled source every request is logged and a revoked key is \
                 refused: got {} row(s), revoked valid = {}",
                fresh.usage_rows, fresh.revoked_still_valid
            ));
        }
        Ok::<(), String>(())
    }
    .await;
    db.cleanup().await;
    result.unwrap();
}
