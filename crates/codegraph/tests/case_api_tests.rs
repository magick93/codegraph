//! Issue #874 (epic #872 C2) — the case API, node-free emission pins.
//!
//! The embedded case runtime (#873) becomes a running API in the generated
//! app: start / read / history / worklist / item actions / discretionary
//! planning, nested at `/api/{v}/cases`, gated by ONE seam
//! (`cases::authz::authorize`), persisted with the worklist claim and the
//! acting session on every history row, documented in OpenAPI, and pinned
//! by a generated hurl contract that follows the lowered definition.
//!
//! The compile + drive half (the routes compile; start → activate → claim →
//! start → complete → illegal repeat 409 over an in-memory store) lives in
//! `case_runtime_compile_tests`.

use std::path::{Path, PathBuf};

use codegraph_core::mock::MockEngine;
use codegraph_core::traits::GraphQuerier;
use tempfile::TempDir;

mod case_runtime_support;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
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

fn write_fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for file in FIXTURE_FILES {
        std::fs::copy(fixture_dir().join(file), root.path().join(file)).unwrap();
    }
    std::fs::create_dir_all(root.path().join("tables")).unwrap();
    std::fs::copy(
        fixture_dir().join("tables/refund-authority.md"),
        root.path().join("tables/refund-authority.md"),
    )
    .unwrap();
    root
}

async fn run(root: &Path, output: &Path, ddd: bool) {
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    let ddd_files = if ddd {
        vec![root.join("lending.ddd"), root.join("support.ddd")]
    } else {
        Vec::new()
    };
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output,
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
    .expect("the case fixture generates");
}

/// The app root (the directory holding `src/cases/mod.rs`'s `src`).
fn app_dir(output: &Path) -> PathBuf {
    let mut stack = vec![output.to_path_buf()];
    let mut found: Vec<PathBuf> = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.ends_with("src/cases/mod.rs") {
                found.push(path);
            }
        }
    }
    found.sort();
    let module = found
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no src/cases/mod.rs under {}", output.display()));
    module
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .unwrap()
        .to_path_buf()
}

struct Generated {
    _root: TempDir,
    app: PathBuf,
}

impl Generated {
    fn read(&self, relative: &str) -> String {
        std::fs::read_to_string(self.app.join(relative))
            .unwrap_or_else(|e| panic!("{relative} must be emitted: {e}"))
    }
}

async fn generate() -> Generated {
    let root = write_fixture();
    case_runtime_support::patch_support_for_generation(root.path());
    // The fixture profile carries no `openapi` generator; this copy adds it
    // so the documents the case API registers in are emitted.
    let profiles = root.path().join("profiles.toml");
    let text = std::fs::read_to_string(&profiles).unwrap();
    let patched = text.replace(
        "\"scaffold\", \"domain_types_scaffold\",",
        "\"scaffold\", \"domain_types_scaffold\", \"openapi\",",
    );
    assert_ne!(patched, text, "the openapi generator joins the profile");
    std::fs::write(&profiles, patched).unwrap();
    let output = root.path().join("out");
    run(root.path(), &output, true).await;
    let app = app_dir(&output);
    Generated { _root: root, app }
}

#[tokio::test]
async fn routes_are_nested_under_cases_and_call_the_engine() {
    let generated = generate().await;
    let routes = generated.read("src/cases/routes.rs");
    for needle in [
        ".route(\"/worklist\", get(worklist))",
        ".route(\"/{case}\", post(start_case))",
        ".route(\"/{case}/{id}\", get(read_case))",
        ".route(\"/{case}/{id}/history\", get(case_history))",
        ".route(\"/{case}/{id}/items/{item}/{action}\", post(item_action))",
        ".route(\"/{case}/{id}/discretionary/{item}/plan\", post(plan_discretionary))",
        // The gate decides on the instance's PINNED surface (issue #881).
        "authz::authorize(verb, key, Some(item), ctx.info, &facts)?",
        "CaseAction::Complete(target)",
        "CaseAction::Terminate(target)",
        "CaseAction::Start(target)",
        "CaseAction::Plan {",
        "planning_options(&instance)",
        "tokio::task::spawn_blocking",
        "path = \"/api/v1/cases/{case}/{id}/items/{item}/{action}\"",
    ] {
        assert!(routes.contains(needle), "routes.rs misses `{needle}`");
    }
    // The error vocabulary: unknown → 404, illegal transition → 409.
    assert!(
        routes.contains(
            "EngineError::Transition(TransitionError::UnknownInstance { .. }) => {\n            AppError::not_found"
        )
    );
    assert!(
        routes.contains("| EngineError::TaskMapping(_) => AppError::conflict(error.to_string()),")
    );
    let server = generated.read("src/server.rs");
    assert!(server.contains(".nest(\"/cases\", crate::cases::routes::case_routes())"));
    let module = generated.read("src/cases/mod.rs");
    for declared in ["pub mod authz;", "pub mod routes;", "pub mod store;"] {
        assert!(
            module.contains(declared),
            "cases/mod.rs misses `{declared}`"
        );
    }
}

#[tokio::test]
async fn the_gate_resolves_capabilities_and_performer_roles_through_the_actor_policy() {
    let generated = generate().await;
    let authz = generated.read("src/cases/authz.rs");
    // The default `api_key_mode = "bypass"`: keys pass the policy gates.
    assert!(authz.contains("pub const API_KEY_BYPASS: bool = true;"));
    // The case and item gates are the artifact's resolved capabilities.
    assert!(authz.contains("name: \"RefundDesk\",\n        requires: Some(\"RaiseRefund\"),"));
    assert!(authz.contains("item: \"ApproveRefund\",\n        kind: \"task\",\n        human: true,\n        performer: Some(\"finance\"),\n        requires: Some(\"ApproveRefund\"),\n        discretionary: true,"));
    assert!(
        authz
            .contains("item: \"AssessRefund\",\n        kind: \"service\",\n        human: false,")
    );
    assert!(authz.contains("item: \"AssessAuthority\",\n        kind: \"decision\","));
    // The Cedar gate (issue #877): the BaseJump `manager` session evaluates
    // as the `Manager` actor type; performer roles resolve through
    // `Role.actorRef` and `extends` (`Manager extends Agent`, so a manager
    // performs `triage`, bound to `Agent`, as well as `escalation`).
    assert!(authz.contains("\"manager\" => &[\"Support::Manager\"],"));
    assert!(
        authz
            .contains("(\"RefundDesk\", \"triage\", &[\"Support::Agent\", \"Support::Manager\"]),")
    );
    assert!(authz.contains("(\"RefundDesk\", \"finance\", &[\"Support::Finance\"]),"));
    // Completing `ApproveRefund` exercises its `requires` (per-instance
    // SoD input); starting the case exercises the case's `requires`.
    assert!(authz.contains("discretionary: true,\n        acts_with: &[\"ApproveRefund\"],"));
    assert!(authz.contains("if row.detail.get(\"CaseStarted\").is_some() {"));
    assert!(authz.contains(
        "pub fn authorize(\n    verb: CaseVerb,\n    case: &str,\n    item: Option<&str>,\n    info: &ApiKeyInfo,\n    facts: &CaseFacts,\n) -> Result<(), AppError>"
    ));
    assert!(authz.contains("cedar_policy::"));
    let actor_policies = generated.read("src/cases/actor_policies.cedar");
    let policies = generated.read("src/cases/case_policies.cedar");
    // The layers are SEPARATE sets: nothing upstream reaches the case set.
    assert!(!policies.contains("Support::Action::"));
    assert!(!actor_policies.contains("Cases::"));
    // Layer 1: the upstream actor policy, verbatim — the grant `when` is a
    // Cedar condition over the bound record, inherited along `extends`.
    assert!(actor_policies.contains(
        "permit(principal is Support::Manager, action == Support::Action::\"RaiseRefund\", \
         resource is Support::Ticket) when {"
    ));
    // Layer 2: the case-action policies.
    assert!(policies.contains(
        "resource == Cases::Item::\"RefundDesk/ApproveRefund\") when { \
         context.held.contains(\"ApproveRefund\") };"
    ));
    assert!(policies.contains("context.completed.containsAny([\"RaiseRefund\"])"));
    // The System principal: the verbatim `raiseRefund` declares
    // `capability RaiseRefund`, so the System may NOT invoke `AssessRefund`
    // (#877 — a capability-gated operation is the launcher's, never the
    // System's); it may still `settle` it, and never acts on a human task.
    assert!(!policies.contains(
        "permit(principal == Cases::System::\"case-runtime\", action == \
         Cases::Action::\"invoke\", resource == Cases::Task::\"RefundDesk/AssessRefund\");"
    ));
    assert!(policies.contains(
        "permit(principal == Cases::System::\"case-runtime\", action == \
         Cases::Action::\"settle\", resource == Cases::Task::\"RefundDesk/AssessRefund\");"
    ));
    assert!(!policies.contains("Cases::Task::\"RefundDesk/ReviewTicket\""));
    // The emitted Cargo carries the engine.
    let cargo = generated.read("Cargo.toml");
    assert!(cargo.contains("cedar-policy = \"~4.15\""));
    assert!(authz.contains("AppError::forbidden"));
}

#[tokio::test]
async fn the_case_actor_policy_reaches_the_graph() {
    let root = write_fixture();
    let engine = MockEngine::new();
    let mut names = codegraph::ingest::cmmn_ingest::OwnedCaseNames::new();
    for ddd in ["support.ddd", "lending.ddd"] {
        let compiled =
            codegraph::ingest::ddd_ingest::read_and_compile_ddd(&root.path().join(ddd)).unwrap();
        codegraph::ingest::cmmn_ingest::ingest_owned_cases(&engine, &engine, &compiled, &mut names)
            .await
            .unwrap();
    }
    let actors: Vec<String> = engine
        .get_actors()
        .await
        .unwrap()
        .into_iter()
        .map(|actor| actor.name)
        .collect();
    for actor in [
        "Customer",
        "Agent",
        "Manager",
        "Finance",
        "RelationshipManager",
        "CreditAnalyst",
    ] {
        assert!(
            actors.contains(&actor.to_string()),
            "{actor} missing: {actors:?}"
        );
    }
    let grants = engine.get_grants().await.unwrap();
    assert!(
        grants
            .iter()
            .any(|grant| grant.actor == "Finance" && grant.capability == "ApproveRefund")
    );
}

#[tokio::test]
async fn the_store_keeps_claims_and_stamps_history_with_the_actor() {
    let generated = generate().await;
    let migration = generated.read("migrations/024000_case_runtime.sql");
    // Issue #877: the key-owner lookup per-instance SoD resolves a key to
    // its creator through, closed to every role but the serving one — in
    // its OWN migration (024000 stays byte-stable once applied).
    let authz_migration = generated.read("migrations/024200_case_authz.sql");
    assert!(!migration.contains("case_api_key_owner"));
    for needle in [
        "CREATE OR REPLACE FUNCTION platform.case_api_key_owner(p_key UUID, p_org UUID)",
        "SECURITY DEFINER",
        "REVOKE ALL ON FUNCTION platform.case_api_key_owner(UUID, UUID) FROM PUBLIC;",
        "GRANT EXECUTE ON FUNCTION platform.case_api_key_owner(UUID, UUID) TO app_user;",
    ] {
        assert!(authz_migration.contains(needle), "024200 misses `{needle}`");
    }
    let routes = generated.read("src/cases/routes.rs");
    // Issue #877: the write compare-and-swaps on the authorized snapshot.
    assert!(routes.contains(".save(&instance, Some(expected))"));
    let dispatch = generated.read("src/cases/dispatch.rs");
    // Issue #877: the launcher's per-instance SoD is decided before the
    // invoked marker; launcher-less completions are gated by `settle`.
    let sod = dispatch
        .find("faulted(\"SOD_FORBIDDEN\"")
        .expect("SOD_FORBIDDEN fault");
    let touch = dispatch
        .find("runtime.touch_dispatch(row)")
        .expect("touch_dispatch");
    assert!(sod < touch, "the SoD check precedes the invoked marker");
    assert!(dispatch.contains("super::authz::SystemAction::Settle"));
    for column in [
        "ADD COLUMN IF NOT EXISTS claimed_by TEXT",
        "ADD COLUMN IF NOT EXISTS claimed_at TIMESTAMPTZ",
        "case_sentry_history ADD COLUMN IF NOT EXISTS actor TEXT",
        "case_sentry_history ADD COLUMN IF NOT EXISTS action TEXT",
    ] {
        assert!(migration.contains(column), "migration misses `{column}`");
    }
    let repository = generated.read("src/cases/repository.rs");
    // The projection refresh keeps the claim columns (UPSERT, never a wipe)
    // and history is append-only, stamped with the acting session + verb.
    assert!(repository.contains("ON CONFLICT (instance_id, item_id) DO UPDATE SET"));
    assert!(!repository.contains("DELETE FROM platform.case_sentry_history"));
    assert!(repository.contains("ON CONFLICT (instance_id, sequence) DO NOTHING"));
    assert!(
        repository
            .contains("(instance_id, sequence, event_type, occurred_at, detail, actor, action)")
    );
    assert!(repository.contains("SET claimed_by = $3, claimed_at = now()"));
    let store = generated.read("src/cases/store.rs");
    assert!(store.contains("pub trait CaseStore: Send + Sync"));
    assert!(store.contains("impl CaseStore for super::CaseRuntime"));
}

#[tokio::test]
async fn openapi_registers_the_case_paths() {
    let generated = generate().await;
    let all = generated.read("src/api/openapi/all.rs");
    for needle in [
        "crate::cases::routes::start_case,",
        "crate::cases::routes::read_case,",
        "crate::cases::routes::case_history,",
        "crate::cases::routes::worklist,",
        "crate::cases::routes::item_action,",
        "crate::cases::routes::plan_discretionary,",
        "crate::cases::routes::CaseView,",
        "(name = \"cases\"",
    ] {
        assert!(all.contains(needle), "openapi all.rs misses `{needle}`");
    }
}

#[tokio::test]
async fn the_hurl_contract_follows_the_lowered_definition() {
    let generated = generate().await;
    // Lending: Intake has no entry criterion and no `auto;` → it waits
    // Enabled; VerifyBorrower likewise — the contract activates, claims,
    // starts, completes, and pins the illegal repeat.
    let lending = generated.read("hurl/70_cases_commercial_loan.hurl");
    let order = [
        "POST {{base_url}}/api/v1/cases/CommercialLoan\n",
        "HTTP 201",
        "case_id: jsonpath \"$.data.id\"",
        "GET {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}\n",
        "POST {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}/items/Intake/activate",
        "GET {{base_url}}/api/v1/cases/worklist",
        "POST {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}/items/VerifyBorrower/claim",
        "POST {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}/items/VerifyBorrower/start",
        "POST {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}/items/VerifyBorrower/complete",
        "HTTP 200",
        "POST {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}/items/VerifyBorrower/complete",
        "HTTP 409",
        "GET {{base_url}}/api/v1/cases/CommercialLoan/00000000-0000-0000-0000-000000000000",
        "HTTP 404",
        "GET {{base_url}}/api/v1/cases/CommercialLoan/{{case_id}}/history",
        "jsonpath \"$.data\" count > 0",
    ];
    let mut cursor = 0;
    for needle in order {
        let at = lending[cursor..]
            .find(needle)
            .unwrap_or_else(|| panic!("`{needle}` missing (or out of order) in:\n{lending}"));
        cursor += at + needle.len();
    }
    assert!(lending.contains("Authorization: Bearer {{api_key}}"));

    // Support: the Assessment stage enters on `ticket.create` — no human
    // task is reachable from a fresh start, so the task legs are omitted by
    // name, never guessed.
    let support = generated.read("hurl/71_cases_refund_desk.hurl");
    assert!(support.contains("Task legs omitted: no human task is reachable"));
    assert!(!support.contains("/claim"));
    assert!(support.contains("HTTP 404"));
}

#[tokio::test]
async fn a_run_without_cases_emits_no_case_api() {
    let root = write_fixture();
    let output = root.path().join("out-none");
    run(root.path(), &output, false).await;
    let mut stack = vec![output.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path.to_string_lossy().to_string();
            assert!(!name.contains("_cases_"), "unexpected case contract {name}");
            if name.ends_with(".rs") {
                let text = std::fs::read_to_string(&path).unwrap_or_default();
                assert!(
                    !text.contains("crate::cases::"),
                    "{name} references the case plane without cases"
                );
            }
        }
    }
}

// ── The case policy MERGES with the graph's policy (B2 review #1) ───────────

const ALPHA_MOX: &str = "package alpha\n\nclass Doc {\n    String title\n}\n";

const ALPHA_ACTOR: &str = r#"
import "alpha.mox"

actors Alpha {
    actor Clerk

    capability Prepare on Doc
    capability Approve on Doc

    grant Clerk {
        permit Prepare
    }

    never_both { Prepare, Approve }
}
"#;

const ALPHA_IFML: &str = r#"
domain "alpha" { schema "alpha"; }

import "alpha.actor"

view "DocList" {
    landmark: true;

    component "grid" {
        type: list;
        data: Doc;
        fields: [title];
    }
}
"#;

async fn ingest_ifml_policy(engine: &codegraph_grafeo::GrafeoEngine, dir: &Path) {
    std::fs::write(dir.join("alpha.mox"), ALPHA_MOX).unwrap();
    std::fs::write(dir.join("alpha.actor"), ALPHA_ACTOR).unwrap();
    std::fs::write(dir.join("app.ifml"), ALPHA_IFML).unwrap();
    let model = phero_ifml::parse_ifml_file(&dir.join("app.ifml")).expect("parse .ifml");
    let imported = codegraph::ifml_actor_import::ingest_actor_imports(
        engine,
        engine,
        &model,
        &dir.join("app.ifml"),
    )
    .await
    .expect("ifml policy ingests");
    assert_eq!(imported, 1);
}

async fn ingest_case_policies(engine: &codegraph_grafeo::GrafeoEngine, root: &Path) {
    let mut names = codegraph::ingest::cmmn_ingest::OwnedCaseNames::new();
    for ddd in ["support.ddd", "lending.ddd"] {
        let compiled =
            codegraph::ingest::ddd_ingest::read_and_compile_ddd(&root.join(ddd)).unwrap();
        codegraph::ingest::cmmn_ingest::ingest_owned_cases(engine, engine, &compiled, &mut names)
            .await
            .unwrap();
    }
}

async fn assert_both_policies(engine: &codegraph_grafeo::GrafeoEngine) {
    let policy = engine
        .get_actor_policy()
        .await
        .unwrap()
        .expect("the merged policy node");
    let groups: Vec<Vec<String>> = policy
        .never_both
        .iter()
        .map(|group| {
            let mut capabilities = group.capabilities.clone();
            capabilities.sort();
            capabilities
        })
        .collect();
    for expected in [["Approve", "Prepare"], ["ApproveRefund", "RaiseRefund"]] {
        assert!(
            groups.iter().any(|group| group == &expected),
            "never_both {expected:?} must survive the other pass: {groups:?}"
        );
    }
    assert_eq!(
        groups.len(),
        2,
        "no never_both group is duplicated: {groups:?}"
    );
    // Grants are not double-inserted when the same policy is seen twice.
    let grants = engine.get_grants().await.unwrap();
    let clerk = grants
        .iter()
        .filter(|grant| grant.actor == "Clerk" && grant.capability == "Prepare")
        .count();
    assert_eq!(clerk, 1, "the IFML grant is inserted once");
    let finance = grants
        .iter()
        .filter(|grant| grant.actor == "Finance" && grant.capability == "ApproveRefund")
        .count();
    assert_eq!(finance, 1, "the case grant is inserted once");
}

#[tokio::test]
async fn an_ifml_never_both_survives_the_case_policy_ingest() {
    let root = write_fixture();
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().expect("engine");
    ingest_ifml_policy(&engine, root.path()).await;
    ingest_case_policies(&engine, root.path()).await;
    assert_both_policies(&engine).await;
}

#[tokio::test]
async fn a_case_never_both_survives_a_later_ifml_policy_ingest() {
    let root = write_fixture();
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().expect("engine");
    ingest_case_policies(&engine, root.path()).await;
    ingest_ifml_policy(&engine, root.path()).await;
    // A re-ingest of the same IFML policy adds nothing.
    ingest_ifml_policy(&engine, root.path()).await;
    assert_both_policies(&engine).await;
}

// ── B2 review hardening ─────────────────────────────────────────────────────

#[tokio::test]
async fn the_claim_is_enforced_inside_the_save_transaction() {
    let generated = generate().await;
    let repository = generated.read("src/cases/repository.rs");
    // The save locks the targeted plan item and refuses another actor's
    // claim in the SAME transaction as the CAS write (not check-then-act).
    let save = &repository[repository.find("fn save(").unwrap()..];
    let guard = save
        .find("WHERE instance_id = $1 AND item_id = $2 FOR UPDATE")
        .unwrap();
    let cas = save.find("UPDATE platform.case_instance").unwrap();
    assert!(guard < cas, "the claim guard runs before the CAS write");
    assert!(save.contains("super::store::CLAIM_HELD"));
    let store = generated.read("src/cases/store.rs");
    assert!(store.contains("pub claim_guard: Option<String>,"));
    let routes = generated.read("src/cases/routes.rs");
    assert!(routes.contains("stamp.claim_guard = Some(target.0.clone());"));
    assert!(routes.contains("message.strip_prefix(CLAIM_HELD)"));
}

#[tokio::test]
async fn start_seeds_the_case_file_before_its_only_save() {
    let generated = generate().await;
    let routes = generated.read("src/cases/routes.rs");
    let start = &routes[routes.find("pub fn start_case_on(").unwrap()
        ..routes.find("pub fn read_case_on(").unwrap()];
    assert!(start.contains(".start(CaseId::new(id.to_string()), now)"));
    assert!(start.contains("CaseAction::CaseFileCreate("));
    assert!(start.contains("repository.save(&instance, None)"));
    assert!(!start.contains("apply_case"), "no per-item saves");
    assert!(!start.contains("start_case("), "no save before the seed");
}

#[tokio::test]
async fn the_store_pools_its_connections() {
    let generated = generate().await;
    let pool = generated.read("src/cases/pool.rs");
    assert!(pool.contains("pub const CASE_DB_POOL_SIZE_ENV: &str = \"CASE_DB_POOL_SIZE\";"));
    assert!(pool.contains("pub const DEFAULT_CASE_DB_POOL_SIZE: usize = 8;"));
    assert!(pool.contains("pub fn with_client<T>("));
    let module = generated.read("src/cases/mod.rs");
    assert!(module.contains("pub mod pool;"));
    assert!(module.contains("pool: Arc::new(pool::CasePool::from_env(database_url)),"));
    assert!(module.contains("PgCaseRepository::new(self.pool.clone(), organization_id)"));
    let repository = generated.read("src/cases/repository.rs");
    assert!(
        !repository.contains("postgres::Client::connect"),
        "every call goes through the pool"
    );
}

#[tokio::test]
async fn engine_errors_map_exhaustively_and_planning_matches_definitions() {
    let generated = generate().await;
    let routes = generated.read("src/cases/routes.rs");
    let engine = &routes
        [routes.find("fn engine_error(").unwrap()..routes.find("fn runtime_error(").unwrap()];
    assert!(!engine.contains("_ =>"), "no wildcard arm:\n{engine}");
    assert!(engine.contains("EngineError::Expression(_) => AppError::validation("));
    assert!(engine.contains("EngineError::DidNotQuiesce(_)"));
    assert!(routes.contains(
        "CaseRuntimeError::UnknownCase { .. } => AppError::not_found(error.to_string()),"
    ));
    assert!(!routes.contains("map_err(|error| AppError::not_found(error.to_string()))"));
    assert!(routes.contains(".find(|option| option.definition.0 == item)"));
    assert!(!routes.contains("option.name == item"));
    // Deterministic item resolution: the caller's claimed instance first.
    assert!(routes.contains("claims.get(&plan_item.id.0).is_some_and(|holder| holder == actor)"));
}

/// `api_key_mode = "agent"` through the Cedar gate (issue #877): keys are
/// agent principals evaluating as every actor type whose grants admit agent
/// sessions, never bypassed; their static `never_both` set is the union of
/// those grants, so a key holding both refund sides is denied the refund
/// desk's start — and the hurl contract pins it as a deterministic 403.
#[tokio::test]
async fn agent_mode_keys_evaluate_as_agent_principals_through_cedar() {
    let root = write_fixture();
    case_runtime_support::patch_support_for_generation(root.path());
    let profiles = root.path().join("profiles.toml");
    let text = std::fs::read_to_string(&profiles).unwrap();
    let patched = text.replace(
        "dependency_strategy = \"path\"",
        "dependency_strategy = \"path\"\napi_key_mode = \"agent\"",
    );
    assert_ne!(patched, text);
    std::fs::write(&profiles, patched).unwrap();
    let output = root.path().join("out");
    run(root.path(), &output, true).await;
    let generated = Generated {
        app: app_dir(&output),
        _root: root,
    };
    let authz = generated.read("src/cases/authz.rs");
    assert!(authz.contains("pub const API_KEY_BYPASS: bool = false;"));
    let key_types = &authz[authz.find("\"api_key\" => &[").unwrap()..];
    let key_types = &key_types[..key_types.find('\n').unwrap()];
    for actor in ["Support::Agent", "Support::Finance", "Support::Manager"] {
        assert!(key_types.contains(actor), "{key_types}");
    }
    let granted = &authz[authz.find("pub fn role_granted(").unwrap()..];
    assert!(granted.contains("\"api_key\" => &["), "{granted}");
    let hurl_dir = generated.app.join("hurl");
    let support = std::fs::read_dir(&hurl_dir)
        .unwrap()
        .flatten()
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("_cases_refund_desk")
        })
        .map(|entry| std::fs::read_to_string(entry.path()).unwrap())
        .expect("the refund desk contract");
    assert!(
        support.contains("START — denied to agent sessions"),
        "{support}"
    );
    assert!(support.contains("HTTP 403"), "{support}");
}
