//! DB-level authorization contract tests for #169 (middleware → RLS collapse).
//!
//! These tests pin the generated app's authorization semantics AT THE DATABASE
//! LAYER so the middleware→DB refactor cannot silently change HTTP behavior:
//!
//! - **Cross-tenant access stays a silent RLS filter** (404 on by-id, `[]` on
//!   list) — characterization: green before AND after the refactor.
//! - **Out-of-scope API-key operations raise the custom `P0403`
//!   INSUFFICIENT_SCOPE error** (mapped to 403 by the generated error mapper) —
//!   RED until the strict policy helpers land (#169 Phase 4).
//! - **Role denials raise `P0403`** for JWT identities (member cannot delete) —
//!   RED until permission graph data compiles into RLS (#169 Phase 5).
//!
//! Every case runs through one transaction mirroring the generated data path:
//! session vars (`app.organization_id`, `app.current_api_key`, `app.user_id`)
//! set via `set_config(..., true)`, under the `app_user` role — once in legacy
//! mode (superuser + `SET LOCAL ROLE app_user`) and once connecting directly
//! as `app_user` (the #169 app_user-pool mode).
//!
//! Ignored by default — needs a Supabase-compatible Postgres reachable at
//! `DATABASE_URL` (default `postgres://postgres:postgres@localhost:5432/postgres`)
//! and `psql` on PATH:
//!
//! ```text
//! cargo test -p codegraph-ops --test authz_contract -- --ignored --nocapture
//! ```

use codegraph_ops::db::{psql_exec, psql_query};
use codegraph_ops::migrate::run_api_migrations;
use codegraph_ops::pg::PgTarget;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Serializes cluster-level DDL (CREATE DATABASE / ALTER ROLE) and migration
/// runs across the tests in this binary.
static DB_LOCK: std::sync::LazyLock<tokio::sync::Mutex<()>> =
    std::sync::LazyLock::new(|| tokio::sync::Mutex::new(()));

/// Org A / org B fixture UUIDs (arbitrary — `create_api_key` has no FK).
const ORG_A: &str = "11111111-1111-4111-8111-111111111111";
const ORG_B: &str = "22222222-2222-4222-8222-222222222222";
/// JWT fixture user (arbitrary; never resolved against basejump here).
const USER_A: &str = "33333333-3333-4333-8333-333333333333";

/// Common probe: count every visible `common.code` row.
const COUNT_ALL: &str = "SELECT count(*) FROM common.code";

fn admin_target() -> PgTarget {
    let url = std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:5432/postgres".to_string());
    PgTarget::from_url(&url).expect("invalid DATABASE_URL")
}

fn migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../review/generated-candidate/migrations")
}

/// A no-op pgmq stand-in for plain Postgres targets (CI's `postgres:15`
/// service): queue create/send become sinks and the domain-event trigger
/// function becomes a pass-through. The contract cases never assert on event
/// emission — only on authorization.
const PGMQ_SHIM: &str = "\
-- Test shim: pgmq stand-in (no extension available).
CREATE SCHEMA IF NOT EXISTS pgmq;
CREATE OR REPLACE FUNCTION pgmq.create(p_name text) RETURNS void
AS $shim$ BEGIN END $shim$ LANGUAGE plpgsql;
CREATE OR REPLACE FUNCTION pgmq.send(p_queue text, p_msg jsonb) RETURNS bigint
AS $shim$ SELECT 1 $shim$ LANGUAGE sql;
CREATE OR REPLACE FUNCTION emit_domain_event() RETURNS TRIGGER
AS $shim$ BEGIN RETURN COALESCE(NEW, OLD); END $shim$ LANGUAGE plpgsql;
";

/// Resolve the migration dir to apply: the review fixture when the target has
/// pgmq, otherwise a staged copy with `0003_pgmq_setup.sql` replaced by the
/// shim above.
async fn resolve_migrations_dir(target: &PgTarget) -> (PathBuf, Option<tempfile::TempDir>) {
    let has_pgmq = psql_query(
        target,
        "SELECT count(*) FROM pg_available_extensions WHERE name = 'pgmq';",
    )
    .await
    .map(|v| v == "1")
    .unwrap_or(false);
    if has_pgmq {
        return (migrations_dir(), None);
    }
    let staged = tempfile::tempdir().expect("stage migrations tempdir");
    let dst = staged.path().join("migrations");
    std::fs::create_dir_all(&dst).expect("create staged migrations dir");
    for entry in std::fs::read_dir(migrations_dir()).expect("read review migrations") {
        let entry = entry.expect("read migration entry");
        let name = entry.file_name();
        let dst_path = dst.join(&name);
        if name.to_string_lossy() == "0003_pgmq_setup.sql" {
            std::fs::write(&dst_path, PGMQ_SHIM).expect("write pgmq shim");
        } else {
            std::fs::copy(entry.path(), &dst_path).expect("copy migration file");
        }
    }
    (dst, Some(staged))
}

fn skip_if_no_psql() -> bool {
    if codegraph_ops::env::ensure_psql().is_err() {
        eprintln!("skipping: psql not found");
        true
    } else {
        false
    }
}

/// Unique scratch database name.
fn scratch_db_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("authz_itest_{:x}", nanos)
}

/// Provision a fresh database with the review fixture's migrations applied,
/// fixture rows inserted, and `app_user`'s password pinned to the migration
/// default (the role itself is created by migration 0002).
struct ScratchDb {
    admin: PgTarget,
    db: String,
}

impl ScratchDb {
    async fn create(admin: PgTarget) -> Self {
        let db = scratch_db_name();
        psql_exec(&admin, &format!("CREATE DATABASE {db};"))
            .await
            .expect("create scratch database");
        Self { admin, db }
    }

    async fn drop_best_effort(&self) {
        let _ = psql_exec(
            &self.admin,
            &format!("DROP DATABASE IF EXISTS {} WITH (FORCE);", self.db),
        )
        .await;
    }
}

/// Apply the review fixture migrations, pin app_user's password, insert
/// fixture rows (2 in org A, 1 in org B), and provision the API keys used by
/// the contract cases. Returns (scratch db, key pairs) as (id, raw key)
/// tuples: org-A full / write-only / read-only / org-B full / org-A creator.
#[allow(clippy::type_complexity)]
async fn setup(
    admin: &PgTarget,
) -> (
    ScratchDb,
    (String, String),
    (String, String),
    (String, String),
    (String, String),
    (String, String),
) {
    let scratch = ScratchDb::create(admin.clone()).await;
    let target = PgTarget {
        db: scratch.db.clone(),
        role: "authz_itest".into(),
        ..admin.clone()
    };

    let (migration_dir, _staged) = resolve_migrations_dir(&target).await;
    run_api_migrations(&migration_dir, &target)
        .await
        .expect("review fixture migrations must apply cleanly");

    // The app_user role may pre-date this run (cluster-wide); pin its password
    // to the migration default so the app_user-pool probes can connect.
    psql_exec(&target, "ALTER ROLE app_user PASSWORD 'app_user_pass';")
        .await
        .expect("pin app_user password");

    // Fixture rows in common.code: two org A rows, one org B row.
    psql_exec(
        &target,
        &format!(
            "INSERT INTO common.code (id, platform_organization_id) VALUES \
             ('aaaaaaaa-0000-4000-8000-000000000001', '{ORG_A}'), \
             ('aaaaaaaa-0000-4000-8000-000000000002', '{ORG_A}'), \
             ('bbbbbbbb-0000-4000-8000-000000000001', '{ORG_B}');"
        ),
    )
    .await
    .expect("insert fixture rows");

    // API keys (legacy object-scope model — the vocabulary the RLS scope
    // policies enforce).
    let key_full_a = create_api_key(
        &target,
        ORG_A,
        "full",
        r#"[{"entity_type": "*", "entity_id": "*", "action": "*"}]"#,
    )
    .await;
    let key_write_only_a = create_api_key(
        &target,
        ORG_A,
        "write-only",
        r#"[{"entity_type": "code", "entity_id": "*", "action": "write"}]"#,
    )
    .await;
    let key_read_only_a = create_api_key(
        &target,
        ORG_A,
        "read-only",
        r#"[{"entity_type": "code", "entity_id": "*", "action": "read"}]"#,
    )
    .await;
    let key_full_b = create_api_key(
        &target,
        ORG_B,
        "full-b",
        r#"[{"entity_type": "*", "entity_id": "*", "action": "*"}]"#,
    )
    .await;
    // Creator key: create + read (POST responses read the row back via
    // RETURNING, so create without read cannot return the resource).
    let key_creator_a = create_api_key(
        &target,
        ORG_A,
        "creator",
        r#"[{"entity_type": "code", "entity_id": "*", "action": "read"},
            {"entity_type": "code", "entity_id": "*", "action": "create"}]"#,
    )
    .await;

    (
        scratch,
        key_full_a,
        key_write_only_a,
        key_read_only_a,
        key_full_b,
        key_creator_a,
    )
}

/// Create an API key via the generated SECURITY DEFINER function; returns
/// (resolved id, raw `sk_...` key). The id rides the request context as
/// `app.current_api_key_id` — the RLS scope policies read it instead of
/// re-verifying the raw key per row.
async fn create_api_key(
    target: &PgTarget,
    org: &str,
    name: &str,
    scopes: &str,
) -> (String, String) {
    let sql = format!("SELECT public.create_api_key('{org}', '{name}', '{scopes}'::jsonb)::text;");
    let out = psql_query(target, &sql)
        .await
        .expect("create_api_key must succeed");
    let json: serde_json::Value =
        serde_json::from_str(&out).expect("create_api_key returns JSONB text");
    let id = json["id"].as_str().expect("id field").to_string();
    let key = json["key"].as_str().expect("key field").to_string();
    (id, key)
}

/// Session identity for [`probe`].
enum Mode {
    /// Legacy data path: superuser connection + `SET LOCAL ROLE app_user`.
    LegacyAppUser,
    /// #169 target: direct `app_user` connection (no role flip).
    AppUserPool,
    /// Supabase-style role for API-key policies (`TO api_key`).
    ApiKeyRole,
}

/// Run `probe_sql` inside one transaction as the given session identity and
/// return `"OK|<value>"` on success or `"<SQLSTATE>|<SQLERRM>"` when the
/// statement raised. The transaction always rolls back.
async fn probe(
    admin: &PgTarget,
    scratch: &ScratchDb,
    mode: &Mode,
    org: &str,
    key: &(String, String),
    user: &str,
    probe_sql: &str,
) -> String {
    probe_session(
        admin, scratch, mode, org, key, user, "member", "", probe_sql,
    )
    .await
}

/// [`probe`] with the session's `app.role` and any extra session GUCs
/// (`app.session_kind`, issue #635) spelled by the caller — the request
/// bundle's shape for an API-key (`role = 'api_key'`) or JWT session.
#[allow(clippy::too_many_arguments)]
async fn probe_session(
    admin: &PgTarget,
    scratch: &ScratchDb,
    mode: &Mode,
    org: &str,
    key: &(String, String),
    user: &str,
    role: &str,
    session_kind: &str,
    probe_sql: &str,
) -> String {
    let mut target = PgTarget {
        db: scratch.db.clone(),
        role: "probe".into(),
        ..admin.clone()
    };
    let set_role = match mode {
        Mode::LegacyAppUser => Some("SET LOCAL ROLE app_user;"),
        Mode::ApiKeyRole => Some("SET LOCAL ROLE api_key;"),
        Mode::AppUserPool => {
            target.user = "app_user".into();
            target.password = "app_user_pass".into();
            None
        }
    };

    let sql = format!(
        "BEGIN;\n{}\nDO $probe_wrapper$\nDECLARE v text;\nBEGIN\n\
           PERFORM set_config('app.organization_id', '{}', true);\n\
           PERFORM set_config('app.current_api_key', '{}', true);\n\
           PERFORM set_config('app.current_api_key_id', '{}', true);\n\
           PERFORM set_config('app.user_id', '{}', true);\n\
           PERFORM set_config('app.role', '{}', true);\n\
           PERFORM set_config('app.session_kind', '{}', true);\n\
           CREATE TEMP TABLE IF NOT EXISTS probe_result(state text, detail text);\n\
           DELETE FROM probe_result;\n\
           BEGIN\n\
             EXECUTE $probe${}$probe$ INTO v;\n\
             INSERT INTO probe_result VALUES ('OK', coalesce(v, ''));\n\
           EXCEPTION WHEN OTHERS THEN\n\
             INSERT INTO probe_result VALUES (SQLSTATE, left(SQLERRM, 200));\n\
           END;\n\
         END\n$probe_wrapper$;\n\
         SELECT state || '|' || detail FROM probe_result;\n\
         ROLLBACK;",
        set_role.unwrap_or(""),
        org,
        key.1.replace('\'', "''"),
        key.0.replace('\'', "''"),
        user,
        role.replace('\'', "''"),
        session_kind.replace('\'', "''"),
        probe_sql,
    );
    psql_query(&target, &sql)
        .await
        .map(|out| {
            // psql prints a command tag (BEGIN / SET / DO / ROLLBACK) for each
            // statement in the -c payload even in tuples-only mode; the probe
            // verdict is the single remaining line.
            out.lines()
                .filter(|l| {
                    !matches!(
                        l.trim(),
                        "BEGIN"
                            | "SET"
                            | "DO"
                            | "ROLLBACK"
                            | ""
                            | "SET LOCAL ROLE app_user"
                            | "SET LOCAL ROLE api_key"
                    )
                })
                .rev()
                .find(|l| !l.trim().is_empty() && l.contains('|'))
                .unwrap_or("")
                .to_string()
        })
        .expect("probe psql run")
}

/// Assert the probe raised with the given SQLSTATE and an error message
/// carrying `code`.
fn assert_raised(result: &str, sqlstate: &str, code: &str, context: &str) {
    let (state, detail) = result.split_once('|').unwrap_or((result, ""));
    assert_eq!(
        state, sqlstate,
        "{context}: expected SQLSTATE {sqlstate}, got {result:?}"
    );
    assert!(
        detail.contains(code),
        "{context}: expected error message to contain {code:?}, got {result:?}"
    );
}

/// Assert the probe succeeded with the given scalar value.
fn assert_ok(result: &str, value: &str, context: &str) {
    assert_eq!(
        result,
        format!("OK|{value}"),
        "{context}: expected OK|{value}, got {result:?}"
    );
}

// ─── Characterization: cross-tenant isolation is a silent RLS filter ┈──────
//
// These pin today's behavior and must stay green through the whole #169
// refactor: cross-tenant reads filter to 0 rows (HTTP 404 / empty list), and
// cross-tenant writes are rejected by the org-isolation policy (42501 → 403).

async fn org_isolation_filters_cross_tenant_reads(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, key_full_a, _, _, key_full_b, _key_creator_a) = setup(&admin).await;
    let result = probe(
        &admin,
        &scratch,
        &Mode::LegacyAppUser,
        ORG_A,
        &key_full_a,
        USER_A,
        "SELECT count(*) FROM common.code WHERE platform_organization_id = '22222222-2222-4222-8222-222222222222'",
    )
    .await;
    assert_ok(&result, "0", "cross-tenant list under org A session");

    // by-id of another org's row is also a silent 0-row filter (404 semantics).
    let result = probe(
        &admin,
        &scratch,
        &Mode::LegacyAppUser,
        ORG_A,
        &key_full_a,
        USER_A,
        "SELECT count(*) FROM common.code WHERE id = 'bbbbbbbb-0000-4000-8000-000000000001'",
    )
    .await;
    assert_ok(&result, "0", "cross-tenant by-id under org A session");

    // The org B key still sees exactly its own row.
    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_B,
        &key_full_b,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_ok(&result, "1", "org B sees only its own rows (app_user pool)");

    scratch.drop_best_effort().await;
}

async fn org_isolation_blocks_cross_tenant_writes(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, key_full_a, _, _, _, _) = setup(&admin).await;
    // In-scope key attempting to insert a row pointing at another org.
    let result = probe(
        &admin,
        &scratch,
        &Mode::LegacyAppUser,
        ORG_A,
        &key_full_a,
        USER_A,
        "INSERT INTO common.code (id, platform_organization_id) \
         VALUES ('aaaaaaaa-9999-4000-8000-000000000001', \
         '22222222-2222-4222-8222-222222222222') RETURNING id",
    )
    .await;
    assert_raised(
        &result,
        "42501",
        "",
        "cross-tenant insert under org A session",
    );

    scratch.drop_best_effort().await;
}

// ─── Target semantics: scope + role enforcement raises P0403 in-DB ┈────────
//
// RED until #169 Phase 4/5: today these operations silently succeed
// (app_user has no scope policies) or silently filter (api_key role). The
// target raises the custom INSUFFICIENT_SCOPE error, which the generated
// error mapper turns into HTTP 403 — preserving the middleware behavior.

async fn out_of_scope_read_raises_insufficient_scope(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, _, key_write_only_a, _, _, _) = setup(&admin).await;

    // Write-only key reading its own org's rows: must raise, not leak.
    let result = probe(
        &admin,
        &scratch,
        &Mode::LegacyAppUser,
        ORG_A,
        &key_write_only_a,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_raised(
        &result,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "out-of-scope read (legacy)",
    );

    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &key_write_only_a,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_raised(
        &result,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "out-of-scope read (app_user pool)",
    );

    // The Supabase api_key role path must raise too (today it silently
    // filters to 0 rows).
    let result = probe(
        &admin,
        &scratch,
        &Mode::ApiKeyRole,
        ORG_A,
        &key_write_only_a,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_raised(
        &result,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "out-of-scope read (api_key role)",
    );

    scratch.drop_best_effort().await;
}

async fn out_of_scope_write_raises_insufficient_scope(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, _, _, key_read_only_a, _, _) = setup(&admin).await;

    // Read-only key inserting into its own org: must raise (today it
    // silently succeeds under app_user).
    let result = probe(
        &admin,
        &scratch,
        &Mode::LegacyAppUser,
        ORG_A,
        &key_read_only_a,
        USER_A,
        "INSERT INTO common.code (id, platform_organization_id) \
         VALUES ('aaaaaaaa-9999-4000-8000-000000000002', \
         '11111111-1111-4111-8111-111111111111') RETURNING id",
    )
    .await;
    assert_raised(
        &result,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "out-of-scope insert (legacy)",
    );

    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &key_read_only_a,
        USER_A,
        "INSERT INTO common.code (id, platform_organization_id) \
         VALUES ('aaaaaaaa-9999-4000-8000-000000000003', \
         '11111111-1111-4111-8111-111111111111') RETURNING id",
    )
    .await;
    assert_raised(
        &result,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "out-of-scope insert (app_user pool)",
    );

    scratch.drop_best_effort().await;
}

async fn role_denial_raises_forbidden(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, key_full_a, _, _, _, _) = setup(&admin).await;

    // A candidate row in org A to delete (candidate has permissions.scope
    // configured in the fixture, so it carries role_enforced_* policies).
    psql_exec(
        &PgTarget {
            db: scratch.db.clone(),
            role: "fixture".into(),
            ..admin.clone()
        },
        &format!(
            "INSERT INTO recruiting.candidate (id, platform_organization_id, candidate_id, family_name, given_name) \
             VALUES ('cccccccc-0000-4000-8000-000000000001', '{ORG_A}', 'C-001', 'NZ', 'Test');"
        ),
    )
    .await
    .expect("insert candidate fixture row");

    // JWT identity with a member-role claim deleting the row: the DB must
    // raise (before #169 roles were app-level only and the delete succeeded).
    // `app.role` is the session var the role_enforced_* policies read.
    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &key_full_a,
        USER_A,
        "DELETE FROM recruiting.candidate WHERE id = 'cccccccc-0000-4000-8000-000000000001' RETURNING id",
    )
    .await;
    assert_raised(
        &result,
        "P0403",
        "ROLE_FORBIDDEN",
        "member delete denied in-DB",
    );

    scratch.drop_best_effort().await;
}

/// Issue #635: the DB role gate's API-key pass-through per
/// `api_key_mode`. Bypass (the committed review fixture's band) passes on
/// the `'api_key'` role literal; agent mode (the fixture function rendered
/// from `db/rbac_roles.tera`, held byte-equal by the codegraph-generate
/// `rbac_role_gate_keys_on_session_kind_in_agent_mode` KAT) passes on
/// `app.session_kind = 'agent'` ONLY — the role literal alone no longer
/// passes, and a human member is still denied.
async fn role_gate_follows_the_api_key_mode(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, key_full_a, _, _, _, _) = setup(&admin).await;
    let fixture_owner = PgTarget {
        db: scratch.db.clone(),
        role: "fixture".into(),
        ..admin.clone()
    };
    psql_exec(
        &fixture_owner,
        &format!(
            "INSERT INTO recruiting.candidate (id, platform_organization_id, candidate_id, family_name, given_name) \
             VALUES ('cccccccc-0000-4000-8000-000000000002', '{ORG_A}', 'C-002', 'NZ', 'Kind');"
        ),
    )
    .await
    .expect("insert candidate fixture row");
    let delete = "DELETE FROM recruiting.candidate \
                  WHERE id = 'cccccccc-0000-4000-8000-000000000002' RETURNING id";
    let run = |role: &'static str, kind: &'static str| {
        let admin = admin.clone();
        let scratch = &scratch;
        let key = key_full_a.clone();
        async move {
            probe_session(
                &admin,
                scratch,
                &Mode::AppUserPool,
                ORG_A,
                &key,
                USER_A,
                role,
                kind,
                delete,
            )
            .await
        }
    };

    // bypass (the review band): the role literal passes.
    assert_ok(
        &run("api_key", "").await,
        "cccccccc-0000-4000-8000-000000000002",
        "bypass: api-key session passes the role gate",
    );

    // agent: install the template-rendered gate.
    psql_exec(
        &fixture_owner,
        include_str!("fixtures/role_at_least_agent.sql"),
    )
    .await
    .expect("install the agent-mode role gate");
    assert_ok(
        &run("api_key", "agent").await,
        "cccccccc-0000-4000-8000-000000000002",
        "agent: app.session_kind = 'agent' passes the role gate",
    );
    assert_raised(
        &run("api_key", "").await,
        "P0403",
        "ROLE_FORBIDDEN",
        "agent: the 'api_key' role literal alone no longer passes",
    );
    assert_raised(
        &run("member", "human").await,
        "P0403",
        "ROLE_FORBIDDEN",
        "agent: a human member is still denied the delete",
    );

    scratch.drop_best_effort().await;
}

/// Issue #857: the key-kind migration (`0012_api_key_kinds.sql`, the
/// delegated render, held byte-equal to `db/api_key_kinds_migration.tera` by
/// the codegraph-generate `api_key_kinds_migration_mints_per_mode_and_matches_the_live_fixture`
/// KAT). It applies twice (idempotent); the 4-argument minter stamps the
/// minting user and mints `human` under `delegated`; an explicit kind is
/// honoured and an unknown one refused; and `verify_api_key_context`
/// resolves the creator's CURRENT org role in one call — as `app_user`.
async fn api_key_kinds_stamp_the_creator(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, _, _, _, _, _) = setup(&admin).await;
    let owner = PgTarget {
        db: scratch.db.clone(),
        role: "fixture".into(),
        ..admin.clone()
    };
    let migration = include_str!("fixtures/api_key_kinds_delegated.sql");
    for pass in ["first", "second"] {
        psql_exec(&owner, migration)
            .await
            .unwrap_or_else(|e| panic!("{pass} apply of the key-kind migration: {e}"));
    }

    // The creator is an org-A owner. A plain Postgres target has no basejump
    // band (it needs Supabase's auth schema), so a minimal stand-in carries the
    // one table and the one lookup the key-kind verification reads — the same
    // definition 0002 ships (`db/api_key_migration.tera`). On the Supabase
    // image the real ones exist and the stand-in is skipped.
    psql_exec(
        &owner,
        "DO $shim$ BEGIN \
           IF to_regclass('basejump.account_user') IS NULL THEN \
             CREATE SCHEMA IF NOT EXISTS basejump; \
             CREATE TABLE basejump.account_user ( \
               user_id uuid NOT NULL, account_id uuid NOT NULL, account_role text NOT NULL, \
               PRIMARY KEY (user_id, account_id)); \
             CREATE OR REPLACE FUNCTION public.get_current_user_role(p_account_id uuid, p_user_id uuid) \
               RETURNS text LANGUAGE sql STABLE SECURITY DEFINER AS \
               'SELECT au.account_role::text FROM basejump.account_user au \
                 WHERE au.account_id = p_account_id AND au.user_id = p_user_id LIMIT 1'; \
           END IF; \
         END $shim$;",
    )
    .await
    .expect("basejump stand-in");
    // FK triggers off: no auth.users / accounts fixture rows.
    psql_exec(
        &owner,
        &format!(
            "SET session_replication_role = replica; \
             INSERT INTO basejump.account_user (user_id, account_id, account_role) \
             VALUES ('{USER_A}', '{ORG_A}', 'owner');"
        ),
    )
    .await
    .expect("seed the creator's membership");

    let mint = |sql: String| {
        let owner = owner.clone();
        async move {
            let out = psql_query(&owner, &sql).await.expect("mint");
            let line = out
                .lines()
                .rev()
                .find(|l| l.trim_start().starts_with('{'))
                .unwrap_or("")
                .to_string();
            serde_json::from_str::<serde_json::Value>(&line)
                .unwrap_or_else(|e| panic!("mint returns JSONB ({e}): {out}"))
        }
    };
    let delegated = mint(format!(
        "BEGIN; SET LOCAL app.user_id = '{USER_A}'; \
         SELECT public.create_api_key('{ORG_A}', 'delegated', '[]'::jsonb)::text; COMMIT;"
    ))
    .await;
    assert_eq!(delegated["session_kind"], "human", "{delegated}");
    assert_eq!(delegated["created_by"], USER_A, "{delegated}");

    let anonymous = mint(format!(
        "SELECT public.create_api_key('{ORG_A}', 'anonymous', '[]'::jsonb)::text;"
    ))
    .await;
    assert!(
        anonymous["created_by"].is_null(),
        "a key minted with no user records no creator: {anonymous}"
    );

    let agent = mint(format!(
        "SELECT public.create_api_key_with_kind('{ORG_A}', 'agent', '[]'::jsonb, NULL, 'agent')::text;"
    ))
    .await;
    assert_eq!(agent["session_kind"], "agent", "{agent}");
    let refused = psql_query(
        &owner,
        &format!(
            "SELECT public.create_api_key_with_kind('{ORG_A}', 'x', '[]'::jsonb, NULL, 'robot');"
        ),
    )
    .await;
    assert!(refused.is_err(), "an unknown session kind must be refused");

    // Verification resolves kind + creator + creator role, as app_user.
    let app_user = PgTarget {
        db: scratch.db.clone(),
        role: "probe".into(),
        user: "app_user".into(),
        password: "app_user_pass".into(),
        ..admin.clone()
    };
    let verify = |key: String| {
        let app_user = app_user.clone();
        async move {
            let out = psql_query(
                &app_user,
                &format!(
                    "SELECT public.verify_api_key_context('{}')::text;",
                    key.replace('\'', "''")
                ),
            )
            .await
            .expect("verify_api_key_context as app_user");
            serde_json::from_str::<serde_json::Value>(out.trim()).expect("JSONB")
        }
    };
    let ctx = verify(delegated["key"].as_str().unwrap().to_string()).await;
    assert_eq!(ctx["valid"], true, "{ctx}");
    assert_eq!(ctx["session_kind"], "human", "{ctx}");
    assert_eq!(ctx["created_by"], USER_A, "{ctx}");
    assert_eq!(ctx["creator_role"], "owner", "{ctx}");
    let ctx = verify(anonymous["key"].as_str().unwrap().to_string()).await;
    assert!(
        ctx["created_by"].is_null() && ctx["creator_role"].is_null(),
        "no creator ⇒ no role (the middleware answers 401): {ctx}"
    );
    let ctx = verify("sk_not_a_key".to_string()).await;
    assert_eq!(ctx["valid"], false, "an unknown key stays invalid: {ctx}");

    scratch.drop_best_effort().await;
}

/// Issue #993: the API-key admin functions behind `/api/{v}/api-keys` —
/// listing is organization-scoped and never carries the hash; a key may mint
/// only within its own scopes (`write` covers `create`); a JWT session mints
/// freely; revoking is organization-scoped and the revoked key stops
/// verifying; and only `app_user` may execute them.
async fn api_key_admin_functions(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, full_a, write_only_a, read_only_a, full_b, _) = setup(&admin).await;
    let owner = PgTarget {
        db: scratch.db.clone(),
        role: "fixture".into(),
        ..admin.clone()
    };
    let migration = include_str!("fixtures/api_key_admin.sql");
    for pass in ["first", "second"] {
        psql_exec(&owner, migration)
            .await
            .unwrap_or_else(|e| panic!("{pass} apply of the API-key admin migration: {e}"));
    }
    let as_key = |org: &'static str, key: &(String, String), sql: String| {
        let (admin, scratch, key) = (admin.clone(), &scratch, key.clone());
        async move {
            probe_session(
                &admin,
                scratch,
                &Mode::AppUserPool,
                org,
                &key,
                "",
                "api_key",
                "",
                &sql,
            )
            .await
        }
    };

    let listed = as_key(
        ORG_A,
        &full_a,
        "SELECT count(*)::text FROM public.list_api_keys()".into(),
    )
    .await;
    assert_ok(&listed, "4", "org A lists its own four keys");
    let listed = as_key(
        ORG_B,
        &full_b,
        "SELECT count(*)::text FROM public.list_api_keys()".into(),
    )
    .await;
    assert_ok(&listed, "1", "org B lists only its own key");
    let hash = as_key(
        ORG_A,
        &full_a,
        "SELECT bool_or(to_jsonb(k) ? 'key_hash')::text FROM public.list_api_keys() k".into(),
    )
    .await;
    assert_ok(&hash, "false", "a listed key never carries its hash");

    let mint = |scopes: &str| {
        format!("SELECT (public.mint_api_key('minted', '{scopes}'::jsonb) ? 'key')::text")
    };
    let read_code = r#"[{"entity_type": "code", "entity_id": "*", "action": "read"}]"#;
    let create_code = r#"[{"entity_type": "code", "entity_id": "*", "action": "create"}]"#;
    assert_ok(
        &as_key(ORG_A, &read_only_a, mint(read_code)).await,
        "true",
        "a key mints within its own scopes",
    );
    assert_raised(
        &as_key(ORG_A, &read_only_a, mint(r#"["*"]"#)).await,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "a read-only key may not mint a wildcard key",
    );
    assert_raised(
        &as_key(ORG_A, &read_only_a, mint(create_code)).await,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "a read-only key may not mint a create key",
    );
    assert_ok(
        &as_key(ORG_A, &write_only_a, mint(create_code)).await,
        "true",
        "`write` covers `create`",
    );
    // An expiring key may not mint a key that outlives it.
    let expiring: serde_json::Value = serde_json::from_str(
        psql_query(
            &owner,
            &format!(
                "SELECT public.create_api_key('{ORG_A}', 'expiring', '[\"*\"]'::jsonb, \
                 now() + interval '1 hour')::text;"
            ),
        )
        .await
        .expect("mint an expiring key")
        .trim(),
    )
    .expect("create_api_key returns JSONB");
    let expiring = (
        expiring["id"].as_str().expect("id").to_string(),
        expiring["key"].as_str().expect("key").to_string(),
    );
    assert_raised(
        &as_key(ORG_A, &expiring, mint(read_code)).await,
        "P0403",
        "INSUFFICIENT_SCOPE",
        "a never-expiring key outlives its expiring parent",
    );
    assert_ok(
        &as_key(
            ORG_A,
            &expiring,
            format!(
                "SELECT (public.mint_api_key('m', '{read_code}'::jsonb, \
                 now() + interval '1 minute') ? 'key')::text"
            ),
        )
        .await,
        "true",
        "a key expiring before its parent may be minted",
    );

    // A JWT session (no key in the bundle) mints any scopes.
    let jwt = probe_session(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &(String::new(), String::new()),
        USER_A,
        "owner",
        "",
        &mint(r#"["*"]"#),
    )
    .await;
    assert_ok(&jwt, "true", "a JWT session mints a wildcard key");

    // Revoking is organization-scoped.
    let revoke = |id: &str| format!("SELECT public.revoke_api_key('{id}')::text");
    assert_ok(
        &as_key(ORG_B, &full_b, revoke(&read_only_a.0)).await,
        "false",
        "org B cannot revoke an org-A key",
    );
    // A committed revoke: the key stops verifying.
    let app_user = PgTarget {
        db: scratch.db.clone(),
        role: "probe".into(),
        user: "app_user".into(),
        password: "app_user_pass".into(),
        ..admin.clone()
    };
    let revoked = psql_query(
        &app_user,
        &format!(
            "BEGIN; SELECT set_config('app.organization_id', '{ORG_A}', true); \
             SELECT public.revoke_api_key('{}')::text; COMMIT;",
            read_only_a.0
        ),
    )
    .await
    .expect("revoke as app_user");
    assert!(revoked.lines().any(|l| l.trim() == "true"), "{revoked}");
    let verified = psql_query(
        &app_user,
        &format!(
            "SELECT (public.verify_api_key('{}')->>'valid');",
            read_only_a.1.replace('\'', "''")
        ),
    )
    .await
    .expect("verify as app_user");
    assert_eq!(verified.trim(), "false", "a revoked key no longer verifies");

    // Only app_user executes them.
    for function in [
        "public.list_api_keys()",
        "public.revoke_api_key(uuid)",
        "public.mint_api_key(text,jsonb,timestamptz)",
    ] {
        let grants = psql_query(
            &owner,
            &format!(
                "SELECT has_function_privilege('app_user', '{function}', 'EXECUTE') \
                 || ',' || coalesce((SELECT bool_or(has_function_privilege(rolname, '{function}', 'EXECUTE')) \
                 FROM pg_roles WHERE rolname IN ('anon', 'authenticated', 'api_key')), false);"
            ),
        )
        .await
        .expect("privilege probe");
        assert_eq!(grants.trim(), "true,false", "{function} execute privileges");
    }

    scratch.drop_best_effort().await;
}

// ─── Positive paths: in-scope access keeps working ┈────────────────────────

/// BaseJump on a plain Postgres target (the Supabase image installs the
/// real one): only the columns the auth readers touch. Skipped when the
/// band already left the tables.
const BASEJUMP_STAND_IN: &str = r"
DO $outer$ BEGIN
  IF to_regclass('basejump.account_user') IS NULL THEN
    CREATE SCHEMA IF NOT EXISTS auth;
    CREATE TABLE IF NOT EXISTS auth.users (id uuid PRIMARY KEY, email text);
    CREATE SCHEMA IF NOT EXISTS basejump;
    IF to_regtype('basejump.account_role') IS NULL THEN
      CREATE TYPE basejump.account_role AS ENUM ('owner', 'member');
    END IF;
    CREATE TABLE basejump.accounts (
      id uuid PRIMARY KEY,
      name text,
      slug text,
      personal_account boolean NOT NULL DEFAULT false,
      primary_owner_user_id uuid,
      created_at timestamptz NOT NULL DEFAULT now()
    );
    CREATE TABLE basejump.account_user (
      account_id uuid NOT NULL REFERENCES basejump.accounts (id),
      user_id uuid NOT NULL REFERENCES auth.users (id),
      account_role basejump.account_role NOT NULL,
      PRIMARY KEY (account_id, user_id)
    );
  END IF;
END $outer$;
";

/// Issue #1092: one login, several team organizations. Charles owns the
/// OLDER bakery and is a `member` of the newer diner; Dana belongs to two
/// orgs created in ONE statement (equal `created_at`).
async fn active_organization_resolution(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, ..) = setup(&admin).await;
    let owner = PgTarget {
        db: scratch.db.clone(),
        role: "fixture".into(),
        ..admin.clone()
    };
    const CHARLES: &str = "c0000000-0000-4000-8000-000000000001";
    const DANA: &str = "d0000000-0000-4000-8000-000000000001";
    const BAKERY: &str = "b0000000-0000-4000-8000-0000000000b1";
    const DINER: &str = "10000000-0000-4000-8000-0000000000d1";
    const TIE_LOW: &str = "20000000-0000-4000-8000-000000000001";
    const TIE_HIGH: &str = "30000000-0000-4000-8000-000000000001";
    const STRANGER_ORG: &str = "40000000-0000-4000-8000-000000000001";

    psql_exec(&owner, BASEJUMP_STAND_IN)
        .await
        .expect("BaseJump stand-in");
    // 0002 creates its BaseJump readers; re-apply it over the stand-in
    // (statement by statement: a plain target lacks the Supabase roles some
    // of its grants name), then the #1092 migration twice (it is re-applied
    // on every harness run).
    codegraph_ops::db::psql_exec_file(
        &owner,
        &migrations_dir().join("0002_api_key_management.sql"),
    )
    .await
    .expect("re-apply 0002");
    let migration = include_str!("fixtures/active_org.sql");
    for pass in ["first", "second"] {
        psql_exec(&owner, migration)
            .await
            .unwrap_or_else(|e| panic!("{pass} apply of the active-org migration: {e}"));
    }
    // 0002 is re-applied on every harness run, after 0016: its grant names
    // `resolve_jwt_context` with no argument list, which must stay
    // unambiguous (an overload in 0016 broke this; issue #1092).
    psql_exec(
        &owner,
        "GRANT EXECUTE ON FUNCTION public.resolve_jwt_context TO app_user; \
         GRANT EXECUTE ON FUNCTION public.resolve_user_org TO app_user;",
    )
    .await
    .expect("0002's argument-less grants stay unambiguous after 0016");

    // Users (the real BaseJump gives each a personal account by trigger; the
    // stand-in gets one by hand), then the team accounts. The bakery is
    // created first, so it is the older one.
    let seed = [
        format!(
            "INSERT INTO auth.users (id, email) VALUES ('{CHARLES}', 'charles@example.test'), \
             ('{DANA}', 'dana@example.test') ON CONFLICT (id) DO NOTHING;"
        ),
        format!(
            "INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
             SELECT gen_random_uuid(), 'charles', NULL, true, '{CHARLES}' \
             WHERE NOT EXISTS (SELECT 1 FROM basejump.accounts \
               WHERE personal_account AND primary_owner_user_id = '{CHARLES}');"
        ),
        format!(
            "INSERT INTO basejump.account_user (account_id, user_id, account_role) \
             SELECT id, '{CHARLES}', 'owner' FROM basejump.accounts \
             WHERE personal_account AND primary_owner_user_id = '{CHARLES}' \
             ON CONFLICT DO NOTHING;"
        ),
        format!(
            "INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
             VALUES ('{BAKERY}', 'Billy''s Bakery', 'bakery-1092', false, '{CHARLES}');"
        ),
        "SELECT pg_sleep(0.01);".to_string(),
        format!(
            "INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
             VALUES ('{DINER}', 'Kevin''s Diner', 'diner-1092', false, '{DANA}'), \
                    ('{TIE_HIGH}', 'Tie high', 'tie-high-1092', false, '{DANA}'), \
                    ('{TIE_LOW}', 'Tie low', 'tie-low-1092', false, '{DANA}');"
        ),
        format!(
            "INSERT INTO basejump.account_user (account_id, user_id, account_role) VALUES \
             ('{BAKERY}', '{CHARLES}', 'owner'), ('{DINER}', '{CHARLES}', 'member'), \
             ('{TIE_HIGH}', '{DANA}', 'owner'), ('{TIE_LOW}', '{DANA}', 'owner') \
             ON CONFLICT DO NOTHING;"
        ),
    ];
    for sql in &seed {
        psql_exec(&owner, sql)
            .await
            .unwrap_or_else(|e| panic!("seed `{sql}`: {e}"));
    }

    // Every probe runs as the app's own role, as the middleware does.
    let resolve = |user: &str, org: Option<&str>| {
        let org = org.map_or("NULL".to_string(), |org| format!("'{org}'::uuid"));
        format!(
            "SET ROLE app_user; SELECT public.resolve_jwt_context_for_org('{user}'::uuid, {org})::text"
        )
    };
    let query = |sql: String| {
        let owner = owner.clone();
        async move {
            let out = psql_query(&owner, &sql)
                .await
                .unwrap_or_else(|e| panic!("`{sql}`: {e}"));
            let value: serde_json::Value = serde_json::from_str(out.lines().last().unwrap_or(""))
                .unwrap_or_else(|e| panic!("`{sql}` answered non-JSON ({e}): {out}"));
            value
        }
    };

    // No header: the OLDEST team org, whatever the role. The pre-#1092 rule
    // preferred a `member` role and would have picked the diner.
    let default = query(resolve(CHARLES, None)).await;
    assert_eq!(default["organization_id"], BAKERY, "{default}");
    assert_eq!(default["role"], "owner", "{default}");

    // Equal `created_at`: the account id decides, every time.
    let tie = query(resolve(DANA, None)).await;
    assert_eq!(tie["organization_id"], TIE_LOW, "{tie}");

    // A named org the user belongs to: that org, the role IN it.
    let diner = query(resolve(CHARLES, Some(DINER))).await;
    assert_eq!(diner["organization_id"], DINER, "{diner}");
    assert_eq!(diner["role"], "member", "{diner}");
    let bakery = query(resolve(CHARLES, Some(BAKERY))).await;
    assert_eq!(bakery["role"], "owner", "{bakery}");

    // A named org the user does NOT belong to — another user's, an unknown
    // one, or the user's own PERSONAL account — grants nothing, and never
    // falls back to another org.
    let personal = psql_query(
        &owner,
        &format!(
            "SELECT id FROM basejump.accounts WHERE personal_account \
             AND primary_owner_user_id = '{CHARLES}' LIMIT 1"
        ),
    )
    .await
    .expect("personal account");
    for org in [TIE_LOW, STRANGER_ORG, personal.trim()] {
        let refused = query(resolve(CHARLES, Some(org))).await;
        assert_eq!(refused["forbidden"], true, "{org}: {refused}");
        assert!(refused.get("role").is_none(), "{org}: {refused}");
    }

    // The switcher's list: team orgs only, oldest first, with names.
    let memberships = query(format!(
        "SET ROLE app_user; SELECT set_config('app.user_id', '{CHARLES}', false); \
         SELECT public.list_user_memberships()::text"
    ))
    .await;
    let listed: Vec<(&str, &str)> = memberships
        .as_array()
        .expect("an array")
        .iter()
        .map(|m| {
            (
                m["organization_id"].as_str().unwrap_or(""),
                m["role"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(
        listed,
        vec![(BAKERY, "owner"), (DINER, "member")],
        "{memberships}"
    );
    let nobody =
        query("SET ROLE app_user; SELECT public.list_user_memberships()::text".to_string()).await;
    assert_eq!(nobody, serde_json::json!([]), "no user, no memberships");

    // Only the app's own role may call the new functions.
    let privileges = psql_query(
        &owner,
        "SELECT has_function_privilege('app_user', 'public.resolve_jwt_context_for_org(uuid, uuid)', 'EXECUTE') \
           AND has_function_privilege('app_user', 'public.list_user_memberships()', 'EXECUTE') \
           AND NOT EXISTS (SELECT 1 FROM pg_proc p, aclexplode(p.proacl) a \
             WHERE p.proname IN ('resolve_jwt_context_for_org', 'list_user_memberships') \
               AND p.pronargs IN (0, 2) AND a.grantee = 0)",
    )
    .await
    .expect("privileges");
    assert_eq!(privileges, "t", "EXECUTE must be app_user's, not PUBLIC's");

    scratch.drop_best_effort().await;
}

async fn in_scope_access_still_works(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, key_full_a, _key_write_only_a, key_read_only_a, _, key_creator_a) =
        setup(&admin).await;

    // Full-wildcard key: reads its org's rows in both pool modes.
    let result = probe(
        &admin,
        &scratch,
        &Mode::LegacyAppUser,
        ORG_A,
        &key_full_a,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_ok(&result, "2", "wildcard key read (legacy)");
    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &key_full_a,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_ok(&result, "2", "wildcard key read (app_user pool)");

    // Read-only key reads; write-only key writes.
    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &key_read_only_a,
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_ok(&result, "2", "read-only key reads its org");
    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &key_creator_a,
        USER_A,
        "INSERT INTO common.code (id, platform_organization_id) \
         VALUES ('aaaaaaaa-9999-4000-8000-000000000004', \
         '11111111-1111-4111-8111-111111111111') RETURNING id",
    )
    .await;
    assert_ok(
        &result,
        "aaaaaaaa-9999-4000-8000-000000000004",
        "creator key inserts and reads back",
    );

    // JWT identity (no API key) reads its org via org isolation.
    let result = probe(
        &admin,
        &scratch,
        &Mode::AppUserPool,
        ORG_A,
        &(String::new(), String::new()),
        USER_A,
        COUNT_ALL,
    )
    .await;
    assert_ok(&result, "2", "JWT identity reads its org");

    scratch.drop_best_effort().await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn org_isolation_filters_cross_tenant_reads_both_modes() {
    org_isolation_filters_cross_tenant_reads(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn org_isolation_blocks_cross_tenant_writes_both_modes() {
    org_isolation_blocks_cross_tenant_writes(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn out_of_scope_read_raises_insufficient_scope_both_modes() {
    out_of_scope_read_raises_insufficient_scope(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn out_of_scope_write_raises_insufficient_scope_both_modes() {
    out_of_scope_write_raises_insufficient_scope(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn role_denial_raises_forbidden_in_db() {
    role_denial_raises_forbidden(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn in_scope_access_still_works_both_modes() {
    in_scope_access_still_works(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn role_gate_follows_the_api_key_mode_in_db() {
    role_gate_follows_the_api_key_mode(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn api_key_kinds_stamp_the_creator_in_db() {
    api_key_kinds_stamp_the_creator(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn api_key_admin_functions_in_db() {
    api_key_admin_functions(admin_target()).await;
}

/// Issue #1097: `platform.resolve_session` answers exactly what the #1092
/// resolution answers for Supabase users (plus the user id), and — once the
/// directory migration replaces the BaseJump answers — maps an OIDC subject
/// to one app user and resolves it through `platform.tenant_membership`.
async fn identity_resolution(admin: PgTarget) {
    if skip_if_no_psql() {
        return;
    }
    let _guard = DB_LOCK.lock().await;
    let (scratch, ..) = setup(&admin).await;
    let owner = PgTarget {
        db: scratch.db.clone(),
        role: "fixture".into(),
        ..admin.clone()
    };
    const CHARLES: &str = "c0000000-0000-4000-8000-000000000001";
    const BAKERY: &str = "b0000000-0000-4000-8000-0000000000b1";
    const DINER: &str = "10000000-0000-4000-8000-0000000000d1";
    const STRANGER_ORG: &str = "40000000-0000-4000-8000-000000000001";
    const ISSUER: &str = "https://auth.example.test";
    const SUBJECT: &str = "404445741314998275";

    psql_exec(&owner, BASEJUMP_STAND_IN)
        .await
        .expect("BaseJump stand-in");
    codegraph_ops::db::psql_exec_file(
        &owner,
        &migrations_dir().join("0002_api_key_management.sql"),
    )
    .await
    .expect("re-apply 0002");
    psql_exec(&owner, include_str!("fixtures/active_org.sql"))
        .await
        .expect("0016");
    for pass in ["first", "second"] {
        psql_exec(&owner, include_str!("fixtures/identity.sql"))
            .await
            .unwrap_or_else(|e| panic!("{pass} apply of 0017: {e}"));
    }
    for sql in [
        format!(
            "INSERT INTO auth.users (id, email) VALUES ('{CHARLES}', 'charles@example.test') \
             ON CONFLICT (id) DO NOTHING;"
        ),
        format!(
            "INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
             VALUES ('{BAKERY}', 'Bakery', 'bakery-1097', false, '{CHARLES}');"
        ),
        "SELECT pg_sleep(0.01);".to_string(),
        format!(
            "INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
             VALUES ('{DINER}', 'Diner', 'diner-1097', false, '{CHARLES}');"
        ),
        format!(
            "INSERT INTO basejump.account_user (account_id, user_id, account_role) VALUES \
             ('{BAKERY}', '{CHARLES}', 'owner'), ('{DINER}', '{CHARLES}', 'member') \
             ON CONFLICT DO NOTHING;"
        ),
    ] {
        psql_exec(&owner, &sql)
            .await
            .unwrap_or_else(|e| panic!("seed `{sql}`: {e}"));
    }

    let query = |sql: String| {
        let owner = owner.clone();
        async move {
            let out = psql_query(&owner, &sql)
                .await
                .unwrap_or_else(|e| panic!("`{sql}`: {e}"));
            let value: serde_json::Value = serde_json::from_str(out.lines().last().unwrap_or(""))
                .unwrap_or_else(|e| panic!("`{sql}` answered non-JSON ({e}): {out}"));
            value
        }
    };
    let session = |issuer: &str, subject: &str, org: Option<&str>| {
        let org = org.map_or("NULL".to_string(), |org| format!("'{org}'::uuid"));
        format!(
            "SET ROLE app_user; SELECT platform.resolve_session('{issuer}', '{subject}', {org}, \
             '{{}}'::jsonb)::text"
        )
    };
    let legacy = |org: Option<&str>| {
        let org = org.map_or("NULL".to_string(), |org| format!("'{org}'::uuid"));
        format!(
            "SET ROLE app_user; SELECT public.resolve_jwt_context_for_org('{CHARLES}'::uuid, {org})::text"
        )
    };

    // BaseJump: the same answers as #1092, with the GoTrue UUID as user id.
    for org in [None, Some(DINER), Some(STRANGER_ORG)] {
        let new = query(session("supabase", CHARLES, org)).await;
        let old = query(legacy(org)).await;
        assert_eq!(new["user_id"], CHARLES, "{org:?}: {new}");
        assert_eq!(
            new["organization_id"], old["organization_id"],
            "{org:?}: {new} vs {old}"
        );
        assert_eq!(new["role"], old["role"], "{org:?}: {new} vs {old}");
        assert_eq!(
            new["forbidden"], old["forbidden"],
            "{org:?}: {new} vs {old}"
        );
    }
    let default = query(session("supabase", CHARLES, None)).await;
    assert_eq!(default["organization_id"], BAKERY, "{default}");
    // A GoTrue subject that is not a UUID resolves to nobody.
    let bogus = query(session("supabase", "not-a-uuid", None)).await;
    assert_eq!(bogus, serde_json::json!({ "unknown": true }), "{bogus}");
    // The identity row was recorded with the GoTrue UUID.
    let mapped = psql_query(
        &owner,
        &format!("SELECT user_id FROM platform.user_identity WHERE issuer = 'supabase' AND subject = '{CHARLES}'"),
    )
    .await
    .expect("identity row");
    assert_eq!(mapped.trim(), CHARLES);

    // Directory: 0018 replaces the BaseJump answers.
    for pass in ["first", "second"] {
        psql_exec(&owner, include_str!("fixtures/tenancy_directory.sql"))
            .await
            .unwrap_or_else(|e| panic!("{pass} apply of 0018: {e}"));
    }
    // First sight of an OIDC subject: a new app user, no membership yet.
    let first = query(session(ISSUER, SUBJECT, None)).await;
    assert_eq!(first["unknown"], true, "{first}");
    let user = first["user_id"].as_str().expect("a user id").to_string();
    let again = query(session(ISSUER, SUBJECT, None)).await;
    assert_eq!(
        again["user_id"],
        user.as_str(),
        "the same subject maps to the same user"
    );
    for sql in [
        format!("INSERT INTO platform.tenant (id, name) VALUES ('{BAKERY}', 'Bakery');"),
        "SELECT pg_sleep(0.01);".to_string(),
        format!("INSERT INTO platform.tenant (id, name) VALUES ('{DINER}', 'Diner');"),
        format!(
            "INSERT INTO platform.tenant_membership (tenant_id, user_id, role) VALUES \
             ('{DINER}', '{user}', 'member'), ('{BAKERY}', '{user}', 'manager');"
        ),
    ] {
        psql_exec(&owner, &sql)
            .await
            .unwrap_or_else(|e| panic!("seed `{sql}`: {e}"));
    }
    let default = query(session(ISSUER, SUBJECT, None)).await;
    assert_eq!(
        default["organization_id"], BAKERY,
        "oldest tenant: {default}"
    );
    assert_eq!(default["role"], "manager", "{default}");
    let diner = query(session(ISSUER, SUBJECT, Some(DINER))).await;
    assert_eq!(diner["organization_id"], DINER, "{diner}");
    assert_eq!(diner["role"], "member", "{diner}");
    let foreign = query(session(ISSUER, SUBJECT, Some(STRANGER_ORG))).await;
    assert_eq!(foreign["forbidden"], true, "{foreign}");
    // The same subject under another issuer is another person.
    let other = query(session("https://other.example.test", SUBJECT, None)).await;
    assert_ne!(other["user_id"], user.as_str(), "{other}");
    // A role outside the hierarchy is refused by the CHECK.
    let bad_role = psql_exec(
        &owner,
        &format!(
            "INSERT INTO platform.tenant_membership (tenant_id, user_id, role) \
             VALUES ('{DINER}', '{CHARLES}', 'superuser');"
        ),
    )
    .await;
    assert!(bad_role.is_err(), "an unranked role must be refused");

    let memberships = query(format!(
        "SET ROLE app_user; SELECT set_config('app.user_id', '{user}', false); \
         SELECT platform.list_memberships()::text"
    ))
    .await;
    let listed: Vec<&str> = memberships
        .as_array()
        .expect("an array")
        .iter()
        .map(|m| m["organization_id"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(listed, vec![BAKERY, DINER], "{memberships}");

    // The app role cannot read the directory or identities directly, and
    // only it may call the resolver.
    let direct = psql_query(
        &owner,
        "SET ROLE app_user; SELECT count(*) FROM platform.tenant_membership",
    )
    .await;
    let hidden = match &direct {
        Err(_) => true,
        Ok(rows) => rows.lines().last().map(str::trim) == Some("0"),
    };
    assert!(
        hidden,
        "the directory must not be readable by app_user: {direct:?}"
    );
    let privileges = psql_query(
        &owner,
        "SELECT has_function_privilege('app_user', 'platform.resolve_session(text, text, uuid, jsonb)', 'EXECUTE') \
           AND NOT EXISTS (SELECT 1 FROM pg_proc p, aclexplode(p.proacl) a \
             WHERE p.proname IN ('resolve_session', 'resolve_membership', 'list_memberships') \
               AND a.grantee = 0)",
    )
    .await
    .expect("privileges");
    assert_eq!(privileges, "t", "EXECUTE must be app_user's, not PUBLIC's");

    scratch.drop_best_effort().await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn identity_resolution_in_db() {
    identity_resolution(admin_target()).await;
}

#[tokio::test]
#[ignore = "requires a running Postgres (set DATABASE_URL or default localhost:5432)"]
async fn active_organization_resolution_in_db() {
    active_organization_resolution(admin_target()).await;
}
