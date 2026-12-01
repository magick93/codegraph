//! Issues #881 + #879 (epic #872 C9/C7) — the live DB-tier gate for case
//! versioning and the case audit table.
//!
//! Generates the case-runtime fixture's migration set with the CURRENT
//! generators (never a committed tree), applies every file BEFORE
//! `024400_case_versioning_audit.sql` to a per-run database, seeds a
//! pre-B7 `case_definition` row (the hash stored in `version`) and an
//! instance pinned to it, then applies 024400 and asserts:
//!
//! 1. 024400 applies on top of 024000–024200 and RE-applies idempotently
//!    (strictly — `run_api_migrations` only warns per file);
//! 2. `platform.case_definition` is keyed `(name, version, hash)`, and the
//!    pre-B7 row is backfilled `hash = version`;
//! 3. two definition versions of one case coexist (the repository's insert,
//!    `ON CONFLICT (name, version, hash) DO NOTHING`, as `app_user`), and a
//!    re-insert is a no-op;
//! 4. an instance keeps its `definition_version` across the migration and
//!    across the repository's compare-and-swap UPDATE;
//! 5. `platform.case_audit` tenant RLS: org B sees none of org A's rows and
//!    cannot insert a row for org A;
//! 6. the EMITTED `stuck_cases` read (extracted verbatim from the generated
//!    `src/cases/repository.rs`) returns the idle instance and not the fresh
//!    one, and a faulted dispatch makes a fresh instance stuck.
//!
//! Needs a Postgres at `DATABASE_URL` (default
//! `postgres://postgres:postgres@localhost:5432/postgres`; the gate container
//! fallback otherwise) and `psql` on PATH. Plain `postgres:16` works (the
//! GateDb prelude supplies the Supabase roles).
//!
//! ```text
//! cargo test -p codegraph --test case_versioning_runtime_tests -- --ignored --nocapture
//! ```
//!
//! Disk (the CI ops lane's ceiling, #842/#909): the gate runs the generator
//! and psql only — it compiles no app, so it owns no build cache and does not
//! call `gate_reset::reclaim_build_cache_on_ci`.

#[path = "test_framework/mod.rs"]
mod test_framework;

mod case_runtime_support;

use std::path::{Path, PathBuf};

use codegraph_ops::db::{psql_exec, psql_query};
use codegraph_ops::pg::PgTarget;
use test_framework::postgres::{GateDb, resolve_base_target};

const ORG_A: &str = "a1a1a1a1-0000-4000-8000-000000000001";
const ORG_B: &str = "b2b2b2b2-0000-4000-8000-000000000002";
const LEGACY: &str = "a1a1a1a1-2222-4000-8000-000000000001";
const IDLE: &str = "a1a1a1a1-3333-4000-8000-000000000001";
const FRESH: &str = "a1a1a1a1-4444-4000-8000-000000000001";
const FAULTED: &str = "a1a1a1a1-5555-4000-8000-000000000001";
const VERSIONING: &str = "024400_case_versioning_audit.sql";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

/// Generate the case-runtime fixture with the CURRENT generators and return
/// the app root (holding `migrations/` and `src/cases/`).
async fn generate_app(root: &Path) -> PathBuf {
    for file in [
        "lending.mox",
        "lending.ddd",
        "lending.evt",
        "lending.actor",
        "lending.cmmn",
        "support.mox",
        "support.ddd",
        "support.evt",
        "support.actor",
        "support.dmn",
        "support.cmmn",
        "support.deploy",
        "domains.toml",
        "profiles.toml",
    ] {
        std::fs::copy(fixture_dir().join(file), root.join(file)).unwrap();
    }
    std::fs::create_dir_all(root.join("tables")).unwrap();
    std::fs::copy(
        fixture_dir().join("tables/refund-authority.md"),
        root.join("tables/refund-authority.md"),
    )
    .unwrap();
    case_runtime_support::patch_support_for_generation(root);
    let output = root.join("out");
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    let ddd_files = vec![root.join("lending.ddd"), root.join("support.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &ddd_files,
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    })
    .await
    .expect("the case fixture generates");
    let mut stack = vec![output];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.ends_with(format!("migrations/{VERSIONING}")) {
                return path.parent().unwrap().parent().unwrap().to_path_buf();
            }
        }
    }
    panic!("the versioning migration `{VERSIONING}` must be emitted");
}

/// The emitted `stuck_cases` SQL: the Rust string literal in the generated
/// repository, its `\`-newline continuations joined the way rustc does.
fn emitted_stuck_sql(app: &Path) -> String {
    let source = std::fs::read_to_string(app.join("src/cases/repository.rs"))
        .expect("the generated repository");
    let start = source
        .find("\"SELECT i.id, i.case_name")
        .expect("the stuck-cases read is emitted")
        + 1;
    let end = start
        + source[start..]
            .find("ORDER BY i.updated_at, i.id\"")
            .expect("the stuck-cases read ends")
        + "ORDER BY i.updated_at, i.id".len();
    let mut sql = String::new();
    let mut lines = source[start..end].split('\n').peekable();
    while let Some(line) = lines.next() {
        match line.strip_suffix('\\') {
            Some(continued) if lines.peek().is_some() => sql.push_str(continued),
            _ => sql.push_str(line),
        }
        if let Some(next) = lines.peek_mut() {
            *next = next.trim_start();
        }
    }
    sql
}

/// Run `sql` as `app_user` under a session for `org`, returning
/// `OK|<value>` or `<SQLSTATE>|<message>` (the `authz_contract` probe shape).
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
        .rfind(|line| line.contains('|'))
        .unwrap_or("")
        .trim()
        .to_string()
}

async fn query(target: &PgTarget, sql: &str) -> String {
    psql_query(target, sql)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"))
        .trim()
        .to_string()
}

fn instance(id: &str, tenant: &str, version: &str, updated: &str) -> String {
    format!(
        "INSERT INTO platform.case_instance \
           (id, case_name, definition_version, tenant_id, case_state, sequence, body, created_at, updated_at) \
         VALUES ('{id}', 'CommercialLoan', '{version}', '{tenant}', 'Active', 1, '{{}}', now(), {updated});"
    )
}

#[tokio::test]
#[ignore = "generates + migrates the case fixture; needs Postgres (set DATABASE_URL)"]
async fn versioning_and_audit_hold_against_real_postgres() {
    let root = tempfile::tempdir().expect("temp root");
    let app = generate_app(root.path()).await;
    let migrations = app.join("migrations");

    // Every migration BEFORE 024400: the band a pre-B7 deployment applied.
    let earlier = root.path().join("earlier-migrations");
    std::fs::create_dir_all(&earlier).unwrap();
    for entry in std::fs::read_dir(&migrations).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.as_str() < VERSIONING {
            std::fs::copy(entry.path(), earlier.join(&name)).unwrap();
        }
    }
    assert!(earlier.join("024200_case_authz.sql").is_file());

    let base = resolve_base_target()
        .await
        .expect("a Postgres base target (DATABASE_URL or the gate container)");
    let db = GateDb::create(base)
        .await
        .expect("create the per-run database");
    db.apply_prelude()
        .await
        .expect("the platform prelude applies");
    db.apply_migrations(&earlier)
        .await
        .expect("the pre-B7 migration set runs");
    let target = PgTarget::from_url(&db.url()).expect("parse the gate db url");

    // A pre-B7 deployment: the definition row stores the HASH in `version`
    // (keyed by name), and an instance pinned to it.
    psql_exec(
        &target,
        &format!(
            "INSERT INTO platform.case_definition (name, version, definition) \
               VALUES ('CommercialLoan', 'legacyhash000001', '{{}}'::jsonb); {}",
            instance(LEGACY, ORG_A, "legacyhash000001", "now()")
        ),
    )
    .await
    .expect("seed the pre-B7 rows");

    // (1) 024400 applies on top, strictly, and re-applies idempotently.
    let sql = std::fs::read_to_string(migrations.join(VERSIONING)).unwrap();
    for pass in 1..=2 {
        psql_exec(&target, &sql)
            .await
            .unwrap_or_else(|error| panic!("apply #{pass} of {VERSIONING}: {error}"));
    }

    // (2) The (name, version, hash) key, and the backfill.
    let key = query(
        &target,
        "SELECT string_agg(a.attname, ',' ORDER BY array_position(i.indkey, a.attnum)) \
           FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid \
            AND a.attnum = ANY(i.indkey) \
          WHERE i.indrelid = 'platform.case_definition'::regclass AND i.indisprimary;",
    )
    .await;
    assert_eq!(key, "name,version,hash");
    assert_eq!(
        query(
            &target,
            "SELECT hash || '|' || version FROM platform.case_definition \
              WHERE name = 'CommercialLoan';"
        )
        .await,
        "legacyhash000001|",
        "the pre-B7 row is backfilled hash = <its hash>, version = '' (a new insert's shape)"
    );
    // The re-key ran ONCE: a re-apply found the three-column key and did
    // not drop and re-add it (the constraint's oid is stable).
    let oid = "SELECT oid::text FROM pg_constraint WHERE conname = 'case_definition_pkey' \
               AND conrelid = 'platform.case_definition'::regclass;";
    let before = query(&target, oid).await;
    psql_exec(&target, &sql).await.expect("a third apply");
    assert_eq!(
        query(&target, oid).await,
        before,
        "the guarded re-key never re-runs"
    );

    // (3) Two versions coexist through the repository's insert (as
    // app_user); a re-insert is a no-op.
    let insert = |version: &str, hash: &str| {
        format!(
            "INSERT INTO platform.case_definition (name, version, hash, definition) \
               VALUES ('CommercialLoan', '{version}', '{hash}', '{{}}'::jsonb) \
             ON CONFLICT (name, version, hash) DO NOTHING RETURNING 'inserted'"
        )
    };
    assert_eq!(
        probe(&target, ORG_A, &insert("1.0.0", "hashv1")).await,
        "OK|inserted"
    );
    assert_eq!(
        probe(&target, ORG_A, &insert("1.1.0", "hashv2")).await,
        "OK|inserted"
    );
    assert_eq!(
        probe(&target, ORG_A, &insert("1.1.0", "hashv2")).await,
        "OK|"
    );
    assert_eq!(
        query(
            &target,
            "SELECT count(*) FROM platform.case_definition WHERE name = 'CommercialLoan';"
        )
        .await,
        "3",
        "the legacy row and both versions coexist"
    );

    // (4) Pins survive the migration and the repository's CAS update.
    assert_eq!(
        query(
            &target,
            &format!(
                "SELECT definition_version FROM platform.case_instance WHERE id = '{LEGACY}';"
            )
        )
        .await,
        "legacyhash000001"
    );
    psql_exec(
        &target,
        &instance(IDLE, ORG_A, "hashv1", "now() - interval '2 hours'"),
    )
    .await
    .expect("seed the idle v1 instance");
    let update = format!(
        "UPDATE platform.case_instance SET case_state = 'Active', sequence = 2, body = '{{}}'::jsonb, \
           updated_at = now() WHERE id = '{LEGACY}' AND tenant_id = '{ORG_A}' AND sequence = 1 \
         RETURNING definition_version"
    );
    assert_eq!(probe(&target, ORG_A, &update).await, "OK|legacyhash000001");

    // (5) case_audit tenant RLS.
    let audit = |tenant: &str| {
        format!(
            "INSERT INTO platform.case_audit (instance_id, tenant_id, kind, plan_item, actor, detail) \
               VALUES ('{LEGACY}', '{tenant}', 'decision_outcome', 'Assess', 'system', '{{}}'::jsonb) \
             RETURNING 'inserted'"
        )
    };
    assert_eq!(probe(&target, ORG_A, &audit(ORG_A)).await, "OK|inserted");
    let refused = probe(&target, ORG_B, &audit(ORG_A)).await;
    assert!(
        refused.starts_with("42501|"),
        "org B must not insert an org A audit row: {refused}"
    );
    let count = "SELECT count(*)::text FROM platform.case_audit";
    assert_eq!(probe(&target, ORG_A, count).await, "OK|1");
    assert_eq!(
        probe(&target, ORG_B, count).await,
        "OK|0",
        "org B sees none of org A's rows"
    );

    // (6) The emitted stuck-cases read.
    psql_exec(
        &target,
        &format!(
            "{} {} INSERT INTO platform.case_task_dispatch \
               (instance_id, plan_item_instance, activation_sequence, tenant_id, case_name, reference, status) \
             VALUES ('{FAULTED}', 'f-1', 1, '{ORG_A}', 'CommercialLoan', 'x', 'faulted');",
            instance(FRESH, ORG_A, "hashv2", "now()"),
            instance(FAULTED, ORG_A, "hashv2", "now()"),
        ),
    )
    .await
    .expect("seed the fresh and faulted instances");
    let stuck = emitted_stuck_sql(&app)
        .replace("$1", &format!("'{ORG_A}'::uuid"))
        .replace("$2::double precision", "3600::double precision");
    let ids = format!(
        "SELECT string_agg(s.id::text, ',' ORDER BY s.id::text) FROM ({stuck}) s(id, c, st, v, u, idle, f, o)"
    );
    let found = probe(&target, ORG_A, &ids).await;
    assert_eq!(
        found,
        format!("OK|{IDLE},{FAULTED}"),
        "the idle instance and the faulted one are stuck; the fresh ones are not"
    );
    assert_eq!(probe(&target, ORG_B, &ids).await, "OK|", "tenant-scoped");
}
