//! Events producer — payload fields named after the aggregate's DECLARED id
//! (issue #898).
//!
//! An aggregate whose sole `id` feature is `id readonly Identifier
//! leaveRequestId` (a `wraps String` datatype) keeps its own column, forced to
//! `UUID` (issues #522/#821). An `.evt` payload field with that name and type
//! is pherolang-clean: its implicit binding is `self.<declared id>`. The
//! producer must bind it to that column, and the payload must lower to the
//! SAME Rust type the column has (`uuid::Uuid`) — one datatype, one type.
//!
//! Node-free (in-memory backend + the production ingest front doors).

use std::fs;
use std::path::{Path, PathBuf};

use codegraph_backend::{Backend, BackendConfig, create_backend};
use codegraph_generate::db::dialect::DatabaseTarget;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/events_producer_declared_id")
        .join(name)
}

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.ev]
label = "Ev"
schema_dir = "ev"
postgres_schema = "ev"
"#;

fn write_config(dir: &Path) -> PathBuf {
    let path = dir.join("domains.toml");
    fs::write(&path, DOMAINS_TOML).unwrap();
    path
}

async fn fixture_engine(config: &codegraph_config::DomainConfig) -> Backend {
    let backend = create_backend(&BackendConfig::default())
        .await
        .expect("in-memory backend");
    codegraph::ingest::mox_ingest::ingest_mox_files(
        backend.ingestor(),
        backend.querier(),
        &[fixture("ev.mox")],
        config,
        &config.defaults.type_suffix,
    )
    .await
    .expect("mox ingest");
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        backend.ingestor(),
        backend.querier(),
        &[fixture("ev.ddd")],
        config,
    )
    .await
    .expect("ddd ingest");
    codegraph::ingest::evt_ingest::ingest_evt_files(
        backend.ingestor(),
        backend.querier(),
        &[fixture("ev.evt")],
        config,
    )
    .await
    .expect("evt ingest");
    backend
}

/// The issue's reproduction: both lifecycle events plan, with no producer
/// refusal, and each payload id binds the declared identity column.
#[tokio::test]
async fn declared_id_payloads_bind_the_identity_column() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = write_config(dir.path());
    let config = codegraph_config::config::parse_domain_config(&config_path).unwrap();
    let engine = fixture_engine(&config).await;

    let report = codegraph_generate::events::producer::plan_for_graph(
        engine.querier(),
        &config,
        false,
        DatabaseTarget::Postgres,
    )
    .await
    .expect("planner");

    let refusals: Vec<&str> = report.refusals.iter().map(|r| r.body.as_str()).collect();
    assert!(
        refusals.is_empty(),
        "a pherolang-clean declared-id payload must not refuse; got {refusals:#?}"
    );

    for (event, field, column) in [
        ("LeaveRequested", "leaveRequestId", "leave_request_id"),
        ("AgreementSigned", "agreementId", "agreement_id"),
    ] {
        let plan = report
            .plans
            .iter()
            .find(|plan| plan.event.name == event)
            .unwrap_or_else(|| panic!("{event} must plan"));
        let payload = plan
            .event
            .fields
            .iter()
            .find(|f| f.name == field)
            .expect("payload field");
        assert_eq!(
            payload.rust_type, "uuid::Uuid",
            "{event}.{field}: `Identifier` must lower to the column's own type"
        );
        let bound = plan.bindings.iter().find_map(|binding| match binding {
            codegraph_generate::events::producer::ProducerBinding::Record {
                payload_field,
                response_field,
                ..
            } if payload_field == field => Some(response_field.as_str()),
            _ => None,
        });
        assert_eq!(
            bound,
            Some(column),
            "{event}.{field} must bind the declared identity column"
        );
    }
}

/// Doctor parity: the same model prints no `events producer` refusal.
#[test]
fn doctor_reports_no_producer_refusal_for_declared_id_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = write_config(dir.path());
    let config = codegraph_config::config::parse_domain_config(&config_path).unwrap();
    let args = codegraph::init::commands::DoctorArgs {
        config: config_path,
        schemas: None,
        classifier: None,
        profiles_config: None,
        mox_files: vec![fixture("ev.mox")],
        rosetta_files: Vec::new(),
        ddd_files: vec![fixture("ev.ddd")],
        evt_files: vec![fixture("ev.evt")],
        deploy_files: Vec::new(),
        actor_files: Vec::new(),
        ifml_files: Vec::new(),
        extension_points: None,
        fail_on_findings: false,
        graph_artifact: None,
        emit_graph: None,
        graph_reachability: Vec::new(),
    };
    let lines =
        codegraph::doctor_events::producer_diagnostics(&args, &config, DatabaseTarget::Postgres);
    assert!(
        lines
            .iter()
            .all(|line| !line.starts_with("WARN events producer")),
        "doctor must print no producer refusal; got: {lines:#?}"
    );
}

/// Cross-tool parity (issue #898): for every emission pherolang marks FULLY
/// bound — its payload carries the declaring contract, and the compile
/// reports no `E0413`/`E0414` — the producer must not answer R9 (no model
/// source). The two layers' binding contracts cannot drift apart again.
#[tokio::test]
async fn pherolang_bound_emissions_never_refuse_as_no_model_source() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = write_config(dir.path());
    let config = codegraph_config::config::parse_domain_config(&config_path).unwrap();

    // Compile the design WITH the event contract supplied (project mode).
    let evt = codegraph::ingest::evt_ingest::read_and_compile_evt(&fixture("ev.evt"))
        .expect("evt compiles");
    let evt_model = evt.compilation.model.clone().expect("event artifact");
    let mox_path = fixture("ev.mox").display().to_string();
    let mox_source = fs::read_to_string(fixture("ev.mox")).unwrap();
    let ddd_path = fixture("ev.ddd").display().to_string();
    let ddd_source = fs::read_to_string(fixture("ev.ddd")).unwrap();
    let inputs = phero_driver::CompileInputs::from_domains(&[(mox_path, mox_source)])
        .with_events([(fixture("ev.evt").display().to_string(), evt_model)]);
    let compiled =
        codegraph::ingest::compiler_stack::compile_ddd_str(&ddd_path, &ddd_source, &inputs);
    // E0413 (unbound) / E0414 (ambiguous) payload bindings are compile
    // errors: an error-free compile is a fully bound one.
    let errors = compiled
        .diagnostics
        .iter()
        .any(|(_, diagnostic)| diagnostic.is_error());
    assert!(
        !errors,
        "the fixture is pherolang-clean: {:?}",
        compiled.diagnostics
    );
    let model = compiled.model.expect("design artifact");
    let mut bound: Vec<(String, String)> = Vec::new();
    for module in &model.modules {
        for service in &module.services {
            for op in &service.operations {
                for emitted in &op.emitted_refs {
                    if emitted.contract.is_some() {
                        bound.push((op.name.clone(), emitted.name.clone()));
                    }
                }
            }
        }
    }
    assert!(
        !bound.is_empty(),
        "pherolang marks the fixture's emissions bound (parity is not vacuous)"
    );

    let engine = fixture_engine(&config).await;
    let report = codegraph_generate::events::producer::plan_for_graph(
        engine.querier(),
        &config,
        false,
        DatabaseTarget::Postgres,
    )
    .await
    .expect("planner");
    for (op, event) in &bound {
        assert!(
            !report.refusals.iter().any(|refusal| refusal.op == *op
                && refusal.event == *event
                && refusal.body.contains("has no model source")),
            "pherolang binds `{op}` → `{event}`, so the producer must not refuse R9: {:?}",
            report.refusals
        );
    }
}
