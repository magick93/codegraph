//! Issue #917 (W3, #931) — cases on Cloudflare Workflows, through the real
//! driver.
//!
//! The support fixture (`fixtures/case_runtime/`) with its `.deploy` edge
//! profile mapping `api -> cloudflare.workflows` (beside the Durable Objects
//! mapping the pinned pherolang still requires — `docs/proposals/007`), run
//! under a workers-topology profile:
//!
//! - with `case_workflows_preview = true` the case plane is the TypeScript
//!   cases worker (`workers/cases/`: one Workflow class per case version,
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

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

/// The workers profile the edge run uses (appended to the fixture's
/// `profiles.toml`).
fn edge_profile(preview: bool) -> String {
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

[profiles.edge.api]
generators = ["ddl", "cornucopia_queries", "dto", "errors", "worker_scaffold"]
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
        api -> cloudflare.durableObjects
        database -> cloudflare.d1
    }
}

deployment edgeLive for SupportDesk {
    use edge
}
"#;

fn prepare(root: &Path, preview: bool) {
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
    profiles.push_str(&edge_profile(preview));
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
    on_big_stack(move || {
        let root = tempfile::tempdir().unwrap();
        prepare(root.path(), preview);
        let result = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(run(root.path()));
        (root, result)
    })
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
    let worker = output.join("workers/cases");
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
        wrangler.contains("\"name\": \"case-runtime-cases\""),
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
    // The gateway forwards `/api/v1/cases/*` to the cases worker.
    let gateway = read(&output, "workers/gateway/wrangler.toml");
    assert!(gateway.contains("binding = \"CASES\""), "{gateway}");
    assert!(
        gateway.contains("service = \"case-runtime-cases\""),
        "{gateway}"
    );
    assert!(
        read(&output, "workers/gateway/src/worker.rs")
            .contains("(\"CASES\", \"case-runtime-cases\"),")
    );
}

#[test]
fn a_workflows_hosting_without_the_preview_is_refused_by_name() {
    let (root, result) = generate(false);
    let error = result.expect_err("the stub engine is not generated silently");
    assert!(error.contains("Validation"), "{error}");
    assert!(
        !root.path().join("out/workers/cases").exists(),
        "no tree written"
    );
}

/// `npm install` the worker's pinned toolchain and `tsc --noEmit` the emitted
/// source. Needs node + npm and registry access.
#[test]
#[ignore = "needs node, npm and the npm registry"]
fn generated_cases_worker_typechecks() {
    let (_root, result) = generate(true);
    let output = result.expect("the preview run generates");
    typecheck(&output.join("workers/cases"));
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
    let definition = std::fs::read_to_string(fixture_dir().join("support.case.json")).unwrap();
    let entries = vec![CaseEntry {
        domain: "api".into(),
        name: "RefundDesk".into(),
        definition_json: definition.trim().to_string(),
        version: "0123abcd89ef4567".into(),
        release: None,
        case_def_json: String::new(),
        node_json: String::new(),
    }];
    let files = render_workflows_plane(
        &tera,
        &project,
        &entries,
        "postgres",
        &[],
        root.path(),
        &root.path().join("migrations"),
    )
    .unwrap();
    for file in &files {
        std::fs::create_dir_all(file.path.parent().unwrap()).unwrap();
        std::fs::write(&file.path, &file.content).unwrap();
    }
    let worker = root.path().join("workers/cases");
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
    let check = Command::new("npx")
        .args(["tsc", "--noEmit", "-p", "tsconfig.json"])
        .current_dir(worker)
        .output()
        .expect("tsc runs");
    assert!(
        check.status.success(),
        "tsc --noEmit failed:\n{}{}",
        String::from_utf8_lossy(&check.stdout),
        String::from_utf8_lossy(&check.stderr)
    );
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
    let (_root, result) = generate(true);
    let output = result.expect("the preview run generates");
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
