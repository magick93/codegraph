//! Live acceptance gate for the #590 service-ops plane: the emitted
//! `hurl/<nn>_payroll_pay_run_actions.hurl` action contract must SERVE —
//! real HTTP against the generated axum app over a scratch Postgres —
//! proving the whole lowering chain: 201 create / 200 wired delegations /
//! 409 wrong-state transition guards / 501 abstract-op seams.
//!
//! Pipeline: generate the pay_run fixture app (the `service_ops_compile_gate`
//! recipe: path deps, gRPC stripped) → scratch DB → migrations → API key →
//! boot the generated server → hurl. Plus a HAND-AUTHORED wrong-state probe
//! on its own row (create → submit 200 → submit replay 403: the op-level
//! `when` transition guard is business semantics applying to every session
//! → approve 200 → approve replay 409: the machine guard, unconditional
//! grant → notify 501 → unknown-id read 404) and a DB-level proof that the
//! submitted row really advanced to `Calculating`, and the lowered
//! statement body's assignment really persisted. The payroll contract has
//! no capability legs (API-key sessions bypass them; it pins no 403 either).
//!
//! The root-guard gate (issue #1107) drives child operations guarded on the
//! parent's state as JWT persona sessions: a member without the capability
//! is refused, the Draft-guarded `add`/`save` land, `remove` (guarded on
//! `Calculated`) is refused until the gate moves the parent to `Calculated`
//! in the database, after which the Draft guards refuse and `remove` lands,
//! with a psql proof that no refused leg wrote a row.
//!
//! The gate parses the CREATE entry and the action-route base out of the
//! EMITTED contract rather than hardcoding them, so wire-key casing or
//! route-segment changes cannot desync the hand-authored legs.
//!
//! Self-contained: skips gracefully without hurl or Postgres (the
//! `rules_guard_api_gate` precedent). Node-free unit tests pin the skip
//! logic and the assertion/extraction surface.
//!
//! ```text
//! cargo test -p codegraph --test service_ops_hurl_gate -- --ignored --nocapture
//! ```

#[path = "service_ops_fixture.rs"]
mod fixture;

// The #694 source reset (shared with the other persistent-dir gates), plus its
// node-free pins — see the module docs for why suffix discovery needs it.
#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::axum_server;
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;

/// The emitted per-entity actions contract for the fixture's pay_run
/// entity (numbered from the generation order; the fixture gained a child
/// entity in WS4, so the number is discovered rather than pinned).
fn actions_path(output: &Path) -> PathBuf {
    let hurl_dir = output.join("hurl");
    std::fs::read_dir(&hurl_dir)
        .ok()
        .and_then(|entries| {
            entries.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
                p.extension().is_some_and(|x| x == "hurl")
                    && p.file_name()
                        .is_some_and(|n| n.to_string_lossy().ends_with("_pay_run_actions.hurl"))
            })
        })
        .unwrap_or_else(|| hurl_dir.join("20_payroll_pay_run_actions.hurl"))
}

fn gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/service-ops-gate")
}

/// The generated app lives in the gate root (NOT a tempdir) so the
/// app-side cargo target cache survives across runs.
fn gate_app_dir() -> PathBuf {
    gate_root().join("app")
}

/// Isolated `CARGO_TARGET_DIR` for the generated-app build — sharing the
/// workspace target dir would deadlock on the workspace cargo lock.
fn gate_target_dir() -> PathBuf {
    gate_root().join("target")
}

fn logs_dir() -> PathBuf {
    gate_root().join("logs")
}

fn skip(msg: &str) {
    println!("skipping: {msg}");
}

/// The minimal `.ifml` shim the gate feeds the driver: policies reach the
/// driver's graph ONLY through `.ifml` `import` statements (Pass ifml) — a
/// `.ddd`-only run leaves the actor policy un-ingested, capability-only ops
/// bind no entity (`bind_entity` step 1 reads `get_capabilities()`), and
/// the `notify` seam emits no route (the dead-surface WARN) — no 501 leg.
/// No IFML framework targets are declared, so NO IFML UI artifacts emit;
/// the shim only carries the policy into the graph.
const POLICY_SHIM_IFML: &str = r#"import "policy.actor";

domain "payroll" { schema "payroll"; }
"#;

/// The gate's cheap prerequisites: hurl runs the contracts over real HTTP.
/// Postgres reachability is the caller's check (async, needs a target).
/// Split from the live test so the node-free unit test can pin the skip
/// logic without mutating PATH.
fn gate_prerequisites(hurl_available: bool) -> Result<(), String> {
    if !hurl_available {
        return Err(
            "hurl is not installed — the service-ops gate runs the emitted \
                    hurl contracts over real HTTP (install: cargo install --locked hurl, \
                    or a GitHub release binary)"
                .to_string(),
        );
    }
    Ok(())
}

/// The fixture profiles: the workspace default with path deps (the gate
/// must build without network) and the gRPC generators stripped (no
/// protoc requirement). Same recipe as `service_ops_compile_gate`, plus
/// `type_contracts_base`: without it the generated domain-types crate pins
/// `codegraph-type-contracts` at this checkout's (unpushed) git rev and
/// the build fetch fails.
fn write_profiles(dir: &Path) -> std::path::PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let workspace_profiles = workspace_root.join("profiles.toml");
    let type_contracts = workspace_root.join("crates/codegraph-type-contracts");
    let mut text = fs::read_to_string(&workspace_profiles).unwrap();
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
    let filtered: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim_start().starts_with("\"grpc_"))
        .collect();
    let path = dir.join("profiles.toml");
    fs::write(&path, filtered.join("\n")).unwrap();
    path
}

/// Run hurl over the given files against the booted server (the
/// `rules_guard_api_gate` recipe, verbatim).
fn run_hurl(port: u16, api_key: &str, files: &[PathBuf]) -> Result<(), String> {
    run_hurl_with(port, api_key, &[], files)
}

/// [`run_hurl`] with extra `--variable name=value` pairs (persona tokens,
/// ids carried between probe files).
fn run_hurl_with(
    port: u16,
    api_key: &str,
    variables: &[(&str, String)],
    files: &[PathBuf],
) -> Result<(), String> {
    let mut cmd = Command::new("hurl");
    cmd.arg("--test")
        .arg("--error-format")
        .arg("long")
        .arg("--variable")
        .arg(format!("base_url=http://127.0.0.1:{port}"))
        .arg("--variable")
        .arg(format!("api_key={api_key}"));
    for (name, value) in variables {
        cmd.arg("--variable").arg(format!("{name}={value}"));
    }
    cmd.args(files);
    let out = cmd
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

/// A no-op pgmq stand-in for plain Postgres targets (the
/// `rules_guard_api_gate` precedent): queue create/send become sinks.
/// Staged over the generated pgmq setup migration when the target cluster
/// lacks the pgmq extension.
const PGMQ_SHIM: &str = "\
-- Test shim: pgmq stand-in (no extension available).
CREATE SCHEMA IF NOT EXISTS pgmq;
CREATE OR REPLACE FUNCTION pgmq.create(p_name text) RETURNS void
AS $shim$ BEGIN END $shim$ LANGUAGE plpgsql;
CREATE OR REPLACE FUNCTION pgmq.send(p_queue text, p_msg jsonb) RETURNS bigint
AS $shim$ SELECT 1 $shim$ LANGUAGE sql;
";

/// The generated migrations, with the pgmq setup replaced by the shim when
/// the target cluster has no pgmq extension (copied as a PAIR with
/// `PGMQ_SHIM` from `rules_guard_api_gate`).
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

// ── Emitted-surface assertions (cheap, pre-build) ──────────────────────

/// The emitted actions contract must carry every live leg class BEFORE any
/// expensive build spend: 201 create, wired 200 legs, the 409 wrong-state
/// guard, the 501 seam naming its gap, and NO 403 pin (API-key sessions
/// bypass the policy gates by design).
fn assert_emitted_surface(output: &Path) -> Result<(), String> {
    let path = actions_path(output);
    let actions = fs::read_to_string(&path).map_err(|e| {
        format!(
            "the emitted actions contract is missing ({}): {e}",
            path.display()
        )
    })?;
    let required = [
        ("HTTP 201", "the create leg"),
        ("/actions/submit", "the machine-bound submit route"),
        ("HTTP 200", "a wired 200 delegation leg"),
        ("HTTP 409", "the wrong-state guard leg"),
        ("HTTP 501", "the abstract-op seam leg"),
        ("has no delegation target", "the seam reason naming the gap"),
        ("wrong-state", "the wrong-state leg documentation"),
    ];
    for (needle, why) in required {
        if !actions.contains(needle) {
            return Err(format!(
                "the emitted actions contract lacks {why} (`{needle}`):\n{actions}"
            ));
        }
    }
    if actions.contains("HTTP 403") {
        return Err(
            "the actions contract pins a 403 leg — API-key sessions bypass the \
             policy gates by design; 403s ride JWT sessions"
                .to_string(),
        );
    }
    Ok(())
}

/// The actions contract's CREATE entry, parsed out of the emitted file:
/// `(post_url, create_body_lines)`. The `# CREATE` comment anchor skips any
/// required-FK preamble POSTs above it.
fn extract_create_entry(actions: &str) -> Result<(String, String), String> {
    let anchor = actions
        .lines()
        .position(|l| l.starts_with("# CREATE"))
        .ok_or("the actions contract has no `# CREATE` anchor")?;
    let mut url: Option<String> = None;
    let mut body_lines: Vec<&str> = Vec::new();
    let mut in_body = false;
    for line in actions.lines().skip(anchor + 1) {
        if let Some(rest) = line.strip_prefix("POST ") {
            if url.is_some() {
                break; // a second POST means the CREATE entry ended malformed
            }
            url = Some(rest.trim().to_string());
            continue;
        }
        if url.is_some() {
            if line.starts_with('{') {
                in_body = true;
            }
            if in_body {
                body_lines.push(line);
                if line.trim_end() == "}" {
                    break;
                }
            }
        }
    }
    let url = url.ok_or("the actions contract's CREATE entry has no POST line")?;
    if body_lines.is_empty() {
        return Err("the actions contract's CREATE entry has no JSON body".to_string());
    }
    let body = body_lines
        .iter()
        .map(|l| l.trim_end())
        .collect::<Vec<_>>()
        .join("\n");
    Ok((url, body))
}

/// The action-route base + hurl capture reference, parsed from the first
/// action leg (`POST <base>/{{capture}}/actions/<op>`).
fn extract_action_base(actions: &str) -> Result<(String, String), String> {
    let line = actions
        .lines()
        .find(|l| l.starts_with("POST ") && l.contains("/actions/"))
        .ok_or("the actions contract has no action POST legs")?;
    let url = line
        .strip_prefix("POST ")
        .and_then(|u| u.split_whitespace().next())
        .ok_or("malformed action leg line in the actions contract")?;
    let idx = url
        .find("/actions/")
        .ok_or("the action leg URL lacks /actions/")?;
    let (base, capture) = url[..idx]
        .rsplit_once('/')
        .ok_or("the action leg URL has no capture segment")?;
    if !(capture.starts_with("{{") && capture.ends_with("}}")) {
        return Err(format!(
            "unexpected capture ref `{capture}` in the action leg"
        ));
    }
    Ok((base.to_string(), capture.to_string()))
}

/// Stamp the probe's create body so the DB-level state proof targets THIS
/// file's row alone (the emitted contract creates its own fixture row from
/// the same body).
fn stamp_probe_row(create_body: &str) -> Result<String, String> {
    stamp_probe_row_with(create_body, "ws1-gate-pay-run")
}

/// Stamp a probe create body with a DISTINCT fixture marker, so two seeded
/// rows in one gate are distinguishable over psql (issue #831's body-driven
/// row rides the same contract as the wrong-state row).
fn stamp_probe_row_with(create_body: &str, marker: &str) -> Result<String, String> {
    const SEED: &str = "contract-pay_run";
    if !create_body.contains(SEED) {
        return Err(format!(
            "the emitted create body carries no `{SEED}` fixture value to stamp \
             with the probe marker: {create_body}"
        ));
    }
    Ok(create_body.replace(SEED, marker))
}

/// The hand-authored wrong-state probe: own row, driving the machine past
/// its first transition and pinning BOTH denial classes the plane can
/// answer with, plus a SECOND row for the issue #831 body-driven selector
/// (a state with two out-edges, an unreachable target, a fan-in target,
/// and a genuine two-event ambiguity). Leg plan (single row):
/// create 201 → submit 200 (Draft→Calculating) → submit replay **403**
/// (the op-level `when (payRunStatus == Draft)` transition guard is
/// business semantics — it applies to EVERY session, API keys included;
/// only capability/role gates are bypassed) → approve 200
/// (Calculating→Approved) → approve replay **409** (no machine transition
/// from Approved — approve's grant is unconditional, so the machine guard
/// answers) → notify 501 (abstract seam) → unknown-id read 404.
const WRONG_STATE_TEMPLATE: &str = r#"# WS1 service-ops wrong-state probe — hand-authored, own row (issue #590).
# The emitted contract simulates the machine from `initial` for its own
# row; this probe drives ONE row past its first transition and proves the
# 403 grant-`when` denial, the 409 machine guard, the 501 seam, and the
# 404 contract over real HTTP.
POST @CREATE_URL@
Authorization: Bearer {{api_key}}
@CREATE_BODY@

HTTP 201
[Captures]
@CAPTURE_NAME@: jsonpath "$.data.id"

# wired machine transition: Draft → Calculating
POST @ITEM_BASE@/@CAPTURE@/actions/submit
Authorization: Bearer {{api_key}}

HTTP 200

# op-level `when` transition guard: `submit` requires Draft, the row sits
# in Calculating — business semantics answer 403 to EVERY session
POST @ITEM_BASE@/@CAPTURE@/actions/submit
Authorization: Bearer {{api_key}}

HTTP 403

# second wired transition: Calculating → Approved (unconditional grant)
POST @ITEM_BASE@/@CAPTURE@/actions/approve
Authorization: Bearer {{api_key}}

HTTP 200

# machine guard: `approve` has no transition from Approved — the grant is
# unconditional, so the 409 conflict answers (the wrong-state contract)
POST @ITEM_BASE@/@CAPTURE@/actions/approve
Authorization: Bearer {{api_key}}

HTTP 409

# issue #662: the checked statement body lowers into the handler — the
# consumer-critical save-payload shape. The guard reads the LOADED row
# (created with total = 42), so `total: 150` passes, the assignment persists
# through the command plane, and the response is the RELOADED record.
POST @ITEM_BASE@/@CAPTURE@/actions/apply_pay_run
Authorization: Bearer {{api_key}}
{
  "total": 150,
  "note": "ws662-probe"
}

HTTP 200
[Asserts]
jsonpath "$.data.total" == 150

# the SAME body's guard now denies (the row sits at 150 ≥ 100) — a REAL 4xx
# naming the declared error (`Conflict` → 409, code CONFLICT)
POST @ITEM_BASE@/@CAPTURE@/actions/apply_pay_run
Authorization: Bearer {{api_key}}
{
  "total": 7,
  "note": "ws662-probe"
}

HTTP 409
[Asserts]
jsonpath "$.error.code" == "CONFLICT"
jsonpath "$.error.message" contains "total exceeds the action limit"

# abstract op — the seam answers 501 naming the gap
POST @ITEM_BASE@/@CAPTURE@/actions/notify
Authorization: Bearer {{api_key}}

HTTP 501

# unknown id — the record load is the route's 404 contract
GET @ITEM_BASE@/00000000-0000-0000-0000-0000000000f0
Authorization: Bearer {{api_key}}

HTTP 404

# ── issue #831: the body-driven selector reads the CURRENT state ──────
# A second row starts at Draft, which offers TWO targets (Calculating,
# Cancelled) and is therefore the consumer's failing shape. The body-driven
# `archive` op names no transition: the request's target must be resolved
# against the current state's out-edges, never the machine-wide whitelist.
POST @CREATE_URL@
Authorization: Bearer {{api_key}}
@CREATE_BODY_831@

HTTP 201
[Captures]
BODY_DRIVEN_ID: jsonpath "$.data.id"

# pre-#831 this answered 409 ("no unambiguous transition from the current
# state (legal targets: Calculating, Cancelled)") because the selector
# counted the state's legal targets instead of the requested target's
# edges. `Calculating` is unique FROM Draft → 200, and the row moves.
POST @ITEM_BASE@/{{BODY_DRIVEN_ID}}/actions/archive
Authorization: Bearer {{api_key}}
{
  "pay_run_status": "Calculating"
}

HTTP 200
[Asserts]
jsonpath "$.data.pay_run_status" == "Calculating"

# Unreachable from the current state: the refusal names the CURRENT state's
# own legal targets (declaration order), never a machine-wide list.
POST @ITEM_BASE@/{{BODY_DRIVEN_ID}}/actions/archive
Authorization: Bearer {{api_key}}
{
  "pay_run_status": "Draft"
}

HTTP 409
[Asserts]
jsonpath "$.error.code" == "CONFLICT"
jsonpath "$.error.message" contains "no transition from the current state"
jsonpath "$.error.message" contains "legal targets: Approved, Cancelled"

# A FAN-IN target (Draft and Calculating both reach `Cancelled`) is still
# reachable when the current state offers it — the shape #831 refused.
POST @ITEM_BASE@/{{BODY_DRIVEN_ID}}/actions/archive
Authorization: Bearer {{api_key}}
{
  "pay_run_status": "Cancelled"
}

HTTP 200
[Asserts]
jsonpath "$.data.pay_run_status" == "Cancelled"

# A REAL ambiguity: from Cancelled, `Draft` is reached by two distinct
# events (Reinstate, Reopen). The body names no trigger, so the refusal
# NAMES the competing edges — it never silently picks one.
POST @ITEM_BASE@/{{BODY_DRIVEN_ID}}/actions/archive
Authorization: Bearer {{api_key}}
{
  "pay_run_status": "Draft"
}

HTTP 409
[Asserts]
jsonpath "$.error.code" == "CONFLICT"
jsonpath "$.error.message" contains "no unambiguous transition from the current state"
jsonpath "$.error.message" contains "Reinstate"
jsonpath "$.error.message" contains "Reopen"
"#;

#[allow(clippy::too_many_arguments)]
fn wrong_state_probe(
    create_url: &str,
    item_base: &str,
    capture: &str,
    capture_name: &str,
    create_body: &str,
    create_body_831: &str,
) -> String {
    WRONG_STATE_TEMPLATE
        .replace("@CREATE_URL@", create_url)
        .replace("@ITEM_BASE@", item_base)
        .replace("@CAPTURE@", capture)
        .replace("@CAPTURE_NAME@", capture_name)
        .replace("@CREATE_BODY_831@", create_body_831)
        .replace("@CREATE_BODY@", create_body)
}

/// A synthetic actions contract in the exact shape the `actions.tera`
/// template emits (anchor, CREATE entry, wired/wrong-state/seam/replay
/// legs, delete delegation last) — the unit-test fixture for the surface
/// assertions and the parsers.
const SYNTHETIC_CONTRACT: &str = r#"# hurl_contract: payroll.pay_run — service-op action contracts (issue #590).
# Regenerate with the codegraph pipeline. Vars: base_url, api_key.
#
# API-key sessions bypass the policy gates (RLS scopes still apply).
# State awareness: a machine-bound op pins 200 only when its transition is
# valid from the record's CURRENT state.
# CREATE — capture the row the actions run against
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{api_key}}
{
  "payRunId": "contract-pay_run",
  "payRunStatus": "Draft"
}

HTTP 201
[Captures]
pay_run_id: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.id" exists
# service op `Inspect` (service `PayRunService`)
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/inspect
Authorization: Bearer {{api_key}}

HTTP 200
# service op `Archive` (service `PayRunService`)
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/archive
Authorization: Bearer {{api_key}}

HTTP 200
# service op `Reverse` (service `PayRunService`) — wrong-state guard (409): no transition from the current state `Draft`
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/reverse
Authorization: Bearer {{api_key}}

HTTP 409
# service op `Submit` (service `PayRunService`)
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/submit
Authorization: Bearer {{api_key}}

HTTP 200
# service op `Approve` (service `PayRunService`)
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/approve
Authorization: Bearer {{api_key}}

HTTP 200
# service op `Notify` (service `PayRunService`) — 501 seam: `Notify` has no delegation target
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/notify
Authorization: Bearer {{api_key}}

HTTP 501
# service op `Approve` (service `PayRunService`) — wrong-state replay: `Calculating` has no transition from `Approved`
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/approve
Authorization: Bearer {{api_key}}

HTTP 409
# service op `Purge` (service `PayRunService`)
POST {{base_url}}/api/v1/payroll/pay-run/{{pay_run_id}}/actions/purge
Authorization: Bearer {{api_key}}

HTTP 200
"#;

// ── Node-free unit tests (PR-CI) ───────────────────────────────────────

#[test]
fn gate_prerequisites_names_the_missing_tool() {
    let err = gate_prerequisites(false).expect_err("a missing hurl must be reported");
    assert!(err.contains("hurl"), "the error must name the tool: {err}");
    gate_prerequisites(true).expect("present prerequisites must pass");
}

#[test]
fn emitted_surface_assertions_accept_the_real_shape_and_reject_a_gutted_contract() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = dir.path();
    fs::create_dir_all(out.join("hurl")).expect("hurl dir");
    let path = actions_path(out);
    fs::write(&path, SYNTHETIC_CONTRACT).expect("write contract");
    assert_emitted_surface(out).expect("the real contract shape must pass the surface check");

    let gutted = SYNTHETIC_CONTRACT
        .lines()
        .filter(|l| !l.contains("HTTP 409") && !l.contains("wrong-state"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, gutted).expect("write gutted contract");
    let err =
        assert_emitted_surface(out).expect_err("a gutted contract must fail the surface check");
    assert!(
        err.contains("409"),
        "the error must name the missing leg: {err}"
    );

    fs::write(&path, "HTTP 403\n").expect("write 403 contract");
    let err = assert_emitted_surface(out).expect_err("a 403 pin must fail the surface check");
    assert!(
        err.contains("403"),
        "the error must name the violation: {err}"
    );
}

#[test]
fn extraction_reads_the_create_entry_and_action_base() {
    let (url, body) = extract_create_entry(SYNTHETIC_CONTRACT).expect("create entry");
    assert_eq!(url, "{{base_url}}/api/v1/payroll/pay-run");
    assert_eq!(
        body,
        "{\n  \"payRunId\": \"contract-pay_run\",\n  \"payRunStatus\": \"Draft\"\n}"
    );
    let (base, capture) = extract_action_base(SYNTHETIC_CONTRACT).expect("action base");
    assert_eq!(base, "{{base_url}}/api/v1/payroll/pay-run");
    assert_eq!(capture, "{{pay_run_id}}");

    // Malformed contracts error instead of panicking (typed boundaries).
    assert!(extract_create_entry("no anchor").is_err());
    assert!(extract_action_base("POST {{base_url}}/api/v1/x/1/actions/submit").is_err());
}

#[test]
fn probe_row_stamp_targets_the_hand_authored_row() {
    let stamped = stamp_probe_row("{\n  \"payRunId\": \"contract-pay_run\"\n}").expect("stamp");
    assert!(stamped.contains("ws1-gate-pay-run"), "{stamped}");
    assert!(stamp_probe_row("{\"other\": 1}").is_err());
}

#[test]
fn wrong_state_probe_pins_the_live_legs() {
    let probe = wrong_state_probe(
        "{{base_url}}/api/v1/payroll/pay-run",
        "{{base_url}}/api/v1/payroll/pay-run",
        "{{pay_run_id}}",
        "pay_run_id",
        "{\n  \"pay_run_id\": \"ws1-gate-pay-run\"\n}",
        "{\n  \"pay_run_id\": \"ws1-gate-body-driven\"\n}",
    );
    // Two seeded rows (the wrong-state row and the #831 body-driven row).
    assert_eq!(probe.matches("HTTP 201").count(), 2, "{probe}");
    // submit, approve, applyPayRun + the two #831 200 legs.
    assert_eq!(probe.matches("HTTP 200").count(), 5, "{probe}");
    assert_eq!(probe.matches("HTTP 403").count(), 1, "{probe}");
    // The machine guard's 409, the bodied op's declared Conflict, and the
    // two #831 refusals (unreachable target, genuine two-event ambiguity).
    assert_eq!(probe.matches("HTTP 409").count(), 4, "{probe}");
    assert_eq!(probe.matches("HTTP 501").count(), 1, "{probe}");
    assert_eq!(probe.matches("HTTP 404").count(), 1, "{probe}");
    // Issue #831: the body-driven legs move the row through the current
    // state's own edges, and both refusals name their reason.
    assert!(
        probe.contains("BODY_DRIVEN_ID: jsonpath \"$.data.id\""),
        "{probe}"
    );
    assert!(
        probe.contains("legal targets: Approved, Cancelled"),
        "the unreachable-target refusal names the current state's targets: {probe}"
    );
    assert!(
        probe.contains("jsonpath \"$.error.message\" contains \"Reinstate\"")
            && probe.contains("jsonpath \"$.error.message\" contains \"Reopen\""),
        "the ambiguity refusal names the competing edges: {probe}"
    );
    // The FIRST submit leg pins 200; the replay pins the grant-`when` 403
    // (the op-level transition guard applies to every session).
    let wired = probe
        .find("/actions/submit")
        .expect("the wired submit leg must exist");
    let replay_offset = wired + "/actions/submit".len();
    let replay = probe[replay_offset..]
        .find("/actions/submit")
        .expect("the replay submit leg must exist")
        + replay_offset;
    assert!(probe[wired..replay].contains("HTTP 200"), "{probe}");
    assert!(probe[replay..].contains("HTTP 403"), "{probe}");
    // The approve replay is the machine-guard 409 leg (unconditional grant
    // → the conflict answers, not the policy).
    let approve_replay = probe.rfind("/actions/approve").expect("approve legs");
    assert!(probe[approve_replay..].contains("HTTP 409"), "{probe}");
    // The notify seam and the unknown-id read ride the same capture.
    assert!(probe.contains("{{pay_run_id}}/actions/notify"), "{probe}");
}

// ── The live gate ──────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live gate: needs Postgres, hurl, and a cargo build of the generated app"]
async fn service_ops_contract_serves_over_http() {
    if let Err(reason) = gate_prerequisites(have_tool("hurl")) {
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

    // 1. Generate the fixture app (the compile-gate recipe). The output is
    //    persistent so the app-side cargo cache survives across runs.
    println!("generating the service-ops fixture app…");
    let fixture = fixture::write_fixture_in("service_ops_hurl_gate", fixture::PAYROLL_DDD);
    let _engine = fixture::ingest(&fixture).await;

    // The gate dir is persistent so the app-side cargo cache (a SEPARATE
    // `target/`) survives across runs — but the generated SOURCE must not be.
    // An `_actions.hurl` left by an older generation (the number follows the
    // entity order) is still discovered by its `_pay_run_actions.hurl` suffix
    // and then hurl'd against a newer app: a stale contract read as the
    // current one, which is exactly how a missing required field looked like a
    // regression on a clean master (#687, issue #694). The reset is the shared,
    // pinned helper so this gate cannot drift from its siblings.
    let output = gate_app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    let fixture_root = fixture.config.parent().expect("fixture root").to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

    // The policy shim rides the fixture root so its `policy.actor` import
    // resolves (see POLICY_SHIM_IFML).
    let ifml_path = fixture_root.join("ws1_gate_policy.ifml");
    fs::write(&ifml_path, POLICY_SHIM_IFML).expect("write policy shim ifml");

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            ifml_files: std::slice::from_ref(&ifml_path),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the service-ops fixture must succeed");

    // 2. The emitted surface must be complete BEFORE any build spend.
    assert_emitted_surface(&output).expect("the emitted actions contract must carry every leg");
    let actions = fs::read_to_string(actions_path(&output)).expect("read actions contract");
    println!("emitted actions contract:\n{actions}");

    // 3. Scratch DB: create → prelude → migrations → API key.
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
        // 4. Build + boot the generated app (legacy pool mode is fine).
        let bin = axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &gate_target_dir(),
            &logs_dir(),
            "app",
        )?;
        let jwt_secret = "ws1-service-ops-gate-jwt-secret-0123456789abcdef";
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("SUPABASE_JWT_SECRET", jwt_secret),
                ("APP_NAME", "service-ops-gate-app"),
            ],
            "service-ops-gate-app",
            &logs_dir(),
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);

        // 5. hurl: the EMITTED state-aware contract (own row: create 201 →
        //    inspect/archive 200 → reverse 409 → submit 200 → approve 200 →
        //    notify 501 → approve replay 409 → purge 200) then the
        //    hand-authored wrong-state probe on its own row.
        let (create_url, create_body) =
            extract_create_entry(&actions).map_err(|e| format!("CREATE entry: {e}"))?;
        let (item_base, capture) =
            extract_action_base(&actions).map_err(|e| format!("action base: {e}"))?;
        let probe_body = stamp_probe_row(&create_body)?;
        let probe_body_831 = stamp_probe_row_with(&create_body, "ws1-gate-body-driven")?;
        let capture_name = capture
            .trim_start_matches("{{")
            .trim_end_matches("}}")
            .to_string();
        let probe = wrong_state_probe(
            &create_url,
            &item_base,
            &capture,
            &capture_name,
            &probe_body,
            &probe_body_831,
        );
        let probe_path = gate_root().join("wrong_state_probe.hurl");
        fs::write(&probe_path, probe).map_err(|e| format!("write probe file: {e}"))?;
        run_hurl(server.port, &api_key, &[actions_path(&output), probe_path])?;

        // 6. DB-level proof: the probe row really advanced to Calculating
        //    (the machine state column stores the enum code directly), and
        //    the bodied op's assignment really persisted through the command
        //    plane (issue #662).
        let status = codegraph_ops::db::psql_query(
            &scratch,
            "SELECT pay_run_status FROM payroll.pay_run \
             WHERE pay_run_id = 'ws1-gate-pay-run';",
        )
        .await
        .map_err(|e| format!("probe status query failed: {e}"))?;
        assert_eq!(
            status.trim(),
            "Approved",
            "the probe row must sit in the Approved state over real HTTP \
             (create → submit → approve walked the machine; the 403/409 \
             denials in between must have left it untouched)"
        );
        println!("gate: probe row state over psql = {}", status.trim());
        // Issue #831: the body-driven row walks the CURRENT state's edges
        // (Draft → Calculating), lands on the fan-in target (Cancelled), and
        // the two refusals leave it untouched at Cancelled.
        let body_driven_status = codegraph_ops::db::psql_query(
            &scratch,
            "SELECT pay_run_status FROM payroll.pay_run \
             WHERE pay_run_id = 'ws1-gate-body-driven';",
        )
        .await
        .map_err(|e| format!("body-driven status query failed: {e}"))?;
        assert_eq!(
            body_driven_status.trim(),
            "Cancelled",
            "the body-driven row must end at Cancelled over real HTTP \
             (Draft → archive 'Calculating' 200 → unreachable 'Draft' 409 → \
             fan-in 'Cancelled' 200 → ambiguous 'Draft' 409)"
        );
        println!(
            "gate: body-driven row state over psql = {}",
            body_driven_status.trim()
        );
        let total = codegraph_ops::db::psql_query(
            &scratch,
            "SELECT total FROM payroll.pay_run \
             WHERE pay_run_id = 'ws1-gate-pay-run';",
        )
        .await
        .map_err(|e| format!("probe total query failed: {e}"))?;
        assert_eq!(
            total.trim(),
            "150",
            "the bodied op's assignment must persist through the command \
             plane (apply_pay_run wrote total = 150; the guard-denied replay \
             must have left it untouched)"
        );
        println!("gate: probe row total over psql = {}", total.trim());
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}

// ── Issue #661: aggregate child operations over real HTTP ──────────────

/// The aggregate-child gate's root (separate from the #590 gate so the two
/// apps' cargo caches never collide).
fn child_gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/service-ops-child-gate")
}

fn child_actions_path(output: &Path) -> PathBuf {
    let hurl_dir = output.join("hurl");
    std::fs::read_dir(&hurl_dir)
        .ok()
        .and_then(|entries| {
            entries.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
                p.extension().is_some_and(|x| x == "hurl")
                    && p.file_name().is_some_and(|n| {
                        n.to_string_lossy()
                            .ends_with("_payroll_pay_run_line_actions.hurl")
                    })
            })
        })
        .unwrap_or_else(|| hurl_dir.join("20_payroll_pay_run_line_actions.hurl"))
}

/// The hand-authored parent-ownership probe (issue #661): a child element
/// created under parent A must be invisible — and un-actionable — through
/// parent B. Every denial pins 404, and the element survives the denials
/// (the scoped load refuses BEFORE any write, never a cross-parent patch).
const CHILD_OWNERSHIP_PROBE: &str = r#"# WS661 aggregate child ownership probe — hand-authored.
# Two parents, one child: the child belongs to A alone.
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{api_key}}
{
  "pay_run_id": "ws661-parent-a",
  "pay_run_status": "Draft",
  "total": 1
}

HTTP 201
[Captures]
parent_a: jsonpath "$.data.id"

POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{api_key}}
{
  "pay_run_id": "ws661-parent-b",
  "pay_run_status": "Draft",
  "total": 2
}

HTTP 201
[Captures]
parent_b: jsonpath "$.data.id"

# the child is created under A (the nested create writes A's FK)
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line
Authorization: Bearer {{api_key}}
@CHILD_BODY@

HTTP 201
[Captures]
child_a: jsonpath "$.data.id"

# `add` under A — the collection-level action (create-and-link)
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/actions/add_line
Authorization: Bearer {{api_key}}
{
  "line_id": "ws661-added-line",
  "quantity": 3
}

HTTP 200
[Captures]
added_line: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.pay_run_id" == "{{parent_a}}"

# issue #692: `add` under a BOGUS parent — the parent load-or-404 answers
# 404 through the RLS-scoped query plane BEFORE the create (never Postgres
# 23503 as a 500, and no row is written anywhere)
POST {{base_url}}/api/v1/payroll/pay-run/00000000-0000-0000-0000-000000000000/pay-run-line/actions/add_line
Authorization: Bearer {{api_key}}
{
  "line_id": "ws661-bogus-parent-line",
  "quantity": 4
}

HTTP 404

# the added element is READABLE under A
GET {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/{{added_line}}
Authorization: Bearer {{api_key}}

HTTP 200

# `save` under A — an item-level update. Since issue #767 the child op's
# declared payload IS the modeled `PayRunLineDraft` boundary, so the body is a
# FULL boundary (its `lineId` member is required) rather than a partial
# update-DTO patch — and the mapped field really lands.
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/{{child_a}}/actions/save_line
Authorization: Bearer {{api_key}}
{
  "line_id": "ws661-saved-line",
  "quantity": 7
}

HTTP 200
[Asserts]
jsonpath "$.data.quantity" == 7
jsonpath "$.data.line_id" == "ws661-saved-line"

# ... and a PARTIAL body is refused by the boundary's own deserialization with
# the DTO plane's 422 + field detail (never a silent patch of the old row).
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/{{child_a}}/actions/save_line
Authorization: Bearer {{api_key}}
{
  "quantity": 9
}

HTTP 422
[Asserts]
jsonpath "$.error.code" == "VALIDATION_ERROR"

# parent ownership: parent B cannot read the child
GET {{base_url}}/api/v1/payroll/pay-run/{{parent_b}}/pay-run-line/{{child_a}}
Authorization: Bearer {{api_key}}

HTTP 404

# parent ownership: parent B cannot save the child
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_b}}/pay-run-line/{{child_a}}/actions/save_line
Authorization: Bearer {{api_key}}
{
  "quantity": 99
}

HTTP 404

# parent ownership: parent B cannot remove the child
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_b}}/pay-run-line/{{child_a}}/actions/remove_line
Authorization: Bearer {{api_key}}

HTTP 404

# the denials left the child untouched (still A's, still quantity 7)
GET {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/{{child_a}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.quantity" == 7

# `remove` under A — the element is gone afterwards
POST {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/{{child_a}}/actions/remove_line
Authorization: Bearer {{api_key}}

HTTP 200

GET {{base_url}}/api/v1/payroll/pay-run/{{parent_a}}/pay-run-line/{{child_a}}
Authorization: Bearer {{api_key}}

HTTP 404
"#;

/// The emitted child actions contract must carry every child-op leg class
/// BEFORE any build spend: the collection-level add (200 + capture), the
/// read-back, the item-level save/remove, and both failure legs (422/404).
fn assert_child_emitted_surface(output: &Path) -> Result<(), String> {
    let path = child_actions_path(output);
    let actions = fs::read_to_string(&path).map_err(|e| {
        format!(
            "the child actions contract is missing ({}): {e}",
            path.display()
        )
    })?;
    for (needle, why) in [
        (
            "/pay-run-line/actions/add_line",
            "the collection-level add leg",
        ),
        ("added_add_line_id: jsonpath", "the add capture"),
        ("/actions/save_line", "the item-level save leg"),
        ("/actions/remove_line", "the item-level remove leg"),
        ("HTTP 422", "the add failure leg"),
        ("HTTP 404", "the ownership failure leg"),
        ("__unknown_field__", "the unknown-field failure body"),
        // Issue #692: the bogus-parent 404 failure leg — the collection
        // route under the zero-uuid PARENT segment.
        (
            "/pay-run/00000000-0000-0000-0000-000000000000/pay-run-line/actions/add_line",
            "the bogus-parent 404 failure leg",
        ),
    ] {
        if !actions.contains(needle) {
            return Err(format!(
                "the emitted child actions contract lacks {why} (`{needle}`):\n{actions}"
            ));
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live gate: needs Postgres, hurl, and a cargo build of the generated app"]
async fn aggregate_child_actions_serve_over_http() {
    if let Err(reason) = gate_prerequisites(have_tool("hurl")) {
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

    println!("generating the aggregate-child fixture app…");
    let fixture = fixture::write_child_ops_fixture();
    let _engine = fixture::ingest_child_ops(&fixture).await;

    let root = child_gate_root();
    let output = root.join("app");
    // Same stale-source rule as the payroll gate above (the cargo cache lives
    // in `root/target`, not here): an older generation's numbered contract is
    // discovered by its `_pay_run_line_actions.hurl` suffix (#687, issue #694).
    gate_reset::reset_generated_source(&output).expect("reset the child gate app dir");
    let fixture_root = fixture.config.parent().expect("fixture root").to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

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
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the aggregate-child fixture must succeed");

    assert_child_emitted_surface(&output)
        .expect("the emitted child actions contract must be complete");
    let actions = fs::read_to_string(child_actions_path(&output)).expect("read child actions");
    println!("emitted child actions contract:\n{actions}");

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    let (migrations_dir, _staged) = resolve_migrations_dir(&scratch, &output).await;
    db.apply_migrations(&migrations_dir)
        .await
        .expect("migrations");
    let api_key = db.provision_api_key().await.expect("api key");

    let target_dir = root.join("target");
    let target_logs = root.join("logs");
    let result = async {
        let bin = axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &target_dir,
            &target_logs,
            "app",
        )?;
        let jwt_secret = "ws661-child-ops-gate-jwt-secret-0123456789abcdef";
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("SUPABASE_JWT_SECRET", jwt_secret),
                ("APP_NAME", "child-ops-gate-app"),
            ],
            "child-ops-gate-app",
            &target_logs,
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);

        // The emitted contract (create → add → read-back → failure legs →
        // save → remove) then the hand-authored ownership probe.
        let (_, child_body) =
            extract_create_entry(&actions).map_err(|e| format!("CREATE entry: {e}"))?;
        let probe = CHILD_OWNERSHIP_PROBE.replace("@CHILD_BODY@", &child_body);
        let probe_path = root.join("child_ownership_probe.hurl");
        fs::write(&probe_path, probe).map_err(|e| format!("write probe file: {e}"))?;
        run_hurl(
            server.port,
            &api_key,
            &[child_actions_path(&output), probe_path],
        )?;

        // DB-level proof: parent A owns exactly the added LIVE line (the
        // probe's own child was removed — auditable entities soft-delete, so
        // it survives as a deleted row and must not be counted live), and
        // nothing landed under parent B.
        let rows = codegraph_ops::db::psql_query(
            &scratch,
            "SELECT p.pay_run_id, \
                    count(l.id) FILTER (WHERE l.deleted_at IS NULL) AS live, \
                    count(l.id) AS total \
             FROM payroll.pay_run p \
             LEFT JOIN payroll.pay_run_line l ON l.pay_run_id = p.id \
             WHERE p.pay_run_id IN ('ws661-parent-a', 'ws661-parent-b') \
             GROUP BY p.pay_run_id ORDER BY p.pay_run_id;",
        )
        .await
        .map_err(|e| format!("ownership query failed: {e}"))?;
        println!("gate: per-parent child counts (live|total):\n{rows}");
        let lines: Vec<&str> = rows.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            lines,
            vec!["ws661-parent-a|1|2", "ws661-parent-b|0|0"],
            "parent A must own exactly the added LIVE line (its own child was \
             removed through the auditable soft-delete) and parent B none — \
             the cross-parent denials must never have written"
        );
        Ok::<(), String>(())
    }
    .await;

    db.cleanup().await;
    result.unwrap();
}

// ── Issue #1107: child operations guard on the parent's state ──────────

/// The root-guard gate's root (its own app, so its cargo cache never
/// collides with the other two gates).
fn root_guard_gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/service-ops-root-guard-gate")
}

/// The gate's signing secret for the persona tokens.
const ROOT_GUARD_JWT_SECRET: &str = "ws1107-root-guard-gate-jwt-secret-0123456789";
/// `Clerk` — the BaseJump `owner` maps to the first actor, who holds
/// `RecordPayRunLines`.
const ROOT_GUARD_OWNER: &str = "00000000-0000-0000-0000-0000000c1e0c";
/// `Viewer` — the BaseJump `member` maps to the last actor, who does not.
const ROOT_GUARD_MEMBER: &str = "00000000-0000-0000-0000-0000000f1e00";

/// While the parent sits in `Draft` (the machine's initial state): a session
/// without the capability is refused, the guarded `add`/`save` and the
/// child-reading `relabel` land, and `remove` (guarded on `Calculated`) is
/// refused with the line untouched. API keys bypass the capability gate, so
/// every leg here is a persona session.
const ROOT_GUARD_DRAFT_PROBE: &str = r#"# WS1107 root-guard probe, part 1 — the parent in Draft.
POST {{base_url}}/api/v1/payroll/pay-run
Authorization: Bearer {{api_key}}
{
  "pay_run_id": "ws1107-parent",
  "pay_run_status": "Draft",
  "total": 1
}

HTTP 201
[Captures]
parent: jsonpath "$.data.id"

# the member holds no RecordPayRunLines: the authorize fn refuses
POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/actions/add_line
Authorization: Bearer {{member_jwt}}
{
  "line_id": "ws1107-member-line",
  "quantity": 1
}

HTTP 403
[Asserts]
jsonpath "$.error.message" contains "RecordPayRunLines"

# the owner adds under a Draft parent: the guard holds
POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/actions/add_line
Authorization: Bearer {{owner_jwt}}
{
  "line_id": "ws1107-line",
  "quantity": 2
}

HTTP 200
[Captures]
line: jsonpath "$.data.id"
[Asserts]
jsonpath "$.data.pay_run_id" == "{{parent}}"

POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}/actions/save_line
Authorization: Bearer {{owner_jwt}}
{
  "line_id": "ws1107-line",
  "quantity": 3
}

HTTP 200
[Asserts]
jsonpath "$.data.quantity" == 3

# a guard over the root AND the child's own field (quantity > 0)
POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}/actions/relabel_line
Authorization: Bearer {{owner_jwt}}
{
  "line_id": "ws1107-relabelled",
  "quantity": 4
}

HTTP 200
[Asserts]
jsonpath "$.data.line_id" == "ws1107-relabelled"

# remove is guarded on Calculated: refused while the parent is Draft
POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}/actions/remove_line
Authorization: Bearer {{owner_jwt}}

HTTP 403
[Asserts]
jsonpath "$.error.message" contains "when` condition not met"

# … and the line is still there
GET {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.quantity" == 4
"#;

/// After the gate moves the parent to `Calculated` in the database: the
/// Draft-guarded `add`/`save`/`relabel` are refused and write nothing, and
/// `remove` now lands.
const ROOT_GUARD_CALCULATED_PROBE: &str = r#"# WS1107 root-guard probe, part 2 — the parent in Calculated.
POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/actions/add_line
Authorization: Bearer {{owner_jwt}}
{
  "line_id": "ws1107-late-line",
  "quantity": 5
}

HTTP 403
[Asserts]
jsonpath "$.error.message" contains "when` condition not met"

POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}/actions/save_line
Authorization: Bearer {{owner_jwt}}
{
  "line_id": "ws1107-line",
  "quantity": 99
}

HTTP 403

POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}/actions/relabel_line
Authorization: Bearer {{owner_jwt}}
{
  "line_id": "ws1107-late-label",
  "quantity": 6
}

HTTP 403

# the refusals left the line as it was
GET {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}
Authorization: Bearer {{api_key}}

HTTP 200
[Asserts]
jsonpath "$.data.quantity" == 4
jsonpath "$.data.line_id" == "ws1107-relabelled"

POST {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}/actions/remove_line
Authorization: Bearer {{owner_jwt}}

HTTP 200

GET {{base_url}}/api/v1/payroll/pay-run/{{parent}}/pay-run-line/{{line}}
Authorization: Bearer {{api_key}}

HTTP 404
"#;

/// The emitted contract must carry the verdicts the fixture's guards prove:
/// the Draft-guarded `add`/`save` keep their 2xx legs, the
/// Calculated-guarded `remove` pins 403, and the child-reading `relabel`
/// (Unverifiable) has no 2xx leg.
fn assert_root_guard_emitted_surface(actions: &str) -> Result<(), String> {
    for (needle, why) in [
        ("/pay-run-line/actions/add_line", "the allowed add leg"),
        ("added_add_line_id: jsonpath", "the add capture"),
        ("/actions/save_line", "the allowed save leg"),
        ("/actions/remove_line", "the refused remove leg"),
        ("HTTP 403", "the parent-state refusal"),
    ] {
        if !actions.contains(needle) {
            return Err(format!(
                "the emitted root-guard contract lacks {why} (`{needle}`):\n{actions}"
            ));
        }
    }
    // Unverifiable guards keep their 404 failure leg only: no relabel request
    // may be answered by a 2xx.
    let lines: Vec<&str> = actions.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if line.starts_with("POST ") && line.contains("/actions/relabel_line") {
            let status = lines[i..].iter().find(|l| l.starts_with("HTTP "));
            if status.is_some_and(|s| s.starts_with("HTTP 2")) {
                return Err(format!(
                    "the child-reading relabel guard cannot be proven on a fresh \
                     fixture, so it must emit no 2xx leg (`{line}`):\n{actions}"
                ));
            }
        }
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "live gate: needs Postgres, hurl, and a cargo build of the generated app"]
async fn root_guarded_child_actions_serve_over_http() {
    use test_framework::personas::{Persona, install_personas, mint_jwt};
    use test_framework::pgmq::scalar;

    if let Err(reason) = gate_prerequisites(have_tool("hurl")) {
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

    println!("generating the root-guard fixture app…");
    let fixture = fixture::write_root_guard_fixture();
    let root = root_guard_gate_root();
    let output = root.join("app");
    gate_reset::reset_generated_source(&output).expect("reset the root-guard gate app dir");
    let fixture_root = fixture.config.parent().expect("fixture root").to_path_buf();
    let profiles_path = write_profiles(&fixture_root);

    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            actor_files: std::slice::from_ref(&fixture.actor),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the root-guard fixture must succeed");

    let actions = fs::read_to_string(child_actions_path(&output)).expect("read child actions");
    assert_root_guard_emitted_surface(&actions)
        .expect("the emitted root-guard contract must carry the proven verdicts");
    println!("emitted root-guard contract:\n{actions}");

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    let (migrations_dir, _staged) = resolve_migrations_dir(&scratch, &output).await;
    db.apply_migrations(&migrations_dir)
        .await
        .expect("migrations");
    install_personas(
        &db,
        &scratch,
        &migrations_dir,
        "Root Guard Gate",
        &[
            Persona {
                user: ROOT_GUARD_OWNER,
                email: "clerk@root-guard.test",
                role: "owner",
            },
            Persona {
                user: ROOT_GUARD_MEMBER,
                email: "viewer@root-guard.test",
                role: "member",
            },
        ],
    )
    .await
    .expect("personas");
    let api_key = db.provision_api_key().await.expect("api key");
    let owner_jwt = mint_jwt(ROOT_GUARD_JWT_SECRET, ROOT_GUARD_OWNER);
    let member_jwt = mint_jwt(ROOT_GUARD_JWT_SECRET, ROOT_GUARD_MEMBER);

    let target_dir = root.join("target");
    let target_logs = root.join("logs");
    let result = async {
        let bin = axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &target_dir,
            &target_logs,
            "app",
        )?;
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("SUPABASE_JWT_SECRET", ROOT_GUARD_JWT_SECRET),
                ("APP_NAME", "root-guard-gate-app"),
            ],
            "root-guard-gate-app",
            &target_logs,
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);
        let vars = |extra: &[(&'static str, String)]| -> Vec<(&'static str, String)> {
            let mut vars = vec![
                ("owner_jwt", owner_jwt.clone()),
                ("member_jwt", member_jwt.clone()),
            ];
            vars.extend(extra.iter().cloned());
            vars
        };

        // The emitted contract first (API key: the capability is bypassed,
        // the parent-state guard is not), then the hand-authored Draft half.
        let draft_path = root.join("root_guard_draft_probe.hurl");
        fs::write(&draft_path, ROOT_GUARD_DRAFT_PROBE)
            .map_err(|e| format!("write probe file: {e}"))?;
        run_hurl_with(
            server.port,
            &api_key,
            &vars(&[]),
            &[child_actions_path(&output), draft_path],
        )?;

        // Move the probe's parent to Calculated (the fixture models no
        // transition op, and a PUT may not move the machine field).
        let parent = scalar(
            &scratch,
            "SELECT id FROM payroll.pay_run WHERE pay_run_id = 'ws1107-parent';",
        )
        .await?;
        let line = scalar(
            &scratch,
            &format!(
                "SELECT id FROM payroll.pay_run_line WHERE pay_run_id = '{parent}' \
                 AND line_id = 'ws1107-relabelled';"
            ),
        )
        .await?;
        if parent.is_empty() || line.is_empty() {
            return Err(format!(
                "the Draft probe's parent ({parent:?}) and line ({line:?}) must exist"
            ));
        }
        codegraph_ops::db::psql_exec(
            &scratch,
            &format!(
                "UPDATE payroll.pay_run SET pay_run_status = 'Calculated' WHERE id = '{parent}';"
            ),
        )
        .await
        .map_err(|e| format!("stamp Calculated: {e}"))?;

        let calculated_path = root.join("root_guard_calculated_probe.hurl");
        fs::write(&calculated_path, ROOT_GUARD_CALCULATED_PROBE)
            .map_err(|e| format!("write probe file: {e}"))?;
        run_hurl_with(
            server.port,
            &api_key,
            &vars(&[("parent", parent.clone()), ("line", line)]),
            &[calculated_path],
        )?;

        // DB-level proof: the refused adds wrote nothing — the parent holds
        // exactly the one line the owner added, now removed (auditable
        // entities soft-delete).
        let counts = scalar(
            &scratch,
            &format!(
                "SELECT count(*) FILTER (WHERE deleted_at IS NULL) || '|' || count(*) \
                 FROM payroll.pay_run_line WHERE pay_run_id = '{parent}';"
            ),
        )
        .await?;
        assert_eq!(
            counts, "0|1",
            "the refused adds must have written nothing, and the allowed \
             remove must have deleted the one line (live|total)"
        );
        Ok::<(), String>(())
    }
    .await;

    // A third app build on the live-b shard: free its cache once the result
    // is known (a no-op locally, so a warm re-run stays warm; #842).
    gate_reset::reclaim_build_cache_on_ci(&target_dir);
    db.cleanup().await;
    result.unwrap();
}

// ── Issue #1109: the contained-collection `add`, live ──────────────────

fn contained_gate_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/service-ops-contained-gate")
}

/// While the timecard is `Open`: a session without `RecordTimecardItems` is
/// refused, the owner's add lands (201, the reloaded aggregate carries the
/// row), and a read of the timecard shows it.
const CONTAINED_OPEN_PROBE: &str = r#"
POST {{base_url}}/api/v1/time/timecard
Authorization: Bearer {{api_key}}
Content-Type: application/json
{"timecard_id": "ws1109-card", "timecard_status": "Open", "items": []}
HTTP 201
[Captures]
card: jsonpath "$.data.id"
created_etag: header "ETag"

POST {{base_url}}/api/v1/time/timecard/{{card}}/actions/add_timecard_item
Authorization: Bearer {{member_jwt}}
Content-Type: application/json
{"description": "denied", "hours": 1}
HTTP 403
[Asserts]
jsonpath "$.error.message" contains "RecordTimecardItems"

POST {{base_url}}/api/v1/time/timecard/{{card}}/actions/add_timecard_item
Authorization: Bearer {{owner_jwt}}
Content-Type: application/json
{"description": "first", "hours": 3}
HTTP 201
[Asserts]
jsonpath "$.data.items" count == 1
jsonpath "$.data.items[0].description" == "first"
header "ETag" != "{{created_etag}}"

GET {{base_url}}/api/v1/time/timecard/{{card}}
Authorization: Bearer {{owner_jwt}}
HTTP 200
[Asserts]
jsonpath "$.data.items" count == 1
jsonpath "$.data.items[0].hours" == 3

# Issue #1112: the add moved the timecard's version, so a PUT holding the
# pre-add ETag is refused and the added row survives.
PUT {{base_url}}/api/v1/time/timecard/{{card}}
Authorization: Bearer {{owner_jwt}}
If-Match: {{created_etag}}
Content-Type: application/json
{"items": [{"description": "replacement", "hours": 1}]}
HTTP 412

GET {{base_url}}/api/v1/time/timecard/{{card}}
Authorization: Bearer {{owner_jwt}}
HTTP 200
[Asserts]
jsonpath "$.data.items" count == 1
jsonpath "$.data.items[0].description" == "first"
"#;

/// Once the timecard is `Submitted`: the add is refused by the root guard
/// and writes nothing.
const CONTAINED_SUBMITTED_PROBE: &str = r#"
POST {{base_url}}/api/v1/time/timecard/{{card}}/actions/add_timecard_item
Authorization: Bearer {{owner_jwt}}
Content-Type: application/json
{"description": "late", "hours": 2}
HTTP 403
[Asserts]
jsonpath "$.error.message" contains "when` condition not met"

GET {{base_url}}/api/v1/time/timecard/{{card}}
Authorization: Bearer {{owner_jwt}}
HTTP 200
[Asserts]
jsonpath "$.data.items" count == 3
"#;

/// Issue #1113: the caller guard (`[service_ops."TimecardService.
/// reviewTimecard"] forbid_self = "approverUserId" unless_roles = ["owner"]`)
/// as JWT personas. The contract hurl cannot drive it: its requests carry an
/// API key, which has no user.
///
/// - the member acting on a timecard about themselves: 403 naming the rule;
/// - the owner acting on a timecard about themselves: 200 (exempt role);
/// - the member acting on the owner's timecard: 200 (someone else's record).
const CALLER_GUARD_PROBE: &str = r#"
POST {{base_url}}/api/v1/time/timecard
Authorization: Bearer {{api_key}}
Content-Type: application/json
{"timecard_id": "ws1113-member", "timecard_status": "Open", "approver_user_id": "{{member_user}}", "items": []}
HTTP 201
[Captures]
member_card: jsonpath "$.data.id"

POST {{base_url}}/api/v1/time/timecard
Authorization: Bearer {{api_key}}
Content-Type: application/json
{"timecard_id": "ws1113-owner", "timecard_status": "Open", "approver_user_id": "{{owner_user}}", "items": []}
HTTP 201
[Captures]
owner_card: jsonpath "$.data.id"

POST {{base_url}}/api/v1/time/timecard/{{member_card}}/actions/review_timecard
Authorization: Bearer {{member_jwt}}
Content-Type: application/json
{}
HTTP 403
[Asserts]
jsonpath "$.error.message" contains "cannot act on a record about themselves"

POST {{base_url}}/api/v1/time/timecard/{{owner_card}}/actions/review_timecard
Authorization: Bearer {{owner_jwt}}
Content-Type: application/json
{}
HTTP 200
[Asserts]
jsonpath "$.data.id" == "{{owner_card}}"

POST {{base_url}}/api/v1/time/timecard/{{owner_card}}/actions/review_timecard
Authorization: Bearer {{member_jwt}}
Content-Type: application/json
{}
HTTP 200
[Asserts]
jsonpath "$.data.id" == "{{owner_card}}"
"#;

/// Issue #1109 "done when": adding a row to an `Open` timecard answers 2xx
/// and the row appears when the timecard is read back; on a `Submitted`
/// timecard it answers 403 and writes nothing. The same app carries the
/// #1113 caller-guard legs ([`CALLER_GUARD_PROBE`]).
#[tokio::test]
#[ignore = "live gate: needs Postgres, hurl, and a cargo build of the generated app"]
async fn contained_child_add_serves_over_http() {
    use test_framework::personas::{Persona, install_personas, mint_jwt};
    use test_framework::pgmq::scalar;

    if let Err(reason) = gate_prerequisites(have_tool("hurl")) {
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

    println!("generating the contained-add fixture app…");
    let fixture = fixture::write_contained_fixture();
    let root = contained_gate_root();
    let output = root.join("app");
    gate_reset::reset_generated_source(&output).expect("reset the contained gate app dir");
    let fixture_root = fixture.config.parent().expect("fixture root").to_path_buf();
    let profiles_path = write_profiles(&fixture_root);
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&fixture.mox),
            ddd_files: std::slice::from_ref(&fixture.ddd),
            actor_files: std::slice::from_ref(&fixture.actor),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the contained-add fixture must succeed");

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    let (migrations_dir, _staged) = resolve_migrations_dir(&scratch, &output).await;
    db.apply_migrations(&migrations_dir)
        .await
        .expect("migrations");
    install_personas(
        &db,
        &scratch,
        &migrations_dir,
        "Contained Gate",
        &[
            Persona {
                user: ROOT_GUARD_OWNER,
                email: "clerk@contained.test",
                role: "owner",
            },
            Persona {
                user: ROOT_GUARD_MEMBER,
                email: "viewer@contained.test",
                role: "member",
            },
        ],
    )
    .await
    .expect("personas");
    let api_key = db.provision_api_key().await.expect("api key");
    let owner_jwt = mint_jwt(ROOT_GUARD_JWT_SECRET, ROOT_GUARD_OWNER);
    let member_jwt = mint_jwt(ROOT_GUARD_JWT_SECRET, ROOT_GUARD_MEMBER);

    let target_dir = root.join("target");
    let target_logs = root.join("logs");
    let result = async {
        let bin = axum_server::build_app(
            &output.join("Cargo.toml"),
            &output,
            &target_dir,
            &target_logs,
            "app",
        )?;
        let server = axum_server::boot_server(
            &bin,
            &[
                ("DATABASE_URL", db_url.as_str()),
                ("SUPABASE_JWT_SECRET", ROOT_GUARD_JWT_SECRET),
                ("APP_NAME", "contained-gate-app"),
            ],
            "contained-gate-app",
            &target_logs,
        )
        .await?;
        println!("gate: server booted on 127.0.0.1:{}", server.port);
        let vars = |extra: &[(&'static str, String)]| -> Vec<(&'static str, String)> {
            let mut vars = vec![
                ("owner_jwt", owner_jwt.clone()),
                ("member_jwt", member_jwt.clone()),
            ];
            vars.extend(extra.iter().cloned());
            vars
        };

        let caller_path = root.join("caller_guard_probe.hurl");
        fs::write(&caller_path, CALLER_GUARD_PROBE)
            .map_err(|e| format!("write probe file: {e}"))?;
        run_hurl_with(
            server.port,
            &api_key,
            &vars(&[
                ("owner_user", ROOT_GUARD_OWNER.to_string()),
                ("member_user", ROOT_GUARD_MEMBER.to_string()),
            ]),
            &[caller_path],
        )?;

        let open_path = root.join("contained_open_probe.hurl");
        fs::write(&open_path, CONTAINED_OPEN_PROBE)
            .map_err(|e| format!("write probe file: {e}"))?;
        run_hurl_with(server.port, &api_key, &vars(&[]), &[open_path])?;

        let card = scalar(
            &scratch,
            "SELECT id FROM time.timecard WHERE timecard_id = 'ws1109-card';",
        )
        .await?;
        if card.is_empty() {
            return Err("the Open probe's timecard must exist".to_string());
        }
        // The row landed in the timecard's own child table.
        let rows = scalar(
            &scratch,
            &format!("SELECT count(*) FROM time.timecard_items WHERE timecard_id = '{card}';"),
        )
        .await?;
        assert_eq!(
            rows, "1",
            "the add must write one row to time.timecard_items"
        );
        // Issue #1112: two simultaneous adds both land (the guard's
        // FOR UPDATE takes the bump's lock first, so they serialize
        // instead of deadlocking).
        let url = format!(
            "http://127.0.0.1:{}/api/v1/time/timecard/{card}/actions/add_timecard_item",
            server.port
        );
        let adds: Vec<std::process::Child> = (0..2)
            .map(|i| {
                std::process::Command::new("curl")
                    .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "-X", "POST"])
                    .args(["-H", &format!("Authorization: Bearer {owner_jwt}")])
                    .args(["-H", "Content-Type: application/json"])
                    .args([
                        "-d",
                        &format!(r#"{{"description": "concurrent-{i}", "hours": 1}}"#),
                    ])
                    .arg(&url)
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .expect("spawn curl")
            })
            .collect();
        for add in adds {
            let out = add.wait_with_output().map_err(|e| format!("curl: {e}"))?;
            let status = String::from_utf8_lossy(&out.stdout).to_string();
            if status != "201" {
                return Err(format!("a concurrent add answered {status}, not 201"));
            }
        }
        let rows = scalar(
            &scratch,
            &format!("SELECT count(*) FROM time.timecard_items WHERE timecard_id = '{card}';"),
        )
        .await?;
        assert_eq!(rows, "3", "both concurrent adds must land");
        codegraph_ops::db::psql_exec(
            &scratch,
            &format!("UPDATE time.timecard SET timecard_status = 'Submitted' WHERE id = '{card}';"),
        )
        .await
        .map_err(|e| format!("stamp Submitted: {e}"))?;

        let submitted_path = root.join("contained_submitted_probe.hurl");
        fs::write(&submitted_path, CONTAINED_SUBMITTED_PROBE)
            .map_err(|e| format!("write probe file: {e}"))?;
        run_hurl_with(
            server.port,
            &api_key,
            &vars(&[("card", card.clone())]),
            &[submitted_path],
        )?;
        let rows = scalar(
            &scratch,
            &format!("SELECT count(*) FROM time.timecard_items WHERE timecard_id = '{card}';"),
        )
        .await?;
        assert_eq!(rows, "3", "the refused add must write nothing");
        Ok::<(), String>(())
    }
    .await;

    gate_reset::reclaim_build_cache_on_ci(&target_dir);
    db.cleanup().await;
    result.unwrap();
}
