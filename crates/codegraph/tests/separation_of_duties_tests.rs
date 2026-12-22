//! Separation of duties per record (issue #968):
//! `[rbac.separation_of_duties]`.
//!
//! One role holds both sides of the pair; the same PERSON may not perform
//! both on one record, unless their organization switched the rule off.
//!
//! - Node-free pins (PR CI): the gate's place in each handler shape, the
//!   settings routes and migration on both topologies, the contract legs per
//!   API-key mode, the named refusals, and the no-rule twin.
//! - `separation_of_duties_serves_over_http` (ignored, live): the generated
//!   app over Postgres, driven by its own emitted contracts (API keys) and by
//!   two signed-in users.

#[path = "gate_reset.rs"]
mod gate_reset;
#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};

const PAIR: &str = r#"pay_run_approval = { pair = ["PreparePayRun", "ApprovePayRun"], default = "enforced", tenant_configurable = true }"#;

fn fixture(file: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/separation_of_duties")
        .join(file)
}

struct Run<'a> {
    profile: &'a str,
    /// Lines added to the profile's `[features]`.
    features: &'a str,
    /// Rewrites `domains.toml`.
    config: &'a dyn Fn(String) -> String,
    /// Rewrites `payroll.ddd`.
    ddd: &'a dyn Fn(String) -> String,
}

impl Default for Run<'_> {
    fn default() -> Self {
        Self {
            profile: "default",
            features: "",
            config: &|text| text,
            ddd: &|text| text,
        }
    }
}

/// Generate the fixture into `output`; `root` holds its sources.
async fn generate(run: &Run<'_>, root: &Path, output: &Path) -> Result<(), String> {
    for file in ["payroll.mox", "policy.actor"] {
        fs::copy(fixture(file), root.join(file)).unwrap();
    }
    let ddd = root.join("payroll.ddd");
    fs::write(
        &ddd,
        (run.ddd)(fs::read_to_string(fixture("payroll.ddd")).unwrap()),
    )
    .unwrap();
    let config = root.join("domains.toml");
    fs::write(
        &config,
        (run.config)(fs::read_to_string(fixture("domains.toml")).unwrap()),
    )
    .unwrap();

    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workspace = workspace.canonicalize().unwrap();
    let mut profiles = fs::read_to_string(workspace.join("profiles.toml")).unwrap();
    let features = format!("[profiles.{}.features]\n", run.profile);
    assert!(profiles.contains(&features));
    profiles = profiles.replacen(
        &features,
        &format!(
            "{features}dependency_strategy = \"path\"\n{}\n",
            run.features
        ),
        1,
    );
    if run.profile == "default" {
        profiles = profiles.replacen(
            "[profiles.default.meta]\n",
            &format!(
                "[profiles.default.meta]\ndomain_types_base = \"crates/domain-types\"\n\
                 type_contracts_base = \"{}\"\n",
                workspace.join("crates/codegraph-type-contracts").display()
            ),
            1,
        );
    } else {
        let base = "domain_types_base = \"crates/hr-domain-types\"";
        assert!(profiles.contains(base));
        profiles = profiles.replacen(
            base,
            &format!(
                "domain_types_base = {:?}",
                root.join("domain-types").to_string_lossy()
            ),
            1,
        );
    }
    let profiles: Vec<&str> = profiles
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let profiles_path = root.join("profiles.toml");
    fs::write(&profiles_path, profiles.join("\n")).unwrap();

    let (mox, actor) = (root.join("payroll.mox"), root.join("policy.actor"));
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ddd_files: std::slice::from_ref(&ddd),
            actor_files: std::slice::from_ref(&actor),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: run.profile,
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .map(|_| ())
    .map_err(|e| e.to_string())
}

async fn generated(run: Run<'_>) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("app");
    generate(&run, root.path(), &output)
        .await
        .expect("generation succeeds");
    (root, output)
}

fn read(output: &Path, rel: &str) -> String {
    fs::read_to_string(output.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

fn handler_fn<'a>(handler: &'a str, name: &str) -> &'a str {
    let start = handler
        .find(&format!("pub async fn {name}("))
        .unwrap_or_else(|| panic!("no `{name}`"));
    let rest = &handler[start..];
    &rest[..rest.find("\n}\n").expect("fn end")]
}

fn before(text: &str, first: &str, second: &str) {
    let a = text
        .find(first)
        .unwrap_or_else(|| panic!("no `{first}` in\n{text}"));
    let b = text
        .find(second)
        .unwrap_or_else(|| panic!("no `{second}` in\n{text}"));
    assert!(a < b, "`{first}` must come before `{second}` in\n{text}");
}

const GATE: &str = "platform.separation_of_duties_gate(";

#[tokio::test]
async fn the_gate_runs_on_the_request_unit_before_every_write() {
    let (_root, output) = generated(Run::default()).await;
    let handler = read(&output, "src/api/payroll/pay_run_handler.rs");

    // One role holds both capabilities and is admitted: the pair is no
    // longer a role-level refusal.
    assert!(!handler.contains("separation of duties: role"), "{handler}");

    let approve = handler_fn(&handler, "service_op_approve_exec");
    before(approve, "service_op_approve_authorize(", GATE);
    before(approve, GATE, "_commands.update");
    before(approve, GATE, "unit.commit().await");
    assert!(
        approve.contains("gate('payroll.pay_run', $1,")
            && approve.contains(r#"\"duty\":\"ApprovePayRun\",\"partner\":\"PreparePayRun\""#)
            && approve.contains("AppError::forbidden(reason)"),
        "{approve}"
    );
    assert!(
        approve.contains(r#"let duty_enforced: bool = api_key_info.role != "api_key";"#),
        "bypassed keys are recorded, not refused:\n{approve}"
    );

    // A create records the duty on the row it made.
    let open = handler_fn(&handler, "service_op_open_exec");
    before(open, "_commands.create", GATE);
    assert!(open.contains("let duty_record: uuid::Uuid = response.id;"));

    // A read performs no duty.
    assert!(!handler_fn(&handler, "service_op_review_exec").contains(GATE));

    // A child operation's duty is about its aggregate root.
    let lines = read(&output, "src/api/payroll/pay_run_line_handler.rs");
    let add = handler_fn(&lines, "service_op_add_line_exec");
    before(add, GATE, "_commands.create");
    assert!(
        add.contains("gate('payroll.pay_run', $1,")
            && add.contains("let duty_record: uuid::Uuid = parent_id;"),
        "{add}"
    );
}

#[tokio::test]
async fn the_settings_routes_ship_with_the_rule() {
    let (_root, output) = generated(Run::default()).await;
    let routes = read(&output, "src/api/auth_routes.rs");
    for needle in [
        "\"/separation-of-duties\",",
        "\"/separation-of-duties/{rule}\",",
        "name: \"pay_run_approval\"",
        "pair: [\"PreparePayRun\", \"ApprovePayRun\"]",
        "authorize_duty_rules(&info, \"update\")?;",
    ] {
        assert!(routes.contains(needle), "lacks {needle}:\n{routes}");
    }
    let openapi = read(&output, "src/api/openapi/all.rs");
    assert!(openapi.contains("crate::api::auth_routes::set_separation_rule,"));
    assert!(openapi.contains("crate::api::auth_routes::SeparationRuleView,"));
    let migration = read(&output, "migrations/027000_separation_of_duties.sql");
    assert!(migration.contains("FUNCTION platform.separation_of_duties_gate("));
    assert!(output.join("hurl/07_separation_of_duties.hurl").exists());

    // The run's keys skip the refusal, so the actions contract is as before.
    let actions = read(&output, "hurl/20_payroll_pay_run_actions.hurl");
    assert!(!actions.contains("separation"), "{actions}");
}

#[tokio::test]
async fn agent_keys_get_the_three_contract_legs() {
    let (_root, output) = generated(Run {
        features: "api_key_mode = \"agent\"",
        ..Run::default()
    })
    .await;
    let handler = read(&output, "src/api/payroll/pay_run_handler.rs");
    assert!(
        handler_fn(&handler, "service_op_approve_exec").contains("let duty_enforced: bool = true;")
    );
    let actions = read(&output, "hurl/20_payroll_pay_run_actions.hurl");
    before(&actions, "duty_key_1: jsonpath", "/actions/prepare");
    // Same caller: refused. Another caller: accepted.
    before(&actions, "/actions/prepare", "HTTP 403");
    before(&actions, "HTTP 403", "Authorization: Bearer {{duty_key_1}}");
    // The organization opts out: one caller does both on a fresh record.
    let opted_out = &actions[actions
        .find("{\"enforced\": false}")
        .expect("the opt-out leg")..];
    before(
        opted_out,
        "{{opted_out_record_id}}/actions/prepare",
        "{{opted_out_record_id}}/actions/approve",
    );
    before(
        opted_out,
        "{{opted_out_record_id}}/actions/approve",
        "{\"enforced\": true}",
    );
    assert!(!opted_out.contains("Bearer {{duty_key_1}}"), "{opted_out}");
    assert!(
        opted_out.contains("DELETE {{base_url}}/api/v1/api-keys/{{duty_key_1_id}}"),
        "the minted key is revoked"
    );
}

#[tokio::test]
async fn the_workers_gateway_serves_the_settings() {
    let (_root, output) = generated(Run {
        profile: "workers-cornucopia",
        ..Run::default()
    })
    .await;
    let routes = read(&output, "workers/gateway/src/auth_routes.rs");
    assert!(
        routes.contains("\"/api/v1/separation-of-duties/{rule}\",")
            && routes.contains("(&body.enforced, Type::BOOL)"),
        "{routes}"
    );
    assert!(
        read(&output, "workers/gateway/src/openapi.rs")
            .contains("crate::auth_routes::list_separation_rules,")
    );
    assert!(
        output
            .join("migrations/027000_separation_of_duties.sql")
            .exists()
    );
    let handler = read(
        &output,
        "workers/payroll/src/api/payroll/pay_run_handler.rs",
    );
    let approve = handler_fn(&handler, "service_op_approve_exec");
    before(approve, "TypedClient::query_typed_one(", GATE);
    before(approve, GATE, "_commands.update");
}

#[tokio::test]
async fn without_a_rule_nothing_is_emitted() {
    let (_root, output) = generated(Run {
        config: &|text| text.replace(PAIR, ""),
        ..Run::default()
    })
    .await;
    assert!(
        !output
            .join("migrations/027000_separation_of_duties.sql")
            .exists()
    );
    assert!(!output.join("hurl/07_separation_of_duties.hurl").exists());
    for file in [
        "src/api/payroll/pay_run_handler.rs",
        "src/api/auth_routes.rs",
        "src/api/openapi/all.rs",
    ] {
        let text = read(&output, file);
        assert!(
            !text.contains("separation_of_duties") && !text.contains("separation-of-duties\""),
            "{file}:\n{text}"
        );
    }
}

/// Generation fails and writes no tree; answers the error.
async fn refused(run: &Run<'_>) -> String {
    let root = tempfile::tempdir().unwrap();
    let output = root.path().join("app");
    let error = generate(run, root.path(), &output)
        .await
        .expect_err("generation must be refused");
    assert!(!output.join("src").exists(), "no tree may be written");
    error
}

/// A validation refusal: the run fails, and the check names `needle`.
async fn refused_naming(run: Run<'_>, needle: &str) {
    let error = refused(&run).await;
    assert!(error.contains("validation errors found"), "{error}");
    let root = tempfile::tempdir().unwrap();
    let ddd = root.path().join("payroll.ddd");
    let mox = root.path().join("payroll.mox");
    fs::copy(fixture("payroll.mox"), &mox).unwrap();
    let source = fs::read_to_string(fixture("payroll.ddd")).unwrap();
    fs::write(&ddd, (run.ddd)(source)).unwrap();
    let toml = (run.config)(fs::read_to_string(fixture("domains.toml")).unwrap());
    let config = codegraph_config::config::parse_domain_config_str(&toml).unwrap();
    let engine = codegraph_grafeo::GrafeoEngine::in_memory().unwrap();
    codegraph::ingest::mox_ingest::ingest_mox_files(
        &engine,
        &engine,
        std::slice::from_ref(&mox),
        &config,
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
    codegraph::ingest::ddd_ingest::ingest_ddd_files(
        &engine,
        &engine,
        std::slice::from_ref(&ddd),
        &config,
    )
    .await
    .unwrap();
    let refusals =
        codegraph_generate::ddd::service_ops::separation_refusals(&engine, &config, false)
            .await
            .unwrap();
    assert!(
        refusals.len() == 1 && refusals[0].contains(needle),
        "wanted one refusal naming {needle:?}: {refusals:?}"
    );
}

#[tokio::test]
async fn a_rule_that_could_never_apply_is_refused() {
    refused_naming(
        Run {
            config: &|text| text.replace("\"ApprovePayRun\"]", "\"PostPayRun\"]"),
            ..Run::default()
        },
        "no writing service operation with a route carries `PostPayRun`",
    )
    .await;
    // Only the read is left on the approving side.
    refused_naming(
        Run {
            ddd: &|text| {
                text.lines()
                    .filter(|line| !line.trim_start().starts_with("approve =>"))
                    .collect::<Vec<_>>()
                    .join("\n")
            },
            ..Run::default()
        },
        "no writing service operation with a route carries `ApprovePayRun`",
    )
    .await;
    refused_naming(
        Run {
            ddd: &|text| {
                text.replace(
                    "capability PreparePayRun transition",
                    "capability PreparePayRun, ApprovePayRun transition",
                )
            },
            ..Run::default()
        },
        "carries both",
    )
    .await;
}

#[tokio::test]
async fn an_opt_out_without_its_route_is_refused() {
    let error = refused(&Run {
        features: "auth_api_routes = false",
        ..Run::default()
    })
    .await;
    assert!(
        error.contains("tenant_configurable = true needs"),
        "{error}"
    );
}

// ── The live gate ──────────────────────────────────────────────────────

const JWT_SECRET: &str = "ws968-separation-gate-jwt-secret-0123456789ab";
const ALICE: &str = "00000000-0000-0000-0000-0000000a11ce";
const BOB: &str = "00000000-0000-0000-0000-000000000b0b";

/// Two signed-in users whose roles both hold both capabilities.
const PERSONA_PROBE: &str = r#"
# Alice opens a pay run (opening it is preparing it) and may not approve it.
POST {{base_url}}/api/v1/payroll/pay-run/actions/open
Authorization: Bearer {{alice}}
{"pay_run_number": "ws968-1", "total": 10}
HTTP 201
[Captures]
first: jsonpath "$.data.id"

POST {{base_url}}/api/v1/payroll/pay-run/{{first}}/actions/prepare
Authorization: Bearer {{alice}}
{}
HTTP 200

POST {{base_url}}/api/v1/payroll/pay-run/{{first}}/actions/approve
Authorization: Bearer {{alice}}
{}
HTTP 403
[Asserts]
jsonpath "$.error.message" contains "pay_run_approval"
jsonpath "$.error.message" contains "someone else must perform `ApprovePayRun`"

# The refusal left the record as it was, and Bob approves it.
GET {{base_url}}/api/v1/payroll/pay-run/{{first}}
Authorization: Bearer {{alice}}
HTTP 200
[Asserts]
jsonpath "$.data.pay_run_status" == "Prepared"

POST {{base_url}}/api/v1/payroll/pay-run/{{first}}/actions/approve
Authorization: Bearer {{bob}}
{}
HTTP 200

# A child operation counts on its aggregate root: Alice adds a line to a run
# Bob prepared, so she may not approve that run.
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{bob}}
{"pay_run_number": "ws968-2", "pay_run_status": "Draft", "total": 10}
HTTP 201
[Captures]
second: jsonpath "$.data.id"

POST {{base_url}}/api/v1/payroll/pay-run/{{second}}/{{line_segment}}/actions/add_line
Authorization: Bearer {{alice}}
{"line_number": "1", "amount": 5}
HTTP 200

POST {{base_url}}/api/v1/payroll/pay-run/{{second}}/actions/prepare
Authorization: Bearer {{bob}}
{}
HTTP 200

POST {{base_url}}/api/v1/payroll/pay-run/{{second}}/actions/approve
Authorization: Bearer {{alice}}
{}
HTTP 403

# A failed step records nothing: Bob's approval of a Draft run is a 409, so
# he may still prepare it.
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{bob}}
{"pay_run_number": "ws968-3", "pay_run_status": "Draft", "total": 10}
HTTP 201
[Captures]
third: jsonpath "$.data.id"

POST {{base_url}}/api/v1/payroll/pay-run/{{third}}/actions/approve
Authorization: Bearer {{bob}}
{}
HTTP 409

POST {{base_url}}/api/v1/payroll/pay-run/{{third}}/actions/prepare
Authorization: Bearer {{bob}}
{}
HTTP 200

# Only an administrator switches the rule; then one person may do both.
PUT {{base_url}}/api/v1/separation-of-duties/pay_run_approval
Authorization: Bearer {{bob}}
{"enforced": false}
HTTP 403

PUT {{base_url}}/api/v1/separation-of-duties/pay_run_approval
Authorization: Bearer {{alice}}
{"enforced": false}
HTTP 200
[Asserts]
jsonpath "$.data.enforced" == false
jsonpath "$.data.updated_by" == "user:{{alice_user}}"

POST {{base_url}}/api/v1/payroll/pay-run/{{third}}/actions/approve
Authorization: Bearer {{bob}}
{}
HTTP 200

# Switched back on, it binds what was done meanwhile.
PUT {{base_url}}/api/v1/separation-of-duties/pay_run_approval
Authorization: Bearer {{alice}}
{"enforced": true}
HTTP 200

POST {{base_url}}/api/v1/payroll/pay-run/{{second}}/actions/approve
Authorization: Bearer {{alice}}
{}
HTTP 403
"#;

fn hurl(port: u16, variables: &[(&str, &str)], files: &[PathBuf]) -> Result<(), String> {
    let mut command = std::process::Command::new("hurl");
    command
        .args(["--test", "--jobs", "1"])
        .args(["--variable", &format!("base_url=http://127.0.0.1:{port}")]);
    for (name, value) in variables {
        command.args(["--variable", &format!("{name}={value}")]);
    }
    let out = command
        .args(files)
        .output()
        .map_err(|e| format!("spawn hurl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    Err(format!(
        "hurl failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    ))
}

/// The ledger is shared state, so two sides at the same moment must not both
/// pass: `rounds` fresh pay runs each get Alice's line and Alice's approval
/// at once, and never both succeed.
fn race(port: u16, alice: &str, runs: &[String], line_segment: &str) -> Result<(), String> {
    let post = |url: String, body: &str| {
        std::process::Command::new("curl")
            .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-X", "POST"])
            .args(["-H", &format!("Authorization: Bearer {alice}")])
            .args(["-H", "Content-Type: application/json", "-d", body, &url])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| format!("spawn curl: {e}"))
    };
    for run in runs {
        let base = format!("http://127.0.0.1:{port}/api/v1/payroll/pay-run/{run}");
        let add = post(
            format!("{base}/{line_segment}/actions/add_line"),
            r#"{"line_number": "race", "amount": 1}"#,
        )?;
        let approve = post(format!("{base}/actions/approve"), "{}")?;
        let mut codes = Vec::new();
        for child in [add, approve] {
            let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
            codes.push(String::from_utf8_lossy(&out.stdout).to_string());
        }
        codes.sort();
        if codes != ["200", "403"] {
            return Err(format!("simultaneous duties answered {codes:?}"));
        }
    }
    Ok(())
}

#[tokio::test]
#[ignore = "live gate: needs Postgres, hurl, and a cargo build of the generated app"]
async fn separation_of_duties_serves_over_http() {
    // The second leg begins its transaction lazily and writes through
    // statement functions: the gate must still share the write's transaction.
    for (leg, features) in [
        ("expanded", "api_key_mode = \"agent\""),
        (
            "functions",
            "api_key_mode = \"agent\"\ndb_statement_functions = true",
        ),
    ] {
        println!("── leg `{leg}` ──");
        live_leg(leg, features).await;
    }
}

async fn live_leg(leg: &str, features: &str) {
    use test_framework::personas::{Persona, install_personas, mint_jwt};
    use test_framework::pgmq::{apply_pgmq_band, scalar};
    use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};

    let have_hurl = std::process::Command::new("hurl")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    assert!(
        have_hurl || std::env::var_os("CI").is_none(),
        "CI must install hurl for this gate"
    );
    if !have_hurl {
        eprintln!("SKIPPING separation_of_duties_serves_over_http: no hurl");
        return;
    }
    let base = resolve_base_target().await.expect("a Postgres target");
    assert!(database_reachable(&base).await, "Postgres is not reachable");

    let gate = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/separation-of-duties-gate");
    let output = gate.join(leg);
    fs::create_dir_all(&output).unwrap();
    let output = output.canonicalize().unwrap();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    let sources = tempfile::tempdir().unwrap();
    generate(
        &Run {
            features,
            ..Run::default()
        },
        sources.path(),
        &output,
    )
    .await
    .expect("generation succeeds");

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let target = codegraph_ops::pg::PgTarget::from_url(&db_url).unwrap();
    apply_pgmq_band(&db, &target, &output)
        .await
        .expect("migrations");
    install_personas(
        &db,
        &target,
        &output.join("migrations"),
        "Separation Gate",
        &[
            Persona {
                user: ALICE,
                email: "alice@separation.test",
                role: "owner",
            },
            Persona {
                user: BOB,
                email: "bob@separation.test",
                role: "member",
            },
        ],
    )
    .await
    .expect("personas");
    let api_key = db.provision_api_key().await.expect("api key");
    let (alice, bob) = (mint_jwt(JWT_SECRET, ALICE), mint_jwt(JWT_SECRET, BOB));

    let build = gate.join("target");
    let logs = gate.join("logs");
    let result = async {
        let bin = test_framework::axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &build,
            &logs,
            "app",
        )?;
        let server = test_framework::axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("SUPABASE_JWT_SECRET", JWT_SECRET),
                ("APP_NAME", "separation-gate-app"),
            ],
            "separation-gate-app",
            &logs,
        )
        .await?;

        // The generated contracts, with API keys.
        hurl(
            server.port,
            &[("api_key", &api_key)],
            &[
                output.join("hurl/07_separation_of_duties.hurl"),
                output.join("hurl/20_payroll_pay_run_actions.hurl"),
                output.join("hurl/20_payroll_pay_run_line_actions.hurl"),
            ],
        )?;

        // Two signed-in users.
        let line_segment = scalar_line_segment(&output);
        let probe = gate.join("personas.hurl");
        fs::write(&probe, PERSONA_PROBE).map_err(|e| e.to_string())?;
        hurl(
            server.port,
            &[
                ("alice", &alice),
                ("bob", &bob),
                ("alice_user", ALICE),
                ("line_segment", &line_segment),
            ],
            &[probe],
        )?;
        let changes = scalar(
            &target,
            &format!(
                "SELECT string_agg(enforced_before || '>' || enforced_after || ' ' || changed_by_role, ', ' ORDER BY changed_at) \
                 FROM platform.separation_of_duties_setting_change WHERE changed_by = 'user:{ALICE}';"
            ),
        )
        .await?;
        if changes != "true>false owner, false>true owner" {
            return Err(format!("the change log reads {changes:?}"));
        }

        // Another organization's choice binds only itself.
        let runs = scalar(
            &target,
            "INSERT INTO platform.separation_of_duties_setting (organization_id, rule, enforced, updated_by) \
             VALUES (gen_random_uuid(), 'pay_run_approval', false, 'user:other'); \
             SELECT set_config('app.organization_id', '00000000-0000-0000-0000-000000000001', false); \
             WITH runs AS (INSERT INTO payroll.pay_run (pay_run_number, pay_run_status, total, platform_organization_id) \
             SELECT 'race-' || n, 'Prepared', 1, '00000000-0000-0000-0000-000000000001' FROM generate_series(1, 8) n \
             RETURNING id) SELECT 'runs:' || string_agg(id::text, ',') FROM runs;",
        )
        .await?;
        let runs: Vec<String> = runs
            .split("runs:")
            .nth(1)
            .ok_or_else(|| format!("no race rows: {runs}"))?
            .trim()
            .split(',')
            .map(str::to_string)
            .collect();
        race(server.port, &alice, &runs, &line_segment)
    }
    .await;

    gate_reset::reclaim_build_cache_on_ci(&build);
    db.cleanup().await;
    result.unwrap();
}

/// The line collection's path segment, as the emitted contract spells it.
fn scalar_line_segment(output: &Path) -> String {
    let contract = read(output, "hurl/20_payroll_pay_run_line_actions.hurl");
    let end = contract
        .find("/actions/add_line")
        .expect("the add_line leg");
    contract[..end]
        .rsplit('/')
        .next()
        .expect("a segment")
        .to_string()
}
