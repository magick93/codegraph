//! The case-runtime compile pin (issue #873, epic #872 C1 — the #551
//! policy): the emitted `src/cases/` module is COMPILED against the real
//! cmmn-rs engine, and the generated-project contract "the lending and
//! support cases load and start" is EXECUTED.
//!
//! The scratch crate carries the emitted `cases/mod.rs` + `repository.rs` +
//! the embedded definition JSONs verbatim, a stub `AppState` (the emitted
//! module's only app-side import), and an in-memory `CaseRepository` the
//! test injects through `CaseRuntime::service_with`. That runs the emitted
//! runtime for real: definitions deserialize, the engine validates, the
//! cases start, and their initial plan items/events are observable.
//!
//! Why a scratch crate and not the full app: the #551 rule wants the PLANE
//! compiled in isolation (the media/mox pins' shape); the full-app compile
//! rides `grafeo_e2e_tests`. A string pin cannot see what the first runs of
//! this crate catch — an accessor rename in the engine, a wrong
//! `serde` shape, a non-`Send` future in the runtime.

use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;

mod case_runtime_support;

/// The cmmn-rs rev the emitted `Cargo.toml` pins (kept in lockstep with
/// `templates/scaffold/cargo_toml.tera` — a drift is a compile failure here).
const CMMN_REV: &str = "2e39d015c8666b144a1a12fa1897b5e087388257";

/// The `cedar-policy` requirement the emitted `Cargo.toml` pins (issue
/// #877) — the scratch crate evaluates against exactly it, and
/// `the_emitted_cedar_pin_is_the_tested_one` fails on a drift.
const CEDAR_REQ: &str = "~4.16";

#[test]
fn the_emitted_cedar_pin_is_the_tested_one() {
    let template = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-generate/templates/scaffold/cargo_toml.tera"),
    )
    .unwrap();
    assert!(
        template.contains(&format!("cedar-policy = \"{CEDAR_REQ}\"")),
        "the emitted cedar-policy pin drifted from the compile pin's {CEDAR_REQ}"
    );
}

/// The pherolang rev the emitted `Cargo.toml` pins for the decision-task
/// dependencies (issue #875; lockstep with `cargo_toml.tera`).
const PHERO_REV: &str = "dc8d28ad38fba38a075e1bcc117bec8d8d14d5c6";

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn copy_fixture(root: &Path) {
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
}

fn emitted(output: &Path, suffix: &str) -> PathBuf {
    let mut stack = vec![output.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                return path;
            }
        }
    }
    panic!(
        "no emitted file ending with `{suffix}` under {}",
        output.display()
    );
}

/// Generate the fixture app TWICE (issue #881): first with `CommercialLoan`
/// at `version "1.0.0"`, then at `version "2.0.0"` — a BREAKING change:
/// the human task `CreditAssessment` is renamed `CreditReview`, the service
/// task `ScoreApplication` is renamed `ScoreLoan`, and an optional milestone
/// `Funded` is added — with a declared 1.0.0 -> 2.0.0 migration, over the
/// SAME output. The committed `cases.lock.json` the first run writes (beside
/// `domains.toml`) keeps v1 embedded beside v2, with v1's own items,
/// performers, task bindings and Cedar resources. Returns the emitted
/// `cases/` directory.
async fn emit_cases(root: &Path) -> PathBuf {
    case_runtime_support::patch_support_for_generation(root);
    // The timer-bearing RefundDesk is AUTHORED in `.cmmn` (issue #911) and
    // generated through the real compiler, lowering and Cedar planner.
    case_runtime_support::author_support_timers(root, "PT1H");
    let output = root.join("out");
    let lending = root.join("lending.cmmn");
    let source = std::fs::read_to_string(&lending).unwrap();
    let v1 = source.replace(
        "case CommercialLoan {\n",
        "case CommercialLoan {\n    version \"1.0.0\";\n",
    );
    assert_ne!(v1, source, "the v1 version patch applies");
    std::fs::write(&lending, &v1).unwrap();
    run_driver(root, &output).await;
    assert!(
        root.join("cases.lock.json").is_file(),
        "the first generation writes the lock"
    );
    add_v1_timer(root);
    let v2 = v1
        .replace("version \"1.0.0\";", "version \"2.0.0\";")
        .replace("task CreditAssessment ", "task CreditReview ")
        .replace("CreditAssessment.complete", "CreditReview.complete")
        .replace("service ScoreApplication ", "service ScoreLoan ")
        .replace("ScoreApplication.complete", "ScoreLoan.complete")
        .replace(
            "        milestone AssessmentComplete {\n            entry on CreditReview.complete, ScoreLoan.complete;\n        }\n",
            "        milestone AssessmentComplete {\n            entry on CreditReview.complete, ScoreLoan.complete;\n        }\n        milestone Funded {\n            entry on AssessmentComplete.occur;\n        }\n",
        );
    assert!(v2.contains("milestone Funded"), "the v2 patch applies");
    assert!(
        v2.contains("task CreditReview "),
        "v2 renames the human task"
    );
    assert!(
        v2.contains("service ScoreLoan "),
        "v2 renames the service task"
    );
    assert!(
        v2.contains("CreditAssessmentService"),
        "the execute binding is untouched"
    );
    std::fs::write(&lending, v2).unwrap();
    let config = root.join("domains.toml");
    let mut domains = std::fs::read_to_string(&config).unwrap();
    domains.push_str(
        "\n[[cases.migrations]]\ncase = \"CommercialLoan\"\nfrom = \"1.0.0\"\nto = \"2.0.0\"\n",
    );
    std::fs::write(&config, domains).unwrap();
    run_driver(root, &output).await;
    emitted(&output, "cases/mod.rs")
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Give the LOCKED v1 `CommercialLoan` definition a timer (issue #881 ×
/// #878): `.cmmn` has no timer syntax upstream, so the lock's v1 entry gains
/// a `Reminder` timer event listener (PT1H) and a `Reminded` milestone on
/// `Reminder.occur`, its hash and checksum recomputed the way the generator
/// writes them. The SECOND generation then embeds v1-with-timer through the
/// real path — its `TIMERS` entry and `timer_fired` permit under v1's
/// surface key — while v2 (the latest) carries no timer.
fn add_v1_timer(root: &Path) {
    let path = root.join("cases.lock.json");
    let mut lock: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let entry = lock["cases"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|case| case["name"] == "CommercialLoan")
        .expect("the lock carries CommercialLoan")["versions"][0]
        .as_object_mut()
        .unwrap();
    let mut definition: serde_json::Value =
        serde_json::from_str(entry["definition"].as_str().unwrap()).unwrap();
    let plan = &mut definition["plan_model"];
    plan["plan_items"]["Reminder"] = serde_json::json!({
        "id": "Reminder", "name": "Reminder",
        "kind": {"EventListener": {"Timer": {"duration_iso": "PT1H"}}},
        "entry_criteria": [], "exit_criteria": [], "control": null
    });
    plan["plan_items"]["Reminded"] = serde_json::json!({
        "id": "Reminded", "name": "Reminded", "kind": {"Milestone": {}},
        "entry_criteria": [{"id": "crit_Reminded_entry_0", "sentry_ref": "sentry_Reminded_entry_0"}],
        "exit_criteria": [], "control": null
    });
    plan["sentries"]["sentry_Reminded_entry_0"] = serde_json::json!({
        "id": "sentry_Reminded_entry_0",
        "on_parts": [{"PlanItem": {"source": "Reminder", "event": "Occur"}}],
        "if_part": null
    });
    let root_stage = plan["id"].as_str().unwrap().to_string();
    let children = plan["plan_items"][root_stage.as_str()]["kind"]["Stage"]["children"]
        .as_array_mut()
        .expect("the case plan stage lists its children");
    children.push(serde_json::json!("Reminder"));
    children.push(serde_json::json!("Reminded"));
    let text = serde_json::to_string_pretty(&definition).unwrap();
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
    std::fs::write(&path, serde_json::to_string_pretty(&lock).unwrap() + "\n").unwrap();
}

/// One driver run on a 64 MiB-stack thread with its own runtime: two
/// `driver::run` futures in one test future exceed the default stack.
async fn run_driver(root: &Path, output: &Path) {
    let (root, output) = (root.to_path_buf(), output.to_path_buf());
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(drive(&root, &output))
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn drive(root: &Path, output: &Path) {
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    // Cases arrive only inside their owning design (pherolang CM1, issue
    // #872 B1): the `.ddd` files carry `case "…";` members.
    let ddd_files = vec![root.join("lending.ddd"), root.join("support.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.join("domains.toml"),
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files: &ddd_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(root.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("the case fixture generates");
}

/// Assemble the scratch crate and return its root.
#[expect(clippy::too_many_lines, reason = "a fixture written out as data")]
async fn scratch_crate() -> (TempDir, PathBuf) {
    let fixture_root = tempfile::tempdir().unwrap();
    copy_fixture(fixture_root.path());
    let cases_dir = emit_cases(fixture_root.path()).await;

    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir_all(src.join("cases/definitions")).unwrap();
    std::fs::create_dir_all(src.join("cases/decisions")).unwrap();
    // Every emitted module of the case plane, verbatim: the runtime, the
    // Postgres store, the API (issue #874 — authz, store seam, routes) and
    // the executor plane (issue #875 — executor, dispatcher, outbox,
    // decisions) and the events plane (issue #876 — triggers consumer,
    // emissions), except `operations.rs`, the one app-side seam (it calls
    // the whole app's `{op}_exec` handlers), which the scratch crate stubs.
    for module in [
        "mod.rs",
        "repository.rs",
        "pool.rs",
        "authz.rs",
        // The two Cedar policy sets the gate embeds (issue #877).
        "actor_policies.cedar",
        "case_policies.cedar",
        "store.rs",
        "routes.rs",
        "executor.rs",
        "dispatch.rs",
        "outbox.rs",
        "decisions.rs",
        "events.rs",
        // The timer worker (issue #878).
        "timers.rs",
    ] {
        std::fs::copy(cases_dir.join(module), src.join("cases").join(module))
            .unwrap_or_else(|e| panic!("cases/{module} must be emitted: {e}"));
    }
    // The rules its workers share with the app's other background jobs.
    std::fs::copy(cases_dir.with_file_name("jobs.rs"), src.join("jobs.rs")).unwrap();
    for dir in ["definitions", "decisions", "migrations"] {
        std::fs::create_dir_all(src.join("cases").join(dir)).unwrap();
        for entry in std::fs::read_dir(cases_dir.join(dir)).unwrap().flatten() {
            let path = entry.path();
            std::fs::copy(
                &path,
                src.join("cases").join(dir).join(path.file_name().unwrap()),
            )
            .unwrap();
        }
    }
    // The generator permits every collected timer; revoking one exercises the
    // denied leg (a stale or narrowed policy).
    case_runtime_support::revoke_timer_permit(&src.join("cases"), "UnpermittedTimer");
    std::fs::write(
        src.join("cases/operations.rs"),
        r#"//! Scratch stub of the app-side operation seam (the emitted module calls
//! the whole app's `{op}_exec` handlers): every call succeeds.

use super::executor::{InvocationPrincipal, OperationCall, OperationFailure, OperationTarget};
use crate::app_state::AppState;

pub async fn invoke(
    _state: &AppState,
    _principal: &InvocationPrincipal,
    _target: &OperationTarget,
    _call: OperationCall,
) -> Result<(), OperationFailure> {
    Ok(())
}
"#,
    )
    .unwrap();

    // The emitted module's only app-side import: the AppState slot.
    std::fs::write(
        src.join("app_state.rs"),
        r#"//! Scratch stub for the case-runtime compile pin.

#[derive(Clone)]
pub struct AppState {
    pub case_runtime: Option<std::sync::Arc<crate::cases::CaseRuntime>>,
}
"#,
    )
    .unwrap();
    // PIN STUB: the auth extension object (the real module is
    // `scaffold/middleware.tera`; `ApiKeyInfo = AuthInfo` carries these).
    std::fs::write(
        src.join("middleware.rs"),
        r#"//! PIN STUB — see scaffold/middleware.tera for the real module.

#[derive(Clone, Debug)]
pub struct ApiKeyInfo {
    pub organization_id: uuid::Uuid,
    pub api_key_id: uuid::Uuid,
    pub user_id: uuid::Uuid,
    pub role: String,
}
"#,
    )
    .unwrap();
    // The REAL error envelope (`scaffold/error.tera`; the gateway variant
    // drops only the sea_orm/tokio-postgres classifier the routes never
    // call), so the 403/404/409 mapping compiles against the real AppError.
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[])
        .expect("template engine");
    let error_rs = codegraph_generate::render_template_with_project(
        &tera,
        "scaffold/error.tera",
        &serde_json::json!({ "is_gateway": true }),
        &codegraph_generate::ProjectConfig::default(),
    )
    .expect("scaffold/error.tera");
    std::fs::write(src.join("error.rs"), error_rs).unwrap();
    // The OpenAPI registration `api/openapi_{all,domain}.tera` emit for the
    // case API (issue #874), compiled against the REAL routes module.
    std::fs::write(src.join("openapi_probe.rs"), OPENAPI_PROBE).unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod app_state;\npub mod cases;\npub mod error;\npub mod jobs;\npub mod middleware;\n\
         pub mod openapi_probe;\npub mod synthetic;\n",
    )
    .unwrap();

    std::fs::write(
        root.path().join("Cargo.toml"),
        format!(
            "[package]\nname = \"case_runtime_plane\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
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
             tokio = {{ version = \"1\", features = [\"rt-multi-thread\", \"macros\", \"sync\", \"time\"] }}\n\
             axum = \"0.8\"\n\
             utoipa = {{ version = \"6\", features = [\"axum_extras\", \"chrono\", \"uuid\"] }}\n\
             cedar-policy = \"{CEDAR_REQ}\"\n\
             phero-ir = {{ git = \"https://github.com/yestechgroup/pherolang.git\", rev = \"{PHERO_REV}\" }}\n\
             phero-backend-dmn = {{ git = \"https://github.com/yestechgroup/pherolang.git\", rev = \"{PHERO_REV}\" }}\n"
        ),
    )
    .unwrap();

    std::fs::create_dir_all(root.path().join("tests")).unwrap();
    // The executor plane's behaviour (issue #875): a service task launches
    // and completes only when settled with its op's success, a declared
    // `throws` code faults it with the declared name, and a decision task
    // writes its evaluated outcome to the case file.
    std::fs::copy(
        fixture_dir().join("execute_tasks.rs"),
        root.path().join("tests/execute_tasks.rs"),
    )
    .unwrap();
    // A task launched through the case API records its launcher (#875 x #874).
    std::fs::copy(
        fixture_dir().join("launcher_tasks.rs"),
        root.path().join("tests/launcher_tasks.rs"),
    )
    .unwrap();
    // The timer worker over the real engine + Cedar (issue #878).
    std::fs::copy(
        fixture_dir().join("fire_timers.rs"),
        root.path().join("tests/fire_timers.rs"),
    )
    .unwrap();
    std::fs::write(root.path().join("tests/case_api.rs"), CASE_API_TEST).unwrap();
    // The derived scenario tests (issue #880), emitted at the app root's
    // `tests/case_scenarios.rs` and run here verbatim but for the one line
    // naming the app's library crate.
    std::fs::write(
        root.path().join("tests/case_scenarios.rs"),
        scenario_tests_for_scratch(&cases_dir),
    )
    .unwrap();
    // The synthetic definition (issue #880 review): every derivation shape
    // the fixture cases do not carry, rendered by the SAME generator and run
    // by the SAME emitted driver over the real engine (a shim stands in for
    // the generated `CaseRuntime`, which embeds only the generated cases).
    let synthetic = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/case_scenarios/synthetic.case.json"),
    )
    .unwrap();
    std::fs::write(src.join("synthetic.case.json"), &synthetic).unwrap();
    std::fs::write(src.join("synthetic.rs"), SYNTHETIC_SHIM).unwrap();
    let derived = codegraph_generate::cases::case_scenarios("Synthetic", &synthetic)
        .expect("the synthetic scenarios derive");
    std::fs::write(
        root.path().join("tests/synthetic_scenarios.rs"),
        codegraph_generate::cases::case_scenarios_module(
            &tera,
            "case_runtime_plane::synthetic",
            &[derived],
        )
        .expect("the synthetic scenarios render"),
    )
    .unwrap();
    std::fs::write(root.path().join("tests/case_events.rs"), CASE_EVENTS_TEST).unwrap();
    // Versioning + audit (issues #881, #879): two definition versions side
    // by side, the declared migration hook, and the admin endpoints.
    std::fs::copy(
        fixture_dir().join("case_versions.rs"),
        root.path().join("tests/case_versions.rs"),
    )
    .unwrap();
    // The Cedar case gate over the real engine (issue #877): every denied
    // path and its admitted twin.
    std::fs::copy(
        fixture_dir().join("cedar_authz.rs"),
        root.path().join("tests/cedar_authz.rs"),
    )
    .unwrap();
    std::fs::write(
        root.path().join("tests/start_cases.rs"),
        r#"//! The generated-project contract (issue #873): the embedded `lending`
//! and `support` cases LOAD (definitions validate) and START (the engine
//! runs to quiescence and persists through the repository port).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use case_runtime_plane::cases::CaseRuntime;
use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseRepository, RepoError};

#[derive(Default)]
struct InMemory {
    cases: Mutex<BTreeMap<String, (CaseInstance, u64)>>,
}

impl CaseRepository for InMemory {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self
            .cases
            .lock()
            .unwrap()
            .get(&case_id.0)
            .map(|(case, _)| case.clone()))
    }

    fn save(&self, case: &CaseInstance, expected: Option<u64>) -> Result<(), RepoError> {
        let mut cases = self.cases.lock().unwrap();
        match (expected, cases.get(&case.id.0).map(|(_, sequence)| *sequence)) {
            (None, None) => {
                cases.insert(case.id.0.clone(), (case.clone(), case.history().len() as u64));
                Ok(())
            }
            (None, Some(_)) => Err(RepoError::AlreadyExists {
                case_id: case.id.to_string(),
            }),
            (Some(_), None) => Err(RepoError::NotFound {
                case_id: case.id.to_string(),
            }),
            (Some(expected), Some(actual)) if expected != actual => Err(RepoError::Conflict {
                case_id: case.id.to_string(),
                expected: Some(expected),
                actual: Some(actual),
            }),
            (Some(_), Some(_)) => {
                cases.insert(case.id.0.clone(), (case.clone(), case.history().len() as u64));
                Ok(())
            }
        }
    }

    fn delete(&self, case_id: &CaseId) -> Result<bool, RepoError> {
        Ok(self.cases.lock().unwrap().remove(&case_id.0).is_some())
    }

    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        Ok(self
            .cases
            .lock()
            .unwrap()
            .keys()
            .map(|id| CaseId::new(id.clone()))
            .collect())
    }
}

#[test]
fn lending_and_support_cases_load_and_start() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions load and validate");
    // Both cases embedded; CommercialLoan carries its v1 AND v2 definitions
    // (the scratch generation ran twice, issue #881) — one latest per case.
    assert_eq!(runtime.definitions().len(), 3, "every deployed version embedded");
    assert_eq!(runtime.definitions().iter().filter(|d| d.latest).count(), 2);

    for (case_name, expected_items) in [("CommercialLoan", 4usize), ("RefundDesk", 6usize)] {
        assert!(
            runtime.definition_version(case_name).is_some(),
            "{case_name} carries a definition version"
        );
        let repository: Arc<dyn CaseRepository> = Arc::new(InMemory::default());
        let service = runtime
            .service_with(case_name, repository)
            .unwrap_or_else(|error| panic!("{case_name} service: {error}"));
        let case_id = CaseId::new(format!("{case_name}-1"));
        let update = service
            .start_case(case_id, chrono::Utc::now())
            .unwrap_or_else(|error| panic!("{case_name} must start: {error}"));
        assert!(
            !update.events.is_empty(),
            "{case_name} start records at least the case-started event"
        );
        assert!(
            update.case.plan_items.len() >= expected_items,
            "{case_name} instantiates its containment tree ({} items)",
            update.case.plan_items.len()
        );
    }
}
"#,
    )
    .unwrap();
    (root, cases_dir)
}

#[tokio::test]
async fn emitted_case_plane_compiles_and_the_cases_start() {
    let (root, _cases_dir) = scratch_crate().await;
    let scenarios = std::fs::read_to_string(root.path().join("tests/case_scenarios.rs")).unwrap();
    let mut scenario_names = scenario_test_names(&scenarios);
    let synthetic =
        std::fs::read_to_string(root.path().join("tests/synthetic_scenarios.rs")).unwrap();
    let synthetic_names = scenario_test_names(&synthetic);
    assert!(
        synthetic_names.len() == 9,
        "every synthetic shape derives a scenario: {synthetic_names:?}"
    );
    scenario_names.extend(synthetic_names);
    let target = std::env::temp_dir().join("case-runtime-compile-target");
    let mut cmd = Command::new("cargo");
    cmd.arg("test")
        .arg("--manifest-path")
        .arg(root.path().join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", &target)
        .env("CARGO_TERM_COLOR", "never");
    let out = cmd.output().expect("cargo test must run");
    assert!(
        out.status.success(),
        "the emitted case plane must compile and start its cases:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    // Non-vacuous: the case API drive (issue #874) ran, not just compiled.
    let stdout = String::from_utf8_lossy(&out.stdout);
    for test in [
        "lending_and_support_cases_load_and_start ... ok",
        "start_claim_complete_and_the_illegal_repeat ... ok",
        "a_session_without_the_capability_is_forbidden ... ok",
        "a_conditional_grant_is_evaluated_over_the_start_case_file ... ok",
        "the_start_body_seeds_the_case_file_and_discretionary_items_plan ... ok",
        "the_trigger_message_and_the_case_file_value ... ok",
        // The Cedar plane (issue #877), evaluated by the real engine.
        "the_embedded_policy_set_parses_and_carries_both_layers ... ok",
        "an_unheld_capability_is_denied ... ok",
        "a_grant_when_is_evaluated_over_the_bound_record ... ok",
        "the_wrong_role_is_denied ... ok",
        "never_both_denies_a_session_holding_both_sides ... ok",
        "separation_of_duties_is_enforced_across_the_instance_history ... ok",
        "the_system_principal_has_only_its_enumerated_permits ... ok",
        "the_layers_evaluate_against_separate_policy_sets ... ok",
        "a_users_own_api_key_is_the_same_principal ... ok",
        "a_launcher_exercise_is_checked_against_the_history ... ok",
        "a_history_that_moved_after_the_decision_answers_409 ... ok",
        // Versioning + audit (issues #881, #879).
        "two_definition_versions_run_side_by_side ... ok",
        "the_declared_migration_maps_a_pinned_instance_onto_the_latest ... ok",
        "the_admin_endpoints_need_the_case_admin_capability ... ok",
        "a_pinned_v1_instance_keeps_its_removed_items ... ok",
        "a_pinned_v1_instance_fires_its_timer_on_v1 ... ok",
        // The timer worker (issue #878).
        "the_authored_timers_are_the_embedded_timer_table ... ok",
        "a_timer_is_not_fired_before_its_deadline ... ok",
        "a_due_timer_fires_as_the_system_principal_and_cascades ... ok",
        "a_timer_without_a_system_permit_is_denied_and_stays_armed ... ok",
        "one_failing_timer_does_not_block_its_sibling ... ok",
    ] {
        assert!(stdout.contains(test), "`{test}` must run:\n{stdout}");
    }
    // The derived scenarios (issue #880) RAN and passed — every one the
    // emitted file declares, and there are scenarios of every kind.
    for kind in [
        "_required_",
        "_milestone_",
        "_when_holds",
        "_when_fails",
        "_discretionary_",
    ] {
        assert!(
            scenario_names.iter().any(|name| name.contains(kind)),
            "a `{kind}` scenario must be derived: {scenario_names:?}"
        );
    }
    for name in &scenario_names {
        let ran = format!("{name} ... ok");
        assert!(
            stdout.contains(&ran),
            "scenario `{name}` must run and pass:\n{stdout}"
        );
    }
}

/// The synthetic scenario shim (issue #880 review): the `cases::CaseRuntime`
/// surface the emitted scenario driver calls, building the real engine from
/// the synthetic definition.
const SYNTHETIC_SHIM: &str = r#"//! Scratch shim: the generated `CaseRuntime` surface over the synthetic
//! definition (`tests/fixtures/case_scenarios/synthetic.case.json`).

pub mod cases {
    use std::sync::Arc;

    use cmmn_engine::{CaseEngine, CaseRepository, CaseService};

    const DEFINITION: &str = include_str!("synthetic.case.json");

    pub struct CaseRuntime;

    impl CaseRuntime {
        pub fn new(_database_url: &str) -> Result<Self, String> {
            Ok(Self)
        }

        pub fn service_with(
            &self,
            case: &str,
            repository: Arc<dyn CaseRepository>,
        ) -> Result<CaseService, String> {
            if case != "Synthetic" {
                return Err(format!("unknown case `{case}`"));
            }
            let model = cmmn_json::deserialize_case_definition(DEFINITION)
                .map_err(|error| error.to_string())?;
            let engine = CaseEngine::new(model).map_err(|error| error.to_string())?;
            Ok(CaseService::new(engine, repository))
        }
    }
}
"#;

/// The emitted `tests/case_scenarios.rs` (issue #880) with its one
/// `use <lib_name> as app;` line pointed at the scratch crate.
fn scenario_tests_for_scratch(cases_dir: &Path) -> String {
    let app_root = cases_dir
        .parent()
        .and_then(Path::parent)
        .expect("cases/ sits under the app's src/");
    let emitted = std::fs::read_to_string(app_root.join("tests/case_scenarios.rs"))
        .expect("tests/case_scenarios.rs must be emitted at the app root");
    let mut rewritten = 0;
    let lines: Vec<String> = emitted
        .lines()
        .map(|line| {
            if line.starts_with("use ") && line.ends_with(" as app;") {
                rewritten += 1;
                "use case_runtime_plane as app;".to_string()
            } else {
                line.to_string()
            }
        })
        .collect();
    assert_eq!(rewritten, 1, "exactly one crate-naming line");
    lines.join("\n") + "\n"
}

/// The scenario test names the emitted file declares.
fn scenario_test_names(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut test_attr = false;
    for line in source.lines() {
        if line.trim() == "#[test]" {
            test_attr = true;
        } else if test_attr {
            if let Some(rest) = line.strip_prefix("fn ") {
                names.push(rest.split('(').next().unwrap_or_default().to_string());
            }
            test_attr = false;
        }
    }
    names
}

/// The case API's OpenAPI registration (issue #874) — the paths and schemas
/// `api/openapi_all.tera` / `api/openapi_domain.tera` register, compiled
/// against the REAL routes module (a renamed handler or schema fails E0433).
const OPENAPI_PROBE: &str = r#"//! Issue #874 pin: the case API's OpenAPI registration resolves.

#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        crate::cases::routes::start_case,
        crate::cases::routes::read_case,
        crate::cases::routes::case_history,
        crate::cases::routes::worklist,
        crate::cases::routes::item_action,
        crate::cases::routes::plan_discretionary,
        crate::cases::routes::stuck_cases,
        crate::cases::routes::inspect_sentry,
    ),
    components(schemas(
        crate::cases::routes::StartCaseRequest,
        crate::cases::routes::CaseView,
        crate::cases::routes::CaseItemView,
        crate::cases::routes::CaseMilestoneView,
        crate::cases::routes::WorkItemView,
        crate::cases::routes::CaseHistoryEntry,
        crate::cases::routes::CaseResponse,
        crate::cases::routes::WorklistResponse,
        crate::cases::routes::CaseHistoryResponse,
        crate::cases::routes::CaseAuditEntry,
        crate::cases::routes::StuckCaseView,
        crate::cases::routes::StuckCasesResponse,
        crate::cases::routes::SentryGuardView,
        crate::cases::routes::SentryWatchView,
        crate::cases::routes::SentryInspection,
        crate::cases::routes::SentryResponse,
        crate::error::ErrorResponse,
        crate::error::ErrorBody,
        crate::error::FieldError,
    ))
)]
pub struct OpenApiProbe;

/// The router assembles (every handler satisfies axum's `Handler` bound).
pub fn router() -> axum::Router<crate::app_state::AppState> {
    crate::cases::routes::case_routes()
}
"#;

/// The case API driven end to end over an in-memory store (issue #874):
/// the EMITTED `*_on` operations behind the routes, the emitted gate, the
/// real engines — start → activate → worklist → claim → start → complete →
/// the illegal repeat (409), the claim another session holds (409), unknown
/// instance/item/action (404), a capability denial (403), the start body's
/// case file, and discretionary planning.
const CASE_API_TEST: &str = r##"//! Issue #874: the emitted case API over an in-memory store.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use case_runtime_plane::cases::routes::{
    case_history_on, item_action_on, plan_discretionary_on, read_case_on, start_case_on,
    worklist_on, CaseContext, CaseView,
};
use case_runtime_plane::cases::store::{CaseStamp, CaseStore, ClaimOutcome, HistoryRow, WorkRow};
use case_runtime_plane::cases::CaseRuntime;
use case_runtime_plane::middleware::ApiKeyInfo;
use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseRepository, RepoError};
use uuid::Uuid;

#[derive(Default)]
struct Cases {
    cases: Mutex<BTreeMap<String, CaseInstance>>,
    saves: Mutex<usize>,
}

impl CaseRepository for Cases {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        Ok(self.cases.lock().unwrap().get(&case_id.0).cloned())
    }

    fn save(&self, case: &CaseInstance, expected: Option<u64>) -> Result<(), RepoError> {
        *self.saves.lock().unwrap() += 1;
        let mut cases = self.cases.lock().unwrap();
        let stored = cases.get(&case.id.0).map(|stored| stored.history().len() as u64);
        match (expected, stored) {
            (None, Some(_)) => Err(RepoError::AlreadyExists { case_id: case.id.to_string() }),
            (Some(_), None) => Err(RepoError::NotFound { case_id: case.id.to_string() }),
            (Some(expected), Some(actual)) if expected != actual => Err(RepoError::Conflict {
                case_id: case.id.to_string(),
                expected: Some(expected),
                actual: Some(actual),
            }),
            _ => {
                cases.insert(case.id.0.clone(), case.clone());
                Ok(())
            }
        }
    }

    fn delete(&self, case_id: &CaseId) -> Result<bool, RepoError> {
        Ok(self.cases.lock().unwrap().remove(&case_id.0).is_some())
    }

    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        Ok(self.cases.lock().unwrap().keys().map(|id| CaseId::new(id.clone())).collect())
    }
}

#[derive(Default)]
struct Store {
    cases: Arc<Cases>,
    claims: Mutex<BTreeMap<(Uuid, String), String>>,
    stamps: Mutex<Vec<CaseStamp>>,
    /// Runs once on the next history read — a concurrent save landing
    /// between the gate's decision and the write (issue #877).
    interfere: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The definition pins the start route records (issue #881: a case
    /// with several deployed versions needs every instance pinned).
    pins: Mutex<BTreeMap<Uuid, String>>,
}

impl CaseStore for Store {
    fn record_pin(&self, _: Uuid, instance: Uuid, version: &str) -> Result<(), RepoError> {
        self.pins.lock().unwrap().insert(instance, version.to_string());
        Ok(())
    }

    fn pinned_version(&self, _: Uuid, instance: Uuid) -> Result<Option<String>, RepoError> {
        Ok(self.pins.lock().unwrap().get(&instance).cloned())
    }

    fn repository(&self, _org: Uuid, stamp: Option<CaseStamp>) -> Arc<dyn CaseRepository> {
        if let Some(stamp) = stamp {
            self.stamps.lock().unwrap().push(stamp);
        }
        self.cases.clone()
    }

    fn upsert_definition(&self, _: Uuid, _: &str, _: &str, _: &str) -> Result<(), RepoError> {
        Ok(())
    }

    fn claim(&self, _: Uuid, instance: Uuid, item: &str, actor: &str) -> Result<ClaimOutcome, RepoError> {
        let cases = self.cases.cases.lock().unwrap();
        let Some(case) = cases.get(&instance.to_string()) else {
            return Ok(ClaimOutcome::Missing);
        };
        let Some(plan_item) = case.plan_items.values().find(|p| p.id.0 == item) else {
            return Ok(ClaimOutcome::Missing);
        };
        let state = format!("{:?}", plan_item.state());
        let mut claims = self.claims.lock().unwrap();
        match claims.get(&(instance, item.to_string())) {
            Some(holder) if holder != actor => Ok(ClaimOutcome::HeldBy(holder.clone())),
            _ if state != "Enabled" && state != "Active" => Ok(ClaimOutcome::NotClaimable(state)),
            _ => {
                claims.insert((instance, item.to_string()), actor.to_string());
                Ok(ClaimOutcome::Claimed)
            }
        }
    }

    fn claims(&self, _: Uuid, instance: Uuid) -> Result<BTreeMap<String, String>, RepoError> {
        Ok(self
            .claims
            .lock()
            .unwrap()
            .iter()
            .filter(|((id, _), _)| *id == instance)
            .map(|((_, item), holder)| (item.clone(), holder.clone()))
            .collect())
    }

    fn worklist(&self, _: Uuid) -> Result<Vec<WorkRow>, RepoError> {
        let cases = self.cases.cases.lock().unwrap();
        let claims = self.claims.lock().unwrap();
        let mut rows = Vec::new();
        for case in cases.values() {
            let instance_id = Uuid::parse_str(&case.id.0).unwrap();
            for plan_item in case.plan_items.values() {
                let state = format!("{:?}", plan_item.state());
                if state == "Enabled" || state == "Active" {
                    rows.push(WorkRow {
                        instance_id,
                        case_name: case.definition_id.0.clone(),
                        item_instance: plan_item.id.0.clone(),
                        item: plan_item.definition_id.0.clone(),
                        state,
                        claimed_by: claims.get(&(instance_id, plan_item.id.0.clone())).cloned(),
                    });
                }
            }
        }
        Ok(rows)
    }

    fn history(&self, _: Uuid, instance: Uuid) -> Result<Vec<HistoryRow>, RepoError> {
        let hook = self.interfere.lock().unwrap().take();
        if let Some(hook) = hook {
            hook();
        }
        let cases = self.cases.cases.lock().unwrap();
        Ok(cases
            .get(&instance.to_string())
            .map(|case| {
                case.history()
                    .iter()
                    .map(|record| HistoryRow {
                        sequence: record.sequence as i64,
                        event_type: "event".to_string(),
                        occurred_at: record.timestamp,
                        actor: None,
                        action: None,
                        detail: serde_json::to_value(&record.event).unwrap(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }
}

fn session(role: &str) -> ApiKeyInfo {
    ApiKeyInfo {
        organization_id: Uuid::nil(),
        api_key_id: if role == "api_key" { Uuid::new_v4() } else { Uuid::nil() },
        user_id: Uuid::new_v4(),
        role: role.to_string(),
    }
}

fn state_of(view: &CaseView, item: &str) -> String {
    view.items
        .iter()
        .find(|i| i.item == item)
        .map(|i| i.state.clone())
        .unwrap_or_else(|| panic!("no item {item} in {:?}", view.items))
}

#[test]
fn start_claim_complete_and_the_illegal_repeat() {
    let runtime = CaseRuntime::new("postgres://unused").expect("definitions validate");
    let store = Store::default();
    let me = session("api_key");
    let other = session("api_key");
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &me };
    let theirs = CaseContext { runtime: &runtime, store: &store, info: &other };

    let started = start_case_on(&ctx, "CommercialLoan", b"").expect("start");
    assert_eq!(started.state, "Active");
    assert_eq!(state_of(&started, "Intake"), "Enabled", "manual activation default");
    let id = Uuid::parse_str(&started.id).unwrap();
    assert_eq!(read_case_on(&ctx, "CommercialLoan", id).unwrap().id, started.id);

    let activated = item_action_on(&ctx, "CommercialLoan", id, "Intake", "activate").unwrap();
    assert_eq!(state_of(&activated, "Intake"), "Active");
    assert_eq!(state_of(&activated, "VerifyBorrower"), "Enabled");

    let work = worklist_on(&ctx).unwrap();
    assert!(work.iter().any(|w| w.item == "VerifyBorrower" && w.case_id == started.id));

    let claimed = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "claim").unwrap();
    let holder = claimed
        .items
        .iter()
        .find(|i| i.item == "VerifyBorrower")
        .and_then(|i| i.claimed_by.clone());
    assert_eq!(holder, Some(ctx.actor()));
    let held = item_action_on(&theirs, "CommercialLoan", id, "VerifyBorrower", "claim").unwrap_err();
    assert_eq!(held.status, StatusCode::CONFLICT, "another session holds the claim");
    let held = item_action_on(&theirs, "CommercialLoan", id, "VerifyBorrower", "start").unwrap_err();
    assert_eq!(held.status, StatusCode::CONFLICT);

    let started_item = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "start").unwrap();
    assert_eq!(state_of(&started_item, "VerifyBorrower"), "Active");
    let completed = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "complete").unwrap();
    assert_eq!(state_of(&completed, "VerifyBorrower"), "Completed");
    assert!(completed.milestones.iter().any(|m| m.item == "ApplicationReady"));
    let repeat = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "complete").unwrap_err();
    assert_eq!(repeat.status, StatusCode::CONFLICT, "illegal repeat: {}", repeat.message);

    assert_eq!(read_case_on(&ctx, "CommercialLoan", Uuid::nil()).unwrap_err().status, StatusCode::NOT_FOUND);
    assert_eq!(item_action_on(&ctx, "CommercialLoan", id, "Nope", "complete").unwrap_err().status, StatusCode::NOT_FOUND);
    assert_eq!(item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "bogus").unwrap_err().status, StatusCode::NOT_FOUND);
    assert_eq!(start_case_on(&ctx, "NoSuchCase", b"").unwrap_err().status, StatusCode::NOT_FOUND);

    assert!(!case_history_on(&ctx, "CommercialLoan", id).unwrap().is_empty());
    let actions: Vec<String> = store.stamps.lock().unwrap().iter().map(|s| s.action.clone()).collect();
    for verb in ["start_case", "activate", "start", "complete"] {
        assert!(actions.iter().any(|a| a == verb), "{verb} stamped: {actions:?}");
    }
}

#[test]
fn a_session_without_the_capability_is_forbidden() {
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    // `employee` maps to no support actor: it holds no `RaiseRefund`.
    let info = session("employee");
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &info };
    assert_eq!(start_case_on(&ctx, "RefundDesk", b"").unwrap_err().status, StatusCode::FORBIDDEN);
}

#[test]
fn a_conditional_grant_is_evaluated_over_the_start_case_file() {
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    // `manager` -> `Manager extends Agent`: it holds `RaiseRefund` through
    // Agent's `when (refundCents > 0 && refundCents <= 5000)` grant, which
    // the Cedar gate evaluates over the seeded ticket (#877).
    let info = session("manager");
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &info };
    // No ticket: nothing to evaluate the condition over -- fail closed.
    let denied = start_case_on(&ctx, "RefundDesk", b"").unwrap_err();
    assert_eq!(denied.status, StatusCode::FORBIDDEN);
    assert!(denied.message.contains("RaiseRefund"), "{}", denied.message);
    assert!(denied.message.contains("conditional grant (when)"), "{}", denied.message);
    // The condition is false over the seeded ticket.
    let zero = br#"{"case_file": {"ticket": {"ticketNo": "T-0", "title": "Broken", "internal": false, "refundCents": 0, "state": "open", "needsRefund": false}}}"#;
    assert_eq!(start_case_on(&ctx, "RefundDesk", zero).unwrap_err().status, StatusCode::FORBIDDEN);
    // ...and true.
    let body = br#"{"case_file": {"ticket": {"ticketNo": "T-1", "title": "Broken", "internal": false, "refundCents": 100, "state": "open", "needsRefund": true}}}"#;
    let started = start_case_on(&ctx, "RefundDesk", body).expect("the grant's condition holds");
    assert_eq!(started.state, "Active");
}

#[test]
fn the_start_body_seeds_the_case_file_and_discretionary_items_plan() {
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    let info = session("api_key");
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &info };
    let unknown = start_case_on(&ctx, "RefundDesk", br#"{"case_file": {"nope": 1}}"#).unwrap_err();
    assert_eq!(unknown.status, StatusCode::UNPROCESSABLE_ENTITY);
    let body = br#"{"case_file": {"ticket": {"ticketNo": "T-1", "title": "Broken", "internal": false, "refundCents": 100, "state": "open", "needsRefund": true}}}"#;
    let started = start_case_on(&ctx, "RefundDesk", body).expect("start with a ticket");
    assert!(started.case_file.contains_key("ticket"));
    // ATOMIC start: the case and its seeded case file land in ONE save.
    assert_eq!(*store.cases.saves.lock().unwrap(), 1, "one create-style save");
    let id = Uuid::parse_str(&started.id).unwrap();
    // Before the Assessment stage is active nothing can be planned (409).
    let early = plan_discretionary_on(&ctx, "RefundDesk", id, "Escalate").unwrap_err();
    assert_eq!(early.status, StatusCode::CONFLICT, "{}", early.message);
    assert_eq!(state_of(&started, "Assessment"), "Enabled");
    item_action_on(&ctx, "RefundDesk", id, "Assessment", "activate").unwrap();
    let planned = plan_discretionary_on(&ctx, "RefundDesk", id, "Escalate").expect("plan");
    assert!(planned.items.iter().any(|i| i.item == "Escalate"));
    // A non-discretionary item is not planned.
    assert_eq!(plan_discretionary_on(&ctx, "RefundDesk", id, "ReviewTicket").unwrap_err().status, StatusCode::NOT_FOUND);
}

/// Issue #877: the gate decides over snapshot S0; a concurrent save moves
/// the history before the write; the write compare-and-swaps on S0's
/// history length and answers 409 — never acting on a stale authorization.
#[test]
fn a_history_that_moved_after_the_decision_answers_409() {
    let runtime = CaseRuntime::new("postgres://unused").unwrap();
    let store = Store::default();
    let info = session("api_key");
    let ctx = CaseContext { runtime: &runtime, store: &store, info: &info };
    let started = start_case_on(&ctx, "CommercialLoan", b"").unwrap();
    let id = Uuid::parse_str(&started.id).unwrap();
    item_action_on(&ctx, "CommercialLoan", id, "Intake", "activate").unwrap();
    let cases = store.cases.clone();
    *store.interfere.lock().unwrap() = Some(Box::new(move || {
        let other = CaseRuntime::new("postgres://unused").unwrap();
        let service = other.service_with("CommercialLoan", cases.clone()).unwrap();
        // An unrelated case-file write: the raced action itself stays
        // legal on the fresh history, so ONLY the stale-snapshot check
        // (not a lifecycle refusal) can answer 409.
        service
            .apply_case(
                &CaseId::new(id.to_string()),
                cmmn_engine::CaseAction::CaseFileCreate(
                    cmmn_core::ids::CaseFileItemId::new("borrower"),
                    Some(serde_json::json!({"name": "Acme"})),
                ),
                chrono::Utc::now(),
            )
            .expect("the concurrent save lands");
    }));
    let raced = item_action_on(&ctx, "CommercialLoan", id, "VerifyBorrower", "start").unwrap_err();
    assert_eq!(raced.status, StatusCode::CONFLICT, "{}", raced.message);
}
"##;

/// The case events plane (issue #876): the trigger statement the command
/// plane runs, the case-file value the consumer applies, and the emitted
/// trigger/emission tables.
const CASE_EVENTS_TEST: &str = r##"//! Issue #876: the emitted events plane's pure surface.

use case_runtime_plane::cases::events::{
    aggregate_change_sql, case_file_value, AggregateChange, EMISSIONS, EVENTS_QUEUE, TRIGGERS,
};
use uuid::Uuid;

#[test]
fn the_trigger_message_and_the_case_file_value() {
    let id = Uuid::new_v4();
    let org = Uuid::new_v4();
    let sql = aggregate_change_sql("Ticket", id, org);
    assert!(sql.starts_with(&format!("SELECT pgmq.send('{EVENTS_QUEUE}', jsonb_build_object(")), "{sql}");
    assert!(sql.contains(&format!("'id', '{id}', 'tenant_id', '{org}'")), "{sql}");
    assert!(sql.contains("to_jsonb(t) -> 'updated_at' FROM \"support\".\"ticket\" t"), "{sql}");
    assert!(!sql.contains("'value'"), "identity + version only: {sql}");
    let change: AggregateChange = serde_json::from_value(serde_json::json!({
        "aggregate": "Ticket", "id": id, "tenant_id": org,
        "version": "2026-11-30T20:24:42.765123+00:00"
    }))
    .expect("the message parses");
    assert!(change.version.is_some());
    let ticket = TRIGGERS.iter().find(|t| t.aggregate == "Ticket").expect("Ticket observed");
    assert!(ticket.items.iter().any(|i| i.case == "RefundDesk" && i.item == "ticket"));
    let row = serde_json::json!({
        "id": id, "ticket_no": "T-1", "refund_cents": 5, "state": "Resolved",
        "assignee_id": "u-1", "platform_organization_id": org, "deleted_at": null
    });
    let file = case_file_value(ticket, &row, id);
    assert_eq!(file["ticketNo"], "T-1");
    assert_eq!(file["refundCents"], 5);
    assert_eq!(file["state"], "Resolved");
    assert_eq!(file["assignee"], "u-1");
    assert_eq!(file["id"], id.to_string());
    assert!(file.get("platform_organization_id").is_none(), "only stored features");
    // The Cedar case gate (#877) admits the System principal's
    // case-file update on EVERY item the consumer observes (otherwise its
    // deliveries would dead-letter), and denies an item no design holds by
    // identity — the denial `apply_as_system` dead-letters.
    use case_runtime_plane::cases::authz::{authorize_system, SystemAction};
    for trigger in TRIGGERS {
        for item in trigger.items {
            authorize_system(SystemAction::CaseFileUpdate, item.case, item.item)
                .unwrap_or_else(|e| panic!("{}.{} must be admitted: {e}", item.case, item.item));
        }
    }
    let denied = authorize_system(SystemAction::CaseFileUpdate, "RefundDesk", "requested_cents")
        .expect_err("a by-value item is not the System principal's to update");
    assert!(denied.contains("case_file_update"), "{denied}");
    assert!(EMISSIONS.iter().any(|e| e.case == "RefundDesk"
        && e.milestone == Some("RefundSettled")
        && e.event == "RefundApproved"));
}
"##;
