//! The `cli_commands` generator (issue #995, epic #578): IFML `command`
//! declarations become subcommands of the generated CLI.
//!
//! The fixture is the payroll service-ops model (`service_ops_fixture.rs`)
//! plus an `.ifml` file declaring a `payrun` command tree bound to the
//! design's operations:
//!
//! - `modeled_commands_mount_in_the_generated_cli`: the modules, the root
//!   mounted in `main.rs`, prompts as flags, the route and body.
//! - `an_unresolvable_action_fails_generation_naming_it`: one named error.
//! - `no_ifml_commands_means_no_modeled_surface`: nothing emitted, and
//!   `main.rs` carries no modeled hook.
//! - `modeled_command_sends_the_bound_request` (ignored: builds the CLI):
//!   `--help` shows the prompts and the guard; a run sends the route, the
//!   method and the body; a prompt missing under `--no-input` exits 2.
//!
//! ```text
//! cargo test -p codegraph --test cli_modeled_commands_tests
//! cargo test -p codegraph --test cli_modeled_commands_tests -- --ignored --nocapture
//! ```

#[path = "service_ops_fixture.rs"]
mod service_ops_fixture;

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use service_ops_fixture::{PAYROLL_DDD, write_mox_first_fixture_in};

const CLI_IFML: &str = r#"
import "pay_run.mox";

command "payrun" {
    description: "Work pay runs";

    command "apply" {
        description: "Apply a total to a pay run";
        requires: [SubmitPayRun];

        argument run: PayRunType { description: "The pay run to change"; }
        option total: Int = 100;
        prompt note: text { description: "Why the total changes"; }
        prompt confirm: confirm = false;

        output: details;

        on run if total > 0 -> action("ApplyPayRun");
    }

    command "inspect" {
        description: "Show one pay run";

        argument run: PayRunType;

        output: details;

        on run -> action("Inspect");
    }
}

action "ApplyPayRun" {
    target: PayRunType;
}

action "Inspect" {
    target: PayRunType;
}
"#;

async fn generate(ifml: Option<&str>) -> (PathBuf, codegraph::error::Result<()>) {
    let fixture = write_mox_first_fixture_in("cli_modeled", PAYROLL_DDD);
    let root = fixture.config.parent().unwrap().to_path_buf();
    generate_in(&fixture, &root, ifml).await
}

async fn generate_in(
    fixture: &service_ops_fixture::Fixture,
    root: &Path,
    ifml: Option<&str>,
) -> (PathBuf, codegraph::error::Result<()>) {
    let ifml_files: Vec<PathBuf> = match ifml {
        Some(source) => {
            let path = root.join("cli.ifml");
            fs::write(&path, source).unwrap();
            vec![path]
        }
        None => Vec::new(),
    };
    // What the record field is, for the inputs that feed it (issue #1157).
    let model = fs::read_to_string(&fixture.mox).unwrap();
    let described = model.replacen(
        "    int total\n",
        "    /// The run's pay, in cents\n    int total\n",
        1,
    );
    fs::write(&fixture.mox, described).unwrap();
    let output = root.join("generated");
    let outcome = codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ifml_files: &ifml_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(PathBuf::from("../../profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await;
    (output, outcome)
}

fn read(output: &Path, rel: &str) -> String {
    fs::read_to_string(output.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

#[tokio::test]
async fn modeled_commands_mount_in_the_generated_cli() {
    let (output, outcome) = generate(Some(CLI_IFML)).await;
    outcome.expect("generation with modeled commands must succeed");

    let main = read(&output, "cli/src/main.rs");
    assert!(main.contains("mod modeled;"), "{main}");
    assert!(main.contains(r#"#[command(name = "payrun", about = "Work pay runs")]"#));
    assert!(main.contains("Payrun(modeled::payrun::PayrunArgs),"));
    assert!(main.contains("modeled::payrun::execute_payrun(args, &ctx).await"));
    assert!(main.contains("no_input: bool,"));

    let module = read(&output, "cli/src/modeled/payrun.rs");
    for needle in [
        "pub struct PayrunArgs {",
        "pub command: PayrunCommand,",
        r#"#[command(name = "apply", about = "Apply a total to a pay run", long_about = "#,
        "Apply(PayrunApplyArgs),",
        "/// The pay run to change",
        "/// The pay run's ID",
        "/// Why the total changes (asked when omitted)",
        "/// The run's pay, in cents",
        r#"#[arg(value_name = "RUN")]"#,
        "pub run: uuid::Uuid,",
        r#"#[arg(long = "total", default_value = "100")]"#,
        "pub total: i64,",
        r#"#[arg(long = "note")]"#,
        "pub note: Option<String>,",
        r#"#[arg(long = "confirm")]"#,
        "pub confirm: bool,",
        r#"let note = super::ask("note", args.note, None, false, ctx)?;"#,
        r#"super::require_confirmation("confirm", args.confirm, false, ctx)?;"#,
        r#""/api/v1/payroll/pay-run/{}/actions/apply_pay_run""#,
        r#"json!({ "total": args.total, "note": note })"#,
        r#"ctx.call("POST", &path, body, Rendering::Details).await"#,
        "Only when: total > 0",
        "Requires: SubmitPayRun",
    ] {
        assert!(
            module.contains(needle),
            "payrun.rs lacks {needle}:\n{module}"
        );
    }
    let modeled = read(&output, "cli/src/modeled/mod.rs");
    assert!(modeled.contains("pub mod payrun;"));

    // The reference docs, help and completions (issue #735).
    let commands = read(&output, "cli/docs/commands.md");
    assert!(commands.contains("## `payrun apply`"), "{commands}");
    assert!(
        commands.contains("| `--total` | `Int` | `100` | The run's pay, in cents |")
            && commands.contains("- `payrun apply`: Apply a total to a pay run"),
        "{commands}"
    );
    assert!(
        commands.contains("| `note` | `text` | - | `--note` | Why the total changes |"),
        "{commands}"
    );
    let help = read(&output, "cli/docs/help.txt");
    assert!(help.contains("Condition: total > 0"), "{help}");
    for needle in [
        "  <run> PayRunType  The pay run to change\n",
        "  <run> PayRunType  The pay run's ID\n",
        "  --total <Int> (default: 100)  The run's pay, in cents\n",
        "  apply  Apply a total to a pay run\n",
    ] {
        assert!(help.contains(needle), "{help}");
    }
    assert!(help.contains("Requires: SubmitPayRun"), "{help}");
    let bash = read(&output, "cli/docs/completions.bash");
    assert!(bash.contains(r#""payrun apply") COMPREPLY"#), "{bash}");
    assert!(read(&output, "cli/docs/completions.zsh").starts_with("#compdef "));
}

#[tokio::test]
async fn an_unresolvable_action_fails_generation_naming_it() {
    let ifml = CLI_IFML
        .replace(r#"action("Inspect")"#, r#"action("Teleport")"#)
        .replace("action \"Inspect\" {", "action \"Teleport\" {");
    let (output, outcome) = generate(Some(&ifml)).await;
    let err = outcome.expect_err("an unresolvable action must fail generation");
    let message = err.to_string();
    assert!(
        message.contains("the IFML commands cannot be generated (1 rejected)")
            && message.contains("command `payrun inspect`")
            && message.contains("Teleport"),
        "{message}"
    );
    assert!(
        !output.join("cli/src/modeled").exists(),
        "no half-written tree"
    );
}

#[tokio::test]
async fn dropping_the_commands_sweeps_the_modeled_modules() {
    let fixture = write_mox_first_fixture_in("cli_modeled_sweep", PAYROLL_DDD);
    let root = fixture.config.parent().unwrap().to_path_buf();
    let (output, outcome) = generate_in(&fixture, &root, Some(CLI_IFML)).await;
    outcome.expect("first generation");
    assert!(output.join("cli/src/modeled/payrun.rs").exists());
    std::fs::remove_file(root.join("cli.ifml")).unwrap();
    let (_, outcome) = generate_in(&fixture, &root, None).await;
    outcome.expect("second generation, without commands");
    assert!(
        !output.join("cli/src/modeled").exists(),
        "the modeled modules of the previous run are swept"
    );
    assert!(
        !output.join("cli/docs").exists(),
        "the docs of the previous run are swept"
    );
}

#[tokio::test]
async fn no_ifml_commands_means_no_modeled_surface() {
    let (output, outcome) = generate(None).await;
    outcome.expect("generation without IFML must succeed");
    assert!(!output.join("cli/src/modeled").exists());
    assert!(!output.join("cli/docs").exists());
    let main = read(&output, "cli/src/main.rs");
    assert!(
        !main.contains("modeled") && !main.contains("no_input"),
        "{main}"
    );
}

/// The stub API: records each request line and body, answers 200 with a
/// pay run.
fn spawn_stub(seen: Arc<Mutex<Vec<String>>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let mut length = 0;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            seen.lock().unwrap().push(format!(
                "{} {}",
                request_line.trim(),
                String::from_utf8_lossy(&body)
            ));
            let reply = r#"{"data":{"id":"7d7c0c70-8c4c-4a8e-9a4e-000000000001","total":42}}"#;
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    url
}

#[tokio::test]
#[ignore = "builds the generated CLI (cargo build, network for crates)"]
async fn modeled_command_sends_the_bound_request() {
    let (output, outcome) = generate(Some(CLI_IFML)).await;
    outcome.expect("generation");
    let target = std::env::temp_dir().join("codegraph-cli-modeled-target");
    let status = Command::new("cargo")
        .args(["build", "--quiet"])
        .current_dir(output.join("cli"))
        .env("CARGO_TARGET_DIR", &target)
        .status()
        .expect("cargo build");
    assert!(
        status.success(),
        "the generated CLI with modeled commands must build"
    );
    let binary = target.join("debug").join("app");
    let home = tempfile::tempdir().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let url = spawn_stub(seen.clone());
    let run = |args: &[&str]| {
        let out = Command::new(&binary)
            .args(args)
            .env("XDG_CONFIG_HOME", home.path())
            .env("HOME", home.path())
            .env("APP_NO_KEYRING", "1")
            .env("APP_API_URL", &url)
            .env("APP_API_KEY", "sk_test_key")
            .output()
            .expect("run the CLI");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };

    let (code, help, _) = run(&["payrun", "apply", "--help"]);
    assert_eq!(code, 0);
    // The generated completions offer exactly flags the binary accepts.
    let bash = read(&output, "cli/docs/completions.bash");
    let apply = bash
        .lines()
        .find(|l| l.contains(r#""payrun apply")"#))
        .expect("a completion state for payrun apply");
    let offered: Vec<&str> = apply
        .split(['\'', ' '])
        .filter(|w| w.starts_with("--") && !w.ends_with('='))
        .collect();
    assert!(!offered.is_empty(), "{apply}");
    for flag in offered {
        assert!(
            help.contains(flag),
            "completion offers {flag}, help lacks it:\n{help}"
        );
    }
    for needle in [
        "--note",
        "--confirm",
        "--total",
        "Only when: total > 0",
        "<RUN>",
    ] {
        assert!(help.contains(needle), "help lacks {needle}:\n{help}");
    }

    let id = "7d7c0c70-8c4c-4a8e-9a4e-000000000001";
    let (code, _, err) = run(&["--no-input", "payrun", "apply", id, "--confirm"]);
    assert_eq!(
        code, 2,
        "a missing prompt under --no-input is a usage error: {err}"
    );
    assert!(err.contains("missing --note"), "{err}");
    let (code, _, err) = run(&["--no-input", "payrun", "apply", id, "--note", "x"]);
    assert_eq!(code, 2, "an unconfirmed run is refused: {err}");
    assert!(
        seen.lock().unwrap().is_empty(),
        "nothing is sent before the inputs are complete"
    );

    let (code, out, err) = run(&[
        "--no-input",
        "payrun",
        "apply",
        id,
        "--total",
        "7",
        "--note",
        "from-cli",
        "--confirm",
    ]);
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("total") && out.contains("42"),
        "details output: {out}"
    );
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0].starts_with(&format!(
            "POST /api/v1/payroll/pay-run/{id}/actions/apply_pay_run HTTP/1.1"
        )),
        "{requests:?}"
    );
    assert!(
        requests[0].ends_with(r#"{"note":"from-cli","total":7}"#)
            || requests[0].ends_with(r#"{"total":7,"note":"from-cli"}"#),
        "{requests:?}"
    );
}

/// A stateful stub of the generated API's session surface (issue #996):
/// `/health`, `GET /api/v1/auth/whoami` (401 for no key or a revoked one),
/// `GET|POST /api/v1/api-keys`, `DELETE /api/v1/api-keys/{id}`, and the pay
/// runs ([`PayRuns`]); anything else answers 200 with a pay run.
fn spawn_session_stub() -> (String, u16) {
    let mut pay_runs = PayRuns::default();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let revoked: Arc<Mutex<Vec<String>>> = Arc::default();
    let minted: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            let _ = reader.read_line(&mut request_line);
            let (mut length, mut key) = (0, None::<String>);
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(v) = lower.strip_prefix("content-length: ") {
                    length = v.trim().parse().unwrap_or(0);
                }
                if lower.starts_with("authorization: bearer ") {
                    key = Some(line["authorization: bearer ".len()..].trim().to_string());
                }
            }
            let mut body = vec![0; length];
            let _ = reader.read_exact(&mut body);
            let mut parts = request_line.split_whitespace();
            let (method, path) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
            let signed_in = key
                .as_ref()
                .is_some_and(|k| !revoked.lock().unwrap().contains(k));
            let (status, reply) = match (method, path) {
                ("GET", "/health") => ("200 OK", r#"{"status":"ok"}"#.to_string()),
                (_, p) if p.starts_with("/api/v1/") && !signed_in => (
                    "401 Unauthorized",
                    r#"{"error":{"code":"UNAUTHORIZED","message":"invalid API key"}}"#.into(),
                ),
                ("GET", "/api/v1/auth/whoami") => (
                    "200 OK",
                    r#"{"data":{"auth_mode":"api_key","organization_id":"00000000-0000-0000-0000-000000000001","role":"api_key","api_key":{"id":"k0","name":"ops","prefix":"sk_ops"}}}"#.into(),
                ),
                ("GET", "/api/v1/api-keys") => {
                    let rows: Vec<String> = minted
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|(id, _)| format!(r#"{{"id":"{id}","name":"testkit-cli","key_prefix":"sk_min"}}"#))
                        .collect();
                    ("200 OK", format!(r#"{{"data":[{}]}}"#, rows.join(",")))
                }
                ("POST", "/api/v1/api-keys") => {
                    let mut minted = minted.lock().unwrap();
                    let id = format!("7d7c0c70-8c4c-4a8e-9a4e-{:012}", minted.len() + 10);
                    let key = format!("sk_minted_{}", minted.len());
                    minted.push((id.clone(), key.clone()));
                    (
                        "201 Created",
                        format!(r#"{{"data":{{"id":"{id}","name":"testkit-cli","key":"{key}","key_prefix":"sk_min","scopes":["*"],"expires_at":null,"created_at":"2026-12-09T00:00:00Z"}}}}"#),
                    )
                }
                ("DELETE", p) if p.starts_with("/api/v1/api-keys/") => {
                    let id = &p["/api/v1/api-keys/".len()..];
                    let found = minted.lock().unwrap().iter().find(|(i, _)| i == id).cloned();
                    if let Some((_, key)) = found {
                        revoked.lock().unwrap().push(key);
                    }
                    ("204 No Content", String::new())
                }
                (method, p) if p.starts_with("/api/v1/payroll/pay-run") => {
                    let body = serde_json::from_slice(&body).unwrap_or_default();
                    pay_runs.answer(method, p, &body)
                }
                _ => (
                    "200 OK",
                    r#"{"data":{"id":"7d7c0c70-8c4c-4a8e-9a4e-000000000001","total":42}}"#.into(),
                ),
            };
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    (format!("http://127.0.0.1:{port}"), port)
}

/// Pay runs with a unique `code`, which a deleted one keeps (issue #1156).
#[derive(Default)]
struct PayRuns {
    codes: Vec<String>,
    live: Vec<usize>,
}

impl PayRuns {
    fn record(&self, n: usize) -> Value {
        json!({ "id": format!("7d7c0c70-8c4c-4a8e-9a4e-{n:012}"), "code": self.codes[n] })
    }

    fn create(&mut self, item: &Value) -> Result<Value, &'static str> {
        let code = item["code"].as_str().ok_or("missing field `code`")?;
        if self.codes.iter().any(|c| c == code) {
            return Err("Failed to create PayRun: Conflict");
        }
        self.codes.push(code.to_string());
        self.live.push(self.codes.len() - 1);
        Ok(self.record(self.codes.len() - 1))
    }

    fn answer(&mut self, method: &str, path: &str, body: &Value) -> (&'static str, String) {
        let path = path.split('?').next().unwrap_or(path);
        let id = path.strip_prefix("/api/v1/payroll/pay-run/");
        let found = self
            .live
            .iter()
            .position(|n| Some(self.record(*n)["id"].as_str().unwrap()) == id);
        let error = |status, message: &str| {
            (
                status,
                json!({ "error": { "code": "REFUSED", "message": message } }),
            )
        };
        let (status, reply) = match (method, id, found) {
            ("POST", None, _) => match body.as_array() {
                Some(items) => {
                    let (mut success, mut failed) = (Vec::new(), Vec::new());
                    for (index, item) in items.iter().enumerate() {
                        match self.create(item) {
                            Ok(record) => success.push(record),
                            Err(e) => failed.push(json!({ "index": index, "error": e })),
                        }
                    }
                    (
                        "207 Multi-Status",
                        json!({ "success": success, "failed": failed }),
                    )
                }
                None => match self.create(body) {
                    Ok(record) => ("201 Created", json!({ "data": record })),
                    Err(e) => error("409 Conflict", e),
                },
            },
            ("GET", None, _) => {
                let rows: Vec<Value> = self.live.iter().map(|n| self.record(*n)).collect();
                ("200 OK", json!({ "total": rows.len(), "data": rows }))
            }
            ("GET", _, Some(at)) => ("200 OK", json!({ "data": self.record(self.live[at]) })),
            ("DELETE", _, Some(at)) => {
                self.live.remove(at);
                return ("204 No Content", String::new());
            }
            _ => error("404 Not Found", "PayRun not found"),
        };
        (status, reply.to_string())
    }
}

/// The testkit `cli` suite (issue #996) over the generated CLI and a stub
/// API: the connect lifecycle (login, whoami, profiles, a malformed key,
/// keys create/list/revoke, the revoked key's exit 3), every modeled
/// command's `--help`, the `--no-input` refusal, and logout. It runs twice
/// against the same records: `{{uuid}}` in the smoke body makes each create
/// a new one (issue #1156).
#[tokio::test]
#[ignore = "builds the generated CLI (cargo build, network for crates)"]
async fn testkit_cli_suite_drives_the_connect_lifecycle() {
    let (output, outcome) = generate(Some(CLI_IFML)).await;
    outcome.expect("generation");
    let target = std::env::temp_dir().join("codegraph-cli-modeled-target");
    let status = Command::new("cargo")
        .args(["build", "--quiet"])
        .current_dir(output.join("cli"))
        .env("CARGO_TARGET_DIR", &target)
        .status()
        .expect("cargo build");
    assert!(status.success(), "the generated CLI must build");
    // The suite looks for the binary under `{app_dir}/cli/target`.
    let installed = output.join("cli/target/debug/app");
    fs::create_dir_all(installed.parent().unwrap()).unwrap();
    fs::copy(target.join("debug").join("app"), &installed).unwrap();

    let (_, port) = spawn_session_stub();
    let manifest: codegraph_config::OpsManifest = toml::from_str(&format!(
        r#"
app_name = "app"
output_dir = "{}"

[servers]
api_port = {port}
ui_port = 5173
bind_addr = "127.0.0.1"

[database.api]
host = "localhost"
port = 5432
user = "postgres"
password = "postgres"
database = "unused"

[smoke]
entity = "payroll/pay-run"
create_body = '{{"code":"{{{{uuid}}}}"}}'

[capabilities]
has_cli = true
has_ui = false
has_admin_cli = false
has_grpc = false
database_target = "postgres"
persistence_provider = "sea_orm"
"#,
        output.display()
    ))
    .expect("a minimal ops manifest");
    let config = codegraph_ops::config::OpsConfig::from_manifest(manifest, output.clone())
        .expect("ops config");
    let args = codegraph_ops::suites::cli::CliArgs {
        skip_build: true,
        verbose: true,
        api_key: Some("sk_ops_key".to_string()),
    };
    for run in ["first", "second"] {
        codegraph_ops::suites::cli::run_cli(&config, &args)
            .await
            .unwrap_or_else(|e| panic!("the {run} run of the testkit cli suite: {e}"));
    }
}
