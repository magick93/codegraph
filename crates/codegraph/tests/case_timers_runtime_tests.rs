//! Issue #878 — the live gate for the case timer worker over real Postgres
//! (PG16 or the Supabase image).
//!
//! The support fixture generates with the CURRENT generators; `.cmmn` has
//! no timer syntax, so the timer migration is rendered by the generator's
//! own `case_timers_migration` (exactly what a timer-bearing run emits) and
//! staged beside the band; the case plane is assembled verbatim into a
//! scratch crate with a timer-bearing `RefundDesk` AUTHORED in `.cmmn`
//! (`case_runtime_support::author_support_timers`, issue #911).
//!
//! 1. `024300_case_timers.sql` applies with the band and RE-applies twice
//!    (idempotent);
//! 2. `claim_case_timers` is cross-tenant yet returns ONLY due, unleased
//!    rows — earliest first — and leases them (a second call returns none);
//! 3. `EXECUTE` is revoked from PUBLIC, `anon`, `authenticated`, `api_key`
//!    and granted to `app_user`;
//! 4. the drive (`fixtures/case_runtime/timers_drive.rs`): `fire_once`
//!    fires the due timers of two tenants exactly once and leaves the denied
//!    listener armed; an instance pinned to an OLDER deployed version
//!    (`RefundDesk` 0.9.0, timer only in that version — issue #881) is
//!    indexed by the in-save refresh at the PINNED version's deadline and
//!    fires that version's timer.
//!
//! ```text
//! cargo test -p codegraph --test case_timers_runtime_tests -- --ignored --nocapture
//! ```

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

mod case_runtime_support;

use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph_ops::pg::PgTarget;
use test_framework::pgmq::scalar;
use test_framework::postgres::{GateDb, resolve_base_target};

/// Lockstep with `templates/scaffold/cargo_toml.tera` (and the compile pin).
const CMMN_REV: &str = "30245e085bfbf21959272fe696d2f7fe7e445846";
const CEDAR_REQ: &str = "~4.15";
const PHERO_REV: &str = "ff6dd74f312107af523801e0122c7371e728360f";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn find(output: &Path, suffix: &str) -> PathBuf {
    let mut stack = vec![output.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                return path;
            }
        }
    }
    panic!("no emitted `{suffix}` under {}", output.display());
}

/// Generate the support fixture TWICE (issue #881, PR #927 review): the
/// first run locks `RefundDesk` 1.0.0; the lock then gains an OLDER deployed
/// `0.9.0` whose definition carries a `PT12S` timer `OldReminder` the latest
/// lacks ([`add_old_timer_version`]); the second run embeds both versions,
/// keying the old timer by its surface. Returns the app dir and `cases/`.
fn generate(root: &Path) -> (PathBuf, PathBuf) {
    let root = root.to_path_buf();
    // Two `driver::run` futures exceed the default stack: a 64 MiB thread.
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    stage(&root);
                    run_driver(&root).await;
                    add_old_timer_version(&root);
                    run_driver(&root).await;
                    let output = root.join("out");
                    let migrations = find(&output, "migrations/024000_case_runtime.sql");
                    let app_dir = migrations.parent().unwrap().parent().unwrap().to_path_buf();
                    let cases = find(&output, "cases/mod.rs")
                        .parent()
                        .unwrap()
                        .to_path_buf();
                    (app_dir, cases)
                })
        })
        .unwrap()
        .join()
        .unwrap()
}

/// Prepend an older deployed `RefundDesk` 0.9.0 to the lock whose definition
/// carries a `PT12S` timer `OldReminder` (+ the `OldReminded` milestone it
/// completes). An instance pinned to it must index and fire THAT timer —
/// the latest's authored `PT5S` timers must never apply to it.
fn add_old_timer_version(root: &Path) {
    let path = root.join("cases.lock.json");
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let versions = lock["cases"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|case| case["name"] == "RefundDesk")
        .expect("the lock carries RefundDesk")["versions"]
        .as_array_mut()
        .unwrap();
    let mut old = versions[0].clone();
    let entry = old.as_object_mut().unwrap();
    let mut definition: serde_json::Value =
        serde_json::from_str(entry["definition"].as_str().unwrap()).unwrap();
    let plan = &mut definition["plan_model"];
    // The old version predates the latest's AUTHORED timers (issue #911):
    // its only timer is `OldReminder`.
    const LATEST_ONLY: [&str; 4] = [
        "FollowUpTimer",
        "UnpermittedTimer",
        "SecondTimer",
        "FollowedUp",
    ];
    for item in LATEST_ONLY {
        plan["plan_items"].as_object_mut().unwrap().remove(item);
    }
    plan["sentries"]
        .as_object_mut()
        .unwrap()
        .retain(|_, sentry| !sentry.to_string().contains("FollowUpTimer"));
    let root_id = plan["id"].as_str().unwrap().to_string();
    plan["plan_items"][root_id.as_str()]["kind"]["Stage"]["children"]
        .as_array_mut()
        .unwrap()
        .retain(|child| !LATEST_ONLY.contains(&child.as_str().unwrap_or_default()));
    plan["plan_items"]["OldReminder"] = serde_json::json!({
        "id": "OldReminder", "name": "OldReminder",
        "kind": {"EventListener": {"Timer": {"duration_iso": "PT12S"}}},
        "entry_criteria": [], "exit_criteria": [], "control": null
    });
    plan["plan_items"]["OldReminded"] = serde_json::json!({
        "id": "OldReminded", "name": "OldReminded", "kind": {"Milestone": {}},
        "entry_criteria": [{"id": "crit_OldReminded_entry_0", "sentry_ref": "sentry_OldReminded_entry_0"}],
        "exit_criteria": [], "control": null
    });
    plan["sentries"]["sentry_OldReminded_entry_0"] = serde_json::json!({
        "id": "sentry_OldReminded_entry_0",
        "on_parts": [{"PlanItem": {"source": "OldReminder", "event": "Occur"}}],
        "if_part": null
    });
    let root_stage = plan["id"].as_str().unwrap().to_string();
    let children = plan["plan_items"][root_stage.as_str()]["kind"]["Stage"]["children"]
        .as_array_mut()
        .expect("the case plan stage lists its children");
    children.push(serde_json::json!("OldReminder"));
    children.push(serde_json::json!("OldReminded"));
    let text = serde_json::to_string_pretty(&definition).unwrap();
    entry.insert("version".to_string(), serde_json::json!("0.9.0"));
    entry.insert(
        "hash".to_string(),
        serde_json::json!(codegraph_core::types::fnv1a64_hex(text.as_bytes())),
    );
    let checksum = codegraph_generate::cases::versions::entry_checksum(
        &text,
        &entry["case_def"],
        &entry["node"],
    );
    entry.insert("checksum".to_string(), serde_json::json!(checksum));
    entry.insert("definition".to_string(), serde_json::json!(text));
    versions.insert(0, old);
    std::fs::write(&path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
}

/// Copy the support fixture into `root`.
fn stage(root: &Path) {
    for file in [
        "support.mox",
        "support.ddd",
        "support.evt",
        "support.actor",
        "support.dmn",
        "support.cmmn",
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
    case_runtime_support::patch_support_only_for_generation(root);
    // The timers are AUTHORED in `.cmmn` (issue #911).
    case_runtime_support::author_support_timers(root, "PT5S");
}

async fn run_driver(root: &Path) {
    let output = root.join("out");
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
        mox_files: &[root.join("support.mox")],
        actor_files: &[],
        rosetta_files: &[],
        ddd_files: &[root.join("support.ddd")],
        evt_files: &[],
        deploy_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    })
    .await
    .expect("the support fixture generates");
}

/// The timer migration exactly as a timer-bearing run emits it.
fn timers_migration() -> String {
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[]).unwrap();
    codegraph_generate::cases::timers::case_timers_migration(
        &tera,
        &[codegraph_generate::cases::timers::CaseTimer {
            case: "RefundDesk".into(),
            item: "FollowUpTimer".into(),
        }],
    )
    .unwrap()
    .expect("a timer-bearing run emits the migration")
}

fn scratch_crate(cases_dir: &Path) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir_all(src.join("cases/definitions")).unwrap();
    std::fs::create_dir_all(src.join("cases/decisions")).unwrap();
    for module in [
        "mod.rs",
        "repository.rs",
        "pool.rs",
        "authz.rs",
        "actor_policies.cedar",
        "case_policies.cedar",
        "store.rs",
        "routes.rs",
        "executor.rs",
        "dispatch.rs",
        "outbox.rs",
        "decisions.rs",
        "events.rs",
        "timers.rs",
    ] {
        std::fs::copy(cases_dir.join(module), src.join("cases").join(module))
            .unwrap_or_else(|e| panic!("cases/{module} must be emitted: {e}"));
    }
    for dir in ["definitions", "decisions"] {
        for entry in std::fs::read_dir(cases_dir.join(dir)).unwrap().flatten() {
            let path = entry.path();
            std::fs::copy(
                &path,
                src.join("cases").join(dir).join(path.file_name().unwrap()),
            )
            .unwrap();
        }
    }
    case_runtime_support::revoke_timer_permit(&src.join("cases"), "UnpermittedTimer");
    std::fs::write(
        src.join("cases/operations.rs"),
        "use super::executor::{InvocationPrincipal, OperationCall, OperationFailure, OperationTarget};\n\
         use crate::app_state::AppState;\n\n\
         pub async fn invoke(\n    _state: &AppState,\n    _principal: &InvocationPrincipal,\n    \
         _target: &OperationTarget,\n    _call: OperationCall,\n) -> Result<(), OperationFailure> {\n    Ok(())\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("app_state.rs"),
        "#[derive(Clone)]\npub struct AppState {\n    pub case_runtime: Option<std::sync::Arc<crate::cases::CaseRuntime>>,\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("middleware.rs"),
        "#[derive(Clone, Debug)]\npub struct ApiKeyInfo {\n    pub organization_id: uuid::Uuid,\n    \
         pub api_key_id: uuid::Uuid,\n    pub user_id: uuid::Uuid,\n    pub role: String,\n}\n",
    )
    .unwrap();
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let error_rs = codegraph_generate::render_template_with_project(
        &tera,
        "scaffold/error.tera",
        &serde_json::json!({ "is_gateway": true }),
        &codegraph_generate::ProjectConfig::default(),
    )
    .unwrap();
    std::fs::write(src.join("error.rs"), error_rs).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod app_state;\npub mod cases;\npub mod error;\npub mod middleware;\n",
    )
    .unwrap();
    // The crate name matches the events gate's, so both share one warm
    // `case-runtime-compile-target`.
    std::fs::write(
        root.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"case_events_plane\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\n\
             cmmn-core = {{ git = \"https://github.com/yestechgroup/cmmn-rs\", rev = \"{CMMN_REV}\" }}\n\
             cmmn-json = {{ git = \"https://github.com/yestechgroup/cmmn-rs\", rev = \"{CMMN_REV}\" }}\n\
             cmmn-engine = {{ git = \"https://github.com/yestechgroup/cmmn-rs\", rev = \"{CMMN_REV}\" }}\n\
             postgres = {{ version = \"0.19\", features = [\"with-chrono-0_4\", \"with-uuid-1\", \"with-serde_json-1\"] }}\n\
             uuid = {{ version = \"1\", features = [\"v4\", \"serde\"] }}\n\
             chrono = {{ version = \"0.4\", features = [\"serde\"] }}\n\
             serde = {{ version = \"1\", features = [\"derive\"] }}\n\
             serde_json = \"1\"\n\
             thiserror = \"2\"\n\
             tracing = \"0.1\"\n\
             tokio = {{ version = \"1\", features = [\"rt-multi-thread\", \"macros\", \"time\"] }}\n\
             axum = \"0.8\"\n\
             utoipa = {{ version = \"6\", features = [\"axum_extras\", \"chrono\", \"uuid\"] }}\n\
             cedar-policy = \"{CEDAR_REQ}\"\n\
             phero-ir = {{ git = \"https://github.com/yestechgroup/pherolang.git\", rev = \"{PHERO_REV}\" }}\n\
             phero-backend-dmn = {{ git = \"https://github.com/yestechgroup/pherolang.git\", rev = \"{PHERO_REV}\" }}\n"
        ),
    )
    .unwrap();
    std::fs::create_dir_all(root.path().join("tests")).unwrap();
    std::fs::write(root.path().join("tests/timers_drive.rs"), DRIVE_TEST).unwrap();
    root
}

/// The claim function's SQL contract over synthetic rows, as the serving
/// role: cross-tenant, due-only, earliest first, leased.
async fn claim_contract(target: &PgTarget) {
    let org_a = "00000000-0000-0000-0000-00000000000a";
    let org_b = "00000000-0000-0000-0000-00000000000b";
    let rows = [
        (
            "11111111-1111-1111-1111-111111111111",
            org_a,
            "now() - interval '2 minutes'",
            "NULL",
        ),
        (
            "22222222-2222-2222-2222-222222222222",
            org_b,
            "now() - interval '1 minute'",
            "NULL",
        ),
        (
            "33333333-3333-3333-3333-333333333333",
            org_a,
            "now() + interval '1 hour'",
            "NULL",
        ),
        (
            "44444444-4444-4444-4444-444444444444",
            org_b,
            "now() - interval '1 minute'",
            "now() + interval '1 hour'",
        ),
    ];
    let mut sql = String::new();
    for (id, org, due, lease) in rows {
        sql.push_str(&format!(
            "INSERT INTO platform.case_instance \
               (id, case_name, definition_version, tenant_id, case_state, sequence, body, created_at) \
             VALUES ('{id}', 'Synthetic', 'v', '{org}', 'Active', 1, '{{}}'::jsonb, now()); \
             INSERT INTO platform.case_timer_due (instance_id, tenant_id, case_name, next_due, leased_until) \
             VALUES ('{id}', '{org}', 'Synthetic', {due}, {lease});\n"
        ));
    }
    codegraph_ops::db::psql_exec(target, &sql)
        .await
        .expect("seed the due index");
    let claim = "SET ROLE app_user; \
        SELECT coalesce(string_agg(instance_id::text, ',' ORDER BY instance_id), '') \
          FROM platform.claim_case_timers(10, 60);";
    let first = scalar(target, claim).await.expect("claim as app_user");
    assert!(
        first.contains("11111111-1111-1111-1111-111111111111")
            && first.contains("22222222-2222-2222-2222-222222222222"),
        "both tenants' due rows are claimed: {first}"
    );
    assert!(
        !first.contains("33333333") && !first.contains("44444444"),
        "a future or leased row is never returned: {first}"
    );
    let second = scalar(target, claim).await.expect("claim again");
    assert!(
        !second.contains("1111") && !second.contains("2222"),
        "a leased row is hidden from the next claim: {second}"
    );
    codegraph_ops::db::psql_exec(
        target,
        "DELETE FROM platform.case_instance WHERE case_name = 'Synthetic';",
    )
    .await
    .expect("clean the synthetic rows");
}

async fn privilege_contract(target: &PgTarget) {
    let function = "'platform.claim_case_timers(bigint, double precision)'";
    let public = scalar(
        target,
        "SELECT coalesce(bool_or(a.grantee = 0), false)::text FROM pg_proc p, \
         aclexplode(p.proacl) a WHERE p.proname = 'claim_case_timers';",
    )
    .await
    .expect("PUBLIC acl");
    assert_eq!(public, "false", "EXECUTE is revoked from PUBLIC");
    for role in ["anon", "authenticated", "api_key"] {
        let exists = scalar(
            target,
            &format!("SELECT count(*) FROM pg_roles WHERE rolname = '{role}';"),
        )
        .await
        .expect("role probe");
        if exists == "0" {
            continue;
        }
        let can = scalar(
            target,
            &format!("SELECT has_function_privilege('{role}', {function}, 'EXECUTE')::text;"),
        )
        .await
        .expect("privilege probe");
        assert_eq!(can, "false", "EXECUTE is revoked from {role}");
    }
    let app = scalar(
        target,
        &format!("SELECT has_function_privilege('app_user', {function}, 'EXECUTE')::text;"),
    )
    .await
    .expect("app_user probe");
    assert_eq!(app, "true", "app_user may lease timers");
}

#[tokio::test]
#[ignore = "generates the case fixture, builds the case plane, needs Postgres (set DATABASE_URL)"]
async fn the_timer_worker_fires_due_timers_exactly_once_over_postgres() {
    let fixture = tempfile::tempdir().unwrap();
    let (app_dir, cases_dir) = generate(fixture.path());
    let timers_rs = std::fs::read_to_string(cases_dir.join("timers.rs")).unwrap();
    assert!(
        timers_rs.contains("(\"RefundDesk:") && timers_rs.contains("\"OldReminder\")"),
        "the old version's timer is keyed by its surface:\n{timers_rs}"
    );
    let migration = timers_migration();
    std::fs::write(
        app_dir.join("migrations/024300_case_timers.sql"),
        &migration,
    )
    .unwrap();

    let base = resolve_base_target().await.expect("a Postgres base target");
    let db = GateDb::create(base)
        .await
        .expect("create the per-run database");
    db.apply_prelude()
        .await
        .expect("the platform prelude applies");
    let target = PgTarget::from_url(&db.url()).expect("parse the gate url");
    test_framework::pgmq::apply_pgmq_band(&db, &target, &app_dir)
        .await
        .expect("pgmq + the band (with 024300) apply");
    for _ in 0..2 {
        codegraph_ops::db::psql_exec(&target, &migration)
            .await
            .expect("024300 re-applies idempotently");
    }
    println!("gate: 024300 applied and re-applied twice");
    claim_contract(&target).await;
    println!("gate: claim_case_timers is cross-tenant, due-only, leased");
    privilege_contract(&target).await;
    println!("gate: EXECUTE revoked from PUBLIC/anon/authenticated/api_key, granted to app_user");

    let crate_root = scratch_crate(&cases_dir);
    let out = Command::new("cargo")
        .arg("test")
        .arg("--manifest-path")
        .arg(crate_root.path().join("Cargo.toml"))
        .arg("--test")
        .arg("timers_drive")
        .arg("--")
        .arg("--nocapture")
        .env(
            "CARGO_TARGET_DIR",
            std::env::temp_dir().join("case-runtime-compile-target"),
        )
        .env("CARGO_TERM_COLOR", "never")
        .env("CASE_TIMERS_DB_URL", db.url())
        .output()
        .expect("cargo test must run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let ok = out.status.success();
    db.cleanup().await;
    // The result is decided: give the scratch build cache back on CI before
    // asserting, so a failing run frees the disk too (the #842 ceiling).
    gate_reset::reclaim_build_cache_on_ci(
        &std::env::temp_dir().join("case-runtime-compile-target"),
    );
    assert!(
        ok,
        "the timer drive must pass:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("fire_once_fires_due_timers_exactly_once_across_tenants ... ok"),
        "the drive ran, not just compiled:\n{stdout}"
    );
}

/// The drive, compiled into the scratch crate.
const DRIVE_TEST: &str = include_str!("fixtures/case_runtime/timers_drive.rs");
