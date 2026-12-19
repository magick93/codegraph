//! Composite service operations (issue #1104, pherolang#525).
//!
//! `onboard => [PersonService.enrol, WorkerService.register,
//! EmploymentService.start { manager = enrol }]` runs several service
//! operations in one unit of work. The fixture under
//! `fixtures/composites/` is pherolang's own conformance fixture, copied
//! verbatim.
//!
//! These pins cover the ingest mirror: the steps, their resolved bindings
//! (implicit ones included) and the service identity reach the graph.

use std::path::PathBuf;

use codegraph_core::mock::MockEngine;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DddServiceOperation, DddStepBinding};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/composites")
        .join(name)
}

async fn ingested_operations() -> Vec<(String, DddServiceOperation)> {
    let domain_config =
        codegraph_config::config::parse_domain_config(&fixture("domains.toml")).unwrap();
    let mock = MockEngine::new();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &mock,
        &mock,
        &[fixture("composites.ddd")],
        &domain_config,
    )
    .await
    .expect("the composites design ingests");
    let models = mock.get_ddd_models().await.unwrap();
    assert_eq!(models.len(), 1);
    models[0]
        .services
        .iter()
        .flat_map(|service| {
            service
                .operations
                .iter()
                .map(|op| (service.name.clone(), op.clone()))
        })
        .collect()
}

fn find<'a>(
    ops: &'a [(String, DddServiceOperation)],
    service: &str,
    name: &str,
) -> &'a DddServiceOperation {
    ops.iter()
        .find(|(s, op)| s == service && op.name == name)
        .map(|(_, op)| op)
        .unwrap_or_else(|| panic!("{service}.{name} is ingested"))
}

#[tokio::test]
async fn composite_steps_and_resolved_bindings_reach_the_graph() {
    let ops = ingested_operations().await;

    let onboard = find(&ops, "OnboardingService", "onboard");
    assert!(onboard.is_composite());
    let steps: Vec<(&str, &str)> = onboard
        .steps
        .iter()
        .map(|s| (s.service.as_str(), s.operation.as_str()))
        .collect();
    assert_eq!(
        steps,
        [
            ("PersonService", "enrol"),
            ("WorkerService", "register"),
            ("EmploymentService", "start"),
        ]
    );
    assert!(
        onboard.steps[0].bindings.is_empty(),
        "the first step binds nothing"
    );
    assert_eq!(
        onboard.steps[1].bindings,
        [DddStepBinding {
            member: "person".into(),
            from_step: 0
        }],
        "the implicit binding is resolved upstream"
    );
    assert_eq!(
        onboard.steps[2].bindings,
        [
            DddStepBinding {
                member: "worker".into(),
                from_step: 1
            },
            DddStepBinding {
                member: "manager".into(),
                from_step: 0
            },
        ],
        "implicit and explicit bindings, in the input's member order"
    );
    assert!(
        onboard.steps.iter().all(|s| s.service_ref.is_some()),
        "every step carries its resolved service identity"
    );
    assert_eq!(onboard.capabilities, ["Onboard"]);

    let hire = find(&ops, "OnboardingService", "hire");
    assert_eq!(hire.steps.len(), 2);
    assert_eq!(hire.emits, ["WorkerOnboarded"]);

    // The steps themselves are ordinary body operations.
    let enrol = find(&ops, "PersonService", "enrol");
    assert!(!enrol.is_composite());
    assert!(enrol.bodies.contains_key("stmt"));
}

#[test]
fn a_non_composite_operation_serializes_without_steps() {
    let op: DddServiceOperation = serde_json::from_value(serde_json::json!({
        "name": "notify",
        "return_type": null,
        "return_multiplicity": null,
        "params": [],
        "delegation_target": null,
        "delegation_operation": null,
        "capabilities": [],
        "ordinal": 0
    }))
    .expect("a pre-#1104 payload still parses");
    assert!(op.steps.is_empty());
    let json = serde_json::to_string(&op).unwrap();
    assert!(
        !json.contains("steps"),
        "steps are omitted when empty: {json}"
    );
}

/// Until composites lower (issue #1104), every composite is a named refusal
/// before any tree is written — never an operation with no API surface
/// while the run reports success.
#[tokio::test]
async fn every_composite_is_refused_by_name_before_generation() {
    let domain_config =
        codegraph_config::config::parse_domain_config(&fixture("domains.toml")).unwrap();
    let mock = MockEngine::new();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &mock,
        &mock,
        &[fixture("composites.ddd")],
        &domain_config,
    )
    .await
    .unwrap();
    let refusals = codegraph_generate::ddd::service_ops::composite_refusals(&mock)
        .await
        .unwrap();
    assert_eq!(
        refusals,
        [
            "composite service op `OnboardingService::hire` runs [PersonService.enrol, \
             WorkerService.register] in one unit of work; codegraph does not lower \
             composite operations yet (issue #1104), so it would emit no API surface — \
             remove it or wait for composite support",
            "composite service op `OnboardingService::onboard` runs [PersonService.enrol, \
             WorkerService.register, EmploymentService.start] in one unit of work; \
             codegraph does not lower composite operations yet (issue #1104), so it would \
             emit no API surface — remove it or wait for composite support",
        ]
    );
    // A composite is not also reported as an entity-unbound op.
    let dead = codegraph_generate::ddd::service_ops::dead_surface_warnings(&mock, &domain_config)
        .await
        .unwrap();
    assert!(
        dead.iter().all(|w| !w.contains("OnboardingService")),
        "{dead:?}"
    );
}

#[tokio::test]
async fn a_run_over_a_composite_fails_validation_and_writes_no_tree() {
    let out = tempfile::tempdir().unwrap();
    let mox = vec![fixture("composites.mox")];
    let ddd = vec![fixture("composites.ddd")];
    let err = codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture("domains.toml"),
        output: out.path(),
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(out.path().join("no-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect_err("a composite must refuse the run");
    let message = format!("{err:?}");
    assert!(message.contains("Validation"), "{message}");
    assert!(!out.path().join("src").exists(), "no tree is written");
}

#[test]
fn doctor_fails_on_a_composite() {
    let summary = codegraph::init::commands::cmd_doctor(&codegraph::init::commands::DoctorArgs {
        config: fixture("domains.toml"),
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![fixture("composites.mox")],
        rosetta_files: vec![],
        ddd_files: vec![fixture("composites.ddd")],
        evt_files: vec![],
        deploy_files: vec![],
        actor_files: Vec::new(),
        ifml_files: vec![],
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: vec![],
    });
    // The `FAIL ddd composites` lines print the run path's text (above);
    // a hard check fails doctor.
    let err = summary.expect_err("the composite is a hard doctor failure");
    assert!(err.to_string().contains("1 hard check(s) failed"), "{err}");
}

// ── Phase B: the steps lower on their own ───────────────────────────────

/// The fixture's design without `OnboardingService` (the composites) and the
/// `.evt` import only its `emits` reads — so the steps generate alone.
fn steps_only_design(dir: &std::path::Path) -> PathBuf {
    let source = std::fs::read_to_string(fixture("composites.ddd")).unwrap();
    let mut out = String::new();
    let mut skipping = false;
    for line in source.lines() {
        if line.trim() == "import \"composites.evt\";" {
            continue;
        }
        if line.trim_start().starts_with("service OnboardingService") {
            skipping = true;
            continue;
        }
        if skipping {
            if line == "        }" {
                skipping = false;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    assert!(!out.contains("OnboardingService"), "composites stripped");
    std::fs::copy(fixture("composites.mox"), dir.join("composites.mox")).unwrap();
    let path = dir.join("composites.ddd");
    std::fs::write(&path, out).unwrap();
    path
}

async fn run_steps_only(design: &str) -> Result<tempfile::TempDir, String> {
    let src = tempfile::tempdir().unwrap();
    let ddd_path = steps_only_design(src.path());
    if !design.is_empty() {
        let text = std::fs::read_to_string(&ddd_path).unwrap();
        std::fs::write(&ddd_path, text.replace("return person;", design)).unwrap();
    }
    let out = tempfile::tempdir().unwrap();
    let mox = vec![src.path().join("composites.mox")];
    let ddd = vec![ddd_path];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture("domains.toml"),
        output: out.path(),
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(out.path().join("no-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .map(|_| out)
    .map_err(|e| format!("{e:?}"))
}

fn read(out: &tempfile::TempDir, rel: &str) -> String {
    std::fs::read_to_string(out.path().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

#[tokio::test]
async fn create_step_bodies_lower_as_collection_level_creates() {
    let out = run_steps_only("").await.expect("the steps generate");
    for (entity, op) in [
        ("person", "enrol"),
        ("worker", "register"),
        ("employment", "start"),
    ] {
        let router = read(&out, "src/api/hiring/router.rs");
        assert!(
            router.contains(&format!("\"/actions/{op}\"")),
            "{entity} mounts the collection-level `{op}` route:\n{router}"
        );
        let handler = read(&out, &format!("src/api/hiring/{entity}_handler.rs"));
        let title = format!("{}{}", entity[..1].to_uppercase(), &entity[1..]);
        assert!(
            handler.contains(&format!("Create{title}Request")),
            "`{op}` builds the create request"
        );
        assert!(
            handler.contains("StatusCode::CREATED"),
            "`{op}` answers 201"
        );
        assert!(!handler.contains(&format!("service op `{op}` is not implemented")));
    }
    let worker = read(&out, "src/api/hiring/worker_handler.rs");
    assert!(
        worker.contains("person_id"),
        "`person` maps onto `person_id`"
    );
    let employment = read(&out, "src/api/hiring/employment_handler.rs");
    for field in ["worker_id", "manager_id", "mentor_id"] {
        assert!(employment.contains(field), "`start` maps onto `{field}`");
    }
}

#[tokio::test]
async fn a_create_body_with_more_statements_stays_a_named_refusal() {
    let src = tempfile::tempdir().unwrap();
    let ddd = steps_only_design(src.path());
    let text = std::fs::read_to_string(&ddd).unwrap();
    std::fs::write(
        &ddd,
        text.replace(
            "return person;",
            "person.name = \"x\";\n                return person;",
        ),
    )
    .unwrap();
    let config = codegraph_config::config::parse_domain_config(&fixture("domains.toml")).unwrap();
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        &[src.path().join("composites.mox")],
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(&engine, &engine, &[ddd], &config)
        .await
        .unwrap();
    let refusals = codegraph_generate::ddd::service_ops::body_refusals(&engine, &config)
        .await
        .unwrap();
    let enrol: Vec<&String> = refusals.iter().filter(|r| r.contains("`enrol`")).collect();
    assert_eq!(enrol.len(), 1, "{refusals:?}");
    assert!(
        enrol[0].contains("let x = self.create(input); return x;"),
        "the refusal names the supported shape: {}",
        enrol[0]
    );
    // The canonical steps refuse nothing.
    assert!(
        !refusals
            .iter()
            .any(|r| r.contains("`register`") || r.contains("`start`")),
        "{refusals:?}"
    );
}
