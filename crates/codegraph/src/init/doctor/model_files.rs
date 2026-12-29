//! Doctor checks over the domain-plane model files: `.mox` and `.rosetta`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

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
pub(super) fn check_mox_files(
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
    // The run path refuses these before it writes anything (issue #1047).
    if let Some(model) = &model {
        for clash in crate::ingest::mox_ingest::vocabulary::variant_clashes(model) {
            hard += 1;
            println!("FAIL mox — {clash}");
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

/// `[functions]` bindings the project's target cannot run: `sql` on SQLite,
/// `sql` and `external` on Workers (issue #1131). The run path refuses the
/// same ones; this needs no model files.
pub(super) fn check_function_target(
    config: &codegraph_config::config::DomainConfig,
    build_plan: Option<&crate::profile::BuildPlan>,
) -> (usize, usize) {
    let database_target = build_plan.map_or_else(
        || "postgres".to_string(),
        |plan| plan.database_target().to_string(),
    );
    let workers = build_plan.is_some_and(|plan| {
        plan.deployment_topology() == crate::profile::DeploymentTopology::Workers
    });
    match config
        .functions
        .validate_for_target(&database_target, workers)
    {
        Ok(()) => (0, 0),
        Err(e) => {
            println!("FAIL functions — {e}");
            (1, 0)
        }
    }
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
pub(super) fn check_rosetta_files(
    rosetta_files: &[PathBuf],
    domain_config: Option<&codegraph_config::config::DomainConfig>,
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
        // match `func <Name>` declarations in the model. (What the target
        // supports is `check_function_target`; type resolvability
        // needs the graph — the run path enforces it via
        // `check_exposed_function_types`.)
        if let Some(config) = domain_config
            && !config.functions.is_empty()
        {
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
