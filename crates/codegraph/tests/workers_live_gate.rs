//! WS2 workers live gate: a Supabase-ONLY workers-topology live gate.
//!
//! The product decision this gate pins: the workers topology is exercised
//! over a REAL local Supabase stack (plain-Postgres is out of scope for the
//! workers suite everywhere — no pgmq/basejump shims). The fixture
//! (`tests/fixtures/workers_gate/`) is a consumer-style workspace: 10 mox
//! domains → the `workers-cornucopia`-shaped `gate-workers` profile →
//! per-domain worker crates + a gateway, plus the generated `testkit`
//! harness crate.
//!
//! Two layers (the #463 testing discipline):
//!
//! 1. **Node-free PR-CI pins** — `workers_gate_fixture_manifest_is_complete`
//!    (and friends): the checked-in fixture must be complete and coherent —
//!    the `[workers]` plan names exactly the fixture's 10 domains (THE trap:
//!    an empty `[workers].domains` leaks the harness's historical hr-specs
//!    list into the run), the manifest targets the fixture's dedicated
//!    Supabase postgres, hurl skips are fixture-specific only, the profile
//!    resolves through `BuildPlan` (workers ⇒ cornucopia is a hard rule),
//!    the hand-authored workflow contract really pins the 409 edges, and the
//!    Supabase CLI pin cannot re-drift
//!    (`supabase_cli_version_is_pinned_and_the_fixture_speaks_its_key_vocabulary`,
//!    issue #729: the workflow's ONE `npx … supabase` command is the pinned
//!    invocation this suite runs, and the fixture config speaks that version's
//!    `[local_smtp]` vocabulary — renamed AND still disabled off the default
//!    ports).
//! 2. **The live gate** (ignored; nightly lane): regenerate → migrate into
//!    a scratch database inside the fixture Supabase postgres → build the
//!    11-crate workers workspace → boot gateway + 10 workers → run the
//!    generated hurl contracts through the gateway, asserting a GENUINE mix
//!    of 200/201 (per-entity CRUD), 409 (workflow wrong-state), and 501
//!    (the `.ddd` service-op seam).
//!
//! ```text
//! cargo test -p codegraph --test workers_live_gate                          # node-free
//! cargo test -p codegraph --test workers_live_gate -- --ignored --nocapture # live
//! ```

use std::path::{Path, PathBuf};

use codegraph_ops::config::OpsConfig;
use codegraph_ops::pg::PgTarget;
// Issue #743: the gate and the ops harness pin ONE CLI version — the
// constant lives in codegraph_ops::supabase; the doc comment below records
// why.
use codegraph_ops::supabase::SUPABASE_CLI_VERSION;

/// The fixture workspace (consumer-style monorepo).
fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/workers_gate")
}

/// The fixture manifest (checked in; regeneration never wipes it).
fn fixture_manifest_path() -> PathBuf {
    fixture_dir().join("codegraph-ops.toml")
}

/// The 10 fixture domains — NO dashes (worker binaries/bindings assume it).
pub const EXPECTED_DOMAINS: [&str; 10] = [
    "billing",
    "common",
    "dispatch",
    "fleet",
    "inventory",
    "leave",
    "payroll2",
    "scheduling",
    "security",
    "vendor",
];

/// The fixture's dedicated Supabase ports (supabase/config.toml). The
/// foreign stacks at 54321-54334/54337 are never touched.
pub const SUPABASE_DB_PORT: u16 = 54340;
pub const SUPABASE_HEALTH_URL: &str = "http://localhost:54341/auth/v1/health";

// The Supabase CLI version this gate pins (issue #729). Bare `npx supabase`
// resolves whatever npm `latest` happens to be, and the runner's resolved
// CLI fatally rejected the fixture config's legacy key. Both halves are
// load-bearing and verified on the pinned CLI: `supabase@3.2.0` accepts
// `[local_smtp]` and rejects `[inbucket]` (`inbucket in supabase/config.toml
// is no longer supported. Use local_smtp instead.`), while `supabase@2.105.0`
// still accepts `[inbucket]` — so the pin kills `latest` drift AND the
// fixture's rename is what gets `start` past config load. EVERY CLI
// invocation in this suite names this version, and
// `.github/workflows/workers-gate.yml`'s prefetch names the same literal —
// the node-free lockstep pin below fails (naming the mismatch) when the two
// drift apart.
//
// The constant itself lives in `codegraph_ops::supabase` (issue #743):
// the ops harness's own `npx supabase` spawns import the same value, so
// the harness and this gate cannot pin different CLIs.

/// The fixture's local SMTP port (`[local_smtp].port`) — inside the 54340+
/// block the fixture owns, and part of what the lockstep pin holds (issue
/// #729: the section must stay disabled AND off the default ports, or the
/// stack collides with the resident Supabase stacks).
pub const SUPABASE_LOCAL_SMTP_PORT: u16 = 54343;

/// hurl files the fixture manifest may skip — fixture-specific reasons
/// only. Empty: the workers suite now provisions the read-only key
/// (`api_key_limited`) and the second-org key (`api_key_b`), so the
/// scope-denial (P0403 → 403) and cross-tenant (404) contracts run through
/// the gateway (issue #828). The harness's DEFAULT_HURL_SKIPS
/// (08_rls_isolation, the hr-IRD/compliance set) must NOT be duplicated in
/// the fixture manifest — and no hr-specs file may leak in.
pub const FIXTURE_HURL_SKIPS: [&str; 0] = [];

/// The harness's default workers hurl skips (workers.rs
/// `DEFAULT_HURL_SKIPS`) — none of these may appear in the fixture
/// manifest: they are harness-level, hr-specs-shaped, and duplicating them
/// in a fixture manifest is how consumer skips rot.
const HARNESS_DEFAULT_SKIPS: [&str; 10] = [
    "08_rls_isolation.hurl",
    "12_webhook_extensions.hurl",
    "10_compliance_rules.hurl",
    "11_compliance_check.hurl",
    "12b_ird_sync_review.hurl",
    "13_ird_rls_isolation.hurl",
    "14_ird_connection_lifecycle.hurl",
    "15_ird_employment_sync.hurl",
    "16_ird_ei_filing.hurl",
    "17_ird_events_inbox.hurl",
];

/// The RED/green boundary for the live gate: the node-free pins must all
/// hold before the slow path is worth running.
#[test]
fn workers_gate_fixture_manifest_is_complete() {
    let manifest = OpsConfig::load(&fixture_manifest_path())
        .unwrap_or_else(|e| {
            panic!("the fixture manifest must load (missing fixture = RED by design): {e}")
        })
        .manifest;

    // ── [workers]: the hr-domains leak trap ────────────────────────────
    let workers = manifest.workers.as_ref().expect(
        "the fixture manifest must carry a [workers] section — an absent section \
                 leaks the harness's 11 hr-specs domains into the run",
    );
    let mut domains = workers.domains.clone();
    domains.sort();
    let mut expected = EXPECTED_DOMAINS
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    expected.sort();
    assert_eq!(
        domains, expected,
        "[workers].domains must name exactly the fixture's 10 domains \
         (non-empty — empty leaks the hr-specs domain list)"
    );
    for d in &workers.domains {
        assert!(!d.contains('-'), "worker bindings assume no dashes: {d}");
    }
    assert_eq!(
        workers.profile.as_deref(),
        Some("gate-workers"),
        "the workers plan must regenerate with the fixture's own profile (the \
         harness default names the repo's workers-cornucopia profile, which \
         the fixture profiles.toml does not define)"
    );
    assert_eq!(
        workers.binary_prefix.as_deref(),
        Some("gate"),
        "the workers binaries are gate-<domain> / gate-gateway"
    );
    assert_eq!(workers.gateway_port, Some(8787));
    assert_eq!(workers.worker_base_port, Some(3001));

    // ── [supabase]: the stack the suite boots (stage 0) ───────────────
    let supabase = manifest
        .supabase
        .as_ref()
        .expect("the workers suite requires [supabase].dir (supabase_ensure_up)");
    assert_eq!(
        supabase.dir,
        Path::new("supabase"),
        "[supabase].dir must name the fixture's own stack dir"
    );
    assert_eq!(
        supabase.health_url.as_deref(),
        Some(SUPABASE_HEALTH_URL),
        "the health probe must ride the fixture's dedicated ports, not the \
         default 54321 Kong (foreign stacks own those)"
    );

    // ── [database.api]: the fixture's dedicated Supabase postgres ─────
    assert_eq!(
        manifest.database.api.port, SUPABASE_DB_PORT,
        "[database.api].port must be the fixture supabase db port \
         (supabase/config.toml [db].port) — the migrations, the cornucopia \
         build and the worker boot all target it"
    );
    assert_eq!(manifest.database.api.host, "localhost");
    assert_eq!(manifest.database.api.database, "postgres");

    // ── [hurl]: fixture-specific skips only ───────────────────────────
    let hurl = manifest
        .hurl
        .as_ref()
        .expect("the fixture must configure [hurl] (the generated contract dir)");
    assert_eq!(
        hurl.dir,
        Path::new("generated-workers/hurl"),
        "the generated per-entity contracts live under generated-workers/hurl \
         and are what actually runs through the gateway"
    );
    let mut skips = hurl.skip.clone();
    skips.sort();
    let mut expected_skips = FIXTURE_HURL_SKIPS
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    expected_skips.sort();
    assert_eq!(
        skips, expected_skips,
        "the fixture skip list must be exactly the fixture-specific set"
    );
    // Issue #828: the un-skipped scope-denial + cross-tenant contracts only
    // work when the fixture opts into the read-only key and names the second
    // org. Pin the opt-in here so a manifest edit cannot silently re-skip
    // (hurl would then fail at runtime with an undefined variable — loud —
    // but this fails in seconds).
    assert!(
        hurl.limited_key,
        "the fixture must opt into hurl.limited_key so 03_scope_denial_403.hurl \
         (the P0403 -> 403 leg) actually runs"
    );
    assert!(
        hurl.org_id_b.is_some(),
        "the fixture must name hurl.org_id_b so api_key_b is provisioned for \
         04_cross_tenant_404.hurl"
    );
    for harness_skip in HARNESS_DEFAULT_SKIPS {
        assert!(
            !hurl.skip.iter().any(|s| s == harness_skip),
            "{harness_skip} is a harness-default skip (hr-specs-shaped) — the \
             fixture manifest must not duplicate it"
        );
    }

    // ── [smoke]: the curl smoke has its entity ────────────────────────
    let smoke = manifest
        .smoke
        .as_ref()
        .expect("the workers suite's gateway smoke needs [smoke].entity");
    assert_eq!(smoke.entity, "leave/leave-request");
    assert_eq!(
        smoke.route.as_deref(),
        Some("leave/leave-request"),
        "mox classes generate singular kebab routes"
    );
    assert!(
        smoke.create_body.contains("\"title\""),
        "the smoke create body must satisfy the LeaveRequestType create DTO \
         (the machine-managed status is DTO-excluded, so the body carries \
         the required scalar only)"
    );

    // ── model ↔ [workers] ↔ mox_files coherence ───────────────────────
    assert_eq!(
        manifest.mox_files.len(),
        EXPECTED_DOMAINS.len(),
        "one mox package per domain"
    );
    for domain in &workers.domains {
        let model = PathBuf::from(format!("model/{domain}.mox"));
        assert!(
            manifest.mox_files.iter().any(|m| m == &model),
            "mox_files must cover the {domain} model"
        );
        assert!(
            fixture_dir().join(&model).is_file(),
            "the {} model file must exist",
            model.display()
        );
    }

    // ── the hand-authored 409 contract pins a genuine mix ─────────────
    let workflow_hurl =
        std::fs::read_to_string(fixture_dir().join("hurl/90_workflow_transition_409.hurl"))
            .expect("the hand-authored workflow-409 contract must exist");
    assert!(
        workflow_hurl.contains("HTTP 201"),
        "the workflow contract starts from a CREATE (201)"
    );
    assert_eq!(
        workflow_hurl.match_indices("HTTP 200").count(),
        2,
        "exactly the two valid transitions pin 200"
    );
    assert!(
        workflow_hurl.match_indices("HTTP 409").count() >= 2,
        "at least the back-transition and the terminal-state replay pin 409 — \
         a wrong-state write must never be a silent 200"
    );
    assert!(
        workflow_hurl.contains("/actions/transition"),
        "the contract drives the generated workflow action endpoint"
    );

    // ── the .ddd design carries the 501 seam ──────────────────────────
    let design = std::fs::read_to_string(fixture_dir().join("design/leave.ddd"))
        .expect("the leave design must exist");
    assert!(
        design.contains("repository LeaveRequestRepository"),
        "the design binds the repository (builtins lower to the CRUD op set)"
    );
    for builtin in ["findById", "findAll", "save", "delete"] {
        assert!(
            design.contains(builtin),
            "repository builtin {builtin} present"
        );
    }
    assert!(
        design.contains("notify => LeaveRequestRepository.findAll;"),
        "the service must carry `notify` delegating to the declared `findAll` \
         builtin — the binding resolves through the model's repository while \
         `findAll` has no executable lowering, so the op lowers to the 501 \
         seam the generated actions contract pins (capability-class binding \
         needs an ingested `.actor` policy, which the workers run path does \
         not ingest; class-typed signatures don't bind — bind_entity reads a \
         top-level `name` the pherolang type JSON nests under `value`)"
    );
    let design_without_comments: String = design
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !design_without_comments.contains("machine "),
        "the design must not declare a state machine (bare-String status = \
         upstream compile error, pherolang Rule 16) — it lives in domains.toml"
    );
    let domains_toml =
        std::fs::read_to_string(fixture_dir().join("domains.toml")).expect("domains.toml");
    assert!(
        domains_toml.contains("generate_action_endpoints = true"),
        "the domains.toml workflow must emit the transition endpoints the 409 \
         contract drives"
    );
    assert!(
        domains_toml.contains("status_field = \"status\""),
        "the workflow binds the codelist-typed status field \
         (check_status_bypass stays quiet)"
    );

    // ── issue #810: a MACHINE-BEARING create leg on the workers slice ──
    // The leave entity's status is domains.toml workflow-managed (DTO-
    // excluded, DDL-defaulted), so its create never carries the machine
    // state. The inventory design declares the machine on a plain modeled
    // feature instead: the generated create body seeds the modeled initial
    // state and the cornucopia create must persist it under the workers
    // slice. This is the class the consumer's 500 came from.
    let inventory_design = std::fs::read_to_string(fixture_dir().join("design/inventory.ddd"))
        .expect("the inventory design must exist");
    assert!(
        inventory_design.contains("machine status: StockAdjustmentStatus"),
        "the inventory design declares the machine on the entity's status \
         feature (the machine-bearing create pin):\n{inventory_design}"
    );
    assert!(
        inventory_design.contains("repository StockAdjustmentRepository"),
        "the machine-bearing entity must be scaffolded (create leg emitted):\n{inventory_design}"
    );
    let inventory_model = std::fs::read_to_string(fixture_dir().join("model/inventory.mox"))
        .expect("the inventory model must exist");
    assert!(
        inventory_model.contains("StockAdjustmentStatus status"),
        "the machine's bound feature is an ordinary modeled codelist:\n{inventory_model}"
    );

    // ── the fixture workspace detaches the generated output ───────────
    let workspace_cargo =
        std::fs::read_to_string(fixture_dir().join("Cargo.toml")).expect("fixture Cargo.toml");
    assert!(
        workspace_cargo.contains("exclude = [\"generated-workers\"]"),
        "generated-workers must be excluded so the generated testkit crate \
         builds standalone"
    );
}

/// The profile resolves through the same path the driver takes
/// (`BuildPlan::from_profile`) — the workers ⇒ cornucopia rule is a HARD
/// error, so a mis-configured fixture fails here in seconds instead of
/// minutes into the live run.
#[test]
fn workers_gate_profile_resolves_into_a_valid_build_plan() {
    let profiles = fixture_dir().join("profiles.toml");
    let registry = codegraph::profile::CapabilityRegistry::new();
    let resolved = codegraph::profile::load_and_resolve_profile(&profiles, "gate-workers", None)
        .expect("the gate-workers profile must resolve");
    let plan = codegraph::profile::BuildPlan::from_profile(&resolved, &registry)
        .expect("the gate-workers profile must build a valid plan (workers ⇒ cornucopia)");
    let generators = plan
        .entity_generators
        .iter()
        .chain(&plan.domain_generators)
        .chain(&plan.global_generators)
        .cloned()
        .collect::<Vec<String>>();
    for required in [
        "worker_scaffold",
        "cornucopia_queries",
        "hurl_contract",
        "ops",
        "workflow_action",
        "mox_ops",
    ] {
        assert!(
            generators.iter().any(|g| g == required),
            "the gate-workers plan must carry `{required}` (got {generators:?})"
        );
    }
}

/// The pinned CLI spec npm resolves (`supabase@{SUPABASE_CLI_VERSION}`) — one
/// spelling for the preflight probe and the `start` spawn (issue #729).
fn pinned_supabase_cli() -> String {
    format!("supabase@{SUPABASE_CLI_VERSION}")
}

/// The repo root: this crate lives at `crates/codegraph`.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/codegraph must sit two levels below the repo root")
        .to_path_buf()
}

/// TOML sections as `(name, body)` pairs — `[a.b]` → `"a.b"`, body = the
/// trimmed non-comment lines until the next header. Comment-agnostic so a
/// header comment may NAME a retired key without tripping the assertions.
fn toml_sections(source: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for raw in source.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            let name = rest
                .split(']')
                .next()
                .unwrap_or_default()
                .trim()
                .to_string();
            sections.push((name, Vec::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push(line.to_string());
        }
    }
    sections
}

/// `key = value` → `("key", "value")` (both trimmed), for body assertions
/// that must not depend on the TOML's spacing.
fn toml_kv(line: &str) -> Option<(&str, &str)> {
    line.split_once('=')
        .map(|(key, value)| (key.trim(), value.trim()))
}

/// Non-comment workflow lines that name an `npx … supabase` command — the
/// ONLY thing half 1 inspects (comments never execute, so the explanatory
/// block above the prefetch may say `npx supabase` freely).
fn npx_supabase_lines(workflow: &str) -> Vec<String> {
    workflow
        .lines()
        .map(str::trim_start)
        .filter(|line| !line.starts_with('#'))
        .filter(|line| line.contains("npx") && line.contains("supabase"))
        .map(str::to_string)
        .collect()
}

/// The durable half of issue #729: the CLI pin cannot re-drift.
///
/// Three things must hold — (1) the workflow's prefetch is the invocation
/// this suite runs, `npx --yes supabase@{SUPABASE_CLI_VERSION} --version`, so
/// the runner never resolves npm `latest` into a different CLI than the one
/// that warmed the cache; (2) it is the ONLY `npx … supabase` command in the
/// file (a second bare prefetch would reintroduce the drift); (3) the fixture
/// config speaks that version's key vocabulary (`[local_smtp]`, the CLI's
/// rename of `[inbucket]`) WITH its container gate intact.
///
/// Teeth (mutate → red; every bullet below was verified):
/// - `supabase@3.2.0` → `supabase@2.105.0` on the prefetch line: fails the
///   "must be the invocation this suite runs" assertion.
/// - deleting the prefetch step: fails the exactly-one-command assertion.
/// - appending a second bare `run: npx supabase --version` step: fails the
///   exactly-one-command assertion (the old `workflow.contains("supabase@…")`
///   shape passed both of those — this is the tightened replacement).
/// - rewriting it as `run: npx --yes supabase --version # supabase@3.2.0`
///   (the version only in a trailing comment): fails the inline-`run:`/
///   pinned-spec assertion.
/// - `[local_smtp]` with its body stripped to a bare header: fails the
///   `enabled = false` assertion — the CLI's SMTP container gate is
///   `local_smtp.enabled`, and its DEFAULT is on, so a bare section would
///   silently start an SMTP container on a default port (what the old
///   `[inbucket]` block existed to prevent).
/// - `enabled = false` → `true`, or the `port` line dropped: fails the body
///   assertions (the stack's ports must stay inside the 54340+ block).
/// - the section renamed back to `[inbucket]`: fails the legacy-key
///   assertion.
///
/// Bump the version and the fixture vocabulary in the same PR.
#[test]
fn supabase_cli_version_is_pinned_and_the_fixture_speaks_its_key_vocabulary() {
    let pinned = pinned_supabase_cli();

    // ── half 1: the ONE npx supabase command is the pinned invocation ──
    let workflow_path = repo_root().join(".github/workflows/workers-gate.yml");
    let workflow = std::fs::read_to_string(&workflow_path)
        .unwrap_or_else(|e| panic!("{} must exist: {e}", workflow_path.display()));
    let commands = npx_supabase_lines(&workflow);
    assert_eq!(
        commands.len(),
        1,
        "{} must carry EXACTLY ONE `npx … supabase` command (the prefetch); \
         got {commands:?} — a second/bare invocation resolves npm `latest` \
         again, which is the drift issue #729 exists to kill",
        workflow_path.display()
    );
    let command = &commands[0];
    assert!(
        command.starts_with("run: npx --yes supabase@"),
        "{}: the prefetch line must be an inline `run:` invoking a PINNED \
         spec (`run: npx --yes supabase@<version> --version`), got \
         `{command}` — an unpinned or commented-out pin never pins the \
         resolver (issue #729)",
        workflow_path.display()
    );
    assert!(
        command.contains(&pinned) && command.contains("--version"),
        "{} must prefetch the CLI this suite invokes: `run: npx --yes \
         {pinned} --version`. It carries `{command}` instead — update it in \
         the same PR that moves SUPABASE_CLI_VERSION (issue #729)",
        workflow_path.display()
    );

    // ── half 2: the fixture config speaks that version's vocabulary ───
    let config_path = fixture_dir().join("supabase/config.toml");
    let config = std::fs::read_to_string(&config_path)
        .unwrap_or_else(|e| panic!("{} must exist: {e}", config_path.display()));
    let sections = toml_sections(&config);
    let names: Vec<&str> = sections.iter().map(|(name, _)| name.as_str()).collect();
    assert!(
        !names.contains(&"inbucket"),
        "{} must NOT carry an [inbucket] section — the pinned CLI \
         (supabase@{SUPABASE_CLI_VERSION}) renamed it to [local_smtp] and \
         REJECTS the legacy key outright (`inbucket in supabase/config.toml \
         is no longer supported. Use local_smtp instead.`), so `start` never \
         gets past config load (issue #729). Sections: {names:?}",
        config_path.display()
    );
    let body = sections
        .iter()
        .find(|(name, _)| name == "local_smtp")
        .map(|(_, body)| body)
        .unwrap_or_else(|| {
            panic!(
                "{} must carry a [local_smtp] section — that is the key \
                 spelling the pinned CLI (supabase@{SUPABASE_CLI_VERSION}) \
                 accepts; the legacy [inbucket] section is rejected outright \
                 (issue #729). Sections: {names:?}",
                config_path.display()
            )
        });
    let value = |key: &str| {
        body.iter()
            .find_map(|line| toml_kv(line).filter(|(k, _)| *k == key))
            .map(|(_, value)| value)
    };
    assert_eq!(
        value("enabled"),
        Some("false"),
        "{}: [local_smtp] must carry `enabled = false` — the CLI gates its \
         SMTP container on `local_smtp.enabled` and the DEFAULT is on, so a \
         bare/true section silently starts an SMTP container on a default \
         port (the exact container the old [inbucket] block disabled) \
         (issue #729). Body: {body:?}",
        config_path.display()
    );
    let port = SUPABASE_LOCAL_SMTP_PORT.to_string();
    assert_eq!(
        value("port"),
        Some(port.as_str()),
        "{}: [local_smtp] must carry `port = {port}` — every fixture port \
         stays inside the 54340+ block (the triple the file header names: db \
         port ↔ [database.api].port ↔ the manifest health_url), and a \
         default SMTP port collides with the resident stacks (issue #729). \
         Body: {body:?}",
        config_path.display()
    );
}

// ── the live gate ─────────────────────────────────────────────────────

/// Which tools the live gate needs (all present in CI's nightly lane).
fn skip_if_no_tooling() -> bool {
    let mut missing: Vec<String> = Vec::new();
    let have = |bin: &str, args: &[&str]| {
        std::process::Command::new(bin)
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    };
    let pinned = pinned_supabase_cli();
    if !have("npx", &["--yes", &pinned, "--version"]) {
        missing.push(format!("npx --yes {pinned}"));
    }
    if !have("docker", &["info"]) {
        missing.push("docker".into());
    }
    if codegraph_ops::env::ensure_psql().is_err() {
        missing.push("psql".into());
    }
    if !have("hurl", &["--version"]) {
        missing.push("hurl".into());
    }
    if !missing.is_empty() {
        eprintln!("skipping: missing tools: {}", missing.join(", "));
        return true;
    }
    false
}

/// The fixture supabase admin target.
fn supabase_admin_target() -> PgTarget {
    PgTarget {
        host: "localhost".into(),
        port: SUPABASE_DB_PORT,
        user: "postgres".into(),
        password: "postgres".into(),
        db: "postgres".into(),
        role: "workers_gate".into(),
    }
}

/// Unique scratch database name for this run (inside the fixture's
/// Supabase postgres — the suite applies migrations into `[database.api]`
/// directly; there is no `supabase db reset` on this path).
fn scratch_db_name() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("workers_gate_{nanos:x}")
}

/// `curl -sf` probe of the fixture stack's GoTrue health endpoint.
async fn supabase_healthy() -> bool {
    std::process::Command::new("curl")
        .args(["-sf", "--max-time", "5"])
        .arg(SUPABASE_HEALTH_URL)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Ensure the fixture Supabase stack is up (the suite's stage-0 contract,
/// mirrored test-side: health probe first, then the PINNED CLI
/// (`npx --yes supabase@{SUPABASE_CLI_VERSION} start`) when down). The stack
/// is left running (suite behavior); the foreign stacks on other ports are
/// never touched — the fixture project id scopes every container.
async fn ensure_supabase_up(fixture: &Path) -> Result<(), String> {
    if supabase_healthy().await {
        println!("fixture Supabase already running ({SUPABASE_HEALTH_URL})");
        return Ok(());
    }
    let pinned = pinned_supabase_cli();
    println!("starting fixture Supabase (npx --yes {pinned} start; first run pulls GB of images)…");
    let out = std::process::Command::new("npx")
        .args(["--yes", &pinned, "start"])
        .current_dir(fixture.join("supabase"))
        .output()
        .map_err(|e| format!("spawn npx --yes {pinned} start: {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Err(format!(
            "npx --yes {pinned} start failed:\n{}",
            tail(&text, 40)
        ));
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while std::time::Instant::now() < deadline {
        if supabase_healthy().await {
            println!("fixture Supabase healthy");
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
    Err(format!(
        "fixture Supabase did not become healthy; startup output tail:\n{}",
        tail(&text, 30)
    ))
}

/// Rewrite the `[database.api]` block of the fixture manifest to point at
/// the scratch database. Host/port/user/password ride the fixture's
/// dedicated Supabase postgres; everything else (workers plan, supabase
/// dir, smoke, hurl skips, hooks) is copied verbatim. The temp manifest
/// MUST live in the fixture dir: OpsConfig resolves the workers output
/// dir, hurl dir and hooks relative to the manifest's parent.
fn retarget_manifest_at_scratch(fixture_manifest: &str, scratch_db: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut in_api_block = false;
    for line in fixture_manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_api_block = trimmed == "[database.api]";
            out.push(line.to_string());
            continue;
        }
        if in_api_block
            && trimmed.starts_with("database")
            && trimmed
                .trim_start_matches("database")
                .trim_start()
                .starts_with('=')
        {
            out.push(format!("database = \"{scratch_db}\""));
            continue;
        }
        out.push(line.to_string());
    }
    let mut text = out.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(n);
    lines[start..].join("\n")
}

/// The entries the workers gate wipes before regenerating. It drives the
/// regeneration itself (see the skip-generate note on the live test), so this
/// list is the gate's own — it matches the harness's `workers.rs` `REGEN_WIPE`
/// through `hurl` (the #694 follow-up landed in the harness too), then adds
/// the fixture-specific `gate-domain-types` crate and `testkit` (whose cargo
/// cache is stash-renamed around the wipe below).
///
/// Issue #694: `hurl`, `gate-domain-types`, `testkit` and the run manifest are
/// generated output too. Leaving the hurl dir out (the pre-#694 shape, on the
/// grounds that the hand-authored `90_workflow_transition_409.hurl` rides it)
/// is what let an older generation's numbered contract be hurl'd against the
/// new app — the #688 class exactly, and the gate's own mix assertion would
/// count it as a per-entity contract. The hand-authored file is re-seeded by
/// the fixture's `post_generate` hook right after the regeneration, so wiping
/// the dir loses nothing.
const REGEN_WIPE: [&str; 11] = [
    "src",
    "workers",
    "migrations",
    "queries",
    "cornucopia-queries",
    "cli",
    "ui",
    "hurl",
    "gate-domain-types",
    "testkit",
    "Cargo.toml",
];

/// Run manifests the generation writes at the output root (never listed by
/// `REGEN_WIPE` because they are files, not generated tree roots).
const REGEN_WIPE_FILES: [&str; 1] = [".codegraph-manifest.json"];

/// Wipe the generated workers output (stage-2 parity), then regenerate it
/// from the current templates through the fixture's own wrapper binary —
/// exactly the command the suite's regenerate stage would run
/// (`cargo run --release -p {graph} -- run …`), but with the cwd on the
/// FIXTURE workspace: the ops harness resolves `workspace_root` to the
/// outermost enclosing cargo workspace, which inside this repository is
/// the codegraph repo itself, so the suite-driven `cargo run -p gate-graph`
/// would resolve against the wrong workspace. `--skip-generate` is passed
/// to the suite instead; the regeneration still happens (here), and the
/// post_generate hook that seeds the hand-authored 409 contract still
/// fires — because the gate runs it explicitly (the hook list rides the
/// temp manifest and `codegraph_ops::ext::run_hooks` is crate-private).
async fn regenerate_workers_output(config: &OpsConfig) -> Result<String, String> {
    let workers_out = config.root_dir.join(
        config
            .manifest
            .workers
            .as_ref()
            .and_then(|w| w.output_dir.clone())
            .unwrap_or_else(|| "generated-workers".into()),
    );
    // Preserve the generated testkit crate's cargo cache across the wipe
    // (issue #694 review): the crate is its own workspace root, so its
    // `target/` lives inside it and re-building the harness from cold is the
    // most expensive part of a re-run that has nothing to do with the
    // regeneration.
    let testkit_dir = workers_out.join("testkit");
    let testkit_cache = testkit_dir.join("target");
    let cache_stash = workers_out.join(".testkit-target.stash");
    let cache_stashed = testkit_cache.is_dir();
    if cache_stashed {
        let _ = std::fs::remove_dir_all(&cache_stash);
        std::fs::rename(&testkit_cache, &cache_stash)
            .map_err(|e| format!("stash {}: {e}", testkit_cache.display()))?;
    }
    for rel in REGEN_WIPE {
        let path = workers_out.join(rel);
        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|e| format!("wipe {}: {e}", path.display()))?;
        } else if path.is_file() {
            std::fs::remove_file(&path).map_err(|e| format!("wipe {}: {e}", path.display()))?;
        }
    }
    if cache_stashed {
        std::fs::create_dir_all(&testkit_dir)
            .map_err(|e| format!("recreate {}: {e}", testkit_dir.display()))?;
        std::fs::rename(&cache_stash, &testkit_cache)
            .map_err(|e| format!("restore {}: {e}", testkit_cache.display()))?;
    }
    for rel in REGEN_WIPE_FILES {
        let path = workers_out.join(rel);
        if path.is_file() {
            std::fs::remove_file(&path).map_err(|e| format!("wipe {}: {e}", path.display()))?;
        }
    }
    let mut cmd = std::process::Command::new("cargo");
    let mut args = vec![
        "run".to_string(),
        "--release".to_string(),
        "-p".to_string(),
        "gate-graph".to_string(),
        "--".to_string(),
        "run".to_string(),
    ];
    for file in &config.manifest.mox_files {
        args.push("--mox-files".to_string());
        args.push(config.root_dir.join(file).to_string_lossy().into_owned());
    }
    args.push("--ddd-files".to_string());
    args.push(
        config
            .root_dir
            .join("design/leave.ddd")
            .to_string_lossy()
            .into_owned(),
    );
    // Issue #810: the inventory design carries the machine-bearing entity
    // the workers create leg pins.
    args.push("--ddd-files".to_string());
    args.push(
        config
            .root_dir
            .join("design/inventory.ddd")
            .to_string_lossy()
            .into_owned(),
    );
    args.push("--config".to_string());
    args.push(
        config
            .root_dir
            .join(
                config
                    .manifest
                    .domain_config
                    .clone()
                    .unwrap_or_else(|| "domains.toml".into()),
            )
            .to_string_lossy()
            .into_owned(),
    );
    args.push("--profile".to_string());
    args.push("gate-workers".to_string());
    args.push("--output".to_string());
    args.push(workers_out.to_string_lossy().into_owned());
    cmd.args(&args).current_dir(&config.root_dir);
    let out = cmd
        .output()
        .map_err(|e| format!("spawn cargo (generate): {e}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if !out.status.success() {
        return Err(format!(
            "workers regeneration failed — errors:\n{}",
            text.lines()
                .filter(|l| l.contains("error") || l.contains("Error"))
                .take(25)
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    // The post_generate hooks ride the temp manifest (the fixture's
    // hand-authored 409 contract is seeded into the generated hurl dir).
    codegraph_ops::ext::run_hooks(
        config,
        "post_generate",
        codegraph_ops::ext::HookPolicy::PerHook,
    )
    .await
    .map_err(|e| format!("post_generate hooks failed: {e}"))?;
    Ok(format!("regenerated {} files-ish", text.lines().count()))
}

/// First-ever run bootstrap: the generated `testkit` harness crate only
/// exists after a generation. A cold wipe of generated-workers (fresh
/// checkout) regenerates once from here; later runs reuse it (the ops
/// generator rewrites the crate identically on every regeneration).
async fn ensure_testkit(config: &OpsConfig) -> Result<(), String> {
    let testkit = config.root_dir.join("generated-workers/testkit/Cargo.toml");
    if !testkit.is_file() {
        println!(
            "bootstrap: generated-workers/testkit missing — generating once (cold driver build)…"
        );
        regenerate_workers_output(config).await?;
    }
    assert!(
        testkit.is_file(),
        "generation must emit the testkit crate (the `ops` generator is in the plan)"
    );
    ensure_testkit_standalone(&testkit)
}

/// Detach the generated testkit crate from every enclosing cargo workspace
/// (the review-gate precedent of patching generated manifests): the fixture
/// workspace excludes `generated-workers/`, but cargo keeps walking up past
/// an exclusion while an outer workspace exists — and inside this
/// repository the codegraph workspace sits above the fixture, so the
/// un-owned crate errors with "believes it's in a workspace when it's
/// not". An empty `[workspace]` table makes the crate its own workspace
/// root. Idempotent; the ops generator rewrites the manifest (without the
/// table) on every regeneration, so this runs before every testkit build.
fn ensure_testkit_standalone(testkit_manifest: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(testkit_manifest)
        .map_err(|e| format!("read {}: {e}", testkit_manifest.display()))?;
    if text.contains("[workspace]") {
        return Ok(());
    }
    let patched = format!(
        "{text}\n# Patched by the workers live gate: detach from enclosing workspaces.\n\
         [workspace]\n"
    );
    std::fs::write(testkit_manifest, patched)
        .map_err(|e| format!("patch {}: {e}", testkit_manifest.display()))
}

/// Asserted `HTTP <code>` statuses of a hurl source, in file order.
fn asserted_statuses(source: &str) -> Vec<u16> {
    source
        .lines()
        .filter_map(|l| {
            l.trim()
                .strip_prefix("HTTP ")
                .and_then(|rest| rest.split_whitespace().next())
                .and_then(|c| c.parse::<u16>().ok())
        })
        .collect()
}

/// A hurl file passed iff its test log carries the `Success` line (the
/// suite writes one log per run file under test-results/hurl/).
fn hurl_log_passed(log: &str) -> bool {
    log.lines().any(|l| l.trim().starts_with("Success "))
}

/// THE genuine-mix assertion: a passing hurl file proves its server
/// responses matched every asserted status, so the mix over the PASSED
/// files' asserted inventories is the mix the topology actually served.
fn assert_genuine_status_mix(fixture: &Path) -> Result<Vec<String>, String> {
    let logs_dir = fixture.join("test-results/hurl");
    let sources_dir = fixture.join("generated-workers/hurl");
    let mut passed: Vec<(String, Vec<u16>)> = Vec::new();
    let mut seen_logs = 0usize;
    let entries =
        std::fs::read_dir(&logs_dir).map_err(|e| format!("read {}: {e}", logs_dir.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        seen_logs += 1;
        let log =
            std::fs::read_to_string(&path).map_err(|e| format!("read {}: {e}", path.display()))?;
        if !hurl_log_passed(&log) {
            return Err(format!(
                "hurl file failed: {} — log tail:\n{}",
                path.display(),
                tail(&log, 30)
            ));
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .trim_end_matches(".log")
            .to_string();
        let source = std::fs::read_to_string(sources_dir.join(&name))
            .map_err(|e| format!("read generated hurl source {name}: {e}"))?;
        passed.push((name, asserted_statuses(&source)));
    }
    if seen_logs == 0 {
        return Err(format!(
            "no hurl logs under {} — the suite never ran the contracts",
            logs_dir.display()
        ));
    }

    let mut inventory: Vec<u16> = passed.iter().flat_map(|(_, s)| s.iter().copied()).collect();
    inventory.sort_unstable();
    inventory.dedup();

    // 200/201 CRUD legs: at least one per-entity contract.
    let crud = passed.iter().any(|(name, statuses)| {
        !name.contains("_actions")
            && !name.starts_with("90_")
            && !name.starts_with("91_")
            && (statuses.contains(&200) || statuses.contains(&201))
    });
    // 409: the hand-authored workflow contract, both wrong-state edges.
    let workflow = passed
        .iter()
        .filter(|(name, _)| name == "90_workflow_transition_409.hurl")
        .find(|(_, statuses)| {
            statuses.iter().filter(|s| **s == 409).count() >= 2 && statuses.contains(&200)
        });
    // Issue #1131: the hand-written function — its rows are the caller's
    // organization's, a refusal keeps its status, a failure is a 500.
    let function = passed
        .iter()
        .filter(|(name, _)| name == "91_manual_function.hurl")
        .any(|(_, statuses)| *statuses == [201, 200, 200, 401, 422, 500]);
    // 501: the service-op seam in a generated actions contract.
    let seam = passed
        .iter()
        .any(|(name, statuses)| name.ends_with("_actions.hurl") && statuses.contains(&501));

    let mut report: Vec<String> = passed
        .iter()
        .map(|(name, statuses)| format!("{name}: {:?}", statuses))
        .collect();
    report.sort();

    if !crud {
        return Err(format!(
            "no passed per-entity contract with a 200/201 leg — inventories:\n{}",
            report.join("\n")
        ));
    }
    if workflow.is_none() {
        return Err(format!(
            "90_workflow_transition_409.hurl must pass with both its 409 edges \
             (back-transition + terminal replay) and its 200s — inventories:\n{}",
            report.join("\n")
        ));
    }
    if !function {
        return Err(format!(
            "91_manual_function.hurl must pass — inventories:\n{}",
            report.join("\n")
        ));
    }
    if !seam {
        return Err(format!(
            "no passed *_actions.hurl with a 501 seam — the `.ddd` notify op \
             must lower to the 501 contract — inventories:\n{}",
            report.join("\n")
        ));
    }
    for expected in [409u16, 501] {
        assert!(
            inventory.contains(&expected),
            "the served-status inventory must contain {expected}: {inventory:?}"
        );
    }
    assert!(
        inventory.contains(&200) || inventory.contains(&201),
        "the served-status inventory must contain a 2xx create/read: {inventory:?}"
    );
    println!("hurl files passed (statuses per file):");
    for line in &report {
        println!("  {line}");
    }
    println!("served-status inventory: {inventory:?}");
    Ok(report)
}

/// The `auth` objects `0001_basejump_install.sql` references. Supabase creates
/// them in the `postgres` database only, so without this the scratch database
/// has no BaseJump and `GET /auth/memberships` answers 500. The same shim as
/// `boot_migration_tests`.
const AUTH_SHIM_SQL: &str = r#"
CREATE SCHEMA IF NOT EXISTS auth;
CREATE TABLE IF NOT EXISTS auth.users (id uuid PRIMARY KEY, email text);
CREATE OR REPLACE FUNCTION auth.uid() RETURNS uuid
    LANGUAGE sql STABLE AS $$
    SELECT nullif(current_setting('request.jwt.claim.sub', true), '')::uuid
$$;
"#;

/// The live gate: ensure the fixture stack → scratch database →
/// regenerate → run the harness's workers suite through the generated
/// testkit → assert results + the genuine status mix → drop the scratch db.
async fn run_live_gate() -> Result<(), String> {
    let fixture = fixture_dir();
    ensure_supabase_up(&fixture).await?;

    let admin = supabase_admin_target();
    codegraph_ops::db::psql_query(&admin, "SELECT 1")
        .await
        .map_err(|e| {
            format!(
                "fixture Supabase postgres not reachable at {}: {e}",
                admin.url()
            )
        })?;

    let scratch = scratch_db_name();
    codegraph_ops::db::psql_exec(&admin, &format!("CREATE DATABASE {scratch};"))
        .await
        .map_err(|e| format!("create scratch database: {e}"))?;
    println!("scratch database: {scratch}");

    let scratch_target = PgTarget {
        db: scratch.clone(),
        ..supabase_admin_target()
    };
    let result = match codegraph_ops::db::psql_exec(&scratch_target, AUTH_SHIM_SQL).await {
        Ok(_) => run_suite_on_scratch(&admin, &scratch).await,
        Err(e) => Err(format!("install the auth shim: {e}")),
    };

    // Teardown: drop the scratch db (best effort); the stack stays up.
    let _ = codegraph_ops::db::psql_exec(
        &admin,
        &format!("DROP DATABASE IF EXISTS {scratch} WITH (FORCE);"),
    )
    .await;

    result
}

/// The gate body after the scratch database exists — split out so the
/// caller can drop the database no matter how this finishes.
async fn run_suite_on_scratch(_admin: &PgTarget, scratch: &str) -> Result<(), String> {
    let fixture = fixture_dir();
    let manifest_path = fixture_manifest_path();
    let fixture_manifest = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("read fixture manifest: {e}"))?;
    let retargeted = retarget_manifest_at_scratch(&fixture_manifest, scratch);

    let temp =
        tempfile::NamedTempFile::new_in(&fixture).map_err(|e| format!("temp manifest: {e}"))?;
    std::fs::write(temp.path(), &retargeted).map_err(|e| format!("write temp manifest: {e}"))?;

    // Validate through the harness's own config loader before any build.
    let config = OpsConfig::load(temp.path()).map_err(|e| format!("temp manifest invalid: {e}"))?;
    if config.api_db.db != scratch {
        return Err("the api db must be the scratch database".to_string());
    }

    // Regenerate (stage-2 parity, wipe first), then bootstrap the testkit
    // crate when a fresh checkout hasn't generated it yet.
    println!("regenerating generated-workers from the current templates…");
    regenerate_workers_output(&config).await?;
    ensure_testkit(&config).await?;

    // Fast pre-flight: the contract files the mix assertion depends on
    // must have been emitted — failing here (seconds) avoids spending the
    // 11-crate worker build on a run that could never pass.
    let generated_hurl = config.root_dir.join("generated-workers/hurl");
    let entries: Vec<String> = std::fs::read_dir(&generated_hurl)
        .map_err(|e| format!("generated hurl dir missing: {e}"))?
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    if !entries.iter().any(|f| f.ends_with("_actions.hurl")) {
        return Err(format!(
            "the regenerated fixture must carry a service-op actions contract \
             (the `notify` 501 seam) — got {entries:?}"
        ));
    }
    if !entries
        .iter()
        .any(|f| f == "90_workflow_transition_409.hurl")
    {
        return Err(format!(
            "the hand-authored 90_workflow_transition_409.hurl must be seeded \
             into the generated hurl dir by the post_generate hook — got {entries:?}"
        ));
    }
    if !entries.iter().any(|f| f == "91_manual_function.hurl") {
        return Err(format!(
            "the hand-authored 91_manual_function.hurl must be seeded into the \
             generated hurl dir by the post_generate hook — got {entries:?}"
        ));
    }
    let entity_contracts = entries
        .iter()
        .filter(|f| {
            let stem = f.trim_end_matches(".hurl");
            stem.len() >= 3
                && stem.as_bytes()[0].is_ascii_digit()
                && stem.as_bytes()[1].is_ascii_digit()
                && !f.ends_with("_actions.hurl")
                && !stem.starts_with('0')
                && !stem.starts_with("90_")
                && !stem.starts_with("91_")
        })
        .count();
    if entity_contracts < 10 {
        return Err(format!(
            "each of the 10 entities must ship a per-entity contract (got \
             {entity_contracts} of {entries:?})"
        ));
    }

    let results_path = std::env::temp_dir().join("workers-gate-results.json");
    let suite_log = std::env::temp_dir().join("workers-gate-suite.log");
    let _ = std::fs::remove_file(&results_path);
    let _ = std::fs::remove_file(&suite_log);

    // Issue #694: the mix assertion below reads `test-results/hurl/*.log`, and
    // the suite only writes a log for a file it RAN. A log left by a previous
    // run would prove a contract this run never executed (the same stale-read
    // class as the hurl dir itself), so clear the directory first.
    let stale_logs = fixture.join("test-results/hurl");
    if stale_logs.is_dir() {
        std::fs::remove_dir_all(&stale_logs)
            .map_err(|e| format!("clear stale hurl logs {}: {e}", stale_logs.display()))?;
    }

    println!(
        "running the generated testkit (`api --workers --skip-generate`) against {scratch} — \
         first run cold-builds 11 worker crates, be patient…"
    );
    let mut cmd = std::process::Command::new("cargo");
    cmd.args([
        "run",
        "--release",
        "--manifest-path",
        &config
            .root_dir
            .join("generated-workers/testkit/Cargo.toml")
            .to_string_lossy(),
        "--",
        "--config",
        &temp.path().to_string_lossy(),
        "api",
        "--workers",
        // The gate drives the regeneration itself (see
        // `regenerate_workers_output` for why the suite's own stage can't
        // resolve the wrapper workspace from inside this repository).
        "--skip-generate",
        "--results",
        &results_path.to_string_lossy(),
    ])
    .current_dir(&fixture);
    let output = cmd
        .output()
        .map_err(|e| format!("spawn cargo (testkit): {e}"))?;
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let _ = std::fs::write(&suite_log, &combined);

    // ── migration contract: the suite tolerates failures — the gate
    //    does NOT (a failed migration means a half-migrated schema).
    let migrations_line = combined
        .lines()
        .find(|l| l.contains("Migrations:") && l.contains("applied,"))
        .map(|l| l.to_string());
    if let Some(line) = &migrations_line {
        // Parse AFTER the `Migrations:` marker — the counter line carries
        // ANSI color codes whose digits must not pollute the split.
        let rest = &line[line.find("Migrations:").unwrap()..];
        let numbers: Vec<u64> = rest
            .split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse().ok())
            .collect();
        if let Some(applied) = numbers.first()
            && *applied == 0
        {
            return Err(format!("the suite applied zero migrations (line: {line})"));
        }
        if let Some(failed) = numbers.get(1)
            && *failed != 0
        {
            return Err(format!(
                "migration failures must be 0 (line: {line}) — the workers \
                 suite tolerates them, this gate does not"
            ));
        }
    }
    if combined.contains("migration file(s) failed") {
        return Err(format!(
            "the suite reported tolerated migration failures — full log: {}",
            suite_log.display()
        ));
    }

    if !output.status.success() {
        let early = std::fs::read_to_string(&results_path).ok();
        return Err(format!(
            "testkit api --workers failed ({})\n--- results ---\n{}\n--- suite output tail ---\n{}",
            output.status,
            early.unwrap_or_default(),
            tail(&combined, 120)
        ));
    }

    // ── results contract ──────────────────────────────────────────────
    let results: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(&results_path)
            .map_err(|e| format!("read results {}: {e}", results_path.display()))?,
    )
    .map_err(|e| format!("parse results: {e}"))?;
    if results["suite"] != "workers" {
        return Err(format!(
            "the results report must be the workers suite's: {results}"
        ));
    }
    let failed = results["failed"].as_u64().unwrap_or(u64::MAX);
    if failed != 0 {
        return Err(format!(
            "the workers suite must report zero failures:\n{}",
            serde_json::to_string_pretty(&results).unwrap_or_default()
        ));
    }
    if results["exit"] != 0 {
        return Err(format!("results exit must be 0: {results}"));
    }

    // ── the genuine status mix ────────────────────────────────────────
    let report = assert_genuine_status_mix(&fixture)?;

    println!("suite output tail:\n{}", tail(&combined, 30));
    println!("ALL GATE ASSERTIONS PASSED (workers topology over Supabase)");
    println!("status inventory: {}", report.len());
    Ok(())
}

/// The live gate (ignored; the nightly lane).
#[tokio::test]
#[ignore = "requires npx + the pinned Supabase CLI + docker + psql + hurl and a (cold) build of the fixture workers topology"]
async fn workers_live_gate_supabase_stack_runs_the_full_workers_suite() {
    if skip_if_no_tooling() {
        return;
    }
    run_live_gate().await.unwrap_or_else(|err| panic!("{err}"));
}
