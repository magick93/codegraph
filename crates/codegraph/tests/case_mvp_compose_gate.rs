//! The epic #872 MVP gate (issue #878, C6): the generated support app runs
//! the refund-desk case end to end under its `dockerCompose` deployment.
//!
//! ```text
//! cargo test -p codegraph --test case_mvp_compose_gate -- --ignored --nocapture
//! ```
//!
//! 1. Generate the support application (`support.{mox,ddd,evt,actor,dmn,
//!    cmmn}` + `support.deploy`, whose `local` deployment targets
//!    `dockerCompose`) with the current generators; the run must emit
//!    `docker-compose.yml`.
//! 2. `docker compose up` the generated file: the Supabase Postgres service
//!    (with `pgmq`) and the app service running the case engine in-host.
//! 3. Drive the five MVP steps over HTTP:
//!    1. raise a ticket (`POST /support/ticket`) and start its refund desk —
//!       **through the C2 start route** (`POST /cases/RefundDesk`, the
//!       ticket seeded as the case file): NO IR wires an entity create to a
//!       case start (recorded upstream gap — `support.cmmn`'s
//!       `entry on ticket.create` is a CASE-FILE create, which the seed is);
//!    2. read the Agent persona's worklist — `ReviewTicket`;
//!    3. complete the work: `ReviewTicket` (claim/start/complete) →
//!       `AssessRefund` (activated, dispatched: the bound `raiseRefund`
//!       operation runs) → `AssessAuthority` (activated, the `.dmn` decision
//!       evaluated by dsntk: "approved at the desk");
//!    4. `RefundApproved` (the `RefundSettled` milestone's emission) is in
//!       pgmq — `events_refunds`, the `refunds` channel's queue;
//!    5. the history route shows an actor on EVERY step.
//!
//! **Modes.** Compose mode runs under `CI` (the `test-ops-integration`
//! lane, where a Docker daemon is REQUIRED — none fails the gate, never a
//! vacuous green) or with `CASE_MVP_COMPOSE=1`: `up --wait db` on the
//! GENERATED file (unique project name per run, `down -v` on every exit
//! path), the band applied over a scratch database inside it, then `up
//! --wait api` with a gate override running the host-built binary in
//! `ubuntu:24.04` (the fixture's path dependencies are outside the Docker
//! build context, and a cold in-image release build does not fit the lane).
//! That override is only sound when the host's glibc is not newer than the
//! image's — true on the ubuntu-24.04 runner, not on an arbitrary dev box —
//! so everywhere else the SAME drive runs in local mode: the app booted on
//! the host over a scratch Postgres with the pgmq stand-in. Both modes serve
//! through the `app_user` pool (`APP_DATABASE_URL`), as the generated
//! compose file wires it. The output says which mode ran.
//!
//! **Personas (issue #922).** The drive runs as JWT sessions, exactly what
//! GoTrue hands a logged-in user: an HS256 token over the deployment's
//! `SUPABASE_JWT_SECRET` (`aud = authenticated`), whose `sub` is an
//! `auth.users` row holding a BaseJump membership in the organization. The
//! app verifies the signature itself and resolves the org + role through
//! `public.resolve_jwt_context`, so GoTrue's only part — issuing the token —
//! is played by the gate. `[rbac.role_actors]` maps the BaseJump `owner`
//! role to the `Agent` actor (who performs `triage` and holds `RaiseRefund`)
//! and `member` to `Customer`. The Agent persona drives every step; the
//! Customer persona's `complete` on `ReviewTicket` must answer 403 (it
//! performs no case role). On a database without Supabase's `auth` schema
//! (local mode over plain Postgres) a minimal `auth.users` + BaseJump
//! stand-in is installed before the band; the Supabase image (compose mode)
//! carries the real ones.

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

mod case_runtime_support;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use codegraph_ops::pg::PgTarget;
use serde_json::{Value, json};
use test_framework::axum_server;
use test_framework::pgmq::{apply_pgmq_band, scalar};
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::free_port;

const JWT_SECRET: &str = "case-mvp-gate-secret-0123456789abcdef";
/// The `app_user` password the generated band's `CREATE ROLE` sets (the
/// ops harness pins the same value).
const APP_USER_PASSWORD: &str = "app_user_pass";

/// The organization the personas belong to (the API-key org the shared
/// gate recipe provisions).
const ORG: &str = "00000000-0000-0000-0000-000000000001";
/// The Agent persona (BaseJump `owner` → `Agent`).
const AGENT_USER: &str = "00000000-0000-0000-0000-00000000a9e1";
/// The Customer persona (BaseJump `member` → `Customer`).
const CUSTOMER_USER: &str = "00000000-0000-0000-0000-00000000c057";

/// Appended to the fixture's `domains.toml`.
const RBAC_PERSONAS: &str = "
[rbac.role_actors]
owner = [\"Agent\"]
member = [\"Customer\"]
";

/// `auth.users` + BaseJump, the minimum the JWT identity resolution reads —
/// only where the band left no BaseJump. That is plain Postgres (no `pg_tle`),
/// and also a scratch database inside the Supabase container: the image
/// builds `auth` only in its `postgres` database, so BaseJump's install has
/// no `auth.users` to reference. Applied AFTER the band (see
/// [`prepare_database`]).
const PERSONA_STAND_IN: &str = r"
DO $outer$ BEGIN
  CREATE SCHEMA IF NOT EXISTS auth;
  CREATE TABLE IF NOT EXISTS auth.users (id uuid PRIMARY KEY, email text);
  CREATE SCHEMA IF NOT EXISTS basejump;
  IF to_regtype('basejump.account_role') IS NULL THEN
    CREATE TYPE basejump.account_role AS ENUM ('owner', 'member');
  END IF;
  CREATE TABLE IF NOT EXISTS basejump.accounts (
    id uuid PRIMARY KEY,
    name text,
    slug text,
    personal_account boolean NOT NULL DEFAULT false,
    primary_owner_user_id uuid,
    created_at timestamptz NOT NULL DEFAULT now()
  );
  CREATE TABLE IF NOT EXISTS basejump.account_user (
    account_id uuid NOT NULL REFERENCES basejump.accounts (id),
    user_id uuid NOT NULL REFERENCES auth.users (id),
    account_role basejump.account_role NOT NULL,
    PRIMARY KEY (account_id, user_id)
  );
END $outer$;
-- The band's own role reads these (`0002`'s SECURITY DEFINER readers and its
-- grants to app_user); on the Supabase image that role is not a superuser.
ALTER SCHEMA auth OWNER TO {owner};
ALTER TABLE auth.users OWNER TO {owner};
ALTER SCHEMA basejump OWNER TO {owner};
ALTER TYPE basejump.account_role OWNER TO {owner};
ALTER TABLE basejump.accounts OWNER TO {owner};
ALTER TABLE basejump.account_user OWNER TO {owner};
";

/// The persona users, the team account, and their memberships (idempotent).
fn persona_sql() -> String {
    format!(
        "INSERT INTO auth.users (id, email) VALUES \
           ('{AGENT_USER}', 'agent@case-mvp.test'), \
           ('{CUSTOMER_USER}', 'customer@case-mvp.test') \
         ON CONFLICT (id) DO NOTHING; \
         INSERT INTO basejump.accounts (id, name, slug, personal_account, primary_owner_user_id) \
           VALUES ('{ORG}', 'Case MVP', 'case-mvp', false, '{AGENT_USER}') \
         ON CONFLICT (id) DO NOTHING; \
         INSERT INTO basejump.account_user (account_id, user_id, account_role) VALUES \
           ('{ORG}', '{AGENT_USER}', 'owner'), \
           ('{ORG}', '{CUSTOMER_USER}', 'member') \
         ON CONFLICT (account_id, user_id) DO NOTHING;"
    )
}

/// The two persona sessions' bearer tokens.
struct Personas {
    agent: String,
    customer: String,
}

impl Personas {
    fn mint() -> Self {
        Self {
            agent: mint_jwt(AGENT_USER),
            customer: mint_jwt(CUSTOMER_USER),
        }
    }
}

fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize]));
        }
    }
    out
}

fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.iter().map(|b| b ^ byte).collect::<Vec<u8>>();
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(message);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// A GoTrue-shaped access token for `user` (HS256 over the gate's secret).
fn mint_jwt(user: &str) -> String {
    let exp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.as_secs())
        .unwrap_or_default()
        + 3600;
    let header = base64url(br#"{"alg":"HS256","typ":"JWT"}"#);
    let claims = base64url(
        json!({ "sub": user, "aud": "authenticated", "role": "authenticated", "exp": exp })
            .to_string()
            .as_bytes(),
    );
    let signing_input = format!("{header}.{claims}");
    let signature = base64url(&hmac_sha256(
        JWT_SECRET.as_bytes(),
        signing_input.as_bytes(),
    ));
    format!("{signing_input}.{signature}")
}

/// The band, then — when it left no BaseJump — the stand-in and a re-apply of
/// the band files that read BaseJump, then the personas.
///
/// The ORDER matters: `0001_basejump_install.sql` drops the `basejump`
/// schema before installing the real one through `pg_tle`, so a stand-in
/// installed first would be dropped; and `0002`/`0004` create their BaseJump
/// readers (`resolve_user_org`, the role functions) only when the tables
/// exist, so they are re-applied over the stand-in.
async fn prepare_database(db: &GateDb, scratch: &PgTarget, app: &Path) -> Result<(), String> {
    apply_pgmq_band(db, scratch, app).await?;
    let basejump = scalar(
        scratch,
        "SELECT coalesce(to_regclass('basejump.account_user')::text, '');",
    )
    .await?;
    if basejump.is_empty() {
        db.exec_as_admin(&PERSONA_STAND_IN.replace("{owner}", &format!("\"{}\"", scratch.user)))
            .await?;
        let mut readers: Vec<PathBuf> = fs::read_dir(app.join("migrations"))
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or_default();
                name.ends_with(".sql")
                    && !name.contains("basejump_install")
                    && fs::read_to_string(path).is_ok_and(|sql| sql.contains("basejump."))
            })
            .collect();
        readers.sort();
        for path in readers {
            let sql = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            codegraph_ops::db::psql_exec(scratch, &sql)
                .await
                .map_err(|e| format!("re-applying {}: {e}", path.display()))?;
        }
    }
    db.exec_as_admin(&persona_sql()).await
}

#[test]
fn the_minted_token_is_rfc7519_hs256() {
    // RFC 4231 test case 2 pins the HMAC.
    assert_eq!(
        base64url(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        base64url(&[
            0x5b, 0xdc, 0xc1, 0x46, 0xbf, 0x60, 0x75, 0x4e, 0x6a, 0x04, 0x24, 0x26, 0x08, 0x95,
            0x75, 0xc7, 0x5a, 0x00, 0x3f, 0x08, 0x9d, 0x27, 0x39, 0x83, 0x9d, 0xec, 0x58, 0xb9,
            0x64, 0xec, 0x38, 0x43
        ])
    );
    assert_eq!(base64url(b"f"), "Zg");
    assert_eq!(base64url(b"fo"), "Zm8");
    assert_eq!(base64url(b"foo"), "Zm9v");
    assert_eq!(mint_jwt(AGENT_USER).split('.').count(), 3);
}

/// A compose project name unique to this run (two runs on one daemon never
/// share containers or volumes).
fn compose_project() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    format!("codegraph-case-mvp-{}-{nanos}", std::process::id())
}

/// `docker compose … down -v` on drop — every exit path tears the project
/// down, `up db` failures and panics included.
struct ComposeTeardown {
    app: PathBuf,
    project: String,
    files: Vec<PathBuf>,
    env: Vec<(&'static str, String)>,
}

/// The image the gate override runs the host-built binary in.
const GATE_APP_IMAGE: &str = "ubuntu:24.04";

impl Drop for ComposeTeardown {
    fn drop(&mut self) {
        let files: Vec<&Path> = self.files.iter().map(PathBuf::as_path).collect();
        // On CI also give the disk back (the #842 ceiling): `--rmi local`
        // drops images compose built itself, and the pulled gate image is
        // removed explicitly. The Supabase image stays — the job's own
        // service container runs it.
        let on_ci = std::env::var_os("CI").is_some();
        let down: &[&str] = if on_ci {
            &["down", "-v", "--rmi", "local"]
        } else {
            &["down", "-v"]
        };
        if let Err(error) = compose(&self.app, &self.project, &files, down, &self.env) {
            eprintln!("gate: compose teardown failed: {error}");
        }
        if on_ci {
            match Command::new("docker")
                .args(["image", "rm", GATE_APP_IMAGE])
                .output()
            {
                Ok(out) if out.status.success() => {}
                Ok(out) => eprintln!(
                    "gate: removing {GATE_APP_IMAGE} failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                ),
                Err(error) => eprintln!("gate: removing {GATE_APP_IMAGE} failed: {error}"),
            }
        }
    }
}

fn gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/case-mvp-gate")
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

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

/// The workspace default profile with path deps (the compile gate's recipe).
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
    let body: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let path = dir.join("profiles.toml");
    fs::write(&path, body.join("\n")).unwrap();
    path
}

fn find(output: &Path, name: &str) -> Option<PathBuf> {
    let mut stack = vec![output.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "target") {
                    continue;
                }
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                return Some(path);
            }
        }
    }
    None
}

/// Generate the support app; returns the app root (where the compose file
/// lands).
async fn generate() -> PathBuf {
    let fixture = tempfile::tempdir().expect("fixture tempdir");
    let root = fixture.path();
    for file in [
        "support.mox",
        "support.ddd",
        "support.evt",
        "support.actor",
        "support.dmn",
        "support.cmmn",
        "support.deploy",
        "domains.toml",
    ] {
        fs::copy(fixture_dir().join(file), root.join(file)).unwrap();
    }
    fs::create_dir_all(root.join("tables")).unwrap();
    fs::copy(
        fixture_dir().join("tables/refund-authority.md"),
        root.join("tables/refund-authority.md"),
    )
    .unwrap();
    case_runtime_support::patch_support_only_for_generation(root);
    // The JWT personas' BaseJump roles → the policy's actors (issue #922).
    let config = root.join("domains.toml");
    let mut text = fs::read_to_string(&config).unwrap();
    text.push_str(RBAC_PERSONAS);
    fs::write(&config, text).unwrap();
    let profiles = write_profiles(root);
    let output = gate_app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    fs::create_dir_all(&output).unwrap();
    codegraph::driver::run(codegraph::driver::RunArgs {
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output: &output,
        extension_points_path: None,
        integration_manifests: &[],
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(profiles),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &[root.join("support.mox")],
        actor_files: &[],
        rosetta_files: &[],
        ddd_files: &[root.join("support.ddd")],
        evt_files: &[root.join("support.evt")],
        deploy_files: &[root.join("support.deploy")],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
    })
    .await
    .expect("generation over the support MVP fixture must succeed");
    let compose = find(&output, "docker-compose.yml")
        .expect("the dockerCompose deployment emits docker-compose.yml");
    let app = compose
        .parent()
        .expect("compose file has a parent")
        .to_path_buf();
    let manifest = app.join("Cargo.toml");
    let text = fs::read_to_string(&manifest).unwrap();
    if !text.contains("[workspace]") {
        fs::write(&manifest, format!("{text}\n[workspace]\n")).unwrap();
    }
    app
}

fn docker_usable() -> bool {
    Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
        && Command::new("docker")
            .args(["compose", "version"])
            .output()
            .map(|out| out.status.success())
            .unwrap_or(false)
}

fn compose(
    app: &Path,
    project: &str,
    files: &[&Path],
    args: &[&str],
    env: &[(&str, String)],
) -> Result<(), String> {
    let mut cmd = Command::new("docker");
    cmd.current_dir(app).arg("compose").args(["-p", project]);
    for file in files {
        cmd.arg("-f").arg(file);
    }
    cmd.args(args);
    for (key, value) in env {
        cmd.env(key, value);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("spawn docker compose: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "docker compose {args:?} failed ({}):\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(())
}

/// One HTTP call through curl: `(status, json body)`.
fn http(method: &str, url: &str, key: &str, body: Option<&Value>) -> Result<(u16, Value), String> {
    let mut cmd = Command::new("curl");
    cmd.args([
        "-s",
        "--max-time",
        "30",
        "-X",
        method,
        "-w",
        "\n%{http_code}",
    ])
    .arg("-H")
    .arg(format!("Authorization: Bearer {key}"));
    if let Some(body) = body {
        cmd.args(["-H", "Content-Type: application/json", "--data"])
            .arg(body.to_string());
    }
    cmd.arg(url);
    let out = cmd.output().map_err(|e| format!("spawn curl: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let (body, status) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    let status: u16 = status
        .trim()
        .parse()
        .map_err(|_| format!("{method} {url}: no status in `{text}`"))?;
    let json = serde_json::from_str(body).unwrap_or(Value::String(body.to_string()));
    Ok((status, json))
}

fn expect(
    method: &str,
    url: &str,
    key: &str,
    body: Option<&Value>,
    want: u16,
) -> Result<Value, String> {
    let (status, json) = http(method, url, key, body)?;
    if status != want {
        return Err(format!(
            "{method} {url}: expected {want}, got {status}: {json}"
        ));
    }
    Ok(json)
}

fn item<'a>(case: &'a Value, name: &str) -> Option<&'a Value> {
    case["data"]["items"]
        .as_array()?
        .iter()
        .find(|item| item["item"] == name)
}

fn item_state(case: &Value, name: &str) -> String {
    item(case, name)
        .and_then(|item| item["state"].as_str())
        .unwrap_or("<absent>")
        .to_string()
}

/// Poll the case until `done` holds (the dispatcher runs every 2 s).
async fn wait_case(
    url: &str,
    key: &str,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Result<Value, String> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        let case = expect("GET", url, key, None, 200)?;
        if done(&case) {
            return Ok(case);
        }
        if Instant::now() >= deadline {
            return Err(format!("timed out waiting for {what}; case = {case:#}"));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// Activate every `Enabled` stage on the way (an un-annotated stage waits
/// for its manual activation, CMMN `manualStart`).
fn activate_enabled_stages(case_url: &str, key: &str, case: &Value) -> Result<(), String> {
    for item in case["data"]["items"].as_array().into_iter().flatten() {
        if item["kind"] == "stage" && item["state"] == "Enabled" {
            let name = item["item"].as_str().unwrap_or_default();
            expect(
                "POST",
                &format!("{case_url}/items/{name}/activate"),
                key,
                None,
                200,
            )?;
            println!("gate: activated stage {name}");
        }
    }
    Ok(())
}

/// The generated `cases::events::start_instance_id` (issue #910), mirrored:
/// the id the consumer starts `case` under for the aggregate `aggregate_id`.
/// The live events gate pins the generated function itself.
fn start_instance_id(case: &str, aggregate_id: &str) -> String {
    fn fnv(bytes: &[u8]) -> u64 {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        hash
    }
    let key = format!("case-start:{case}:{aggregate_id}");
    let high = fnv(key.as_bytes());
    let low = fnv(format!("{key}:low").as_bytes());
    uuid::Builder::from_u128((u128::from(high) << 64) | u128::from(low))
        .with_version(uuid::Version::Custom)
        .with_variant(uuid::Variant::RFC4122)
        .into_uuid()
        .to_string()
}

/// Poll for the RefundDesk started by `ticket_id`'s creation (issue #910);
/// returns its id and view.
async fn wait_started_case(
    api: &str,
    key: &str,
    ticket_id: &str,
) -> Result<(String, Value), String> {
    let id = start_instance_id("RefundDesk", ticket_id);
    let url = format!("{api}/cases/RefundDesk/{id}");
    for _ in 0..60 {
        let (status, case) = http("GET", &url, key, None)?;
        if status == 200 {
            if case["data"]["case_file"]["ticket"]["id"] != ticket_id {
                return Err(format!(
                    "the started case does not hold the ticket: {case:#}"
                ));
            }
            return Ok((id, case));
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    Err(format!(
        "no RefundDesk {id} started for ticket {ticket_id} within 30s"
    ))
}

/// The five MVP steps over HTTP.
async fn drive(base: &str, personas: &Personas, db: &PgTarget) -> Result<(), String> {
    let key = personas.agent.as_str();
    let api = format!("{base}/api/v1");
    // ── 1. Raise a ticket — which starts its refund desk ─────────────────────
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let ticket_no = uuid::Uuid::from_u128(nanos).to_string();
    let created = expect(
        "POST",
        &format!("{api}/support/ticket"),
        key,
        Some(&json!({
            "ticket_no": ticket_no,
            "title": "Broken kettle",
            "internal": false,
            "refund_cents": 1200,
            "state": "Open",
        })),
        201,
    )?;
    let ticket_id = created["data"]["id"]
        .as_str()
        .ok_or_else(|| format!("ticket create returned no id: {created}"))?
        .to_string();
    println!("gate: step 1 — raised ticket {ticket_id}");
    // `start on ticket.create` (issue #910): the ticket's create transaction
    // enqueued the start; the case plane's consumer starts ONE RefundDesk
    // holding the ticket by identity — no start route is called.
    let (case_id, _) = wait_started_case(&api, key, &ticket_id).await?;
    let case_url = format!("{api}/cases/RefundDesk/{case_id}");
    println!("gate: step 1 — RefundDesk {case_id} started by the ticket's creation");
    // The host supplies the rest of the case file (the consumer seeds the
    // aggregate's STORED features only; `needsRefund` is derived).
    for (item, value) in [
        (
            "ticket",
            json!({
                "id": ticket_id,
                "ticketNo": ticket_no,
                "title": "Broken kettle",
                "internal": false,
                "refundCents": 1200,
                "state": "Open",
                "needsRefund": true,
            }),
        ),
        (
            "helper",
            json!({ "userId": "agent-1", "name": "Ari", "active": true }),
        ),
        ("requested_cents", json!(1200)),
    ] {
        expect(
            "PUT",
            &format!("{case_url}/case-file/{item}"),
            key,
            Some(&value),
            200,
        )?;
    }
    let started = expect("GET", &case_url, key, None, 200)?;
    activate_enabled_stages(&case_url, key, &started)?;

    // ── 2. The Agent persona's worklist ──────────────────────────────────────
    let worklist = expect("GET", &format!("{api}/cases/worklist"), key, None, 200)?;
    let review = worklist["data"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["case_id"] == case_id.as_str() && row["item"] == "ReviewTicket")
        .ok_or_else(|| format!("ReviewTicket not on the worklist: {worklist:#}"))?;
    println!(
        "gate: step 2 — worklist carries ReviewTicket ({}, performer {})",
        review["state"], review["performer"]
    );

    // The Customer persona performs no case role: its worklist does not
    // carry the task and completing it is denied by the case gate.
    let theirs = expect(
        "GET",
        &format!("{api}/cases/worklist"),
        &personas.customer,
        None,
        200,
    )?;
    if theirs.to_string().contains(case_id.as_str()) {
        return Err(format!("the Customer persona sees the case: {theirs:#}"));
    }
    let denied = expect(
        "POST",
        &format!("{case_url}/items/ReviewTicket/complete"),
        &personas.customer,
        None,
        403,
    )?;
    println!("gate: step 2 — the Customer persona is denied `complete`: {denied}");

    // ── 3. Complete the work ─────────────────────────────────────────────────
    for action in ["claim", "start", "complete"] {
        expect(
            "POST",
            &format!("{case_url}/items/ReviewTicket/{action}"),
            key,
            None,
            200,
        )?;
    }
    println!("gate: step 3 — ReviewTicket claimed, started, completed");
    let case = wait_case(&case_url, key, "AssessRefund to be enabled", |case| {
        matches!(
            item_state(case, "AssessRefund").as_str(),
            "Enabled" | "Active"
        )
    })
    .await?;
    if item_state(&case, "AssessRefund") == "Enabled" {
        expect(
            "POST",
            &format!("{case_url}/items/AssessRefund/activate"),
            key,
            None,
            200,
        )?;
    }
    let case = wait_case(
        &case_url,
        key,
        "AssessRefund (raiseRefund) to complete",
        |case| {
            matches!(
                item_state(case, "AssessRefund").as_str(),
                "Completed" | "Failed"
            )
        },
    )
    .await?;
    if item_state(&case, "AssessRefund") != "Completed" {
        return Err(format!("AssessRefund did not complete: {case:#}"));
    }
    println!("gate: step 3 — AssessRefund completed (raiseRefund ran through the dispatcher)");
    let case = wait_case(&case_url, key, "AssessAuthority to be enabled", |case| {
        matches!(
            item_state(case, "AssessAuthority").as_str(),
            "Enabled" | "Active" | "Completed"
        )
    })
    .await?;
    if item_state(&case, "AssessAuthority") == "Enabled" {
        expect(
            "POST",
            &format!("{case_url}/items/AssessAuthority/activate"),
            key,
            None,
            200,
        )?;
    }
    let case = wait_case(
        &case_url,
        key,
        "AssessAuthority (dsntk) to complete",
        |case| {
            matches!(
                item_state(case, "AssessAuthority").as_str(),
                "Completed" | "Failed"
            )
        },
    )
    .await?;
    if item_state(&case, "AssessAuthority") != "Completed" {
        return Err(format!("AssessAuthority did not complete: {case:#}"));
    }
    let assessment = &case["data"]["case_file"]["assessment"];
    if !assessment.to_string().contains("approved at the desk") {
        return Err(format!(
            "the decision's assessment is not on file: {case:#}"
        ));
    }
    println!("gate: step 3 — AssessAuthority evaluated by dsntk: {assessment}");

    // ── 4. RefundApproved in pgmq ────────────────────────────────────────────
    let count = scalar(
        db,
        &format!(
            "SELECT count(*) FROM pgmq.q_events_refunds \
              WHERE message->>'event' = 'RefundApproved' \
                AND message::text LIKE '%{case_id}%';"
        ),
    )
    .await?;
    if count != "1" {
        let all = scalar(
            db,
            "SELECT coalesce(string_agg(message::text, E'\\n'), '') FROM pgmq.q_events_refunds;",
        )
        .await
        .unwrap_or_default();
        return Err(format!(
            "expected exactly one RefundApproved for {case_id} on events_refunds, got {count}:\n{all}"
        ));
    }
    println!("gate: step 4 — RefundApproved is on pgmq events_refunds");

    // ── 5. The history shows the actor on every step ─────────────────────────
    let history = expect("GET", &format!("{case_url}/history"), key, None, 200)?;
    let rows = history["data"]
        .as_array()
        .ok_or_else(|| format!("history has no rows: {history}"))?;
    if rows.is_empty() {
        return Err("the history is empty".to_string());
    }
    let unattributed: Vec<&Value> = rows
        .iter()
        .filter(|row| row["actor"].as_str().is_none_or(str::is_empty))
        .collect();
    if !unattributed.is_empty() {
        return Err(format!(
            "{} of {} history rows carry no actor: {unattributed:#?}",
            unattributed.len(),
            rows.len()
        ));
    }
    println!(
        "gate: step 5 — all {} history rows carry an actor",
        rows.len()
    );
    Ok(())
}

#[tokio::test]
#[ignore = "live MVP gate: needs Postgres (or a Docker daemon) and a cargo build of the generated app"]
async fn the_support_case_mvp_runs_under_docker_compose() {
    // Mode choice: compose only where the image's userland matches the host
    // build — CI (ubuntu-24.04 runner, ubuntu:24.04 image) or an explicit
    // `CASE_MVP_COMPOSE=1`. A local host with a newer glibc would hand the
    // container a binary it cannot load, so everywhere else runs the SAME
    // drive in local mode.
    let on_ci = std::env::var_os("CI").is_some();
    let forced = std::env::var("CASE_MVP_COMPOSE").is_ok_and(|value| value == "1");
    let use_compose = on_ci || forced;
    if use_compose {
        assert!(
            docker_usable(),
            "the MVP gate runs under docker compose here (CI or CASE_MVP_COMPOSE=1), \
             but no Docker daemon is reachable"
        );
    }
    let app = generate().await;
    fs::create_dir_all(logs_dir()).unwrap();
    let bin = match axum_server::build_app(
        &app.join("Cargo.toml"),
        &app,
        &gate_target_dir(),
        &logs_dir(),
        "app",
    ) {
        Ok(bin) => bin,
        Err(error) => {
            gate_reset::reclaim_build_cache_on_ci(&gate_target_dir());
            panic!("the generated support app builds: {error}");
        }
    };

    let result = if use_compose {
        run_compose(&app, &bin).await
    } else {
        run_local(&app, &bin).await
    };
    gate_reset::reclaim_build_cache_on_ci(&gate_target_dir());
    if let Err(error) = result {
        panic!("case MVP gate failed: {error}");
    }
}

/// Compose mode: the generated `docker-compose.yml` brings up the Supabase
/// Postgres service; the band is applied over a scratch database inside it
/// (the shared gate recipe), then the app service boots the host-built
/// binary.
async fn run_compose(app: &Path, bin: &Path) -> Result<(), String> {
    println!("gate: MODE = docker compose");
    let project = compose_project();
    let compose_file = app.join("docker-compose.yml");
    let override_file = gate_root().join("docker-compose.gate.yml");
    let db_port = free_port();
    let app_port = free_port();
    let env = vec![
        ("DB_PORT", db_port.to_string()),
        ("APP_PORT", app_port.to_string()),
        ("SUPABASE_JWT_SECRET", JWT_SECRET.to_string()),
        ("POSTGRES_PASSWORD", "postgres".to_string()),
        ("APP_USER_PASSWORD", APP_USER_PASSWORD.to_string()),
    ];
    // Armed BEFORE the first `up`: a failing `up db` still tears down.
    let _teardown = ComposeTeardown {
        app: app.to_path_buf(),
        project: project.clone(),
        files: vec![compose_file.clone()],
        env: env.clone(),
    };
    compose(
        app,
        &project,
        &[&compose_file],
        &["up", "-d", "--wait", "db"],
        &env,
    )?;
    let base = PgTarget::from_url(&format!(
        "postgres://postgres:postgres@127.0.0.1:{db_port}/postgres"
    ))
    .map_err(|e| e.to_string())?;
    let db = GateDb::create(base).await?;
    let result = async {
        db.apply_prelude().await?;
        let scratch = PgTarget::from_url(&db.url()).map_err(|e| e.to_string())?;
        prepare_database(&db, &scratch, app).await?;
        let personas = Personas::mint();
        fs::write(
            &override_file,
            format!(
                "# Gate override (case_mvp_compose_gate): the app service runs the\n\
                 # host-built binary over the scratch database the gate prepared.\n\
                 # The host CA bundle stands in for the Dockerfile's ca-certificates:\n\
                 # reqwest 0.13 verifies against the system roots and refuses to\n\
                 # build its client without any.\n\
                 services:\n  api:\n    build: !reset null\n    image: {GATE_APP_IMAGE}\n    \
                 command: [\"/app/app\"]\n    volumes:\n      - \"{}:/app/app:ro\"\n      \
                 - \"{}:/app/migrations:ro\"\n      \
                 - \"/etc/ssl/certs/ca-certificates.crt:/etc/ssl/certs/ca-certificates.crt:ro\"\n    environment:\n      \
                 DATABASE_URL: postgres://postgres:postgres@db:5432/{db}\n      \
                 APP_DATABASE_URL: postgres://app_user:{APP_USER_PASSWORD}@db:5432/{db}\n",
                bin.display(),
                app.join("migrations").display(),
                db = scratch.db
            ),
        )
        .map_err(|e| e.to_string())?;
        let up = compose(
            app,
            &project,
            &[&compose_file, &override_file],
            &["up", "-d", "--wait", "api"],
            &env,
        );
        let result = match up {
            Ok(()) => drive(&format!("http://127.0.0.1:{app_port}"), &personas, &scratch).await,
            Err(error) => Err(error),
        };
        if result.is_err() {
            let _ = Command::new("docker")
                .current_dir(app)
                .args(["compose", "-p", &project, "logs", "--no-color", "api"])
                .status();
        }
        result
    }
    .await;
    db.cleanup().await;
    result
}

/// Local mode (no Docker daemon): the same drive against the app booted on
/// the host over a scratch Postgres with the pgmq stand-in.
async fn run_local(app: &Path, bin: &Path) -> Result<(), String> {
    println!(
        "gate: MODE = local (neither CI nor CASE_MVP_COMPOSE=1) — app on the host, scratch Postgres"
    );
    let base = resolve_base_target()
        .await
        .map_err(|e| format!("no usable postgres: {e}"))?;
    if !database_reachable(&base).await {
        return Err("postgres not reachable".to_string());
    }
    let db = GateDb::create(base).await?;
    let result = async {
        db.apply_prelude().await?;
        let db_url = db.url();
        let scratch = PgTarget::from_url(&db_url).map_err(|e| e.to_string())?;
        prepare_database(&db, &scratch, app).await?;
        let personas = Personas::mint();
        // The serving pool is app_user (NOBYPASSRLS), as the generated
        // compose file wires it.
        let app_url = format!(
            "postgres://app_user:{APP_USER_PASSWORD}@{}:{}/{}",
            scratch.host, scratch.port, scratch.db
        );
        let server = axum_server::boot_server(
            bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("APP_DATABASE_URL", app_url.as_str()),
                ("SUPABASE_JWT_SECRET", JWT_SECRET),
                ("APP_NAME", "case-mvp-gate-app"),
            ],
            "case-mvp-gate-app",
            &logs_dir(),
        )
        .await?;
        let result = drive(
            &format!("http://127.0.0.1:{}", server.port),
            &personas,
            &scratch,
        )
        .await;
        drop(server);
        result
    }
    .await;
    db.cleanup().await;
    result
}
