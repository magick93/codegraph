//! Issue #876 — the live gate for case lifecycle + events, over real
//! Postgres + pgmq (the functional stand-in on plain Postgres,
//! `test_framework::pgmq::apply_pgmq_band`).
//!
//! The case-runtime fixture (events copy: `TicketSettled` emits
//! `TicketResolved`) generates with the CURRENT generators; its migration
//! band applies to a per-run database; the emitted `src/cases/` plane is
//! assembled VERBATIM into a scratch crate (the `case_runtime_compile_tests`
//! shape) whose test drives the real store against that database:
//!
//! 1. a real `support.ticket` row; `RefundDesk` holding it by identity, plus
//!    a second, TERMINATED case holding it too;
//! 2. the `resolve` transition: the row update and the EMITTED
//!    `aggregate_change_sql` in ONE app_user transaction (the command
//!    plane's shape) — the message carries identity, tenant and version
//!    only; the drain re-reads the row, applies the case-file update as the
//!    system session (`system:event:Ticket`), `TicketSettled` OCCURS, its
//!    `TicketResolved` emission is in the outbox, the ledger row + version
//!    marker committed with the update, and the terminated case is untouched;
//! 3. replay (a fresh msg_id, the same version): nothing changes;
//! 4. out-of-order delivery: an older message delivered after a newer one
//!    is skipped (no stale overwrite);
//! 5. redelivery: a `(msg_id, instance)` the ledger already holds is
//!    skipped and deleted;
//! 6. poison (a nil organization, an unobserved aggregate) dead-letters at
//!    once; a delivery that keeps failing dead-letters when its `read_ct`
//!    reaches the attempt budget.
//!
//! The drive itself is `fixtures/case_runtime/events_drain.rs`.
//!
//! ```text
//! cargo test -p codegraph --test case_events_runtime_tests -- --ignored --nocapture
//! ```

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

mod case_runtime_support;

use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::postgres::{GateDb, resolve_base_target};

/// Lockstep with `templates/scaffold/cargo_toml.tera` (and the compile pin).
const CMMN_REV: &str = "30245e085bfbf21959272fe696d2f7fe7e445846";
/// Lockstep with the emitted `cedar-policy` pin (issue #877; the compile
/// pin's `the_emitted_cedar_pin_is_the_tested_one` holds the template).
const CEDAR_REQ: &str = "~4.15";
const PHERO_REV: &str = "658997f150532f60fb2c82d21749818b074c7c74";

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

/// Generate the events fixture; returns the app dir (holding `migrations/`)
/// and the emitted `cases/` dir.
async fn generate(root: &Path) -> (PathBuf, PathBuf) {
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
    // A host-raised transition listener (pherolang#452, the `Claimed`
    // milestone on `ticket.claim`) — the drive's transition leg.
    case_runtime_support::patch_support_for_transition_listener(root);
    case_runtime_support::patch_support_for_events(root);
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
    .expect("the events fixture generates");
    let migrations = find(&output, "migrations/024000_case_runtime.sql");
    let app_dir = migrations.parent().unwrap().parent().unwrap().to_path_buf();
    let cases = find(&output, "cases/mod.rs")
        .parent()
        .unwrap()
        .to_path_buf();
    (app_dir, cases)
}

/// The scratch crate: the emitted case plane verbatim plus the compile
/// pin's stubs (AppState, the auth extension, the operation seam) and the
/// real error envelope.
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
        // The two Cedar policy sets the case gate embeds (issue #877).
        "actor_policies.cedar",
        "case_policies.cedar",
        "store.rs",
        "routes.rs",
        "executor.rs",
        "dispatch.rs",
        "outbox.rs",
        "decisions.rs",
        "events.rs",
        // The timer worker (issue #878) — `mod.rs` declares it.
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
    std::fs::write(root.path().join("tests/events_drain.rs"), DRAIN_TEST).unwrap();
    root
}

#[tokio::test]
#[ignore = "generates the case fixture, builds the case plane, needs Postgres (set DATABASE_URL)"]
async fn aggregate_transition_reaches_the_milestone_and_the_outbox_and_replay_is_a_no_op() {
    let fixture = tempfile::tempdir().unwrap();
    let (app_dir, cases_dir) = generate(fixture.path()).await;

    let base = resolve_base_target().await.expect("a Postgres base target");
    let db = GateDb::create(base)
        .await
        .expect("create the per-run database");
    db.apply_prelude()
        .await
        .expect("the platform prelude applies");
    let target = codegraph_ops::pg::PgTarget::from_url(&db.url()).expect("parse the gate url");
    test_framework::pgmq::apply_pgmq_band(&db, &target, &app_dir)
        .await
        .expect("pgmq + the generated migration band apply");

    let crate_root = scratch_crate(&cases_dir);
    let out = Command::new("cargo")
        .arg("test")
        .arg("--manifest-path")
        .arg(crate_root.path().join("Cargo.toml"))
        .arg("--test")
        .arg("events_drain")
        .arg("--")
        .arg("--nocapture")
        .env(
            "CARGO_TARGET_DIR",
            std::env::temp_dir().join("case-runtime-compile-target"),
        )
        .env("CARGO_TERM_COLOR", "never")
        .env("CASE_EVENTS_DB_URL", db.url())
        .output()
        .expect("cargo test must run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    db.cleanup().await;
    // The result is decided: give the scratch build cache back on CI before
    // asserting, so a failing run frees the disk too (the #842 ceiling).
    gate_reset::reclaim_build_cache_on_ci(
        &std::env::temp_dir().join("case-runtime-compile-target"),
    );
    assert!(
        out.status.success(),
        "the case events drive must pass:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("transition_milestone_outbox_replay ... ok"),
        "the drive ran, not just compiled:\n{stdout}"
    );
    assert!(
        stdout.contains("creating_the_aggregate_starts_exactly_one_case ... ok"),
        "the start-on-create drive ran (issue #910):\n{stdout}"
    );
    assert!(
        stdout.contains("a_transition_signal_raises_its_listener ... ok"),
        "the transition-listener drive ran (pherolang#452):\n{stdout}"
    );
}

/// The drive, compiled into the scratch crate
/// (`fixtures/case_runtime/events_drain.rs`).
const DRAIN_TEST: &str = include_str!("fixtures/case_runtime/events_drain.rs");
