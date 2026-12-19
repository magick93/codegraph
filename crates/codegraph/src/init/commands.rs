//! Command implementations for `codegraph init` / `doctor` / `add domain`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::doctor_events::report_for_run;
use crate::error::{Error, Result};
use crate::init::context::{ProjectFeatures, ProjectTemplateContext};

/// Non-interactive options for `codegraph init`. When `name` is None the
/// command prompts interactively on stdin.
#[derive(Debug, Clone)]
pub struct InitArgs {
    /// Project name (kebab-case). None = prompt.
    pub name: Option<String>,
    /// Directory to create the project in (default: `./{name}`).
    pub output_dir: PathBuf,
    /// Domain names (snake or kebab). Default: `["common"]`.
    pub domains: Vec<String>,
    pub database_target: String,
    pub persistence_provider: String,
    pub deployment_topology: String,
    pub grpc: bool,
    pub ifml: bool,
    pub ops: bool,
    /// Rosetta-first scaffold: `model/<domain>.rosetta` starters instead of
    /// `.mox`, plus rosetta-first profiles/justfile/ops-manifest wiring.
    pub rosetta: bool,
    /// Codegraph git rev to pin (default: the running binary's embedded rev).
    pub rev: Option<String>,
    /// Use local path deps for codegraph crates instead of git+rev.
    pub codegraph_path: Option<PathBuf>,
    /// Overwrite existing files.
    pub force: bool,
    /// Additional template directories (later dirs take precedence).
    pub template_dirs: Vec<PathBuf>,
}

/// Normalize a raw project name to kebab-case. Handles "My App" → "my-app",
/// "Already_Snake" → "already-snake", and passes "demo-app" through unchanged.
fn normalize_project_name(raw: &str) -> String {
    let snake: String = heck::ToSnakeCase::to_snake_case(raw.trim());
    heck::ToKebabCase::to_kebab_case(snake.as_str())
}

/// Normalize a raw domain name to snake_case ("Billing" → "billing",
/// "Order Items" → "order_items").
fn normalize_domain_name(raw: &str) -> String {
    heck::ToSnakeCase::to_snake_case(raw.trim())
}

/// Resolve the target project directory.
///
/// Convention: `--output` names the *parent* directory. The default `"."`
/// yields `./{name}`; an explicit `--output /tmp/foo` yields
/// `/tmp/foo/{name}`. When the output dir's basename already equals the
/// project name it is treated as the project dir itself.
fn resolve_target_dir(output_dir: &Path, name: &str) -> PathBuf {
    if output_dir.as_os_str().is_empty() || output_dir == Path::new(".") {
        PathBuf::from(name)
    } else if output_dir.file_name().and_then(|f| f.to_str()) == Some(name) {
        output_dir.to_path_buf()
    } else {
        output_dir.join(name)
    }
}

/// Return the final paths (relative to `target`) that already exist on disk.
fn would_overwrite(target: &Path, files: &[(PathBuf, String)]) -> Vec<PathBuf> {
    files
        .iter()
        .map(|(rel, _)| target.join(rel))
        .filter(|p| p.exists())
        .collect()
}

/// Prompt for a project name on stdin until a non-blank value is given.
fn prompt_project_name() -> Result<String> {
    loop {
        print!("Project name (kebab-case): ");
        std::io::stdout().flush().ok();
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            eprintln!("project name cannot be empty — try again");
            continue;
        }
        return Ok(normalize_project_name(trimmed));
    }
}

/// Print a compact grouped file listing for the scaffold summary.
fn print_file_tree(rel_paths: &[PathBuf]) {
    let mut sorted: Vec<&PathBuf> = rel_paths.iter().collect();
    sorted.sort();
    let mut last_dir: Option<PathBuf> = None;
    for rel in sorted {
        let dir = rel.parent().map(|d| d.to_path_buf()).unwrap_or_default();
        if last_dir.as_deref() != Some(dir.as_path()) {
            let label = if dir.as_os_str().is_empty() {
                ".".to_string()
            } else {
                dir.display().to_string()
            };
            println!("{label}");
            last_dir = Some(dir);
        }
        let name = rel
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        println!("  {name}");
    }
}

/// Scaffold a new consumer project. Refuses to overwrite existing files
/// unless `force`; writes only inside `output_dir` (path containment guard).
pub fn cmd_init(args: &InitArgs) -> Result<()> {
    let name = match &args.name {
        Some(raw) => normalize_project_name(raw),
        None => prompt_project_name()?,
    };
    if name.is_empty() {
        return Err(Error::Config("project name cannot be empty".to_string()));
    }

    let target_dir = resolve_target_dir(&args.output_dir, &name);
    fs::create_dir_all(&target_dir)?;
    let canonical_target = target_dir.canonicalize().map_err(|e| {
        Error::Config(format!(
            "cannot resolve project dir '{}': {e}",
            target_dir.display()
        ))
    })?;

    let rev = match &args.rev {
        Some(r) if !r.trim().is_empty() => r.trim().to_string(),
        _ => {
            let embedded = crate::rev::codegraph_rev();
            if embedded.is_empty() {
                eprintln!(
                    "WARN: no --rev given and this binary has no embedded git rev; \
                     the generated Cargo.toml will pin no codegraph revision"
                );
            }
            embedded.to_string()
        }
    };

    let codegraph_path = match &args.codegraph_path {
        Some(p) => Some(p.canonicalize().map_err(|e| {
            Error::Config(format!(
                "--codegraph-path '{}' is not accessible: {e}",
                p.display()
            ))
        })?),
        None => None,
    };

    let domains: Vec<String> = args
        .domains
        .iter()
        .map(|d| normalize_domain_name(d))
        .collect();

    let features = ProjectFeatures {
        grpc: args.grpc,
        ifml: args.ifml,
        ops: args.ops,
        rosetta: args.rosetta,
    };

    let ctx = ProjectTemplateContext::new(
        &name,
        &domains,
        &rev,
        codegraph_path.as_deref(),
        &args.database_target,
        &args.persistence_provider,
        &args.deployment_topology,
        features,
    );

    let tera = if args.template_dirs.is_empty() {
        let td = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        crate::generate::template_engine::create_tera(&td)?
    } else {
        let dirs: Vec<&Path> = args.template_dirs.iter().map(|p| p.as_path()).collect();
        crate::generate::template_engine::create_tera_with_overrides(&dirs)?
    };

    let files = ctx.render(&tera).map_err(Error::Template)?;

    // Rosetta starters are sigil-verified BEFORE anything is written — a
    // broken starter template is a generation-time hard error, never a
    // broken scaffold on disk (the mox compile-verify precedent).
    if args.rosetta {
        let rosetta_sources: Vec<crate::init::rosetta_model::RosettaFileCheck> = files
            .iter()
            .filter(|(p, _)| p.extension().and_then(|e| e.to_str()) == Some("rosetta"))
            .map(|(p, c)| crate::init::rosetta_model::RosettaFileCheck {
                name: p.display().to_string(),
                text: c.clone(),
            })
            .collect();
        let verification = crate::init::rosetta_model::verify_rosetta_sources(&rosetta_sources);
        if !verification.hard_errors.is_empty() {
            return Err(Error::Config(format!(
                "starter rosetta model(s) failed sigil verification — refusing to write: {}",
                verification.hard_errors.join("; ")
            )));
        }
    }

    if !args.force {
        let existing = would_overwrite(&target_dir, &files);
        if !existing.is_empty() {
            let mut msg = String::from("refusing to overwrite existing files (use --force):\n");
            for path in &existing {
                msg.push_str(&format!("  {}\n", path.display()));
            }
            return Err(Error::Config(msg.trim_end().to_string()));
        }
    }

    let mut written = Vec::with_capacity(files.len());
    for (rel, content) in &files {
        let final_path = target_dir.join(rel);
        if let Some(parent) = final_path.parent() {
            fs::create_dir_all(parent)?;
            let canonical_parent = parent.canonicalize().map_err(|e| {
                Error::Config(format!(
                    "cannot resolve parent dir '{}': {e}",
                    parent.display()
                ))
            })?;
            if !canonical_parent.starts_with(&canonical_target) {
                return Err(Error::Config(format!(
                    "refusing to write outside the project dir: '{}'",
                    final_path.display()
                )));
            }
        }
        fs::write(&final_path, content)?;
        written.push(rel.clone());
    }

    print_file_tree(&written);
    println!();
    println!(
        "Project scaffolded in {} ({} files). Next: just generate",
        target_dir.display(),
        written.len()
    );
    Ok(())
}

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

/// Extract every `rev = "<sha>"` value from lines that reference the
/// magick93/codegraph.git dependency (rev may sit on the following line).
fn extract_codegraph_revs(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let mut revs = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.contains("magick93/codegraph.git") {
            continue;
        }
        let mut window = String::from(*line);
        if let Some(next) = lines.get(i + 1) {
            window.push(' ');
            window.push_str(next);
        }
        let mut rest = window.as_str();
        while let Some(pos) = rest.find("rev") {
            let after = &rest[pos + 3..];
            let Some(eq) = after.find('=') else { break };
            let after_eq = after[eq + 1..].trim_start();
            let Some(stripped) = after_eq.strip_prefix('"') else {
                break;
            };
            let Some(end) = stripped.find('"') else { break };
            if !stripped[..end].is_empty() {
                revs.push(stripped[..end].to_string());
            }
            rest = &stripped[end + 1..];
        }
    }
    revs
}

/// Compare the Cargo.toml codegraph rev pins against this binary's embedded
/// rev. Returns the number of warnings raised.
/// Explain the persisted-graph cache state (issue #275 follow-up). A missing
/// marker or a changed inputs hash means the next `run` cold-ingests; a
/// matching hash means generation alone runs. This is diagnostic only — the
/// cache is an optimization, never a correctness gate.
fn check_graph_cache(args: &DoctorArgs) -> usize {
    let cache_dir = args
        .config
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(".graph-cache");
    let marker = cache_dir.join(crate::artifact::CACHE_INPUTS_MARKER);
    if !cache_dir.exists() || !marker.exists() {
        println!(
            "INFO graph-cache — absent at {} (the next run cold-ingests; create it by running through the cached wrapper)",
            cache_dir.display()
        );
        return 0;
    }
    let stored = match fs::read_to_string(&marker) {
        Ok(text) => text,
        Err(e) => {
            println!(
                "INFO graph-cache — unreadable marker {}: {e} (the next run cold-ingests)",
                marker.display()
            );
            return 0;
        }
    };
    let mut parts = stored.split_whitespace();
    let stored_hash = parts.next().unwrap_or_default();
    let node_count = parts.next().unwrap_or("?");
    let inputs = crate::artifact::collect_run_inputs(
        args.schemas.as_deref(),
        args.classifier.as_deref(),
        &args.config,
        &args.mox_files,
        &args.rosetta_files,
        &args.ddd_files,
        &args.evt_files,
        &args.deploy_files,
        &args.ifml_files,
        &[],
    )
    .and_then(|mut files| {
        files.extend(crate::artifact::collect_policy_inputs(
            &args.actor_files,
            &args.ifml_files,
        )?);
        Ok(files)
    });
    let Ok(files) = inputs else {
        println!(
            "INFO graph-cache — cannot hash the current inputs (the next run recomputes; cache state unknown)"
        );
        return 0;
    };
    let current = crate::artifact::inputs_hash(&files);
    if current == stored_hash {
        let short = &current[..12.min(current.len())];
        println!(
            "PASS graph-cache — warm (inputs hash {short}…, {node_count} nodes; graph format v{} / storage gen {})",
            crate::artifact::FORMAT_VERSION,
            codegraph_grafeo::schema_ddl::GRAFEO_STORAGE_GENERATION
        );
    } else {
        println!(
            "INFO graph-cache — cold: inputs changed since the cache was written (next run re-ingests — expected after model/config edits)"
        );
    }
    0
}

fn check_codegraph_rev() -> usize {
    let cargo_toml = match std::env::current_dir() {
        Ok(cwd) => cwd.join("Cargo.toml"),
        Err(_) => PathBuf::from("Cargo.toml"),
    };
    if !cargo_toml.is_file() {
        println!("WARN no Cargo.toml in current directory — rev check skipped");
        return 1;
    }
    let text = match fs::read_to_string(&cargo_toml) {
        Ok(t) => t,
        Err(e) => {
            println!("WARN cannot read {} — {e}", cargo_toml.display());
            return 1;
        }
    };
    let revs = extract_codegraph_revs(&text);
    if revs.is_empty() {
        if text.contains("magick93/codegraph.git") {
            println!("WARN Cargo.toml pins codegraph crates without a git rev (branch/tag deps)");
            println!("     hint: pin codegraph deps with rev = \"<sha>\"");
            return 1;
        }
        if text.contains("codegraph") && text.contains("path =") {
            println!("PASS Cargo.toml uses local codegraph path deps (development mode)");
            return 0;
        }
        println!("WARN Cargo.toml pins codegraph crates without a git rev (branch/tag deps)");
        println!("     hint: pin codegraph deps with rev = \"<sha>\"");
        return 1;
    }
    let embedded = crate::rev::codegraph_rev();
    if embedded.is_empty() {
        println!("WARN this binary has no embedded rev — cannot compare Cargo.toml pins");
        return 1;
    }
    if revs.iter().any(|r| r != embedded) {
        println!("WARN Cargo.toml pins codegraph rev {revs:?} but this binary is {embedded}");
        println!("     hint: update the rev pins to match the codegraph binary you generate with");
        1
    } else {
        println!("PASS Cargo.toml pins codegraph rev {embedded}");
        0
    }
}

/// The read mox source set, shared by `check_mox_files` (validation) and
/// the graph-analytics plane (issue #673) so the two cannot drift: the
/// SAME files, the SAME `import schema` resolution, ONE read.
pub(crate) struct MoxSources {
    /// `(display path, source text)` for every file whose `import schema`
    /// targets all resolved (files with import failures are excluded —
    /// the read already reported them as hard failures).
    pub sources: Vec<(String, String)>,
    /// The resolved `import schema` payloads, keyed `(file, import path)`.
    pub schema_imports: phero_driver::SchemaImports,
    /// Per-file schema-import counts (the PASS line's counts).
    pub import_counts: HashMap<String, usize>,
    /// Hard failures contributed by the read itself (unreadable files,
    /// missing/invalid `import schema` targets — already printed).
    pub hard: usize,
}

/// Read every mox file and validate its `import schema` targets; imports
/// resolve relative to each file's directory (unchanged, per file).
pub(crate) fn read_mox_sources(mox_files: &[PathBuf]) -> MoxSources {
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut schema_imports = phero_driver::SchemaImports::new();
    let mut import_counts: HashMap<String, usize> = HashMap::new();
    let mut hard = 0usize;
    for path in mox_files {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) => {
                hard += 1;
                println!("FAIL mox — cannot read {}: {e}", path.display());
                continue;
            }
        };
        let mox_path = path.display().to_string();
        let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let mut import_failures = 0usize;
        let mut import_count = 0usize;
        for decl in crate::ingest::mox_ingest::scan_schema_imports(&text) {
            let abs_path = base_dir.join(&decl.path);
            let json = match fs::read_to_string(&abs_path) {
                Ok(json) => json,
                Err(e) => {
                    hard += 1;
                    import_failures += 1;
                    println!(
                        "FAIL mox — {mox_path}: import schema '{}' cannot be read: {e}",
                        decl.path
                    );
                    println!(
                        "     hint: create the file or fix the path (resolved relative to the .mox file's directory)"
                    );
                    continue;
                }
            };
            if let Err(e) = serde_json::from_str::<serde_json::Value>(&json) {
                hard += 1;
                import_failures += 1;
                println!(
                    "FAIL mox — {mox_path}: import schema '{}' is not valid JSON: {e}",
                    decl.path
                );
                println!("     hint: fix the JSON syntax in {}", abs_path.display());
                continue;
            }
            schema_imports.insert(&mox_path, &decl.path, json);
            import_count += 1;
        }
        if import_failures > 0 {
            continue;
        }
        import_counts.insert(mox_path.clone(), import_count);
        sources.push((mox_path, text));
    }
    MoxSources {
        sources,
        schema_imports,
        import_counts,
        hard,
    }
}

/// Validate `--mox-files` for doctor: every file must compile with the pherolang
/// compiler and every package must resolve to a domains.toml domain.
/// `import schema` targets (issue #230) are validated too — a missing or
/// invalid target is a hard failure naming the import path and the .mox
/// that declares it. Returns the (hard_failures, soft_warnings) contributed.
///
/// The files compile as ONE workspace (`compile_files` — the `run`
/// pipeline's semantics): every file lowers against the union namespace of
/// all packages, so cross-package type references resolve the same way they
/// do at generation time. Per-file isolation would false-fail models whose
/// packages reference each other (the union resolves bare names uniquely
/// across packages; a single-file compile sees only its own).
fn check_mox_files(
    mox: &MoxSources,
    domain_config: Option<&codegraph_config::config::DomainConfig>,
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    hard += mox.hard;
    let sources = mox.sources.clone();
    let schema_imports = mox.schema_imports.clone();
    let import_counts = mox.import_counts.clone();
    if sources.is_empty() {
        return (hard, soft);
    }

    // The run path's sigil gather (issue #608) — doctor and `run` must
    // compile the same workspace; a missing named import is the same hard
    // failure on both.
    let sigil = match crate::ingest::phero_imports::rune_imports_for_mox(&sources) {
        Ok(sigil) => sigil,
        Err(e) => {
            println!("FAIL mox — {e}");
            return (hard + 1, soft);
        }
    };
    // Union compile: one workspace, diagnostics tagged with their file path.
    let compilation = crate::ingest::compiler_stack::compile_files(
        &sources,
        &phero_driver::DomainImports {
            schemas: schema_imports,
            rune: sigil,
            vocab: phero_driver::workspace_imports::collect_vocab_imports(&sources),
        },
    );
    for (p, diagnostic) in &compilation.diagnostics {
        println!("WARN mox diagnostic in {p}: {}", diagnostic.message);
        soft += 1;
    }
    // Attribute hard failures per file: a file carrying at least one
    // Error-severity diagnostic does not compile (mirrors the per-file
    // `model: None` gate; the union model is None whenever any file erred).
    let mut error_files: HashSet<String> = HashSet::new();
    for (p, diagnostic) in &compilation.diagnostics {
        if diagnostic.severity == phero_driver::Severity::Error {
            error_files.insert(p.clone());
        }
    }
    let model = compilation.model;
    for (mox_path, text) in &sources {
        let import_count = import_counts.get(mox_path).copied().unwrap_or(0);
        if model.is_none() && error_files.is_empty() {
            // Model blocked without path-attributed errors — fail every file
            // (the conservative fallback; mirrors the per-file gate).
            hard += 1;
            println!("FAIL mox — {mox_path} does not compile");
            println!("     hint: fix the pherolang syntax errors reported above");
            continue;
        }
        if error_files.contains(mox_path) {
            hard += 1;
            println!("FAIL mox — {mox_path} does not compile");
            println!("     hint: fix the pherolang syntax errors reported above");
            continue;
        }
        let Some(config) = domain_config else {
            // domains.toml already reported a hard failure above.
            continue;
        };
        // The file's own package declaration (parse errors above already
        // failed the file; a compiling file has exactly one package).
        let Some(package_name) = declared_package(text) else {
            hard += 1;
            println!("FAIL mox — {mox_path} declares no `package`");
            println!("     hint: add a package clause, e.g. `package com.example.model`");
            continue;
        };
        let (_, matched) = crate::ingest::mox_ingest::resolve_domain(config, &package_name);
        if matched {
            if import_count > 0 {
                println!(
                    "PASS mox — {mox_path} compiles; every package matches domains.toml; \
                     {import_count} schema import(s) resolved"
                );
            } else {
                println!("PASS mox — {mox_path} compiles; every package matches domains.toml");
            }
        } else {
            hard += 1;
            println!("FAIL mox — package with no matching domains.toml entry: {package_name}");
            println!("     hint: add a [domains.<name>] entry or rename the package");
        }
    }
    // Body-less ops (issue #501 slice 3): name every abstract-hook seam.
    // INFO only — a body-less op is a legitimate authoring choice, not a
    // misconfiguration, so the mox-first zero-warning doctor matrix holds.
    if let Some(model) = &model {
        for seam in bodyless_op_seams(model) {
            println!(
                "INFO mox — body-less op {seam}: abstract hook, implement by hand \
                 (seam generated in src/domain/<domain>/mox_ops.rs)"
            );
        }
    }
    (hard, soft)
}

/// The body-less mox operations of a compiled model — the pherolang
/// "abstract hook" gap class (pherolang `docs/DDD.md`): a body-less `op`
/// stays an abstract hook implemented by hand in target code. `codegraph
/// doctor --mox-files` prints each seam as an INFO line so the gap is
/// visible instead of silent (issue #501 slice 3). The generated
/// `src/domain/<domain>/mox_ops.rs` carries the matching signature-complete
/// stub. Sorted (package, class, op) for deterministic output.
pub fn bodyless_op_seams(model: &phero_ir::Model) -> Vec<String> {
    let mut seams = Vec::new();
    for package in &model.packages {
        for class in &package.classes {
            for op in &class.operations {
                if op.bodies.is_empty() {
                    seams.push(format!("{}::{}::{}", package.name, class.name, op.name));
                }
            }
        }
    }
    seams.sort();
    seams
}

/// The `package` declaration of a `.mox` source (the parser requires it at
/// the top of the file; a compiling file always carries one).
pub(crate) fn declared_package(text: &str) -> Option<String> {
    text.lines()
        .find_map(|line| {
            let trimmed = line.trim_start();
            trimmed.strip_prefix("package ").map(|rest| {
                rest.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches(';')
                    .to_string()
            })
        })
        .filter(|p| !p.is_empty())
}

/// Validate `--rosetta-files` for doctor: every file must pass the sigil
/// pipeline (parse → lower → resolve; severity-Error diagnostics are hard
/// failures, mirroring check_mox_files). A file namespace whose last
/// segment matches no domains.toml key is a WARNING (not a hard failure):
/// compute_generation_order silently drops schemas whose domain is not
/// configured, so the project would generate nothing for it. `import <ns>.*`
/// declarations are line-scanned: an imported namespace with no file among
/// --rosetta-files whose last segment also matches no domain key warns.
/// Returns the (hard_failures, soft_warnings) contributed.
fn check_rosetta_files(
    rosetta_files: &[PathBuf],
    domain_config: Option<&codegraph_config::config::DomainConfig>,
    database_target: &str,
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;

    // Rune toolchain rev observability: the bridge's parse/lower/resolve
    // behavior is pinned to the pherolang rev that carries `phero-rune-*`;
    // surface it so doctor output is reproducible evidence.
    let rune = crate::rev::rune_rev();
    if rune.is_empty() {
        soft += 1;
        println!(
            "WARN rune — this binary carries no Rune toolchain rev pin (Cargo.lock has no phero-rune-model entry)"
        );
        println!("     hint: rebuild so Cargo.lock pins the pherolang git dependency");
    } else {
        println!("INFO rune — phero-rune-model rev {rune}");
    }

    let mut sources = Vec::new();
    let mut file_texts: Vec<(String, String)> = Vec::new();
    for path in rosetta_files {
        match fs::read_to_string(path) {
            Ok(text) => {
                let name = path.display().to_string();
                file_texts.push((name.clone(), text.clone()));
                sources.push(crate::init::rosetta_model::RosettaFileCheck { name, text });
            }
            Err(e) => {
                hard += 1;
                println!("FAIL rosetta — cannot read {}: {e}", path.display());
                continue;
            }
        }
    }

    let verification = crate::init::rosetta_model::verify_rosetta_sources(&sources);
    for error in &verification.hard_errors {
        hard += 1;
        println!("FAIL rosetta — {error}");
        println!("     hint: fix the Rosetta syntax/resolution error reported above");
    }
    for warning in &verification.warnings {
        soft += 1;
        println!("WARN rosetta diagnostic — {warning}");
    }

    let domain_keys: std::collections::HashSet<String> = domain_config
        .map(|config| config.domains.keys().cloned().collect())
        .unwrap_or_default();
    let provided_namespaces: std::collections::HashSet<String> = verification
        .namespaces
        .iter()
        .map(|(_, ns)| ns.clone())
        .collect();

    if !domain_keys.is_empty() {
        // A namespace the config assigns (`[namespaces."x"].domain`, own or
        // ancestor — the ingest rule, issue #281) is matched even when its
        // last segment names no domain.
        let resolves = |ns: &str| {
            domain_config
                .is_some_and(|config| crate::ingest::mox_ingest::resolve_domain(config, ns).1)
        };
        for (file, ns, missing) in
            crate::init::rosetta_model::unmatched_namespaces(&verification, &domain_keys)
                .into_iter()
                .filter(|(_, ns, _)| !resolves(ns))
        {
            soft += 1;
            println!(
                "WARN rosetta — {file}: namespace '{ns}' has no domains.toml entry \
                 (last segment '{missing}' matches no domain key); its schemas are \
                 silently dropped from generation"
            );
            println!("     hint: add a [domains.{missing}] entry or rename the namespace");
        }
        for (file, imported) in &verification.imports {
            if provided_namespaces.contains(imported) {
                continue;
            }
            let last = crate::init::rosetta_model::namespace_last_segment(imported);
            if !resolves(imported) {
                soft += 1;
                println!(
                    "WARN rosetta — {file}: import '{imported}.*' resolves to no \
                     --rosetta-files entry and no domains.toml domain"
                );
                println!(
                    "     hint: pass the file declaring namespace '{imported}' via \
                     --rosetta-files or add a [domains.{last}] entry"
                );
            }
        }

        // Function bindings (issues #450/#337): `[functions]` keys must
        // match `func <Name>` declarations in the model, and `sql`
        // bindings require the Postgres dialect. (Type resolvability
        // needs the graph — the run path enforces it via
        // `check_exposed_function_types`.)
        if let Some(config) = domain_config
            && !config.functions.is_empty()
        {
            if let Err(e) = config.functions.validate_for_target(database_target) {
                hard += 1;
                println!("FAIL functions — {e}");
                println!(
                    "     hint: implementation \"sql\" needs database_target = \"postgres\" \
                     in profiles.toml"
                );
            }
            let declared: std::collections::HashSet<String> = file_texts
                .iter()
                .flat_map(|(_, text)| crate::init::rosetta_model::scan_rosetta_functions(text))
                .collect();
            for (name, _) in config.functions.iter() {
                if !declared.contains(name) {
                    hard += 1;
                    println!(
                        "FAIL functions — functions.\"{name}\": no `func {name}` in \
                         the --rosetta-files model"
                    );
                    println!("     hint: the [functions] key must match a modeled function name");
                }
            }
            // Issue #1030: a non-default binding runs the `functions`
            // generator even when the profile does not list it.
            if config.functions.requires_functions_plane() {
                println!(
                    "INFO functions — non-default [functions] bindings imply the `functions` \
                     generator (no profile entry or rosetta_backend needed)"
                );
            }
        }
    } else {
        // domains.toml already reported a hard failure above; still surface
        // the namespaces so the operator sees what would be dropped.
        for (file, ns, _missing) in
            crate::init::rosetta_model::unmatched_namespaces(&verification, &domain_keys)
        {
            soft += 1;
            println!(
                "WARN rosetta — {file}: namespace '{ns}' cannot be checked \
                 (domains.toml unparseable)"
            );
        }
    }

    (hard, soft)
}

/// Validate `--ddd-files` for doctor (issue #449): every design compiles
/// against its imported .mox domains through the SAME read+collect+compile
/// helper the ingest path uses, so doctor and ingest cannot drift.
/// Error-severity diagnostics (or a missing artifact) are hard failures
/// with the per-file rendered output; warnings count as soft. Returns the
/// (hard_failures, soft_warnings) contributed.
/// Case versioning (issue #881): the committed `cases.lock.json` beside
/// `domains.toml` records every deployed case definition. Owned cases with no
/// lock while a previous generation exists (the init layout's `generated/`)
/// is a WARN — that generation's deployed definitions are unknown, so pinned
/// instances would lose their engine; with no previous generation it is an
/// INFO (the first generation writes the lock — commit it). Returns the soft
/// warnings it adds.
pub fn check_cases_lock(lock_dir: &Path) -> usize {
    let lock = codegraph_generate::cases::versions::CASES_LOCK_FILE;
    if lock_dir.join(lock).is_file() {
        println!("PASS cases — {lock} present beside domains.toml");
        return 0;
    }
    if lock_dir.join("generated/src/cases/mod.rs").is_file() {
        println!(
            "WARN cases — no {lock} in {} but generated/ already carries a case plane: the \
             definitions it deployed are unknown, so instances pinned to them would lose their \
             engine",
            lock_dir.display()
        );
        println!("     hint: restore the committed {lock} (it is versioned beside domains.toml)");
        return 1;
    }
    println!(
        "INFO cases — no {lock} yet: the first generation writes it beside domains.toml; commit it"
    );
    0
}

/// The run path's composite refusals (issue #1104) over a compiled design,
/// in declaration order.
fn composite_refusals_of(model: &phero_ir::ddd::DddModel) -> Vec<String> {
    model
        .modules
        .iter()
        .flat_map(|module| &module.services)
        .flat_map(|service| {
            service
                .operations
                .iter()
                .filter(|op| op.is_composite())
                .map(move |op| {
                    let steps: Vec<String> = op
                        .steps
                        .iter()
                        .map(|step| format!("{}.{}", step.service, step.operation))
                        .collect();
                    codegraph_generate::ddd::service_ops::composite_refusal_message(
                        &service.name,
                        &op.name,
                        &steps,
                    )
                })
        })
        .collect()
}

fn check_ddd_files(
    ddd_files: &[PathBuf],
    domain_config: Option<&codegraph_config::DomainConfig>,
    lock_dir: &Path,
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    for path in ddd_files {
        match crate::ingest::ddd_ingest::read_and_compile_ddd(path) {
            Ok(compiled) => {
                let rendered = crate::ingest::ddd_ingest::render_ddd_diagnostics(&compiled);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                let has_errors = compiled
                    .compilation
                    .diagnostics
                    .iter()
                    .any(|(_, diagnostic)| diagnostic.is_error());
                if has_errors || compiled.compilation.model.is_none() {
                    hard += 1;
                    println!("FAIL ddd — {} does not compile", path.display());
                    println!("     hint: fix the pherolang design errors reported above");
                    continue;
                }
                soft += compiled.compilation.diagnostics.len();
                if let Some(model) = &compiled.compilation.model {
                    // pherolang#512 `invokes` clauses (issue #987): the run
                    // path refuses them, so doctor does too.
                    let unlowered = crate::ingest::ddd_invokes::unlowered_invokes_clauses(model);
                    if !unlowered.is_empty() {
                        hard += 1;
                        for refusal in &unlowered {
                            println!("FAIL ddd unsupported — {}: {refusal}", path.display());
                        }
                        continue;
                    }
                    // Composite service operations (issue #1104): the run
                    // path refuses them by name, so doctor does too (the
                    // same message).
                    let composites = composite_refusals_of(model);
                    if !composites.is_empty() {
                        hard += 1;
                        for refusal in &composites {
                            println!("FAIL ddd composites — {}: {refusal}", path.display());
                        }
                        continue;
                    }
                    let designs: usize = model.modules.iter().map(|m| m.designs.len()).sum();
                    let repositories: usize = model
                        .modules
                        .iter()
                        .map(|m| m.designs.iter().filter(|d| d.repository.is_some()).count())
                        .sum();
                    let services: usize = model.modules.iter().map(|m| m.services.len()).sum();
                    let searches: usize = model.modules.iter().map(|m| m.searches.len()).sum();
                    println!(
                        "PASS ddd — {} compiles ({} design(s), {} repositor(y/ies), \
                         {} service(s), {} search(es))",
                        path.display(),
                        designs,
                        repositories,
                        services,
                        searches
                    );
                    // The cases the design owns (CM1, issue #872 B1): an
                    // unprovided `case` member already failed the compile
                    // above (E0417); here the ONE reference lowering runs,
                    // so a construct the engine cannot express is a hard
                    // failure too (the run path's `Error::CmmnModel`).
                    if crate::ingest::cmmn_ingest::design_owns_cases(model) {
                        match crate::ingest::cmmn_ingest::owned_case_graph(&compiled) {
                            Ok(Some(graph)) => {
                                let plan_items: usize =
                                    graph.cases.iter().map(|case| case.plan_items.len()).sum();
                                println!(
                                    "PASS ddd cases — {} owns {} case(s) ({} plan item(s)), \
                                     lowered to the cmmn-rs engine definition",
                                    path.display(),
                                    graph.cases.len(),
                                    plan_items
                                );
                                soft += check_cases_lock(lock_dir);
                            }
                            Ok(None) => {}
                            Err(e) => {
                                hard += 1;
                                println!("FAIL ddd cases — {e}");
                                println!(
                                    "     hint: the owned case uses a construct the cmmn-rs \
                                     engine cannot express"
                                );
                            }
                        }
                    }
                    // Design decisions (issue #671): every `.dmn` the design
                    // imports compiled and every `invokes` resolved (the
                    // compile above refuses unknown services, E0250).
                    if !compiled.design_decisions.is_empty() {
                        let invoking: Vec<String> = model
                            .modules
                            .iter()
                            .flat_map(|m| m.services.iter())
                            .flat_map(|s| {
                                s.operations
                                    .iter()
                                    .filter(|op| !op.decision_refs.is_empty())
                                    .map(move |op| format!("{}.{}", s.name, op.name))
                            })
                            .collect();
                        println!(
                            "PASS ddd decisions — {} imports {} decision model(s) ({}); \
                             {} op(s) invoke them{}",
                            path.display(),
                            compiled.design_decisions.len(),
                            compiled
                                .design_decisions
                                .iter()
                                .map(|d| d.written.as_str())
                                .collect::<Vec<_>>()
                                .join(", "),
                            invoking.len(),
                            if invoking.is_empty() {
                                String::new()
                            } else {
                                format!(": {}", invoking.join(", "))
                            }
                        );
                    }
                    // Repository names of the model (across modules) —
                    // the delegation leg of the graph-free binding
                    // predicate below (`bind_entity` accepts repository
                    // delegations only; service delegation is not an
                    // entity binding).
                    let repository_names: std::collections::HashSet<&str> = model
                        .modules
                        .iter()
                        .flat_map(|m| m.designs.iter())
                        .filter_map(|d| d.repository.as_ref())
                        .map(|r| r.name.as_str())
                        .collect();
                    // Dead service-op surface (issue #590, Ask 1 — WARN
                    // minimum): an ENTITY-UNBOUND op is a defect the run
                    // cannot route, warned through the graph-free mirror
                    // below. `protected` ops are NOT warned here (issue
                    // #619): Sculptor `protected` is a valid, intentional
                    // visibility, and a protected op an `.ifml` action
                    // binds is reported — once, naming the action — by
                    // `doctor_graph::report_protected_op_dead_triggers`,
                    // once the flows are compiled (both surfaces).
                    for module in &model.modules {
                        for service in &module.services {
                            for op in &service.operations {
                                if op.is_protected {
                                    continue;
                                }
                                if service_op_binds_no_entity(op, &repository_names) {
                                    soft += 1;
                                    println!(
                                        "WARN ddd — service op '{}::{}' binds no entity \
                                         (no capability class, repository delegation, or \
                                         class-typed signature) — it emits no API surface",
                                        service.name, op.name
                                    );
                                }
                            }
                        }
                    }
                    // Authored aggregate boundaries vs domains.toml (issue
                    // #666 slice 4b, the run path's `aggregate_boundary`
                    // WARN parity): doctor holds the COMPILED model and the
                    // config — never the graph — so the compiled-model
                    // predicate warns on the config-side disagreements
                    // (authored member vs config parent; proven root vs
                    // config child). WARN only, never hard.
                    for warning in
                        codegraph_generate::ddd::aggregate::aggregate_boundary_warnings_from_compiled_model(
                            model, domain_config,
                        )
                    {
                        soft += 1;
                        println!("WARN ddd — {warning}");
                    }
                }
            }
            Err(e) => {
                hard += 1;
                println!("FAIL ddd — {e}");
                println!(
                    "     hint: check the .ddd file and its imported .mox domains and .dmn \
                     decision models"
                );
            }
        }
    }
    (hard, soft)
}

/// The graph-free mirror of the run path's entity-binding predicate
/// (`service_ops::bind_entity`, issue #590 Ask 1): doctor holds the
/// COMPILED model only, so an op counts as entity-bound when it carries
/// (1) a capability class reference (the run path resolves the capability
/// to a class through the actor graph — doctor trusts the reference), (2)
/// a delegation to a REPOSITORY of the model (service delegation is not an
/// entity binding), or (3) a class-typed signature (any param, else the
/// return). `protected` ops never reach here (the caller skips them: their
/// visibility is by design, and the bound case is
/// `doctor_graph::report_protected_op_dead_triggers`).
fn service_op_binds_no_entity(
    op: &phero_ir::ddd::ServiceOperation,
    repository_names: &std::collections::HashSet<&str>,
) -> bool {
    if !op.capabilities.is_empty() {
        return false;
    }
    if let Some(delegation) = &op.delegation
        && repository_names.contains(delegation.target.as_str())
    {
        return false;
    }
    // DD3: a signature slot is a `DddTypeRef` — a resolved domain type or a
    // DTO boundary. Only a domain class binds the op to an entity.
    let class_typed = |t: Option<&phero_ir::ddd::DddTypeRef>| {
        matches!(
            t,
            Some(phero_ir::ddd::DddTypeRef::Domain(
                phero_ir::TypeRef::Class { .. }
            ))
        )
    };
    !(op.params.iter().any(|p| class_typed(Some(&p.type_))) || class_typed(op.return_type.as_ref()))
}

/// Validate `--evt-files` for doctor (issue #454): every event contract
/// compiles against its imported .mox domains through the SAME
/// read+collect+compile helper the ingest path uses, so doctor and ingest
/// cannot drift. Error-severity diagnostics (or a missing artifact) are
/// hard failures with the per-file rendered output; warnings count as
/// soft. Returns the (hard_failures, soft_warnings) contributed.
fn check_evt_files(evt_files: &[PathBuf]) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    for path in evt_files {
        match crate::ingest::evt_ingest::read_and_compile_evt(path) {
            Ok(compiled) => {
                let rendered = crate::ingest::evt_ingest::render_evt_diagnostics(&compiled);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                let has_errors = compiled
                    .compilation
                    .diagnostics
                    .iter()
                    .any(|(_, diagnostic)| diagnostic.is_error());
                if has_errors || compiled.compilation.model.is_none() {
                    hard += 1;
                    println!("FAIL evt — {} does not compile", path.display());
                    println!("     hint: fix the pherolang event-contract errors reported above");
                    continue;
                }
                soft += compiled.compilation.diagnostics.len();
                if let Some(model) = &compiled.compilation.model {
                    println!(
                        "PASS evt — {} compiles ({} event(s), {} channel(s), {} subscription(s))",
                        path.display(),
                        model.events.len(),
                        model.channels.len(),
                        model.subscriptions.len()
                    );
                }
            }
            Err(e) => {
                hard += 1;
                println!("FAIL evt — {e}");
                println!("     hint: check the .evt file and its imported .mox domains");
            }
        }
    }
    (hard, soft)
}

/// Compile the `--deploy-files` plane for doctor (pherolang #49): every
/// deployment file resolves its imported .ddd designs and .ifml flows and
/// compiles through the SAME read+resolve+compile helper the ingest path
/// uses, so doctor and ingest cannot drift. Error-severity diagnostics
/// (or a missing artifact) are hard failures with the per-file rendered
/// output; warnings count as soft. ADDITIVE (the `check_evt_files`
/// policy): never feeds model_warnings. Hoisted ahead of the
/// extension-points check (#510) so both checks share one compilation;
/// the topology/component cross-checks stay in `check_deploy_files`.
/// Returns the successfully compiled models (empty when none compiled)
/// plus the (hard_failures, soft_warnings) contributed by the per-file
/// checks.
fn compile_deploy_files(
    deploy_files: &[PathBuf],
) -> (Vec<codegraph_core::types::DeployModelGraph>, usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    let mut compiled_models: Vec<codegraph_core::types::DeployModelGraph> = Vec::new();
    for path in deploy_files {
        match crate::ingest::deploy_ingest::read_and_resolve_deploy(path) {
            Ok(compiled) => {
                let rendered = crate::ingest::deploy_ingest::render_deploy_diagnostics(&compiled);
                if !rendered.is_empty() {
                    println!("{rendered}");
                }
                let has_errors = compiled.diagnostics.iter().any(|(_, d)| d.is_error());
                if has_errors || compiled.graph.is_none() {
                    hard += 1;
                    println!("FAIL deploy — {} does not compile", path.display());
                    println!("     hint: fix the pherolang deployment errors reported above");
                    continue;
                }
                soft += compiled.diagnostics.len();
                let graph = compiled.graph.expect("checked above");
                println!(
                    "PASS deploy — {} compiles ({} application(s), {} profile(s), \
                     {} deployment(s))",
                    path.display(),
                    graph.applications.len(),
                    graph.profiles.len(),
                    graph.deployments.len()
                );
                compiled_models.push(graph);
            }
            Err(e) => {
                hard += 1;
                println!("FAIL deploy — {e}");
                println!("     hint: check the .deploy file and its imported .ddd/.ifml files");
            }
        }
    }

    (compiled_models, hard, soft)
}

/// Cross-checks over the compiled `.deploy` models (pherolang #49): the
/// `cloudflareWorkers` profile target vs the resolved BuildPlan topology
/// (hard) and per-domain component coverage (soft). Takes the models
/// compiled by `compile_deploy_files` (#510) — which also feeds the
/// extension-points check — so the plane is parsed exactly once.
fn check_deploy_files(
    compiled_models: &[codegraph_core::types::DeployModelGraph],
    build_plan: Option<&crate::profile::BuildPlan>,
    domain_config: Option<&codegraph_config::config::DomainConfig>,
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;

    // Cross-checks are only meaningful against models that compiled.
    if !compiled_models.is_empty() {
        hard += check_deploy_topology(compiled_models, build_plan);
        soft += check_deploy_component_coverage(compiled_models, domain_config);
        report_deploy_transports(compiled_models);
    }
    (hard, soft)
}

/// One INFO line per `.deploy` channel transport binding (pherolang#462):
/// the run path refuses a binding the generated app cannot honour
/// (`event_transport_binding`); doctor shows where every channel is placed.
fn report_deploy_transports(models: &[codegraph_core::types::DeployModelGraph]) {
    for model in models {
        for profile in &model.profiles {
            for binding in &profile.transports {
                println!(
                    "INFO deploy transports — {} profile `{}` places channel `{}` ({}) on `{}`",
                    model.source_path,
                    profile.name,
                    binding.channel,
                    binding.contract,
                    binding.transport
                );
            }
        }
    }
}

/// Validate `--extension-points` for doctor (issue #503): the run path
/// consumes this config for the push-integration plane, so doctor
/// parse-validates it (unknown cardinality/direction values are parse
/// errors) and cross-checks every entity ref: the domain segment must be
/// a domains.toml key (hard error) and — when a model source is available
/// (mox files, or the JSON schemas directory) — the entity segment must
/// match a model-derived entity table (hard error). When `.deploy` models
/// compiled, every push-covered domain must have an api/worker deploy
/// component (soft WARN, issue #510). Returns the
/// (hard_failures, soft_warnings) contributed.
fn check_extension_points(
    path: &Path,
    domain_config: Option<&codegraph_config::config::DomainConfig>,
    mox_files: &[PathBuf],
    schemas: Option<&Path>,
    deploy_models: &[codegraph_core::types::DeployModelGraph],
) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            hard += 1;
            println!(
                "FAIL extension-points — cannot read {}: {e}",
                path.display()
            );
            return (hard, 0);
        }
    };
    let config = match codegraph_ext_points::parse_extension_points_str(&text) {
        Ok(c) => c,
        Err(e) => {
            hard += 1;
            println!(
                "FAIL extension-points — {} does not parse: {e}",
                path.display()
            );
            println!(
                "     hint: cardinality is \"exclusive\"|\"multiple\"; directions are \
                 \"push\"|\"pull\"|\"bidirectional\"; config field types are \
                 \"text\"|\"select\"|\"toggle\"|\"secret\""
            );
            return (hard, 0);
        }
    };

    // Model-derived entity tables for the entity-segment cross-check:
    // mox classes (table = snake(suffix-stripped class name) per package
    // domain), else JSON schema file stems.
    let mut expected: std::collections::HashSet<String> = std::collections::HashSet::new();
    if !mox_files.is_empty() {
        if let Some(cfg) = domain_config {
            let sources: Vec<(String, String)> = mox_files
                .iter()
                .filter_map(|p| {
                    fs::read_to_string(p)
                        .ok()
                        .map(|t| (p.display().to_string(), t))
                })
                .collect();
            let compilation = crate::ingest::compiler_stack::compile_files(
                &sources,
                &phero_driver::DomainImports {
                    schemas: phero_driver::SchemaImports::new(),
                    // A missing sigil import is reported by check_mox_files.
                    rune: crate::ingest::phero_imports::rune_imports_for_mox(&sources)
                        .unwrap_or_default(),
                    vocab: phero_driver::workspace_imports::collect_vocab_imports(&sources),
                },
            );
            if let Some(model) = compilation.model {
                let suffix = &cfg.defaults.type_suffix;
                let sigil_domains =
                    crate::ingest::mox_ingest::sigil_package_domains(&model, &sources, cfg);
                for package in &model.packages {
                    let (domain, matched) = match sigil_domains.get(&package.name) {
                        Some(domain) => (domain.clone(), true),
                        None => crate::ingest::mox_ingest::resolve_domain(cfg, &package.name),
                    };
                    if !matched {
                        continue;
                    }
                    for class in &package.classes {
                        expected.insert(format!(
                            "{domain}.{}",
                            codegraph_naming::to_snake_case(&codegraph_naming::strip_suffix(
                                &class.name,
                                suffix
                            ))
                        ));
                    }
                }
            }
        }
    } else if let Some(entries) = schemas.and_then(|dir| fs::read_dir(dir).ok()) {
        for entry in entries.flatten() {
            let domain = entry.file_name().to_string_lossy().to_string();
            let Ok(files) = fs::read_dir(entry.path()) else {
                continue;
            };
            for file in files.flatten() {
                let name = file.file_name().to_string_lossy().to_string();
                let Some(stem) = name.strip_suffix(".json") else {
                    continue;
                };
                if let Some(cfg) = domain_config {
                    expected.insert(format!(
                        "{domain}.{}",
                        codegraph_naming::to_snake_case(&codegraph_naming::strip_suffix(
                            stem,
                            &cfg.defaults.type_suffix
                        ))
                    ));
                }
            }
        }
    }

    let model_source_available = !expected.is_empty();
    let mut entities = 0usize;
    let mut points = 0usize;
    for (id, def) in &config.points {
        points += 1;
        for entity in &def.entities {
            entities += 1;
            let Some((domain, _table)) = entity.split_once('.') else {
                hard += 1;
                println!(
                    "FAIL extension-points — point '{id}' entity ref '{entity}' is not \
                     `domain.entity`"
                );
                println!("     hint: entity refs look like \"payroll.pay_run\"");
                continue;
            };
            match domain_config {
                Some(cfg) if !cfg.domains.contains_key(domain) => {
                    hard += 1;
                    println!(
                        "FAIL extension-points — point '{id}' references '{entity}' but \
                         domains.toml has no [{domain}] entry"
                    );
                    println!("     hint: add a [domains.{domain}] entry or fix the ref");
                }
                _ => {}
            }
            if model_source_available && !expected.contains(entity) {
                hard += 1;
                println!(
                    "FAIL extension-points — point '{id}' references '{entity}' which is \
                     not a known entity of the model"
                );
                println!(
                    "     hint: entity refs are `domain.entity_table` (the entity's \
                     snake_case table name)"
                );
            }
        }
    }
    // Push-covered domains vs the deploy surface (issue #510, deferred
    // from #503): under workers topology each covered domain's worker
    // crate carries the push dispatcher, so a covered domain without an
    // api/worker deploy component has no deployed home for its notify
    // call sites. Same resolution the scaffold uses
    // (`DeployShape::from_models`: first cloudflareWorkers profile →
    // first deployment → its application); advisory WARN — a deployment
    // may legitimately be narrower than the full model during rollout.
    if !deploy_models.is_empty() {
        let mut covered: Vec<String> = config
            .points
            .values()
            .filter(|def| {
                def.directions
                    .contains(&codegraph_ext_points::Direction::Push)
            })
            .flat_map(|def| def.entities.iter().cloned())
            .filter_map(|entity| entity.split('.').next().map(str::to_string))
            .collect();
        covered.sort();
        covered.dedup();
        let worker_components: std::collections::HashSet<String> =
            codegraph_generate::scaffold::worker::DeployShape::from_models(deploy_models)
                .map(|s| {
                    s.components
                        .iter()
                        .filter(|c| c.kind == "api" || c.kind == "worker")
                        .map(|c| c.name.clone())
                        .collect()
                })
                .unwrap_or_default();
        for domain in &covered {
            if !worker_components.contains(domain) {
                soft += 1;
                println!(
                    "WARN extension-points — domain '{domain}' is push-covered but no \
                     .deploy application component named '{domain}' (api/worker)"
                );
                println!(
                    "     hint: under workers topology the covered domain's worker \
                     carries the push dispatcher; add a component or drop the entity ref"
                );
            }
        }
    }

    // Issue #511 back-compat advisory: push events are HMAC-signed only
    // when the installation row carries a signing_secret (the column
    // ships nullable). Doctor cannot see the database, so the advisory is
    // ON unless the consumer explicitly asserts provisioning (issue #566:
    // `[push_plane] signing_secret_provisioned = true`).
    if config.push_plane.signing_secret_provisioned {
        println!(
            "INFO extension-points — signing_secret provisioning asserted \
             ([push_plane] signing_secret_provisioned = true); #511 advisory silenced"
        );
    } else {
        soft += 1;
        println!(
            "WARN extension-points — installations without signing_secret deliver UNSIGNED \
             events (issue #511)"
        );
        println!(
            "     hint: provision platform_integrations.installations.signing_secret per \
             installation (PUT /api/v1/integrations/installations/{{id}}/signing-secret \
             since issue #552 — no raw SQL); receivers verify with \
             integration_dispatch::verify_event_signature. Once provisioned, assert it \
             with `[push_plane] signing_secret_provisioned = true` in \
             extension-points.toml (issue #566)"
        );
    }

    println!(
        "PASS extension-points — {} — {points} point(s), {entities} entity ref(s){}",
        path.display(),
        if model_source_available {
            "; entity refs cross-checked against the model"
        } else {
            " (no model source; entity segments not cross-checked)"
        }
    );
    (hard, soft)
}

/// Compile- and check-verify the .ifml interaction-model plane (additive,
/// like `check_evt_files`: never feeds model_warnings). Each file goes
/// through the front door (`compile_and_check_ifml`, issue #591) — the
/// same gather → compile → check path the run path uses, so doctor and
/// ingest cannot drift. A parse or compile error is a hard failure, and
/// so is every ERROR-severity checker diagnostic (E0104–E0109: an
/// undeclared action / navigate / refresh target, or a
/// `requires:`/`roles:` name no resolvable policy declares — the
/// silently-missing-control class). The lint channel (W0150–W0154) is
/// advisory — printed and counted as soft warnings, never fatal.
/// `import "….actor"` statements resolve read-only through
/// `resolve_actor_policy` — the ingest path warns-and-continues on an
/// unresolvable policy, so doctor is where a silent skip becomes a hard
/// failure instead. Returns the (hard_failures, soft_warnings)
/// contributed.
/// `--actor-files` (issue #236): compile each file through the run path's
/// own front door and check the merge for divergent redeclarations
/// (issue #238) — both hard failures. A human actor no `[rbac]` session
/// role reaches warns with the run path's own sentence (crewbase#103).
fn check_actor_files(
    actor_files: &[PathBuf],
    config: Option<&codegraph_config::config::DomainConfig>,
) -> (usize, usize) {
    let rbac = config.and_then(|config| config.rbac.as_ref());
    match crate::policy_sources::compile_actor_files(actor_files)
        .and_then(|sources| crate::policy_sources::merge_policy_sources(&sources))
    {
        Ok(policy) => {
            println!(
                "PASS actor policies — {} file(s): {} actors, {} capabilities, {} grants",
                actor_files.len(),
                policy.actors.len(),
                policy.capabilities.len(),
                policy.grants.len()
            );
            let unreachable = codegraph_generate::authz::unreachable_actors(rbac, &policy.actors);
            for actor in &unreachable {
                println!(
                    "WARN actor policies — {}",
                    codegraph_generate::authz::unreachable_actor_message(actor)
                );
            }
            (0, unreachable.len())
        }
        Err(e) => {
            println!("FAIL actor policies — {e}");
            (1, 0)
        }
    }
}

fn check_ifml_files(ifml_files: &[PathBuf]) -> (usize, usize) {
    let mut hard = 0;
    let mut soft = 0;
    for path in ifml_files {
        match crate::ifml_compile::compile_and_check_ifml(path) {
            Ok(compiled) => {
                let model = &compiled.compilation.model;
                soft += model.actors.len();
                println!(
                    "PASS ifml — {} compiles and checks ({} view(s), {} action(s), {} actor(s); \
                     manifest: {} route(s), {} control(s), {} edge(s), {} command(s))",
                    path.display(),
                    model.views.len(),
                    model.actions.len(),
                    model.actors.len(),
                    compiled.manifest.views.len(),
                    compiled.manifest.controls.len(),
                    compiled.manifest.edges.len(),
                    compiled.manifest.commands.len(),
                );
                // The lint channel (W0150–W0154 — dead actions,
                // unreachable views, shadowed modules, components without
                // data, views without domain binding) is advisory: each
                // finding prints and counts toward the soft-warning total,
                // never a hard failure.
                for lint in &compiled.lints {
                    soft += 1;
                    println!("warning: ifml: {lint}");
                }
                if model.imports.is_empty() {
                    continue;
                }
                let base_dir = path.parent().unwrap_or_else(|| Path::new("."));
                let mut missing = Vec::new();
                for raw in &model.imports {
                    let resolved = base_dir.join(raw);
                    if !resolved.is_file() {
                        missing.push(raw.clone());
                    }
                }
                if !missing.is_empty() {
                    hard += 1;
                    println!(
                        "FAIL ifml — {} imports unresolvable file(s): {}",
                        path.display(),
                        missing.join(", ")
                    );
                    println!(
                        "     hint: the run path warns and continues past a missing import, \
                         so the view guards would silently lose their policy"
                    );
                    continue;
                }
                // Only .actor/.json imports carry policy; .mox imports feed
                // entity resolution elsewhere and are not resolve_actor_policy's
                // business (it would warn "unsupported extension" on them).
                let policy_imports: Vec<String> = model
                    .imports
                    .iter()
                    .filter(|raw| matches!(raw.rsplit('.').next(), Some("actor") | Some("json")))
                    .cloned()
                    .collect();
                // Issue #605: a file importing only non-policy sources (e.g.
                // a `.mox` domain) has nothing to resolve — that is not a
                // failed policy compile. `resolve_actor_policy(&[])` returns
                // `None`, which must not read as "none compile".
                if policy_imports.is_empty() {
                    println!(
                        "INFO ifml — {}: no policy imports; requires:/roles: are unchecked",
                        path.display()
                    );
                    continue;
                }
                let policy =
                    crate::ifml_actor_import::resolve_actor_policy(&policy_imports, base_dir);
                match policy {
                    Some(p) => println!(
                        "PASS ifml — {} policy import(s) resolve ({} actor(s), {} capability(ies))",
                        policy_imports.len(),
                        p.actors.len(),
                        p.capabilities.len()
                    ),
                    None => {
                        hard += 1;
                        println!(
                            "FAIL ifml — {} imports policy file(s) but none compile",
                            path.display()
                        );
                        println!(
                            "     hint: check the .actor sources for compile errors \
                             (the run path warns and continues past them)"
                        );
                    }
                }
            }
            Err(e) => {
                hard += 1;
                println!("FAIL ifml — {e}");
                println!(
                    "     hint: fix the pherolang interaction-model errors above \
                     (E0104–E0108 name the exact token — declare the backing \
                     view, action, or capability)"
                );
            }
        }
    }
    (hard, soft)
}

/// The union integrity pass (pherolang #114) over the gathered artifacts:
/// the cross-layer lifecycle wiring no per-surface compiler can see.
/// `phero_driver::check_integrity` diagnoses — across the whole provided
/// union, one application — capability clauses naming undeclared
/// capabilities, granted capabilities no operation or search carries,
/// `.ifml` action declarations bound to no service operation,
/// subscription consumers naming no deploy component, and flow
/// `requires:`/`roles:` resolving into no actor. Every check is opt-in in
/// the house style: it fires only when both counterpart surfaces are
/// present (no actor artifacts silences the capability checks, no deploy
/// artifacts the consumer check).
///
/// Doctor re-compiles each surface through the SAME ingest helpers the
/// per-surface checks above use (`read_and_compile_ddd`,
/// `read_and_compile_evt`, `compile_and_check_ifml`, and the deploy
/// compile from the sources `read_and_resolve_deploy` gathered) — via the
/// SHARED `gather_cross_surface` the graph-analytics plane consumes
/// (issue #673), so this stage cannot drift from what ingest ships.
/// Error-severity diagnostics are hard failures; the stage renders
/// path-tagged against the owning file's source. Actor models arrive
/// through the `.ifml` policy imports and the standalone `--actor-files`
/// (issue #236); the latter render against their own source.
///
/// Returns the (hard_failures, soft_warnings) contributed.
fn check_union_integrity(
    cross: &crate::doctor_graph::UnionGather,
    sources: &std::collections::BTreeMap<String, String>,
) -> (usize, usize) {
    if cross.is_empty() {
        return (0, 0);
    }

    let designs: Vec<(String, phero_ir::ddd::DddModel)> = cross
        .designs
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let events: Vec<(String, phero_ir::events::EventModel)> = cross
        .events
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let deploys: Vec<(String, phero_ir::deploy::DeployModel)> = cross
        .deploys
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let flows: Vec<(String, phero_ir::ifml::IfmlModel)> = cross
        .flows
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let actors: Vec<(String, phero_ir::ActorModel)> = cross
        .actors
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();

    // The case bucket (pherolang#436, CM6) joins the union sweep: the
    // gather carries every design's OWNED cases (CM1), so the case checks
    // (`X0016`/`X0017`) run over real artifacts.
    let cases: Vec<(String, phero_ir::cmmn::CmmnModel)> = cross
        .cases
        .iter()
        .map(|file| (file.display.clone(), file.model.clone()))
        .collect();
    let mut diagnostics =
        phero_driver::check_integrity(&designs, &actors, &events, &deploys, &flows, &cases);
    crate::doctor_graph::drop_scoped_capability_x0002(&mut diagnostics, &actors);
    if diagnostics.is_empty() {
        println!(
            "PASS union integrity — {} design(s), {} actor model(s), {} event contract(s), \
             {} deployment(s), {} flow(s) cross-checked (pherolang #114)",
            designs.len(),
            actors.len(),
            events.len(),
            deploys.len(),
            flows.len(),
        );
        return (0, 0);
    }

    let mut hard = 0usize;
    let mut soft = 0usize;
    for (_path, diagnostic) in &diagnostics {
        if diagnostic.is_error() {
            hard += 1;
        } else {
            soft += 1;
        }
    }
    // Warnings alone do not fail the stage (the soft count is what doctor
    // reports), so the header says WARN rather than FAIL (issue #1068).
    let verdict = if hard > 0 { "FAIL" } else { "WARN" };
    println!("{verdict} union integrity — dangling cross-layer wiring:");
    // Group consecutive same-path diagnostics so each file's block renders
    // once against its source (the phero-cli `group_by_path` shape).
    let mut grouped: Vec<(String, Vec<phero_driver::Diagnostic>)> = Vec::new();
    for (path, diagnostic) in &diagnostics {
        match grouped.last_mut() {
            Some((group_path, group)) if *group_path == *path => group.push(diagnostic.clone()),
            _ => grouped.push((path.clone(), vec![diagnostic.clone()])),
        }
    }
    for (path, group) in &grouped {
        let source = sources.get(path).map(String::as_str).unwrap_or_default();
        print!("{}", phero_driver::render(path, source, group));
    }
    println!(
        "     hint: declare the missing capability/op binding, carry the granted \
         capability on an operation or search, or point the subscription at a \
         declared deploy component (pherolang #114's diagnostic text names each)"
    );
    (hard, soft)
}

/// The resolved-profile PASS line plus the API-key authorization INFO line.
fn report_profiles_pass(plan: &crate::profile::BuildPlan) {
    println!(
        "PASS profiles.toml — {} entity, {} domain, {} global generator(s)",
        plan.entity_generators.len(),
        plan.domain_generators.len(),
        plan.global_generators.len()
    );
    report_api_key_authz(plan);
}

/// The resolved API-key authorization mode (issue #635), as an INFO line.
/// Doctor holds no graph, so the policy-aware consequence (the ops whose
/// gates keys skip / the capabilities no key reaches) is the run path's
/// `api_key_authz` Warning; doctor names the mode and what it means.
fn report_api_key_authz(plan: &crate::profile::BuildPlan) {
    let authz = plan.api_key_authz;
    let meaning = match authz.mode {
        crate::profile::ApiKeyMode::Bypass => {
            "API-key sessions skip the actor-policy capability / never_both / grant-when \
             gates (scope + tenancy RLS and op-level `when` still apply)"
        }
        crate::profile::ApiKeyMode::Agent => {
            "API-key sessions are agent principals: agent-admitting grants authorize \
             them, human-only grants deny them (403)"
        }
        crate::profile::ApiKeyMode::Delegated => {
            "API-key sessions act as the user who minted them (the creator's current \
             org role, a human session); a key with no member creator answers 401"
        }
        crate::profile::ApiKeyMode::PerKey => {
            "each API key is stamped at mint time: `agent` keys are agent principals, \
             `human` keys act as the user who minted them"
        }
    };
    println!(
        "INFO api-key authorization — api_key_mode = \"{}\", unmodified_grants = \"{}\": {meaning}{}",
        authz.mode.as_str(),
        authz.unmodified_grants.as_str(),
        if authz.rls_plane {
            "; the policy-derived RLS carries the session-kind predicate (session_kind_planes \"rls\")"
        } else {
            ""
        }
    );
}

/// Profile/target vs topology cross-check (pherolang #49): a
/// `cloudflareWorkers` profile needs the Workers deployment topology and
/// vice versa — a deploy file and a profiles.toml that disagree describe
/// scaffolds that cannot host the declared components. Skipped when no
/// profiles.toml resolved (nothing to disagree with). Returns the hard
/// failures contributed.
fn check_deploy_topology(
    models: &[codegraph_core::types::DeployModelGraph],
    build_plan: Option<&crate::profile::BuildPlan>,
) -> usize {
    use crate::profile::DeploymentTopology;
    let Some(plan) = build_plan else {
        return 0;
    };
    let topology = plan.deployment_topology();
    let has_workers_profile = models
        .iter()
        .any(|m| m.profiles.iter().any(|p| p.target == "cloudflareWorkers"));
    match (has_workers_profile, topology) {
        (true, other) if other != DeploymentTopology::Workers => {
            println!(
                "FAIL deploy — a cloudflareWorkers profile needs the Workers deployment \
                 topology (profiles.toml says {})",
                other.as_str()
            );
            println!(
                "     hint: set deployment_topology = \"workers\" in profiles.toml \
                 (or retarget the profile)"
            );
            1
        }
        (false, DeploymentTopology::Workers) => {
            println!(
                "FAIL deploy — the Workers deployment topology needs a cloudflareWorkers \
                 profile; no .deploy model declares one"
            );
            println!("     hint: add a profile with target: cloudflareWorkers to the .deploy file");
            1
        }
        _ => 0,
    }
}

/// Component-coverage cross-check (pherolang #49): every domains.toml domain
/// that declares entities should appear as an application component in the
/// deployment models — a domain with no component has nowhere to run in
/// the declared architecture. Advisory (WARN, never FAIL): a deployment
/// may legitimately be narrower than the full model during rollout.
/// Returns the soft warnings contributed.
fn check_deploy_component_coverage(
    models: &[codegraph_core::types::DeployModelGraph],
    domain_config: Option<&codegraph_config::config::DomainConfig>,
) -> usize {
    let Some(config) = domain_config else {
        return 0;
    };
    let declared: HashSet<String> = models
        .iter()
        .flat_map(|m| m.applications.iter())
        .flat_map(|a| a.components.iter().map(|c| c.name.clone()))
        .collect();
    let mut warnings = 0;
    let mut names: Vec<&String> = config
        .domains
        .iter()
        .filter(|(_, entry)| !entry.entities.is_empty())
        .map(|(name, _)| name)
        .collect();
    names.sort();
    for name in names {
        if declared.contains(name) {
            continue;
        }
        warnings += 1;
        println!(
            "WARN deploy — domain '{name}' declares entities but no application component \
             named '{name}'"
        );
        println!(
            "     hint: add a component '{name}' to the .deploy application \
             (or accept the gap: the domain may be intentionally outside this deployment)"
        );
    }
    warnings
}

/// What the profiles.toml leg of doctor contributes.
struct ProfilesCheck {
    hard_failures: usize,
    soft_warnings: usize,
    plan: Option<crate::profile::BuildPlan>,
    /// Issue #18: the resolved npm scope of the generated UI's component
    /// packages (explicit `meta.ui_package_scope`, else kebab(app_name));
    /// `None` when the plan builds no UI scaffold.
    ui_package_scope: Option<String>,
}

/// Load + resolve profiles.toml into a BuildPlan (PASS/FAIL/WARN printed).
fn check_profiles(args: &DoctorArgs) -> ProfilesCheck {
    let mut out = ProfilesCheck {
        hard_failures: 0,
        soft_warnings: 0,
        plan: None,
        ui_package_scope: None,
    };
    let profiles_path = args
        .profiles_config
        .clone()
        .unwrap_or_else(|| PathBuf::from("profiles.toml"));
    if !profiles_path.exists() {
        out.soft_warnings += 1;
        println!("WARN no profiles.toml — running all generators");
        println!("     hint: run `codegraph init` to scaffold one");
        return out;
    }
    match crate::profile::load_and_resolve_profile(&profiles_path, "default", None).and_then(
        |resolved| {
            let registry = crate::profile::CapabilityRegistry::new();
            let plan = crate::profile::BuildPlan::from_profile(&resolved, &registry)?;
            let retired = crate::init::retired_generators::report_retired_generators(&resolved);
            Ok((plan, resolved.meta, retired))
        },
    ) {
        Ok((plan, meta, retired)) => {
            out.soft_warnings += retired;
            report_profiles_pass(&plan);
            // Issue #970 §2: the lifecycle-trait templates render only with a
            // hooks-api crate; without one the generator is a no-op.
            if plan.has_entity_gen("lifecycle_trait")
                && meta
                    .hooks_api_crate
                    .as_deref()
                    .unwrap_or_default()
                    .is_empty()
            {
                out.soft_warnings += 1;
                println!(
                    "WARN hooks — the plan runs `lifecycle_trait`, but no `meta.hooks_api_crate` \
                     is set, so it emits nothing"
                );
                println!(
                    "     hint: set meta.hooks_api_crate in profiles.toml, or drop \
                     `lifecycle_trait` from the profile"
                );
            }
            match crate::init::ui_packages::resolve_doctor_scope(&plan, &meta) {
                Ok(scope) => out.ui_package_scope = scope,
                Err(e) => {
                    out.hard_failures += 1;
                    println!("FAIL profiles.toml — {e}");
                }
            }
            out.plan = Some(plan);
        }
        Err(e) => {
            out.hard_failures += 1;
            println!("FAIL profiles.toml — {e}");
            println!(
                "     hint: fix profile config in {}",
                profiles_path.display()
            );
        }
    }
    out
}

/// Validate an existing consumer project. Prints pass/fail checks and
/// returns Err when any hard check fails; Ok carries the outcome counts.
pub fn cmd_doctor(args: &DoctorArgs) -> Result<DoctorSummary> {
    let mut hard_failures: usize = 0;
    let mut soft_warnings: usize = 0;
    let mut model_warnings: usize = 0;

    println!("codegraph doctor");

    let domain_config = codegraph_config::config::parse_domain_config(&args.config);
    match &domain_config {
        Ok(config) => println!(
            "PASS domains.toml — {} domain(s) configured",
            config.domains.len()
        ),
        Err(e) => {
            hard_failures += 1;
            println!("FAIL domains.toml — {e}");
            println!("     hint: fix TOML syntax in {}", args.config.display());
        }
    }

    // Issue #702: the domain key is the single Postgres schema source of
    // truth; a divergent `postgres_schema` is a hard failure — the same
    // predicate the generation-time gate enforces, so doctor and generation
    // cannot drift.
    if let Ok(config) = &domain_config {
        for divergence in codegraph_generate::consistency::postgres_schema_alignments(config) {
            hard_failures += 1;
            println!("FAIL domain-schemas — {divergence}");
            println!(
                "     hint: set postgres_schema equal to the domain key (the init scaffold \
                 emits them already equal)"
            );
        }
    }

    // Media storage (issue #625): the same checks the run path runs.
    if let Ok(config) = &domain_config {
        let (hard, soft) = check_media(config);
        hard_failures += hard;
        soft_warnings += soft;
    }

    // Scan the schemas dir (when provided) up front: the classifier verdict
    // depends on whether JSON schemas are present.
    let schemas_dir = args.schemas.as_deref();
    let mut schemas_dir_exists = false;
    let mut schemas_has_json = false;
    if let Some(dir) = schemas_dir
        && dir.is_dir()
    {
        schemas_dir_exists = true;
        schemas_has_json = walkdir::WalkDir::new(dir)
            .into_iter()
            .filter_map(|e| e.ok())
            .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"));
    }

    match &args.classifier {
        Some(classifier) => {
            match codegraph_classifier::config::parse_classifier_config(classifier) {
                Ok(config) => println!(
                    "PASS classifier.toml — {} naming rule(s)",
                    config.naming_rules.len()
                ),
                Err(e) => {
                    hard_failures += 1;
                    println!("FAIL classifier.toml — {e}");
                    println!("     hint: fix TOML syntax in {}", classifier.display());
                }
            }
        }
        None if schemas_has_json => {
            hard_failures += 1;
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

    // The resolved plan feeds the deploy cross-checks below (profile
    // target vs topology); absent when profiles.toml is missing (nothing
    // to cross-check against). The ui-package scope is issue #18's.
    let profiles = check_profiles(args);
    hard_failures += profiles.hard_failures;
    soft_warnings += profiles.soft_warnings;
    let build_plan = profiles.plan;
    let ui_package_scope = profiles.ui_package_scope;

    // The v1 support matrix (issue #849 §3): warn when the plan selects a
    // topology × feature combination v1 does not claim.
    if let Some(plan) = build_plan.as_ref() {
        soft_warnings += crate::init::support_matrix::report_unsupported_combinations(
            plan,
            domain_config.as_ref().ok(),
        );
    }

    let mox_mode = !args.mox_files.is_empty();
    let rosetta_mode = !args.rosetta_files.is_empty();
    let model_mode = mox_mode || rosetta_mode;
    if schemas_dir_exists {
        if schemas_has_json {
            println!(
                "PASS schemas — {} contains JSON schema(s)",
                schemas_dir.unwrap().display()
            );
        } else if model_mode {
            soft_warnings += 1;
            model_warnings += 1;
            let label = if rosetta_mode {
                "rosetta-first"
            } else {
                "mox-first"
            };
            println!(
                "WARN schemas — no *.json files under {} ({label} project)",
                schemas_dir.unwrap().display()
            );
        } else {
            hard_failures += 1;
            println!(
                "FAIL schemas — no *.json files under {}",
                schemas_dir.unwrap().display()
            );
            println!("     hint: add JSON schemas or run `codegraph add domain <name>`");
        }
    } else if model_mode {
        if rosetta_mode {
            println!("INFO schemas — rosetta-first project; no JSON schemas directory");
        } else {
            println!("INFO schemas — mox-first project; no JSON schemas directory");
        }
    } else {
        hard_failures += 1;
        match schemas_dir {
            Some(dir) => println!("FAIL schemas — {} does not exist", dir.display()),
            None => println!("FAIL schemas — no schemas directory and no --mox-files"),
        }
        println!("     hint: create the directory and add JSON schemas");
    }

    // ONE mox read for the whole doctor run: the mox validation block and
    // the graph-analytics plane below consume the SAME MoxSources (issue
    // #673 — the import-schema failures print once, the union compile is
    // the graph plane's only additional cost).
    let mox_sources = read_mox_sources(&args.mox_files);

    if mox_mode {
        let (hard, soft) = check_mox_files(&mox_sources, domain_config.as_ref().ok());
        hard_failures += hard;
        soft_warnings += soft;
        model_warnings += soft;
        // Structured incompleteness reporting (issue #279): advisory WARN
        // lines in the shared vocabulary — hard failures stay above.
        let findings = crate::doctor_extras::scan_mox_incompleteness(&args.mox_files);
        for finding in &findings {
            println!("{}", crate::doctor_extras::report_line(finding));
        }
        let incomplete = findings.len();
        soft_warnings += incomplete;
        model_warnings += incomplete;
    } else if rosetta_mode {
        let (hard, soft) = check_rosetta_files(
            &args.rosetta_files,
            domain_config.as_ref().ok(),
            &build_plan
                .as_ref()
                .map(|p| p.database_target().to_string())
                .unwrap_or_else(|| "postgres".to_string()),
        );
        hard_failures += hard;
        soft_warnings += soft;
        model_warnings += soft;
    } else if schemas_has_json {
        soft_warnings += 1;
        model_warnings += 1;
        println!("WARN no .mox files — JSON schemas are the primary model source");
        println!(
            "     hint: consider migrating: codegraph migrate --schemas {} --output <dir>",
            schemas_dir.unwrap().display()
        );
    }

    // The .ddd design plane is additive to any model source: compile-verify
    // each design when provided (issue #449). Not a model-source check, so
    // it never feeds model_warnings.
    if !args.ddd_files.is_empty() {
        let lock_dir = args
            .config
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let (hard, soft) = check_ddd_files(&args.ddd_files, domain_config.as_ref().ok(), lock_dir);
        hard_failures += hard;
        soft_warnings += soft;
    }

    // The .evt events plane is additive to any model source:
    // compile-verify each contract when provided (issue #454). Not a
    // model-source check, so it never feeds model_warnings.
    if !args.evt_files.is_empty() {
        let (hard, soft) = check_evt_files(&args.evt_files);
        hard_failures += hard;
        soft_warnings += soft;
    }

    // The .ifml interaction plane is additive to any model source:
    // parse-verify each file when provided (issue #468 phase 1), and
    // resolve its policy imports read-only. Not a model-source check, so
    // it never feeds model_warnings.
    if !args.ifml_files.is_empty() {
        let (hard, soft) = check_ifml_files(&args.ifml_files);
        hard_failures += hard;
        soft_warnings += soft;
    }

    // Standalone actor policies (issue #236): an explicit file that does
    // not compile is a hard failure — the run path refuses it the same way.
    if !args.actor_files.is_empty() {
        let (hard, soft) = check_actor_files(&args.actor_files, domain_config.as_ref().ok());
        hard_failures += hard;
        soft_warnings += soft;
    }

    // The .deploy deployment plane (pherolang #49): compile-verify each
    // file when provided. Compilation is hoisted ahead of the
    // extension-points check (#510) so both checks share one parse of the
    // deploy surface; the topology/component cross-checks run in the
    // deploy block below. Not a model-source check, so it never feeds
    // model_warnings.
    let deploy_models = if !args.deploy_files.is_empty() {
        let (models, hard, soft) = compile_deploy_files(&args.deploy_files);
        hard_failures += hard;
        soft_warnings += soft;
        models
    } else {
        Vec::new()
    };

    // The extension-points plane (issue #503): the run path consumes this
    // config for the push-integration surface, so doctor validates it.
    if let Some(ext_path) = &args.extension_points {
        let (hard, soft) = check_extension_points(
            ext_path,
            domain_config.as_ref().ok(),
            &args.mox_files,
            args.schemas.as_deref(),
            &deploy_models,
        );
        hard_failures += hard;
        soft_warnings += soft;
    }

    if !deploy_models.is_empty() {
        let (hard, soft) = check_deploy_files(
            &deploy_models,
            build_plan.as_ref(),
            domain_config.as_ref().ok(),
        );
        hard_failures += hard;
        soft_warnings += soft;
    }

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
    {
        let (hard, soft) = check_union_integrity(&cross, &cross_sources);
        hard_failures += hard;
        soft_warnings += soft;
    }

    // The Ask 1 protected-op WARN (issue #619): the join of the designs
    // and flows the gather just compiled — a `protected` op is reported
    // only when an `.ifml` action binds it, the same line the run path's
    // validation pass prints. Unbound protected ops are by design.
    soft_warnings += crate::doctor_graph::report_protected_op_dead_triggers(&cross);

    // Events producer parity (issue #820 slice a): the SAME sentences the
    // run path hard-errors on, as WARN lines, while the `events_producer`
    // flag is off. Diagnostic mode never fails; silent when no `.ddd` op
    // emits a declared `.evt` event.
    let config_ref = domain_config.as_ref().ok();
    soft_warnings += report_for_run(args, config_ref, &cross, build_plan.as_ref());

    // DTO shapes with no `dto_boundaries` in the profile (issue #979).
    soft_warnings += crate::init::dto_boundaries_check::report_implied_dto_boundaries(
        &cross.designs,
        build_plan.as_ref(),
    );

    // Case deployment projection parity (issue #921): the run path's
    // `check_case_deployment` refusals, over a scratch graph of the same
    // `.ddd` + `.deploy` sources — identical text, hard failures.
    hard_failures += crate::doctor_cases::report(args, config_ref, &cross, build_plan.as_ref());

    // `.ddd` lifecycle propagation parity (issue #1067): the run path's
    // `check_entity_lifecycle` refusals over a scratch graph of the same
    // `.mox` + `.ddd` sources — identical text, hard failures.
    hard_failures += crate::doctor_lifecycle::report(args, config_ref, &cross);

    // The graph-analytics plane (issue #673): the upstream semantic graph
    // + the sweep analytics (separation-of-duty across merged policies,
    // monotonicity, dead capabilities) over the SERIALIZED artifact, plus
    // the reachability passthrough. Findings are advisory warnings by
    // default and hard failures under --fail-on-findings.
    {
        let (hard, soft) = crate::doctor_graph::check_graph_plane(args, &mox_sources, &cross);
        hard_failures += hard;
        soft_warnings += soft;
    }

    if let Ok(config) = domain_config.as_ref() {
        let checks =
            crate::doctor_dependencies::check_domain_dependencies(config, args.config.parent());
        if !checks.is_empty() {
            let (hard, soft) = crate::doctor_dependencies::print_dependency_checks(&checks);
            hard_failures += hard;
            soft_warnings += soft;
        }
    }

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
                hard_failures += 1;
                println!("FAIL codegraph-ops.toml — {e}");
                println!("     hint: fix manifest syntax in {}", path.display());
            }
        },
        None => {
            soft_warnings += 1;
            println!("WARN no codegraph-ops.toml — run generation with the ops generator");
        }
    }

    // Wrapper drift (issue #348): diff every `*-graph` wrapper under the
    // project root (domains.toml's parent) against this binary's driver
    // API. Advisory — each drifted wrapper adds one soft warning with the
    // per-field CLI-flag hint.
    let drift_scan_root = args
        .config
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    // Vendored UI packages (issue #18) — one advisory WARN at most.
    if let Some(scope) = &ui_package_scope {
        soft_warnings += crate::init::ui_packages::report(&drift_scan_root, scope);
    }

    for drift in crate::init::wrapper_drift::check_wrapper_drift(&drift_scan_root) {
        if !drift.is_drifted() {
            continue;
        }
        soft_warnings += 1;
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

    soft_warnings += check_codegraph_rev();
    soft_warnings += check_graph_cache(args);

    match codegraph_ops::env::resolve_psql() {
        Some(psql) => println!("PASS psql — {}", psql.display()),
        None => {
            soft_warnings += 1;
            println!("WARN psql not found");
            println!(
                "     hint: install postgresql-client or set PSQL_PATH (required by the api suite)"
            );
        }
    }
    match codegraph_ops::env::resolve_npx() {
        Some(npx) => println!("PASS npx — {}", npx.display()),
        None => {
            soft_warnings += 1;
            println!("WARN npx not found");
            println!("     hint: install node — npx is used for supabase/playwright");
        }
    }
    match std::process::Command::new("hurl").arg("--version").output() {
        Ok(_) => println!("PASS hurl — on PATH"),
        Err(_) => {
            soft_warnings += 1;
            println!("WARN hurl not found");
            println!("     hint: install hurl for api contract tests");
        }
    }

    match std::env::var("APP_DATABASE_URL") {
        Ok(_) => println!("PASS APP_DATABASE_URL — app_user pool enabled"),
        Err(_) => {
            soft_warnings += 1;
            println!("WARN APP_DATABASE_URL not set — server runs in legacy mode");
            println!(
                "     hint: set APP_DATABASE_URL to postgres://app_user:<pass>@host/db so request context rides the statement payload (#169)"
            );
        }
    }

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

/// The doctor's `[media]` checks; returns `(hard_failures, soft_warnings)`.
///
/// Media storage (issue #625 PR-A): the provider capability matrix and
/// the key template need no graph — doctor runs the same check the run
/// path runs (generate::media::validate_media_matrix_and_template), so
/// doctor and generation cannot drift. Structural `[media]` checks ride
/// the domains.toml parse in `cmd_doctor`. Hard failure on mismatch; an INFO line
/// per configured domain keeps the plane visible.
fn check_media(config: &codegraph_config::DomainConfig) -> (usize, usize) {
    let mut counts = (0, 0);
    for (name, entry) in &config.domains {
        let Some(media) = &entry.media else {
            continue;
        };
        // Issue #795: a plain-http s3 endpoint ships credentials-signed
        // requests (and the bytes) in clear text. Fine for a loopback
        // dev store; anything else is a WARN, never silent.
        if let Some(endpoint) = codegraph_generate::media::plan::insecure_s3_endpoint(media) {
            counts.1 += 1;
            println!(
                "WARN media — {name}: media.s3.endpoint {endpoint:?} is plain http:// on a \
                 non-loopback host — object bytes and signed requests travel unencrypted"
            );
            println!("     hint: use an https:// endpoint outside local development");
        }
        match codegraph_generate::media::plan::validate_media_matrix_and_template(name, media) {
            Ok(()) => println!(
                "INFO media — {name}: {} / {} (bucket \"{}\")",
                media.provider.as_str(),
                media.upload_mode.as_str(),
                media.bucket
            ),
            Err(e) => {
                counts.0 += 1;
                println!("FAIL media — {e}");
            }
        }
    }
    // One provider per app in v1 (issue #625 PR-B): the SAME check the
    // run path runs, so doctor and generation cannot drift.
    if let Err(e) = codegraph_generate::media::validate_media_provider_consistency(config) {
        counts.0 += 1;
        println!("FAIL media — {e}");
    }
    counts
}

/// Append a `[domains.<name>]` entry to `config_path` and create the
/// starter model (verified before write). Rosetta-first projects (detected
/// via `model/*.rosetta` or the `--rosetta` flag) get `model/<name>.rosetta`
/// sigil-verified through parse/lower/resolve; everything else gets the
/// .mox starter (compile-verified, init precedent). Neither mode creates a
/// `schemas/` directory. Refuses duplicate domains.
pub fn cmd_add_domain(config_path: &Path, domain_name: &str, rosetta: bool) -> Result<()> {
    let name = normalize_domain_name(domain_name);
    if name.is_empty() {
        return Err(Error::Config("domain name cannot be empty".to_string()));
    }

    let existing = codegraph_config::config::parse_domain_config(config_path)
        .map_err(|e| Error::Config(format!("parse '{}': {e}", config_path.display())))?;
    if existing.domains.contains_key(&name) {
        return Err(Error::Config(format!(
            "domain '{name}' already exists in {}",
            config_path.display()
        )));
    }

    let raw = fs::read_to_string(config_path)
        .map_err(|e| Error::Config(format!("read '{}': {e}", config_path.display())))?;
    let mut value: toml::Value = toml::from_str(&raw)
        .map_err(|e| Error::Config(format!("parse '{}': {e}", config_path.display())))?;

    let root = value.as_table_mut().ok_or_else(|| {
        Error::Config(format!(
            "'{}' is not a TOML document",
            config_path.display()
        ))
    })?;
    if !root.contains_key("domains") {
        root.insert(
            "domains".to_string(),
            toml::Value::Table(toml::Table::new()),
        );
    }
    let domains_table = root
        .get_mut("domains")
        .and_then(|d| d.as_table_mut())
        .ok_or_else(|| {
            Error::Config(format!(
                "'domains' in {} is not a TOML table",
                config_path.display()
            ))
        })?;

    let label: String = heck::ToTitleCase::to_title_case(name.as_str());
    let mut entry = toml::Table::new();
    entry.insert("label".to_string(), toml::Value::String(label.clone()));
    entry.insert("schema_dir".to_string(), toml::Value::String(name.clone()));
    entry.insert(
        "postgres_schema".to_string(),
        toml::Value::String(name.clone()),
    );
    domains_table.insert(name.clone(), toml::Value::Table(entry));

    let new_content = toml::to_string_pretty(&value)
        .map_err(|e| Error::Config(format!("serialize '{}': {e}", config_path.display())))?;

    let re_parsed = codegraph_config::config::parse_domain_config_str(&new_content)
        .map_err(|e| Error::Config(format!("re-parse domains.toml after append: {e}")))?;
    if !re_parsed.domains.contains_key(&name) {
        return Err(Error::Config(format!(
            "internal error: appended domain '{name}' missing after round-trip"
        )));
    }

    fs::write(config_path, &new_content)?;

    // Starter model: shared template, verified before write. Rosetta-first
    // projects (model/*.rosetta present or --rosetta) get a .rosetta starter
    // namespaced `{app_name}.{domain}`; everything else keeps the .mox
    // starter. The hint names the codegraph binary — the consumer wrapper's
    // name is not known here, and `codegraph run --mox-files …` works in any
    // project.
    let model_dir = match config_path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join("model"),
        _ => PathBuf::from("model"),
    };
    let rosetta_mode = rosetta
        || model_dir.read_dir().is_ok_and(|entries| {
            entries
                .filter_map(|e| e.ok())
                .any(|e| e.path().extension().and_then(|x| x.to_str()) == Some("rosetta"))
        });
    let model_path = if rosetta_mode {
        let app_name = re_parsed.defaults.app_name.clone();
        let model_content =
            super::model_starter::starter_model_rosetta(&name, &label, &app_name, "codegraph")
                .map_err(Error::Config)?;
        let rosetta_rel = format!("model/{name}.rosetta");
        let verification = super::rosetta_model::verify_rosetta_sources(&[
            super::rosetta_model::RosettaFileCheck {
                name: rosetta_rel.clone(),
                text: model_content.clone(),
            },
        ]);
        if !verification.hard_errors.is_empty() {
            return Err(Error::Config(format!(
                "starter model '{rosetta_rel}' failed sigil verification — refusing to write: {}",
                verification.hard_errors.join("; ")
            )));
        }
        fs::create_dir_all(&model_dir)?;
        let path = model_dir.join(format!("{name}.rosetta"));
        if !path.exists() {
            fs::write(&path, model_content)?;
        }
        path
    } else {
        let model_content = super::model_starter::starter_model_mox(&name, &label, "codegraph")
            .map_err(Error::Config)?;
        let mox_rel = format!("model/{name}.mox");
        let compilation = crate::ingest::compiler_stack::compile_files(
            &[(mox_rel.clone(), model_content.clone())],
            &phero_driver::DomainImports::default(),
        );
        if compilation.model.is_none() {
            return Err(Error::Config(format!(
                "starter model '{mox_rel}' does not compile — refusing to write"
            )));
        }
        fs::create_dir_all(&model_dir)?;
        let path = model_dir.join(format!("{name}.mox"));
        if !path.exists() {
            fs::write(&path, model_content)?;
        }
        path
    };

    println!("Added domain '{name}' (label {label}, schema_dir {name}, postgres_schema {name})");
    println!("Updated {}", config_path.display());
    println!("Created {}", model_path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn normalizes_project_names_to_kebab() {
        assert_eq!(normalize_project_name("My App"), "my-app");
        assert_eq!(normalize_project_name("demo-app"), "demo-app");
        assert_eq!(normalize_project_name("Already_Snake"), "already-snake");
        assert_eq!(normalize_project_name("  Spaces Around  "), "spaces-around");
    }

    #[test]
    fn normalizes_domain_names_to_snake() {
        assert_eq!(normalize_domain_name("Billing"), "billing");
        assert_eq!(normalize_domain_name("Order Items"), "order_items");
        assert_eq!(normalize_domain_name("pay-roll"), "pay_roll");
    }

    #[test]
    fn resolve_target_dir_uses_name_under_parent() {
        assert_eq!(
            resolve_target_dir(Path::new("."), "demo-app"),
            PathBuf::from("demo-app")
        );
        assert_eq!(
            resolve_target_dir(Path::new("/tmp/foo"), "demo-app"),
            PathBuf::from("/tmp/foo/demo-app")
        );
        assert_eq!(
            resolve_target_dir(Path::new("/tmp/foo/demo-app"), "demo-app"),
            PathBuf::from("/tmp/foo/demo-app")
        );
    }

    #[test]
    fn would_overwrite_only_reports_existing_files() {
        let dir = TempDir::new().unwrap();
        let existing = dir.path().join("keep.toml");
        fs::write(&existing, "x").unwrap();
        let files = vec![
            (PathBuf::from("keep.toml"), String::new()),
            (PathBuf::from("fresh.toml"), String::new()),
        ];
        let conflicts = would_overwrite(dir.path(), &files);
        assert_eq!(conflicts, vec![existing]);
    }

    #[test]
    fn extract_codegraph_revs_finds_pins_on_same_and_next_line() {
        let text = r#"
[dependencies]
codegraph = { git = "https://github.com/magick93/codegraph.git", rev = "aaaa" }
codegraph-config = { git = "https://github.com/magick93/codegraph.git",
                     rev = "bbbb" }
other = "0.1"
"#;
        let revs = extract_codegraph_revs(text);
        assert_eq!(revs, vec!["aaaa".to_string(), "bbbb".to_string()]);
    }

    #[test]
    fn add_domain_appends_and_rejects_duplicates() {
        let dir = TempDir::new().unwrap();
        let config = dir.path().join("domains.toml");
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/domains.toml");
        fs::copy(&fixture, &config).unwrap();

        cmd_add_domain(&config, "Billing", false).unwrap();

        let parsed = codegraph_config::config::parse_domain_config(&config).unwrap();
        assert!(parsed.domains.contains_key("billing"));
        assert_eq!(parsed.domains["billing"].label, "Billing");
        assert_eq!(parsed.domains["billing"].schema_dir, "billing");
        assert_eq!(parsed.domains["billing"].postgres_schema, "billing");

        let model = dir.path().join("model/billing.mox");
        assert!(model.is_file(), "add domain must create model/billing.mox");
        let content = fs::read_to_string(&model).unwrap();
        let compilation = crate::ingest::compiler_stack::compile_files(
            &[("model/billing.mox".to_string(), content)],
            &phero_driver::DomainImports::default(),
        );
        assert!(
            compilation.model.is_some(),
            "starter model must compile: {:?}",
            compilation.diagnostics
        );
        assert_eq!(compilation.model.unwrap().packages[0].name, "billing");

        assert!(!dir.path().join("schemas").exists());

        let err = cmd_add_domain(&config, "billing", false).unwrap_err();
        assert!(format!("{err}").contains("already exists"), "{err}");
    }
}
