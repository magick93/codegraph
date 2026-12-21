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
