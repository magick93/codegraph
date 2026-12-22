//! IFML codegen validation gate (Wave A).
//!
//! Full-stack harness: runs the complete pipeline (schemas + classifier +
//! domains.toml + profiles.toml + IFML DSL) into a fixed gate root
//! (`target/ifml-gate/`), writes the gate-owned extras (vite `/api` proxy,
//! playwright config, ui stubs, #205 sweep spec), then drives four
//! validation stages:
//!
//! - T0 `gate_full_stack_boots`: migrations on a fresh Postgres DB, build and
//!   boot the generated axum server, wait for `/health`.
//! - T1 `generated_app_typechecks`: `svelte-check` over the generated pages.
//! - T2 `generated_app_builds`: `vite build` produces `dist/`.
//! - T3 `specs_pass_against_real_api`: generated Playwright specs against the
//!   app served via `vite preview` with `/api` proxied to the booted axum
//!   server, asserting zero failures and expected test categories.
//! - T4 `regen_after_view_removal_stays_green`: removes one view from the
//!   .ifml fixture, regenerates into the same root, reruns T1-T3 assertions.
//!
//! Every test is `#[ignore]`-gated (run with `cargo test -p codegraph --test
//! ifml_codegen_gate -- --ignored`) and auto-skips with a printed reason when
//! node/npx, a chromium install, or Postgres is unavailable.
//!
//! The reusable harness pieces (process helpers, npm project management,
//! Postgres provisioning, axum server build/boot, Playwright runs, and the
//! scaffolding writers) live in `tests/test_framework/`; this file keeps the
//! gate's fixture knowledge plus the test functions.
//!
//! The SvelteKit skeleton (package.json, tsconfig, app shell, …) is expected
//! from the GENERATOR (G1, Wave B); the gate no longer writes it. The vite
//! proxy, playwright config, ui stubs, and sweep spec stay gate-owned.
//! Generator-emitted files are never overwritten.
//!
//! Persistent dir (issue #694): `target/ifml-gate/` survives across runs so the
//! npm install and the cargo cache stay warm, but the generated app tree is
//! deleted before every provision ([`reset_generated_app`]) — only
//! `svelte/node_modules` (the content-keyed install cache) is kept. Without
//! that, a file an older generation emitted (a removed view's route dir or page
//! class, a renamed module) is typechecked by T1 and matched by the playwright
//! `testDir` glob in T3, which is a stale artifact read as this run's signal.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use codegraph_core::traits::GraphQuerier;

#[path = "test_framework/mod.rs"]
mod test_framework;

use test_framework::axum_server;
use test_framework::extras::write_extras;
use test_framework::node_project::NodeProject;
use test_framework::playwright;
use test_framework::postgres::{GateDb, resolve_base_target};
use test_framework::process::{free_port, have_tool};

/// Serializes the whole gate so concurrent tests never race on the shared
/// gate root, the generated crate build lock, or the npm install directory.
static GATE_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

fn gate_lock() -> &'static tokio::sync::Mutex<()> {
    GATE_LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

// ── Paths ────────────────────────────────────────────────────────────────────

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("codegraph crate lives at <repo>/crates/codegraph")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ifml_gate")
}

/// Fixed gate root (inside target/, already gitignored) so cargo target
/// caching and node_modules persist across runs.
fn gate_root() -> PathBuf {
    repo_root().join("target").join("ifml-gate")
}

fn fixture_home() -> PathBuf {
    gate_root().join("fixture")
}

fn app_dir() -> PathBuf {
    gate_root().join("app")
}

fn svelte_dir() -> PathBuf {
    app_dir().join("svelte")
}

fn gate_target_dir() -> PathBuf {
    gate_root().join("cargo-target")
}

fn logs_dir() -> PathBuf {
    gate_root().join("logs")
}

fn svelte_project() -> NodeProject {
    NodeProject::new(svelte_dir(), logs_dir())
}

// ── Environment / skip detection ─────────────────────────────────────────────

fn skip(reason: &str) {
    println!("skip: {reason}");
}

// ── Fixture staging ──────────────────────────────────────────────────────────

/// Copy the pristine fixture into the gate fixture home (config home for the
/// pipeline: domains.toml, classifier.toml, profiles.toml, schemas/, app.ifml,
/// policy.actor, refunds.mox). The previous staging is removed first so moves
/// and deletions in the fixture are reflected (stale schema files would be
/// re-ingested).
fn stage_fixture() -> Result<(), String> {
    let src = fixture_dir();
    let dst = fixture_home();
    if dst.exists() {
        fs::remove_dir_all(&dst).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&dst).map_err(|e| e.to_string())?;
    copy_tree(&src, &dst)
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let ty = entry.file_type().map_err(|e| e.to_string())?;
        let target = dst.join(entry.file_name());
        if ty.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// Remove one top-level `view "Name" { ... }` block from an .ifml file,
/// tracking brace depth so nested blocks stay intact. Every top-level
/// `navigate("Name")` outcome referencing the removed view goes too — the
/// #591 front door proves every navigate target (E0105), so a removal that
/// leaves a dangling reference is a compile error, exactly as authored.
fn remove_view_from_ifml(path: &Path, view: &str) -> Result<usize, String> {
    let content = fs::read_to_string(path).map_err(|e| e.to_string())?;
    let marker = format!("view \"{view}\" {{");
    let Some(start) = content.find(&marker) else {
        return Err(format!("view {view} not found in {}", path.display()));
    };
    let bytes = content.as_bytes();
    let mut depth = 0usize;
    let mut end = start;
    while end < bytes.len() {
        match bytes[end] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    end += 1;
                    break;
                }
            }
            _ => {}
        }
        end += 1;
    }
    let mut out = String::with_capacity(content.len());
    out.push_str(&content[..start]);
    out.push_str(&content[end..]);
    let removed = content.len() - out.len();
    // Strip the event handlers that navigate to the removed view (one
    // `on <evt> -> navigate("Name"...);` declaration per line).
    let mut lines: Vec<String> = out.lines().map(str::to_string).collect();
    let navigate_marker = format!("navigate(\"{view}\")");
    lines.retain(|line| !line.contains(&navigate_marker));
    let removed = removed + (out.len() - lines.join("\n").len());
    fs::write(path, lines.join("\n") + "\n").map_err(|e| e.to_string())?;
    Ok(removed)
}

// ── Pipeline (codegraph run semantics, in-process) ───────────────────────────

/// Full pipeline: schemas + classifier + domains.toml + profiles.toml + IFML
/// into `target/ifml-gate/app`. Uses a fresh in-memory Grafeo engine per run.
async fn run_pipeline() -> Result<(), String> {
    let home = fixture_home();
    let output = app_dir();
    fs::create_dir_all(&output).map_err(|e| e.to_string())?;

    let config = codegraph_config::config::parse_domain_config(&home.join("domains.toml"))
        .map_err(|e| e.to_string())?;
    let classifier =
        codegraph_classifier::config::parse_classifier_config(&home.join("classifier.toml"))
            .map_err(|e| e.to_string())?;
    let registry = codegraph::profile::CapabilityRegistry::new();
    let resolved =
        codegraph::profile::load_and_resolve_profile(&home.join("profiles.toml"), "gate", None)
            .map_err(|e| e.to_string())?;
    let plan = codegraph::profile::BuildPlan::from_profile(&resolved, &registry)
        .map_err(|e| e.to_string())?;

    let engine = codegraph_grafeo::GrafeoEngine::in_memory().map_err(|e| e.to_string())?;

    let empty_entities = std::collections::HashSet::new();
    let ui_overrides = codegraph_config::UiOverrideConfig::default();
    codegraph::ingest::async_ingest::ingest_schemas(
        &engine,
        &home.join("schemas"),
        &classifier,
        &empty_entities,
        &ui_overrides,
        &config.defaults.type_suffix,
    )
    .await
    .map_err(|e| e.to_string())?;

    let ifml_path = home.join("app.ifml");
    // WS6: the gate goes through the SAME front door the driver uses
    // (issue #591) — compile + checker + the declaration-backed manifest —
    // instead of a bare parse, so the manifest node persists exactly as a
    // real run's does and the action spec family exercises the same graph.
    let compiled = codegraph::ifml_compile::compile_and_check_ifml(&ifml_path)
        .map_err(|e| format!("front door {}: {e}", ifml_path.display()))?;
    for lint in &compiled.lints {
        eprintln!("warning: ifml: {lint}");
    }
    codegraph::ingest::ifml_ingest::ingest_ifml_model(
        &engine,
        &compiled.compilation.model,
        &codegraph::ingest::ifml_ingest::EntityTitles::from_graph(&engine, "Type")
            .await
            .unwrap(),
    )
    .await
    .map_err(|e| e.to_string())?;
    codegraph::ingest::ifml_ingest::ingest_ifml_manifest(
        &engine,
        &compiled.manifest,
        &[ifml_path.display().to_string()],
    )
    .await
    .map_err(|e| e.to_string())?;
    codegraph::ifml_actor_import::ingest_actor_imports(
        &engine,
        &engine,
        &compiled.compilation.model,
        &ifml_path,
    )
    .await
    .map_err(|e| e.to_string())?;

    // WS6: the `.ddd` design (service ops + the escalation machine) — the
    // same compile path `ingest_ddd_files` always uses, imported mox
    // resolved relative to the file.
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &engine,
        &engine,
        &[home.join("refunds.ddd")],
        &config,
    )
    .await
    .map_err(|e| e.to_string())?;

    codegraph::ingest::api_ingest::ingest_api_model(&engine, &config)
        .await
        .map_err(|e| e.to_string())?;

    let classifier_types: std::collections::HashSet<String> = classifier
        .primitive_wrappers
        .keys()
        .cloned()
        .chain(classifier.array_wrappers.keys().cloned())
        .chain(classifier.range_wrappers.keys().cloned())
        .chain(
            classifier
                .composite_wrappers
                .iter()
                .map(|cw| cw.schema.clone()),
        )
        .collect();
    let all_data = engine
        .get_classification_data()
        .await
        .map_err(|e| e.to_string())?;
    let auto_classifier =
        codegraph::classify::AutoClassifier::new(classifier_types, classifier.naming_rules.clone());
    let mut entity_names = std::collections::HashSet::new();
    let mut sorted_domains: Vec<&String> = config.domains.keys().collect();
    sorted_domains.sort();
    for domain_name in &sorted_domains {
        let domain_entry = &config.domains[domain_name.as_str()];
        let domain_schemas: Vec<_> = all_data
            .iter()
            .filter(|d| d.domain.as_deref() == Some(domain_name.as_str()))
            .cloned()
            .collect();
        let result = auto_classifier.classify_domain(domain_name, domain_entry, &domain_schemas);
        for score in &result.entities {
            entity_names.insert(score.title.clone());
        }
    }
    for domain_entry in config.domains.values() {
        for entity in &domain_entry.entities {
            entity_names.insert(entity.clone());
        }
    }
    codegraph::ingest::async_ingest::reclassify_with_entities(&engine, &engine, &entity_names)
        .await
        .map_err(|e| e.to_string())?;

    let templates = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera =
        codegraph::generate::template_engine::create_tera(&templates).map_err(|e| e.to_string())?;

    let workspace = repo_root();
    let type_contracts = workspace.join("crates/codegraph-type-contracts");
    let workflow = workspace.join("crates/codegraph-workflow");
    let domain_types_dir = output.join("domain-types");

    // ux-rules resolution (issue #303), mirroring the driver's
    // `effective_ux_rules`: the built-in ux-default pack when the resolved
    // plan enables the feature, with the fixture's ux-rules.toml merged
    // over it (project rules shadow pack rules per selector tier).
    let ux_rules = if plan.ux_rules {
        let pack = codegraph_config::builtin_ux_rules()
            .map_err(|e| format!("built-in ux pack failed to parse: {e}"))?
            .rules;
        let override_path = home.join("ux-rules.toml");
        let rules = if override_path.exists() {
            let parsed = codegraph_config::load_ux_rules(&override_path)
                .map_err(|e| format!("load ux-rules.toml: {e}"))?;
            for warning in &parsed.warnings {
                eprintln!("  WARN ux-rules: {warning}");
            }
            codegraph_config::merge(&parsed.rules, &pack)
        } else {
            pack
        };
        Some(rules)
    } else {
        None
    };

    let project_config = codegraph::generate::ProjectConfig {
        identity: codegraph::generate::IdentityConfig {
            app_name: "ifml-gate-app".into(),
            lib_name: "cosmos".into(),
            domain_types_crate: "gate_domain_types".into(),
            api_title: "IFML Gate API".into(),
            generator_name: "codegraph-gate".into(),
            api_version: config.defaults.api_version.clone(),
            ..Default::default()
        },
        paths: codegraph::generate::PathsConfig {
            domain_types_base: "domain-types".into(),
            type_contracts_base: type_contracts.to_string_lossy().to_string(),
            codegraph_workflow_base: workflow.to_string_lossy().to_string(),
            ..Default::default()
        },
        database: codegraph::generate::DatabaseConfig {
            database_target: codegraph::generate::db::dialect::DatabaseTarget::Postgres,
            persistence_provider: codegraph::profile::PersistenceProvider::SeaOrm,
        },
        deployment: codegraph::generate::DeploymentConfig {
            deployment_topology: codegraph::profile::DeploymentTopology::Monolith,
        },
        codegen: codegraph::generate::CodegenConfig {
            types_import_prefix: config.defaults.types_import_prefix.clone(),
            // The fixture's profile features must reach the generators the
            // same way the driver threads them — the inline literal
            // previously dropped them all (the auth surface silently
            // never emitted; issue #557 adds the remote-functions plane).
            ifml_e2e_auth: plan.ifml_e2e_auth,
            ifml_remote_functions: plan.ifml_remote_functions,
            ifml_tanstack_forms: plan.ifml_tanstack_forms,
            entity_form: plan.entity_form,
            ui_live_queries: plan.ui_live_queries,
            ..Default::default()
        },
        cargo: codegraph::generate::CargoConfig {
            extra_dependencies: format!(
                "codegraph-workflow = {{ path = \"{}\" }}\n\
                 codegraph-type-contracts = {{ path = \"{}\" }}",
                workflow.display(),
                type_contracts.display(),
            ),
            ..Default::default()
        },
        ux: codegraph::generate::UxConfig {
            ux: ux_rules.clone(),
        },
        ..Default::default()
    };

    // The fixture's OWN component mappings (issue #303): loaded WITHOUT the
    // built-in shadcn-svelte pack so collection components stay UNMAPPED and
    // the fallback tables render — the chips/money/actions markup the ux
    // specs assert. The fixture maps every non-collection slot the pack used
    // to resolve (Button/Dialog/Card/NavigationMenu/Tabs), so the pre-#303
    // page shapes and testids hold unchanged.
    let fixture_mappings_path = home.join("ifml-components.toml");
    let pack = if fixture_mappings_path.exists() {
        codegraph_config::IfmlComponentMappings::load(&fixture_mappings_path)
            .map_err(|e| e.to_string())?
    } else {
        codegraph_config::IfmlComponentMappings::default()
    };
    let hooks_tmp = tempfile::tempdir().map_err(|e| e.to_string())?;

    let report =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            db: &engine,
            config: &config,
            output_dir: &output,
            tera: &tera,
            ui_overrides: &ui_overrides,
            ui_domains: &codegraph_config::UiDomainConfig::default(),
            schema_base_dir: &home.join("schemas"),
            seed_config: None,
            domain_types_base: Some(&domain_types_dir),
            hooks_base: Some(hooks_tmp.path()),
            ext_points: None,
            integration_manifests: None,
            build_plan: Some(&plan),
            profile_name: "default",
            ifml_frameworks: vec!["svelte".to_string()],
            ifml_components: Some(&pack),
            ux_rules: ux_rules.clone(),
            project_config: Some(&project_config),
            emdash_plugins: None,
            domain_config_dir: Some(&home),
        })
        .await
        .map_err(|e| e.to_string())?;

    if report.has_errors() {
        return Err(format!(
            "generation reported errors: {:#?}",
            report
                .errors
                .iter()
                .map(|e| format!("{}/{}: {}", e.entity, e.generator, e.source))
                .collect::<Vec<_>>()
        ));
    }
    Ok(())
}

// ── Shared setup ─────────────────────────────────────────────────────────────

async fn ensure_generated() -> Result<(), String> {
    reset_generated_app()?;
    stage_fixture()?;
    run_pipeline().await?;
    write_extras(&svelte_dir())?;
    isolate_generated_workspace()
}

/// Delete the generated app tree before regenerating (issue #694).
///
/// The gate root is persistent so the npm install and the cargo cache stay warm
/// across runs — that is the point of `target/ifml-gate/`. The generated SOURCE
/// must not be: a file an older generation emitted (a removed view's route dir,
/// a renamed page class, a retired module) is typechecked by T1 and matched by
/// the playwright `testDir` glob in T3, i.e. read as this run's signal. T4's
/// stale-sweep assertion is unaffected — it removes a view and regenerates
/// WITHIN one provision.
///
/// `svelte/node_modules` is the one survivor: it is the npm install cache,
/// content-keyed by [`NodeProject::ensure_install`] against `package.json`, and
/// re-installing it costs minutes. It is stashed across the wipe (a rename on
/// one filesystem, no copy).
fn reset_generated_app() -> Result<(), String> {
    reset_generated_app_in(&gate_root())
}

/// [`reset_generated_app`] over an explicit gate root, so the #694 rule is
/// unit-testable without a 20-minute provision (the `review_fixture_gate`
/// precedent: the pin plants a simulated older generation and asserts the
/// reset removes the generated source while keeping the install cache).
fn reset_generated_app_in(root: &Path) -> Result<(), String> {
    let app = root.join("app");
    if !app.exists() {
        return Ok(());
    }
    let keep = app.join("svelte").join("node_modules");
    let stash = root.join("node_modules.stash");
    let stashed = keep.is_dir();
    if stashed {
        let _ = fs::remove_dir_all(&stash);
        fs::rename(&keep, &stash).map_err(|e| format!("stash {}: {e}", keep.display()))?;
    }
    if let Err(e) = fs::remove_dir_all(&app) {
        if stashed {
            let _ = fs::rename(&stash, &keep);
        }
        return Err(format!("wipe generated app tree {}: {e}", app.display()));
    }
    fs::create_dir_all(&app).map_err(|e| e.to_string())?;
    if stashed {
        fs::create_dir_all(app.join("svelte")).map_err(|e| e.to_string())?;
        fs::rename(&stash, &keep).map_err(|e| format!("restore {}: {e}", keep.display()))?;
    }
    println!(
        "provision: wiped the generated app tree {} (kept the node_modules install cache)",
        app.display()
    );
    Ok(())
}

/// The generated app manifest must not claim membership of the codegraph
/// workspace (cargo refuses to build non-member packages inside the workspace
/// tree). Appending an empty `[workspace]` table makes the generated crate
/// its own workspace root — the same effect `codegraph init` achieves with
/// `exclude = ["generated"]`. Idempotent: the generator rewrites its manifest
/// on every run and the gate re-appends afterwards.
fn isolate_generated_workspace() -> Result<(), String> {
    let manifest = app_dir().join("Cargo.toml");
    let content = fs::read_to_string(&manifest).map_err(|e| e.to_string())?;
    if !content.contains("[workspace]") {
        fs::write(&manifest, format!("{content}\n[workspace]\n")).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The #694 reset's executable contract: a simulated older generation's files
/// go, the content-keyed `node_modules` install cache and the cargo cache
/// beside the app stay, and no stash directory is left behind.
///
/// TEETH: dropping the `remove_dir_all(&app)` (or the stash restore) fails
/// this test; the live T0-T4 assertions alone cannot see the reset regress
/// until an artifact actually goes stale.
#[test]
fn reset_generated_app_sweeps_the_source_and_keeps_the_caches() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let app = root.join("app");
    let plant = |rel: &str, body: &str| {
        let path = app.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    };
    // A removed view's route dir + page class, a generated manifest.
    plant("src/routes/removedview/+page.svelte", "<!-- gone -->");
    plant("tests/pages/removed-view-page.ts", "// gone");
    plant("Cargo.toml", "[package]\nname = \"app\"\n");
    // The install cache (content-keyed by `NodeProject::ensure_install`).
    plant("svelte/node_modules/marker", "installed");
    plant("svelte/package.json", "{}");
    // The cargo cache lives beside the app, not inside it.
    let cargo_cache = root.join("cargo-target/debug/marker");
    fs::create_dir_all(cargo_cache.parent().unwrap()).unwrap();
    fs::write(&cargo_cache, "compiled").unwrap();

    reset_generated_app_in(root).expect("reset");

    assert!(app.is_dir(), "the app dir is recreated");
    for stale in [
        "src/routes/removedview/+page.svelte",
        "tests/pages/removed-view-page.ts",
        "Cargo.toml",
        "svelte/package.json",
    ] {
        assert!(
            !app.join(stale).exists(),
            "stale generated file {stale} survived the reset"
        );
    }
    assert!(
        app.join("svelte/node_modules/marker").is_file(),
        "the node_modules install cache must survive the wipe"
    );
    assert!(
        cargo_cache.is_file(),
        "the cargo cache beside the app must survive the wipe"
    );
    assert!(
        !root.join("node_modules.stash").exists(),
        "the stash must be consumed, never left for the next run"
    );
}

// ── Tests ────────────────────────────────────────────────────────────────────

/// T0: migrations on a fresh DB, build + boot the generated axum server,
/// wait for /health.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "full-stack gate: run with --ignored (needs node, chromium, postgres)"]
async fn gate_full_stack_boots() {
    let _guard = gate_lock().lock().await;
    if !have_tool("cargo") {
        skip("cargo not found");
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        skip("no usable postgres (DATABASE_URL + docker fallback failed)");
        return;
    };

    ensure_generated().await.unwrap();

    let db = GateDb::create(base).await.unwrap();
    db.apply_prelude().await.unwrap();
    db.apply_migrations(&app_dir().join("migrations"))
        .await
        .unwrap();

    let result = async {
        let bin = axum_server::build_app(
            &app_dir().join("Cargo.toml"),
            &repo_root(),
            &gate_target_dir(),
            &logs_dir(),
            "ifml-gate-app",
        )?;
        let database_url = db.url();
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", database_url.as_str()),
                ("SUPABASE_JWT_SECRET", "ifml-gate-test-secret"),
                ("APP_NAME", "ifml-gate-app"),
            ],
            "ifml-gate-app",
            &logs_dir(),
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}

/// T1: the generated svelte app typechecks (svelte-check, zero errors).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "full-stack gate: run with --ignored (needs node)"]
async fn generated_app_typechecks() {
    let _guard = gate_lock().lock().await;
    if !have_tool("node") || !have_tool("npx") {
        skip("node/npx not found");
        return;
    }

    ensure_generated().await.unwrap();
    let project = svelte_project();
    project.ensure_install().unwrap();
    project.sync_sveltekit().unwrap();

    let Ok((ok, output)) = project.run_check() else {
        panic!("failed to launch svelte-check");
    };
    if !ok {
        panic!(
            "svelte-check reported errors (exit != 0). Output head:\n{}",
            output.lines().take(80).collect::<Vec<_>>().join("\n")
        );
    }
    let errors = output
        .lines()
        .filter(|l| l.contains("Error:") || l.starts_with("Error: "))
        .count();
    // TODO(#728): dead weight, kept only so this call site does not change
    // shape in the parser PR. `run_check` prints the COLOURISED human shape,
    // so a count over `Error:` text is blind under CI — and it cannot fire
    // anyway: the `!ok` panic above already handles "there were errors".
    // The entity gate parses the machine format
    // (`NodeProject::run_check_machine`); this gate should either adopt it
    // or delete the count.
    assert_eq!(
        errors, 0,
        "svelte-check reported {errors} errors:\n{output}"
    );
}

/// T2: the generated svelte app builds (vite build produces dist/).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "full-stack gate: run with --ignored (needs node)"]
async fn generated_app_builds() {
    let _guard = gate_lock().lock().await;
    if !have_tool("node") || !have_tool("npx") {
        skip("node/npx not found");
        return;
    }

    ensure_generated().await.unwrap();
    let project = svelte_project();
    project.ensure_install().unwrap();
    project.sync_sveltekit().unwrap();

    let ok = project.run_build().unwrap();
    assert!(ok, "vite build failed (see target/ifml-gate/logs)");
    // SvelteKit emits .svelte-kit/output/{client,server} rather than dist/.
    let svelte = svelte_dir();
    assert!(
        svelte.join(".svelte-kit/output/client").is_dir()
            && svelte.join(".svelte-kit/output/server").is_dir(),
        "vite build did not produce .svelte-kit/output artifacts"
    );
}

/// T3: the generated playwright specs pass against the real API.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "full-stack gate: run with --ignored (needs node, chromium, postgres)"]
async fn specs_pass_against_real_api() {
    let _guard = gate_lock().lock().await;
    if !have_tool("node") || !have_tool("npx") {
        skip("node/npx not found");
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        skip("no usable postgres (DATABASE_URL + docker fallback failed)");
        return;
    };

    ensure_generated().await.unwrap();
    let project = svelte_project();
    project.ensure_install().unwrap();
    project.sync_sveltekit().unwrap();
    let Ok(()) = playwright::install_chromium(&project) else {
        skip("chromium not available and install failed");
        return;
    };

    let db = GateDb::create(base).await.unwrap();
    db.apply_prelude().await.unwrap();
    db.apply_migrations(&app_dir().join("migrations"))
        .await
        .unwrap();
    let api_key = db.provision_api_key().await.unwrap();

    let result = async {
        let bin = axum_server::build_app(
            &app_dir().join("Cargo.toml"),
            &repo_root(),
            &gate_target_dir(),
            &logs_dir(),
            "ifml-gate-app",
        )?;
        let database_url = db.url();
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", database_url.as_str()),
                ("SUPABASE_JWT_SECRET", "ifml-gate-test-secret"),
                ("APP_NAME", "ifml-gate-app"),
            ],
            "ifml-gate-app",
            &logs_dir(),
        )
        .await?;
        let preview_port = free_port();
        let built = project.run_build()?;
        assert!(built, "vite build failed before the spec run");
        let report = playwright::run_specs(
            &project,
            &gate_root().join("playwright-report.json"),
            server.port,
            preview_port,
            &api_key,
        )?;
        println!(
            "gate: playwright report — passed {}, failed {}\n{}",
            report.passed,
            report.failed,
            report
                .titles
                .iter()
                .map(|t| format!("  - {t}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert_gate_specs(&report);
        assert_categories(&report.titles);
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}

/// The spec-run acceptance both T3 and T4 assert: ZERO failing specs. The
/// `EXPECTED_FAILURES` ledger from the #572 era is retired — the
/// denial-presentation collision (view-scoped POM roots) and the journey
/// arrival (`params.*` → `viewParams.*` binding lowering + created-id
/// navigation) are fixed, so any failure is a REAL regression.
fn assert_gate_specs(report: &playwright::SpecReport) {
    assert!(
        report.failed == 0,
        "{} spec(s) failed — see target/ifml-gate/playwright-report.json:\n{:#?}",
        report.failed,
        report.failures
    );
}

fn assert_categories(titles: &[String]) {
    let has = |pred: &dyn Fn(&str) -> bool| titles.iter().any(|t| pred(t));
    let render = has(&|t| t.starts_with("renders "));
    let persona_allow = has(&|t| {
        t.split_once(" views ")
            .map(|(actor, _)| !actor.is_empty())
            .unwrap_or(false)
            && t.starts_with("actor ")
    });
    let persona_deny = has(&|t| t.starts_with("actor ") && t.contains(" is redirected from "));
    let click_through = has(&|t| t.contains(" navigates to "));
    let validation = has(&|t| t == "form validation blocks empty submit");
    let round_trip = has(&|t| t == "form round trip persists changes");
    let workflow = has(&|t| t.starts_with("shows the initial workflow state for "));
    let workflow_transition = has(&|t| t.starts_with("transitions ") && t.contains(" to "));
    let create_via_ui = has(&|t| t.starts_with("create round trip persists a new refund request"));
    let details_values = has(&|t| t.starts_with("details shows the persisted values"));
    let ux = has(&|t| t.starts_with("ux "));
    let auth = has(&|t| t.contains("unauthenticated visit is redirected"))
        && has(&|t| t.contains("garbage API key"));
    let journeys = has(&|t| t.starts_with("journey: "));
    // WS6 action family: the action specs assert each status class the
    // server differentiates — 200 (ok leg), 409 (machine conflict),
    // 403 (op-level `when` denial), 501 (seam op) — through the POM.
    let action_ok = has(&|t| t.starts_with("action ") && t.contains("200"));
    let action_conflict = has(&|t| t.starts_with("action ") && t.contains("409"));
    let action_forbidden = has(&|t| t.starts_with("action ") && t.contains("403"));
    let action_seam = has(&|t| t.starts_with("action ") && t.contains("501"));
    // Media plane (issue #633): the modeled `input file` field lowers to a
    // real, non-value-bound upload control — asserted structurally (the
    // route 503s without a configured provider, so the round trip is the
    // entity plane's spec).
    let media = has(&|t| t.starts_with("media file control renders for "));
    // Machine read model (issue #817): render (badge + buttons equal the
    // kernel-derived payload), transition (click advances state + offered
    // set), and the 409 leg (a transition the read model does not offer —
    // the UI never rendered it; the read model and the kernel agree).
    let machine_render = has(&|t| {
        t.starts_with("machine read model for ") && t.contains("matches the rendered buttons")
    });
    let machine_transition = has(&|t| t.starts_with("machine transition advances "));
    let machine_conflict =
        has(&|t| t.contains("does not offer") && t.ends_with("is a 409 for claim_info"));

    let missing: Vec<&str> = [
        ("render", render),
        ("persona allow", persona_allow),
        ("persona deny", persona_deny),
        ("click-through", click_through),
        ("validation", validation),
        ("round trip", round_trip),
        ("workflow", workflow),
        ("workflow transition", workflow_transition),
        ("create via ui", create_via_ui),
        ("details values", details_values),
        ("ux", ux),
        ("auth", auth),
        ("journeys", journeys),
        ("action ok", action_ok),
        ("action conflict", action_conflict),
        ("action forbidden", action_forbidden),
        ("action seam", action_seam),
        ("media", media),
        ("machine render", machine_render),
        ("machine transition", machine_transition),
        ("machine 409", machine_conflict),
    ]
    .iter()
    .filter(|(_, present)| !present)
    .map(|(name, _)| *name)
    .collect();
    assert!(
        missing.is_empty(),
        "spec report is missing expected categories: {missing:?}\ntitles: {titles:?}"
    );

    // Dialog mapping coverage is structural: the modal view's page must
    // invoke the mapped Dialog component. Only checked while the view
    // exists — T4 removes HelpModal and regenerates.
    let help_modal_path = svelte_dir().join("src/routes/helpmodal/+page.svelte");
    if help_modal_path.exists() {
        let help_modal = fs::read_to_string(&help_modal_path).unwrap_or_default();
        assert!(
            help_modal.contains("<Dialog"),
            "HelpModal page should invoke the mapped Dialog component:\n{help_modal}"
        );
    }

    // Issue #200: sibling xor containers render ONE labeled wrapper inside
    // the landmark view's page and never as standalone routes. Structural
    // here; visibility is asserted by the gate-owned sweep spec.
    assert!(
        !svelte_dir()
            .join("src/routes/shipping/+page.svelte")
            .exists(),
        "nested containers must not be generated as standalone routes"
    );
    assert!(
        !svelte_dir()
            .join("src/routes/payment/+page.svelte")
            .exists(),
        "nested containers must not be generated as standalone routes"
    );

    // Issue #198 workflow UI v2: the details view of the workflow-bound
    // entity must render transition buttons (per valid from → to edge) with
    // the e2e-hook contract. The fixture's first transition is
    // draft → submitted; the fixture workflow config already sets
    // generate_action_endpoints = true so the POST target exists.
    let detail_path = svelte_dir().join("src/routes/refundrequestdetail/+page.svelte");
    if detail_path.exists() {
        let detail = fs::read_to_string(&detail_path).unwrap_or_default();
        assert!(
            detail.contains("data-testid=\"info-transition-submitted\""),
            "workflow-bound details page should render the draft→submitted transition button:\n{detail}"
        );
        assert!(
            detail.contains("data-transition-from=\"draft\"")
                && detail.contains("data-transition-to=\"submitted\""),
            "transition buttons carry data-transition-from/to hooks:\n{detail}"
        );
        // Issue #557: under the remote-functions plane the transition URL
        // lives in the view's server-executed data.remote.ts; the page
        // calls the export.
        let remote_module = svelte_dir().join("src/routes/refundrequestdetail/data.remote.ts");
        if remote_module.exists() {
            let module = fs::read_to_string(&remote_module).unwrap_or_default();
            assert!(
                detail.contains("transitionInfo({ id: viewParams.id, to })"),
                "the transition handler calls the server-executed command:\n{detail}"
            );
            assert!(
                module.contains("/actions/transition"),
                "the remote transition command posts the generated workflow_action endpoint:\n{module}"
            );
        } else {
            assert!(
                detail.contains("/actions/transition"),
                "the transition handler must call the generated workflow_action endpoint:\n{detail}"
            );
        }
    }
    let home_path = svelte_dir().join("src/routes/home/+page.svelte");
    if home_path.exists() {
        let home = fs::read_to_string(&home_path).unwrap_or_default();
        assert!(
            home.contains("data-testid=\"shipping-label\""),
            "Home page should carry the Shipping container label heading:\n{home}"
        );
        assert!(
            home.contains("data-testid=\"payment-label\""),
            "Home page should carry the Payment container label heading:\n{home}"
        );
        assert_eq!(
            home.matches("<Tabs testid=\"tabs\">").count(),
            1,
            "sibling xor containers must share exactly one mapped wrapper:\n{home}"
        );
    }

    // Issue #303: the ux fallback markup renders on the fixture's unmapped
    // list page (RefundRequestList "grid") — chip spans with tone variants,
    // the money column's right-aligned tabular figures, and the overflow
    // actions menu the second navigate event tiers into.
    let list_path = svelte_dir().join("src/routes/refundrequestlist/+page.svelte");
    if list_path.exists() {
        let list = fs::read_to_string(&list_path).unwrap_or_default();
        assert!(
            list.contains("data-testid=\"grid-chip\""),
            "fallback table page should render ux chip spans:\n{list}"
        );
        assert!(
            list.contains("data-chip-variant"),
            "ux chip spans should carry the data-chip-variant binding:\n{list}"
        );
        assert!(
            list.contains("text-right tabular-nums"),
            "money/quantity cells should right-align with tabular figures:\n{list}"
        );
        assert!(
            list.contains("data-testid=\"grid-actions\"")
                && list.contains("data-testid=\"grid-actions-menu\""),
            "a collection with second+ navigate events should render the row-actions menu:\n{list}"
        );
    }
}

/// T4: removing a view from the .ifml and regenerating into the same root
/// keeps the whole stack green (typecheck + build + specs).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "full-stack gate: run with --ignored (needs node, chromium, postgres)"]
async fn regen_after_view_removal_stays_green() {
    let _guard = gate_lock().lock().await;
    if !have_tool("node") || !have_tool("npx") {
        skip("node/npx not found");
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        skip("no usable postgres (DATABASE_URL + docker fallback failed)");
        return;
    };

    // Full generation first, so the removal path regenerates into a tree
    // that previously contained the view.
    ensure_generated().await.unwrap();

    stage_fixture().unwrap();
    let removed = remove_view_from_ifml(&fixture_home().join("app.ifml"), "HelpModal").unwrap();
    assert!(removed > 100, "expected to remove the HelpModal block");
    run_pipeline().await.unwrap();
    write_extras(&svelte_dir()).unwrap();
    // Wave B fix: the regeneration rewrites the generated Cargo.toml, so the
    // workspace-isolation table appended by ensure_generated() must be
    // re-appended before the server build.
    isolate_generated_workspace().unwrap();

    // Stale POM cleanup pin (#318): the removed view's page class must be
    // swept by regeneration, the surviving views' page classes and the
    // kernel stay. The sweep lives in IfmlE2eTestGenerator::generate (the
    // `tests/pages/*-page.ts` staleness pass).
    let pages_dir = svelte_dir().join("tests").join("pages");
    assert!(
        !pages_dir.join("help-modal-page.ts").exists(),
        "removed view's page class (tests/pages/help-modal-page.ts) was not \
         swept by regeneration"
    );
    assert!(
        pages_dir.join("support").join("base-page.ts").exists()
            && pages_dir.join("support").join("ux-table.ts").exists(),
        "POM kernel (tests/pages/support/) must survive regeneration"
    );
    for page in [
        "admin-console-page.ts",
        "home-page.ts",
        "refund-request-detail-page.ts",
        "refund-request-form-page.ts",
        "refund-request-list-page.ts",
        "review-queue-page.ts",
    ] {
        assert!(
            pages_dir.join(page).exists(),
            "surviving page class {page} missing after regeneration"
        );
    }

    let project = svelte_project();

    // Wave B note: the full `run` pipeline does not clean stale route dirs of
    // removed views (clean_stale_ifml_routes only runs on the ifml-generate
    // path). Surface it loudly but do not mask the T1-T3 assertions below.
    if svelte_dir().join("src/routes/helpmodal").exists() {
        println!(
            "gate: WARNING removed view's route dir was not cleaned by regeneration \
             (stale-route cleaning is missing from the full pipeline)"
        );
    }

    project.ensure_install().unwrap();
    project.sync_sveltekit().unwrap();

    let Ok((typecheck_ok, output)) = project.run_check() else {
        panic!("failed to launch svelte-check");
    };
    assert!(
        typecheck_ok,
        "svelte-check failed after view removal:\n{}",
        output.lines().take(80).collect::<Vec<_>>().join("\n")
    );

    let build_ok = project.run_build().unwrap();
    assert!(build_ok, "vite build failed after view removal");

    let Ok(()) = playwright::install_chromium(&project) else {
        skip("chromium not available and install failed");
        return;
    };
    let db = GateDb::create(base).await.unwrap();
    db.apply_prelude().await.unwrap();
    db.apply_migrations(&app_dir().join("migrations"))
        .await
        .unwrap();
    let api_key = db.provision_api_key().await.unwrap();

    let result = async {
        let bin = axum_server::build_app(
            &app_dir().join("Cargo.toml"),
            &repo_root(),
            &gate_target_dir(),
            &logs_dir(),
            "ifml-gate-app",
        )?;
        let database_url = db.url();
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", database_url.as_str()),
                ("SUPABASE_JWT_SECRET", "ifml-gate-test-secret"),
                ("APP_NAME", "ifml-gate-app"),
            ],
            "ifml-gate-app",
            &logs_dir(),
        )
        .await?;
        let preview_port = free_port();
        let built = project.run_build()?;
        assert!(built, "vite build failed before the spec run");
        let report = playwright::run_specs(
            &project,
            &gate_root().join("playwright-report.json"),
            server.port,
            preview_port,
            &api_key,
        )?;
        assert_gate_specs(&report);
        assert_categories(&report.titles);
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}
