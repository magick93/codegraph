//! Issue #875 — the live DB-tier gate for the case task dispatch outbox.
//!
//! The outbox's tenant RLS policy and its two `SECURITY DEFINER` functions
//! (`platform.claim_case_task_dispatches`, `platform.case_launcher_key_active`)
//! are the case plane's security boundary; a template pin cannot prove a
//! policy or a definer function behaves, so this gate generates the
//! case-runtime fixture's migration set with the CURRENT generators (never a
//! committed tree), applies it to a per-run database, and asserts:
//!
//! 1. the case migration applies cleanly and RE-applies idempotently (every
//!    migration file is re-applied on each `migrate` run);
//! 2. tenant RLS: as `app_user` with `app.organization_id = A`, a tenant-B
//!    row is invisible and cannot be updated, and inserting one is refused;
//! 3. the claim function claims ACROSS tenants (the dispatcher's one
//!    cross-tenant path), skips rows whose backoff has not elapsed, reclaims
//!    only a STALE `running` claim, and two concurrent claims never return
//!    the same row (`FOR UPDATE SKIP LOCKED`);
//! 4. the launcher key check is true for an active key and false for one
//!    revoked, expired, or of another organization;
//! 5. execute privilege: `app_user` (the serving role the dispatcher runs as)
//!    MAY call both functions — it is the app's own connection, and a tenant
//!    never issues SQL; `PUBLIC` and Supabase's `anon` / `authenticated` (which
//!    reach SQL through PostgREST) may NOT.
//!
//! Needs a Postgres at `DATABASE_URL` (default
//! `postgres://postgres:postgres@localhost:5432/postgres`; the gate container
//! fallback otherwise) and `psql` on PATH. The CI lane runs the Supabase
//! image; plain `postgres:16` works too (the GateDb prelude supplies the
//! Supabase roles).
//!
//! ```text
//! cargo test -p codegraph --test case_outbox_runtime_tests -- --ignored --nocapture
//! ```

// No `gate_reset::reclaim_build_cache_on_ci` here (the #842 disk ceiling):
// this gate builds nothing — it generates into a `tempfile` dir (removed on
// drop) and drives the migration band through psql, so it leaves no build
// cache behind.
#[path = "test_framework/mod.rs"]
mod test_framework;

mod case_runtime_support;

use std::path::{Path, PathBuf};

use codegraph_ops::db::{psql_exec, psql_query};
use codegraph_ops::pg::PgTarget;
use test_framework::postgres::{GateDb, resolve_base_target};

const ORG_A: &str = "a1a1a1a1-0000-4000-8000-000000000001";
const ORG_B: &str = "b2b2b2b2-0000-4000-8000-000000000002";
const CASE_A: &str = "a1a1a1a1-1111-4000-8000-000000000001";
const CASE_B: &str = "b2b2b2b2-1111-4000-8000-000000000002";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

/// Generate the case-runtime fixture with the CURRENT generators and return
/// its `migrations/` directory.
async fn generate_migrations(root: &Path) -> PathBuf {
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
            } else if path.ends_with("migrations/024000_case_runtime.sql") {
                return path.parent().unwrap().to_path_buf();
            }
        }
    }
    panic!("the case migration `024000_case_runtime.sql` must be emitted");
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
         ROLLBACK;"
    );
    let out = psql_query(target, &payload).await.expect("probe psql run");
    out.lines()
        .rfind(|line| line.contains('|'))
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Claim as `app_user` (committed), returning the claimed plan item
/// instances sorted, comma-joined.
async fn claim(target: &PgTarget, limit: i64, hold_secs: f64) -> String {
    let sql = format!(
        "BEGIN;\nSET LOCAL ROLE app_user;\n\
         CREATE TEMP TABLE claimed ON COMMIT DROP AS \
           SELECT plan_item_instance FROM platform.claim_case_task_dispatches({limit}, 300);\n\
         SELECT 'CLAIMED:' || coalesce(string_agg(plan_item_instance, ',' ORDER BY plan_item_instance), '') FROM claimed;\n\
         SELECT pg_sleep({hold_secs});\n\
         COMMIT;"
    );
    let out = psql_query(target, &sql).await.expect("claim psql run");
    out.lines()
        .find_map(|line| line.trim().strip_prefix("CLAIMED:"))
        .unwrap_or_else(|| panic!("no claim result in {out:?}"))
        .to_string()
}

fn dispatch_row(case: &str, tenant: &str, item: &str, due: &str) -> String {
    format!(
        "INSERT INTO platform.case_task_dispatch \
           (instance_id, plan_item_instance, activation_sequence, tenant_id, case_name, \
            reference, next_attempt_at) \
         VALUES ('{case}', '{item}', 1, '{tenant}', 'RefundDesk', \
                 'support.TicketService.raiseRefund', {due});"
    )
}

#[tokio::test]
#[ignore = "generates + migrates the case fixture; needs Postgres (set DATABASE_URL)"]
async fn the_outbox_boundary_holds_against_real_postgres() {
    let root = tempfile::tempdir().expect("temp root");
    let migrations = generate_migrations(root.path()).await;
    let case_migration = migrations.join("024000_case_runtime.sql");

    let base = resolve_base_target()
        .await
        .expect("a Postgres base target (DATABASE_URL or the gate container)");
    let db = GateDb::create(base)
        .await
        .expect("create the per-run database");
    db.apply_prelude()
        .await
        .expect("the platform prelude applies");
    db.apply_migrations(&migrations)
        .await
        .expect("the generated migration set runs");
    let target = PgTarget::from_url(&db.url()).expect("parse the gate db url");

    // (1) The case band applies cleanly — asserted as a STRICT re-apply
    // (`run_api_migrations` only warns per file) — and idempotently, twice.
    let sql = std::fs::read_to_string(&case_migration).expect("read the case migration");
    // The case-authorization file (issue #877) is its own migration after
    // the runtime band: it applies and re-applies strictly too.
    let authz_sql = std::fs::read_to_string(migrations.join("024200_case_authz.sql"))
        .expect("the case-authorization migration `024200_case_authz.sql` is emitted");
    for pass in 1..=2 {
        psql_exec(&target, &sql)
            .await
            .unwrap_or_else(|error| panic!("re-apply #{pass} of the case migration: {error}"));
        psql_exec(&target, &authz_sql)
            .await
            .unwrap_or_else(|error| {
                panic!("re-apply #{pass} of the case-authorization migration: {error}")
            });
    }
    let present = psql_query(
        &target,
        "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
          WHERE n.nspname = 'platform' AND p.proname IN \
            ('claim_case_task_dispatches', 'case_launcher_key_active', \
             'case_api_key_owner') AND p.prosecdef;",
    )
    .await
    .expect("read pg_proc");
    assert_eq!(
        present.trim(),
        "3",
        "the three SECURITY DEFINER functions exist"
    );
    // The key-owner lookup is closed to PUBLIC (issue #877).
    let public = psql_query(
        &target,
        "SELECT has_function_privilege('public', \
           'platform.case_api_key_owner(uuid, uuid)', 'EXECUTE');",
    )
    .await
    .expect("read the function privilege");
    assert_eq!(
        public.trim(),
        "f",
        "PUBLIC may not execute case_api_key_owner"
    );

    // Seed (as the owner): one case per tenant, due dispatch rows for both,
    // and a tenant-B row whose backoff has not elapsed.
    psql_exec(
        &target,
        &format!(
            "INSERT INTO platform.case_instance \
               (id, case_name, definition_version, tenant_id, case_state, sequence, body, created_at) \
             VALUES ('{CASE_A}', 'RefundDesk', 'v', '{ORG_A}', 'Active', 0, '{{}}', now()), \
                    ('{CASE_B}', 'RefundDesk', 'v', '{ORG_B}', 'Active', 0, '{{}}', now()); \
             {a1} {b1} {b2}",
            a1 = dispatch_row(CASE_A, ORG_A, "a-1", "now()"),
            b1 = dispatch_row(CASE_B, ORG_B, "b-1", "now()"),
            b2 = dispatch_row(CASE_B, ORG_B, "b-later", "now() + interval '1 hour'"),
        ),
    )
    .await
    .expect("seed the case instances and dispatch rows");

    // (2) Tenant RLS as `app_user` for org A.
    assert_eq!(
        probe(
            &target,
            ORG_A,
            "SELECT count(*)::text FROM platform.case_task_dispatch"
        )
        .await,
        "OK|1",
        "org A sees exactly its own dispatch row"
    );
    assert_eq!(
        probe(
            &target,
            ORG_A,
            &format!(
                "SELECT count(*)::text FROM platform.case_task_dispatch WHERE tenant_id = '{ORG_B}'"
            ),
        )
        .await,
        "OK|0",
        "a tenant-B row is invisible to org A"
    );
    assert_eq!(
        probe(
            &target,
            ORG_A,
            &format!(
                "WITH u AS (UPDATE platform.case_task_dispatch SET status = 'hijacked' \
                  WHERE tenant_id = '{ORG_B}' RETURNING 1) SELECT count(*)::text FROM u"
            ),
        )
        .await,
        "OK|0",
        "org A cannot update a tenant-B row"
    );
    let insert = probe(
        &target,
        ORG_A,
        &format!(
            "WITH i AS ({}) SELECT 'inserted'",
            dispatch_row(CASE_B, ORG_B, "b-forged", "now()").trim_end_matches(';')
        ),
    )
    .await;
    assert!(
        insert.starts_with("42501|"),
        "inserting a tenant-B row as org A is refused by the policy: {insert}"
    );

    // (3) The claim: across tenants, respecting the backoff.
    assert_eq!(
        claim(&target, 10, 0.0).await,
        "a-1,b-1",
        "the claim crosses tenants and skips the row still backing off"
    );
    assert_eq!(
        claim(&target, 10, 0.0).await,
        "",
        "a fresh `running` claim is not reclaimed"
    );
    // The fence: only a STALE running claim is reclaimed (attempts count up).
    psql_exec(
        &target,
        "UPDATE platform.case_task_dispatch SET claimed_at = now() - interval '10 minutes' \
          WHERE plan_item_instance = 'a-1';",
    )
    .await
    .expect("age the a-1 claim");
    assert_eq!(
        claim(&target, 10, 0.0).await,
        "a-1",
        "a stale claim is reclaimed"
    );
    let attempts = psql_query(
        &target,
        "SELECT attempts FROM platform.case_task_dispatch WHERE plan_item_instance = 'a-1';",
    )
    .await
    .expect("read attempts");
    assert_eq!(attempts.trim(), "2", "each claim counts an attempt");

    // Two concurrent claims never return the same row (SKIP LOCKED): the
    // first holds its claim transaction open while the second runs.
    let mut seed = String::new();
    for n in 0..20 {
        seed.push_str(&dispatch_row(CASE_A, ORG_A, &format!("c-{n:02}"), "now()"));
    }
    psql_exec(&target, &seed)
        .await
        .expect("seed the concurrent rows");
    let (first, second) = tokio::join!(claim(&target, 12, 2.0), async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        claim(&target, 12, 0.0).await
    });
    let first: Vec<&str> = first.split(',').filter(|item| !item.is_empty()).collect();
    let second: Vec<&str> = second.split(',').filter(|item| !item.is_empty()).collect();
    assert!(
        first.iter().all(|item| !second.contains(item)),
        "concurrent claims overlap: {first:?} vs {second:?}"
    );
    assert_eq!(first.len() + second.len(), 20, "{first:?} + {second:?}");

    // (4) The launcher key check (keys seeded as the owner).
    let active = "c0c0c0c0-0000-4000-8000-000000000001";
    let revoked = "c0c0c0c0-0000-4000-8000-000000000002";
    let expired = "c0c0c0c0-0000-4000-8000-000000000003";
    let foreign = "c0c0c0c0-0000-4000-8000-000000000004";
    psql_exec(
        &target,
        &format!(
            "INSERT INTO api_keys_private.api_keys \
               (id, organization_id, name, key_prefix, key_hash, is_active, expires_at) VALUES \
             ('{active}', '{ORG_A}', 'active', 'sk_a', 'h', true, NULL), \
             ('{revoked}', '{ORG_A}', 'revoked', 'sk_r', 'h', false, NULL), \
             ('{expired}', '{ORG_A}', 'expired', 'sk_e', 'h', true, now() - interval '1 day'), \
             ('{foreign}', '{ORG_B}', 'foreign', 'sk_f', 'h', true, NULL);"
        ),
    )
    .await
    .expect("seed the api keys");
    for (key, expected) in [
        (active, "true"),
        (revoked, "false"),
        (expired, "false"),
        (foreign, "false"),
    ] {
        assert_eq!(
            probe(
                &target,
                ORG_A,
                &format!("SELECT platform.case_launcher_key_active('{key}', '{ORG_A}')::text"),
            )
            .await,
            format!("OK|{expected}"),
            "the launcher key check for {key}"
        );
    }

    // (5) Execute privilege: the serving role may call both; PUBLIC and the
    // PostgREST roles may not.
    for function in [
        "platform.claim_case_task_dispatches(bigint, double precision)",
        "platform.case_launcher_key_active(uuid, uuid)",
    ] {
        let privileges = psql_query(
            &target,
            &format!(
                "SELECT string_agg(r.rolname || '=' || has_function_privilege(r.oid, \
                   '{function}', 'EXECUTE')::text, ',' ORDER BY r.rolname) \
                   FROM pg_roles r WHERE r.rolname IN ('app_user', 'anon', 'authenticated');"
            ),
        )
        .await
        .expect("read execute privileges");
        assert_eq!(
            privileges.trim(),
            "anon=false,app_user=true,authenticated=false",
            "{function}"
        );
        let public = psql_query(
            &target,
            &format!(
                "SELECT count(*) FROM pg_proc p, aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a \
                  WHERE p.oid = '{function}'::regprocedure AND a.grantee = 0;"
            ),
        )
        .await
        .expect("read the PUBLIC grant");
        assert_eq!(public.trim(), "0", "{function}: no PUBLIC execute");
    }

    db.cleanup().await;
}
