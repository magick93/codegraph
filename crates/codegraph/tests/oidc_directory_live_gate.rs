//! Live gate for issue #1097 (slices S1–S3): a generated app configured with
//! `identity_provider = "oidc"` and `tenancy_provider = "directory"`
//! authenticates a Zitadel-shaped RS256 token end to end.
//!
//! Pipeline: generate the payroll service-ops fixture with the two switches
//! and a `domains.toml [identity]` table → scratch Postgres → migrations →
//! serve a JWKS (the committed test keys, `tests/fixtures/jwt_verify/`) on a
//! local socket → boot the app with `OIDC_JWKS_URL` pointing at it → sign
//! tokens with `openssl` (numeric `sub`, project-id audience, a `kid` the
//! JWKS holds) and call the API with `curl`:
//!
//! * a first request maps the subject to a new app user, who has no
//!   membership yet → 401;
//! * after a membership row is added → `/auth/whoami` 200 with that user and
//!   organization, `/auth/memberships` lists it, an entity list 200;
//! * `X-Organization-Id` naming another org → 403;
//! * a wrong audience, a wrong issuer, an unknown `kid` and an opaque token
//!   → 401.
//!
//! Skips without Postgres, curl or openssl.
//!
//! ```text
//! cargo test -p codegraph --test oidc_directory_live_gate -- --ignored --nocapture
//! ```

#[path = "service_ops_fixture.rs"]
mod fixture;

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use test_framework::axum_server;
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ISSUER: &str = "https://auth.example.test";
const PROJECT: &str = "404445741147226115";
const SUBJECT: &str = "404445741314998275";
const ORG: &str = "b0000000-0000-4000-8000-0000000010b1";
const OTHER_ORG: &str = "40000000-0000-4000-8000-000000001097";

fn gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/oidc-directory-gate")
}

fn keys() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jwt_verify")
}

fn b64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// An RS256 token signed with `tests/fixtures/jwt_verify/<key>.pem`.
fn sign(kid: &str, key: &str, claims: &serde_json::Value) -> String {
    let header = serde_json::json!({ "alg": "RS256", "typ": "JWT", "kid": kid });
    let input = format!(
        "{}.{}",
        b64url(header.to_string().as_bytes()),
        b64url(claims.to_string().as_bytes())
    );
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("input");
    fs::write(&data, &input).unwrap();
    let out = Command::new("openssl")
        .args(["dgst", "-sha256", "-sign"])
        .arg(keys().join(format!("{key}.pem")))
        .arg(&data)
        .output()
        .expect("openssl");
    assert!(
        out.status.success(),
        "openssl: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    format!("{input}.{}", b64url(&out.stdout))
}

fn claims() -> serde_json::Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    serde_json::json!({
        "iss": ISSUER,
        "aud": ["404445742858567683", PROJECT],
        "sub": SUBJECT,
        "iat": now,
        "exp": now + 600,
        "urn:zitadel:iam:org:project:roles": { "owner": { "404445731651387395": "acme.localhost" } }
    })
}

/// Serve the committed JWKS on a local socket; returns its URL.
async fn serve_jwks() -> String {
    let all: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(keys().join("jwks.json")).unwrap()).unwrap();
    let body = serde_json::json!({ "keys": [all["rsa_a"], all["rsa_b"]] }).to_string();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/oauth/v2/keys", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let body = body.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    url
}

/// `curl` a GET; returns (status, body).
fn get(port: u16, path: &str, token: &str, org: Option<&str>) -> (u16, String) {
    let mut cmd = Command::new("curl");
    cmd.args(["-s", "--max-time", "30", "-w", "\n%{http_code}", "-H"])
        .arg(format!("Authorization: Bearer {token}"));
    if let Some(org) = org {
        cmd.args(["-H", &format!("X-Organization-Id: {org}")]);
    }
    let out = cmd
        .arg(format!("http://127.0.0.1:{port}{path}"))
        .output()
        .expect("curl");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, status) = text.rsplit_once('\n').unwrap_or((&text, "0"));
    (status.trim().parse().unwrap_or(0), body.to_string())
}

/// The gate's profile: the workspace default with path deps, gRPC stripped
/// (the `service_ops_hurl_gate` recipe) and the two #1097 switches.
fn write_profiles(dir: &Path) -> PathBuf {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut text = fs::read_to_string(workspace.join("profiles.toml")).unwrap();
    text = text.replace(
        "[profiles.default.meta]\n",
        &format!(
            "[profiles.default.meta]\ndomain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"\n",
            workspace.join("crates/codegraph-type-contracts").display()
        ),
    );
    text = text.replace(
        "[profiles.default.features]\n",
        "[profiles.default.features]\ndependency_strategy = \"path\"\n\
         identity_provider = \"oidc\"\ntenancy_provider = \"directory\"\n",
    );
    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let path = dir.join("profiles.toml");
    fs::write(&path, filtered.join("\n")).unwrap();
    path
}

/// The entity list path, read from the emitted CRUD contract.
fn list_path(output: &Path) -> String {
    let contract = fs::read_dir(output.join("hurl"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with("_payroll_pay_run.hurl"))
        })
        .expect("the pay_run CRUD contract");
    let text = fs::read_to_string(contract).unwrap();
    text.lines()
        .filter_map(|l| l.strip_prefix("GET {{base_url}}"))
        .filter(|p| !p.contains("{{"))
        .min_by_key(|p| p.len())
        .expect("a LIST leg")
        .split('?')
        .next()
        .unwrap()
        .to_string()
}

// Multi-threaded: the test blocks on `curl` while its own JWKS server must
// answer the app's key fetch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "live: generates, builds and boots an app over Postgres"]
async fn oidc_token_authenticates_through_the_directory() {
    // `openssl` has no `--version` flag, so probe it with `version`.
    let openssl = Command::new("openssl")
        .arg("version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !have_tool("curl") || !openssl {
        println!("skipping: curl and openssl are required");
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        println!("skipping: no usable postgres");
        return;
    };
    if !database_reachable(&base).await {
        println!("skipping: postgres not reachable");
        return;
    }

    // 1. Generate with the two switches and an [identity] table.
    let fixture = fixture::write_fixture_in("oidc_directory_gate", fixture::PAYROLL_DDD);
    let mut domains = fs::read_to_string(&fixture.config).unwrap();
    domains.push_str(&format!(
        "\n[identity]\npreset = \"zitadel\"\nissuer = \"{ISSUER}\"\naudience = [\"{PROJECT}\"]\n"
    ));
    fs::write(&fixture.config, domains).unwrap();
    let output = gate_root().join("app");
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    let profiles = write_profiles(fixture.config.parent().unwrap());
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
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
    .expect("generation with oidc x directory");
    let migrations = output.join("migrations");
    assert!(migrations.join("0017_identity.sql").exists());
    assert!(migrations.join("0018_tenancy_directory.sql").exists());
    let list = list_path(&output);

    // 2. Scratch database.
    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    let staged = stage_migrations(&scratch, &migrations).await;
    db.apply_migrations(staged.as_ref().map_or(migrations.as_path(), |d| d.path()))
        .await
        .expect("migrations");

    let result = async {
        // 3. Boot with the JWKS override.
        let jwks_url = serve_jwks().await;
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
                (
                    "SUPABASE_JWT_SECRET",
                    "oidc-gate-unused-secret-0123456789abcdef",
                ),
                ("OIDC_JWKS_URL", jwks_url.as_str()),
                ("APP_NAME", "oidc-directory-gate-app"),
            ],
            "oidc-directory-gate-app",
            &gate_root().join("logs"),
        )
        .await?;
        let port = server.port;
        let token = sign("rsa_b", "rsa_b", &claims());

        // 4. First sight: a new app user with no membership.
        let (status, body) = get(port, "/api/v1/auth/whoami", &token, None);
        assert_eq!(status, 401, "no membership yet: {body}");
        let user = codegraph_ops::db::psql_query(
            &scratch,
            &format!(
                "SELECT user_id FROM platform.user_identity \
                 WHERE issuer = '{ISSUER}' AND subject = '{SUBJECT}'"
            ),
        )
        .await
        .map_err(|e| format!("identity row: {e}"))?;
        let user = user.trim().to_string();
        assert_eq!(user.len(), 36, "a UUID was minted for the subject: {user}");

        // 5. Add the membership: the token now resolves.
        db.exec_as_admin(&format!(
            "INSERT INTO platform.tenant (id, name) VALUES ('{ORG}', 'Acme'); \
             INSERT INTO platform.tenant_membership (tenant_id, user_id, role) \
             VALUES ('{ORG}', '{user}', 'owner');"
        ))
        .await?;
        let (status, body) = get(port, "/api/v1/auth/whoami", &token, None);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains(&format!("\"user_id\":\"{user}\"")), "{body}");
        assert!(
            body.contains(&format!("\"organization_id\":\"{ORG}\"")),
            "{body}"
        );
        assert!(body.contains("\"role\":\"owner\""), "{body}");
        let (status, body) = get(port, "/api/v1/auth/memberships", &token, None);
        assert_eq!(status, 200, "{body}");
        assert!(body.contains(ORG), "{body}");
        let (status, body) = get(port, &list, &token, None);
        assert_eq!(status, 200, "entity list {list}: {body}");
        let (status, body) = get(port, "/api/v1/auth/whoami", &token, Some(ORG));
        assert_eq!(status, 200, "own org by header: {body}");

        // 6. Refusals.
        let (status, body) = get(port, "/api/v1/auth/whoami", &token, Some(OTHER_ORG));
        assert_eq!(status, 403, "another org: {body}");
        let mut wrong_aud = claims();
        wrong_aud["aud"] = serde_json::json!(["someone-else"]);
        let mut wrong_iss = claims();
        wrong_iss["iss"] = serde_json::json!("https://evil.example.test");
        for (label, bad) in [
            ("wrong audience", sign("rsa_b", "rsa_b", &wrong_aud)),
            ("wrong issuer", sign("rsa_b", "rsa_b", &wrong_iss)),
            ("unknown kid", sign("nobody", "rsa_b", &claims())),
            (
                "opaque",
                "eyJhbGciOiJBMjU2R0NNS1ciLCJlbmMiOiJBMjU2R0NNIn0.a.b.c.d".to_string(),
            ),
        ] {
            let (status, body) = get(port, "/api/v1/auth/whoami", &bad, None);
            assert_eq!(status, 401, "{label}: {body}");
        }
        println!("gate: oidc x directory served whoami / memberships / {list} over real HTTP");
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}

/// The generated migrations, with the pgmq setup replaced by a no-op stand-in
/// when the cluster lacks pgmq (the `service_ops_hurl_gate` recipe).
async fn stage_migrations(
    target: &codegraph_ops::pg::PgTarget,
    migrations: &Path,
) -> Option<tempfile::TempDir> {
    let has_pgmq = codegraph_ops::db::psql_query(
        target,
        "SELECT count(*) FROM pg_available_extensions WHERE name = 'pgmq';",
    )
    .await
    .map(|v| v == "1")
    .unwrap_or(false);
    if has_pgmq {
        return None;
    }
    let staged = tempfile::tempdir().expect("stage dir");
    for entry in fs::read_dir(migrations).expect("migrations") {
        let entry = entry.expect("entry");
        let name = entry.file_name();
        let dst = staged.path().join(&name);
        if name.to_string_lossy().contains("pgmq_setup") {
            fs::write(
                &dst,
                "CREATE SCHEMA IF NOT EXISTS pgmq;\n\
                 CREATE OR REPLACE FUNCTION pgmq.create(p_name text) RETURNS void \
                 AS $shim$ BEGIN END $shim$ LANGUAGE plpgsql;\n\
                 CREATE OR REPLACE FUNCTION pgmq.send(p_queue text, p_msg jsonb) RETURNS bigint \
                 AS $shim$ SELECT 1 $shim$ LANGUAGE sql;\n",
            )
            .expect("pgmq stand-in");
        } else {
            fs::copy(entry.path(), &dst).expect("copy migration");
        }
    }
    Some(staged)
}
