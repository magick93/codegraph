use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
use crate::cli::surface::domain_surfaces;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
pub struct CliScaffoldContext {
    pub app_name: String,
    /// The environment-variable prefix: the app name, upper snake case
    /// (`{PREFIX}_API_URL`, `{PREFIX}_API_KEY`, …).
    pub env_prefix: String,
    /// The API URL used when no flag, environment or profile names one.
    pub default_url: String,
    /// The modeled commands' roots (issue #995), mounted beside the
    /// domain commands. Empty without IFML commands.
    pub modeled_roots: Vec<super::modeled::ModeledRoot>,
    pub domains: Vec<CliScaffoldDomain>,
    pub uses: CliUses,
}

/// Which helpers the entity commands call: an unused one is a dead-code
/// warning in the CLI binary.
#[derive(Debug, Default, Serialize)]
pub struct CliUses {
    pub entities: bool,
    pub list: bool,
    pub search: bool,
    pub create: bool,
    pub update: bool,
    /// Some command finds a record by its business id.
    pub lookup: bool,
}

#[derive(Debug, Serialize)]
pub struct CliScaffoldDomain {
    pub name: String,
    pub label: String,
}

pub struct CliScaffoldGenerator {
    output_dir: PathBuf,
    modeled_commands: bool,
}

impl CliScaffoldGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            modeled_commands: false,
        }
    }

    /// Mount the modeled commands (issue #995): set when the plan runs the
    /// `cli_commands` generator, which emits `cli/src/modeled/`.
    #[must_use]
    pub fn with_modeled_commands(mut self, on: bool) -> Self {
        self.modeled_commands = on;
        self
    }
}

#[async_trait]
impl GlobalGenerator for CliScaffoldGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::CliScaffold
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let mut domains = Vec::new();
        let mut uses = CliUses::default();
        let ordered: std::collections::BTreeMap<_, _> = config.domains.iter().collect();
        for (name, entry) in ordered {
            let titles: Vec<String> = generation_order
                .iter()
                .filter(|e| &e.domain == name)
                .map(|e| e.schema_title.clone())
                .collect();
            let surfaces = domain_surfaces(db, config, project, name, &titles).await?;
            if surfaces.is_empty() {
                continue;
            }
            uses.entities = true;
            uses.list |= surfaces.iter().any(|s| s.has_list);
            uses.search |= surfaces.iter().any(|s| s.has_fts);
            uses.create |= surfaces.iter().any(|s| s.has_create);
            uses.update |= surfaces.iter().any(|s| s.has_update);
            uses.lookup |= surfaces.iter().any(|s| s.finds_by_business_id());
            domains.push(CliScaffoldDomain {
                name: name.clone(),
                label: entry.label.clone(),
            });
        }

        let ctx = CliScaffoldContext {
            app_name: project.identity.app_name.clone(),
            env_prefix: env_prefix(&project.identity.app_name),
            default_url: project.cli_default_url(),
            modeled_roots: if self.modeled_commands {
                super::modeled::generator::modeled_roots(db, config, generation_order, project)
                    .await?
            } else {
                Vec::new()
            },
            domains,
            uses,
        };

        let mut files = Vec::new();

        let main_rs = render_template_with_project(tera, "cli/main.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("src").join("main.rs"),
            content: main_rs,
        });

        let cargo_toml = render_template_with_project(tera, "cli/cargo_toml.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("Cargo.toml"),
            content: cargo_toml,
        });

        let build_rs = render_template_with_project(tera, "cli/build_rs.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("build.rs"),
            content: build_rs,
        });

        let config_rs = render_template_with_project(tera, "cli/config.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("src").join("config.rs"),
            content: config_rs,
        });

        let output_rs = render_template_with_project(tera, "cli/output.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("src").join("output.rs"),
            content: output_rs,
        });

        let client_rs = render_template_with_project(tera, "cli/client.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("src").join("client.rs"),
            content: client_rs,
        });

        for (template, file) in [
            ("cli/credentials.tera", "credentials.rs"),
            ("cli/session.tera", "session.rs"),
        ] {
            let content = render_template_with_project(tera, template, &ctx, project)?;
            files.push(GeneratedFile {
                path: self.output_dir.join("cli").join("src").join(file),
                content,
            });
        }

        let util_rs = render_template_with_project(tera, "cli/util.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self.output_dir.join("cli").join("src").join("util.rs"),
            content: util_rs,
        });

        if ctx.uses.list {
            files.push(GeneratedFile {
                path: self.output_dir.join("cli").join("src").join("listing.rs"),
                content: render_template_with_project(tera, "cli/listing.tera", &ctx, project)?,
            });
        }

        if ctx.uses.lookup {
            files.push(GeneratedFile {
                path: self.output_dir.join("cli").join("src").join("lookup.rs"),
                content: render_template_with_project(tera, "cli/lookup.tera", &ctx, project)?,
            });
        }

        let commands_mod =
            render_template_with_project(tera, "cli/commands_mod.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("cli")
                .join("src")
                .join("commands")
                .join("mod.rs"),
            content: commands_mod,
        });

        Ok(files)
    }
}

/// The CLI's environment-variable prefix for an app: upper snake case, so
/// `my-app` reads `MY_APP_API_KEY`.
pub fn env_prefix(app_name: &str) -> String {
    let mut prefix: String = app_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    if prefix.is_empty() || prefix.starts_with(|c: char| c.is_ascii_digit()) {
        prefix.insert(0, '_');
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::env_prefix;

    #[test]
    fn env_prefix_is_upper_snake_case() {
        assert_eq!(env_prefix("app"), "APP");
        assert_eq!(env_prefix("my-app"), "MY_APP");
        assert_eq!(env_prefix("crew.base 2"), "CREW_BASE_2");
        assert_eq!(env_prefix("9lives"), "_9LIVES");
    }
}
