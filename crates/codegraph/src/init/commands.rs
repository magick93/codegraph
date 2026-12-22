//! Command implementations for `codegraph init` / `add domain`; `doctor` lives
//! in [`super::doctor`] and is re-exported here.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::init::context::{ProjectFeatures, ProjectTemplateContext};
pub use crate::init::doctor::{
    DoctorArgs, DoctorSummary, bodyless_op_seams, check_cases_lock, cmd_doctor,
};
pub(crate) use crate::init::doctor::{MoxSources, declared_package, read_mox_sources};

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
