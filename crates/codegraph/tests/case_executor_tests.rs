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
        actor_files: &[],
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
        "params: &[]",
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
    // The operation runs AS the recorded launcher (system session only
    // when none was recorded, #877).
    assert!(operations.contains("let session = session(principal);"));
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
    assert!(repository.contains("super::outbox::insert_dispatches("));
    // The launch rows record the stamped launching session (#875 x #874).
    assert!(repository.contains("self.stamp.as_ref().and_then(|stamp| stamp.launcher.as_ref())"));
    let outbox = read(&cases_dir.join("outbox.rs"));
    assert!(
        outbox.contains("launcher_actor, launcher_user_id, launcher_api_key_id, launcher_role")
    );
    let routes = read(&cases_dir.join("routes.rs"));
    assert!(routes.contains("launcher: Some(super::executor::TaskLauncher {"));
    assert!(
        routes.contains(
            ".executing_repository(self.info.organization_id, stamp, Arc::clone(&buffer));"
        )
    );
    let migration = read(&app_dir.join("migrations/024000_case_runtime.sql"));
    assert!(migration.contains("CREATE TABLE IF NOT EXISTS platform.case_task_dispatch"));
    // Keyed on the ACTIVATION, so a re-activation is never dropped.
    assert!(
        migration.contains("PRIMARY KEY (instance_id, plan_item_instance, activation_sequence)")
    );
    // Tenant RLS for the serving role; the dispatcher's one cross-tenant
    // path is the SECURITY DEFINER claim function.
    assert!(migration.contains("CREATE POLICY tenant_isolation_case_task_dispatch"));
    assert!(migration.contains("CREATE OR REPLACE FUNCTION platform.claim_case_task_dispatches("));
    assert!(migration.contains("LANGUAGE sql SECURITY DEFINER"));
    assert!(migration.contains("CREATE OR REPLACE FUNCTION platform.case_launcher_key_active("));
    let server = read(&src_dir.join("server.rs"));
    assert!(server.contains("crate::cases::dispatch::spawn(state.clone())"));
    let dispatch = read(&cases_dir.join("dispatch.rs"));
    assert!(dispatch.contains("executor::invocation_principal(row.tenant_id, launcher.as_ref())"));
    assert!(dispatch.contains("super::decisions::evaluate(target.model, target.service, &inputs)"));
    // No re-invoke after a possible commit: the pre-invoke fence + marker,
    // the unknown-outcome fault, launcher re-verification, the op timeout.
    for needle in [
        "runtime.touch_dispatch(row).await",
        "\"OutcomeLost\"",
        "\"LAUNCHER_REVOKED\"",
        "runtime.verify_launcher(row.tenant_id, launcher).await",
        "tokio::time::timeout(",
        "DispatchStatus::RetryUnknown(",
    ] {
        assert!(
            dispatch.contains(needle),
            "missing `{needle}` in cases/dispatch.rs"
        );
    }
}

#[tokio::test]
async fn an_unbindable_service_task_is_a_named_pre_generation_refusal() {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    case_runtime_support::patch_support_for_generation(root.path());
    // No capability, no delegation, no class-typed slot: the op binds no
    // entity, so it has no route a case task could call.
    let ddd = root.path().join("support.ddd");
    let source = read(&ddd).replace(
        case_runtime_support::RAISE_REFUND_DELEGATION,
        "            boolean raiseRefund(String ticketNo, int cents) throws NotFound;\n",
    );
    std::fs::write(&ddd, source).unwrap();
    let refusals = refusals(root.path()).await;
    assert!(
        refusals.iter().any(|refusal| refusal.contains(
            "operation `TicketService.raiseRefund` binds no entity, so it has no generated route to call"
        )),
        "{refusals:?}"
    );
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

/// The planner's refusals over the fixture graph (the
/// `ValidationPass::check_case_executors` source), so a pin can name the
/// exact refusal instead of the driver's bare error count.
async fn refusals(root: &Path) -> Vec<String> {
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    let config = codegraph_config::config::parse_domain_config(&root.join("domains.toml")).unwrap();
    let mox = vec![root.join("lending.mox"), root.join("support.mox")];
    let ddd = vec![root.join("lending.ddd"), root.join("support.ddd")];
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        &mox,
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(&engine, &engine, &ddd, &config)
        .await
        .unwrap();
    let mut names = codegraph::ingest::cmmn_ingest::OwnedCaseNames::new();
    for file in &ddd {
        let compiled = codegraph::ingest::ddd_ingest::read_and_compile_ddd(file).unwrap();
        codegraph::ingest::cmmn_ingest::ingest_owned_cases(&engine, &engine, &compiled, &mut names)
            .await
            .unwrap();
    }
    codegraph::generate::cases::case_executor_refusals(
        &engine,
        &config,
        &codegraph::generate::ddd::service_ops::BodyRenderContext::default(),
    )
    .await
    .unwrap()
}

fn patched_fixture() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    copy_fixture(root.path());
    case_runtime_support::patch_support_for_generation(root.path());
    root
}

#[tokio::test]
async fn the_generation_fixture_binds_every_task() {
    let root = patched_fixture();
    assert_eq!(refusals(root.path()).await, Vec::<String>::new());
}

/// A 501 seam is refused, never wired: a task bound to it would fault on
/// every run.
#[tokio::test]
async fn a_seam_operation_is_a_named_refusal() {
    let root = patched_fixture();
    let ddd = root.path().join("support.ddd");
    // Abstract (no delegation, no body) but signature-bound to `Ticket`, so
    // the seam is the ONLY reason it cannot run.
    let source = read(&ddd).replace(
        case_runtime_support::RAISE_REFUND_DELEGATION,
        "            boolean raiseRefund(Ticket ticket, int cents) throws NotFound;\n",
    );
    std::fs::write(&ddd, source).unwrap();
    let refusals = refusals(root.path()).await;
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert!(
        refusals[0].starts_with("case `RefundDesk` service task `AssessRefund`: operation `TicketService.raiseRefund` has no executable lowering (the route answers 501"),
        "{refusals:?}"
    );
}

/// An op of an entity whose route nests under a parent needs the parent id
/// its `{op}_exec` callable takes — the case file carries none, so the task
/// is refused at plan time (never an `{op}_exec` call with the wrong arity).
#[tokio::test]
async fn a_nested_child_entity_operation_is_a_named_refusal() {
    let root = patched_fixture();
    let config = root.path().join("domains.toml");
    let text = read(&config);
    std::fs::write(
        &config,
        format!(
            "{text}\n[domains.support.entity_config.Ticket]\nrole = \"child\"\nparent = \"User\"\nparent_ref = \"assignee_id\"\n"
        ),
    )
    .unwrap();
    let refusals = refusals(root.path()).await;
    assert!(
        refusals.iter().any(|refusal| refusal.starts_with(
            "case `RefundDesk` service task `AssessRefund`: operation `TicketService.raiseRefund` acts on an entity whose route nests under a parent"
        )),
        "{refusals:?}"
    );
    // The run refuses before any tree.
    assert!(run(root.path()).await.is_err());
}

/// The VERBATIM upstream `raiseRefund` binds `Ticket` through its
/// `RaiseRefund` capability — the case's own `.actor` policy reaches the
/// graph since #874 — but its statement body (pherolang#465) loads by a
/// parameter (`self.findById(ticketNo)`), outside the #662 lowering subset:
/// a named pre-generation refusal (why the generation copy makes it a
/// `save` delegation).
#[tokio::test]
async fn the_verbatim_bodied_operation_is_a_named_refusal() {
    let root = patched_fixture();
    let ddd = root.path().join("support.ddd");
    let source = read(&ddd).replace(
        case_runtime_support::RAISE_REFUND_DELEGATION,
        case_runtime_support::RAISE_REFUND_VERBATIM,
    );
    std::fs::write(&ddd, source).unwrap();
    let refusals = refusals(root.path()).await;
    assert!(!refusals.is_empty(), "{refusals:?}");
    assert!(
        refusals.iter().any(|refusal| refusal
            .contains("service op `raiseRefund` of service `TicketService`: the statement body uses `self.findById(ticketNo)`")),
        "{refusals:?}"
    );
}

/// The generated app's `phero-*` pin (the decision-task dependencies in
/// `scaffold/cargo_toml.tera`) must equal the workspace's own pin — a drift
/// would compile the embedded `.dmn` models against a different compiler.
#[test]
fn the_generated_phero_rev_matches_the_workspace_pin() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace = read(&manifest.join("../../Cargo.toml"));
    let template = read(&manifest.join("../codegraph-generate/templates/scaffold/cargo_toml.tera"));
    let rev_of = |text: &str, krate: &str| -> String {
        let line = text
            .lines()
            .find(|line| line.starts_with(&format!("{krate} = ")))
            .unwrap_or_else(|| panic!("no `{krate}` pin"));
        let start = line.find("rev = \"").expect("a rev pin") + "rev = \"".len();
        line[start..]
            .split('"')
            .next()
            .unwrap_or_default()
            .to_string()
    };
    for krate in ["phero-ir", "phero-backend-dmn"] {
        assert_eq!(
            rev_of(&template, krate),
            rev_of(&workspace, krate),
            "the generated `{krate}` pin drifted from the workspace pin"
        );
    }
}
