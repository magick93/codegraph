//! Issue #873 (epic #872 C1, rebased onto pherolang CM1 by batch B1) — the
//! embedded CMMN case runtime, fed by the cases a `.ddd` design OWNS.
//!
//! Cases reach codegraph only through their owning design (`case "<path>";`
//! members, ADR 0014): `read_and_compile_ddd` gathers the owned `.cmmn`
//! sources through `gather_ddd_app_imports` + `with_owned_cases`, and the
//! ONE reference lowering (`phero_backend_cmmn::generate_owned`) produces
//! the cmmn-rs engine's `CaseDefinition` JSON.
//!
//! The contract pinned here (node-free):
//!
//! - **One lowering.** Our ingest's definitions are byte-identical to the
//!   upstream goldens (`lending.case.json` / `support.case.json`).
//! - **The graph mirror.** Cases (owning module, version, `requires` +
//!   `requiresRef`, `emits`, emission, subscriptions), roles (+ `actorRef`),
//!   case-file items (types, bounds, `design`), plan items (kinds,
//!   performers, `execute`/`executeRef`, `invokes`/`invokesRef`,
//!   `requires`, milestone `emits`, entry/exit on-parts, stage children)
//!   and the definition version land on `CaseModelGraph`, one per owning
//!   `.ddd`, upsert by source path.
//! - **Hosting.** The `.deploy` `design "<path>#<Module>"` binding hosting
//!   the owning module names the hosting component.
//! - **Generation.** Definitions are embedded `include_str!` constants, the
//!   runtime fails fast at startup, the store migration carries the
//!   instance/plan-item/case-file/sentry tables with tenant RLS, and the
//!   app wiring is presence-gated.
//! - **Cache.** An owned `.cmmn` edit busts the persisted-graph inputs hash.
//! - **Doctor.** `--ddd-files` compiles and lowers the owned cases; a
//!   missing owned `.cmmn` is E0417, a hard failure.
//!
//! The compile half ("the lending and support cases load and start") lives in
//! `case_runtime_compile_tests`.

use std::path::{Path, PathBuf};

use codegraph_core::mock::MockEngine;
use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use codegraph_core::types::CaseOnPartNode;
use tempfile::TempDir;

mod case_runtime_support;
use case_runtime_support::patch_support_for_generation;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn fixture_path(name: &str) -> PathBuf {
    fixture_dir().join(name)
}

const FIXTURE_FILES: &[&str] = &[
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
];

struct Fixture {
    root: TempDir,
    config: PathBuf,
    profiles: PathBuf,
    lending_mox: PathBuf,
    support_mox: PathBuf,
    lending_ddd: PathBuf,
    support_ddd: PathBuf,
    deploy: PathBuf,
}

/// Copy the committed fixture into a temp dir so generated output never
/// lands inside the checkout (the `machine_read_shape_tests` shape).
fn write_fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    for file in FIXTURE_FILES {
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
        lending_ddd: root.path().join("lending.ddd"),
        support_ddd: root.path().join("support.ddd"),
        deploy: root.path().join("support.deploy"),
        root,
    }
}

fn run_args<'a>(
    fixture: &'a Fixture,
    output: &'a Path,
    mox_files: &'a [PathBuf],
    ddd_files: &'a [PathBuf],
    deploy_files: &'a [PathBuf],
) -> codegraph::driver::RunArgs<'a> {
    codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &fixture.config,
        output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(fixture.profiles.clone()),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files,
        rosetta_files: &[],
        ddd_files,
        evt_files: &[],
        deploy_files,
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    }
}

async fn generate(fixture: &Fixture, deploy: bool) -> PathBuf {
    patch_support_for_generation(fixture.root.path());
    let output = fixture.root.path().join("out");
    let mox_files = vec![fixture.lending_mox.clone(), fixture.support_mox.clone()];
    let ddd_files = vec![fixture.lending_ddd.clone(), fixture.support_ddd.clone()];
    let deploy_files = if deploy {
        vec![fixture.deploy.clone()]
    } else {
        Vec::new()
    };
    codegraph::driver::run(run_args(
        fixture,
        &output,
        &mox_files,
        &ddd_files,
        &deploy_files,
    ))
    .await
    .expect("the case fixture generates");
    output
}

/// Compile one owning design and lower its owned cases.
fn owned_graph(ddd: &Path) -> codegraph_core::types::CaseModelGraph {
    let compiled = codegraph::ingest::ddd_ingest::read_and_compile_ddd(ddd)
        .unwrap_or_else(|e| panic!("{} must compile: {e}", ddd.display()));
    let errors: Vec<String> = compiled
        .compilation
        .diagnostics
        .iter()
        .filter(|(_, d)| d.is_error())
        .map(|(path, d)| format!("{path}: {}", d.message))
        .collect();
    assert!(
        errors.is_empty(),
        "{} must compile clean: {errors:?}",
        ddd.display()
    );
    codegraph::ingest::cmmn_ingest::owned_case_graph(&compiled)
        .unwrap_or_else(|e| panic!("{} owned cases must lower: {e}", ddd.display()))
        .unwrap_or_else(|| panic!("{} owns no case", ddd.display()))
}

/// Ingest the owned cases of the given designs through the production
/// ingest (`ingest_owned_cases`).
async fn ingest(engine: &MockEngine, ddds: &[PathBuf]) -> usize {
    let mut total = 0;
    let mut names = codegraph::ingest::cmmn_ingest::OwnedCaseNames::new();
    for ddd in ddds {
        let compiled = codegraph::ingest::ddd_ingest::read_and_compile_ddd(ddd).unwrap();
        total += codegraph::ingest::cmmn_ingest::ingest_owned_cases(
            engine, engine, &compiled, &mut names,
        )
        .await
        .unwrap();
    }
    total
}

// ── D1: one lowering, byte-identical to the upstream goldens ────────────────

#[test]
fn lowering_matches_the_upstream_goldens() {
    for (ddd, golden) in [
        ("lending.ddd", "lending.case.json"),
        ("support.ddd", "support.case.json"),
    ] {
        let graph = owned_graph(&fixture_path(ddd));
        assert_eq!(graph.cases.len(), 1, "{ddd} owns exactly one case");
        let expected = std::fs::read_to_string(fixture_path(golden)).unwrap();
        assert_eq!(
            graph.cases[0].definition_json, expected,
            "{ddd}'s owned case must lower byte-identically to the upstream golden {golden}"
        );
    }
}

// ── The graph mirror ────────────────────────────────────────────────────────

#[tokio::test]
async fn ingest_lands_cases_roles_case_file_and_plan_items() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    let cases = ingest(
        &engine,
        &[fixture.lending_ddd.clone(), fixture.support_ddd.clone()],
    )
    .await;
    assert_eq!(cases, 2);

    let models = engine.get_case_models().await.unwrap();
    assert_eq!(
        models
            .iter()
            .map(|model| model.source_path.rsplit('/').next().unwrap())
            .collect::<Vec<_>>(),
        vec!["lending.ddd", "support.ddd"],
        "one model per OWNING design, sorted by source path"
    );

    let lending = models
        .iter()
        .find(|model| model.source_path.ends_with("lending.ddd"))
        .unwrap();
    let case = &lending.cases[0];
    assert_eq!(case.name, "CommercialLoan");
    assert_eq!(case.module, "lending", "the owning module is recorded");
    assert_eq!(case.source, "lending.cmmn", "the member path as written");
    assert_eq!(case.design_imports.len(), 1);
    assert_eq!(case.design_imports[0].source, "lending.ddd");
    assert_eq!(case.design_imports[0].alias.as_deref(), Some("lending"));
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
    let execute_ref = service.execute_ref.as_ref().expect("executeRef mirrors");
    assert_eq!(execute_ref.module, "lending");
    assert_eq!(execute_ref.operation, "assess");
    assert!(execute_ref.service.ends_with("CreditAssessmentService"));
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
            "AssessmentComplete".to_string(),
            "AssessmentSla".to_string(),
            "EscalateAssessment".to_string()
        ]
    );
    assert!(
        stage
            .entry
            .iter()
            .flat_map(|criterion| &criterion.on_parts)
            .any(|part| matches!(part, CaseOnPartNode::Item { item, event } if item == "ApplicationReady" && event == "occur")),
        "entry on-parts mirror: {:?}",
        stage.entry
    );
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
        .find(|model| model.source_path.ends_with("support.ddd"))
        .unwrap();
    let desk = &support.cases[0];
    assert_eq!(desk.name, "RefundDesk");
    assert_eq!(desk.module, "desk");
    assert_eq!(desk.version.as_deref(), Some("1.0.0"), "CM7 version");
    assert_eq!(
        desk.requires.as_deref(),
        Some("RaiseRefund"),
        "CM3 requires"
    );
    assert_eq!(
        desk.requires_ref.as_ref().map(|r| r.name.as_str()),
        Some("RaiseRefund")
    );
    assert_eq!(
        desk.emits
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["TicketResolved"],
        "CM4 case emits"
    );
    assert!(desk.emits[0].ref_json.contains("TicketResolved"));
    assert!(
        desk.emission_json.is_some(),
        "an emitting case carries the outbox contract"
    );
    let triage = desk.roles.iter().find(|r| r.name == "triage").unwrap();
    assert_eq!(
        triage.actor_ref.as_ref().map(|a| a.name.as_str()),
        Some("Agent"),
        "CM3 actorRef"
    );
    let ticket = desk.case_file.iter().find(|i| i.name == "ticket").unwrap();
    let design = ticket
        .design
        .as_ref()
        .expect("the ticket item resolves to its design");
    assert_eq!(design.module, "desk");
    assert_eq!(design.stereotype, "entity");
    let decision = desk
        .plan_items
        .iter()
        .find(|item| item.name == "AssessAuthority")
        .expect("the decision task lands");
    assert_eq!(
        decision.invokes.as_deref(),
        Some("RefundDecisions.AssessRefund")
    );
    assert_eq!(
        decision.invokes_ref.as_ref().map(|d| d.service.as_str()),
        Some("AssessRefund"),
        "invokesRef mirrors the resolved decision service"
    );
    let approve = desk
        .plan_items
        .iter()
        .find(|item| item.name == "ApproveRefund")
        .unwrap();
    assert_eq!(approve.requires.as_deref(), Some("ApproveRefund"));
    let settled = desk
        .plan_items
        .iter()
        .find(|item| item.name == "RefundSettled")
        .unwrap();
    assert_eq!(
        settled
            .emits
            .iter()
            .map(|e| e.name.as_str())
            .collect::<Vec<_>>(),
        vec!["RefundApproved"],
        "milestone emits"
    );
    let ticket_settled = desk
        .plan_items
        .iter()
        .find(|item| item.name == "TicketSettled")
        .unwrap();
    assert!(
        ticket_settled
            .entry
            .iter()
            .flat_map(|criterion| &criterion.on_parts)
            .any(|part| matches!(
                part,
                CaseOnPartNode::Transition { item, trigger, to, sole_entry: true, .. }
                    if item == "ticket" && trigger == "resolve" && to == "Resolved"
            )),
        "the machine-transition on-part mirrors: {:?}",
        ticket_settled.entry
    );
}

#[tokio::test]
async fn reingesting_a_design_replaces_the_prior_case_model() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    for _ in 0..2 {
        ingest(&engine, std::slice::from_ref(&fixture.lending_ddd)).await;
    }
    let models = engine.get_case_models().await.unwrap();
    assert_eq!(models.len(), 1, "upsert by source path, no duplicate");
}

#[tokio::test]
async fn a_case_less_design_ingests_no_case_model() {
    let engine = MockEngine::new();
    let ingested = ingest(
        &engine,
        &[Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd/library.ddd")],
    )
    .await;
    assert_eq!(ingested, 0);
    assert!(engine.get_case_models().await.unwrap().is_empty());
}

// ── Hosting: the .deploy design binding ─────────────────────────────────────

#[tokio::test]
async fn deploy_design_binding_names_the_hosting_component() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    ingest(
        &engine,
        &[fixture.lending_ddd.clone(), fixture.support_ddd.clone()],
    )
    .await;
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
        "the component binding `design \"support.ddd#desk\"` hosts the owning module"
    );
    let loan = entries
        .iter()
        .find(|entry| entry.name == "CommercialLoan")
        .expect("the lending case is embedded");
    assert_eq!(
        loan.domain, "app",
        "no binding hosts lending ⇒ the monolith default"
    );
}

#[tokio::test]
async fn a_binding_for_another_module_does_not_host_the_case() {
    let fixture = write_fixture();
    let engine = MockEngine::new();
    ingest(&engine, std::slice::from_ref(&fixture.support_ddd)).await;
    let source = std::fs::read_to_string(&fixture.deploy).unwrap();
    std::fs::write(
        &fixture.deploy,
        source.replace(
            "design \"support.ddd#desk\"",
            "design \"support.ddd#people\"",
        ),
    )
    .unwrap();
    let compiled =
        codegraph::ingest::deploy_ingest::read_and_resolve_deploy(&fixture.deploy).unwrap();
    engine
        .ingest_deploy_model(&compiled.graph.expect("the deploy compiles"))
        .await
        .unwrap();
    let entries = codegraph_generate::cases::collect_case_entries(&engine)
        .await
        .unwrap();
    assert_eq!(
        entries[0].domain, "app",
        "a binding hosting a different module of the same design does not host the case"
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

    // The generation copy drops the service tasks' `inputs { … }` clauses
    // (its parameterless delegations declare no parameters to bind), so the
    // embedded definitions equal the upstream goldens modulo the service
    // tasks' parameter mappings; the verbatim byte equality is
    // `lowering_matches_the_upstream_goldens`.
    for (generated, golden) in [
        ("definitions/commercial_loan.json", "lending.case.json"),
        ("definitions/refund_desk.json", "support.case.json"),
    ] {
        let generated: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(cases_dir.join(generated)).unwrap())
                .unwrap();
        let upstream: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(fixture_path(golden)).unwrap()).unwrap();
        assert_eq!(
            without_mappings(generated),
            without_mappings(upstream),
            "the generation patch leaves {golden}'s lowering untouched beyond the parameter mappings"
        );
    }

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

/// Issue #914: the VERBATIM `TicketSummary` projection (the generation copy
/// no longer drops its members) selects the `Uuid` business identity
/// `ticketNo` as a `String` through an explicit adaptation and derives the
/// boolean `refundable` through the comparison subset.
#[tokio::test]
async fn the_verbatim_ticket_summary_projection_constructs_from_the_row() {
    let fixture = write_fixture();
    // The fixture profile does not carry the boundary generator; this copy does.
    let profiles = std::fs::read_to_string(&fixture.profiles).unwrap();
    std::fs::write(
        &fixture.profiles,
        profiles.replace(
            "\"domain_types_scaffold\",",
            "\"domain_types_scaffold\", \"dto_boundaries\",",
        ),
    )
    .unwrap();
    let output = generate(&fixture, true).await;
    let module = std::fs::read_to_string(emitted(&output, "src/dto/desk.rs"))
        .expect("the desk boundary module is emitted");
    for needle in [
        "impl TicketSummary {",
        "ticket_no: r.ticket_no.to_string(),",
        "refundable: (r.refund_cents > 0),",
    ] {
        assert!(module.contains(needle), "missing `{needle}`:\n{module}");
    }
}

fn walkdir_files(root: &Path) -> Vec<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut out = Vec::new();
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Issue #916: the verbatim `support.mox` op bodies read their parameter
/// (`refundCents + cents <= 5000`) and lower into the domain-types mox plane;
/// the generation copy no longer drops them.
#[tokio::test]
async fn verbatim_support_mox_ops_read_their_parameters() {
    let fixture = write_fixture();
    let profiles = std::fs::read_to_string(&fixture.profiles).unwrap();
    std::fs::write(
        &fixture.profiles,
        profiles.replace(
            "\"domain_types_scaffold\",",
            "\"domain_types_scaffold\", \"mox_ops\",",
        ),
    )
    .unwrap();
    let output = generate(&fixture, true).await;
    let plane = walkdir_files(&output)
        .into_iter()
        .filter(|p| p.ends_with("mox_types.rs"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .find(|text| text.contains("pub fn raise_refund"))
        .expect("the support mox plane is emitted");
    for needle in [
        "pub fn raise_refund(&self, res: &Resource, cents: i32) -> bool {",
        "(self.refund_cents + cents) <= 5000i32",
        "pub fn approve_refund(&self, res: &Resource, cents: i32) -> bool {",
    ] {
        assert!(plane.contains(needle), "missing `{needle}`:\n{plane}");
    }
}

/// Issues #912 + #915: the VERBATIM support bodies lower (no generation
/// patch): `findById(ticketNo)` is an identity check on the route's loaded
/// record, `ticket.state != TicketState.Resolved` compares by variant, and
/// `ticket.raiseRefund(cents)` runs the mox mirror's op.
#[tokio::test]
async fn the_verbatim_support_bodies_lower() {
    let fixture = write_fixture();
    let profiles = std::fs::read_to_string(&fixture.profiles).unwrap();
    std::fs::write(
        &fixture.profiles,
        profiles.replace(
            "\"domain_types_scaffold\",",
            "\"domain_types_scaffold\", \"mox_ops\",",
        ),
    )
    .unwrap();
    let output = generate(&fixture, true).await;
    let handler = walkdir_files(&output)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .find(|text| text.contains("pub async fn service_op_update_ticket_exec"))
        .expect("the ticket handler carries updateTicket");
    for needle in [
        "if response.ticket_no.to_string() != ticketNo {",
        r#"(format!("{:?}", ticket.state.clone()) != "Resolved")"#,
        "::mox_types::Ticket::from_response(&ticket);",
        "__mox_mirror.raise_refund(&__mox_res, cents)",
        "code: \"TICKET_ALREADY_RESOLVED\"",
    ] {
        assert!(handler.contains(needle), "missing `{needle}`");
    }
}

/// Issue #916: a mox op body outside the emitted subset fails the run
/// pre-tree (the `mox_ops` validation check) — the domain-types scaffold can
/// no longer declare a `mox_types` module the generator refused to write.
#[tokio::test]
async fn an_unlowerable_mox_op_fails_before_any_tree() {
    let fixture = write_fixture();
    let profiles = std::fs::read_to_string(&fixture.profiles).unwrap();
    std::fs::write(
        &fixture.profiles,
        profiles.replace(
            "\"domain_types_scaffold\",",
            "\"domain_types_scaffold\", \"mox_ops\",",
        ),
    )
    .unwrap();
    let mox = std::fs::read_to_string(&fixture.support_mox).unwrap();
    let broken = mox.replace(
        "refundCents + cents <= 5000",
        "noSuchFeature + cents <= 5000",
    );
    assert_ne!(broken, mox);
    std::fs::write(&fixture.support_mox, broken).unwrap();
    patch_support_for_generation(fixture.root.path());
    let output = fixture.root.path().join("out");
    let mox_files = vec![fixture.lending_mox.clone(), fixture.support_mox.clone()];
    let ddd_files = vec![fixture.lending_ddd.clone(), fixture.support_ddd.clone()];
    let error = codegraph::driver::run(run_args(&fixture, &output, &mox_files, &ddd_files, &[]))
        .await
        .expect_err("the unlowerable op refuses");
    assert!(format!("{error}").contains("Validation"), "{error}");
    assert!(
        !walkdir_files(&output)
            .iter()
            .any(|p| p.ends_with("mox_types.rs") || p.ends_with("lib.rs")),
        "no tree is written"
    );
}

/// Restore the verbatim `raise(NewTicket)` (the generation copy drops it)
/// with `new_ticket` as the boundary body; returns the run's outcome.
async fn generate_with_raise(new_ticket: &str) -> (Fixture, Result<PathBuf, String>) {
    let fixture = write_fixture();
    patch_support_for_generation(fixture.root.path());
    let source = std::fs::read_to_string(&fixture.support_ddd).unwrap();
    let patched = source
        .replace(
            "            inject TicketSearch;\n",
            "            inject TicketSearch;\n            Ticket raise(NewTicket draft) emits TicketRaised;\n",
        )
        .replace(
            "        dto NewTicket {\n            String title;\n            boolean internal;\n        }",
            new_ticket,
        );
    assert!(patched.contains("Ticket raise(NewTicket draft)"));
    std::fs::write(&fixture.support_ddd, patched).unwrap();
    let output = fixture.root.path().join("out");
    let mox_files = vec![fixture.lending_mox.clone(), fixture.support_mox.clone()];
    let ddd_files = vec![fixture.lending_ddd.clone(), fixture.support_ddd.clone()];
    let deploy_files = vec![fixture.deploy.clone()];
    let result = codegraph::driver::run(run_args(
        &fixture,
        &output,
        &mox_files,
        &ddd_files,
        &deploy_files,
    ))
    .await
    .map(|_| output)
    .map_err(|e| format!("{e:#}"));
    (fixture, result)
}

/// Issue #913: a create boundary that omits the machine's status field and
/// the sole `id` business identity maps — the machine starts at its declared
/// initial state, the identity is generated server-side.
#[tokio::test]
async fn a_create_boundary_omitting_state_and_identity_sets_them_server_side() {
    let (_fixture, result) = generate_with_raise(
        "        dto NewTicket {\n            String title;\n            boolean internal;\n            int refundCents;\n        }",
    )
    .await;
    let output = result.expect("the boundary maps once it carries refundCents");
    let handler = walkdir_files(&output)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .find(|text| text.contains("pub async fn service_op_raise_exec"))
        .expect("the ticket handler carries the raise op");
    for needle in [
        "set server-side (machine initial state / generated identity): state, ticket_no.",
        "ticket_no: uuid::Uuid::new_v4(),",
        "state: serde_json::from_value(serde_json::Value::String(\"Open\".to_string()))",
    ] {
        assert!(handler.contains(needle), "missing `{needle}`:\n{}", {
            let at = handler.find("let item = CreateTicketRequest").unwrap_or(0);
            handler[at.saturating_sub(400)..(at + 900).min(handler.len())].to_string()
        });
    }
}

/// Issue #913: the VERBATIM `NewTicket` still refuses — `refundCents` has no
/// server-side value, and the refusal names exactly that field.
#[tokio::test]
async fn the_verbatim_raise_boundary_refuses_only_the_uncovered_refund_cents() {
    let (_fixture, result) = generate_with_raise(
        "        dto NewTicket {\n            String title;\n            boolean internal;\n        }",
    )
    .await;
    // The validation pass names `refund_cents` alone (stderr); the run fails
    // pre-tree. The sibling test proves `state`/`ticket_no` no longer refuse.
    let error = result.expect_err("refundCents has no server-side value");
    assert!(error.contains("Validation error"), "{error}");
}

#[tokio::test]
async fn a_run_without_owned_cases_emits_nothing() {
    let fixture = write_fixture();
    let output = fixture.root.path().join("out-none");
    let mox_files = vec![fixture.lending_mox.clone()];
    codegraph::driver::run(run_args(&fixture, &output, &mox_files, &[], &[]))
        .await
        .expect("a case-less run generates");
    assert!(!output.join("src/cases").exists());
    assert!(!output.join("migrations/024000_case_runtime.sql").exists());
    let app_state = std::fs::read_to_string(emitted(&output, "src/app_state.rs")).unwrap();
    assert!(!app_state.contains("case_runtime"));
}

// ── Duplicate case names ────────────────────────────────────────────────────

/// Two owning designs whose cases share a name would generate one
/// `definitions/{case_snake}.json` and one registry key: a named hard error
/// at ingest (review follow-up on B1), never a silently overwritten
/// definition. Re-ingesting the SAME design is an upsert, not a collision.
#[tokio::test]
async fn duplicate_case_names_across_designs_are_a_hard_error() {
    let root = tempfile::tempdir().unwrap();
    let owned = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd/owned");
    for sub in ["a", "b"] {
        std::fs::create_dir_all(root.path().join(sub)).unwrap();
        for file in ["desk.actor", "desk.ddd", "desk.mox", "refund.cmmn"] {
            std::fs::copy(owned.join(file), root.path().join(sub).join(file)).unwrap();
        }
    }
    let engine = MockEngine::new();
    let mut names = codegraph::ingest::cmmn_ingest::OwnedCaseNames::new();
    let first = root.path().join("a/desk.ddd");
    for _ in 0..2 {
        let compiled = codegraph::ingest::ddd_ingest::read_and_compile_ddd(&first).unwrap();
        codegraph::ingest::cmmn_ingest::ingest_owned_cases(&engine, &engine, &compiled, &mut names)
            .await
            .expect("re-ingesting one design is an upsert");
    }
    let second = root.path().join("b/desk.ddd");
    let compiled = codegraph::ingest::ddd_ingest::read_and_compile_ddd(&second).unwrap();
    let error =
        codegraph::ingest::cmmn_ingest::ingest_owned_cases(&engine, &engine, &compiled, &mut names)
            .await
            .expect_err("a second design owning case `Refund` collides");
    let message = error.to_string();
    assert!(
        message.contains("case 'Refund' collides with case 'Refund'")
            && message.contains("a/desk.ddd")
            && message.contains("b/desk.ddd")
            && message.contains("definitions/refund.json"),
        "{message}"
    );
}

// ── Graph cache inputs ──────────────────────────────────────────────────────

#[test]
fn owned_cmmn_files_are_part_of_the_graph_cache_inputs() {
    let fixture = write_fixture();
    let collect = || {
        codegraph::artifact::collect_run_inputs(
            None,
            None,
            &fixture.config,
            &[],
            &[],
            std::slice::from_ref(&fixture.lending_ddd),
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap()
    };
    let with = collect();
    assert!(
        with.iter().any(|file| file.path.ends_with("lending.cmmn")),
        "the owned case file joins the inputs through its owning .ddd"
    );
    let before = codegraph::artifact::inputs_hash(&with);
    let cmmn = fixture.root.path().join("lending.cmmn");
    let source = std::fs::read_to_string(&cmmn).unwrap();
    std::fs::write(&cmmn, format!("{source}\n// edited\n")).unwrap();
    assert_ne!(
        before,
        codegraph::artifact::inputs_hash(&collect()),
        "an owned .cmmn edit busts the cache"
    );
}

/// The owned case's DIRECT imports and its decision models' tables join the
/// inputs too (review follow-up on B1): editing the `.dmn`'s
/// `logic table "<path>"` markdown or the case's `.actor` busts the cache.
#[test]
fn owned_case_imports_and_decision_tables_are_part_of_the_graph_cache_inputs() {
    let fixture = write_fixture();
    let collect = || {
        codegraph::artifact::collect_run_inputs(
            None,
            None,
            &fixture.config,
            &[],
            &[],
            std::slice::from_ref(&fixture.support_ddd),
            &[],
            &[],
            &[],
            &[],
        )
        .unwrap()
    };
    let inputs = collect();
    for name in [
        "support.cmmn",
        "support.actor",
        "support.evt",
        "support.dmn",
        "refund-authority.md",
    ] {
        assert!(
            inputs.iter().any(|file| file.path.ends_with(name)),
            "{name} joins the inputs through the owning .ddd"
        );
    }
    for edited in ["tables/refund-authority.md", "support.actor"] {
        let before = codegraph::artifact::inputs_hash(&collect());
        let path = fixture.root.path().join(edited);
        let source = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{source}\n// edited\n")).unwrap();
        assert_ne!(
            before,
            codegraph::artifact::inputs_hash(&collect()),
            "an edit of {edited} busts the cache"
        );
    }
}

// ── Doctor ──────────────────────────────────────────────────────────────────

fn doctor_args(
    ddd_files: Vec<PathBuf>,
    mox_files: Vec<PathBuf>,
) -> codegraph::init::commands::DoctorArgs {
    codegraph::init::commands::DoctorArgs {
        config: fixture_path("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: Some(fixture_path("profiles.toml")),
        mox_files,
        rosetta_files: vec![],
        ddd_files,
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    }
}

#[test]
fn doctor_verifies_owned_cases() {
    let args = doctor_args(
        vec![fixture_path("lending.ddd"), fixture_path("support.ddd")],
        vec![fixture_path("lending.mox"), fixture_path("support.mox")],
    );
    let summary = codegraph::init::commands::cmd_doctor(&args).expect("doctor runs");
    assert_eq!(
        summary.hard_failures, 0,
        "both designs and their owned cases compile and lower"
    );
}

#[test]
fn doctor_fails_a_design_whose_owned_case_file_is_missing() {
    let fixture = write_fixture();
    std::fs::remove_file(fixture.root.path().join("lending.cmmn")).unwrap();
    let compiled = codegraph::ingest::ddd_ingest::read_and_compile_ddd(&fixture.lending_ddd)
        .expect("the design reads");
    assert!(
        compiled
            .compilation
            .diagnostics
            .iter()
            .any(|(_, d)| d.is_error() && d.message.contains("E0417")),
        "an unprovided owned case is the driver's E0417: {:?}",
        compiled
            .compilation
            .diagnostics
            .iter()
            .map(|(_, d)| d.message.clone())
            .collect::<Vec<_>>()
    );
    let args = doctor_args(
        vec![fixture.lending_ddd.clone()],
        vec![fixture.lending_mox.clone()],
    );
    let error = codegraph::init::commands::cmd_doctor(&args)
        .expect_err("a missing owned .cmmn is a hard doctor failure");
    assert!(
        error.to_string().contains("hard check"),
        "the hard failure is reported: {error}"
    );
}

/// `value` with every `"mappings"` array emptied (a service task's
/// `Process` parameter mappings).
fn without_mappings(mut value: serde_json::Value) -> serde_json::Value {
    fn walk(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map.iter_mut() {
                    if key == "mappings" {
                        *child = serde_json::Value::Array(Vec::new());
                    } else {
                        walk(child);
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut value);
    value
}

/// Copy the owned refund fixture into a temp dir, with `Ticket` carrying a
/// `TicketState` enum and `Review` entering on `when`.
fn owned_refund_with_when(when: &str) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let owned = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd/owned");
    for file in ["desk.actor", "desk.ddd", "desk.mox", "refund.cmmn"] {
        std::fs::copy(owned.join(file), root.path().join(file)).unwrap();
    }
    let mox = std::fs::read_to_string(root.path().join("desk.mox"))
        .unwrap()
        .replace(
            "    int refundCents\n",
            "    int refundCents\n    TicketState state\n",
        )
        + "\nenum TicketState {\n    Open = 0\n    Resolved = 1\n}\n";
    std::fs::write(root.path().join("desk.mox"), mox).unwrap();
    let cmmn = std::fs::read_to_string(root.path().join("refund.cmmn"))
        .unwrap()
        .replace(
            "        task Review {\n",
            &format!("        task Review {{\n            entry on ticket.update when ({when});\n"),
        );
    std::fs::write(root.path().join("refund.cmmn"), cmmn).unwrap();
    root
}

/// Issue #970 §1: a qualified enum literal in a case `when` lowers to the
/// literal's stored name, not to an unbound FEEL path (always null).
#[test]
fn enum_literal_in_a_case_condition_lowers_to_its_stored_name() {
    let root = owned_refund_with_when("ticket.state == TicketState.Resolved");
    let compiled =
        codegraph::ingest::ddd_ingest::read_and_compile_ddd(&root.path().join("desk.ddd")).unwrap();
    let graph = codegraph::ingest::cmmn_ingest::owned_case_graph(&compiled)
        .unwrap()
        .expect("the design owns a case");
    let json = &graph.cases[0].definition_json;
    assert!(
        json.contains(r#"ticket.state = \"Resolved\""#),
        "the if-part compares against the stored literal name:\n{json}"
    );
    assert!(!json.contains("TicketState.Resolved"), "{json}");
}

/// Issue #970 §1: an unknown enum literal never reaches a definition (the
/// design compile rejects it), and an enum literal under an ordering
/// comparison — meaningless over the stored name — is refused at ingest
/// (generate and doctor) rather than emitted as FEEL.
#[test]
fn unknown_or_ordered_enum_literal_in_a_case_condition_is_refused() {
    let root = owned_refund_with_when("ticket.state == TicketState.Closed");
    let compiled =
        codegraph::ingest::ddd_ingest::read_and_compile_ddd(&root.path().join("desk.ddd")).unwrap();
    assert!(
        codegraph::ingest::cmmn_ingest::owned_case_graph(&compiled)
            .unwrap()
            .is_none(),
        "the design compile rejects an unknown literal"
    );
    let root = owned_refund_with_when("ticket.state > TicketState.Open");
    let compiled =
        codegraph::ingest::ddd_ingest::read_and_compile_ddd(&root.path().join("desk.ddd")).unwrap();
    match codegraph::ingest::cmmn_ingest::owned_case_graph(&compiled) {
        Err(error) => {
            let error = error.to_string();
            assert!(error.contains("compared by order"), "{error}");
        }
        Ok(None) => {} // the design compile rejected the ordering itself
        Ok(Some(graph)) => panic!(
            "an ordered enum literal must be refused, got:\n{}",
            graph.cases[0].definition_json
        ),
    }
}
