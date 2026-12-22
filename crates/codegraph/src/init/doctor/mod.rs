//! `codegraph doctor`: validate a consumer project the way a run would.
//!
//! [`cmd_doctor`] is the ordered list of checks. The checks over model files,
//! design files and the project environment live in their own modules.

use std::path::{Path, PathBuf};

use crate::doctor_events::report_for_run;
use crate::error::{Error, Result};

mod design_files;
mod environment;
mod model_files;

pub use design_files::check_cases_lock;
pub use model_files::bodyless_op_seams;
pub(crate) use model_files::{MoxSources, declared_package, read_mox_sources};

use design_files::{
    check_actor_files, check_ddd_files, check_deploy_files, check_evt_files,
    check_extension_points, check_ifml_files, check_union_integrity, compile_deploy_files,
};
use environment::{check_codegraph_rev, check_graph_cache, check_media, check_profiles};
use model_files::{check_mox_files, check_rosetta_files};

/// Options for `codegraph doctor`.
#[derive(Debug, Clone)]
pub struct DoctorArgs {
    /// domains.toml path (default: "domains.toml").
    pub config: PathBuf,
    /// JSON schemas dir. None = not provided: in mox mode the check
    /// degrades to an info line (mox-first projects carry no schemas
    /// directory); without mox files it stays a hard failure.
    pub schemas: Option<PathBuf>,
    /// classifier.toml path. None = not provided: only a hard failure when
    /// the schemas dir (when given) contains JSON schemas.
    pub classifier: Option<PathBuf>,
    /// profiles.toml path (optional; skipped when absent and profile is default).
    pub profiles_config: Option<PathBuf>,
    /// pherolang .mox domain model files (optional). When present each
    /// package must match a domains.toml domain, and the JSON schemas
    /// check degrades to an info line (mox-first projects).
    pub mox_files: Vec<PathBuf>,
    /// Rosetta (Rune DSL) .rosetta model files (optional). Verified through
    /// the sigil pipeline (parse → lower → resolve); a namespace whose last
    /// segment matches no domains.toml key warns (compute_generation_order
    /// silently drops such schemas).
    pub rosetta_files: Vec<PathBuf>,
    /// pherolang .ddd design files (optional). Compile-verified against their
    /// imported .mox domains (the same read+collect+compile the ingest
    /// path uses); error-severity diagnostics are hard failures.
    pub ddd_files: Vec<PathBuf>,
    /// pherolang .evt event-contract files (optional). Compile-verified
    /// against their imported .mox domains (the same read+collect+compile
    /// the ingest path uses); error-severity diagnostics are hard failures.
    pub evt_files: Vec<PathBuf>,
    /// pherolang .deploy deployment files (optional). Compile-verified
    /// against their imported .ddd designs and .ifml flows (the same
    /// read+resolve+compile the ingest path uses), then cross-checked
    /// against the resolved BuildPlan topology and the domains.toml
    /// component coverage; error-severity diagnostics are hard failures.
    pub deploy_files: Vec<PathBuf>,
    /// pherolang `.actor` / `.json` actor-policy files (optional, issue
    /// #236). Compile-verified (a failure is a hard error, the run path's
    /// explicit-input contract) and joined to the cross-surface union
    /// integrity + graph analytics gather.
    pub actor_files: Vec<PathBuf>,
    /// pherolang .ifml interaction-model files (optional). Parse-verified
    /// through the same `phero_ifml::parse_ifml_file` the ingest path uses;
    /// `import "….actor"` statements are resolved read-only through
    /// `resolve_actor_policy` (a policy the run path would silently skip
    /// is a hard failure here). Parse errors are hard failures.
    pub ifml_files: Vec<PathBuf>,
    /// extension-points config path (optional, issue #503). The run path
    /// consumes this config; doctor parse-validates it (unknown
    /// cardinality/direction values are parse errors) and cross-checks
    /// entity refs against domains.toml (domain segment: hard error) and
    /// the model-derived entity tables (hard error when a model source is
    /// available).
    pub extension_points: Option<PathBuf>,
    /// Gate on policy findings (issue #673). When set, every definite
    /// graph-analytics finding (separation-of-duty, monotonicity, dead
    /// capabilities, unreachable reachability targets) is a HARD failure;
    /// without it findings are advisory warnings.
    pub fail_on_findings: bool,
    /// A committed semantic-graph artifact (`GraphModel` JSON) to analyze
    /// INSTEAD of building from sources — the analysis runs from the
    /// artifact alone, no sources, no recompile (issue #673's CI mode:
    /// build once, analyze many). Malformed artifacts are hard failures.
    pub graph_artifact: Option<PathBuf>,
    /// Write the built semantic-graph artifact as pretty JSON to this
    /// path (the commit side of the artifact mode).
    pub emit_graph: Option<PathBuf>,
    /// Reachability queries: `from-actor=<ref>` XOR `from-capability=<ref>`
    /// plus `to=<ref>`, comma-separated, repeatable. An unreachable target
    /// is a finding (same severity contract as the sweeps); a malformed
    /// spec or an unresolvable reference is a hard error.
    pub graph_reachability: Vec<String>,
}

/// Outcome counts for a doctor run. `model_warnings` isolates the
/// model-source checks (schemas / classifier / mox): the intentional
/// mox-first new-project shape must produce ZERO of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoctorSummary {
    pub hard_failures: usize,
    pub soft_warnings: usize,
    pub model_warnings: usize,
}

/// The running result of a doctor run.
#[derive(Default)]
struct Tally {
    hard_failures: usize,
    soft_warnings: usize,
    /// The soft warnings that concern the model sources.
    model_warnings: usize,
}

impl Tally {
    fn add(&mut self, (hard, soft): (usize, usize)) {
        self.hard_failures += hard;
        self.soft_warnings += soft;
    }

    /// [`Self::add`] for a check over the model sources.
    fn add_model(&mut self, (hard, soft): (usize, usize)) {
        self.add((hard, soft));
        self.model_warnings += soft;
    }
}

/// What the `--schemas` directory holds. Scanned once: the classifier and
/// model-source verdicts both depend on it.
struct SchemasDir<'a> {
    dir: Option<&'a Path>,
    exists: bool,
    has_json: bool,
}

impl<'a> SchemasDir<'a> {
    fn scan(dir: Option<&'a Path>) -> Self {
        let exists = dir.is_some_and(Path::is_dir);
        let has_json = exists
            && walkdir::WalkDir::new(dir.unwrap_or(Path::new("")))
                .into_iter()
                .filter_map(|e| e.ok())
                .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"));
        Self {
            dir,
            exists,
            has_json,
        }
    }

    fn display(&self) -> std::path::Display<'_> {
        self.dir.unwrap_or(Path::new("")).display()
    }
}

/// Run every doctor check in order and print one line per finding. Hard
/// failures make the command fail; warnings only count.
pub fn cmd_doctor(args: &DoctorArgs) -> Result<DoctorSummary> {
    let mut tally = Tally::default();

    println!("codegraph doctor");

    let domain_config = codegraph_config::config::parse_domain_config(&args.config);
    check_domain_config(args, &domain_config, &mut tally);
    let config = domain_config.as_ref().ok();

    let schemas = SchemasDir::scan(args.schemas.as_deref());
    check_classifier(args, &schemas, &mut tally);

    // Absent when profiles.toml is missing: the cross-checks below then have
    // nothing to check against.
    let profiles = check_profiles(args);
    tally.add((profiles.hard_failures, profiles.soft_warnings));
    let build_plan = profiles.plan.as_ref();
    // The v1 support matrix (issue #849 §3): warn when the plan selects a
    // topology × feature combination v1 does not claim.
    if let Some(plan) = build_plan {
        tally.soft_warnings +=
            crate::init::support_matrix::report_unsupported_combinations(plan, config);
    }

    check_schemas_dir(args, &schemas, &mut tally);
    // ONE mox read for the whole doctor run: the mox validation and the
    // graph-analytics plane consume the same sources (issue #673).
    let mox_sources = read_mox_sources(&args.mox_files);
    check_model_sources(args, &mox_sources, &schemas, config, build_plan, &mut tally);
    check_design_files(args, config, build_plan, &mut tally);
    check_cross_surface(args, &mox_sources, config, build_plan, &mut tally);

    check_ops_manifest(args, &mut tally);
    let project_root = args
        .config
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    // Vendored UI packages (issue #18) — one advisory WARN at most.
    if let Some(scope) = &profiles.ui_package_scope {
        tally.soft_warnings += crate::init::ui_packages::report(project_root, scope);
    }
    check_wrapper_drift(project_root, &mut tally);
    tally.soft_warnings += check_codegraph_rev();
    tally.soft_warnings += check_graph_cache(args);
    check_tools(&mut tally);

    let Tally {
        hard_failures,
        soft_warnings,
        model_warnings,
    } = tally;
    println!();
    if hard_failures > 0 {
        Err(Error::Config(format!(
            "doctor: {hard_failures} hard check(s) failed, {soft_warnings} warning(s)"
        )))
    } else {
        println!("doctor: all hard checks passed ({soft_warnings} warning(s))");
        Ok(DoctorSummary {
            hard_failures,
            soft_warnings,
            model_warnings,
        })
    }
}

/// `domains.toml`: it parses, every `postgres_schema` equals its domain key,
/// and the media storage config resolves.
fn check_domain_config(
    args: &DoctorArgs,
    domain_config: &std::result::Result<codegraph_config::DomainConfig, impl std::fmt::Display>,
    tally: &mut Tally,
) {
    match domain_config {
        Ok(config) => println!(
            "PASS domains.toml — {} domain(s) configured",
            config.domains.len()
        ),
        Err(e) => {
            tally.hard_failures += 1;
            println!("FAIL domains.toml — {e}");
            println!("     hint: fix TOML syntax in {}", args.config.display());
        }
    }

    // Issue #702: the domain key is the single Postgres schema source of
    // truth; a divergent `postgres_schema` is a hard failure — the same
    // predicate the generation-time gate enforces, so doctor and generation
    // cannot drift.
    if let Ok(config) = domain_config {
        for divergence in codegraph_generate::consistency::postgres_schema_alignments(config) {
            tally.hard_failures += 1;
            println!("FAIL domain-schemas — {divergence}");
            println!(
                "     hint: set postgres_schema equal to the domain key (the init scaffold \
                 emits them already equal)"
            );
        }
    }

    // Media storage (issue #625): the same checks the run path runs.
    if let Ok(config) = domain_config {
        tally.add(check_media(config));
    }
}

/// `classifier.toml` parses, and is present when JSON schemas are.
fn check_classifier(args: &DoctorArgs, schemas: &SchemasDir<'_>, tally: &mut Tally) {
    match &args.classifier {
        Some(classifier) => {
            match codegraph_classifier::config::parse_classifier_config(classifier) {
                Ok(config) => println!(
                    "PASS classifier.toml — {} naming rule(s)",
                    config.naming_rules.len()
                ),
                Err(e) => {
                    tally.hard_failures += 1;
                    println!("FAIL classifier.toml — {e}");
                    println!("     hint: fix TOML syntax in {}", classifier.display());
                }
            }
        }
        None if schemas.has_json => {
            tally.hard_failures += 1;
            println!("FAIL classifier.toml — not provided but JSON schemas are present");
            println!("     hint: pass --classifier (JSON schemas need classification rules)");
        }
        None => {
            println!(
                "INFO classifier.toml — not provided (no JSON schemas; \
                 mox-first projects need no classifier)"
            );
        }
    }
}

/// The JSON schemas directory, judged by whether the project is
/// `.mox`-, `.rosetta`- or schema-first.
fn check_schemas_dir(args: &DoctorArgs, schemas: &SchemasDir<'_>, tally: &mut Tally) {
    let mox_mode = !args.mox_files.is_empty();
    let rosetta_mode = !args.rosetta_files.is_empty();
    let model_mode = mox_mode || rosetta_mode;
    if schemas.exists {
        if schemas.has_json {
            println!(
                "PASS schemas — {} contains JSON schema(s)",
                schemas.display()
            );
        } else if model_mode {
            tally.soft_warnings += 1;
            tally.model_warnings += 1;
            let label = if rosetta_mode {
                "rosetta-first"
            } else {
                "mox-first"
            };
            println!(
                "WARN schemas — no *.json files under {} ({label} project)",
                schemas.display()
            );
        } else {
            tally.hard_failures += 1;
            println!("FAIL schemas — no *.json files under {}", schemas.display());
            println!("     hint: add JSON schemas or run `codegraph add domain <name>`");
        }
    } else if model_mode {
        if rosetta_mode {
            println!("INFO schemas — rosetta-first project; no JSON schemas directory");
        } else {
            println!("INFO schemas — mox-first project; no JSON schemas directory");
        }
    } else {
        tally.hard_failures += 1;
        match schemas.dir {
            Some(dir) => println!("FAIL schemas — {} does not exist", dir.display()),
            None => println!("FAIL schemas — no schemas directory and no --mox-files"),
        }
        println!("     hint: create the directory and add JSON schemas");
    }
}

/// The primary model source: `.mox`, else `.rosetta`, else JSON schemas.
fn check_model_sources(
    args: &DoctorArgs,
    mox_sources: &MoxSources,
    schemas: &SchemasDir<'_>,
    config: Option<&codegraph_config::DomainConfig>,
    build_plan: Option<&crate::profile::BuildPlan>,
    tally: &mut Tally,
) {
    if !args.mox_files.is_empty() {
        tally.add_model(check_mox_files(mox_sources, config));
        // Structured incompleteness reporting (issue #279): advisory WARN
        // lines in the shared vocabulary — hard failures stay above.
        let findings = crate::doctor_extras::scan_mox_incompleteness(&args.mox_files);
        for finding in &findings {
            println!("{}", crate::doctor_extras::report_line(finding));
        }
        let incomplete = findings.len();
        tally.soft_warnings += incomplete;
        tally.model_warnings += incomplete;
    } else if !args.rosetta_files.is_empty() {
        tally.add_model(check_rosetta_files(
            &args.rosetta_files,
            config,
            &build_plan
                .as_ref()
                .map(|p| p.database_target().to_string())
                .unwrap_or_else(|| "postgres".to_string()),
        ));
    } else if schemas.has_json {
        tally.soft_warnings += 1;
        tally.model_warnings += 1;
        println!("WARN no .mox files — JSON schemas are the primary model source");
        println!(
            "     hint: consider migrating: codegraph migrate --schemas {} --output <dir>",
            schemas.display()
        );
    }
}

/// The design-plane files, each compiled on its own. They are additive to any
/// model source, so they never feed `model_warnings`.
fn check_design_files(
    args: &DoctorArgs,
    config: Option<&codegraph_config::DomainConfig>,
    build_plan: Option<&crate::profile::BuildPlan>,
    tally: &mut Tally,
) {
    // The .ddd design plane is additive to any model source: compile-verify
    // each design when provided (issue #449). Not a model-source check, so
    // it never feeds model_warnings.
    if !args.ddd_files.is_empty() {
        let lock_dir = args
            .config
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        tally.add(check_ddd_files(&args.ddd_files, config, lock_dir));
    }

    // The .evt events plane is additive to any model source:
    // compile-verify each contract when provided (issue #454). Not a
    // model-source check, so it never feeds model_warnings.
    if !args.evt_files.is_empty() {
        tally.add(check_evt_files(&args.evt_files));
    }

    // The .ifml interaction plane is additive to any model source:
    // parse-verify each file when provided (issue #468 phase 1), and
    // resolve its policy imports read-only. Not a model-source check, so
    // it never feeds model_warnings.
    if !args.ifml_files.is_empty() {
        tally.add(check_ifml_files(&args.ifml_files));
    }

    // Standalone actor policies (issue #236): an explicit file that does
    // not compile is a hard failure — the run path refuses it the same way.
    if !args.actor_files.is_empty() {
        tally.add(check_actor_files(&args.actor_files, config));
    }

    // The .deploy deployment plane (pherolang #49): compile-verify each
    // file when provided. Compilation is hoisted ahead of the
    // extension-points check (#510) so both checks share one parse of the
    // deploy surface; the topology/component cross-checks run in the
    // deploy block below. Not a model-source check, so it never feeds
    // model_warnings.
    let deploy_models = if !args.deploy_files.is_empty() {
        let (models, hard, soft) = compile_deploy_files(&args.deploy_files);
        tally.add((hard, soft));
        models
    } else {
        Vec::new()
    };

    // The extension-points plane (issue #503): the run path consumes this
    // config for the push-integration surface, so doctor validates it.
    if let Some(ext_path) = &args.extension_points {
        tally.add(check_extension_points(
            ext_path,
            config,
            &args.mox_files,
            args.schemas.as_deref(),
            &deploy_models,
        ));
    }

    if !deploy_models.is_empty() {
        tally.add(check_deploy_files(&deploy_models, build_plan, config));
    }
}

/// The checks that need every compiled surface at once.
fn check_cross_surface(
    args: &DoctorArgs,
    mox_sources: &MoxSources,
    config: Option<&codegraph_config::DomainConfig>,
    build_plan: Option<&crate::profile::BuildPlan>,
    tally: &mut Tally,
) {
    // The union integrity plane (pherolang #114): the cross-layer lifecycle
    // wiring the per-surface checks above cannot see. Runs over the same
    // compiled artifacts, so a model that passes per-surface can still
    // fail here — that is the point (the dangling-wiring class: a
    // capability no op carries, an action bound to no op, a subscription
    // to no component).
    //
    // The cross-surface gather is SHARED with the graph-analytics plane
    // below (issue #673): one compile feeds both stages.
    let (cross, cross_sources) = crate::doctor_graph::gather_cross_surface(
        &args.ddd_files,
        &args.evt_files,
        &args.deploy_files,
        &args.ifml_files,
        &args.actor_files,
    );
    tally.add(check_union_integrity(&cross, &cross_sources));

    // The Ask 1 protected-op WARN (issue #619): the join of the designs
    // and flows the gather just compiled — a `protected` op is reported
    // only when an `.ifml` action binds it, the same line the run path's
    // validation pass prints. Unbound protected ops are by design.
    tally.soft_warnings += crate::doctor_graph::report_protected_op_dead_triggers(&cross);

    // Events producer parity (issue #820 slice a): the SAME sentences the
    // run path hard-errors on, as WARN lines, while the `events_producer`
    // flag is off. Diagnostic mode never fails; silent when no `.ddd` op
    // emits a declared `.evt` event.
    tally.soft_warnings += report_for_run(args, config, &cross, build_plan);

    // DTO shapes with no `dto_boundaries` in the profile (issue #979).
    tally.soft_warnings += crate::init::dto_boundaries_check::report_implied_dto_boundaries(
        &cross.designs,
        build_plan,
    );

    // Case deployment projection parity (issue #921): the run path's
    // `check_case_deployment` refusals, over a scratch graph of the same
    // `.ddd` + `.deploy` sources — identical text, hard failures.
    tally.hard_failures += crate::doctor_cases::report(args, config, &cross, build_plan);

    // `.ddd` lifecycle propagation parity (issue #1067): the run path's
    // `check_entity_lifecycle` refusals over a scratch graph of the same
    // `.mox` + `.ddd` sources — identical text, hard failures.
    tally.hard_failures += crate::doctor_lifecycle::report(args, config, &cross);

    // Child operations without a route (issue #1109): the run path's
    // `check_child_op_routes` warnings over the same scratch graph.
    tally.soft_warnings += crate::doctor_child_ops::report(args, config, &cross);

    // The graph-analytics plane (issue #673): the upstream semantic graph
    // + the sweep analytics (separation-of-duty across merged policies,
    // monotonicity, dead capabilities) over the SERIALIZED artifact, plus
    // the reachability passthrough. Findings are advisory warnings by
    // default and hard failures under --fail-on-findings.
    tally.add(crate::doctor_graph::check_graph_plane(
        args,
        mox_sources,
        &cross,
        config.and_then(|config| config.rbac.as_ref()),
    ));

    if let Some(config) = config {
        let checks =
            crate::doctor_dependencies::check_domain_dependencies(config, args.config.parent());
        if !checks.is_empty() {
            tally.add(crate::doctor_dependencies::print_dependency_checks(&checks));
        }
    }
}

/// `codegraph-ops.toml`, looked up beside the working directory, the config
/// and the schemas.
fn check_ops_manifest(args: &DoctorArgs, tally: &mut Tally) {
    let mut manifest_candidates = vec![PathBuf::from("codegraph-ops.toml")];
    if let Some(parent) = args.config.parent().filter(|p| !p.as_os_str().is_empty()) {
        manifest_candidates.push(parent.join("codegraph-ops.toml"));
    }
    if let Some(parent) = args.schemas.as_ref().and_then(|s| s.parent())
        && !parent.as_os_str().is_empty()
    {
        manifest_candidates.push(parent.join("codegraph-ops.toml"));
    }
    match manifest_candidates.iter().find(|p| p.is_file()) {
        Some(path) => match codegraph_ops::config::OpsConfig::load(path) {
            Ok(config) => println!(
                "PASS codegraph-ops.toml — app '{}', output {}",
                config.manifest.app_name,
                config.app_dir.display()
            ),
            Err(e) => {
                tally.hard_failures += 1;
                println!("FAIL codegraph-ops.toml — {e}");
                println!("     hint: fix manifest syntax in {}", path.display());
            }
        },
        None => {
            tally.soft_warnings += 1;
            println!("WARN no codegraph-ops.toml — run generation with the ops generator");
        }
    }
}

/// Wrapper drift (issue #348): diff every `*-graph` wrapper under the project
/// root against this binary's driver API. Advisory — each drifted wrapper adds
/// one soft warning with the per-field CLI-flag hint.
fn check_wrapper_drift(project_root: &Path, tally: &mut Tally) {
    for drift in crate::init::wrapper_drift::check_wrapper_drift(project_root) {
        if !drift.is_drifted() {
            continue;
        }
        tally.soft_warnings += 1;
        if drift.legacy_flat {
            println!(
                "WARN wrapper {} constructs the pre-#885 flat RunArgs (model files \
                 directly on RunArgs, no `sources` group) and does not compile \
                 against this codegraph — re-render it: codegraph init --force",
                drift.wrapper
            );
        }
        if !drift.missing.is_empty() {
            let fields: Vec<String> = drift
                .missing
                .iter()
                .map(|f| format!("{} ({})", f.field, f.flag))
                .collect();
            println!(
                "WARN wrapper {} drifts from this codegraph's driver API — \
                 missing RunArgs fields: {}",
                drift.wrapper,
                fields.join(", ")
            );
        }
        if !drift.hardcoded.is_empty() {
            let fields: Vec<String> = drift
                .hardcoded
                .iter()
                .map(|f| format!("{} ({})", f.field, f.flag))
                .collect();
            println!(
                "WARN wrapper {} hardcodes RunArgs fields with no CLI flag: {}",
                drift.wrapper,
                fields.join(", ")
            );
        }
        if let Some(rev) = &drift.template_rev {
            let stamped = if rev.stamped.is_empty() {
                "<none>".to_string()
            } else {
                rev.stamped.clone()
            };
            println!(
                "WARN wrapper {} was rendered by different templates \
                 (template rev {stamped} ≠ {})",
                drift.wrapper, rev.current
            );
        }
        println!(
            "     hint: re-render the wrapper: codegraph init --force (or add the flags by hand)"
        );
    }
}

/// The external tools and settings the ops harness uses.
fn check_tools(tally: &mut Tally) {
    match codegraph_ops::env::resolve_psql() {
        Some(psql) => println!("PASS psql — {}", psql.display()),
        None => {
            tally.soft_warnings += 1;
            println!("WARN psql not found");
            println!(
                "     hint: install postgresql-client or set PSQL_PATH (required by the api suite)"
            );
        }
    }
    match codegraph_ops::env::resolve_npx() {
        Some(npx) => println!("PASS npx — {}", npx.display()),
        None => {
            tally.soft_warnings += 1;
            println!("WARN npx not found");
            println!("     hint: install node — npx is used for supabase/playwright");
        }
    }
    match std::process::Command::new("hurl").arg("--version").output() {
        Ok(_) => println!("PASS hurl — on PATH"),
        Err(_) => {
            tally.soft_warnings += 1;
            println!("WARN hurl not found");
            println!("     hint: install hurl for api contract tests");
        }
    }

    match std::env::var("APP_DATABASE_URL") {
        Ok(_) => println!("PASS APP_DATABASE_URL — app_user pool enabled"),
        Err(_) => {
            tally.soft_warnings += 1;
            println!("WARN APP_DATABASE_URL not set — server runs in legacy mode");
            println!(
                "     hint: set APP_DATABASE_URL to postgres://app_user:<pass>@host/db so request context rides the statement payload (#169)"
            );
        }
    }
}
