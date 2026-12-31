//! Hand-written service-operation bodies (issue #1115).
//!
//! `[service_ops."Service.op"] implemented = "manual"` keeps the route
//! generated — capability gate, record load, one transaction under the
//! caller's RLS session — and calls a consumer-owned function on that unit
//! of work in place of the generated body. Pins (node-free PR-CI):
//! - the handler builds `ManualOpContext` from the request's `unit` and
//!   commits on `Ok`; the gate runs first;
//! - the body file is a write-once stub, or a verbatim copy of the
//!   committed `[manual_ops] dir` file;
//! - a nested child entity's operation works the same way;
//! - the hurl contract pins only the record load's 404;
//! - a protected operation, or one over an entity without `read`, is a
//!   named refusal before any tree is written.

#[path = "service_ops_fixture.rs"]
mod fixture;

use std::fs;
use std::path::Path;

use fixture::{PAYROLL_DDD, ingest, read, run_generation, tempdir, write_fixture_in};

fn with_config(table: &str) -> fixture::Fixture {
    let fixture = write_fixture_in("manual_ops", PAYROLL_DDD);
    let mut config = fs::read_to_string(&fixture.config).unwrap();
    config.push_str(table);
    fs::write(&fixture.config, config).unwrap();
    fixture
}

const MANUAL: &str = r#"
[service_ops."PayRunService.archive"]
implemented = "manual"

[service_ops."PayRunService.approve"]
implemented = "manual"

[service_ops."PayRunLineService.adjust"]
implemented = "manual"
"#;

async fn generate(fixture: &fixture::Fixture, out: &Path) {
    let engine = ingest(fixture).await;
    let domain_types = tempdir();
    let hooks = tempdir();
    let report = run_generation(&engine, fixture, out, domain_types.path(), hooks.path()).await;
    assert!(!report.has_errors(), "generation errors: {report:?}");
}

fn handler_fn<'a>(handler: &'a str, name: &str) -> &'a str {
    let start = handler
        .find(&format!("pub async fn {name}("))
        .unwrap_or_else(|| panic!("no `{name}` in the handler"));
    let rest = &handler[start..];
    let end = rest.find("\n}\n").expect("fn end");
    &rest[..end]
}

#[tokio::test]
async fn a_manual_operation_calls_the_consumer_body_on_the_request_unit() {
    let fixture = with_config(MANUAL);
    let out = tempdir();
    generate(&fixture, out.path()).await;

    let handler = read(&out.path().join("src/api/payroll/pay_run_handler.rs"));
    assert!(
        handler.contains("pub struct ManualOpContext<'u, 'a> {")
            && handler.contains("    pub unit: &'u crate::uow::Tx<'a>,"),
        "the context type is in the handler module:\n{handler}"
    );
    let exec = handler_fn(&handler, "service_op_approve_exec");
    let open = exec
        .find("let unit = unit_db.begin(")
        .expect("one unit per request");
    let load = exec
        .find("find_by_id_in(&unit")
        .expect("the record load runs on the unit");
    let gate = exec
        .find("service_op_approve_authorize(")
        .expect("the capability gate");
    let call = exec
        .find("crate::domain::payroll::pay_run::manual_ops::approve(&context, response, body.map(")
        .expect("the consumer body is called");
    assert!(
        open < load && load < gate && gate < call,
        "unit → load → gate → body:\n{exec}"
    );
    assert!(
        exec.contains("let context = ManualOpContext {")
            && exec.contains("unit: &unit,")
            && exec.contains("unit.commit().await"),
        "the body runs on the request's unit, which commits on Ok:\n{exec}"
    );
    assert!(
        !exec.contains("_commands.update_in("),
        "no generated write:\n{exec}"
    );

    // The write-once stub: one function per manual operation, 501 until
    // implemented, typed over the entity's response DTO.
    let body_path = out.path().join("src/domain/payroll/pay_run/manual_ops.rs");
    let stub = read(&body_path);
    for op in ["archive", "approve"] {
        assert!(
            stub.contains(&format!(
                "pub async fn {op}(\n    _context: &ManualOpContext<'_, '_>,"
            )),
            "{stub}"
        );
    }
    assert!(stub.contains(") -> Result<PayRunResponse, AppError> {"));

    // A nested child entity's operation: the scoped load, same call shape.
    let child = read(&out.path().join("src/api/payroll/pay_run_line_handler.rs"));
    let exec = handler_fn(&child, "service_op_adjust_exec");
    assert!(
        exec.contains("find_by_id_scoped_in(&unit")
            && exec.contains("crate::domain::payroll::pay_run_line::manual_ops::adjust(&context"),
        "{exec}"
    );
    assert!(
        out.path()
            .join("src/domain/payroll/pay_run_line/manual_ops.rs")
            .exists()
    );

    // An operation left generated keeps its lowering.
    let purge = handler_fn(&handler, "service_op_purge_exec");
    assert!(purge.contains("_commands.delete_in(&unit") && !purge.contains("manual_ops::"));

    // The hurl contract pins only what the generator owns: the 404 of the
    // record load (zero uuid). No 200 leg for the hand-written outcome.
    let hurl_dir = out.path().join("hurl");
    let actions = fs::read_dir(&hurl_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.to_string_lossy()
                .ends_with("_payroll_pay_run_actions.hurl")
        })
        .expect("the actions contract");
    let actions = read(&actions);
    assert!(
        actions.contains("00000000-0000-0000-0000-000000000000/actions/approve")
            && !actions.contains("{{pay_run_id}}/actions/approve"),
        "{actions}"
    );

    // Write-once: a hand edit survives the next run.
    fs::write(&body_path, format!("{stub}\n// mine\n")).unwrap();
    generate(&fixture, out.path()).await;
    assert!(
        read(&body_path).ends_with("// mine\n"),
        "the hand edit survives"
    );
}

#[tokio::test]
async fn a_committed_body_directory_is_copied_on_every_run() {
    let committed = tempdir();
    fs::create_dir_all(committed.path().join("payroll")).unwrap();
    let source = "// committed body\n";
    fs::write(committed.path().join("payroll/pay_run.rs"), source).unwrap();
    let fixture = with_config(&format!(
        "{}\n[manual_ops]\ndir = \"{}\"\n",
        r#"
[service_ops."PayRunService.approve"]
implemented = "manual"
"#,
        committed.path().display()
    ));
    let out = tempdir();
    generate(&fixture, out.path()).await;
    assert_eq!(
        read(&out.path().join("src/domain/payroll/pay_run/manual_ops.rs")),
        source
    );
}

#[tokio::test]
async fn a_manual_protected_operation_is_refused_before_generation() {
    let fixture = with_config(
        r#"
[service_ops."PayRunService.internalAdjust"]
implemented = "manual"
"#,
    );
    let engine = ingest(&fixture).await;
    let config = codegraph_config::config::parse_domain_config(&fixture.config).unwrap();
    let issues = codegraph::validate::ValidationPass::run(&engine, &config).await;
    assert!(
        issues.iter().any(|i| {
            matches!(i.severity, codegraph::validate::Severity::Error)
                && i.message.contains("PayRunService.internalAdjust")
                && i.message.contains("protected")
        }),
        "{issues:?}"
    );
}

#[test]
fn an_unknown_implementation_is_a_parse_error() {
    let fixture = with_config(
        r#"
[service_ops."PayRunService.approve"]
implemented = "external"
"#,
    );
    let err = codegraph_config::config::parse_domain_config(&fixture.config)
        .expect_err("only `manual` is accepted");
    assert!(err.to_string().contains("manual"), "{err}");
}

/// The `{fn}_in` callable's text.
fn in_fn<'a>(handler: &'a str, op: &str) -> &'a str {
    handler_fn(handler, &format!("service_op_{op}_in"))
}

/// Every record-answering operation of a domain holding a hand-written body
/// is callable on that body's unit of work: the route's own steps, with no
/// unit opened, committed or released.
#[tokio::test]
async fn generated_operations_are_callable_on_the_bodys_unit() {
    let fixture = with_config(MANUAL);
    let out = tempdir();
    generate(&fixture, out.path()).await;
    let handler = read(&out.path().join("src/api/payroll/pay_run_handler.rs"));

    let submit = in_fn(&handler, "submit");
    let load = submit.find("find_by_id_in(&unit").expect("the load");
    let gate = submit.find("service_op_submit_authorize(").expect("gate");
    let write = submit.find("_commands.update_in(").expect("the write");
    assert!(load < gate && gate < write, "{submit}");
    assert!(
        submit.contains("    unit: &crate::uow::Tx<'_>,")
            && submit.contains("Ok(updated)")
            && !submit.contains("unit_db")
            && !submit.contains(".commit()")
            && !submit.contains("into_response"),
        "{submit}"
    );
    // A hand-written operation is callable too; a delete answers no record.
    assert!(in_fn(&handler, "approve").contains("manual_ops::approve(&context"));
    assert!(!handler.contains("service_op_purge_in("));

    // Without a hand-written body the handler is unchanged.
    let plain = write_fixture_in("manual_ops_plain", PAYROLL_DDD);
    let out = tempdir();
    generate(&plain, out.path()).await;
    let handler = read(&out.path().join("src/api/payroll/pay_run_handler.rs"));
    assert!(
        !handler.contains("_in(\n    unit: &crate::uow::Tx"),
        "{handler}"
    );
}

/// A declared `transition` runs before the body, which receives the moved
/// record; an operation that declares none infers none.
#[tokio::test]
async fn a_declared_transition_runs_before_the_body() {
    let bound = PAYROLL_DDD.replace(
        "approve => PayRunRepository.save capability ApprovePayRun",
        "approve => PayRunRepository.save capability ApprovePayRun transition Approve",
    );
    assert_ne!(bound, PAYROLL_DDD, "the fixture's `approve` delegation");
    let fixture = write_fixture_in("manual_ops_transition", &bound);
    let mut config = fs::read_to_string(&fixture.config).unwrap();
    config.push_str(MANUAL);
    fs::write(&fixture.config, config).unwrap();
    let out = tempdir();
    generate(&fixture, out.path()).await;
    let handler = read(&out.path().join("src/api/payroll/pay_run_handler.rs"));

    let approve = handler_fn(&handler, "service_op_approve_exec");
    let gate = approve.find("service_op_approve_authorize(").expect("gate");
    let kernel = approve.find("MachineRuntime::from_json").expect("kernel");
    let write = approve.find("_commands.update_in(").expect("the move");
    let moved = approve.find("let response = updated;").expect("rebind");
    let body = approve
        .find("manual_ops::approve(&context, response")
        .expect("body");
    assert!(
        gate < kernel && kernel < write && write < moved && moved < body,
        "gate → machine → write → body:\n{approve}"
    );
    assert!(handler.contains("Not allowed from the record's current state"));

    // `archive` declares no transition, so none is applied.
    let archive = handler_fn(&handler, "service_op_archive_exec");
    assert!(!archive.contains("MachineRuntime"), "{archive}");
}

/// `PAYROLL_DDD` with a machine edge a background run fails along.
fn background_ddd() -> String {
    PAYROLL_DDD.replace(
        "submit => PayRunRepository.save capability SubmitPayRun when (payRunStatus == Draft);",
        "submit => PayRunRepository.save capability SubmitPayRun transition Submit when (payRunStatus == Draft);",
    )
}

const BACKGROUND: &str = r#"
[service_ops."PayRunService.submit"]
implemented = "manual"
run = "background"
on_failure = { transition = "Abandon", reason = "note" }

[domains.payroll.retention]
clear_input_after_days = "never"
delete_after_days = 14
"#;

fn background_fixture(ddd: &str, table: &str) -> fixture::Fixture {
    let fixture = write_fixture_in("manual_ops_background", ddd);
    let mut config = fs::read_to_string(&fixture.config).unwrap();
    config.push_str(table);
    fs::write(&fixture.config, config).unwrap();
    fixture
}

/// A background operation answers 202 from the transaction that moved the
/// record and recorded the job; the body runs from the job callable, on a
/// unit the runner opened, with none of the request's gates.
#[tokio::test]
async fn a_background_operation_records_a_job_and_runs_apart_from_the_request() {
    let ddd = background_ddd();
    assert_ne!(ddd, PAYROLL_DDD, "the fixture's `submit` delegation");
    let fixture = background_fixture(&ddd, BACKGROUND);
    let out = tempdir();
    generate(&fixture, out.path()).await;
    let handler = read(&out.path().join("src/api/payroll/pay_run_handler.rs"));

    let exec = handler_fn(&handler, "service_op_submit_exec");
    let gate = exec.find("service_op_submit_authorize(").expect("gate");
    let moved = exec.find("let response = updated;").expect("transition");
    let job = exec
        .find("crate::operation_jobs::enqueue(\n                &unit,")
        .or_else(|| exec.find("crate::operation_jobs::enqueue("))
        .expect("the job row");
    let commit = exec.find("unit.commit()").expect("one commit");
    assert!(
        gate < moved && moved < job && job < commit,
        "gate → transition → job → commit:\n{exec}"
    );
    assert!(
        exec.contains("StatusCode::ACCEPTED") && !exec.contains("manual_ops::"),
        "{exec}"
    );
    assert!(handler.contains("(status = 202,"), "{handler}");
    // The op answers before its body runs, so nothing can compose it.
    assert!(!handler.contains("service_op_submit_in("));

    let job = handler_fn(&handler, "service_op_submit_job");
    assert!(
        job.contains("find_by_id_in(&unit")
            && job.contains("manual_ops::submit(&context, response")
            && !job.contains("_authorize(")
            && !job.contains("unit_db"),
        "{job}"
    );
    let failed = handler_fn(&handler, "service_op_submit_failed");
    assert!(
        failed.contains(r#"if !["Calculating"].contains(&current_state.as_str())"#)
            && failed.contains(r#""pay_run_status": "Cancelled", "note": reason"#),
        "{failed}"
    );

    let jobs = read(&out.path().join("src/operation_jobs.rs"));
    assert!(
        jobs.contains(r#""PayRunService.submit" => {"#)
            && jobs.contains("crate::api::payroll::pay_run_handler::service_op_submit_job("),
        "{jobs}"
    );
    // The 202 says where its status is read, and that route is mounted,
    // documented, and asks the record's table who may read it.
    assert!(
        exec.contains(r#"crate::operation_jobs::status_url("payroll", job_id)"#)
            && exec.contains("header::LOCATION")
            && exec.contains("header::RETRY_AFTER"),
        "{exec}"
    );
    assert!(handler.contains(r#"headers(("Location" = String"#));
    let router = read(&out.path().join("src/api/payroll/router.rs"));
    assert!(
        router.contains(r#".route("/operations/{id}", axum::routing::get("#),
        "{router}"
    );
    let status = read(&out.path().join("src/api/payroll/operations.rs"));
    assert!(
        status.contains(r#"path = "/api/v1/payroll/operations/{id}""#),
        "{status}"
    );
    assert!(
        jobs.contains(r#"FROM "payroll"."pay_run" WHERE "id" = $1"#),
        "{jobs}"
    );
    assert!(
        read(&out.path().join("src/server.rs")).contains("crate::operation_jobs::spawn(state"),
        "the monolith polls"
    );
    let migration = read(&out.path().join("migrations/026000_operation_jobs.sql"));
    assert!(migration.contains("ENABLE ROW LEVEL SECURITY"));

    // A caller may cancel it: a run asks before it commits, and nothing of
    // the body is kept.
    assert!(router.contains(r#".route("/operations/{id}/cancel", axum::routing::post("#));
    assert!(status.contains(r#"path = "/api/v1/payroll/operations/{id}/cancel""#));
    let run = &jobs[jobs.find("async fn attempt(").expect("the run")..];
    let asked = run
        .find("operation_cancel_requested(")
        .expect("the question");
    assert!(
        run.find("service_op_submit_job(").unwrap() < asked
            && asked < run.find(r#"settle(&unit, job, "succeeded""#).unwrap(),
        "body → cancelled? → success mark:\n{jobs}"
    );
    // The event is queued by the statement that finishes the job.
    let events = read(&out.path().join("migrations/028000_operation_events.sql"));
    assert!(
        events.contains("AFTER UPDATE OF status ON platform.operation_job")
            && events.contains("'tenant_id', NEW.organization_id"),
        "{events}"
    );

    // Finished jobs are cleaned up at the domain's own ages, and the document
    // says how long a status can be read.
    let rules = read(&out.path().join("src/jobs.rs"));
    assert!(
        rules.contains(
            "domain: \"payroll\",\n        clear_input_days: None,\n        \
             delete_days: Some(14),\n        delete_failed_days: Some(90),"
        ),
        "{rules}"
    );
    assert!(status.contains("/// A finished one is kept 14 days, a failed one 90 days."));

    // Nothing of it without a background operation.
    let plain = with_config(MANUAL);
    let out = tempdir();
    generate(&plain, out.path()).await;
    assert!(!out.path().join("src/operation_jobs.rs").exists());
    assert!(!out.path().join("src/api/payroll/operations.rs").exists());
    assert!(!read(&out.path().join("src/api/payroll/router.rs")).contains("/operations"));
    assert!(
        !out.path()
            .join("migrations/026000_operation_jobs.sql")
            .exists()
    );
    assert!(
        !out.path()
            .join("migrations/028000_operation_events.sql")
            .exists()
    );
}

/// Every gap of a background operation is named before a tree is written.
#[tokio::test]
async fn an_incomplete_background_operation_is_refused_by_name() {
    let bound = background_ddd();
    let on_failure = r#"on_failure = { transition = "Abandon", reason = "note" }"#;
    let submit = "[service_ops.\"PayRunService.submit\"]\n";
    let cases: Vec<(&str, String, &str)> = vec![
        (
            bound.as_str(),
            format!("{submit}run = \"background\"\n{on_failure}\n"),
            "without `implemented = \"manual\"`",
        ),
        (
            PAYROLL_DDD,
            format!("{submit}implemented = \"manual\"\nrun = \"background\"\n{on_failure}\n"),
            "it declares no `transition`",
        ),
        (
            bound.as_str(),
            format!("{submit}implemented = \"manual\"\nrun = \"background\"\n"),
            "it has no `on_failure`",
        ),
        (
            bound.as_str(),
            BACKGROUND.replace("Abandon", "Reverse"),
            "does not leave `Calculating`",
        ),
        (
            bound.as_str(),
            BACKGROUND.replace("Abandon", "Explode"),
            "declares no such trigger",
        ),
        (
            bound.as_str(),
            BACKGROUND.replace("reason = \"note\"", "reason = \"payRunId\""),
            "must be an optional `String`",
        ),
        (
            bound.as_str(),
            BACKGROUND.replace("reason = \"note\"", "reason = \"nope\""),
            "is not a field of",
        ),
        (
            bound.as_str(),
            format!("{submit}implemented = \"manual\"\n{on_failure}\n"),
            "`on_failure` without `run = \"background\"`",
        ),
    ];
    for (ddd, table, expected) in cases {
        let fixture = background_fixture(ddd, &format!("\n{table}"));
        let engine = ingest(&fixture).await;
        let config = codegraph_config::config::parse_domain_config(&fixture.config).unwrap();
        let issues = codegraph::validate::ValidationPass::run(&engine, &config).await;
        assert!(
            issues.iter().any(|issue| {
                matches!(issue.severity, codegraph::validate::Severity::Error)
                    && issue.message.contains(expected)
            }),
            "expected `{expected}`: {issues:?}"
        );
    }
}
