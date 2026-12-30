//! Generated-CLI e2e suite (port of hr-platform/test-cli.sh, genericised:
//! the harness cannot know a consumer's CLI shape, so all checks are driven
//! by the manifest's smoke entity, the generated `cli/docs/help.txt`, and
//! generic flag conventions).
//!
//! Every invocation runs in an isolated home (`HOME`, `XDG_CONFIG_HOME`) with
//! `{APP}_NO_KEYRING=1` and the CLI's own env variables removed, so the
//! suite never reads or writes the developer's profiles or keychain. The
//! connect lifecycle (issue #996): `login --with-key-stdin` → `whoami` →
//! `profile list` → `keys create/list/revoke` (the revoked key exits 3) →
//! domain CRUD and modeled commands on the stored key → `logout` (exits 3
//! after). What a command prints with `--output json` must parse.

use std::io::Write;
use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

use crate::config::OpsConfig;
use crate::error::{OpsError, OpsResult};
use crate::output;

/// Append-only log capturing every CLI invocation (also used by `--verbose`).
const CLI_LOG: &str = "/tmp/codegraph-ops-cli.log";

/// Arguments for the CLI e2e suite.
pub struct CliArgs {
    pub skip_build: bool,
    pub verbose: bool,
    /// The key the suite signs in with; `None` reads or provisions one
    /// (`ui::read_or_provision_api_key`).
    pub api_key: Option<String>,
}

/// Pass/fail counters for the CLI suite (private copy of the api suite's
/// counter pattern — kept local to this file to avoid cross-agent coupling).
#[derive(Debug)]
struct CliCounters {
    passes: usize,
    failures: usize,
    verbose: bool,
}

impl CliCounters {
    fn new(verbose: bool) -> Self {
        Self {
            passes: 0,
            failures: 0,
            verbose,
        }
    }

    fn pass(&mut self, msg: impl AsRef<str>) {
        self.passes += 1;
        output::ok(format!("PASS {}", msg.as_ref()));
    }

    fn fail(&mut self, msg: impl AsRef<str>) {
        self.failures += 1;
        output::fail(format!("FAIL {}", msg.as_ref()));
        if self.verbose
            && let Ok(contents) = std::fs::read_to_string(CLI_LOG)
        {
            let t = tail(&contents, 1200);
            if !t.is_empty() {
                output::warn(format!("--- {CLI_LOG} (tail) ---\n{t}"));
            }
        }
    }

    fn summary(&self) -> String {
        format!(
            "{} passed, {} failed ({} total)",
            self.passes,
            self.failures,
            self.passes + self.failures
        )
    }
}

/// How an invocation authenticates.
#[derive(Clone, Copy)]
enum Auth<'a> {
    /// `--api-key <key>`.
    Key(&'a str),
    /// No flag: the profile's stored key (after `login`).
    Stored,
}

/// The generated CLI, run in an isolated home.
struct CliRunner {
    binary: PathBuf,
    url: String,
    home: ScratchHome,
    env_prefix: String,
}

/// What a command printed with `--output json`.
struct JsonAnswer {
    out: Value,
    err: Value,
    code: i32,
}

/// A home directory removed when the suite ends.
struct ScratchHome(PathBuf);

impl ScratchHome {
    fn new() -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir =
            std::env::temp_dir().join(format!("codegraph-ops-cli-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScratchHome {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl CliRunner {
    fn new(binary: PathBuf, url: String, app_name: &str) -> OpsResult<Self> {
        let home = ScratchHome::new()
            .map_err(|e| OpsError::Command(format!("cannot create the CLI home: {e}")))?;
        Ok(Self {
            binary,
            url,
            home,
            env_prefix: env_prefix(app_name),
        })
    }

    /// Run `{binary} --url {url} [auth] [--output json] {args...}` with
    /// optional stdin. Returns (stdout, stderr, exit code); both streams are
    /// appended to the suite log.
    fn run(
        &self,
        auth: Auth<'_>,
        args: &[&str],
        json_output: bool,
        stdin: Option<&str>,
    ) -> (String, String, i32) {
        let mut cmd = Command::new(&self.binary);
        cmd.env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env(format!("{}_NO_KEYRING", self.env_prefix), "1");
        for name in ["API_KEY", "API_URL", "PROFILE", "TIMEOUT_SECS"] {
            cmd.env_remove(format!("{}_{name}", self.env_prefix));
        }
        cmd.env_remove("API_TOKEN").env_remove("API_URL");
        cmd.arg("--url").arg(&self.url);
        if let Auth::Key(key) = auth {
            cmd.arg("--api-key").arg(key);
        }
        if json_output {
            cmd.arg("--output").arg("json");
        }
        cmd.args(args);
        cmd.stdin(if stdin.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
        let result = cmd.spawn().and_then(|mut child| {
            if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
                let _ = writeln!(pipe, "{text}");
            }
            child.wait_with_output()
        });
        let (out, err, code) = match result {
            Ok(out) => (
                String::from_utf8_lossy(&out.stdout).to_string(),
                String::from_utf8_lossy(&out.stderr).to_string(),
                out.status.code().unwrap_or(1),
            ),
            Err(e) => (String::new(), format!("spawn failed: {e}"), 127),
        };
        append_log(&format!("$ {} (exit {code})\n{out}{err}", args.join(" ")));
        (out, err, code)
    }

    /// Run with `--output json`. What it prints must parse: stdout always, and
    /// stderr when it fails.
    fn json(&self, counters: &mut CliCounters, args: &[&str], stdin: Option<&str>) -> JsonAnswer {
        let (out, err, code) = self.run(Auth::Stored, args, true, stdin);
        let mut parse = |stream: &str, text: &str| {
            serde_json::from_str(text).unwrap_or_else(|_| {
                counters.fail(format!(
                    "`{}` with --output json prints no JSON on {stream}: {}",
                    args.join(" "),
                    tail(text.trim(), 400)
                ));
                Value::Null
            })
        };
        JsonAnswer {
            out: if code == 0 || !out.is_empty() {
                parse("stdout", &out)
            } else {
                Value::Null
            },
            err: if code == 0 {
                Value::Null
            } else {
                parse("stderr", &err)
            },
            code,
        }
    }

    /// `run` with stdout and stderr combined.
    fn call(&self, auth: Auth<'_>, args: &[&str], json_output: bool) -> (String, i32) {
        let (out, err, code) = self.run(auth, args, json_output, None);
        (format!("{out}{err}"), code)
    }
}

/// The generated CLI's environment-variable prefix: the app name in upper
/// snake case (`my-app` reads `MY_APP_API_KEY`). Mirrors
/// `codegraph_generate::cli::scaffold::env_prefix`.
fn env_prefix(app_name: &str) -> String {
    let mut prefix: String = app_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if prefix.is_empty() || prefix.starts_with(|c: char| c.is_ascii_digit()) {
        prefix.insert(0, '_');
    }
    prefix
}

/// Run the generated CLI e2e suite. Requires the API running (callers check).
/// CLI binary: `{app_dir}/cli/target/{release|debug}/{app_name}` (from
/// config.app_binary_name()). If capabilities.has_cli is false, warn + Ok.
pub async fn run_cli(config: &OpsConfig, args: &CliArgs) -> OpsResult<()> {
    output::section("=== CLI E2E Suite ===");
    let mut counters = CliCounters::new(args.verbose);

    if !config.manifest.capabilities.has_cli {
        output::warn("CLI capability not generated — skipping CLI suite");
        return Ok(());
    }

    // 1. Preflight
    let api_url = config.api_url();
    if !http_ok(&format!("{api_url}/health")).await {
        return Err(OpsError::TestFailure(format!(
            "API server not running at {api_url}/health — run 'api --keep' first"
        )));
    }
    counters.pass("API server reachable");

    let binary = prepare_cli_binary(config, args.skip_build)?;
    let cli = CliRunner::new(binary, api_url.clone(), &config.app_binary_name())?;
    let api_key = match args.api_key.clone() {
        Some(key) => Some(key),
        None => super::ui::read_or_provision_api_key(config).await?,
    };
    output::info(format!(
        "CLI: {} (key: {})",
        cli.binary.display(),
        if api_key.is_some() {
            "provisioned"
        } else {
            "none"
        }
    ));

    // Clear the log between runs.
    let _ = std::fs::remove_file(CLI_LOG);

    // 2. Help & version
    output::section("Help & version");
    let (help_out, code) = cli.call(Auth::Stored, &["--help"], false);
    if code == 0 && contains_any(&help_out, &["usage", "commands"]) {
        counters.pass("--help shows usage info");
    } else {
        counters.fail("--help output unexpected");
    }
    let (version_out, code) = cli.call(Auth::Stored, &["--version"], false);
    if code == 0 && version_out.contains(&config.app_binary_name()) {
        counters.pass("--version names the binary");
    } else {
        counters.fail(format!("--version unexpected: {}", version_out.trim()));
    }
    let version = cli.json(&mut counters, &["version"], None);
    if version.code == 0 && version.out["client"]["version"].is_string() {
        counters.pass("version");
    } else {
        counters.fail("version");
    }
    if let Some(domain) = config
        .manifest
        .smoke
        .as_ref()
        .and_then(|smoke| domain_from_entity(&smoke.entity))
    {
        let (sub_out, code) = cli.call(Auth::Stored, &[domain, "--help"], false);
        if code == 0 && !sub_out.trim().is_empty() {
            counters.pass(format!("{domain} --help lists subcommands"));
        } else {
            counters.fail(format!("{domain} --help unexpected output"));
        }
    }

    let Some(key) = api_key else {
        output::warn("no API key — skipping the connect lifecycle, CRUD and modeled commands");
        return finish(config, counters);
    };

    // 3. Connect lifecycle
    output::section("Connect lifecycle");
    connect_lifecycle(&mut counters, &cli, &key);

    // 4. CRUD lifecycle on the stored key (driven by the smoke entity).
    match config.manifest.smoke.as_ref().and_then(|smoke| {
        Some((
            domain_from_entity(&smoke.entity)?,
            entity_from_path(&smoke.entity)?,
            super::api::smoke_body(smoke),
        ))
    }) {
        Some((domain, entity, body)) => {
            output::section("CRUD lifecycle");
            crud_cycle(&mut counters, &cli, domain, entity, &body);
            output::section("Bulk create");
            bulk_create(&mut counters, &cli, domain, entity, &body);
            output::section("Error handling");
            let missing = cli.json(&mut counters, &[domain, entity, "get", NO_SUCH_ID], None);
            expect_code(&mut counters, "a missing id", missing.code, 5);
            let invalid = cli.json(
                &mut counters,
                &[domain, entity, "create", "--json", "not-valid-json"],
                None,
            );
            expect_code(&mut counters, "invalid JSON input", invalid.code, 2);
            let refused = cli.json(
                &mut counters,
                &[
                    domain,
                    entity,
                    "create",
                    "--json",
                    r#"{"testkit_no_such_field":1}"#,
                ],
                None,
            );
            expect_code(&mut counters, "a refused create", refused.code, 6);
            if refused.err["error"]["message"].is_string() {
                counters.pass("a refused create says why in JSON");
            } else {
                counters.fail(format!("a refused create answers {}", refused.err));
            }
        }
        None => output::info("no smoke entity with a domain — skipping CRUD lifecycle"),
    }

    // 5. Modeled commands, read from the generated docs.
    let help_txt = config.app_dir.join("cli").join("docs").join("help.txt");
    match std::fs::read_to_string(&help_txt) {
        Ok(text) => {
            output::section("Modeled commands");
            modeled_commands(&mut counters, &cli, &parse_help_txt(&text));
        }
        Err(_) => output::info("no cli/docs/help.txt — the model declares no commands"),
    }

    // 6. Sign out: the stored key is gone.
    output::section("Sign out");
    let logout = cli.json(&mut counters, &["logout"], None);
    expect_code(&mut counters, "logout", logout.code, 0);
    let (_, code) = cli.call(Auth::Stored, &["whoami"], false);
    expect_code(&mut counters, "whoami after logout", code, 3);

    finish(config, counters)
}

fn expect_code(counters: &mut CliCounters, what: &str, code: i32, expected: i32) {
    if code == expected {
        counters.pass(format!("{what} exits {expected}"));
    } else {
        counters.fail(format!("{what} exits {code}, expected {expected}"));
    }
}

/// login → whoami → profile list → a malformed key → keys create/list →
/// the new key works → revoke → the revoked key exits 3.
fn connect_lifecycle(counters: &mut CliCounters, cli: &CliRunner, key: &str) {
    let login = cli.json(counters, &["login", "--with-key-stdin"], Some(key));
    if login.code == 0 {
        counters.pass("login --with-key-stdin");
    } else {
        counters.fail(format!("login exits {}: {}", login.code, login.err));
        return;
    }
    let identity = cli.json(counters, &["whoami"], None);
    if identity.code == 0 && identity.out.get("organization_id").is_some() {
        counters.pass("whoami on the stored key");
    } else {
        counters.fail(format!("whoami exits {}: {}", identity.code, identity.out));
    }
    let (out, code) = cli.call(Auth::Stored, &["profile", "list"], false);
    if code == 0 && out.contains("default") {
        counters.pass("profile list shows the default profile");
    } else {
        counters.fail(format!("profile list exits {code}: {}", out.trim()));
    }
    let (_, _, code) = cli.run(
        Auth::Stored,
        &["login", "--with-key-stdin", "--profile", "bad"],
        false,
        Some("not-a-key"),
    );
    expect_code(counters, "login with a malformed key", code, 2);

    let created = cli.json(
        counters,
        &["keys", "create", "--name", "testkit-cli", "--scope", "*"],
        None,
    );
    let (Some(id), Some(minted), 0) = (
        created.out["id"].as_str(),
        created.out["key"].as_str(),
        created.code,
    ) else {
        counters.fail(format!(
            "keys create exits {}: {}",
            created.code, created.err
        ));
        return;
    };
    counters.pass("keys create prints the key once");
    let listed = cli.json(counters, &["keys", "list"], None);
    let text = listed.out.to_string();
    if listed.code == 0 && text.contains(id) && !text.contains(minted) {
        counters.pass("keys list shows the key, never its plaintext");
    } else {
        counters.fail(format!("keys list exits {}: {text}", listed.code));
    }
    let (_, code) = cli.call(Auth::Key(minted), &["whoami"], false);
    expect_code(counters, "whoami on the minted key", code, 0);
    let revoked = cli.json(counters, &["keys", "revoke", id], None);
    expect_code(counters, "keys revoke", revoked.code, 0);
    let (_, code) = cli.call(Auth::Key(minted), &["whoami"], false);
    expect_code(counters, "the revoked key", code, 3);
}

/// One modeled command, as `cli/docs/help.txt` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DocumentedCommand {
    /// The words after the program name.
    path: Vec<String>,
    /// `(name, type)` per positional argument.
    arguments: Vec<(String, String)>,
    /// `--flag` per prompt without a default (a confirm switch included).
    required_prompts: Vec<String>,
}

/// Read the commands back out of `help.txt`: a block starts with
/// `usage: <program> <path…> [<arg>…] [options] [command]`.
fn parse_help_txt(text: &str) -> Vec<DocumentedCommand> {
    let mut commands: Vec<DocumentedCommand> = Vec::new();
    let mut section = "";
    for line in text.lines() {
        if let Some(usage) = line.strip_prefix("usage: ") {
            let path = usage
                .split_whitespace()
                .skip(1)
                .take_while(|w| !w.starts_with('<') && !w.starts_with('['))
                .map(str::to_string)
                .collect();
            commands.push(DocumentedCommand {
                path,
                arguments: Vec::new(),
                required_prompts: Vec::new(),
            });
            section = "";
            continue;
        }
        let Some(command) = commands.last_mut() else {
            continue;
        };
        if !line.starts_with(' ') {
            section = line.trim_end_matches(':');
            continue;
        }
        let item = line.trim();
        match section {
            "Arguments" => {
                if let Some((name, ty)) = item.split_once(' ') {
                    let name = name.trim_start_matches('<').trim_end_matches('>');
                    // Two spaces set the description apart.
                    let ty = ty.split("  ").next().unwrap_or(ty);
                    command.arguments.push((name.to_string(), ty.to_string()));
                }
            }
            "Prompts" if !item.contains("(default:") => {
                if let Some(flag) = item.split_whitespace().next() {
                    command.required_prompts.push(flag.to_string());
                }
            }
            _ => {}
        }
    }
    commands
}

/// A value clap accepts for a positional of this documented type without
/// reaching the API: a uuid for an id or entity reference, a word for a
/// string. `None` for the types a placeholder could fail to parse.
fn placeholder(ty: &str) -> Option<&'static str> {
    match ty {
        "String" | "Text" => Some("testkit"),
        "Int" | "Integer" | "Long" | "Float" | "Double" | "Decimal" | "Number" | "Bool"
        | "Boolean" | "Date" | "DateTime" => None,
        _ => Some(NO_SUCH_ID),
    }
}

/// Every documented command answers `--help`; a command with a prompt that
/// has no default refuses `--no-input` with exit 2 naming the flag, before
/// any request.
fn modeled_commands(counters: &mut CliCounters, cli: &CliRunner, commands: &[DocumentedCommand]) {
    if commands.is_empty() {
        counters.fail("cli/docs/help.txt documents no command");
        return;
    }
    for command in commands {
        let mut words: Vec<&str> = command.path.iter().map(String::as_str).collect();
        words.push("--help");
        let (out, code) = cli.call(Auth::Stored, &words, false);
        if code == 0 && contains_any(&out, &["usage"]) {
            counters.pass(format!("{} --help", command.path.join(" ")));
        } else {
            counters.fail(format!("{} --help exits {code}", command.path.join(" ")));
        }
    }
    let probe = commands.iter().find_map(|command| {
        if command.required_prompts.is_empty() {
            return None;
        }
        let values: Option<Vec<&str>> = command
            .arguments
            .iter()
            .map(|(_, ty)| placeholder(ty))
            .collect();
        Some((command, values?))
    });
    let Some((command, values)) = probe else {
        output::info("no modeled command has a prompt without a default — skipping --no-input");
        return;
    };
    let mut words = vec!["--no-input"];
    words.extend(command.path.iter().map(String::as_str));
    words.extend(values);
    let (_, err, code) = cli.run(Auth::Stored, &words, false, None);
    let named = err.contains("missing --") || err.contains("not confirmed (pass --");
    if code == 2 && named {
        counters.pass(format!(
            "--no-input {} refuses a missing prompt",
            command.path.join(" ")
        ));
    } else {
        counters.fail(format!(
            "--no-input {} exits {code}: {}",
            command.path.join(" "),
            err.trim()
        ));
    }
}

fn finish(config: &OpsConfig, counters: CliCounters) -> OpsResult<()> {
    output::section("=== CLI E2E Summary ===");
    output::info(counters.summary());
    config.metrics.print_summary();
    if counters.failures > 0 {
        return Err(OpsError::TestFailure(format!(
            "CLI E2E suite failed: {} failure(s)",
            counters.failures
        )));
    }
    output::ok("All CLI E2E tests passed");
    Ok(())
}

/// An id no record has.
const NO_SUCH_ID: &str = "00000000-0000-0000-0000-000000000000";

/// CRUD lifecycle for one entity on the stored key: create → get → list →
/// delete → get-after-delete (exits 5).
fn crud_cycle(
    counters: &mut CliCounters,
    cli: &CliRunner,
    domain: &str,
    entity: &str,
    create_body: &str,
) {
    let created = cli.json(
        counters,
        &[domain, entity, "create", "--json", create_body],
        None,
    );
    let Some(id) = record_id(&created.out).filter(|_| created.code == 0) else {
        counters.fail(format!("create exits {}: {}", created.code, created.err));
        return;
    };
    counters.pass("create");

    let got = cli.json(counters, &[domain, entity, "get", &id], None);
    if got.code == 0 && record_id(&got.out).as_ref() == Some(&id) {
        counters.pass("get by id");
    } else {
        counters.fail("get by id");
    }

    let listed = cli.json(
        counters,
        &[domain, entity, "list", "--page-size", "10"],
        None,
    );
    if listed.code == 0 && listed.out["data"].is_array() {
        counters.pass("list returns data array");
    } else {
        counters.fail(format!("list exits {}: {}", listed.code, listed.err));
    }

    // The default table shows the records with the id `delete` takes, not
    // the envelope (issues #1148, #1159).
    let table = [
        vec![domain, entity, "get", id.as_str()],
        vec![domain, entity, "list", "--limit", "100"],
    ];
    for words in table {
        let (out, code) = cli.call(Auth::Stored, &words, false);
        if code == 0 && out.contains(&id) {
            counters.pass(format!("{} shows the record as a table", words[2]));
        } else {
            counters.fail(format!(
                "{} exits {code}, no record {id} in: {}",
                words[2],
                tail(&out, 400)
            ));
        }
    }

    let deleted = cli.json(counters, &[domain, entity, "delete", &id], None);
    expect_code(counters, "delete", deleted.code, 0);
    if deleted.out["deleted"] != Value::String(id.clone()) {
        counters.fail(format!("delete answers {}", deleted.out));
    }
    let gone = cli.json(counters, &[domain, entity, "get", &id], None);
    expect_code(counters, "get after delete", gone.code, 5);
}

/// `bulk-create` with the smoke body twice: a unique value in it makes the
/// API refuse the second. The exit code must say what the result says, 0 or
/// 8. The created records are deleted again.
fn bulk_create(
    counters: &mut CliCounters,
    cli: &CliRunner,
    domain: &str,
    entity: &str,
    create_body: &str,
) {
    let items = format!("[{create_body},{create_body}]");
    let bulk = cli.json(
        counters,
        &[domain, entity, "bulk-create", "--json", &items],
        None,
    );
    let count = |key: &str| bulk.out[key].as_array().map(Vec::len);
    let (Some(created), Some(failed)) = (count("success"), count("failed")) else {
        counters.fail(format!("bulk-create exits {}: {}", bulk.code, bulk.err));
        return;
    };
    let expected = if failed == 0 { 0 } else { 8 };
    expect_code(
        counters,
        &format!("bulk-create ({created} created, {failed} refused)"),
        bulk.code,
        expected,
    );
    for record in bulk.out["success"].as_array().into_iter().flatten() {
        if let Some(id) = record["id"].as_str() {
            let deleted = cli.json(counters, &[domain, entity, "delete", id], None);
            expect_code(counters, "delete of a bulk-created record", deleted.code, 0);
        }
    }
}

/// Locate the generated CLI binary: `{app_dir}/cli/target/{release|debug}/{name}`.
fn cli_binary_path(config: &OpsConfig) -> Option<PathBuf> {
    let cli_dir = config.app_dir.join("cli");
    let name = config.app_binary_name();
    for profile in ["release", "debug"] {
        let candidate = cli_dir.join("target").join(profile).join(&name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Build the CLI (`cargo build` in `{app_dir}/cli`) unless `skip_build`,
/// in which case an existing binary is required.
fn prepare_cli_binary(config: &OpsConfig, skip_build: bool) -> OpsResult<PathBuf> {
    let cli_dir = config.app_dir.join("cli");
    if skip_build {
        return cli_binary_path(config).ok_or_else(|| {
            OpsError::TestFailure(format!(
                "no CLI binary found under {} (--skip-build)",
                cli_dir.display()
            ))
        });
    }
    if !cli_dir.join("Cargo.toml").is_file() {
        return Err(OpsError::TestFailure(format!(
            "CLI not generated at {} — run code generation first",
            cli_dir.display()
        )));
    }
    output::info("Building CLI (cargo build)...");
    let mut cmd = Command::new("cargo");
    cmd.arg("build").current_dir(&cli_dir);
    let out = crate::proc::run_streaming(&mut cmd, "build")
        .map_err(|e| OpsError::Command(format!("failed to spawn cargo build: {e}")))?;
    if !out.status.success() {
        return Err(OpsError::TestFailure(format!(
            "CLI build failed\n{}",
            tail(&out.captured, 800)
        )));
    }
    cli_binary_path(config).ok_or_else(|| {
        OpsError::TestFailure(format!(
            "CLI binary missing after build in {}",
            cli_dir.display()
        ))
    })
}

fn append_log(text: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(CLI_LOG)
    {
        let _ = writeln!(f, "{text}");
    }
}

/// True when `curl -sf` succeeds against `url`.
async fn http_ok(url: &str) -> bool {
    Command::new("curl")
        .args(["-sf", "--max-time", "5"])
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// `data.id` of an answer such as `{"data": {"id": "uuid", …}, "meta": …}`.
fn record_id(envelope: &Value) -> Option<String> {
    Some(envelope["data"]["id"].as_str()?.to_string())
}

/// First path segment of an entity route, e.g. `recruiting/candidate` →
/// `recruiting`. `None` for empty input.
fn domain_from_entity(entity: &str) -> Option<&str> {
    entity.split('/').next().filter(|s| !s.is_empty())
}

/// Entity part after the domain, e.g. `recruiting/candidate` → `candidate`.
fn entity_from_path(entity: &str) -> Option<&str> {
    let mut parts = entity.split('/');
    let first = parts.next()?;
    if first.is_empty() {
        return None;
    }
    parts.next().filter(|s| !s.is_empty())
}

/// Case-insensitive substring check against any needle.
fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    let lower = haystack.to_lowercase();
    needles.iter().any(|n| lower.contains(&n.to_lowercase()))
}

/// Last `max` chars of `s`, prefixed with a truncation marker (UTF-8 safe).
fn tail(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        return s.to_string();
    }
    let skipped = chars.len() - max;
    let rest: String = chars[skipped..].iter().collect();
    format!("…[truncated {skipped} chars]\n{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_id_is_read_from_the_envelope() {
        let id = |json: Value| record_id(&json);
        assert_eq!(
            id(serde_json::json!({ "data": { "id": "abc-123" }, "meta": {} })).as_deref(),
            Some("abc-123")
        );
        assert_eq!(id(serde_json::json!({ "data": { "id": 5 } })), None);
        assert_eq!(id(Value::Null), None);
    }

    #[test]
    fn domain_and_entity_from_route() {
        assert_eq!(
            domain_from_entity("recruiting/candidate"),
            Some("recruiting")
        );
        assert_eq!(entity_from_path("recruiting/candidate"), Some("candidate"));
        assert_eq!(domain_from_entity("candidate"), Some("candidate"));
        assert_eq!(entity_from_path("candidate"), None);
        assert_eq!(domain_from_entity(""), None);
        assert_eq!(entity_from_path(""), None);
        assert_eq!(domain_from_entity("/candidate"), None);
    }

    /// The shape `cli_commands` writes (codegraph-generate
    /// `cli/modeled/testdata/docs/help.txt`).
    const HELP_TXT: &str = r#"Generated by codegraph from the IFML commands of `app`.

usage: app tickets [options] [command]

Options:
  --state <TicketState> (default: open)

Commands:
  refund  Refund a ticket

usage: app tickets refund <ticketNo> [options]

Arguments:
  <ticketNo> String  The number in the customer's email

Prompts:
  --amount <number> (default: 0)
  --reason <text>  Why it is refunded
  --confirm <confirm>

Condition: amount > 0
"#;

    #[test]
    fn help_txt_reads_back_paths_arguments_and_required_prompts() {
        let commands = parse_help_txt(HELP_TXT);
        assert_eq!(
            commands,
            vec![
                DocumentedCommand {
                    path: vec!["tickets".into()],
                    arguments: vec![],
                    required_prompts: vec![],
                },
                DocumentedCommand {
                    path: vec!["tickets".into(), "refund".into()],
                    arguments: vec![("ticketNo".into(), "String".into())],
                    required_prompts: vec!["--reason".into(), "--confirm".into()],
                },
            ]
        );
    }

    #[test]
    fn placeholders_only_for_types_a_word_or_uuid_satisfies() {
        assert_eq!(placeholder("String"), Some("testkit"));
        assert_eq!(
            placeholder("PayRun"),
            Some("00000000-0000-0000-0000-000000000000")
        );
        assert_eq!(placeholder("Int"), None);
        assert_eq!(placeholder("Date"), None);
    }

    #[test]
    fn env_prefix_is_upper_snake() {
        assert_eq!(env_prefix("my-app"), "MY_APP");
        assert_eq!(env_prefix("9lives"), "_9LIVES");
    }

    #[test]
    fn contains_any_is_case_insensitive() {
        assert!(contains_any(
            "Usage: hr-app [OPTIONS]",
            &["usage", "commands"]
        ));
        assert!(contains_any("Commands:", &["usage", "commands"]));
        assert!(!contains_any("nothing here", &["usage", "commands"]));
    }
}
