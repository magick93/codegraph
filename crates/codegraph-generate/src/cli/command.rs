//! One entity's CLI commands: `cli/src/commands/{domain}/{module}.rs`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;

use crate::ProjectConfig;
use crate::cli::surface::CliEntity;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

pub struct CliCommandGenerator {
    output_dir: PathBuf,
}

impl CliCommandGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl EntityGenerator for CliCommandGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::CliCommand
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let Some(ctx) = CliEntity::resolve(db, config, project, domain, schema_title).await? else {
            return Ok(Vec::new());
        };

        let content = crate::rust_usage::prune_imports_by(
            &crate::rust_usage::underscore_unused_bindings(&render_template_with_project(
                tera,
                "cli/entity_command.tera",
                &ctx,
                project,
            )?),
            crate::rust_usage::generated_import_used,
        );
        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("cli")
                .join("src")
                .join("commands")
                .join(domain)
                .join(format!("{}.rs", ctx.surface.module_name)),
            content,
        }])
    }
}
