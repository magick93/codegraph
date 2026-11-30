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
const CMMN_REV: &str = "4482fed2d14cb6db31822abe911d9fbbbebbfb80";

/// The pherolang rev the emitted `Cargo.toml` pins for the decision-task
/// dependencies (issue #875; lockstep with `cargo_toml.tera`).
const PHERO_REV: &str = "4168a7aaefde548e2fc3da9ef737f6f607a2fe27";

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

/// Generate the fixture app and return the emitted `cases/` directory.
async fn emit_cases(root: &Path) -> PathBuf {
    case_runtime_support::patch_support_for_generation(root);
    let output = root.join("out");
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    // Cases arrive only inside their owning design (pherolang CM1, issue
    // #872 B1): the `.ddd` files carry `case "…";` members.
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
    .expect("the case fixture generates");
    emitted(&output, "cases/mod.rs")
        .parent()
        .unwrap()
        .to_path_buf()
}

/// Assemble the scratch crate and return its root.
async fn scratch_crate() -> (TempDir, PathBuf) {
    let fixture_root = tempfile::tempdir().unwrap();
    copy_fixture(fixture_root.path());
    let cases_dir = emit_cases(fixture_root.path()).await;

    let root = tempfile::tempdir().unwrap();
    let src = root.path().join("src");
    std::fs::create_dir_all(src.join("cases/definitions")).unwrap();
    std::fs::create_dir_all(src.join("cases/decisions")).unwrap();
    // The emitted plane verbatim (issue #875 added the executor, the
    // dispatcher, the outbox store and the embedded decision models) —
    // except `operations.rs`, the one app-side seam (it calls the generated
    // `{op}_exec` handlers of the whole app), which the scratch crate stubs.
    for file in [
        "mod.rs",
        "repository.rs",
        "executor.rs",
        "dispatch.rs",
        "outbox.rs",
        "decisions.rs",
    ] {
        std::fs::copy(cases_dir.join(file), src.join("cases").join(file))
            .unwrap_or_else(|e| panic!("copy emitted cases/{file}: {e}"));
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
        r#"//! Scratch stub of the app-side operation seam (the emitted module calls
//! the whole app's `{op}_exec` handlers): every call succeeds.

use super::executor::{OperationCall, OperationFailure, OperationTarget};
use crate::app_state::AppState;

pub async fn invoke(
    _state: &AppState,
    _organization_id: uuid::Uuid,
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
    std::fs::write(src.join("lib.rs"), "pub mod app_state;\npub mod cases;\n").unwrap();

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
             tokio = {{ version = \"1\", features = [\"rt-multi-thread\", \"macros\", \"time\"] }}\n\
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
    assert_eq!(runtime.definitions().len(), 2, "both cases embedded");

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
}
