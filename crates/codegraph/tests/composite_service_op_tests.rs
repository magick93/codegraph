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

/// Every composite of the fixture lowers (issue #1104 Phase C), so the
/// pre-generation walker refuses none — and none is reported as an
/// entity-unbound op.
#[tokio::test]
async fn the_fixture_composites_lower_with_no_refusal() {
    let domain_config =
        codegraph_config::config::parse_domain_config(&fixture("domains.toml")).unwrap();
    let mock = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &mock,
        &mock,
        &[fixture("composites.mox")],
        &domain_config,
        &domain_config.defaults.type_suffix,
    )
    .await
    .unwrap();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &mock,
        &mock,
        &[fixture("composites.ddd")],
        &domain_config,
    )
    .await
    .unwrap();
    let body = codegraph_generate::ddd::service_ops::BodyRenderContext::default();
    let refusals =
        codegraph_generate::ddd::service_ops::composite_refusals(&mock, &domain_config, &body)
            .await
            .unwrap();
    assert!(refusals.is_empty(), "{refusals:?}");
    let dead = codegraph_generate::ddd::service_ops::dead_surface_warnings(&mock, &domain_config)
        .await
        .unwrap();
    assert!(
        dead.iter().all(|w| !w.contains("OnboardingService")),
        "{dead:?}"
    );
}

/// The full fixture through `driver::run`.
async fn run_fixture() -> tempfile::TempDir {
    let out = tempfile::tempdir().unwrap();
    let mox = vec![fixture("composites.mox")];
    let ddd = vec![fixture("composites.ddd")];
    let evt = vec![fixture("composites.evt")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture("domains.toml"),
        output: out.path(),
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            evt_files: &evt,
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
    .expect("the composites generate");
    out
}

/// The text of the `pub async fn {name}(` item in `source`.
fn fn_text<'a>(source: &'a str, name: &str) -> &'a str {
    let start = source
        .find(&format!("pub async fn {name}("))
        .unwrap_or_else(|| panic!("no `{name}` in:\n{source}"));
    let rest = &source[start..];
    let end = rest.find("\n}\n").map_or(rest.len(), |i| i + 3);
    &rest[..end]
}

#[tokio::test]
async fn a_composite_runs_its_steps_on_one_unit_and_answers_one_record_per_step() {
    let out = run_fixture().await;
    let router = read(&out, "src/api/hiring/router.rs");
    assert!(
        router.contains("\"/actions/hire\", axum::routing::post(person_handler::service_op_hire)"),
        "{router}"
    );
    let person = read(&out, "src/api/hiring/person_handler.rs");
    let hire = fn_text(&person, "service_op_hire_exec");
    let enrol = hire
        .find("service_op_enrol_exec_in(&unit,")
        .expect("step enrol runs on the unit");
    let register = hire
        .find("crate::api::hiring::worker_handler::service_op_register_exec_in(&unit,")
        .expect("step register runs on the unit");
    assert!(enrol < register, "the steps run in order:\n{hire}");
    assert!(
        hire.contains("step_register_input_object.insert(\"person\".to_string(), serde_json::json!(step_enrol.id));"),
        "register's `person` is enrol's id:\n{hire}"
    );
    assert_eq!(hire.matches("unit_db.begin(").count(), 1, "{hire}");
    assert_eq!(hire.matches("unit.commit()").count(), 1, "{hire}");
    assert!(
        hire.contains("\"enrol\": step_enrol,") && hire.contains("\"register\": step_register,"),
        "{hire}"
    );
    assert!(hire.contains("StatusCode::CREATED"), "{hire}");
    assert!(
        person.contains("pub struct HireCompositeRequest"),
        "{person}"
    );
    let onboard = fn_text(&person, "service_op_onboard_exec");
    assert!(
        onboard.contains("step_start_input_object.insert(\"manager\".to_string(), serde_json::json!(step_enrol.id));")
            && onboard.contains("step_start_input_object.insert(\"worker\".to_string(), serde_json::json!(step_register.id));"),
        "{onboard}"
    );
    // The steps' callables run on their caller's unit and commit nothing.
    let worker = read(&out, "src/api/hiring/worker_handler.rs");
    let register_in = fn_text(&worker, "service_op_register_exec_in");
    assert!(
        register_in.contains("unit: &crate::uow::Tx<'_>,"),
        "{register_in}"
    );
    assert!(
        register_in.contains(".create_in(&unit, item,"),
        "{register_in}"
    );
    assert!(
        !register_in.contains("unit.commit()") && !register_in.contains("unit_db"),
        "{register_in}"
    );
    assert!(
        register_in.trim_end().ends_with("Ok(response)\n}")
            || register_in.contains("    Ok(response)\n}"),
        "{register_in}"
    );
    // The hurl actions contract pins the 201 and the rolled-back 422.
    let hurl_dir = out.path().join("hurl");
    let actions = std::fs::read_dir(&hurl_dir)
        .unwrap()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .find(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with("_hiring_person_actions.hurl"))
        })
        .expect("the Person actions contract");
    let contract = std::fs::read_to_string(actions).unwrap();
    let hire_post = "/person/actions/hire";
    assert!(contract.contains(hire_post), "{contract}");
    // One leg per `# service op` header.
    let legs: Vec<&str> = contract.split("# service op ").skip(1).collect();
    let created = legs
        .iter()
        .find(|leg| leg.contains(hire_post) && leg.contains("HTTP 201"))
        .unwrap_or_else(|| panic!("a 201 leg for `hire`:\n{contract}"));
    assert!(
        created.contains(
            "{\"enrol\":{\"name\":\"contract-sample\"},\"register\":{\"role\":\"contract-sample\"}}"
        ),
        "both steps, the bound member left out:\n{created}"
    );
    assert!(
        legs.iter().any(|leg| leg.contains(hire_post)
            && leg.contains("HTTP 422")
            && leg.contains("{\"enrol\":{\"name\":\"contract-sample\"}}")),
        "a 422 leg for `hire` without its last step:\n{contract}"
    );
    let enrol_in = fn_text(&person, "service_op_enrol_exec_in");
    assert!(
        enrol_in.contains(
            "Result<crate::domain::hiring::person::dto_response::PersonResponse, AppError>"
        ),
        "{enrol_in}"
    );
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

/// The producer profile for the publishing pin: `events_producer` on.
const PRODUCER_PROFILE: &str = r#"
[profiles.default.meta]
name = "default"
version = "1.0.0"
description = ""

[profiles.default.features]
events_producer = true

[profiles.default.api]
generators = [
    "ddl", "sea_orm_entity", "dto", "domain_types_dto", "repository",
    "command", "query", "handler", "router", "errors", "evt_events",
]
"#;

/// With `events_producer` on, `hire`'s `emits WorkerOnboarded { workerId =
/// register.id; personId = enrol.id; }` publishes from the composite handler,
/// after the last step and before the commit, on the unit's connection — and
/// the first step entity's command plane publishes nothing for it.
#[tokio::test]
async fn a_composite_publishes_its_emits_from_the_step_records_on_its_unit() {
    let src = tempfile::tempdir().unwrap();
    for name in ["composites.mox", "composites.ddd"] {
        std::fs::copy(fixture(name), src.path().join(name)).unwrap();
    }
    let evt = std::fs::read_to_string(fixture("composites.evt")).unwrap();
    std::fs::write(
        src.path().join("composites.evt"),
        format!("{evt}\nchannel onboarding {{\n    publishes WorkerOnboarded;\n}}\n"),
    )
    .unwrap();
    let profiles = src.path().join("profiles.toml");
    std::fs::write(&profiles, PRODUCER_PROFILE).unwrap();
    let out = tempfile::tempdir().unwrap();
    let mox = vec![src.path().join("composites.mox")];
    let ddd = vec![src.path().join("composites.ddd")];
    let evt = vec![src.path().join("composites.evt")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture("domains.toml"),
        output: out.path(),
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox,
            ddd_files: &ddd,
            evt_files: &evt,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("the publishing composite generates");
    let person = read(&out, "src/api/hiring/person_handler.rs");
    let hire = fn_text(&person, "service_op_hire_exec");
    let register = hire
        .find("service_op_register_exec_in(&unit,")
        .expect("step register");
    let publish = hire
        .find("crate::events::emit::publish_onboarding_in_tx(publish_conn, crate::events::emit::OnboardingEvent::WorkerOnboarded(worker_onboarded_payload), &publish_ctx)")
        .unwrap_or_else(|| panic!("the composite publishes:\n{hire}"));
    assert!(
        register < publish,
        "the publish follows the last step:\n{hire}"
    );
    assert!(
        hire.contains("worker_id: step_register.id.to_string(),")
            && hire.contains("person_id: step_enrol.id.to_string(),"),
        "the payload binds the step records:\n{hire}"
    );
    assert!(hire.contains("let publish_conn = unit.conn();"), "{hire}");
    assert!(hire.contains("entity_id: Some(step_enrol.id),"), "{hire}");
    let command = read(&out, "src/domain/hiring/person/command.rs");
    assert!(
        !command.contains("WorkerOnboarded"),
        "the Person command publishes nothing:\n{command}"
    );
}
