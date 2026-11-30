//! Case task executor wiring (issue #875, epic #872 C3) — node-free pins.
//!
//! A case `service` task calls its `.ddd` operation's extracted
//! `{op}_exec` callable in-process through a transactional outbox (the task
//! completes only after the operation commits); a `decision` task evaluates
//! its embedded `.dmn` service. These pins run the real `driver::run` over
//! the case-runtime fixture and assert the emitted plane: the binding table,
//! the operation calls, the embedded decision model, the outbox store, the
//! dispatcher wiring, and the named pre-generation refusal of an unbindable
//! task. The plane's runtime behaviour (success, declared-error fault,
//! decision outcome written to the case file) is executed by the #551 pin
//! `case_runtime_compile_tests`.

use std::path::{Path, PathBuf};

mod case_runtime_support;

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

async fn run(root: &Path) -> Result<PathBuf, String> {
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
    .map(|_| output)
    .map_err(|error| format!("{error:?}"))
}

fn find(output: &Path, suffix: &str) -> PathBuf {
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

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[tokio::test]
async fn service_and_decision_tasks_bind_to_generated_code() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    case_runtime_support::patch_support_for_generation(root.path());
    let output = run(root.path()).await.expect("the case fixture generates");
    let cases_dir = find(&output, "cases/mod.rs")
        .parent()
        .unwrap()
        .to_path_buf();
    let src_dir = cases_dir.parent().unwrap().to_path_buf();
    let app_dir = src_dir.parent().unwrap().to_path_buf();

    // The binding table: the engine's `processRef` → generated code.
    let executor = read(&cases_dir.join("executor.rs"));
    for needle in [
        "reference: \"support.TicketService.raiseRefund\"",
        "service: \"TicketService\"",
        "operation: \"raiseRefund\"",
        "record_item: \"ticket\"",
        "params: &[(\"ticket\", \"ticket\")]",
        // The declared `throws` vocabulary maps back to the task's fault.
        "declared_errors: &[(\"NOT_FOUND\", \"NotFound\")]",
        "reference: \"RefundDecisions.AssessRefund\"",
        "target: TaskTarget::Decision(DecisionTarget {",
        "inputs: &[\"ticket\", \"helper\", \"requested_cents\"]",
        "outputs: &[\"assessment\"]",
        "reference: \"lending.CreditAssessmentService.assess\"",
        "record_item: \"borrower\"",
        // The async bridge: launched, never run inline.
        "completed: false",
        "TaskCompositionKind::Process",
    ] {
        assert!(
            executor.contains(needle),
            "missing `{needle}` in cases/executor.rs"
        );
    }

    // Each bound operation is called through its extracted `_exec`
    // callable, which the action handler wraps.
    let operations = read(&cases_dir.join("operations.rs"));
    let raise = "_handler::service_op_raise_refund_exec(";
    assert!(operations.contains(raise), "{operations}");
    assert!(
        operations.contains("service_op_assess_exec("),
        "{operations}"
    );
    let handler = read(&find(&output, "api/support/ticket_handler.rs"));
    assert!(handler.contains("pub async fn service_op_raise_refund_exec("));
    assert!(handler.contains("    service_op_raise_refund_exec(state, api_key_info, headers, "));
    assert!(
        operations.contains("crate::api::support::ticket_handler::service_op_raise_refund_exec(")
    );
    assert!(operations.contains("crate::api::lending::borrower_handler::service_op_assess_exec("));

    // The decision model is embedded with its table, pinned to the
    // `invokesRef` contract; the app gains the `.dmn` evaluation deps.
    let decisions = read(&cases_dir.join("decisions.rs"));
    assert!(decisions.contains("include_str!(\"decisions/model_0.dmn.json\")"));
    assert!(decisions.contains(
        "(\"./tables/refund-authority.md\", include_str!(\"decisions/model_0_table_0.md\"))"
    ));
    let model = read(&cases_dir.join("decisions/model_0.dmn.json"));
    assert!(model.contains("RefundDecisions"));
    let table = read(&cases_dir.join("decisions/model_0_table_0.md"));
    assert!(table.contains("requested_cents"));
    let module = read(&cases_dir.join("mod.rs"));
    assert!(module.contains("pub mod decisions;"));
    assert!(module.contains("decisions::validate().map_err(CaseRuntimeError::Decision)?;"));
    let cargo = read(&app_dir.join("Cargo.toml"));
    assert!(
        cargo.contains(
            "phero-backend-dmn = { git = \"https://github.com/yestechgroup/pherolang.git\""
        )
    );

    // The outbox: written inside the store's save; drained by the dispatcher
    // the server spawns.
    let repository = read(&cases_dir.join("repository.rs"));
    assert!(repository.contains("super::outbox::insert_dispatches(&mut tx"));
    let migration = read(&app_dir.join("migrations/024000_case_runtime.sql"));
    assert!(migration.contains("CREATE TABLE IF NOT EXISTS platform.case_task_dispatch"));
    assert!(migration.contains("PRIMARY KEY (instance_id, plan_item_instance)"));
    let server = read(&src_dir.join("server.rs"));
    assert!(server.contains("crate::cases::dispatch::spawn(state.clone())"));
    let dispatch = read(&cases_dir.join("dispatch.rs"));
    assert!(
        dispatch.contains("super::operations::invoke(state, row.tenant_id, &target, call).await")
    );
    assert!(dispatch.contains("super::decisions::evaluate(target.model, target.service, &inputs)"));
}

#[tokio::test]
async fn an_unbindable_service_task_is_a_named_pre_generation_refusal() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    case_runtime_support::patch_support_for_generation(root.path());
    // Undo the signature binding: `raiseRefund` binds only through its
    // capability, whose policy never reaches the graph here.
    let ddd = root.path().join("support.ddd");
    let source = read(&ddd).replace(
        "boolean raiseRefund(Ticket ticket, int cents)",
        "boolean raiseRefund(String ticketNo, int cents)",
    );
    std::fs::write(&ddd, source).unwrap();
    let error = run(root.path())
        .await
        .expect_err("an unbindable case task must refuse the run");
    assert!(error.contains("Validation"), "{error}");
    assert!(
        !root.path().join("out").join("generated").exists()
            || find_opt(&root.path().join("out"), "cases/executor.rs").is_none(),
        "no tree is written for a refused run"
    );
}

fn find_opt(output: &Path, suffix: &str) -> Option<PathBuf> {
    let mut stack = vec![output.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                return Some(path);
            }
        }
    }
    None
}
