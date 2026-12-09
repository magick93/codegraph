//! The generated CLI's connect lifecycle (issue #994, epic #578), run for real.
//!
//! Builds the committed review fixture's generated CLI (`crates/review/
//! generated-candidate/cli`, held to the generators by
//! `review_fixture_drift_tests`) and drives it against a stub HTTP server that
//! answers the #993 identity and key routes:
//!
//! - a legacy `config.toml` (`api_url` / `api_token`) migrates to the
//!   `default` profile and its token moves to `credentials.toml` (0600);
//! - `login` verifies the key with `whoami` and stores it only on a 200; a
//!   malformed key exits 2, a revoked one exits 3 and stores nothing;
//! - `whoami`, `keys list|create|revoke`, `logout`, `completions`,
//!   `--version`;
//! - the documented exit codes: 3 (401), 4 (403), 5 (404).
//!
//! Ignored: it compiles the CLI (`cargo build`, network for crates). The
//! keychain is off (`APP_NO_KEYRING=1`), as in CI.
//!
//! ```text
//! cargo test -p codegraph --test cli_connect_lifecycle_tests -- --ignored --nocapture
//! ```

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const GOOD: &str = "sk_goodkey123";
const REVOKED: &str = "sk_revoked456";
const NO_SCOPE: &str = "sk_noscope789";
const MINTED: &str = "sk_freshly_minted_key";

fn fixture_cli() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../review/generated-candidate/cli")
}

/// Answer one request: the #993 routes, keyed on the bearer key.
fn answer(stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut auth = String::new();
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("authorization: bearer ") {
            auth = value.trim().to_string();
        }
        if let Some(value) = lower.strip_prefix("content-length: ") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let error = |status: &str, code: &str, message: &str| {
        (
            status.to_string(),
            format!(r#"{{"error":{{"code":"{code}","message":"{message}"}}}}"#),
        )
    };
    let (status, body) = match auth.as_str() {
        "" => error("401 Unauthorized", "UNAUTHORIZED", "missing API key"),
        REVOKED => error("401 Unauthorized", "UNAUTHORIZED", "Invalid or expired API key"),
        NO_SCOPE if path.contains("/api-keys") => error(
            "403 Forbidden",
            "FORBIDDEN",
            "the API key lacks the scope platform.api_keys.read",
        ),
        GOOD | NO_SCOPE | MINTED => match (method, path) {
            ("GET", "/api/v1/auth/whoami") => (
                "200 OK".to_string(),
                r#"{"data":{"auth_mode":"api_key","organization_id":"00000000-0000-0000-0000-00000000000a","role":"api_key","api_key":{"id":"11111111-1111-1111-1111-111111111111","name":"laptop","prefix":"sk_good","scopes":["*"]}}}"#
                    .to_string(),
            ),
            ("GET", "/api/v1/api-keys") => (
                "200 OK".to_string(),
                r#"{"data":[{"id":"11111111-1111-1111-1111-111111111111","name":"laptop","key_prefix":"sk_good","scopes":["*"],"is_active":true}]}"#
                    .to_string(),
            ),
            ("POST", "/api/v1/api-keys") => (
                "201 Created".to_string(),
                format!(r#"{{"data":{{"id":"22222222-2222-2222-2222-222222222222","name":"ci","key":"{MINTED}","key_prefix":"sk_fres","scopes":["*"]}}}}"#),
            ),
            ("DELETE", "/api/v1/api-keys/22222222-2222-2222-2222-222222222222") => {
                ("204 No Content".to_string(), String::new())
            }
            ("DELETE", _) => error("404 Not Found", "NOT_FOUND", "API key not found"),
            _ => error("404 Not Found", "NOT_FOUND", "no route"),
        },
        _ => error("401 Unauthorized", "UNAUTHORIZED", "Invalid or expired API key"),
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

fn spawn_stub() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream));
        }
    });
    url
}

struct Cli {
    binary: PathBuf,
    config_home: tempfile::TempDir,
    url: String,
}

impl Cli {
    /// Run the CLI with `args` and optional stdin; returns (exit, stdout, stderr).
    fn run(&self, args: &[&str], stdin: Option<&str>) -> (i32, String, String) {
        let mut child = Command::new(&self.binary)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.config_home.path())
            .env("XDG_CONFIG_HOME", self.config_home.path())
            .env("APP_NO_KEYRING", "1")
            .env("APP_API_URL", &self.url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the CLI");
        {
            let mut input = child.stdin.take().expect("stdin");
            if let Some(text) = stdin {
                input.write_all(text.as_bytes()).expect("write stdin");
            }
        }
        let out = child.wait_with_output().expect("CLI output");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn app_dir(&self) -> PathBuf {
        self.config_home.path().join("app")
    }

    fn credentials(&self) -> String {
        std::fs::read_to_string(self.app_dir().join("credentials.toml")).unwrap_or_default()
    }
}

fn build_cli() -> PathBuf {
    let source = fixture_cli();
    let scratch = std::env::temp_dir().join("codegraph-cli-lifecycle");
    let _ = std::fs::remove_dir_all(scratch.join("src"));
    copy_dir(&source, &scratch);
    let target = std::env::temp_dir().join("codegraph-cli-lifecycle-target");
    let status = Command::new("cargo")
        .args(["build", "--quiet"])
        .current_dir(&scratch)
        .env("CARGO_TARGET_DIR", &target)
        .status()
        .expect("cargo build");
    assert!(status.success(), "the generated CLI must build");
    target.join("debug").join("app")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read fixture cli") {
        let entry = entry.expect("entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("type").is_dir() {
            if entry.file_name() != "target" {
                copy_dir(&entry.path(), &dest);
            }
        } else {
            std::fs::copy(entry.path(), &dest).expect("copy");
        }
    }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
#[ignore = "builds the generated CLI (cargo build, network for crates)"]
fn connect_lifecycle_runs_end_to_end() {
    let cli = Cli {
        binary: build_cli(),
        config_home: tempfile::tempdir().expect("config home"),
        url: spawn_stub(),
    };

    // A legacy config migrates to the `default` profile.
    std::fs::create_dir_all(cli.app_dir()).unwrap();
    std::fs::write(
        cli.app_dir().join("config.toml"),
        format!("api_url = \"{}\"\napi_token = \"{GOOD}\"\n", cli.url),
    )
    .unwrap();
    let (code, out, err) = cli.run(&["config", "show"], None);
    assert_eq!(code, 0, "{out}{err}");
    assert!(err.contains("Migrated"), "{err}");
    let config = std::fs::read_to_string(cli.app_dir().join("config.toml")).unwrap();
    assert!(
        config.contains("[profiles.default]") && !config.contains("api_token"),
        "{config}"
    );
    assert!(cli.credentials().contains(GOOD));
    #[cfg(unix)]
    {
        assert_eq!(mode(&cli.app_dir().join("config.toml")), 0o600);
        assert_eq!(mode(&cli.app_dir().join("credentials.toml")), 0o600);
    }
    let (code, out, _) = cli.run(&["whoami", "--output", "json"], None);
    assert_eq!(code, 0, "the migrated key signs in: {out}");

    // Sign out, then back in through `login`.
    let (code, _, _) = cli.run(&["logout"], None);
    assert_eq!(code, 0);
    assert!(!cli.credentials().contains(GOOD));
    let (code, _, err) = cli.run(&["whoami"], None);
    assert_eq!(code, 3, "no key ⇒ 401 ⇒ exit 3: {err}");
    assert!(err.contains("login"), "{err}");

    let (code, _, _) = cli.run(&["login", "--profile", "work"], Some("not-a-key\n"));
    assert_eq!(code, 2, "a malformed key is a usage error");
    let (code, _, err) = cli.run(
        &["login", "--profile", "work"],
        Some(&format!("{REVOKED}\n")),
    );
    assert_eq!(code, 3, "a revoked key does not sign in: {err}");
    assert!(
        !cli.credentials().contains(REVOKED),
        "nothing is stored on a 401"
    );
    let (code, out, err) = cli.run(&["login", "--profile", "work"], Some(&format!("{GOOD}\n")));
    assert_eq!(code, 0, "{out}{err}");
    assert!(
        out.contains("laptop") && out.contains("profile `work`"),
        "{out}"
    );

    let (code, out, _) = cli.run(&["profile", "use", "work"], None);
    assert_eq!(code, 0, "{out}");
    let (code, out, _) = cli.run(&["whoami", "--output", "json"], None);
    assert_eq!(code, 0);
    assert!(out.contains("\"auth_mode\":\"api_key\""), "{out}");

    // Keys.
    let (code, out, _) = cli.run(&["keys", "list", "--output", "json"], None);
    assert_eq!(code, 0);
    assert!(out.contains("laptop"), "{out}");
    let (code, out, err) = cli.run(&["keys", "create", "--name", "ci", "--scope", "*"], None);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), MINTED, "table output is the plaintext key only");
    let (code, _, _) = cli.run(
        &["keys", "revoke", "22222222-2222-2222-2222-222222222222"],
        None,
    );
    assert_eq!(code, 0);
    let (code, _, _) = cli.run(
        &["keys", "revoke", "33333333-3333-3333-3333-333333333333"],
        None,
    );
    assert_eq!(code, 5, "an unknown key ⇒ 404 ⇒ exit 5");
    let (code, _, err) = cli.run(&["--api-key", NO_SCOPE, "keys", "list"], None);
    assert_eq!(code, 4, "403 ⇒ exit 4: {err}");
    let (code, _, _) = cli.run(&["--api-key", REVOKED, "whoami"], None);
    assert_eq!(code, 3, "a revoked key ⇒ exit 3");

    // The rest of the surface.
    let (code, out, _) = cli.run(&["completions", "bash"], None);
    assert_eq!(code, 0);
    assert!(out.contains("complete"), "{out}");
    let (code, out, _) = cli.run(&["--version"], None);
    assert_eq!(code, 0);
    assert!(out.starts_with("app "), "{out}");
    let (code, out, _) = cli.run(&["profile", "list", "--output", "json"], None);
    assert_eq!(code, 0);
    assert!(out.contains("\"work\""), "{out}");
}
