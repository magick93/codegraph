//! Issue #873 (epic #872 C1) — the embedded CMMN case runtime.
//!
//! The `.cmmn` artifact reaches codegraph through the CM6 surface
//! (pherolang#436): `compile_cmmn_str` against the imported domains and the
//! pre-compiled design/actor/event/decision artifacts, then the ONE
//! reference lowering (`phero_backend_cmmn::generate`) to the cmmn-rs
//! engine's `CaseDefinition` JSON.
//!
//! The contract pinned here (node-free):
//!
//! - **One lowering.** Our ingest's definitions are byte-identical to the
//!   upstream goldens (`lending.case.json` / `support.case.json`) — the
//!   compiler's own examples — so a generated app executes exactly what the
//!   compiler validated.
//! - **The graph mirror.** Cases, roles, case-file items (types + bounds),
//!   plan items (kinds, performers, `execute`/`invokes` bindings, stage
//!   children), and the definition version (FNV-1a of the JSON) land on
//!   `CaseModelGraph`, sorted by source path, upsert by source path.
//! - **Hosting.** The `.deploy` `design "<path>#<Module>"` binding on the
//!   case's imported design names the hosting component.
//! - **Generation.** Definitions are embedded `include_str!` constants, the
//!   runtime fails fast at startup, the store migration carries the
//!   instance/plan-item/case-file/sentry tables with tenant RLS, and the
//!   app wiring (AppState slot, `pub mod cases;`) is presence-gated.
//! - **Cache.** A `.cmmn` edit busts the persisted-graph inputs hash.
//!
//! The compile half ("the lending and support cases load and start") lives in
//! `case_runtime_compile_tests`.

use std::path::{Path, PathBuf};

use codegraph_core::mock::MockEngine;
use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use tempfile::TempDir;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn fixture_path(name: &str) -> PathBuf {
    fixture_dir().join(name)
}

struct Fixture {
    root: TempDir,
    config: PathBuf,
    profiles: PathBuf,
    lending_mox: PathBuf,
    support_mox: PathBuf,
    lending_cmmn: PathBuf,
    support_cmmn: PathBuf,
    deploy: PathBuf,
}

/// Copy the committed fixture into a temp dir so generated output never
/// lands inside the checkout (the `machine_read_shape_tests` shape).
fn write_fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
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
        std::fs::copy(fixture_path(file), root.path().join(file)).unwrap();
    }
    std::fs::create_dir_all(root.path().join("tables")).unwrap();
    std::fs::copy(
        fixture_path("tables/refund-authority.md"),
        root.path().join("tables/refund-authority.md"),
    )
    .unwrap();
    Fixture {
        config: root.path().join("domains.toml"),
        profiles: root.path().join("profiles.toml"),
        lending_mox: root.path().join("lending.mox"),
        support_mox: root.path().join("support.mox"),
        lending_cmmn: root.path().join("lending.cmmn"),
        support_cmmn: root.path().join("support.cmmn"),
        deploy: root.path().join("support.deploy"),
        root,
    }
}

async fn generate(fixture: &Fixture, deploy: bool) -> PathBuf {
    let output = fixture.root.path().join("out");
    let mox_files = vec![fixture.lending_mox.clone(), fixture.support_mox.clone()];
    let cmmn_files = vec![fixture.lending_cmmn.clone(), fixture.support_cmmn.clone()];
    let deploy_files = if deploy {
        vec![fixture.deploy.clone()]
    } else {
        Vec::new()
    };
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &fixture.config,
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(fixture.profiles.clone()),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &deploy_files,
        cmmn_files: &cmmn_files,
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    })
    .await
    .expect("the case fixture generates");
    output
}

// ── D1: one lowering, byte-identical to the upstream goldens ────────────────

#[test]
fn lowering_matches_the_upstream_goldens() {
    for (cmmn, golden) in [
        ("lending.cmmn", "lending.case.json"),
        ("support.cmmn", "support.case.json"),
    ] {
        let compiled = codegraph::ingest::cmmn_ingest::read_and_compile_cmmn(&fixture_path(cmmn))
            .unwrap_or_else(|error| panic!("{cmmn} must compile: {error}"));
        assert_eq!(
            compiled.definitions.len(),
            1,
            "{cmmn} lowers exactly one case"
        );
        let expected = std::fs::read_to_string(fixture_path(golden)).unwrap();
        assert_eq!(
            compiled.definitions[0].json, expected,
            "{cmmn} must lower byte-identically to the upstream golden {golden}"
        );
    }
}

// ── The graph mirror ────────────────────────────────────────────────────────

#[tokio::test]
async fn ingest_lands_cases_roles_case_file_and_plan_items() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    let stats = codegraph::ingest::cmmn_ingest::ingest_cmmn_files(
        &engine,
        &[fixture.lending_cmmn.clone(), fixture.support_cmmn.clone()],
    )
    .await
    .unwrap();
    assert_eq!(stats.files, 2);
    assert_eq!(stats.cases, 2);

    let models = engine.get_case_models().await.unwrap();
    assert_eq!(
        models
            .iter()
            .map(|model| model.source_path.rsplit('/').next().unwrap())
            .collect::<Vec<_>>(),
        vec!["lending.cmmn", "support.cmmn"],
        "models sorted by source path"
    );

    let lending = models
        .iter()
        .find(|model| model.source_path.ends_with("lending.cmmn"))
        .unwrap();
    let case = &lending.cases[0];
    assert_eq!(case.name, "CommercialLoan");
    assert_eq!(case.roles.len(), 2);
    assert_eq!(case.roles[0].name, "relationship_manager");
    assert_eq!(case.roles[0].actor.as_deref(), Some("RelationshipManager"));
    assert_eq!(
        case.case_file
            .iter()
            .map(|item| (
                item.name.as_str(),
                item.type_name.as_str(),
                item.lower,
                item.upper
            ))
            .collect::<Vec<_>>(),
        vec![
            ("borrower", "Borrower", 0, Some(1)),
            ("financials", "FinancialStatements", 0, None),
        ]
    );
    let service = case
        .plan_items
        .iter()
        .find(|item| item.name == "ScoreApplication")
        .expect("the service task lands");
    assert_eq!(service.kind, "service");
    assert_eq!(
        service.execute.as_deref(),
        Some("lending.CreditAssessmentService.assess")
    );
    assert!(service.required);
    let stage = case
        .plan_items
        .iter()
        .find(|item| item.name == "Assessment")
        .expect("the stage lands");
    assert_eq!(stage.kind, "stage");
    assert_eq!(
        stage.children,
        vec![
            "CreditAssessment".to_string(),
            "ScoreApplication".to_string(),
            "AssessmentComplete".to_string()
        ]
    );
    assert!(stage.children.iter().all(|child| !child.is_empty()));
    let milestone = case
        .plan_items
        .iter()
        .find(|item| item.name == "AssessmentComplete")
        .unwrap();
    assert_eq!(milestone.kind, "milestone");
    assert_eq!(
        case.definition_hash,
        codegraph_core::types::fnv1a64_hex(case.definition_json.as_bytes()),
        "the definition version is the JSON's content hash"
    );

    let support = models
        .iter()
        .find(|model| model.source_path.ends_with("support.cmmn"))
        .unwrap();
    let decision = support.cases[0]
        .plan_items
        .iter()
        .find(|item| item.name == "AssessAuthority")
        .expect("the decision task lands");
    assert_eq!(
        decision.invokes.as_deref(),
        Some("RefundDecisions.AssessRefund")
    );
}

#[tokio::test]
async fn reingesting_a_case_file_replaces_the_prior_model() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    for _ in 0..2 {
        codegraph::ingest::cmmn_ingest::ingest_cmmn_files(
            &engine,
            std::slice::from_ref(&fixture.lending_cmmn),
        )
        .await
        .unwrap();
    }
    let models = engine.get_case_models().await.unwrap();
    assert_eq!(models.len(), 1, "upsert by source path, no duplicate");
}

// ── Hosting: the .deploy design binding ─────────────────────────────────────

#[tokio::test]
async fn deploy_design_binding_names_the_hosting_component() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    codegraph::ingest::cmmn_ingest::ingest_cmmn_files(
        &engine,
        std::slice::from_ref(&fixture.support_cmmn),
    )
    .await
    .unwrap();
    let compiled =
        codegraph::ingest::deploy_ingest::read_and_resolve_deploy(&fixture.deploy).unwrap();
    let graph = compiled.graph.expect("the deploy compiles");
    engine.ingest_deploy_model(&graph).await.unwrap();

    let entries = codegraph_generate::cases::collect_case_entries(&engine)
        .await
        .unwrap();
    let refund = entries
        .iter()
        .find(|entry| entry.name == "RefundDesk")
        .expect("the support case is embedded");
    assert_eq!(
        refund.domain, "api",
        "the component binding `design \"support.ddd#desk\"` hosts the case"
    );
}

// ── Generation ──────────────────────────────────────────────────────────────

/// The emitted file whose path ends with `suffix` (the profile's `output`
/// prefix makes the app root relative, so locate by suffix).
fn emitted(output: &Path, suffix: &str) -> PathBuf {
    let mut stack = vec![output.to_path_buf()];
    let mut matches: Vec<PathBuf> = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                matches.push(path);
            }
        }
    }
    // Deterministic: shortest path, then lexicographic (suffix hunts must
    // never depend on directory iteration order — the CI-only flake that
    // picked `domain-types/src/lib.rs` over the app's).
    matches.sort_by_key(|path| (path.components().count(), path.clone()));
    matches.into_iter().next().unwrap_or_else(|| {
        panic!(
            "no emitted file ending with `{suffix}` under {}",
            output.display()
        )
    })
}

#[tokio::test]
async fn generation_embeds_definitions_the_runtime_and_the_store() {
    let fixture = write_fixture();
    let output = generate(&fixture, true).await;

    // Locate the app tree from the emitted cases module (the profile's
    // `output` prefix makes the app root relative, and several crates carry
    // a `src/lib.rs`, so suffix hunts are ambiguous).
    let module_path = emitted(&output, "cases/mod.rs");
    let cases_dir = module_path.parent().unwrap().to_path_buf();
    let src_dir = cases_dir.parent().unwrap().to_path_buf();
    let app_dir = src_dir.parent().unwrap().to_path_buf();

    let module = std::fs::read_to_string(&module_path).expect("the case runtime module is emitted");
    for needle in [
        "include_str!(\"definitions/commercial_loan.json\")",
        "include_str!(\"definitions/refund_desk.json\")",
        "pub fn new(database_url: impl Into<String>) -> Result<Self, CaseRuntimeError>",
        "cmmn_json::deserialize_case_definition",
        "CaseEngine::new",
        "pub const DEFINITIONS",
    ] {
        assert!(
            module.contains(needle),
            "missing `{needle}` in cases/mod.rs"
        );
    }
    // Startup fails fast: the server constructs the runtime with `?` — a
    // definition error aborts boot instead of disabling the plane.
    let server = std::fs::read_to_string(src_dir.join("server.rs")).unwrap();
    assert!(server.contains("crate::cases::CaseRuntime::new(database_url)?"));
    let app_state = std::fs::read_to_string(src_dir.join("app_state.rs")).unwrap();
    assert!(
        app_state.contains("pub case_runtime: Option<std::sync::Arc<crate::cases::CaseRuntime>>")
    );
    let lib = std::fs::read_to_string(src_dir.join("lib.rs")).unwrap();
    assert!(lib.contains("pub mod cases;"));
    let cargo = std::fs::read_to_string(app_dir.join("Cargo.toml")).unwrap();
    assert!(cargo.contains("cmmn-engine = { git = \"https://github.com/yestechgroup/cmmn-rs\""));
    assert!(cargo.contains("postgres = { version = \"0.19\""));

    let lending_definition =
        std::fs::read_to_string(cases_dir.join("definitions/commercial_loan.json")).unwrap();
    let upstream = std::fs::read_to_string(fixture_path("lending.case.json")).unwrap();
    assert_eq!(lending_definition.trim_end(), upstream.trim_end());

    let repository = std::fs::read_to_string(cases_dir.join("repository.rs")).unwrap();
    for needle in [
        "impl CaseRepository for PgCaseRepository",
        "platform.case_instance",
        "platform.case_plan_item",
        "platform.case_file_item",
        "platform.case_sentry_history",
        "SET LOCAL ROLE app_user",
        "ON CONFLICT (id) DO NOTHING",
        "RepoError::Conflict",
    ] {
        assert!(
            repository.contains(needle),
            "missing `{needle}` in cases/repository.rs"
        );
    }

    let migration =
        std::fs::read_to_string(app_dir.join("migrations/024000_case_runtime.sql")).unwrap();
    for table in [
        "platform.case_definition",
        "platform.case_instance",
        "platform.case_plan_item",
        "platform.case_file_item",
        "platform.case_sentry_history",
    ] {
        assert!(
            migration.contains(table),
            "missing {table} in the migration"
        );
    }
    assert!(migration.contains("definition_version"));
    assert!(migration.contains("tenant_isolation_case_instance"));
    assert!(migration.contains("public.get_current_org_id()"));
}

#[tokio::test]
async fn a_run_without_case_files_emits_nothing() {
    let fixture = write_fixture();
    let output = fixture.root.path().join("out-none");
    let mox_files = vec![fixture.lending_mox.clone()];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &fixture.config,
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(fixture.profiles.clone()),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        cmmn_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    })
    .await
    .expect("a case-less run generates");
    assert!(!output.join("src/cases").exists());
    assert!(!output.join("migrations/024000_case_runtime.sql").exists());
    let app_state = std::fs::read_to_string(emitted(&output, "src/app_state.rs")).unwrap();
    assert!(!app_state.contains("case_runtime"));
}

// ── Graph cache inputs ──────────────────────────────────────────────────────

#[test]
fn cmmn_files_are_part_of_the_graph_cache_inputs() {
    let root = tempfile::tempdir().unwrap();
    let domains_path = root.path().join("domains.toml");
    std::fs::write(
        &domains_path,
        "[domains.lending]\nlabel = \"Lending\"\nschema_dir = \"lending\"\npostgres_schema = \"lending\"\n",
    )
    .unwrap();
    let cmmn = root.path().join("lending.cmmn");
    std::fs::write(
        &cmmn,
        std::fs::read_to_string(fixture_path("lending.cmmn")).unwrap(),
    )
    .unwrap();
    let collect = |cmmn: &[PathBuf]| {
        codegraph::artifact::collect_run_inputs(
            None,
            None,
            &domains_path,
            &[],
            &[],
            &[],
            &[],
            &[],
            cmmn,
            &[],
            &[],
        )
        .unwrap()
    };
    let with = collect(std::slice::from_ref(&cmmn));
    assert!(with.iter().any(|file| file.path.ends_with("lending.cmmn")));
    let before = codegraph::artifact::inputs_hash(&with);
    let without = collect(&[]);
    assert_ne!(
        before,
        codegraph::artifact::inputs_hash(&without),
        "a .cmmn file is a cache input"
    );
}

// ── Doctor ──────────────────────────────────────────────────────────────────

#[test]
fn doctor_verifies_case_files() {
    let args = codegraph::init::commands::DoctorArgs {
        config: fixture_path("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(fixture_path("profiles.toml")),
        mox_files: vec![fixture_path("lending.mox"), fixture_path("support.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        cmmn_files: vec![fixture_path("lending.cmmn"), fixture_path("support.cmmn")],
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    };
    let summary = codegraph::init::commands::cmd_doctor(&args).expect("doctor runs");
    assert_eq!(summary.hard_failures, 0, "both case files compile");
}

#[test]
fn doctor_fails_a_broken_case_file() {
    let root = tempfile::tempdir().unwrap();
    let broken = root.path().join("broken.cmmn");
    std::fs::write(
        &broken,
        "import \"missing.mox\"\ncase Broken {\n    stage S {\n        task T { performer: nobody; }\n    }\n}\n",
    )
    .unwrap();
    let args = codegraph::init::commands::DoctorArgs {
        config: fixture_path("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(fixture_path("profiles.toml")),
        mox_files: vec![fixture_path("lending.mox")],
        rosetta_files: vec![],
        ddd_files: vec![],
        evt_files: vec![],
        deploy_files: vec![],
        cmmn_files: vec![broken],
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    };
    let error = codegraph::init::commands::cmd_doctor(&args)
        .expect_err("a broken .cmmn is a hard doctor failure");
    assert!(
        error.to_string().contains("hard check"),
        "the hard failure is reported: {error}"
    );
}
