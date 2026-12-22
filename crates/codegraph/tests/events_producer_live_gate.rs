//! Live events-producer publishing gate (issue #820 slice b).
//!
//! Proves — over real HTTP against the generated app on a scratch Postgres
//! with a functional pgmq stand-in — that a service-op `emits` binding
//! publishes INSIDE the command's transaction:
//!
//! 1. a machine transition publishes the planned events: the envelope lands
//!    in `pgmq.q_events_payroll` with the typed payload (record fields,
//!    previous/next state, the op clock, correlation + organization ids),
//!    the producer identity (`entity_table`/`entity_id`), and the inbound
//!    `traceparent`;
//! 2. a FAILING second publish rolls the business write back: with the
//!    audit queue dropped the action answers 500, the row stays in its
//!    initial state, and the payroll queue gains no message; restoring the
//!    queue makes the same action publish BOTH events and persist the row.
//!
//! Own fixture (the review fixture is shared). Skips gracefully without
//! hurl or Postgres.
//!
//! ```text
//! cargo test -p codegraph --test events_producer_live_gate -- --ignored --nocapture
//! ```

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::axum_server;
use test_framework::pgmq::{apply_pgmq_band, scalar};
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;

const PAYROLL_MOX: &str = r#"
package nz.example.payroll

type Instant wraps String {
    format "date-time"
}

enum PayRunStatus {
    Draft as "Draft" = 0
    Posted as "Posted" = 1
}

class PayRunType {
    int total
    PayRunStatus payRunStatus
}
"#;

const PAYROLL_DDD: &str = r#"import "payroll.mox";

application Payroll {
    base nz.example.payroll

    module payroll {
        entity PayRunType scaffold repository PayRunRepository {
            findById;
            findAll;
            save;
            delete;
        }

        machine payRunStatus: PayRunStatus {
            initial Draft;
            Draft -> Posted via Approve;
            terminal Posted;
        }

        service PayRunService {
            inject PayRunRepository;
            approve => PayRunRepository.save emits PayRunPosted, PayRunAudited transition Approve;
        }
    }
}
"#;

const PAYROLL_EVT: &str = r#"import "payroll.mox"

event PayRunPosted version "1.0.0" {
    payRunId: String;
    total: int;
    payRunStatus: PayRunStatus;
    previousState: PayRunStatus;
    nextState: PayRunStatus;
    occurredOn: Instant;
    correlationId: String;
    organizationId: String;
}

event PayRunAudited version "1.0.0" {
    total: int;
}

channel payroll {
    publishes PayRunPosted;
}

channel audit {
    publishes PayRunAudited;
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
"#;

const CORRELATION_ID: &str = "11111111-1111-1111-1111-111111111111";
const TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/events-producer-gate")
}

fn gate_app_dir() -> PathBuf {
    gate_root().join("app")
}

fn gate_target_dir() -> PathBuf {
    gate_root().join("target")
}

fn logs_dir() -> PathBuf {
    gate_root().join("logs")
}

fn skip(msg: &str) {
    println!("skipping: {msg}");
}

/// The workspace default profile with path deps, gRPC stripped, and the
/// producer flag ON (the same recipe as the compile gate).
fn write_profiles(dir: &Path, statement_functions: bool) -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let type_contracts = workspace_root.join("crates/codegraph-type-contracts");
    let mut text = fs::read_to_string(workspace_root.join("profiles.toml")).unwrap();
    text = text.replace(
        "[profiles.default.meta]\n",
        &format!(
            "[profiles.default.meta]\n\
             domain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"\n",
            type_contracts.display()
        ),
    );
    text = text.replace(
        "[profiles.default.features]\n",
        &format!(
            "[profiles.default.features]\ndependency_strategy = \"path\"\n\
             db_statement_functions = {statement_functions}\n"
        ),
    );
    text = text.replace("events_producer = false", "events_producer = true");
    let body: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let path = dir.join("profiles.toml");
    fs::write(&path, body.join("\n")).unwrap();
    path
}

fn run_hurl(port: u16, api_key: &str, files: &[PathBuf]) -> Result<(), String> {
    let out = Command::new("hurl")
        .arg("--test")
        .arg("--error-format")
        .arg("long")
        .arg("--variable")
        .arg(format!("base_url=http://127.0.0.1:{port}"))
        .arg("--variable")
        .arg(format!("api_key={api_key}"))
        .args(files)
        .output()
        .map_err(|e| format!("failed to spawn hurl: {e}"))?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        let tail: String = combined
            .lines()
            .rev()
            .take(60)
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!("hurl failed ({})\n{tail}", out.status));
    }
    println!("hurl: {}", combined.lines().last().unwrap_or(""));
    Ok(())
}

const PROBE_PUBLISH: &str = r#"# Events-producer probe: create a Draft row and approve it.
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{api_key}}
{
  "total": 42,
  "pay_run_status": "Draft"
}

HTTP 201
[Captures]
row_id: jsonpath "$.data.id"

POST {{base_url}}/api/v1/payroll/pay-run/{{row_id}}/actions/approve
Authorization: Bearer {{api_key}}
X-Correlation-ID: 11111111-1111-1111-1111-111111111111
traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01

HTTP 200
"#;

const PROBE_ROLLBACK_FAIL: &str = r#"# With the audit queue dropped the second publish fails; the whole action
# rolls back (500).
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{api_key}}
{
  "total": 43,
  "pay_run_status": "Draft"
}

HTTP 201
[Captures]
row_id: jsonpath "$.data.id"

POST {{base_url}}/api/v1/payroll/pay-run/{{row_id}}/actions/approve
Authorization: Bearer {{api_key}}

HTTP 500
"#;

const PROBE_ROLLBACK_SUCCEED: &str = r#"# After the audit queue is recreated the same action publishes both events.
POST {{base_url}}/api/v1/payroll/pay-run/@ROW_ID@/actions/approve
Authorization: Bearer {{api_key}}

HTTP 200
"#;

#[tokio::test]
#[ignore = "live gate: needs Postgres, hurl, and a cargo build of the generated app"]
async fn producer_events_publish_in_the_command_transaction() {
    if let Err(reason) = gate_prerequisites() {
        skip(&reason);
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        skip("no usable postgres (DATABASE_URL + docker fallback failed)");
        return;
    };
    if !database_reachable(&base).await {
        skip("postgres not reachable");
        return;
    }
    // The expanded write, then the statement-function write (issue #1091):
    // the same legs must hold for both. They run in sequence over one app
    // directory, so the second build reuses the first one's cache.
    let mut failures = Vec::new();
    for statement_functions in [false, true] {
        println!("gate: db_statement_functions = {statement_functions}");
        if let Err(error) = run_variant(base.clone(), statement_functions).await {
            failures.push(format!(
                "db_statement_functions = {statement_functions}: {error}"
            ));
        }
    }
    // The app build is dead weight once the gate has run; on CI it is
    // reclaimed so the job's later gates keep their disk (#842). The logs
    // live in their own directory and survive.
    gate_reset::reclaim_build_cache_on_ci(&gate_target_dir());
    assert!(
        failures.is_empty(),
        "events-producer live gate failed: {}",
        failures.join("; ")
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "a linear scenario: each step needs the state the last one left"
)]
async fn run_variant(
    base: codegraph_ops::pg::PgTarget,
    statement_functions: bool,
) -> Result<(), String> {
    // 1. Generate the publishing fixture app.
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path();
    fs::write(root.join("payroll.mox"), PAYROLL_MOX).unwrap();
    fs::write(root.join("payroll.ddd"), PAYROLL_DDD).unwrap();
    fs::write(root.join("payroll.evt"), PAYROLL_EVT).unwrap();
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    let profiles = write_profiles(root, statement_functions);
    let output = gate_app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    fs::create_dir_all(&output).unwrap();
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &root.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &[root.join("payroll.mox")],
            ddd_files: &[root.join("payroll.ddd")],
            evt_files: &[root.join("payroll.evt")],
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
    .expect("generation over the publishing fixture must succeed");

    // 1a. The flag decides the write path (issue #1091): with the statement
    // functions the action writes through `update_with_events_returning`
    // (one call on the unit's transaction, no reload); without them the
    // expanded `update_with_events` + a queries re-read.
    let handlers = fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs"))
        .expect("the gate app emits the pay_run handler");
    assert_eq!(
        handlers.contains(".update_with_events_returning_in(&unit,"),
        statement_functions,
        "the publishing action's write path follows db_statement_functions"
    );
    // An event binds `previousState`: with statement functions the update
    // function returns the pre-write aggregate too, so the command issues no
    // separate pre-read.
    let command = fs::read_to_string(output.join("src/domain/payroll/pay_run/command.rs"))
        .expect("the gate app emits the pay_run command");
    let returning = command
        .split("pub async fn update_with_events_returning_in(")
        .nth(1)
        .map(|rest| rest.split("\n    pub async fn ").next().unwrap_or(rest));
    if statement_functions {
        let returning = returning.expect("the returning publishing update");
        assert!(
            returning.contains("update_aggregate_with_previous(")
                && !returning.contains("let publish_before = if !outgoing.is_empty()"),
            "the previous state rides the update function: {returning}"
        );
    } else {
        assert!(returning.is_none(), "no returning update without the flag");
    }

    // 1b. The catalogue's runtime-publication marks (issue #820 slice c): the
    // planner facts reach the generated document, naming the REAL queue each
    // event publishes on (`ProducerChannel.queue`, never a re-derived name).
    let catalogue = fs::read_to_string(output.join("docs/events.md"))
        .expect("the gate app emits docs/events.md");
    for mark in [
        "Runtime publication: published at runtime by PayRunService.approve \
         (arm: transition; queue: events_payroll)",
        "Runtime publication: published at runtime by PayRunService.approve \
         (arm: transition; queue: events_audit)",
    ] {
        assert!(
            catalogue.contains(mark),
            "catalogue missing the produced mark `{mark}`:\n{catalogue}"
        );
    }
    println!("gate: catalogue marks — both produced events name their queue");

    // 2. Scratch DB: prelude → pgmq → migrations → API key.
    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    apply_pgmq_band(&db, &scratch, &output)
        .await
        .expect("pgmq + the generated migration band");
    let api_key = db.provision_api_key().await.expect("api key");
    assert_eq!(
        scalar(
            &scratch,
            "SELECT has_schema_privilege('app_user','pgmq','USAGE')::text;",
        )
        .await
        .expect("pgmq usage probe"),
        "true",
        "the migration band must grant app_user USAGE on pgmq"
    );

    let result = async {
        // 3. Build + boot.
        let bin = axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &gate_target_dir(),
            &logs_dir(),
            "app",
        )?;
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                (
                    "SUPABASE_JWT_SECRET",
                    "ws820-producer-gate-secret-0123456789",
                ),
                ("APP_NAME", "events-producer-gate-app"),
            ],
            "events-producer-gate-app",
            &logs_dir(),
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);

        // 4. Publish leg.
        let probe = gate_root().join("probe_publish.hurl");
        fs::write(&probe, PROBE_PUBLISH).map_err(|e| format!("write probe: {e}"))?;
        run_hurl(server.port, &api_key, &[probe])?;

        let row_id = scalar(
            &scratch,
            "SELECT id FROM payroll.pay_run ORDER BY created_at LIMIT 1;",
        )
        .await?;
        let tenant = scalar(
            &scratch,
            "SELECT platform_organization_id FROM payroll.pay_run ORDER BY created_at LIMIT 1;",
        )
        .await?;
        // Producer envelopes carry `event`; the domain's CRUD trigger also
        // enqueues `event_type` envelopes on this queue (the channel named
        // like the domain shares its queue), which these legs do not count.
        let count = scalar(&scratch, "SELECT count(*) FROM pgmq.q_events_payroll WHERE message ? 'event';").await?;
        assert_eq!(count, "1", "exactly one PayRunPosted message");
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->>'event' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            "PayRunPosted"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'pay_run_id' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            row_id,
            "the surrogate id binds the entity id payload field"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'pay_run_status' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            "Posted"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'previous_state' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            "Draft"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'next_state' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            "Posted"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'total' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            "42"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'correlation_id' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            CORRELATION_ID
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'organization_id' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            tenant
        );
        assert!(
            scalar(
                &scratch,
                "SELECT message->'payload'->>'occurred_on' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?
            .starts_with("20"),
            "the op clock is an ISO timestamp"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->>'entity_table' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            "pay_run"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->>'entity_id' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            row_id
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->>'traceparent' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            TRACEPARENT
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT message->>'tenant_id' FROM pgmq.q_events_payroll WHERE message ? 'event';"
            )
            .await?,
            tenant
        );
        println!("gate: publish proof — typed envelope in pgmq.q_events_payroll");

        // 5. Rollback leg: take the audit queue away, the action's second
        //    publish fails, and the transaction (write + first publish)
        //    rolls back. pgmq 1.5.1 registers every queue table in the
        //    extension (`ALTER EXTENSION pgmq ADD TABLE`), so `DROP TABLE`
        //    is refused; renaming the queue's table makes `pgmq.send` fail
        //    with `relation ... does not exist` — the same 42P01 a missing
        //    queue produces (a 500, not the 403 a revoked privilege maps to
        //    through the SQLSTATE classifier).
        scalar(
            &scratch,
            "ALTER TABLE pgmq.q_events_audit RENAME TO q_events_audit_unavailable;",
        )
        .await?;
        let fail_probe = gate_root().join("probe_rollback_fail.hurl");
        fs::write(&fail_probe, PROBE_ROLLBACK_FAIL).map_err(|e| format!("write probe: {e}"))?;
        run_hurl(server.port, &api_key, &[fail_probe])?;
        assert_eq!(
            scalar(&scratch, "SELECT count(*) FROM pgmq.q_events_payroll WHERE message ? 'event';").await?,
            "1",
            "the failed second publish must roll the first message back"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT pay_run_status FROM payroll.pay_run ORDER BY created_at DESC LIMIT 1;"
            )
            .await?,
            "Draft",
            "the failed publish must roll the business write back"
        );
        println!("gate: rollback proof — no message, row still Draft");

        // 6. Restore the audit queue and replay the action: both events
        //    publish and the row persists.
        scalar(
            &scratch,
            "ALTER TABLE pgmq.q_events_audit_unavailable RENAME TO q_events_audit;",
        )
        .await?;
        assert_eq!(
            scalar(&scratch, "SELECT count(*) FROM pgmq.q_events_audit WHERE message ? 'event';").await?,
            "1",
            "the rolled-back approve left the audit queue untouched"
        );
        let rollback_row = scalar(
            &scratch,
            "SELECT id FROM payroll.pay_run ORDER BY created_at DESC LIMIT 1;",
        )
        .await?;
        let ok_probe = gate_root().join("probe_rollback_succeed.hurl");
        fs::write(
            &ok_probe,
            PROBE_ROLLBACK_SUCCEED.replace("@ROW_ID@", rollback_row.trim()),
        )
        .map_err(|e| format!("write probe: {e}"))?;
        run_hurl(server.port, &api_key, &[ok_probe])?;
        assert_eq!(
            scalar(&scratch, "SELECT count(*) FROM pgmq.q_events_payroll WHERE message ? 'event';").await?,
            "2"
        );
        assert_eq!(
            scalar(&scratch, "SELECT count(*) FROM pgmq.q_events_audit WHERE message ? 'event';").await?,
            "2",
            "the replay publishes the audit event too (one per approve)"
        );
        assert_eq!(
            scalar(
                &scratch,
                "SELECT pay_run_status FROM payroll.pay_run ORDER BY created_at DESC LIMIT 1;"
            )
            .await?,
            "Posted"
        );
        println!("gate: replay proof — both channels published, row Posted");
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result
}

fn gate_prerequisites() -> Result<(), String> {
    if !have_tool("hurl") {
        return Err(
            "hurl is not installed — the producer gate runs the emitted app over HTTP".into(),
        );
    }
    Ok(())
}
