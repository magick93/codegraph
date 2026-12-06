//! Issue #917 (W3, #931) — cases on Cloudflare Workflows, through the real
//! driver.
//!
//! The support fixture (`fixtures/case_runtime/`) with its `.deploy` edge
//! profile mapping `api -> cloudflare.workflows` (beside the Durable Objects
//! mapping the pinned pherolang still requires — `docs/proposals/007`), run
//! under a workers-topology profile:
//!
//! - with `case_workflows_preview = true` the case plane is the TypeScript
//!   cases worker (`workers/{component}-cases/`: one Workflow class per case version,
//!   the case API, the D1 projection the connected database's engine
//!   selects), the gateway binds it as `CASES`, and no in-host Rust runtime
//!   is emitted;
//! - without the flag the run is refused by name (the engine is a stub until
//!   `cases-core` lands, #930/#936).
//!
//! The ignored `generated_cases_worker_typechecks` installs the worker's own
//! pinned toolchain and runs `tsc --noEmit` over the emitted source — the
//! TypeScript twin of the #551 compile-pin policy.

use std::path::{Path, PathBuf};
use std::process::Command;

mod case_runtime_support;
#[path = "test_framework/mod.rs"]
mod test_framework;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

/// The workers profile the edge run uses (appended to the fixture's
/// `profiles.toml`).
fn edge_profile(preview: bool, runtime: &str) -> String {
    format!(
        r#"

[profiles.edge.meta]
name = "edge"
version = "1.0.0"
description = "Case runtime fixture — cases on Cloudflare Workflows"
app_name = "case-runtime"
generator_name = "case-runtime-graph"
api_title = "Case Runtime API"
domain_types_crate = "case_runtime_domain_types"
domain_types_base = "domain-types"
codegraph_workflow_base = "../../../../../crates/codegraph-workflow"
type_contracts_base = "../../../../../crates/codegraph-type-contracts"

[profiles.edge.features]
auth = true
pagination = true
validation_level = "strict"
database_target = "postgres"
persistence_provider = "cornucopia"
deployment_topology = "workers"
dependency_strategy = "path"
case_workflows_preview = {preview}
case_workflows_runtime = "{runtime}"

[profiles.edge.api]
generators = ["ddl", "cornucopia_queries", "dto", "errors", "command", "worker_scaffold"]
output = "generated/"
scripts.post_gen = []
"#
    )
}

/// The upstream support `.deploy` shape, edge-only, with the Workflows
/// mapping beside the Durable Objects one. The pinned compiler admits only
/// `d1` as a `cloudflareWorkers` case store, so the projection is D1 (#918).
const EDGE_DEPLOY: &str = r#"import "support.ddd"

application SupportDesk {
    component api: api {
        design "support.ddd#desk"
    }
    component db: database
    connects api -> db
}

profile edge {
    target: cloudflareWorkers
    defaults {
        api.runtime: worker
        db.engine: d1
        db.storage: external
    }
    mappings {
        api -> cloudflare.workers
        api -> cloudflare.workflows
        database -> cloudflare.d1
    }
}

deployment edgeLive for SupportDesk {
    use edge
}
"#;

/// The #917 interpreter plane (the support case is outside the compiler's
/// subset, issue #971: its `when` guards ride plan-item on-parts).
fn prepare(root: &Path, preview: bool) {
    prepare_with_listener(root, preview);
    // The edge does not raise host-raised listeners yet (pherolang#452):
    // the edge copy omits the one the verbatim case declares.
    case_runtime_support::strip_refund_raised(root);
}

fn prepare_with_listener(root: &Path, preview: bool) {
    prepare_runtime(root, preview, "interpreted");
}

/// The compiled runtime (issue #971) over the support case brought inside
/// the compiler's subset: its plan-item entry criteria lose the `when`
/// guards (an if-part with no case-file on-part is refused by name) and the
/// host-raised listener is gone.
fn prepare_compiled(root: &Path) {
    prepare_runtime(root, true, "compiled");
    case_runtime_support::strip_refund_raised(root);
    let path = root.join("support.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let patched = source.replace(" when (decision == null);", ";");
    assert_ne!(patched, source, "the support.cmmn `when` strip applies");
    std::fs::write(&path, patched).unwrap();
}

fn prepare_runtime(root: &Path, preview: bool, runtime: &str) {
    for file in [
        "support.mox",
        "support.ddd",
        "support.evt",
        "support.actor",
        "support.dmn",
        "support.cmmn",
        "domains.toml",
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
    let mut profiles = std::fs::read_to_string(fixture_dir().join("profiles.toml")).unwrap();
    profiles.push_str(&edge_profile(preview, runtime));
    std::fs::write(root.join("profiles.toml"), profiles).unwrap();
    std::fs::write(root.join("support.deploy"), EDGE_DEPLOY).unwrap();
}

async fn run(root: &Path) -> Result<PathBuf, String> {
    let output = root.join("out");
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output: &output,
        extension_points_path: None,
        profile_name: "edge",
        variant: None,
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &[root.join("support.mox")],
        rosetta_files: &[],
        ddd_files: &[root.join("support.ddd")],
        evt_files: &[],
        actor_files: &[],
        deploy_files: &[root.join("support.deploy")],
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

/// The driver recurses deeper than the 2 MiB test-thread default in a debug
/// build (the workers-topology validation pass); run on a 32 MiB thread.
fn on_big_stack<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(32 * 1024 * 1024)
        .spawn(work)
        .unwrap()
        .join()
        .unwrap()
}

fn generate(preview: bool) -> (tempfile::TempDir, Result<PathBuf, String>) {
    generate_with(move |root| prepare(root, preview))
}

fn generate_with(
    prepare: impl FnOnce(&Path) + Send + 'static,
) -> (tempfile::TempDir, Result<PathBuf, String>) {
    on_big_stack(move || {
        let root = tempfile::tempdir().unwrap();
        prepare(root.path());
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(root.path()));
        (root, result)
    })
}

/// Two generations over one root (issue #934): RefundDesk 0.9.0, whose
/// `ReviewTicket` the `escalation` role performs, then the fixture's 1.0.0.
/// The lock beside `domains.toml` keeps the retired version deployed.
fn generate_two_versions() -> (tempfile::TempDir, PathBuf) {
    on_big_stack(move || {
        let root = tempfile::tempdir().unwrap();
        prepare(root.path(), true);
        let cmmn = root.path().join("support.cmmn");
        let current = std::fs::read_to_string(&cmmn).unwrap();
        let retired = current
            .replacen("version \"1.0.0\";", "version \"0.9.0\";", 1)
            .replacen(
                "task ReviewTicket {\n            performer: triage;",
                "task ReviewTicket {\n            performer: escalation;",
                1,
            );
        assert!(retired.contains("performer: escalation;"), "{retired}");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        std::fs::write(&cmmn, retired).unwrap();
        runtime
            .block_on(run(root.path()))
            .expect("the 0.9.0 generation");
        std::fs::write(&cmmn, current).unwrap();
        // A performer change is BREAKING (CV4): the major bump declares its
        // migration.
        let config = root.path().join("domains.toml");
        let mut domains = std::fs::read_to_string(&config).unwrap();
        domains.push_str(
            "\n[[cases.migrations]]\ncase = \"RefundDesk\"\nfrom = \"0.9.0\"\nto = \"1.0.0\"\n",
        );
        std::fs::write(&config, domains).unwrap();
        let output = runtime
            .block_on(run(root.path()))
            .expect("the 1.0.0 generation");
        (root, output)
    })
}

#[test]
fn every_locked_version_stays_a_workflow_class() {
    let (root, output) = generate_two_versions();
    let lock = read(root.path(), "cases.lock.json");
    let worker = output.join("workers/api-cases");
    let mut workflows: Vec<String> = std::fs::read_dir(worker.join("src/workflows"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    workflows.sort();
    assert_eq!(workflows.len(), 2, "{workflows:?}\n{lock}");
    let registry = read(&worker, "src/registry.ts");
    assert_eq!(
        registry
            .matches("workflow: (env: Env) => env.CASE_REFUND_DESK_")
            .count(),
        2
    );
    let wrangler = read(&worker, "wrangler.jsonc");
    assert_eq!(
        wrangler
            .matches("\"class_name\": \"RefundDeskWorkflow")
            .count(),
        2
    );
    // The scenario specs drive the latest version only.
    let spec = read(&worker, "test/scenarios.spec.ts");
    assert_eq!(
        spec.matches("from \"../src/workflows/").count(),
        1,
        "{spec}"
    );
    // The core embeds both, the retired one on its own gate surface.
    let engine = read(&output, "workers/cases-core/src/engine.rs");
    assert!(engine.contains("\"RefundDesk:"), "{engine}");
    let authz = read(&output, "workers/cases-core/src/cases/authz.rs");
    assert!(authz.contains("\"RefundDesk:"), "{authz}");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(walk(&path));
        } else {
            found.push(path);
        }
    }
    found
}

fn wrangler_build(worker: &Path) -> String {
    read(worker, "wrangler.jsonc")
}

fn read(output: &Path, relative: &str) -> String {
    std::fs::read_to_string(output.join(relative))
        .unwrap_or_else(|error| panic!("{relative}: {error}"))
}

#[test]
fn a_workflows_hosting_emits_the_cases_worker_under_the_preview() {
    let (_root, result) = generate(true);
    let output = result.expect("the preview run generates");
    let worker = output.join("workers/api-cases");
    for file in [
        "package.json",
        "tsconfig.json",
        "wrangler.jsonc",
        "src/index.ts",
        "src/env.ts",
        "src/registry.ts",
        "src/auth.ts",
        "src/db.ts",
        "src/core/types.ts",
        "src/core/index.ts",
        "src/runtime/loop.ts",
        "src/runtime/tasks.ts",
        "src/runtime/jwt.ts",
        "src/projection/index.ts",
    ] {
        assert!(worker.join(file).is_file(), "{file} not emitted");
    }
    // The engine: the `cases-core` wasm crate (#930), with the in-host Cedar
    // gate and policies.
    let core = output.join("workers/cases-core");
    for file in [
        "Cargo.toml",
        "src/lib.rs",
        "src/engine.rs",
        "src/cases/authz.rs",
        "src/cases/actor_policies.cedar",
        "src/cases/case_policies.cedar",
        // The task bindings + the embedded decision models (#932).
        "src/cases/executor.rs",
        "src/cases/decisions.rs",
    ] {
        assert!(core.join(file).is_file(), "cases-core {file} not emitted");
    }
    // The bound operation's domain worker is a service binding (#932), and
    // the decision evaluator rides the pinned pherolang revision.
    let services = read(&worker, "wrangler.jsonc");
    assert!(services.contains("\"services\": ["), "{services}");
    assert!(
        services.contains("_WORKER\", \"service\": \"case-runtime-"),
        "{services}"
    );
    let cargo = read(&core, "Cargo.toml");
    assert!(cargo.contains("phero-backend-dmn"), "{cargo}");
    assert!(wrangler_build(&worker).contains("wasm32-unknown-unknown"));
    // One Workflow class per case version, its definition embedded verbatim.
    let workflows: Vec<String> = std::fs::read_dir(worker.join("src/workflows"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(workflows.len(), 1, "{workflows:?}");
    assert!(workflows[0].starts_with("refund_desk_"), "{workflows:?}");
    let wrangler = read(&worker, "wrangler.jsonc");
    assert!(
        wrangler.contains("\"class_name\": \"RefundDeskWorkflow"),
        "{wrangler}"
    );
    assert!(
        wrangler.contains("\"name\": \"case-runtime-api-cases\""),
        "{wrangler}"
    );
    // The D1 projection (the connected database's engine): the worker
    // migrates its own schema, and no Postgres case band is emitted.
    assert!(worker.join("src/projection/d1.ts").is_file());
    assert!(worker.join("migrations/0001_case_projection.sql").is_file());
    assert!(wrangler.contains("\"binding\": \"CASES_DB\""), "{wrangler}");
    assert!(!output.join("migrations/024000_case_runtime.sql").exists());
    assert!(!output.join("migrations/024500_case_workflows.sql").exists());
    // No in-host Rust runtime.
    assert!(!output.join("src/cases/mod.rs").exists());
    // Lifecycle + events on the edge (issue #934): the support worker's
    // ticket saves and creates enqueue on the shared outbox, the cases
    // worker drains it on its cron, and the queues ride their own band.
    let commands: Vec<String> = walk(&output)
        .into_iter()
        .filter(|path| path.ends_with("command.rs"))
        .map(|path| std::fs::read_to_string(path).unwrap())
        .filter(|source| source.contains("pgmq.send('case_runtime_events'"))
        .collect();
    assert_eq!(
        commands.len(),
        1,
        "exactly the ticket command plane enqueues: {:?}",
        walk(&output)
            .into_iter()
            .filter(|path| path.ends_with("command.rs"))
            .collect::<Vec<_>>()
    );
    assert!(commands[0].contains("'created', true"), "{}", commands[0]);
    assert!(
        commands[0].contains("GenericClient::execute(\n            &tx,"),
        "the enqueue rides the command transaction: {}",
        commands[0]
    );
    assert!(worker.join("src/runtime/events.ts").is_file());
    assert!(worker.join("src/runtime/drain.ts").is_file());
    assert!(
        wrangler.contains("\"crons\": [\"* * * * *\"]"),
        "{wrangler}"
    );
    assert!(read(&worker, "src/index.ts").contains("async scheduled("));
    let band = read(&output, "migrations/024600_case_workflows_events.sql");
    assert!(
        band.contains("SELECT pgmq.create('case_runtime_events');"),
        "{band}"
    );
    // No `.evt` rides this run: the emission publishes to the fallback queue.
    assert!(
        band.contains("SELECT pgmq.create('case_emissions');"),
        "{band}"
    );
    // The gateway forwards `/api/v1/cases/*` to the cases worker.
    let gateway = read(&output, "workers/gateway/wrangler.toml");
    assert!(gateway.contains("binding = \"CASES\""), "{gateway}");
    assert!(
        gateway.contains("service = \"case-runtime-api-cases\""),
        "{gateway}"
    );
    assert!(
        read(&output, "workers/gateway/src/worker.rs")
            .contains("(\"CASES\", \"case-runtime-api-cases\"),")
    );
}

#[test]
fn a_workflows_hosting_without_the_preview_is_refused_by_name() {
    let (root, result) = generate(false);
    let error = result.expect_err("the stub engine is not generated silently");
    assert!(error.contains("Validation"), "{error}");
    assert!(
        !root.path().join("out/workers/api-cases").exists(),
        "no tree written"
    );
}

/// The verbatim support case watches a domain event (`RefundRaised`,
/// pherolang#452): the Workflows edge does not raise host-raised listeners
/// yet, so the run refuses — never a case that waits on it forever.
#[test]
fn a_host_raised_listener_is_refused_at_the_edge() {
    let root = tempfile::tempdir().unwrap();
    prepare_with_listener(root.path(), true);
    let dir = root.path().to_path_buf();
    let result = on_big_stack(move || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(&dir))
    });
    let error = result.expect_err("an edge listener is refused");
    assert!(error.contains("Validation"), "{error}");
    assert!(
        !root.path().join("out/workers/api-cases").exists(),
        "no tree written"
    );
}

/// `npm install` the worker's pinned toolchain and `tsc --noEmit` the emitted
/// source. Needs node + npm and registry access.
/// Issue #971: under `case_workflows_runtime = "compiled"` (the default)
/// the case plan compiles to the Workflow — the plan module is the case,
/// with no interpreter loop and no full projection; the read model is the
/// task index, and the wasm core keeps only Cedar and the task planners.
#[test]
fn the_compiled_runtime_emits_the_plan_as_the_workflow() {
    let (_root, result) = generate_with(prepare_compiled);
    let output = result.expect("the compiled run generates");
    let worker = output.join("workers/api-cases");
    let plans = walk(&worker.join("src/plans"));
    assert_eq!(plans.len(), 1, "{plans:?}");
    let plan = std::fs::read_to_string(&plans[0]).unwrap();
    for named in [
        "rt.human(\"Assessment/ReviewTicket\", \"ReviewTicket\", \"triage\")",
        "rt.automated(\"Assessment/AssessRefund\", \"AssessRefund\")",
        "await rt.milestone(\"Assessment/RefundSettled\");",
        "export const MANIFEST = {",
    ] {
        assert!(plan.contains(named), "{named} missing:\n{plan}");
    }
    let classes = walk(&worker.join("src/workflows"));
    let class = std::fs::read_to_string(&classes[0]).unwrap();
    assert!(
        class.contains("\"RefundSettled\": [\"RefundApproved\"]"),
        "{class}"
    );
    assert!(class.contains("caseEmits: [\"TicketResolved\"]"), "{class}");
    assert!(worker.join("src/runtime/compiled.ts").is_file());
    assert!(!worker.join("src/runtime/loop.ts").exists());
    assert!(!worker.join("src/projection").exists());
    assert!(worker.join("migrations/0001_case_task_index.sql").is_file());
    assert!(!worker.join("migrations/0001_case_projection.sql").exists());
    let index = read(&worker, "src/index.ts");
    assert!(index.contains("type: completeEvent(task.path)"), "{index}");
    let core = read(&output, "workers/cases-core/src/lib.rs");
    assert!(core.contains("pub fn compiled_task("), "{core}");
}

/// A case outside the compiler's subset is a named refusal under the
/// compiled runtime — never a silent fallback to the interpreter — and the
/// run writes no tree.
#[test]
fn the_compiled_runtime_refuses_a_case_outside_its_subset_by_name() {
    let (root, result) = generate_with(|root| {
        prepare_runtime(root, true, "compiled");
        case_runtime_support::strip_refund_raised(root);
    });
    let error = result.expect_err("the support case keeps its `when` guards");
    assert!(error.contains("Validation"), "{error}");
    assert!(!root.path().join("out/workers").exists(), "no tree written");
    // Doctor runs the run path's predicate and names the refusal.
    let config =
        codegraph_config::config::parse_domain_config(&root.path().join("domains.toml")).unwrap();
    let lines = on_big_stack(move || {
        codegraph::doctor_cases::case_deployment_diagnostics(
            &[root.path().join("support.ddd")],
            &[root.path().join("support.deploy")],
            &config,
            true,
            codegraph_generate::db::dialect::DatabaseTarget::Postgres,
            true,
            codegraph::profile::CaseWorkflowsRuntime::Compiled,
        )
    });
    let refusal = lines
        .iter()
        .find(|line| line.contains("does not compile to a native Cloudflare Workflow"))
        .unwrap_or_else(|| panic!("no compile refusal in {lines:?}"));
    assert!(
        refusal.starts_with("FAIL case deployment — case `RefundDesk`"),
        "{refusal}"
    );
    assert!(
        refusal.contains("an if-part without a case-file on-part"),
        "{refusal}"
    );
    assert!(
        refusal.contains("case_workflows_runtime = \"interpreted\""),
        "{refusal}"
    );
}

/// Issue #971: the compiled cases worker typechecks (D1 task index).
#[test]
#[ignore = "needs node, npm and the npm registry"]
fn generated_compiled_cases_worker_typechecks() {
    let (_root, result) = generate_with(prepare_compiled);
    let output = result.expect("the compiled run generates");
    typecheck(&output.join("workers/api-cases"));
}

/// Issue #971, the oracle: every C8 witness runs on the cmmn-rs engine (in
/// process, the wasm core) AND on the compiled Workflow; each human task and
/// milestone the engine completes must close/occur on the Workflow. Needs
/// node + npm, the wasm32 target and `wasm-bindgen-cli` at the crate pin.
#[test]
#[ignore = "builds the wasm core and runs the vitest Workflows runtime"]
fn compiled_scenario_specs_conform_to_the_cmmn_oracle() {
    let bindgen = codegraph_generate::cases::workflows_core::WASM_BINDGEN_VERSION;
    if let Some(reason) = live_gate_missing_tools(bindgen) {
        assert!(
            std::env::var_os("CI").is_none(),
            "the compiled oracle cannot run under CI: {reason}"
        );
        eprintln!("SKIPPING compiled_scenario_specs_conform_to_the_cmmn_oracle: {reason}");
        return;
    }
    let (_root, result) = generate_with(prepare_compiled);
    let output = result.expect("the compiled run generates");
    let worker = output.join("workers/api-cases");
    let scratch = tempfile::tempdir().unwrap();
    let npm = Command::new("npm")
        .args(["install", "--no-audit", "--no-fund", "--loglevel=error"])
        .current_dir(&worker)
        .status()
        .expect("npm runs");
    assert!(npm.success(), "npm install failed");
    // The generated build command produces the wasm core the oracle runs.
    let dry_run = Command::new(worker.join("node_modules/.bin/wrangler"))
        .args(["deploy", "--dry-run", "--outdir"])
        .arg(scratch.path().join("dist"))
        .current_dir(&worker)
        .output()
        .expect("wrangler runs");
    assert!(
        dry_run.status.success(),
        "wrangler deploy --dry-run failed:\n{}{}",
        String::from_utf8_lossy(&dry_run.stdout),
        String::from_utf8_lossy(&dry_run.stderr)
    );
    run_scenario_specs(&worker, scratch.path());
}

#[test]
#[ignore = "needs node, npm and the npm registry"]
fn generated_cases_worker_typechecks() {
    let (_root, result) = generate(true);
    let output = result.expect("the preview run generates");
    typecheck(&output.join("workers/api-cases"));
}

/// The Postgres projection variant, typechecked through the renderer: the
/// pinned compiler admits only `d1` on `cloudflareWorkers`, so no driver run
/// can select it yet (`docs/proposals/007-cmmn-cloudflare-workflows.md`).
#[test]
#[ignore = "needs node, npm and the npm registry"]
fn generated_postgres_projection_worker_typechecks() {
    use codegraph_generate::cases::workflows::{CaseEntry, render_workflows_plane};
    let root = tempfile::tempdir().unwrap();
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let mut project = codegraph_generate::ProjectConfig::default();
    project.identity.app_name = "case-runtime".into();
    project.identity.api_version = "v1".into();
    project.codegen.case_workflows_runtime = "interpreted".into();
    let definition = std::fs::read_to_string(fixture_dir().join("support.case.json")).unwrap();
    let entries = vec![CaseEntry {
        domain: "api".into(),
        name: "RefundDesk".into(),
        definition_json: definition.trim().to_string(),
        version: "0123abcd89ef4567".into(),
        release: None,
        label: None,
        case_def_json: String::new(),
        node_json: String::new(),
    }];
    let files = render_workflows_plane(
        &tera,
        &project,
        "api",
        &entries,
        "postgres",
        &[],
        // An observed aggregate, a create start and an emission (issue
        // #934): the events module typechecks over real tables.
        &codegraph_generate::cases::events::CaseEventPlan {
            triggers: vec![codegraph_generate::cases::events::AggregateTrigger {
                aggregate: "TicketType".into(),
                domain: "support".into(),
                schema: "support".into(),
                table: "ticket".into(),
                features: vec![("refund_cents".into(), "refundCents".into())],
                items: vec![codegraph_generate::cases::events::TriggerItem {
                    case: "RefundDesk".into(),
                    item: "ticket".into(),
                }],
            }],
            starts: vec![codegraph_generate::cases::events::CaseStartTrigger {
                case: "RefundDesk".into(),
                item: "ticket".into(),
                aggregate: "TicketType".into(),
            }],
            emissions: vec![codegraph_generate::cases::events::CaseEmission {
                case: "RefundDesk".into(),
                milestone: None,
                event: "TicketResolved".into(),
                version: None,
                queues: vec![(Some("refunds".into()), "events_refunds".into())],
            }],
            ..Default::default()
        },
        root.path(),
        &root.path().join("migrations"),
    )
    .unwrap();
    for file in &files {
        std::fs::create_dir_all(file.path.parent().unwrap()).unwrap();
        std::fs::write(&file.path, &file.content).unwrap();
    }
    let worker = root.path().join("workers/api-cases");
    assert!(worker.join("src/projection/postgres.ts").is_file());
    typecheck(&worker);
}

fn typecheck(worker: &Path) {
    let install = Command::new("npm")
        .args(["install", "--no-audit", "--no-fund", "--loglevel=error"])
        .current_dir(worker)
        .status()
        .expect("npm runs");
    assert!(install.success(), "npm install failed");
    // The worker, then the scenario specs (issue #933) with the vitest
    // plugin's `cloudflare:test` types.
    for project in ["tsconfig.json", "test/tsconfig.json"] {
        let check = Command::new("npx")
            .args(["tsc", "--noEmit", "-p", project])
            .current_dir(worker)
            .output()
            .expect("tsc runs");
        assert!(
            check.status.success(),
            "tsc --noEmit -p {project} failed:\n{}{}",
            String::from_utf8_lossy(&check.stdout),
            String::from_utf8_lossy(&check.stderr)
        );
    }
}

/// The #551 compile pin for the generated `cases-core` crate (issue #930):
/// generate the edge fixture, run the crate's native KATs
/// (`fixtures/case_runtime/cases_core_kat.rs`) against the real cmmn-rs
/// engine and Cedar gate, then `cargo check` it for wasm32 — the target the
/// cases worker loads. Needs the git dependencies and the
/// `wasm32-unknown-unknown` target.
#[test]
#[ignore = "builds cmmn-rs and cedar (native + wasm32)"]
fn generated_cases_core_compiles_and_runs() {
    let (_root, output) = generate_two_versions();
    let core = output.join("workers/cases-core");
    assert!(core.join("Cargo.toml").is_file(), "cases-core not emitted");
    let tests = core.join("tests");
    std::fs::create_dir_all(&tests).unwrap();
    std::fs::copy(
        fixture_dir().join("cases_core_kat.rs"),
        tests.join("cases_core_kat.rs"),
    )
    .unwrap();
    let target = std::env::temp_dir().join("case-core-compile-target");
    let cargo = |args: &[&str]| {
        let out = Command::new("cargo")
            .args(args)
            .current_dir(&core)
            .env("CARGO_TARGET_DIR", &target)
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "cargo {args:?} failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };
    cargo(&["test", "--quiet"]);
    cargo(&["check", "--lib", "--target", "wasm32-unknown-unknown"]);
}

/// The #551 compile pin for the compiled runtime's `cases-core` (issue
/// #971): the snapshot-free task planners (`compiledTask`,
/// `compiledVerdict`, `compiledDecision`) render only under the compiled
/// runtime, so this leg `cargo check`s that crate natively and for wasm32.
#[test]
#[ignore = "builds cmmn-rs and cedar (native + wasm32)"]
fn generated_compiled_cases_core_compiles() {
    let (_root, result) = generate_with(prepare_compiled);
    let output = result.expect("the compiled run generates");
    let core = output.join("workers/cases-core");
    let target = std::env::temp_dir().join("case-core-compile-target");
    for args in [
        &["check", "--lib"][..],
        &["check", "--lib", "--target", "wasm32-unknown-unknown"][..],
    ] {
        let out = Command::new("cargo")
            .args(args)
            .current_dir(&core)
            .env("CARGO_TARGET_DIR", &target)
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "cargo {args:?} failed:\n{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// The Workflows live gate (issue #933): the generated cases worker under
/// `wrangler dev` — its own build command (the release wasm + wasm-bindgen),
/// the local D1 projection, Hyperdrive to a scratch Postgres carrying the
/// auth stand-in, and a stub domain worker behind `SUPPORT_WORKER` —
/// driven over HTTP through the support MVP (`workflows_live/drive.mjs`).
///
/// Needs node + npm, the wasm32 target, `wasm-bindgen-cli` at
/// `WASM_BINDGEN_VERSION` and a Postgres (`DATABASE_URL`). Locally a missing
/// tool skips loudly; under `CI` it fails closed.
#[test]
#[ignore = "boots the cases worker under wrangler dev (node, wasm-bindgen-cli, Postgres)"]
fn case_workflows_live_gate() {
    let ci = std::env::var_os("CI").is_some();
    let bindgen = codegraph_generate::cases::workflows_core::WASM_BINDGEN_VERSION;
    let missing = live_gate_missing_tools(bindgen);
    if let Some(reason) = missing {
        assert!(
            !ci,
            "case_workflows_live_gate cannot run under CI: {reason}"
        );
        eprintln!("SKIPPING case_workflows_live_gate: {reason}");
        return;
    }
    let (_root, result) = generate(true);
    let output = result.expect("the preview run generates");
    let worker = output.join("workers/api-cases");
    let scratch = tempfile::tempdir().unwrap();
    let database = LiveDatabase::create();
    let secret = "workflows-live-gate-secret-workflows-live-gate";
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_live_gate(&worker, scratch.path(), &database.url, secret);
    }));
    database.drop();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

/// The tool the gate lacks, if any.
fn live_gate_missing_tools(bindgen: &str) -> Option<String> {
    let version = |program: &str| {
        Command::new(program)
            .arg("--version")
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    for tool in ["node", "npm", "psql"] {
        if version(tool).is_none() {
            return Some(format!("`{tool}` is not installed"));
        }
    }
    match version("wasm-bindgen") {
        None => Some(format!(
            "`wasm-bindgen` (wasm-bindgen-cli {bindgen}) is not installed"
        )),
        Some(found) if !found.ends_with(bindgen) => Some(format!(
            "wasm-bindgen-cli is `{found}`, the generated crate pins {bindgen}"
        )),
        Some(_) => None,
    }
}

/// A scratch Postgres database carrying the auth lookups the cases worker
/// makes over Hyperdrive: `public.resolve_user_org` and the BaseJump
/// membership the role is read from.
struct LiveDatabase {
    admin: String,
    name: String,
    url: String,
}

impl LiveDatabase {
    fn create() -> Self {
        let admin = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:5432/postgres".into());
        let name = format!("workflows_live_{}", std::process::id());
        psql(&admin, &format!("DROP DATABASE IF EXISTS {name}"));
        psql(&admin, &format!("CREATE DATABASE {name}"));
        let url = match admin.rsplit_once('/') {
            Some((server, _)) => format!("{server}/{name}"),
            None => panic!("DATABASE_URL `{admin}` names no database"),
        };
        psql(
            &url,
            "CREATE SCHEMA IF NOT EXISTS basejump;
             CREATE TABLE basejump.account_user (account_id uuid, user_id uuid, account_role text);
             CREATE OR REPLACE FUNCTION public.resolve_user_org(u uuid) RETURNS uuid
               LANGUAGE sql AS $$ SELECT account_id FROM basejump.account_user WHERE user_id = u LIMIT 1 $$;
             INSERT INTO basejump.account_user VALUES
               ('00000000-0000-4000-8000-0000000000a1', '00000000-0000-4000-8000-00000000000a', 'owner'),
               ('00000000-0000-4000-8000-0000000000a1', '00000000-0000-4000-8000-00000000000b', 'nobody');",
        );
        // The case events band (issue #934) needs pgmq: the real extension
        // where the server ships it (the Supabase image on CI), else the
        // shared functional stand-in.
        if !psql_ok(&url, "CREATE EXTENSION IF NOT EXISTS pgmq") {
            psql(&url, test_framework::pgmq::PGMQ_FUNCTIONAL_SHIM);
        }
        Self { admin, name, url }
    }

    fn drop(self) {
        psql(
            &self.admin,
            &format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.name),
        );
    }
}

fn psql_ok(url: &str, sql: &str) -> bool {
    Command::new("psql")
        .args([url, "-v", "ON_ERROR_STOP=1", "-q", "-c", sql])
        .output()
        .is_ok_and(|out| out.status.success())
}

/// The first value `sql` selects.
fn psql_scalar(url: &str, sql: &str) -> String {
    let out = Command::new("psql")
        .args([url, "-v", "ON_ERROR_STOP=1", "-qtA", "-c", sql])
        .output()
        .expect("psql runs");
    assert!(
        out.status.success(),
        "psql failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn psql(url: &str, sql: &str) {
    let out = Command::new("psql")
        .args([url, "-v", "ON_ERROR_STOP=1", "-q", "-c", sql])
        .output()
        .expect("psql runs");
    assert!(
        out.status.success(),
        "psql failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A `wrangler dev` process group, killed on drop. `wrangler` spawns its
/// `workerd` runtimes as children: killing only the node process orphans
/// them, and an orphaned stub keeps answering under the registry name.
struct DevServer(std::process::Child);

impl Drop for DevServer {
    fn drop(&mut self) {
        let group = format!("-{}", self.0.id());
        let _ = Command::new("kill").args(["-TERM", "--", &group]).status();
        std::thread::sleep(std::time::Duration::from_millis(500));
        let _ = Command::new("kill").args(["-KILL", "--", &group]).status();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map(|address| address.port())
        .expect("a free port")
}

fn wrangler_dev(
    wrangler: &Path,
    dir: &Path,
    port: u16,
    log: &Path,
    env: &[(&str, &str)],
) -> DevServer {
    use std::os::unix::process::CommandExt;
    let log = std::fs::File::create(log).unwrap();
    let mut command = Command::new(wrangler);
    command
        .args(["dev", "--ip", "127.0.0.1", "--port", &port.to_string()])
        .process_group(0)
        .current_dir(dir)
        .stdout(log.try_clone().unwrap())
        .stderr(log);
    for (key, value) in env {
        command.env(key, value);
    }
    DevServer(command.spawn().expect("wrangler dev starts"))
}

fn wait_for(label: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..240 {
        if ready() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    panic!("timed out waiting for {label}");
}

fn http_ok(url: &str) -> bool {
    Command::new("curl")
        .args(["-sf", "-o", "/dev/null", url])
        .status()
        .is_ok_and(|status| status.success())
}

/// The generated scenario specs (issue #933, slice 2): `npm test` under
/// `@cloudflare/vitest-plugin`, over the wasm the dry run just built. Every
/// emitted scenario must run and pass — the JSON report is held to the
/// spec's own `it(...)` count, so a scenario silently skipped fails too.
fn run_scenario_specs(worker: &Path, scratch: &Path) {
    let spec = read(worker, "test/scenarios.spec.ts");
    let declared = spec.matches("\n  it(\"").count();
    assert!(declared > 0, "the scenario spec declares no scenario");
    let report = scratch.join("scenarios.json");
    let run = Command::new(worker.join("node_modules/.bin/vitest"))
        .args(["run", "--reporter=json", "--outputFile"])
        .arg(&report)
        .current_dir(worker)
        .output()
        .expect("vitest runs");
    let report = std::fs::read_to_string(&report).unwrap_or_default();
    assert!(
        run.status.success(),
        "the case scenario specs failed ({}):\n{}{}\n{report}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    let report: serde_json::Value =
        serde_json::from_str(&report).expect("vitest wrote its JSON report");
    assert_eq!(
        report["numPassedTests"].as_u64(),
        Some(declared as u64),
        "every declared scenario must pass: {report}"
    );
    assert_eq!(report["numTotalTests"].as_u64(), Some(declared as u64));
}

fn run_live_gate(worker: &Path, scratch: &Path, database_url: &str, secret: &str) {
    let fixture = fixture_dir().join("workflows_live");
    let npm = Command::new("npm")
        .args(["install", "--no-audit", "--no-fund", "--loglevel=error"])
        .current_dir(worker)
        .status()
        .expect("npm runs");
    assert!(npm.success(), "npm install failed");
    // The generated build command (the release wasm + wasm-bindgen) and the
    // bundle a deploy would upload — `wrangler deploy --dry-run` (#936).
    let dry_run = Command::new(worker.join("node_modules/.bin/wrangler"))
        .args(["deploy", "--dry-run", "--outdir"])
        .arg(scratch.join("dist"))
        .current_dir(worker)
        .output()
        .expect("wrangler runs");
    assert!(
        dry_run.status.success(),
        "wrangler deploy --dry-run failed:\n{}{}",
        String::from_utf8_lossy(&dry_run.stdout),
        String::from_utf8_lossy(&dry_run.stderr)
    );
    // The case events band (issue #934): the queues the drive's emission
    // steps publish to.
    let band = worker.join("../../migrations/024600_case_workflows_events.sql");
    let band = std::fs::read_to_string(&band)
        .unwrap_or_else(|e| panic!("the edge events band {}: {e}", band.display()));
    psql(database_url, &band);
    run_scenario_specs(worker, scratch);
    let migrate = Command::new(worker.join("node_modules/.bin/wrangler"))
        .args(["d1", "migrations", "apply", "CASES_DB", "--local"])
        .current_dir(worker)
        .output()
        .expect("wrangler runs");
    assert!(
        migrate.status.success(),
        "the D1 projection migration failed:\n{}",
        String::from_utf8_lossy(&migrate.stderr)
    );
    std::fs::write(
        worker.join(".dev.vars"),
        format!("SUPABASE_JWT_SECRET={secret}\n"),
    )
    .unwrap();

    let stub = scratch.join("stub");
    std::fs::create_dir_all(stub.join("src")).unwrap();
    std::fs::copy(
        fixture.join("stub_domain_worker.js"),
        stub.join("src/index.js"),
    )
    .unwrap();
    std::fs::write(
        stub.join("wrangler.jsonc"),
        r#"{ "name": "case-runtime-support", "main": "src/index.js", "compatibility_date": "2026-11-01" }"#,
    )
    .unwrap();

    // One dev registry per run: the two workers find each other there, and
    // no other run's `case-runtime-support` can answer the binding.
    let registry = scratch.join("registry");
    std::fs::create_dir_all(&registry).unwrap();
    let registry = registry.to_string_lossy().into_owned();
    let stub_port = free_port();
    let stub_log = scratch.join("stub.log");
    let wrangler = worker.join("node_modules/.bin/wrangler");
    let _stub = wrangler_dev(
        &wrangler,
        &stub,
        stub_port,
        &stub_log,
        &[("WRANGLER_REGISTRY_PATH", &registry)],
    );
    let stub_url = format!("http://127.0.0.1:{stub_port}");
    wait_for("the stub domain worker", || {
        http_ok(&format!("{stub_url}/__calls"))
    });

    let cases_port = free_port();
    let cases_log = scratch.join("cases.log");
    let _cases = wrangler_dev(
        &wrangler,
        worker,
        cases_port,
        &cases_log,
        &[
            (
                "CLOUDFLARE_HYPERDRIVE_LOCAL_CONNECTION_STRING_HYPERDRIVE",
                database_url,
            ),
            ("WRANGLER_REGISTRY_PATH", &registry),
        ],
    );
    let cases_url = format!("http://127.0.0.1:{cases_port}");
    // The worker reloads once its service binding connects; wait for both.
    wait_for("the cases worker with SUPPORT_WORKER connected", || {
        std::fs::read_to_string(&cases_log)
            .is_ok_and(|log| log.contains("SUPPORT_WORKER") && log.contains("[connected]"))
            && http_ok(&format!("{cases_url}/health"))
    });
    std::thread::sleep(std::time::Duration::from_secs(2));

    let drive = Command::new("node")
        .arg(fixture.join("drive.mjs"))
        .args([&cases_url, &stub_url, secret])
        .output()
        .expect("node runs");
    let logs = || {
        format!(
            "--- cases worker ---\n{}\n--- stub ---\n{}",
            std::fs::read_to_string(&cases_log).unwrap_or_default(),
            std::fs::read_to_string(&stub_log).unwrap_or_default()
        )
    };
    assert!(
        drive.status.success(),
        "the live drive failed:\n{}{}\n{}",
        String::from_utf8_lossy(&drive.stdout),
        String::from_utf8_lossy(&drive.stderr),
        logs()
    );
    println!("{}", String::from_utf8_lossy(&drive.stdout));
    // The milestone's emission landed in the outbox (issue #934): published
    // inside a Workflow step, in the in-host envelope.
    let published = psql_scalar(
        database_url,
        "SELECT count(*) FROM pgmq.q_case_emissions \
         WHERE message->>'event' = 'RefundApproved' AND message->>'emission' = 'outbox'",
    );
    assert_ne!(
        published,
        "0",
        "the drive's RefundSettled milestone published no RefundApproved envelope\n{}",
        logs()
    );
}

/// The CI install pins the crate's exact `wasm-bindgen` version: a mismatch
/// would fail the build command's bindgen step on the runner.
#[test]
fn the_ci_wasm_bindgen_install_matches_the_crate_pin() {
    let ci = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml"),
    )
    .unwrap();
    let pin = codegraph_generate::cases::workflows_core::WASM_BINDGEN_VERSION;
    assert!(
        ci.contains(&format!("tool: wasm-bindgen@{pin}")),
        "ci.yml installs a wasm-bindgen-cli other than the crate's {pin}"
    );
}

/// Issue #971 hard parts 1–2 (the compile spike): under the local Workflows
/// runtime, an exit criterion settles a race against a task's pending wait
/// (pinned by a step, the instance completing with the loser still
/// pending), buffered events reach successive same-type waits FIFO, and an
/// event for an item that never opens neither blocks nor leaks — and the
/// compiled Onboarding (`cases::compile`, golden-checked by its unit tests)
/// runs end to end. The findings are recorded in
/// `docs/tdd/971-compiled-case-workflows.tdd.md`.
///
/// Needs node + npm. Locally a missing tool skips loudly; under `CI` it
/// fails closed.
#[test]
#[ignore = "runs the Workflows compile spike under @cloudflare/vitest-plugin (node, npm)"]
fn case_workflows_compile_spike() {
    let ci = std::env::var_os("CI").is_some();
    if Command::new("npm").arg("--version").output().is_err() {
        assert!(!ci, "case_workflows_compile_spike needs npm under CI");
        eprintln!("SKIPPING case_workflows_compile_spike: npm is not installed");
        return;
    }
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_workflows_compile_spike");
    let scratch = tempfile::tempdir().unwrap();
    for entry in [
        "package.json",
        ".npmrc",
        "wrangler.jsonc",
        "vitest.config.ts",
        "tsconfig.json",
        "src/index.ts",
        "src/compiled/onboarding.ts",
        "src/runtime/compiled.ts",
        "test/spike.spec.ts",
        "test/onboarding.spec.ts",
    ] {
        let target = scratch.path().join(entry);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::copy(fixture.join(entry), target).unwrap();
    }
    let run = |args: &[&str]| {
        let status = Command::new("npm")
            .args(args)
            .current_dir(scratch.path())
            .status()
            .expect("npm runs");
        assert!(status.success(), "npm {args:?} failed");
    };
    run(&["install", "--no-audit", "--no-fund"]);
    run(&["exec", "--", "tsc", "--noEmit", "-p", "."]);
    run(&["test"]);
}
