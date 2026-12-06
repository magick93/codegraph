//! Live design-decision gate (issue #671, history inputs).
//!
//! Proves over real HTTP against the generated app on a scratch Postgres
//! that a `.ddd` op which `invokes` a `.dmn` decision service evaluates it
//! end to end, including an input the record does not carry:
//!
//! - `annotate => PayRunRepository.save invokes NoteForLines;`
//! - the service reads `line_count`, which is no field of `PayRunType`, so
//!   it binds to the hand-owned Rune function `LineCount(payRunId)`
//!   (`implementation = "manual"`), whose parameter binds to the record's
//!   `payRunId` field;
//! - the gate fills the write-once `functions/manual.rs` with a real query
//!   over `payroll.pay_run_line` (the history read), builds and boots the
//!   app, seeds a run with one line and a run with three lines, calls
//!   `annotate` on each, and asserts the decision's output landed on the
//!   row: `"single-line run"` vs `"multi-line run"` (psql proof).
//!
//! Self-contained: skips gracefully without Postgres or curl.
//!
//! ```text
//! DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
//!   cargo test -p codegraph --test ddd_decisions_live_gate -- --ignored --nocapture
//! ```

#[path = "service_ops_fixture.rs"]
mod fixture;

#[path = "gate_reset.rs"]
#[allow(dead_code)]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::axum_server;
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;

fn gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/ddd-decisions-gate")
}

fn skip(msg: &str) {
    println!("skipping: {msg}");
}

const PAYROLL_DMN: &str = r#"
decision_model PayrollRules {
    inputs {
        line_count: int;
    }
    decisions {
        decision note {
            output string;
            logic expression "if line_count > 1 then \"multi-line run\" else \"single-line run\""
        }
    }
    requirements {
        information {
            note requires line_count;
        }
    }
    services {
        service NoteForLines {
            inputs { line_count }
            outputs { note }
            encapsulates { note }
        }
    }
}
"#;

/// The history function: a signature only — its body is hand-owned.
const PAYROLL_ROSETTA: &str = r#"namespace gen.payroll

func LineCount: <"how many lines the pay run has, read from the database">
	inputs:
		payRunId string (1..1)
	output:
		count int (1..1)
"#;

const FUNCTIONS_TOML: &str = r#"
[functions."LineCount"]
implementation = "manual"
"#;

/// The hand implementation the gate writes over the write-once stub: a
/// real query over the line table, read through the request-scoped session
/// (codegraph#976) — `ctx.scoped()` installs the caller's organization, so
/// another tenant's lines are invisible. The query pins NO organization by
/// hand; row-level security does it.
const MANUAL_RS: &str = r#"//! Hand-owned implementations for the payroll domain (gate-authored).
use super::{FunctionContext, ManualImpls};
use sea_orm::{ConnectionTrait, DbBackend, Statement};

pub struct DefaultManualImpls;

#[async_trait::async_trait]
impl ManualImpls for DefaultManualImpls {
    async fn line_count(&self, ctx: &FunctionContext, pay_run_id: String) -> Result<i64, String> {
        let tx = ctx.scoped().await?;
        let row = tx
            .query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT count(*)::bigint AS n FROM payroll.pay_run_line l \
                 JOIN payroll.pay_run r ON l.pay_run_id = r.id \
                 WHERE r.pay_run_id = $1",
                [pay_run_id.into()],
            ))
            .await
            .map_err(|e| e.to_string())?
            .ok_or("no row")?;
        let n = row.try_get::<i64>("", "n").map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(n)
    }
}
"#;

/// The workspace profile with path deps, gRPC stripped and the functions
/// plane on (the invariants-gate recipe plus `functions` in the api list).
fn write_profiles(dir: &Path) -> PathBuf {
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
        "[profiles.default.features]\ndependency_strategy = \"path\"\n",
    );
    text = text.replace("rosetta_backend = false", "rosetta_backend = true");
    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let body = filtered.join("\n").replacen(
        "    \"errors\", \"router\", \"links\",",
        "    \"errors\", \"router\", \"links\", \"functions\",",
        1,
    );
    let path = dir.join("profiles.toml");
    fs::write(&path, body).unwrap();
    path
}

/// The generated surface, checked before any build spend.
fn assert_emitted_surface(output: &Path) -> Result<(), String> {
    let handler = fs::read_to_string(output.join("src/api/payroll/pay_run_handler.rs"))
        .map_err(|e| format!("handler: {e}"))?;
    for needle in [
        "crate::domain::payroll::functions::provide::manual_impls()",
        "provider.line_count(&ctx, arg_0).await",
        "FunctionContext::from_request(&state, &api_key_info)",
        "crate::domain::payroll::decisions::apply(",
        "&[(\"line_count\", \"line_count\")]",
    ] {
        if !handler.contains(needle) {
            return Err(format!("the annotate arm lacks `{needle}`:\n{handler}"));
        }
    }
    let module = output.join("src/domain/payroll/functions/mod.rs");
    let module = fs::read_to_string(&module).map_err(|e| format!("functions/mod.rs: {e}"))?;
    if !module.contains(
        "async fn line_count(&self, ctx: &FunctionContext, pay_run_id: String) -> Result<i64, String>",
    ) {
        return Err(format!("the ManualImpls trait signature moved:\n{module}"));
    }
    Ok(())
}

/// A no-op pgmq stand-in for plain Postgres targets (the
/// `authz_contract` precedent): staged over the generated pgmq setup
/// migration when the cluster lacks the extension.
const PGMQ_SHIM: &str = "\
-- Test shim: pgmq stand-in (no extension available).
CREATE SCHEMA IF NOT EXISTS pgmq;
CREATE OR REPLACE FUNCTION pgmq.create(p_name text) RETURNS void
AS $shim$ BEGIN END $shim$ LANGUAGE plpgsql;
CREATE OR REPLACE FUNCTION pgmq.send(p_queue text, p_msg jsonb) RETURNS bigint
AS $shim$ SELECT 1 $shim$ LANGUAGE sql;
";

async fn resolve_migrations_dir(
    target: &codegraph_ops::pg::PgTarget,
    app_dir: &Path,
) -> (PathBuf, Option<tempfile::TempDir>) {
    let migrations = app_dir.join("migrations");
    let has_pgmq = codegraph_ops::db::psql_query(
        target,
        "SELECT count(*) FROM pg_available_extensions WHERE name = 'pgmq';",
    )
    .await
    .map(|v| v == "1")
    .unwrap_or(false);
    if has_pgmq {
        return (migrations, None);
    }
    let staged = tempfile::tempdir().expect("stage migrations tempdir");
    let dst = staged.path().join("migrations");
    fs::create_dir_all(&dst).expect("create staged migrations dir");
    for entry in fs::read_dir(&migrations).expect("read generated migrations") {
        let entry = entry.expect("read migration entry");
        let name = entry.file_name();
        let dst_path = dst.join(&name);
        if name.to_string_lossy().contains("pgmq_setup") {
            fs::write(&dst_path, PGMQ_SHIM).expect("write pgmq shim");
        } else {
            fs::copy(entry.path(), &dst_path).expect("copy migration file");
        }
    }
    (dst, Some(staged))
}

fn curl(method: &str, url: &str, api_key: &str, body: Option<&str>) -> Result<String, String> {
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "-X", method, url])
        .args(["-H", "content-type: application/json"])
        .args(["-H", &format!("authorization: Bearer {api_key}")])
        .args(["-w", "\n%{http_code}"]);
    if let Some(body) = body {
        cmd.args(["-d", body]);
    }
    let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live gate: needs Postgres, curl, and a cargo build of the generated app"]
async fn invoked_decision_reads_history_through_a_manual_function() {
    if !have_tool("curl") {
        skip("curl is not installed");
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

    // 1. The fixture: the payroll design with an `annotate` op invoking a
    //    `.dmn` service whose input a manual Rune function supplies.
    let ddd = fixture::PAYROLL_DDD
        .replacen(
            "import \"pay_run.mox\";\n",
            "import \"pay_run.mox\";\nimport \"payroll.dmn\";\n",
            1,
        )
        .replacen(
            "            archive => PayRunRepository.save;\n",
            "            archive => PayRunRepository.save;\n            annotate => PayRunRepository.save invokes NoteForLines;\n",
            1,
        );
    assert!(
        ddd.contains("invokes NoteForLines"),
        "the fixture op anchor moved"
    );
    let fx = fixture::write_fixture_in("ddd_decisions_live_gate", &ddd);
    let root = fx.config.parent().unwrap().to_path_buf();
    fs::write(root.join("payroll.dmn"), PAYROLL_DMN).unwrap();
    let rosetta = root.join("payroll.rosetta");
    fs::write(&rosetta, PAYROLL_ROSETTA).unwrap();
    let config_text = fs::read_to_string(&fx.config).unwrap();
    fs::write(&fx.config, format!("{config_text}{FUNCTIONS_TOML}")).unwrap();
    let profiles_path = write_profiles(&root);

    let output = gate_root().join("app");
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    codegraph::driver::run(codegraph::driver::RunArgs {
        schemas: None,
        classifier: None,
        config_path: &fx.config,
        output: &output,
        extension_points_path: None,
        integration_manifests: &[],
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(profiles_path),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: std::slice::from_ref(&fx.mox),
        rosetta_files: std::slice::from_ref(&rosetta),
        ddd_files: std::slice::from_ref(&fx.ddd),
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
    })
    .await
    .expect("generation over the decisions fixture must succeed");
    assert_emitted_surface(&output).expect("the emitted surface");
    // The hand implementation over the write-once stub.
    fs::write(
        output.join("src/domain/payroll/functions/manual.rs"),
        MANUAL_RS,
    )
    .unwrap();

    // 2. Scratch DB.
    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    let (migrations_dir, _staged) = resolve_migrations_dir(&scratch, &output).await;
    db.apply_migrations(&migrations_dir)
        .await
        .expect("migrations");
    let api_key = db.provision_api_key().await.expect("api key");

    let result = async {
        // 3. Seed: run A with one line, run B with three.
        // Rows belong to the API key's organization (RLS tenancy).
        let org = "00000000-0000-0000-0000-000000000001";
        // Another tenant's run with the SAME business id and two lines
        // (codegraph#976): an unscoped read would count 3 lines for
        // `run-a` and the decision would answer "multi-line run".
        let other = "00000000-0000-0000-0000-000000000002";
        let seed = format!(
            "INSERT INTO payroll.pay_run (id, platform_organization_id, pay_run_id, pay_run_status, total) VALUES \
               ('00000000-0000-0000-0000-00000000000a', '{org}', 'run-a', 'Draft', 1), \
               ('00000000-0000-0000-0000-00000000000b', '{org}', 'run-b', 'Draft', 1); \
             INSERT INTO payroll.pay_run_line (platform_organization_id, line_id, pay_run_id) VALUES \
               ('{org}', 'a1', '00000000-0000-0000-0000-00000000000a'), \
               ('{org}', 'b1', '00000000-0000-0000-0000-00000000000b'), \
               ('{org}', 'b2', '00000000-0000-0000-0000-00000000000b'), \
               ('{org}', 'b3', '00000000-0000-0000-0000-00000000000b'); \
             INSERT INTO payroll.pay_run (id, platform_organization_id, pay_run_id, pay_run_status, total) VALUES \
               ('00000000-0000-0000-0000-0000000000c1', '{other}', 'run-a', 'Draft', 1); \
             INSERT INTO payroll.pay_run_line (platform_organization_id, line_id, pay_run_id) VALUES \
               ('{other}', 'c1', '00000000-0000-0000-0000-0000000000c1'), \
               ('{other}', 'c2', '00000000-0000-0000-0000-0000000000c1');"
        );
        codegraph_ops::db::psql_exec(&scratch, &seed)
            .await
            .map_err(|e| format!("seed failed: {e}"))?;

        // 4. Build + boot the generated app.
        let bin = axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &gate_root().join("target"),
            &gate_root().join("logs"),
            "app",
        )?;
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("SUPABASE_JWT_SECRET", "ws671-decisions-gate-secret-0123456789"),
                ("APP_NAME", "ddd-decisions-gate-app"),
            ],
            "ddd-decisions-gate-app",
            &gate_root().join("logs"),
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);

        // 5. Call `annotate` on both runs.
        // The op is nested under the entity's `/pay-run` routes.
        let router =
            fs::read_to_string(output.join("src/api/payroll/router.rs")).unwrap_or_default();
        let route = router
            .lines()
            .find(|line| line.contains("actions/annotate"))
            .and_then(|line| line.split('"').nth(1))
            .map(|op| format!("/pay-run{op}"))
            .ok_or_else(|| format!("no annotate route in the payroll router:\n{router}"))?;
        for id in [
            "00000000-0000-0000-0000-00000000000a",
            "00000000-0000-0000-0000-00000000000b",
        ] {
            let path = route.replace("{pay_run_id}", id);
            let url = format!("http://127.0.0.1:{}/api/v1/payroll{}", server.port, path);
            let answer = curl("POST", &url, &api_key, Some("{}"))?;
            println!("gate: POST {path} -> {answer}");
            if !answer.trim_end().ends_with("200") {
                return Err(format!("annotate {id} failed: {answer}"));
            }
        }

        // 6. psql proof: the decision's output landed on each row.
        let notes = codegraph_ops::db::psql_query(
            &scratch,
            &format!(
                "SELECT string_agg(pay_run_id || '=' || coalesce(note, '<null>'), ',' ORDER BY pay_run_id) \
                 FROM payroll.pay_run WHERE platform_organization_id = '{org}';"
            ),
        )
        .await
        .map_err(|e| format!("note proof failed: {e}"))?;
        assert_eq!(
            notes.trim(),
            "run-a=single-line run,run-b=multi-line run",
            "the decision must read the line count through the manual function, \
             scoped to the caller's organization (codegraph#976)"
        );
        println!("gate: decision proof — {}", notes.trim());
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}
