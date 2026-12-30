//! Webhook tenancy, administration and Workers parity (issue #1076).
//!
//! The webhook plane leaked across tenants in both deployment modes:
//!
//! - `platform.find_webhook_subscriptions` matched subscriptions with no
//!   tenant predicate. It is `SECURITY DEFINER` and the table owner bypasses
//!   row-level security, so an event of one organization was POSTed to every
//!   organization's matching webhook.
//! - The management API's SQL named no tenant either, so in legacy pool mode
//!   (the serving pool is the owner) list/delete/rotate crossed tenants.
//! - Any authenticated session could manage webhooks.
//!
//! Two layers hold the fix:
//!
//! 1. **Node-free (PR CI)**: the emitted migration carries the tenant
//!    predicates; every SQL literal of both API variants that touches a
//!    webhook table names `tenant_id`; every handler calls `authorize`; the
//!    Workers queue consumer no longer retries a failed POST immediately; the
//!    UI loaders follow `api_version`.
//! 2. **Live (the ops lane, ignored)**: the CURRENT generators' migration set
//!    is applied to the Supabase image; the subscription lookup returns only
//!    the event tenant's endpoint, and the API's delete statements, run as
//!    `app_user` for one organization, cannot touch another's endpoint and
//!    do remove an endpoint that has a delivery log.
//!
//! ```bash
//! cargo test -p codegraph --test webhook_tenancy_tests
//! cargo test -p codegraph --test webhook_tenancy_tests -- --ignored --nocapture
//! ```

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::path::{Path, PathBuf};

use codegraph::generate::ProjectConfig;
use codegraph_ops::db::{psql_exec, psql_query};
use codegraph_ops::pg::PgTarget;
use test_framework::postgres::{GateDb, resolve_base_target};

const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";
const ENDPOINT_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const ENDPOINT_B: &str = "bbbbbbbb-0000-4000-8000-000000000001";
const SUB_A: &str = "aaaaaaaa-0000-4000-8000-000000000002";
const SUB_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

fn render(template: &str, extra: serde_json::Value) -> String {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = codegraph::generate::template_engine::create_tera(&template_dir)
        .unwrap_or_else(|e| panic!("load templates: {e}"));
    let mut ctx = extra;
    ctx.as_object_mut().expect("a JSON object context").insert(
        "project".to_string(),
        serde_json::to_value(ProjectConfig::default()).unwrap(),
    );
    let ctx = tera::Context::from_serialize(&ctx).expect("tera context");
    tera.render(template, &ctx)
        .unwrap_or_else(|e| panic!("render {template} failed: {e}"))
}

fn monolith_api() -> String {
    render("webhook/api_endpoints.tera", serde_json::json!({}))
}

/// The check every administrative route asks, part of the middleware.
fn admin_access() -> String {
    render(
        "scaffold/admin_access.tera",
        serde_json::json!({ "admin_roles": ["owner", "admin"] }),
    )
}

fn workers_api() -> String {
    render(
        "webhook/api_endpoints_cornucopia.tera",
        serde_json::json!({}),
    )
}

fn tenancy_migration() -> String {
    render("db/webhook_tenancy_migration.tera", serde_json::json!({}))
}

/// The string literals of rendered Rust source, read the way the compiler
/// reads them: `"…"` with `\"`/`\\` escapes and the backslash-newline
/// continuation (which swallows the next line's leading whitespace), and
/// `r#"…"#`. Line comments are skipped, so a doc comment quoting SQL is not
/// mistaken for a statement.
fn string_literals(source: &str) -> Vec<String> {
    let code: String = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let chars: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Character literals ('"', '\'') never open a string.
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\\') && chars.get(i + 3) == Some(&'\'') {
                i += 4;
                continue;
            }
            if chars.get(i + 2) == Some(&'\'') {
                i += 3;
                continue;
            }
        }
        if c == 'r' && chars.get(i + 1) == Some(&'#') && chars.get(i + 2) == Some(&'"') {
            let start = i + 3;
            let mut j = start;
            while j + 1 < chars.len() && !(chars[j] == '"' && chars[j + 1] == '#') {
                j += 1;
            }
            out.push(chars[start..j].iter().collect());
            i = j + 2;
            continue;
        }
        if c == '"' {
            let mut literal = String::new();
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '"' {
                if chars[j] == '\\' {
                    match chars.get(j + 1) {
                        Some('\n') => {
                            j += 2;
                            while j < chars.len() && chars[j].is_whitespace() {
                                j += 1;
                            }
                            continue;
                        }
                        Some(next) => {
                            literal.push(*next);
                            j += 2;
                            continue;
                        }
                        None => break,
                    }
                }
                literal.push(chars[j]);
                j += 1;
            }
            out.push(literal);
            i = j + 1;
            continue;
        }
        i += 1;
    }
    out
}

/// Every SQL literal that touches a webhook table.
fn webhook_statements(source: &str) -> Vec<String> {
    string_literals(source)
        .into_iter()
        .filter(|lit| {
            lit.contains("platform.webhook_endpoint")
                || lit.contains("platform.webhook_delivery")
                || lit.contains("platform.event_subscription")
        })
        .collect()
}

/// The body of every `pub async fn` handler.
fn handler_bodies(source: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(pos) = rest.find("pub async fn ") {
        let after = &rest[pos + "pub async fn ".len()..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let end = after.find("\npub async fn ").unwrap_or(after.len());
        out.push((name, after[..end].to_string()));
        rest = &after[end..];
    }
    out
}

#[test]
fn the_extractor_reads_continuations_raw_strings_and_skips_comments() {
    let source = "// \"platform.webhook_endpoint in a comment\"\n\
                  let a = \"SELECT 1 \\\n      FROM t\";\n\
                  let b = r#\"raw \"quoted\" text\"#;\n\
                  let c = '\"';\n\
                  let d = s.replace('\\'', \"''\");\n";
    assert_eq!(
        string_literals(source),
        vec![
            "SELECT 1 FROM t".to_string(),
            "raw \"quoted\" text".to_string(),
            "''".to_string(),
        ]
    );
}

#[test]
fn the_migration_scopes_the_subscription_lookup_to_the_event_tenant() {
    let sql = tenancy_migration();
    for predicate in ["s.tenant_id = p_tenant_id", "e.tenant_id = p_tenant_id"] {
        assert!(sql.contains(predicate), "missing `{predicate}`:\n{sql}");
    }
    assert!(sql.contains("CREATE OR REPLACE FUNCTION platform.find_webhook_subscriptions("));
    assert!(sql.contains("SET search_path = platform, pg_temp"), "{sql}");
    assert!(
        sql.contains("REVOKE EXECUTE ON FUNCTION platform.find_webhook_subscriptions(UUID, TEXT, TEXT, TEXT) FROM PUBLIC;"),
        "{sql}"
    );
    // The migration file name sorts after the platform schema it amends, and
    // its `_rls` suffix puts it in the ops harness's policy phase.
    let name = codegraph::generate::db::platform_schema::WEBHOOK_TENANCY_MIGRATION;
    assert!(name > "0005_platform_schema.sql", "{name}");
    assert!(name.ends_with("_rls.sql"), "{name}");
}

#[test]
fn every_webhook_statement_names_the_tenant_in_both_api_variants() {
    for (label, source) in [("monolith", monolith_api()), ("workers", workers_api())] {
        let statements = webhook_statements(&source);
        assert!(
            statements.len() >= 12,
            "{label}: expected the API's webhook statements, found {}: {statements:#?}",
            statements.len()
        );
        let untenanted: Vec<&String> = statements
            .iter()
            .filter(|s| !s.contains("tenant_id"))
            .collect();
        assert!(
            untenanted.is_empty(),
            "{label}: webhook statements without a tenant predicate: {untenanted:#?}"
        );
    }
}

#[test]
fn every_handler_authorizes_and_runs_in_the_scoped_transaction() {
    for (label, source, scope_call) in [
        ("monolith", monolith_api(), "scoped(&state, &api_key_info)"),
        ("workers", workers_api(), "org_tx(&mut client,"),
    ] {
        let handlers = handler_bodies(&source);
        assert_eq!(
            handlers.len(),
            11,
            "{label}: {:?}",
            handlers.iter().map(|h| &h.0).collect::<Vec<_>>()
        );
        for (name, body) in &handlers {
            let action = if name.starts_with("list_") || name == "get_endpoint" {
                "read"
            } else {
                "write"
            };
            assert!(
                body.contains(&format!("authorize(&api_key_info, \"{action}\")?;")),
                "{label}::{name} must authorize `{action}`"
            );
            assert!(
                body.contains(scope_call),
                "{label}::{name} must run in the scoped transaction"
            );
        }
    }
    // The scoped transaction carries the organization AND the app_user role.
    assert!(monolith_api().contains("SET LOCAL ROLE app_user"));
    assert!(workers_api().contains("set_config('role', 'app_user', true)"));
}

#[test]
fn the_admin_gate_follows_the_role_floor_and_scopes() {
    for source in [monolith_api(), workers_api()] {
        assert!(
            source.contains(r#"info.may_administer("webhooks", "webhooks", action)"#),
            "{source}"
        );
        // Foreign or unknown ids answer 404; database detail is not echoed.
        assert!(source.contains("not_found(\"webhook endpoint\")"));
        assert!(
            !source.contains("e.to_string()})"),
            "no raw database errors in responses"
        );
    }
    let shared = codegraph::generate::authz::admin_roles(None);
    assert_eq!(
        shared,
        vec!["owner".to_string()],
        "the default hierarchy declares no `admin`"
    );
}

/// The emitted check, run: who may administer what.
#[test]
fn the_admin_check_admits_the_role_floor_and_the_areas_scopes() {
    const STUB: &str = r##"
pub enum AuthMode { Jwt { user_id: u8 }, ApiKey { api_key_id: u8 } }
pub struct AuthInfo { pub auth_mode: AuthMode, pub role: String, pub scopes: Vec<String> }

fn user(role: &str) -> AuthInfo {
    AuthInfo { auth_mode: AuthMode::Jwt { user_id: 1 }, role: role.into(), scopes: vec!["*".into()] }
}
fn key(scope: &str) -> AuthInfo {
    AuthInfo { auth_mode: AuthMode::ApiKey { api_key_id: 1 }, role: "owner".into(), scopes: vec![scope.into()] }
}

fn main() {
    let may = |info: AuthInfo| info.may_administer("api_keys", "API keys", "read");
    assert!(may(user("owner")).is_ok() && may(user("admin")).is_ok());
    // A user's scopes and a key's role decide nothing.
    assert_eq!(
        may(user("member")).unwrap_err(),
        "the role `member` may not administer API keys (requires one of: owner, admin)"
    );
    for scope in ["*", "platform.api_keys.*", "platform.api_keys.read"] {
        assert!(may(key(scope)).is_ok(), "{scope}");
    }
    for scope in ["platform.api_keys.create", "platform.webhooks.*", "platform.*", "api_keys.read", ""] {
        assert_eq!(
            may(key(scope)).unwrap_err(),
            "the API key lacks the scope `platform.api_keys.read` (or `platform.api_keys.*`)",
            "{scope}"
        );
    }
}
"##;
    let scratch = tempfile::tempdir().expect("scratch dir");
    let source = scratch.path().join("main.rs");
    std::fs::write(&source, format!("{STUB}{}", admin_access())).expect("source");
    let bin = scratch.path().join("check");
    for mut command in [
        {
            let mut rustc = std::process::Command::new("rustc");
            rustc.args(["--edition", "2021", "-A", "dead_code", "-o"]);
            rustc.arg(&bin).arg(&source);
            rustc
        },
        std::process::Command::new(&bin),
    ] {
        let out = command.output().expect("run");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

#[test]
fn subscriptions_may_only_point_at_the_callers_endpoint() {
    for source in [monolith_api(), workers_api()] {
        let create = handler_bodies(&source)
            .into_iter()
            .find(|(name, _)| name == "create_subscription")
            .expect("create_subscription")
            .1;
        let check = create
            .find("endpoint_exists(&tx, endpoint_id, tenant_id)")
            .expect("ownership check");
        let insert = create
            .find("INSERT INTO platform.event_subscription")
            .expect("insert");
        assert!(check < insert, "the ownership check precedes the insert");
    }
}

#[test]
fn workers_queue_retries_only_unprocessable_jobs_after_a_delay() {
    let worker = include_str!("../../codegraph-generate/templates/scaffold/worker.tera");
    let consumers: Vec<String> = worker
        .match_indices("webhook_dispatch::deliver_job(&state, &job)")
        .map(|(i, _)| worker[i..].chars().take(700).collect())
        .collect();
    assert_eq!(consumers.len(), 2, "both queue consumers deliver jobs");
    for block in &consumers {
        assert!(block.contains("retry_with_options("), "{block}");
        assert!(block.contains("with_delay_seconds(30)"), "{block}");
        assert!(!block.contains("msg.retry();"), "{block}");
    }
    let dispatch = render(
        "webhook/dispatch_worker.tera",
        serde_json::json!({ "name": "orders", "queue_max_retries": 5, "extra_event_queues": [] }),
    );
    assert!(
        dispatch.contains("\"webhook delivery failed; retry scheduled\""),
        "{dispatch}"
    );
    assert!(
        !dispatch.contains("webhook delivery {} failed"),
        "a failed POST is recorded, not an Err"
    );
    assert!(dispatch.contains(".timeout(std::time::Duration::from_secs(30))"));
    assert!(dispatch.contains("(\"traceparent\".to_string(), tp.to_string())"));
}

#[test]
fn the_ui_loaders_follow_the_api_version() {
    for template in [
        "settings_webhooks_remote_ts.tera",
        "settings_webhook_form_remote_ts.tera",
        "settings_webhook_detail_remote_ts.tera",
    ] {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-generate/templates/ui/scaffold")
            .join(template);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("/api/v1/"), "{template} hard-codes /api/v1/");
        assert!(
            text.contains("/api/{{ project.api_version }}/webhooks/"),
            "{template}"
        );
    }
}

// ── Live: the generated migration set on the Supabase image ─────────────

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

async fn generate_migrations(out: &Path) {
    let fixtures = fixtures_dir();
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixtures.join("domains.toml"),
        output: out,
        sources: codegraph::driver::SourceArgs {
            schemas: Some(&fixtures),
            classifier: Some(&fixtures.join("classifier.toml")),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(PathBuf::from("definitely-absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("fixture generation must succeed");
}

/// Run `sql` as `app_user` under a session for `org`, returning
/// `OK|<value>` or `<SQLSTATE>|<message>`.
async fn probe(target: &PgTarget, org: &str, sql: &str) -> String {
    let payload = format!(
        "BEGIN;\nSET LOCAL ROLE app_user;\n\
         DO $probe_wrapper$\nDECLARE v text;\nBEGIN\n\
           PERFORM set_config('app.organization_id', '{org}', true);\n\
           CREATE TEMP TABLE IF NOT EXISTS probe_result(state text, detail text);\n\
           DELETE FROM probe_result;\n\
           BEGIN\n\
             EXECUTE $probe${sql}$probe$ INTO v;\n\
             INSERT INTO probe_result VALUES ('OK', coalesce(v, ''));\n\
           EXCEPTION WHEN OTHERS THEN\n\
             INSERT INTO probe_result VALUES (SQLSTATE, left(SQLERRM, 200));\n\
           END;\n\
         END\n$probe_wrapper$;\n\
         SELECT state || '|' || detail FROM probe_result;\n\
         COMMIT;"
    );
    let out = psql_query(target, &payload).await.expect("probe psql run");
    out.lines()
        .filter(|l| !matches!(l.trim(), "BEGIN" | "SET" | "DO" | "COMMIT" | ""))
        .rev()
        .find(|l| l.contains('|'))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// The workers API's delete statements for an endpoint, in emission order,
/// with the endpoint id and the organization bound as literals, wrapped in a
/// CTE so a probe reads the affected row count.
fn endpoint_delete_statements(endpoint: &str, org: &str) -> Vec<String> {
    let source = workers_api();
    let body = handler_bodies(&source)
        .into_iter()
        .find(|(name, _)| name == "delete_endpoint")
        .expect("delete_endpoint")
        .1;
    string_literals(&body)
        .into_iter()
        .filter(|lit| lit.starts_with("DELETE FROM platform."))
        .map(|sql| {
            let bound = sql
                .replace("$1", &format!("'{endpoint}'::uuid"))
                .replace("$2", &format!("'{org}'::uuid"));
            format!("WITH d AS ({bound} RETURNING 1) SELECT count(*)::text FROM d")
        })
        .collect()
}

#[tokio::test]
#[ignore = "generates + migrates a fixture; needs the Supabase postgres image (set DATABASE_URL)"]
async fn webhook_lookup_and_management_stay_inside_the_tenant() {
    let out = tempfile::tempdir().expect("temp output dir");
    generate_migrations(out.path()).await;
    let migrations = out.path().join("migrations");
    let tenancy =
        migrations.join(codegraph::generate::db::platform_schema::WEBHOOK_TENANCY_MIGRATION);
    assert!(tenancy.is_file(), "the pipeline must emit {tenancy:?}");

    let base = resolve_base_target()
        .await
        .expect("a Postgres base target (DATABASE_URL or the gate container)");
    let supabase_image = psql_query(
        &base,
        "SELECT count(*) FROM pg_namespace WHERE nspname = 'auth';",
    )
    .await
    .map(|v| v.trim() != "0")
    .unwrap_or(false);
    assert!(
        supabase_image,
        "this gate needs the Supabase postgres image (#640): the target at {}:{} has no `auth` schema",
        base.host, base.port
    );
    let db = GateDb::create(base)
        .await
        .expect("create the per-run database");
    let result = run_tenancy_probes(&db, &migrations).await;
    db.cleanup().await;
    result.expect("webhook tenancy probes");
}

async fn run_tenancy_probes(db: &GateDb, migrations: &Path) -> Result<(), String> {
    db.apply_migrations(migrations).await?;
    let target = PgTarget::from_url(&db.url()).map_err(|e| e.to_string())?;

    // Both organizations subscribe the same domain; tenant A has a delivery
    // log (the delete must clear it first — there is no cascade).
    psql_exec(
        &target,
        &format!(
            "INSERT INTO platform.webhook_endpoint (id, tenant_id, url, hmac_secret) VALUES \
               ('{ENDPOINT_A}', '{ORG_A}', 'https://a.example/hook', 'sa'), \
               ('{ENDPOINT_B}', '{ORG_B}', 'https://b.example/hook', 'sb'); \
             INSERT INTO platform.event_subscription (id, tenant_id, subscriber_type, subscriber_id, event_domain) VALUES \
               ('{SUB_A}', '{ORG_A}', 'webhook', '{ENDPOINT_A}', 'sales'), \
               ('{SUB_B}', '{ORG_B}', 'webhook', '{ENDPOINT_B}', 'sales'); \
             INSERT INTO platform.webhook_delivery (tenant_id, endpoint_id, subscription_id, event_payload) VALUES \
               ('{ORG_A}', '{ENDPOINT_A}', '{SUB_A}', '{{}}'::jsonb);"
        ),
    )
    .await
    .map_err(|e| format!("seed: {e}"))?;

    // (1) The dispatcher's lookup: an event of tenant A reaches A only.
    for (org, expected) in [
        (ORG_A, "https://a.example/hook"),
        (ORG_B, "https://b.example/hook"),
    ] {
        let got = probe(
            &target,
            org,
            &format!(
                "SELECT string_agg(url, ',' ORDER BY url) FROM platform.find_webhook_subscriptions('{org}'::uuid, 'sales', 'order', 'created')"
            ),
        )
        .await;
        if got != format!("OK|{expected}") {
            return Err(format!(
                "event of {org} matched `{got}`, expected only {expected}"
            ));
        }
    }

    // (2) The API's delete path, as app_user for tenant A, against tenant
    // B's endpoint: nothing is removed.
    for sql in endpoint_delete_statements(ENDPOINT_B, ORG_A) {
        let got = probe(&target, ORG_A, &sql).await;
        if got != "OK|0" {
            return Err(format!(
                "tenant A's delete touched tenant B's rows: `{got}` for {sql}"
            ));
        }
    }
    let b_left = psql_query(
        &target,
        &format!("SELECT count(*) FROM platform.webhook_endpoint WHERE id = '{ENDPOINT_B}'"),
    )
    .await
    .map_err(|e| e.to_string())?;
    if b_left.trim() != "1" {
        return Err(format!("tenant B's endpoint is gone: {b_left}"));
    }

    // (3) The same path on tenant A's own endpoint, which has a delivery log:
    // the delivery, the subscription and the endpoint each go, in order.
    let mut counts = Vec::new();
    for sql in endpoint_delete_statements(ENDPOINT_A, ORG_A) {
        counts.push(probe(&target, ORG_A, &sql).await);
    }
    if counts != ["OK|1", "OK|1", "OK|1"] {
        return Err(format!("deleting tenant A's endpoint: {counts:?}"));
    }
    Ok(())
}

// ── Compile pin (#551): the monolith webhook API compiles standalone ────

/// The app surface the webhook API reaches: `AppState.db` and the session
/// types of the generated monolith middleware (`AuthInfo`/`AuthMode`).
const PIN_APP_STATE_RS: &str =
    "#[derive(Clone)]\npub struct AppState {\n    pub db: sea_orm::DatabaseConnection,\n}\n";
const PIN_MIDDLEWARE_RS: &str = r#"use uuid::Uuid;

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct AuthInfo {
    pub organization_id: Uuid,
    pub api_key_id: Uuid,
    pub user_id: Uuid,
    pub auth_mode: AuthMode,
    pub role: String,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub enum AuthMode {
    Jwt { user_id: Uuid },
    ApiKey { api_key_id: Uuid, raw_key: String },
}

pub type ApiKeyInfo = AuthInfo;
"#;

fn scratch_target_dir() -> PathBuf {
    std::env::temp_dir().join("codegraph-webhook-pin-target")
}

fn check_monolith_api(label: &str, api_rs: String) {
    let router_rs = render("webhook/api_router.tera", serde_json::json!({}));
    let scratch = tempfile::tempdir().expect("scratch crate dir");
    let root = scratch.path();
    let files = [
        ("Cargo.toml", format!(
            "[package]\nname = \"webhook_api_pin_{label}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\n\
             axum = \"0.8\"\n\
             sea-orm = {{ version = \"2\", features = [\"sqlx-postgres\", \"runtime-tokio-rustls\"] }}\n\
             serde = {{ version = \"1\", features = [\"derive\"] }}\n\
             serde_json = \"1\"\n\
             uuid = {{ version = \"1\", features = [\"v4\", \"serde\"] }}\n\
             chrono = {{ version = \"0.4\", features = [\"serde\"] }}\n\
             tracing = \"0.1\"\n\
             utoipa = {{ version = \"6\", features = [\"uuid\", \"chrono\"] }}\n\n[workspace]\n"
        )),
        ("src/lib.rs", "pub mod app_state;\npub mod middleware;\npub mod webhook_api;\npub mod webhook_router;\n".to_string()),
        ("src/app_state.rs", PIN_APP_STATE_RS.to_string()),
        ("src/middleware.rs", format!("{PIN_MIDDLEWARE_RS}{}", admin_access())),
        ("src/webhook_api.rs", api_rs),
        ("src/webhook_router.rs", router_rs),
    ];
    for (path, content) in files {
        let full = root.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("src dir");
        std::fs::write(&full, content).expect("scratch source");
    }
    let out = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["check", "--quiet"])
        .env("CARGO_TARGET_DIR", scratch_target_dir())
        .output()
        .expect("cargo must run");
    assert!(
        out.status.success(),
        "{label}: the emitted webhook API must compile standalone:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The emitted reading of an event, run on every envelope the dispatchers get:
/// a subscription narrowed to an entity or an event type must match each.
#[test]
fn a_subscription_is_looked_up_from_either_envelope() {
    let scratch = tempfile::tempdir().expect("scratch crate dir");
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"event_ref_pin\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\nserde_json = \"1\"\nuuid = \"1\"\n\n[workspace]\n",
    )
    .unwrap();
    let rules = render("webhook/delivery_rules.tera", serde_json::json!({}));
    let reading = &rules[rules.find("/// What a queued event").expect("the reading")..];
    std::fs::write(
        root.join("src/main.rs"),
        format!(
            r##"use uuid::Uuid;
{reading}
fn main() {{
    let org = "11111111-1111-4111-8111-111111111111";
    let read = |message: serde_json::Value| {{
        let event = EventRef::of(&message);
        assert_eq!(event.tenant_id.to_string(), org, "{{message}}");
        assert_eq!(event.domain, "time", "{{message}}");
        (event.event_type, event.entity)
    }};
    let is = |kind: &str, entity: &str| (kind.to_string(), entity.to_string());
    // A record change, native and as a CloudEvent.
    assert_eq!(read(serde_json::json!({{
        "event_type": "updated", "domain": "time", "entity_table": "run", "tenant_id": org
    }})), is("updated", "run"));
    assert_eq!(read(serde_json::json!({{
        "specversion": "1.0", "type": "operation_failed", "domain": "time",
        "entity_table": "background_operation", "tenantid": org
    }})), is("operation_failed", "background_operation"));
    // A declared event, which may name no entity.
    assert_eq!(read(serde_json::json!({{
        "event": "RunClosed", "event_type": "RunClosed", "domain": "time",
        "entity_table": null, "tenant_id": org
    }})), is("RunClosed", ""));
    let empty = EventRef::of(&serde_json::json!({{}}));
    assert!(empty.tenant_id.is_nil() && empty.event_type.is_empty());
}}
"##
        ),
    )
    .unwrap();
    let out = std::process::Command::new("cargo")
        .current_dir(root)
        .args(["run", "--quiet"])
        .env("CARGO_TARGET_DIR", scratch_target_dir())
        .output()
        .expect("cargo must run");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_monolith_webhook_api_compiles() {
    check_monolith_api("plain", monolith_api());
    check_monolith_api(
        "evt",
        render(
            "webhook/api_endpoints.tera",
            serde_json::json!({
                "evt_events": true,
                "evt_declared_events": ["OrderPlaced"],
            }),
        ),
    );
}
