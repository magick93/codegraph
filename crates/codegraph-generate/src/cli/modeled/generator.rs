//! The `cli_commands` generator (issue #995): the modeled commands of the
//! IFML manifest, emitted into the generated CLI.
//!
//! Presence-gated: a graph without an IFML manifest, or a manifest without
//! commands, emits nothing. Every command must resolve to a route the
//! server mounts; otherwise generation fails once, naming every rejection.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use phero_ir::ifml_manifest::IfmlManifest;

use super::emit;
use super::facts::ApiCatalog;
use super::plan::CliCommandPlan;
use super::resolve::resolve_plan;
use crate::GenerationEntry;
use crate::ProjectConfig;
use crate::ddd::service_ops::BodyRenderContext;
use crate::error::{Error, Result};
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};

/// The stored manifest, when it declares commands.
pub async fn load_manifest(db: &dyn GraphQuerier) -> Result<Option<IfmlManifest>> {
    let Some(node) = db.get_ifml_manifest().await? else {
        return Ok(None);
    };
    let manifest = crate::ifml::manifest::read_manifest(&node)?;
    Ok((!manifest.commands.is_empty()).then_some(manifest))
}

/// The roots `main.rs` mounts, or none without modeled commands.
pub async fn modeled_roots(db: &dyn GraphQuerier) -> Result<Vec<emit::ModeledRoot>> {
    Ok(match load_manifest(db).await? {
        Some(manifest) => emit::roots(&CliCommandPlan::from_manifest(&manifest).0),
        None => Vec::new(),
    })
}

/// The CLI's domain command names: the domains with generated entities.
#[must_use]
pub fn cli_domains(generation_order: &[GenerationEntry]) -> Vec<String> {
    let mut domains: Vec<String> = generation_order.iter().map(|e| e.domain.clone()).collect();
    domains.sort();
    domains.dedup();
    domains
}

pub struct CliModeledCommandsGenerator {
    output_dir: PathBuf,
}

impl CliModeledCommandsGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl GlobalGenerator for CliModeledCommandsGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::CliModeledCommands
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let Some(manifest) = load_manifest(db).await? else {
            return Ok(Vec::new());
        };
        let catalog = ApiCatalog::from_graph(
            db,
            config,
            &project.identity.api_version,
            &BodyRenderContext::from_project(project),
        )
        .await?;
        let (plan, calls) = resolve_plan(&manifest, &catalog, &cli_domains(generation_order))
            .map_err(|rejections| {
                Error::Config(format!(
                    "the IFML commands cannot be generated ({} rejected):\n{}",
                    rejections.len(),
                    rejections
                        .iter()
                        .map(|r| format!("  - {r}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                ))
            })?;

        let dir = self.output_dir.join("cli").join("src").join("modeled");
        let roots = emit::roots(&plan);
        let rendered = emit::render_roots(&plan, &calls, &project.identity.generator_name);
        // The shared module carries only the helpers the roots call (an
        // unused one is a dead-code warning in the CLI binary).
        let all: String = rendered
            .iter()
            .map(|(_, content)| content.as_str())
            .collect();
        let calls_helper = |name: &str| {
            all.contains(&format!("super::{name}(")) || all.contains(&format!("super::{name}::<"))
        };
        let uses = serde_json::json!({
            "ask": calls_helper("ask") || calls_helper("ask_list"),
            "ask_list": calls_helper("ask_list"),
            "confirm": calls_helper("confirm") || calls_helper("require_confirmation"),
            "require_confirmation": calls_helper("require_confirmation"),
            "table": all.contains("Rendering::Table"),
            "details": all.contains("Rendering::Details"),
            "raw": all.contains("Rendering::Raw"),
            "silent": all.contains("Rendering::Silent"),
        });
        let mut files = vec![GeneratedFile {
            path: dir.join("mod.rs"),
            content: render_template_with_project(
                tera,
                "cli/modeled_mod.tera",
                &serde_json::json!({ "modeled_roots": roots, "uses": uses }),
                project,
            )?,
        }];
        for (module, content) in rendered {
            files.push(GeneratedFile {
                path: dir.join(format!("{module}.rs")),
                content,
            });
        }
        // Reference docs, help and completions (issue #735).
        let docs = super::docs::render_docs(&plan, &project.identity.app_name);
        let docs_dir = self.output_dir.join("cli").join("docs");
        for (name, content) in [
            ("commands.md", docs.commands_md),
            ("help.txt", docs.help_txt),
            ("completions.bash", docs.completions_bash),
            ("completions.zsh", docs.completions_zsh),
        ] {
            files.push(GeneratedFile {
                path: docs_dir.join(name),
                content,
            });
        }
        Ok(files)
    }
}

/// Remove the generated modules under `cli/src/modeled/` that this run did
/// not emit: a dropped root, or every module once a model has no commands.
/// Only files carrying the generated header are touched.
pub(crate) fn sweep_unemitted_modules(
    output_dir: &Path,
    emitted: &std::collections::HashSet<PathBuf>,
) {
    let dir = output_dir.join("cli").join("src").join("modeled");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "rs") || emitted.contains(&path) {
            continue;
        }
        let generated = std::fs::read_to_string(&path)
            .is_ok_and(|content| content.lines().take(4).any(|l| l.contains("DO NOT EDIT.")));
        if generated {
            let _ = std::fs::remove_file(&path);
        }
    }
    let empty = std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none());
    if empty {
        let _ = std::fs::remove_dir(&dir);
    }
    // The docs (issue #735): the four file names the generator owns, each
    // carrying its marker within its first lines.
    let docs = output_dir.join("cli").join("docs");
    for name in super::docs::DOC_FILES {
        let path = docs.join(name);
        if emitted.contains(&path) {
            continue;
        }
        let generated = std::fs::read_to_string(&path).is_ok_and(|content| {
            content
                .lines()
                .take(6)
                .any(|l| l.contains(super::docs::GENERATED_MARKER))
        });
        if generated {
            let _ = std::fs::remove_file(&path);
        }
    }
    let empty = std::fs::read_dir(&docs).is_ok_and(|mut entries| entries.next().is_none());
    if empty {
        let _ = std::fs::remove_dir(&docs);
    }
}
