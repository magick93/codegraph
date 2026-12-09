use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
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
}

#[derive(Debug, Serialize)]
pub struct CliScaffoldDomain {
    pub name: String,
    pub label: String,
    pub entities: Vec<CliScaffoldEntity>,
}

#[derive(Debug, Serialize)]
pub struct CliScaffoldEntity {
    pub name: String,
    pub module_name: String,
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
        let mut domain_entity_map: std::collections::HashMap<String, Vec<CliScaffoldEntity>> =
            std::collections::HashMap::new();
        let mut seen = std::collections::HashSet::new();

        for entry in generation_order {
            let stripped = config.defaults.strip_suffix(&entry.schema_title);
            let module_name = codegraph_naming::to_snake_case(&stripped);
            if !seen.insert((entry.domain.clone(), module_name.clone())) {
                continue;
            }
            domain_entity_map
                .entry(entry.domain.clone())
                .or_default()
                .push(CliScaffoldEntity {
                    module_name,
                    name: stripped,
                });
        }

        let mut domains: Vec<CliScaffoldDomain> = config
            .domains
            .iter()
            .filter_map(|(name, entry)| {
                let entities = domain_entity_map.remove(name.as_str())?;
                Some(CliScaffoldDomain {
                    name: name.clone(),
                    label: entry.label.clone(),
                    entities,
                })
            })
            .collect();
        domains.sort_by(|a, b| a.name.cmp(&b.name));

        let ctx = CliScaffoldContext {
            app_name: project.identity.app_name.clone(),
            env_prefix: env_prefix(&project.identity.app_name),
            default_url: "http://localhost:3000".to_string(),
            modeled_roots: if self.modeled_commands {
                super::modeled::generator::modeled_roots(db).await?
            } else {
                Vec::new()
            },
            domains,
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
