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
//! 1. start `RefundDesk` and create its `ticket` case-file item (by
//!    identity: `{id, state: "Open"}`);
//! 2. enqueue the aggregate save with the EMITTED `aggregate_change_sql` —
//!    the statement the `Ticket` command plane runs in its update
//!    transaction — carrying the `resolve` transition (`state: "Resolved"`);
//! 3. drain: the consumer applies the case-file update as the system
//!    session (`system:event:Ticket` on the history), the state-observed
//!    milestone `TicketSettled` OCCURS, and its `TicketResolved` emission is
//!    in the outbox queue, published in the same save;
//! 4. replay (the `testkit replay` shape — the same envelope, a fresh
//!    msg_id): applied nothing, history and outbox unchanged;
//! 5. redelivery: a message whose `(msg_id, instance)` the ledger already
//!    holds is skipped even though its value differs, and deleted.
//!
//! ```text
//! cargo test -p codegraph --test case_events_runtime_tests -- --ignored --nocapture
//! ```

#[path = "test_framework/mod.rs"]
mod test_framework;

mod case_runtime_support;

use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::postgres::{GateDb, resolve_base_target};

/// Lockstep with `templates/scaffold/cargo_toml.tera` (and the compile pin).
const CMMN_REV: &str = "4482fed2d14cb6db31822abe911d9fbbbebbfb80";
const PHERO_REV: &str = "4168a7aaefde548e2fc3da9ef737f6f607a2fe27";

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
        "store.rs",
        "routes.rs",
        "executor.rs",
        "dispatch.rs",
        "outbox.rs",
        "decisions.rs",
        "events.rs",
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
    assert!(
        out.status.success(),
        "the case events drive must pass:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        stdout.contains("transition_milestone_outbox_replay ... ok"),
        "the drive ran, not just compiled:\n{stdout}"
    );
    db.cleanup().await;
}

/// The drive, compiled into the scratch crate.
const DRAIN_TEST: &str = r#"//! Issue #876 runtime drive (see case_events_runtime_tests.rs).

use case_events_plane::cases::events::{aggregate_change_sql, EVENTS_QUEUE};
use case_events_plane::cases::CaseRuntime;
use cmmn_core::ids::{CaseFileItemId, CaseId};
use cmmn_engine::CaseAction;
use uuid::Uuid;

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

fn enqueue(org: Uuid, ticket: Uuid, state: &str) -> i64 {
    let value = serde_json::json!({
        "id": ticket,
        "ticket_no": "T-1",
        "title": "Broken",
        "internal": false,
        "refund_cents": 100,
        "state": state,
    });
    let sql = aggregate_change_sql("Ticket", ticket, org, Uuid::new_v4(), &value);
    sync(|client| client.query_one(sql.as_str(), &[]).expect("enqueue").get(0))
}

fn milestone_state(case: &cmmn_core::runtime::CaseInstance, name: &str) -> Option<String> {
    case.plan_items
        .values()
        .find(|item| item.definition_id.0 == name)
        .map(|item| format!("{:?}", item.state()))
}

#[tokio::test(flavor = "multi_thread")]
async fn transition_milestone_outbox_replay() {
    let url = std::env::var("CASE_EVENTS_DB_URL").expect("CASE_EVENTS_DB_URL");
    let runtime = CaseRuntime::new(url).expect("definitions validate");
    let org = Uuid::new_v4();
    let ticket = Uuid::new_v4();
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
    let before = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_ne!(milestone_state(&before, "TicketSettled").as_deref(), Some("Completed"));
    let emissions = "SELECT count(*) FROM pgmq.q_case_emissions \
                     WHERE message->>'event' = 'TicketResolved' \
                       AND message->'case'->>'milestone' = 'TicketSettled' \
                       AND message->>'emission' = 'outbox'";
    assert_eq!(count(emissions), 0);

    // (1) The aggregate's `resolve` transition, enqueued as the command
    // plane enqueues it; the drain applies it as the system session.
    enqueue(org, ticket, "Resolved");
    let report = runtime.drain_case_events(32).await.expect("drain");
    println!("first drain: {report:?}");
    assert_eq!((report.applied, report.deleted, report.failed), (1, 1, 0));
    let after = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(milestone_state(&after, "TicketSettled").as_deref(), Some("Completed"));
    assert_eq!(count(emissions), 1, "the milestone's emission is in the outbox");
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM platform.case_sentry_history \
              WHERE instance_id = '{}' AND actor = 'system:event:Ticket'",
            case_id.0
        )) > 0,
        true,
        "history is stamped with the system event actor"
    );
    assert_eq!(
        count(&format!(
            "SELECT count(*) FROM platform.event_consumption WHERE consumer = '{EVENTS_QUEUE}:{}'",
            case_id.0
        )),
        1
    );
    assert_eq!(count("SELECT count(*) FROM pgmq.q_events_cases"), 0, "handled ⇒ deleted");

    // (2) Replay: the same envelope with a fresh msg_id changes nothing.
    let history = after.history().len();
    enqueue(org, ticket, "Resolved");
    let report = runtime.drain_case_events(32).await.expect("replay drain");
    println!("replay drain: {report:?}");
    assert_eq!((report.applied, report.unchanged, report.deleted), (0, 1, 1));
    let replayed = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(replayed.history().len(), history, "no history appended");
    assert_eq!(count(emissions), 1, "no second emission");

    // (3) Redelivery: the ledger already holds (msg_id, instance) — skipped
    // even though the value differs, then deleted.
    let msg_id = enqueue(org, ticket, "InProgress");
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
    let redelivered = runtime.load_case(org, case_id.clone()).await.unwrap().unwrap();
    assert_eq!(redelivered.history().len(), history);
    assert_eq!(count("SELECT count(*) FROM pgmq.q_events_cases"), 0);
    // The pooled sync clients must not drop on a tokio worker.
    tokio::task::block_in_place(move || drop(runtime));
}
"#;
