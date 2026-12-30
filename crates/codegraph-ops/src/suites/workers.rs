//! Workers-topology suite (port of hr-platform `dual-test.sh` Test B):
//! regenerate the `workers-cornucopia` profile (one Cloudflare Worker crate
//! per domain + a gateway) → reset/migrate/seed the Supabase database → build
//! the worker workspace → boot per-domain workers + gateway → gateway smoke +
//! hurl contract tests through the gateway → teardown.
//!
//! Deviations from the bash original: missing worker binaries fail the run
//! instead of being skipped silently, the gateway port and the worker port
//! range are preflight-checked, and every hurl skip carries its reason.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::OpsConfig;
use crate::db::{
    psql_exec, psql_exec_file, psql_exec_file_ok, psql_exec_file_with_vars, psql_query,
};
use crate::error::{OpsError, OpsResult};
use crate::ext::{HookPolicy, run_hooks};
use crate::output;
use crate::proc::{ManagedProcess, Supervisor};
use crate::suites::api::{
    TestCounters, http_get_body, http_post_body, http_status, hurl_error_excerpt, hurl_log_path,
    hurl_suite_passed, parse_requests, provision_api_key, provision_read_only_api_key, smoke_body,
    smoke_route, write_hurl_log,
};
use crate::wait::wait_for_url;

/// Regeneration profile for the workers topology. Suite constant — the
/// manifest `profile` stays on the monolith suites' choice.
const PROFILE: &str = "workers-cornucopia";

/// Generated workers output directory (relative to `root_dir`).
const OUTPUT_DIR: &str = "generated-workers";

/// Cargo workspace inside the generated output producing the binaries.
const WORKERS_SUBDIR: &str = "workers";

/// Gateway listen port (mirrors dual-test.sh). Also swept by `clean` — the
/// workers-suite generalization is deferred, so `clean` shares these
/// constants rather than manifest plumbing.
pub const GATEWAY_PORT: u16 = 8787;

/// First per-domain worker port; worker *i* binds `3001 + i`.
pub const WORKER_BASE_PORT: u16 = 3001;

/// Domain worker crates in generation (port) order.
pub const WORKER_DOMAINS: &[&str] = &[
    "assessments",
    "benefits",
    "common",
    "compensation",
    "compliance",
    "interviewing",
    "payroll",
    "recruiting",
    "screening",
    "timecard",
    "wellness",
];

/// Infrastructure schemas created before migrations on plain Postgres (the
/// Supabase stack normally provides `api_keys_private` via basejump setup).
const INFRA_SCHEMAS: &[&str] = &["platform", "api_keys_private"];

/// hurl files skipped by default on the workers topology, with the reason
/// logged for each. RLS isolation and webhooks are covered by the monolith
/// suites; compliance routes are hr-extensions monolith-only (verified
/// failing through the workers gateway).
const DEFAULT_HURL_SKIPS: &[(&str, &str)] = &[
    (
        "08_rls_isolation.hurl",
        "RLS isolation runs via the monolith api suite",
    ),
    (
        "12_webhook_extensions.hurl",
        "webhooks run via the monolith suites",
    ),
    (
        "10_compliance_rules.hurl",
        "compliance routes are hr-extensions monolith-only",
    ),
    (
        "11_compliance_check.hurl",
        "compliance routes are hr-extensions monolith-only",
    ),
    (
        "12b_ird_sync_review.hurl",
        "ird suite runs via the monolith api suite (ird mock sidecar + api-key harness vars)",
    ),
    (
        "13_ird_rls_isolation.hurl",
        "ird suite runs via the monolith api suite (ird mock sidecar + api-key harness vars)",
    ),
    (
        "14_ird_connection_lifecycle.hurl",
        "ird suite runs via the monolith api suite (ird mock sidecar + api-key harness vars)",
    ),
    (
        "15_ird_employment_sync.hurl",
        "ird suite runs via the monolith api suite (ird mock sidecar + api-key harness vars)",
    ),
    (
        "16_ird_ei_filing.hurl",
        "ird suite runs via the monolith api suite (ird mock sidecar + api-key harness vars)",
    ),
    (
        "17_ird_events_inbox.hurl",
        "ird suite runs via the monolith api suite (ird mock sidecar + api-key harness vars)",
    ),
];

/// Generated output entries wiped before regeneration (mirrors dual-test.sh
/// B1, plus `hurl` per issue #694). The manifest's `clean-generated`
/// pre_generate hook only targets the monolith `generated-candidate/` paths,
/// so the workers output is wiped here.
///
/// The wipe is generation-root-wide, which includes the generated hurl
/// contracts. A consumer with HAND-AUTHORED hurl files re-seeds them via a
/// `post_generate` hook (the workers gate fixture's
/// `90_workflow_transition_409.hurl` seed is the reference pattern) — the
/// harness cannot know which hurl files are hand-authored, and
/// snapshot-restore is deliberately NOT used: restoring the pre-wipe dir
/// resurrects stale numbered contracts from an older generation, which the
/// suite then hurl's against the new app (the #687 class).
///
/// The `testkit` crate is deliberately NOT wiped: regeneration rewrites its
/// files identically and leaving it untouched preserves its `target/` cargo
/// cache across every run (the workers gate, whose own wipe covers
/// `testkit`, stash-renames that cache around the wipe to the same effect).
const REGEN_WIPE: &[&str] = &[
    "src",
    "workers",
    "migrations",
    "queries",
    "cornucopia-queries",
    "cli",
    "ui",
    "hurl",
    "Cargo.toml",
];

/// Gateway readiness wait (seconds).
const GATEWAY_WAIT_SECS: u64 = 30;

/// Default test orgs (mirror the manifest hurl org ids / api-seed.sql).
const DEFAULT_ORG_A: &str = "00000000-0000-0000-0000-000000000001";
const DEFAULT_ORG_B: &str = "00000000-0000-0000-0000-000000000002";

/// The resolved workers plan: manifest `[workers]` overrides with the
/// harness's historical hr-specs defaults as fallbacks.
#[derive(Debug, Clone)]
struct WorkerPlan {
    profile: String,
    output_dir: PathBuf,
    domains: Vec<String>,
    binary_prefix: String,
    gateway_port: u16,
    worker_base_port: u16,
}

fn worker_plan(config: &OpsConfig) -> WorkerPlan {
    let workers = config.manifest.workers.as_ref();
    let domains = workers
        .filter(|w| !w.domains.is_empty())
        .map(|w| w.domains.clone())
        .unwrap_or_else(|| WORKER_DOMAINS.iter().map(|d| d.to_string()).collect());
    WorkerPlan {
        profile: workers
            .and_then(|w| w.profile.clone())
            .unwrap_or_else(|| PROFILE.to_string()),
        output_dir: workers
            .and_then(|w| w.output_dir.clone())
            .unwrap_or_else(|| PathBuf::from(OUTPUT_DIR)),
        domains,
        binary_prefix: workers
            .and_then(|w| w.binary_prefix.clone())
            .unwrap_or_else(|| config.manifest.app_name.clone()),
        gateway_port: workers.and_then(|w| w.gateway_port).unwrap_or(GATEWAY_PORT),
        worker_base_port: workers
            .and_then(|w| w.worker_base_port)
            .unwrap_or(WORKER_BASE_PORT),
    }
}

/// Arguments for the workers suite.
#[derive(Debug, Clone)]
pub struct WorkersArgs {
    pub keep: bool,
    pub skip_generate: bool,
    pub release: bool,
    /// Write a machine-readable `--results` JSON report to this path.
    pub results_file: Option<String>,
    /// Warn instead of failing when the generator rev in the workers output's
    /// `.codegraph-manifest.json` differs from this testkit's pinned rev.
    pub allow_gen_rev_mismatch: bool,
    /// Reuse registry-known services already running on needed ports instead
    /// of taking them over.
    pub reuse: bool,
}

/// Port for the worker at 0-based index `i`: `3001 + i`.
pub fn worker_port(i: u16) -> u16 {
    WORKER_BASE_PORT + i
}

/// Gateway upstream env var name for a domain, using the same `-` → `_` +
/// uppercase mapping the generated gateway applies to route bindings.
fn gateway_env_name(domain: &str) -> String {
    format!("GATEWAY_UPSTREAM_{}", gateway_binding(domain))
}

/// The gateway's service binding for `domain`.
pub(crate) fn gateway_binding(domain: &str) -> String {
    domain.replace('-', "_").to_ascii_uppercase()
}

/// The bindings a `/health/all` body reports under `services`.
fn health_all_bindings(body: &str) -> Option<std::collections::BTreeSet<String>> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    Some(
        value
            .get("services")?
            .as_object()?
            .keys()
            .cloned()
            .collect(),
    )
}

/// Skip reason for a hurl file on the workers topology: `Some(reason)` when
/// the file must not run. Default skips carry their specific explanation and
/// match EXACTLY (they name consumer hand-authored files; an unnumbered match
/// could swallow a generated contract with the same suffix). Manifest
/// `hurl.skip` entries match on the unnumbered key too (issue #899) and fall
/// back to the generic reason.
fn skip_reason(name: &str, manifest_skip: &[String]) -> Option<String> {
    if let Some((_, reason)) = DEFAULT_HURL_SKIPS.iter().find(|(f, _)| *f == name) {
        return Some((*reason).to_string());
    }
    if manifest_skip
        .iter()
        .any(|s| codegraph_config::ops_manifest::hurl_skip_matches(s, name))
    {
        return Some("manifest hurl.skip".to_string());
    }
    None
}

/// Run the workers-topology suite. Returns Err(TestFailure) if any check
/// failed.
pub async fn run_workers(config: &OpsConfig, args: &WorkersArgs) -> OpsResult<()> {
    run_workers_inner(config, args).await
}

async fn run_workers_inner(config: &OpsConfig, args: &WorkersArgs) -> OpsResult<()> {
    let mut counters = TestCounters::new();
    let plan = worker_plan(config);
    let output_dir = &plan.output_dir;
    let gateway_port = plan.gateway_port;
    let worker_base_port = plan.worker_base_port;
    let worker_domains = &plan.domains;
    let binary_prefix = &plan.binary_prefix;
    let workers_out = config.root_dir.join(output_dir);

    // ---- 0. Supabase stack ----
    // The workers topology targets the same Supabase-provisioned database as
    // the api and e2e suites ([database.api]); all migrations, including the
    // basejump/pgmq platform files, apply against it.
    output::section("0. Supabase stack");
    config.metrics.begin("Supabase");
    match config.supabase_dir.as_ref() {
        Some(dir) => crate::suites::e2e::supabase_ensure_up(config, dir).await?,
        None => {
            return Err(OpsError::TestFailure(
                "[supabase] dir missing in manifest — the workers suite needs the stack".into(),
            ));
        }
    }
    config.metrics.end();
    run_hooks(config, "pre_db", HookPolicy::PerHook).await?;

    // ---- 1. Preflight ----
    output::section("1. Preflight");
    config.metrics.begin("Preflight");

    match psql_query(&config.api_db, "SELECT 1").await {
        Ok(_) => counters.pass("Postgres running"),
        Err(_) => {
            counters.fail_test("Postgres not reachable");
            return Err(OpsError::TestFailure(
                "preflight failed: Postgres not reachable".into(),
            ));
        }
    }

    let has_hurl = Command::new("hurl")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if has_hurl {
        counters.pass("hurl installed");
    } else {
        counters.fail_test("hurl not found");
        return Err(OpsError::MissingTool(
            "hurl",
            "install hurl or set manifest.hurl = none",
        ));
    }

    // Registry-aware preflight: a leaked `--keep` worker/gateway is taken
    // over by default (killed via its registry pid) or reused with --reuse.
    let mut reused_ports: HashSet<u16> = HashSet::new();
    for port in std::iter::once(gateway_port)
        .chain((0..worker_domains.len() as u16).map(|i| worker_base_port + i))
    {
        match crate::preflight::ensure_port_available(&config.root_dir, port, args.reuse) {
            Ok(outcome) => {
                if outcome.reused() {
                    reused_ports.insert(port);
                }
            }
            Err(e) => {
                counters.fail_test(e.to_string());
                return Err(e);
            }
        }
    }
    if reused_ports.is_empty() {
        counters.pass(format!(
            "Ports free (gateway {gateway_port}, workers {worker_base_port}..{})",
            worker_base_port + (worker_domains.len() as u16 - 1)
        ));
    } else {
        counters.pass(format!(
            "Ports resolved ({} reused via --reuse)",
            reused_ports.len()
        ));
    }
    config.metrics.end();

    // ---- 2. Regenerate (workers profile) ----
    output::section("2. Regenerate (workers profile)");
    config.metrics.begin("Regenerate (workers)");
    if args.skip_generate {
        output::info("Generation skipped (--skip-generate)");
        config.metrics.skip("--skip-generate");
    } else {
        let Some(graph) = config.manifest.graph_binary.as_deref() else {
            return Err(OpsError::Config(
                "workers suite requires manifest.graph_binary (or run with --skip-generate)"
                    .to_string(),
            ));
        };
        run_hooks(config, "pre_generate", HookPolicy::PerHook).await?;
        // The manifest's clean-generated hook targets generated-candidate
        // paths, so wipe the workers output here (dual-test.sh B1).
        wipe_stale_output(&workers_out)?;
        output::info(format!(
            "Wiped stale workers output under {}",
            workers_out.display()
        ));
        let (ok, output_text) = regenerate(config, graph, &workers_out, &plan.profile);
        if !ok {
            counters.fail_test("Regeneration failed");
            for line in output_text.lines().filter(|l| l.contains("error")).take(10) {
                println!("    {line}");
            }
            return Err(OpsError::TestFailure(
                "workers regeneration failed (see errors above)".into(),
            ));
        }
        counters.pass("Workers output regenerated");
        // #357: the freshly written manifest names the generator rev — a
        // stale graph binary is a hard error before the build/DB stages.
        if let Err(e) =
            crate::freshness::check_generator_rev(&workers_out, args.allow_gen_rev_mismatch)
        {
            counters.fail_test(e.to_string());
            return Err(e);
        }
        // post_generate hooks may be monolith-specific (the hr-specs repin
        // hook only touches generated-candidate) — warn, never abort
        // (WarnOnly: `fatal = true` cannot escalate past this).
        if let Err(e) = run_hooks(config, "post_generate", HookPolicy::WarnOnly).await {
            output::warn(format!("post_generate hook failed (continuing): {e}"));
        }
        config.metrics.end();
    }

    // ---- 3. Database (plain Postgres) ----
    output::section("3. Database");
    config.metrics.begin("DB reset + migrate + seed");

    if let Some(reset) = &config.manifest.database.api.reset_sql {
        let reset_path = config.root_dir.join(reset);
        let _ = psql_exec_file_ok(&config.api_db, &reset_path).await;
        counters.pass(format!("Reset applied ({})", reset.display()));
    }

    let schemas_sql = worker_domains
        .iter()
        .map(|s| s.as_str())
        .chain(INFRA_SCHEMAS.iter().copied())
        .map(|s| format!("CREATE SCHEMA IF NOT EXISTS {s};"))
        .collect::<Vec<_>>()
        .join(" ");
    match psql_exec(&config.api_db, &schemas_sql).await {
        Ok(()) => counters.pass(format!(
            "{} schemas ensured ({} domains + {} infra)",
            worker_domains.len() + INFRA_SCHEMAS.len(),
            worker_domains.len(),
            INFRA_SCHEMAS.len()
        )),
        Err(e) => output::warn(format!("schema creation failed (continuing): {e}")),
    }

    let (applied, failed) = apply_migrations(&workers_out.join("migrations"), &config.api_db).await;
    if failed > 0 {
        output::warn(format!("{failed} migration file(s) failed (tolerated)"));
    }
    counters.pass(format!("Migrations: {applied} applied, {failed} failed"));

    let org_a = hurl_org_id(config, "org_id_a", DEFAULT_ORG_A);
    let org_b = hurl_org_id(config, "org_id_b", DEFAULT_ORG_B);
    if let Some(seed) = &config.manifest.database.api.seed_sql {
        let seed_path = config.root_dir.join(seed);
        match psql_exec_file_with_vars(
            &config.api_db,
            &seed_path,
            &[("org_a_id", org_a.as_str()), ("org_b_id", org_b.as_str())],
        )
        .await
        {
            Ok(()) => counters.pass("Seed applied"),
            Err(e) => output::warn(format!("seed failed (continuing): {e}")),
        }
    }
    config.metrics.end();

    // ---- 4. Build workers workspace ----
    output::section("4. Build workers workspace");
    config.metrics.begin("Cargo build (workers)");
    let build_dir = workers_out.join(WORKERS_SUBDIR);
    if !build_dir.is_dir() {
        return Err(OpsError::PathNotFound(build_dir));
    }
    write_openapi_document(config, &mut counters, &build_dir, binary_prefix)?;
    let build_log = "/tmp/codegraph-ops-workers-build.log";
    let (ok, output_text) = cargo_build(&build_dir, args.release, &config.api_db.url());
    let _ = std::fs::write(build_log, &output_text);
    if !ok {
        counters.fail_test("cargo build (workers) failed");
        for line in output_text.lines().filter(|l| l.contains("error")).take(10) {
            println!("    {line}");
        }
        return Err(OpsError::TestFailure(format!(
            "workers cargo build failed — full output: {build_log}"
        )));
    }
    counters.pass("cargo build (workers workspace)");
    let bin_dir = build_dir
        .join("target")
        .join(if args.release { "release" } else { "debug" });
    let gateway_bin = bin_dir.join(format!("{binary_prefix}-gateway"));
    if !gateway_bin.is_file() {
        counters.fail_test("gateway binary missing");
        return Err(OpsError::TestFailure(format!(
            "no gateway binary at {} — build produced no hr-app-gateway",
            gateway_bin.display()
        )));
    }
    counters.pass(format!("Gateway binary ({})", gateway_bin.display()));
    config.metrics.end();

    // ---- 5-7. Boot + smoke + hurl (teardown runs on every path) ----
    let mut supervisor = Supervisor::new(args.keep);
    let stages = run_boot_and_tests(
        config,
        &mut counters,
        &bin_dir,
        &reused_ports,
        &mut supervisor,
        &plan,
    )
    .await;
    supervisor.shutdown_all().await;
    stages?;

    // ---- Summary ----
    let ok = summarize(&counters);
    if let Some(results_file) = &args.results_file {
        let mut report = crate::results::ResultsReport::new(
            "workers",
            &config.manifest_path,
            config.manifest.profile.as_deref(),
            &config.metrics,
        );
        report.passed = counters.passes;
        report.failed = counters.failures;
        report.failures = counters.failure_log.clone();
        report.exit = i32::from(!ok);
        let _ = report.write(std::path::Path::new(results_file));
    }
    if ok {
        Ok(())
    } else {
        Err(OpsError::TestFailure(format!(
            "{} of {} workers tests failed",
            counters.failures,
            counters.passes + counters.failures
        )))
    }
}

/// Boot the per-domain workers + gateway, then run the gateway smoke checks
/// and the hurl contract tests. The caller owns the supervisor and tears
/// everything down afterwards (both success and failure paths). `reused_ports`
/// (`--reuse`) lists ports served by registry-known prior processes — those
/// are NOT spawned, but the gateway still routes to them.
async fn run_boot_and_tests(
    config: &OpsConfig,
    counters: &mut TestCounters,
    bin_dir: &Path,
    reused_ports: &HashSet<u16>,
    supervisor: &mut Supervisor,
    plan: &WorkerPlan,
) -> OpsResult<()> {
    let gateway_port = plan.gateway_port;
    // ---- 5. Boot workers + gateway ----
    output::section("5. Boot workers + gateway");
    config.metrics.begin("Boot workers + gateway");

    let upstreams = boot_workers(config, bin_dir, reused_ports, supervisor, plan)?;
    if reused_ports.contains(&gateway_port) {
        output::warn(format!(
            "--reuse: gateway already running on port {gateway_port} — not booting a new one"
        ));
    } else {
        boot_gateway(config, bin_dir, supervisor, plan, &upstreams)?;
    }
    check_gateway_health(counters, gateway_port, &upstreams).await?;
    config.metrics.end();

    // ---- 6. Gateway smoke ----
    output::section("6. Gateway smoke");
    config.metrics.begin("Gateway smoke");

    let keys = provision_gateway_keys(config, counters).await?;

    match http_status(&format!("http://127.0.0.1:{gateway_port}/version"), &[]).await {
        Ok(200) => counters.pass("gateway /version -> 200"),
        Ok(status) => counters.fail_test(format!("gateway /version -> {status} (want 200)")),
        Err(e) => counters.fail_test(format!("gateway /version: {e}")),
    }
    // Issue #1155: a person can tell which build answers.
    let version_url = format!("http://127.0.0.1:{gateway_port}/version");
    match crate::suites::smoke::get_json(&version_url).await {
        Ok(Some(info)) if info["git_commit"].is_string() && info["build_time"].is_string() => {
            counters.pass("gateway /version names its commit and build time");
        }
        Ok(info) => counters.fail_test(format!(
            "gateway /version names no commit or build time: {info:?}"
        )),
        Err(e) => counters.fail_test(format!("gateway /version: {e}")),
    }

    let workers_dir = config.root_dir.join(&plan.output_dir).join(WORKERS_SUBDIR);
    if workers_dir.join("openapi-dump").is_dir() {
        check_openapi(config, counters, plan).await?;
    }

    if let Some(smoke) = &config.manifest.smoke {
        smoke_entity_routes(config, counters, gateway_port, smoke, &keys.main).await;
    } else {
        output::warn("no smoke entity configured — skipping curl smoke");
    }
    config.metrics.end();

    // ---- 7. Hurl contract tests (via gateway) ----
    output::section("7. Hurl contract tests (via gateway)");
    config.metrics.begin("Hurl (gateway)");

    if let Some(hurl) = &config.manifest.hurl {
        run_gateway_hurl(config, counters, gateway_port, hurl, &keys)?;
    } else {
        output::info("no hurl config — skipping hurl tests");
    }
    config.metrics.end();

    Ok(())
}

/// Spawns every domain worker that `--reuse` does not already serve, and
/// returns each domain's port.
fn boot_workers(
    config: &OpsConfig,
    bin_dir: &Path,
    reused_ports: &HashSet<u16>,
    supervisor: &mut Supervisor,
    plan: &WorkerPlan,
) -> OpsResult<Vec<(String, u16)>> {
    let worker_domains = &plan.domains;
    let binary_prefix = &plan.binary_prefix;
    let mut upstreams: Vec<(String, u16)> = Vec::with_capacity(worker_domains.len());
    for (i, domain) in worker_domains.iter().enumerate() {
        let port = plan.worker_base_port + i as u16;
        if reused_ports.contains(&port) {
            output::warn(format!(
                "--reuse: worker {domain} already running on port {port} — not booting a new one"
            ));
            upstreams.push(((*domain).to_string(), port));
            continue;
        }
        let binary = bin_dir.join(format!("{binary_prefix}-{domain}"));
        if !binary.is_file() {
            // Unlike dual-test.sh, which skipped missing binaries silently
            // (and left the gateway routing to a dead upstream), fail fast.
            return Err(OpsError::TestFailure(format!(
                "missing worker binary {} — all {} domain workers are required",
                binary.display(),
                worker_domains.len()
            )));
        }
        let mut cmd = Command::new(&binary);
        cmd.env("DATABASE_URL", config.api_db.url())
            .env("SUPABASE_JWT_SECRET", config.jwt_secret.clone())
            .env("BIND_ADDR", format!("127.0.0.1:{port}"));
        cmd.current_dir(&config.root_dir);
        let log_path = PathBuf::from(format!("/tmp/codegraph-ops-worker-{domain}.log"));
        let proc = ManagedProcess::spawn(cmd, &format!("worker {domain}"), &log_path)?;
        supervisor.add(proc);
        upstreams.push(((*domain).to_string(), port));
        output::info(format!(
            "worker {binary_prefix}-{domain} -> 127.0.0.1:{port}"
        ));
    }
    Ok(upstreams)
}

/// Spawns the gateway, routed to `upstreams`.
fn boot_gateway(
    config: &OpsConfig,
    bin_dir: &Path,
    supervisor: &mut Supervisor,
    plan: &WorkerPlan,
    upstreams: &[(String, u16)],
) -> OpsResult<()> {
    let gateway_bin = bin_dir.join(format!("{}-gateway", plan.binary_prefix));
    let mut gw_cmd = Command::new(&gateway_bin);
    gw_cmd.env("BIND_ADDR", format!("127.0.0.1:{}", plan.gateway_port));
    // The gateway serves the routes no domain owns itself — the
    // integration catalog (issue #521) and `/auth/*`, `/api-keys`
    // (issue #1094) — so it authenticates and reads the platform
    // database like the workers do.
    gw_cmd
        .env("DATABASE_URL", config.api_db.url())
        .env("SUPABASE_JWT_SECRET", config.jwt_secret.clone());
    for (domain, port) in upstreams {
        gw_cmd.env(gateway_env_name(domain), format!("http://127.0.0.1:{port}"));
    }
    // The UI is cross-origin (vite preview :5173 -> gateway :8787);
    // without the allowlist every browser write fails "Failed to
    // fetch" (issue #468; mirrors the e2e suite's Axum path).
    gw_cmd.env("CORS_ALLOWED_ORIGINS", config.ui_url());
    gw_cmd.current_dir(&config.root_dir);
    let gateway = ManagedProcess::spawn(
        gw_cmd,
        "gateway",
        Path::new("/tmp/codegraph-ops-gateway.log"),
    )?;
    supervisor.add(gateway);
    Ok(())
}

/// Waits for the gateway, then checks that `/health/all` reports exactly the
/// booted workers.
async fn check_gateway_health(
    counters: &mut TestCounters,
    gateway_port: u16,
    upstreams: &[(String, u16)],
) -> OpsResult<()> {
    if let Err(e) = wait_for_url(
        &format!("http://127.0.0.1:{gateway_port}/health"),
        GATEWAY_WAIT_SECS,
        "gateway",
    )
    .await
    {
        print_log_tail(Path::new("/tmp/codegraph-ops-gateway.log"), 20);
        return Err(e);
    }
    counters.pass(format!(
        "Gateway healthy ({} workers upstream)",
        upstreams.len()
    ));
    match http_get_body(&format!("http://127.0.0.1:{gateway_port}/health/all"), &[]).await {
        Ok((status, body)) if status == "200" => {
            counters.pass("/health/all -> 200");
            output::info(format!("/health/all: {body}"));
            // The gateway reports exactly the workers it binds (crewbase#116).
            let expected: std::collections::BTreeSet<String> = upstreams
                .iter()
                .map(|(domain, _)| gateway_binding(domain))
                .collect();
            match health_all_bindings(&body) {
                Some(reported) if reported == expected => {
                    counters.pass("/health/all lists exactly the booted workers")
                }
                Some(reported) => counters.fail_test(format!(
                    "/health/all lists {reported:?}, expected {expected:?}"
                )),
                None => {
                    counters.fail_test(format!("/health/all body is not a services map: {body}"))
                }
            }
        }
        Ok((status, _)) => counters.fail_test(format!("/health/all -> {status}")),
        Err(e) => counters.fail_test(format!("/health/all: {e}")),
    }
    Ok(())
}

/// The API keys the gateway smoke and the hurl contracts authenticate with.
struct GatewayKeys {
    main: String,
    /// A key of the second organization (the cross-tenant contract).
    org_b: Option<String>,
    /// A read-only key (the scope-denial contract).
    limited: Option<String>,
}

/// Provisions the keys. Only the main one is required.
///
/// Issue #828: the workers slice must exercise the scope-denial and
/// cross-tenant contracts, not skip them. They need the same two extra
/// keys the monolith api suite provisions (`api_key_limited` — a
/// read-only key, the P0403 `INSUFFICIENT_SCOPE` path that codegraph#810
/// mis-reported as a machine defect — and `api_key_b` under the second
/// org). Opt-in: `hurl.limited_key = true` + `hurl.org_id_b`.
async fn provision_gateway_keys(
    config: &OpsConfig,
    counters: &mut TestCounters,
) -> OpsResult<GatewayKeys> {
    let org_a = hurl_org_id(config, "org_id_a", DEFAULT_ORG_A);
    let main = match provision_api_key(config, &org_a, "ops-workers-key").await {
        Ok(key) => {
            counters.pass(format!(
                "API key provisioned (prefix: {})",
                &key[..key.len().min(7)]
            ));
            key
        }
        Err(_) => {
            counters.fail_test("could not provision API key");
            return Err(OpsError::TestFailure(
                "smoke failed: could not provision API key".into(),
            ));
        }
    };

    let hurl = config.manifest.hurl.as_ref();
    let mut org_b = None;
    if hurl.is_some_and(|h| h.org_id_b.is_some())
        && let Ok(key) = provision_api_key(
            config,
            &hurl_org_id(config, "org_id_b", DEFAULT_ORG_B),
            "ops-workers-key-b",
        )
        .await
    {
        counters.pass("Org B API key provisioned");
        org_b = Some(key);
    }
    let mut limited = None;
    if hurl.is_some_and(|h| h.limited_key) {
        if let Ok(key) =
            provision_read_only_api_key(config, &org_a, "ops-workers-key-limited").await
        {
            counters.pass("Read-only (limited) API key provisioned");
            limited = Some(key);
        } else {
            counters.fail_test("could not provision read-only API key");
        }
    }
    Ok(GatewayKeys {
        main,
        org_b,
        limited,
    })
}

/// The smoke entity's routes through the gateway: authentication, routing,
/// create, and repeated creates.
async fn smoke_entity_routes(
    config: &OpsConfig,
    counters: &mut TestCounters,
    gateway_port: u16,
    smoke: &codegraph_config::ops_manifest::OpsSmoke,
    api_key: &str,
) {
    let route = smoke_route(smoke);
    let base = format!(
        "http://127.0.0.1:{gateway_port}/api/{}",
        config.manifest.api_version
    );
    // Unauthenticated list must be rejected.
    match http_status(&format!("{base}/{route}"), &[]).await {
        Ok(401) => counters.pass("unauth list -> 401"),
        Ok(status) => counters.fail_test(format!("unauth list -> {status} (want 401)")),
        Err(e) => counters.fail_test(format!("unauth list: {e}")),
    }
    // An unknown domain is a gateway-level 404 (no upstream configured).
    match http_status(&format!("{base}/nonexistent/thing"), &[]).await {
        Ok(404) => counters.pass("unknown domain -> 404"),
        Ok(status) => counters.fail_test(format!("unknown domain -> {status} (want 404)")),
        Err(e) => counters.fail_test(format!("unknown domain: {e}")),
    }
    // Authenticated create through the gateway.
    let bearer = format!("Bearer {api_key}");
    let headers = vec![
        ("Authorization", bearer.as_str()),
        ("Content-Type", "application/json"),
    ];
    match http_post_body(&format!("{base}/{route}"), &smoke_body(smoke), &headers).await {
        Ok((status, _)) if status == "201" => {
            counters.pass(format!("POST /{route} -> 201"));
        }
        Ok((status, body)) => counters.fail_test(format!(
            "POST /{route} -> {status} (want 201): {}",
            body.lines().next().unwrap_or("")
        )),
        Err(e) => counters.fail_test(format!("POST /{route}: {e}")),
    }

    // Issue #810: the create path failed INTERMITTENTLY (a scope-less
    // probe key answered 500 "db error" on some calls, 201 on others —
    // codegraph#828), so one create proves nothing. Loop and fail on ANY
    // 5xx or transport error; a duplicate (409) is tolerated because a
    // consumer's smoke body may carry a unique value without `{{uuid}}`.
    const REPEAT_CREATES: usize = 50;
    match repeat_create_failure(&format!("{base}/{route}"), smoke, &headers, REPEAT_CREATES).await {
        Some(failure) => counters.fail_test(failure),
        None => counters.pass(format!("repeat create x{REPEAT_CREATES} -> no 5xx")),
    }
}

/// The first 5xx or transport error over `attempts` creates.
async fn repeat_create_failure(
    url: &str,
    smoke: &codegraph_config::ops_manifest::OpsSmoke,
    headers: &[(&str, &str)],
    attempts: usize,
) -> Option<String> {
    for attempt in 1..=attempts {
        match http_post_body(url, &smoke_body(smoke), headers).await {
            Ok((status, response)) => {
                let code: u16 = status.parse().unwrap_or(0);
                if code >= 500 || code == 0 {
                    return Some(format!(
                        "repeat create {attempt}/{attempts} -> {status} (5xx): {}",
                        response.lines().next().unwrap_or("")
                    ));
                }
            }
            Err(e) => return Some(format!("repeat create {attempt}/{attempts}: {e}")),
        }
    }
    None
}

/// Runs every hurl contract the manifest does not skip against the gateway.
fn run_gateway_hurl(
    config: &OpsConfig,
    counters: &mut TestCounters,
    gateway_port: u16,
    hurl: &codegraph_config::ops_manifest::OpsHurl,
    keys: &GatewayKeys,
) -> OpsResult<()> {
    let hurl_dir = config.root_dir.join(&hurl.dir);
    if !hurl_dir.is_dir() {
        output::warn(format!(
            "hurl dir {} missing — skipping",
            hurl_dir.display()
        ));
        return Ok(());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&hurl_dir)
        .map_err(OpsError::Io)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|x| x == "hurl"))
        .map(|e| e.path())
        .collect();
    files.sort();
    // Issue #899: a manifest skip entry naming no file is stale.
    let names: Vec<String> = files.iter().map(|f| file_name(f)).collect();
    for entry in hurl.unmatched_skips(&names) {
        output::warn(format!(
            "hurl skip entry {entry:?} matches no file in {} — stale [hurl].skip entry",
            hurl_dir.display()
        ));
    }
    let mut passed = 0usize;
    let mut failed = 0usize;
    for f in files {
        let name = file_name(&f);
        if let Some(reason) = skip_reason(&name, &hurl.skip) {
            output::info(format!("skip {name} ({reason})"));
            continue;
        }
        match run_hurl_file(config, gateway_port, keys, &f) {
            Ok(requests) => {
                passed += 1;
                counters.pass(format!("{name} ({requests} request(s))"));
            }
            Err(output_text) => {
                failed += 1;
                counters.fail_test(format!(
                    "{name} — full output: {}",
                    hurl_log_path(config, &name).display()
                ));
                for line in hurl_error_excerpt(&output_text) {
                    println!("    {line}");
                }
            }
        }
    }
    output::info(format!(
        "hurl via gateway: {passed} passed, {failed} failed"
    ));
    Ok(())
}

/// Runs one contract and logs its output. `Ok` carries the request count,
/// `Err` the output (or the spawn error).
fn run_hurl_file(
    config: &OpsConfig,
    gateway_port: u16,
    keys: &GatewayKeys,
    file: &Path,
) -> Result<usize, String> {
    let mut cmd = Command::new("hurl");
    cmd.arg("--test");
    // Issues #828 + #846: the scope-denial (P0403 → 403) and
    // cross-tenant (404) contracts run here too, so the variable
    // set is shared with the monolith api suite's vocabulary
    // (`api_key`/`api_key_a`/`api_key_b`/`api_key_limited`).
    for variable in gateway_hurl_variables(
        &format!("http://127.0.0.1:{gateway_port}"),
        &keys.main,
        keys.org_b.as_deref(),
        keys.limited.as_deref(),
    ) {
        cmd.arg("--variable").arg(variable);
    }
    cmd.arg(file);
    let out = cmd.output().map_err(|e| e.to_string())?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let log_path = hurl_log_path(config, &file_name(file));
    if let Err(e) = write_hurl_log(&log_path, &text) {
        output::warn(format!(
            "could not write hurl log {}: {e}",
            log_path.display()
        ));
    }
    if hurl_suite_passed(&text) {
        Ok(parse_requests(&text))
    } else {
        Err(text)
    }
}

/// Worker ports in domain order (3001 .. 3001+N-1). Also used by `clean`'s
/// port sweep.
pub fn worker_ports() -> impl Iterator<Item = u16> {
    (0..WORKER_DOMAINS.len() as u16).map(worker_port)
}

/// Wipe the regeneration-listed entries under the workers output dir (stage 2,
/// dual-test.sh B1 + the #694 hurl addition). Only the listed roots/files are
/// removed — everything else under `workers_out` (the `testkit` crate's cargo
/// cache in particular) survives untouched.
fn wipe_stale_output(workers_out: &Path) -> std::io::Result<()> {
    for rel in REGEN_WIPE {
        let path = workers_out.join(rel);
        if path.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else if path.is_file() {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Regenerate the workers output via `cargo run --release -p {graph} -- run`,
/// forcing the workers profile + output dir regardless of the manifest's
/// monolith settings. Returns (success, combined output).
///
/// Cargo runs from `workspace_root` (the consumer repo root, like
/// dual-test.sh's `(cd "$ROOT" ...)`): the worker scaffold resolves relative
/// crate bases (e.g. profiles.toml `domain_types_base = "crates/..."`)
/// against the process CWD, so generating from a deeper directory emits
/// one-level-short path deps. Manifest-relative inputs are absolutized
/// against `root_dir` to compensate.
fn regenerate(
    config: &OpsConfig,
    graph: &str,
    workers_out: &Path,
    profile: &str,
) -> (bool, String) {
    if let Some(hint) = missing_model_source_hint(config) {
        output::warn(hint);
    }
    let cargo_args = regenerate_args_with_profile(config, graph, workers_out, profile);
    let mut cmd = Command::new("cargo");
    cmd.args(&cargo_args).current_dir(&config.workspace_root);
    match crate::proc::run_streaming(&mut cmd, "generate") {
        Ok(out) => (out.status.success(), out.captured),
        Err(e) => (false, e.to_string()),
    }
}

/// Warning returned when the manifest provides neither `mox_files` nor
/// `schemas_dir` — regeneration then runs the codegen binary without a
/// model source and will fail.
fn missing_model_source_hint(config: &OpsConfig) -> Option<&'static str> {
    (config.manifest.mox_files.is_empty() && config.manifest.schemas_dir.is_none()).then_some(
        "mox_files not set and schemas_dir not set — regenerating without a model source",
    )
}

/// Build the `cargo run --release -p {graph} -- run ...` argument vector.
///
/// mox mode (non-empty `mox_files`): one `--mox-files` flag per file in
/// manifest order (absolutized against `root_dir`), then optional
/// `--config`, then the forced `--profile`/`--output`. No `--schemas`/
/// `--classifier` is passed — the mox pipeline needs no classifier, and a
/// manifest that also sets `schemas_dir` regenerates from mox.
///
/// Legacy schemas mode (`mox_files` empty) is unchanged: `--schemas` +
/// optional `--classifier` only when `schemas_dir` is set. `--profile` is
/// always forced to the workers profile and `--output` to `workers_out`.
#[cfg(test)]
fn regenerate_args(config: &OpsConfig, graph: &str, workers_out: &Path) -> Vec<String> {
    regenerate_args_with_profile(config, graph, workers_out, PROFILE)
}

fn regenerate_args_with_profile(
    config: &OpsConfig,
    graph: &str,
    workers_out: &Path,
    profile: &str,
) -> Vec<String> {
    let mut cargo_args = vec![
        "run".to_string(),
        "--release".to_string(),
        "-p".to_string(),
        graph.to_string(),
        "--".to_string(),
        "run".to_string(),
    ];
    if !config.manifest.mox_files.is_empty() {
        for file in &config.manifest.mox_files {
            cargo_args.push("--mox-files".to_string());
            cargo_args.push(absolutize(&config.root_dir, Path::new(file)));
        }
    } else if let Some(schemas) = &config.manifest.schemas_dir {
        cargo_args.push("--schemas".to_string());
        cargo_args.push(absolutize(&config.root_dir, schemas));
        if let Some(classifier) = &config.manifest.classifier {
            cargo_args.push("--classifier".to_string());
            cargo_args.push(absolutize(&config.root_dir, classifier));
        }
    }
    if let Some(domain_config) = &config.manifest.domain_config {
        cargo_args.push("--config".to_string());
        cargo_args.push(absolutize(&config.root_dir, domain_config));
    }
    cargo_args.push("--profile".to_string());
    cargo_args.push(profile.to_string());
    cargo_args.push("--output".to_string());
    cargo_args.push(workers_out.to_string_lossy().into_owned());
    cargo_args
}

/// Resolve a manifest path as an absolute string: relative paths are rooted
/// at the manifest directory (`root_dir`).
fn absolutize(root_dir: &Path, path: &Path) -> String {
    if path.is_absolute() {
        path.to_string_lossy().into_owned()
    } else {
        root_dir.join(path).to_string_lossy().into_owned()
    }
}

/// `cargo build` inside the generated workers workspace. The cornucopia
/// `build.rs` connects to Postgres at BUILD time via `CORNUCOPIA_DATABASE_URL`.
/// Returns (success, combined output).
fn cargo_build(build_dir: &Path, release: bool, cornucopia_db_url: &str) -> (bool, String) {
    let mut cmd = Command::new("cargo");
    cmd.arg("build");
    if release {
        cmd.arg("--release");
    }
    cmd.env("CORNUCOPIA_DATABASE_URL", cornucopia_db_url);
    cmd.current_dir(build_dir);
    match crate::proc::run_streaming(&mut cmd, "build") {
        Ok(out) => (out.status.success(), out.captured),
        Err(e) => (false, e.to_string()),
    }
}

/// Writes the document the gateway embeds (issue #1130), as its
/// `wrangler.toml` build command does, so the gateway is built with it.
fn write_openapi_document(
    config: &OpsConfig,
    counters: &mut TestCounters,
    build_dir: &Path,
    binary_prefix: &str,
) -> OpsResult<()> {
    if !build_dir.join("openapi-dump").is_dir() {
        output::info("no openapi-dump crate (the profile has no `openapi` generator)");
        return Ok(());
    }
    let mut cmd = Command::new("cargo");
    cmd.args(["run", "-p", &format!("{binary_prefix}-openapi")])
        .env("CORNUCOPIA_DATABASE_URL", config.api_db.url())
        .current_dir(build_dir);
    let out = crate::proc::run_streaming(&mut cmd, "openapi")?;
    if !out.status.success() {
        counters.fail_test("writing the OpenAPI document failed");
        return Err(OpsError::TestFailure(format!(
            "`cargo run -p {binary_prefix}-openapi` failed in {}",
            build_dir.display()
        )));
    }
    counters.pass("OpenAPI document written");
    Ok(())
}

/// The gateway's OpenAPI documents list what the booted workers serve (issue
/// #1130).
async fn check_openapi(
    config: &OpsConfig,
    counters: &mut TestCounters,
    plan: &WorkerPlan,
) -> OpsResult<()> {
    let base = format!("http://127.0.0.1:{}", plan.gateway_port);
    let api_prefix = format!("/api/{}", config.manifest.api_version);
    let expected = crate::suites::openapi::Expected {
        api_prefix: api_prefix.clone(),
        domains: plan.domains.clone(),
        collection: config.manifest.smoke.as_ref().map(smoke_route),
        reads_only: false,
    };
    match crate::suites::openapi::check(&base, &expected).await? {
        Ok(operations) => counters.pass(format!(
            "OpenAPI document: {operations} operations of {} domains, all served",
            plan.domains.len()
        )),
        Err(problems) => {
            for problem in problems {
                counters.fail_test(format!("OpenAPI document: {problem}"));
            }
        }
    }
    let mut failed = false;
    for domain in &plan.domains {
        if let Some(problem) =
            crate::suites::openapi::check_domain(&base, &api_prefix, domain).await?
        {
            failed = true;
            counters.fail_test(problem);
        }
    }
    if !failed {
        counters.pass("each domain's OpenAPI document lists only that domain");
    }
    Ok(())
}

/// Apply generated migrations to the database target, one psql invocation
/// per file (mirrors dual-test.sh B2); per-file failures are tolerated but
/// counted. Returns (applied, failed).
async fn apply_migrations(dir: &Path, target: &crate::pg::PgTarget) -> (usize, usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        output::warn(format!("no migrations dir at {} — skipping", dir.display()));
        return (0, 0);
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "sql"))
        .collect();
    files.sort();
    let mut applied = 0usize;
    let mut failed = 0usize;
    for f in files {
        let name = file_name(&f);
        match psql_exec_file(target, &f).await {
            Ok(()) => applied += 1,
            Err(e) => {
                failed += 1;
                output::warn(format!("migration {name} failed: {e}"));
            }
        }
    }
    (applied, failed)
}

/// Org id from `manifest.hurl` with a fallback default.
fn hurl_org_id(config: &OpsConfig, field: &str, default: &str) -> String {
    let Some(hurl) = config.manifest.hurl.as_ref() else {
        return default.to_string();
    };
    match field {
        "org_id_a" => hurl.org_id_a.clone().unwrap_or_else(|| default.to_string()),
        _ => hurl.org_id_b.clone().unwrap_or_else(|| default.to_string()),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Suite summary line; returns true if no failures.
fn summarize(counters: &TestCounters) -> bool {
    let total = counters.passes + counters.failures;
    if counters.failures == 0 {
        println!(
            "\n{}{}ALL {total} WORKERS TESTS PASSED{}",
            output::bold(""),
            output::GREEN_DEF,
            output::NC_DEF
        );
        true
    } else {
        println!(
            "\n{}{}{} of {} WORKERS TESTS FAILED{}",
            output::bold(""),
            output::RED_DEF,
            counters.failures,
            total,
            output::NC_DEF
        );
        false
    }
}

fn print_log_tail(log_path: &Path, n: usize) {
    if let Ok(content) = std::fs::read_to_string(log_path) {
        let lines: Vec<&str> = content.lines().rev().take(n).collect();
        output::warn(format!("--- {} (last {n} lines) ---", log_path.display()));
        for line in lines.iter().rev() {
            println!("    {line}");
        }
        output::warn("--- end ---");
    }
}

/// The `--variable` set every gateway hurl contract runs with.
///
/// Issue #846: the generated cross-tenant contract spells ORG A's key
/// `{{api_key_a}}` (`hurl_contract/mod.rs`'s `key_a_header`), and the monolith
/// api suite passes that alias beside `api_key` for exactly this reason
/// (`suites/api/mod.rs`, "Alias matching the cross-tenant file vocabulary
/// (`api_key_a`), so the same hurl file works in the main loop and in the
/// RLS-isolation stage"). Without the alias hurl fails at PARSE time — "you
/// must set the variable api_key_a" — before a single request runs, so the
/// contract silently stops covering the cross-tenant 404 it exists to prove.
/// One builder, so the two suites carry the same vocabulary.
pub(crate) fn gateway_hurl_variables(
    api_url: &str,
    api_key: &str,
    api_key_b: Option<&str>,
    api_key_limited: Option<&str>,
) -> Vec<String> {
    let mut variables = vec![
        format!("base_url={api_url}"),
        format!("api_key={api_key}"),
        // Org A's key under the cross-tenant contract's spelling (issue #846).
        format!("api_key_a={api_key}"),
    ];
    if let Some(key) = api_key_b {
        variables.push(format!("api_key_b={key}"));
    }
    if let Some(key) = api_key_limited {
        variables.push(format!("api_key_limited={key}"));
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_config::{OpsDatabase, OpsDbTarget, OpsManifest, OpsWorkers};

    #[test]
    fn worker_ports_are_sequential_from_base() {
        assert_eq!(worker_port(0), 3001);
        assert_eq!(worker_port(1), 3002);
        assert_eq!(worker_port(10), 3011);
    }

    #[test]
    fn worker_ports_never_collide_with_gateway() {
        for port in worker_ports() {
            assert_ne!(port, GATEWAY_PORT);
        }
        assert_eq!(worker_ports().count(), WORKER_DOMAINS.len());
    }

    #[test]
    fn gateway_env_names_match_generated_gateway_binding() {
        // The generated gateway uppercases the binding and maps '-' → '_'.
        assert_eq!(gateway_env_name("payroll"), "GATEWAY_UPSTREAM_PAYROLL");
        assert_eq!(gateway_env_name("timecard"), "GATEWAY_UPSTREAM_TIMECARD");
        assert_eq!(gateway_env_name("time-card"), "GATEWAY_UPSTREAM_TIME_CARD");
    }

    #[test]
    fn health_all_bindings_reads_the_services_map() {
        let body =
            r#"{"status":"ok","services":{"CORE":{"health":"200"},"PAYROLL":{"health":"200"}}}"#;
        let bindings = health_all_bindings(body).unwrap();
        assert_eq!(
            bindings.into_iter().collect::<Vec<_>>(),
            vec!["CORE", "PAYROLL"]
        );
        assert!(health_all_bindings("not json").is_none());
    }

    #[test]
    fn default_hurl_skips_carry_reasons() {
        let none: Vec<String> = vec![];
        for (file, reason) in DEFAULT_HURL_SKIPS {
            assert_eq!(
                skip_reason(file, &none).as_deref(),
                Some(*reason),
                "{file} must carry its default reason"
            );
        }
        // Compliance + RLS + webhooks never run through the gateway.
        assert!(
            skip_reason("10_compliance_rules.hurl", &none)
                .unwrap()
                .contains("monolith")
        );
        assert!(
            skip_reason("11_compliance_check.hurl", &none)
                .unwrap()
                .contains("monolith")
        );
    }

    #[test]
    fn manifest_skips_are_honored() {
        let skip = vec!["04_db_inspection.hurl".to_string()];
        assert_eq!(
            skip_reason("04_db_inspection.hurl", &skip).as_deref(),
            Some("manifest hurl.skip")
        );
        assert!(skip_reason("01_candidate_crud.hurl", &skip).is_none());
    }

    #[test]
    fn manifest_skips_match_the_unnumbered_key_but_defaults_stay_exact() {
        // Issue #899: an entry written against an old positional number keeps
        // naming its contract after the generator renames it.
        let skip = vec!["35_core_worker_actions.hurl".to_string()];
        assert_eq!(
            skip_reason("20_core_worker_actions.hurl", &skip).as_deref(),
            Some("manifest hurl.skip")
        );
        assert!(skip_reason("20_core_worker.hurl", &skip).is_none());
        // A default (hand-authored-file) skip never swallows a generated
        // contract that merely shares its suffix.
        assert!(skip_reason("20_compliance_rules.hurl", &[]).is_none());
    }

    #[test]
    fn default_skip_reason_wins_over_manifest_entry() {
        // 08_rls_isolation is in BOTH the default set and the manifest skip
        // list — the specific default reason must be reported.
        let skip = vec!["08_rls_isolation.hurl".to_string()];
        let reason = skip_reason("08_rls_isolation.hurl", &skip).unwrap();
        assert!(!reason.contains("manifest"), "got: {reason}");
    }

    #[test]
    fn all_eleven_domains_listed() {
        assert_eq!(WORKER_DOMAINS.len(), 11);
        assert!(!WORKER_DOMAINS.contains(&"gateway"));
        for domain in WORKER_DOMAINS {
            assert!(!domain.contains('-'), "bindings assume no dashes: {domain}");
        }
    }

    #[test]
    fn regen_wipe_covers_the_generated_hurl_tree() {
        // The #694/#687 class: a hurl contract left by an OLDER generation
        // sits in the same dir the suite scans for contract files, so
        // omitting `hurl` from the wipe lets a stale numbered contract be
        // hurl'd against the newly generated app. The workers live gate
        // fixed this for itself (its own REGEN_WIPE carries `hurl`); the
        // harness must not reintroduce the gap.
        assert!(
            REGEN_WIPE.contains(&"hurl"),
            "REGEN_WIPE must cover the generated hurl tree — a contract \
             surviving regeneration runs against the new app"
        );
    }

    #[test]
    fn wipe_stale_output_preserves_the_testkit_cargo_cache() {
        // `testkit/target` is the most expensive thing to rebuild on a
        // re-run and has nothing to do with the regeneration. The harness
        // never lists `testkit` (regeneration rewrites the crate's files
        // identically), so the cache survives by construction; if someone
        // later copies the gate's wipe list wholesale — the gate DOES wipe
        // `testkit` and stash-renames its cache — this pin fails before a
        // consumer loses the cache.
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        std::fs::create_dir_all(out.join("src")).unwrap();
        std::fs::write(out.join("src/main.rs"), "fn main() {}").unwrap();
        std::fs::create_dir_all(out.join("hurl")).unwrap();
        std::fs::write(out.join("hurl/10_old_contract.hurl"), "stale").unwrap();
        std::fs::create_dir_all(out.join("testkit/target/debug")).unwrap();
        std::fs::write(out.join("testkit/target/debug/marker"), "cache").unwrap();
        std::fs::write(out.join("Cargo.toml"), "[workspace]").unwrap();

        wipe_stale_output(out).unwrap();

        assert!(!out.join("hurl").exists(), "stale hurl tree must be wiped");
        assert!(
            !out.join("src").exists(),
            "listed source roots must be wiped"
        );
        assert!(
            !out.join("Cargo.toml").exists(),
            "the listed Cargo.toml file entry must be wiped (regeneration rewrites it)"
        );
        assert!(
            out.join("testkit/target/debug/marker").is_file(),
            "the testkit cargo cache must survive the wipe untouched"
        );
    }

    #[test]
    fn absolutize_roots_relative_paths_at_the_manifest_dir() {
        let root = Path::new("/repo/hr-platform");
        // Plain join (no lexical normalization) — `..` segments stay but the
        // result resolves identically for every consumer.
        assert_eq!(
            absolutize(root, Path::new("../schemas")),
            "/repo/hr-platform/../schemas"
        );
        // Absolute paths pass through untouched.
        assert_eq!(
            absolutize(root, Path::new("/elsewhere/schemas")),
            "/elsewhere/schemas"
        );
    }

    #[test]
    fn worker_plan_supports_a_ten_domain_default_profile_consumer() {
        // The crewbase shape: profile `default` (not the historical
        // `workers-cornucopia`), output `generated` (not
        // `generated-workers`), ten domains, gateway 8787, worker base 8791.
        let mut manifest = workers_manifest();
        manifest.workers = Some(OpsWorkers {
            profile: Some("default".into()),
            output_dir: Some("generated".into()),
            domains: (0..10).map(|i| format!("domain{i}")).collect(),
            binary_prefix: Some("crewbase".into()),
            gateway_port: Some(8787),
            worker_base_port: Some(8791),
        });
        let plan = worker_plan(&workers_config(manifest));
        assert_eq!(plan.profile, "default");
        assert_eq!(plan.output_dir, PathBuf::from("generated"));
        assert_eq!(plan.domains.len(), 10);
        assert_eq!(plan.gateway_port, 8787);
        assert_eq!(plan.worker_base_port, 8791);
    }

    #[test]
    fn worker_plan_reads_the_manifest_section() {
        let mut manifest = workers_manifest();
        manifest.workers = Some(OpsWorkers {
            profile: Some("workers-custom".into()),
            output_dir: Some("out-workers".into()),
            domains: vec!["payroll".into(), "benefits".into()],
            binary_prefix: Some("crewbase".into()),
            gateway_port: Some(9100),
            worker_base_port: Some(4100),
        });
        let plan = worker_plan(&workers_config(manifest));
        assert_eq!(plan.profile, "workers-custom");
        assert_eq!(plan.output_dir, PathBuf::from("out-workers"));
        assert_eq!(plan.domains, vec!["payroll", "benefits"]);
        assert_eq!(plan.binary_prefix, "crewbase");
        assert_eq!(plan.gateway_port, 9100);
        assert_eq!(plan.worker_base_port, 4100);
    }

    fn workers_manifest() -> OpsManifest {
        OpsManifest {
            app_name: "demo-app".into(),
            graph_binary: Some("hr-graph".into()),
            schemas_dir: Some("schemas".into()),
            mox_files: Vec::new(),
            rosetta_files: Vec::new(),
            classifier: Some("classifier.toml".into()),
            domain_config: Some("domains.toml".into()),
            profile: Some("default".into()),
            output_dir: "generated-app".into(),
            ui_dir: None,
            smoke: None,
            api_version: "v1".to_string(),
            servers: Default::default(),
            database: OpsDatabase {
                api: OpsDbTarget {
                    host: "localhost".into(),
                    port: 5432,
                    user: "u".into(),
                    password: "p".into(),
                    database: "postgres".into(),
                    reset_sql: None,
                    seed_sql: None,
                    grant_role: None,
                    grant_strict: None,
                    allow_schema_drift: None,
                },
                e2e: None,
                e2e_app: None,
            },
            supabase: None,
            capabilities: Default::default(),
            hurl: None,
            hooks: vec![],
            extensions: vec![],
            doctor: Default::default(),
            bundle: Default::default(),
            workers: None,

            media: Vec::new(),
        }
    }

    fn workers_config(manifest: OpsManifest) -> OpsConfig {
        OpsConfig::from_manifest(manifest, PathBuf::from("/tmp/repo")).unwrap()
    }

    #[test]
    fn regenerate_args_mox_mode_replaces_schemas_and_classifier() {
        let mut manifest = workers_manifest();
        manifest.mox_files = vec!["model/common.mox".into(), "model/billing.mox".into()];
        let cfg = workers_config(manifest);
        let args = regenerate_args(&cfg, "hr-graph", Path::new("/tmp/repo/generated-workers"));
        assert_eq!(
            args,
            vec![
                "run",
                "--release",
                "-p",
                "hr-graph",
                "--",
                "run",
                "--mox-files",
                "/tmp/repo/model/common.mox",
                "--mox-files",
                "/tmp/repo/model/billing.mox",
                "--config",
                "/tmp/repo/domains.toml",
                "--profile",
                "workers-cornucopia",
                "--output",
                "/tmp/repo/generated-workers",
            ]
        );
    }

    #[test]
    fn regenerate_args_legacy_schemas_mode_unchanged() {
        let manifest = workers_manifest();
        let cfg = workers_config(manifest);
        let args = regenerate_args(&cfg, "hr-graph", Path::new("/tmp/repo/generated-workers"));
        assert_eq!(
            args,
            vec![
                "run",
                "--release",
                "-p",
                "hr-graph",
                "--",
                "run",
                "--schemas",
                "/tmp/repo/schemas",
                "--classifier",
                "/tmp/repo/classifier.toml",
                "--config",
                "/tmp/repo/domains.toml",
                "--profile",
                "workers-cornucopia",
                "--output",
                "/tmp/repo/generated-workers",
            ]
        );
    }

    #[test]
    fn missing_model_source_hint_only_when_neither_set() {
        // Neither source → hint naming both knobs.
        let mut manifest = workers_manifest();
        manifest.schemas_dir = None;
        let cfg = workers_config(manifest);
        let hint = missing_model_source_hint(&cfg).expect("neither source must hint");
        assert!(hint.contains("mox_files not set"), "{hint}");
        assert!(hint.contains("schemas_dir not set"), "{hint}");
        // mox-only → no hint.
        let mut manifest = workers_manifest();
        manifest.schemas_dir = None;
        manifest.mox_files = vec!["model/app.mox".into()];
        let cfg = workers_config(manifest);
        assert!(missing_model_source_hint(&cfg).is_none());
        // schemas-only → no hint (legacy behavior).
        let cfg = workers_config(workers_manifest());
        assert!(missing_model_source_hint(&cfg).is_none());
    }

    #[test]
    fn gateway_hurl_variables_carry_the_cross_tenant_key_alias() {
        // Issue #846: `04_cross_tenant_404.hurl` creates org A's row with
        // `{{api_key_a}}`. Without the alias hurl rejects the WHOLE file at
        // parse time ("you must set the variable api_key_a"), so no request
        // runs and the cross-tenant 404 the contract exists to prove silently
        // stops being exercised.
        let vars = gateway_hurl_variables("http://127.0.0.1:8787", "org-a-key", None, None);
        assert_eq!(
            vars,
            vec![
                "base_url=http://127.0.0.1:8787".to_string(),
                "api_key=org-a-key".to_string(),
                "api_key_a=org-a-key".to_string(),
            ],
            "the gateway variable set must carry `api_key_a` beside `api_key`"
        );
    }

    #[test]
    fn gateway_hurl_variables_add_the_optional_keys_only_when_provisioned() {
        let bare = gateway_hurl_variables("http://gw", "a", None, None);
        assert!(
            !bare.iter().any(|v| v.starts_with("api_key_b=")),
            "api_key_b must not be fabricated: {bare:?}"
        );
        assert!(
            !bare.iter().any(|v| v.starts_with("api_key_limited=")),
            "api_key_limited must not be fabricated: {bare:?}"
        );

        let full = gateway_hurl_variables("http://gw", "a", Some("b"), Some("ro"));
        assert!(full.contains(&"api_key_b=b".to_string()), "{full:?}");
        assert!(full.contains(&"api_key_limited=ro".to_string()), "{full:?}");
        // The cross-tenant alias survives the optional additions.
        assert!(full.contains(&"api_key_a=a".to_string()), "{full:?}");
    }

    #[test]
    fn both_suites_pass_the_cross_tenant_alias() {
        // Drift pin (issue #846): the workers suite and the monolith api suite
        // feed the SAME generated contracts, so both must carry `api_key_a`.
        // The monolith half is asserted over its source — its alias sits in a
        // header-derived block this module cannot call (`auth_header`).
        let monolith = include_str!("api/mod.rs");
        assert!(
            monolith.contains("api_key_a={key}"),
            "the monolith api suite must keep aliasing api_key_a for the \
             cross-tenant contract (suites/api/mod.rs)"
        );
        assert!(
            gateway_hurl_variables("http://gw", "a", None, None)
                .iter()
                .any(|v| v == "api_key_a=a"),
            "the workers suite must pass api_key_a too"
        );
    }
}
