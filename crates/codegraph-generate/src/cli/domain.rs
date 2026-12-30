use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::cli::surface::{CliSurface, domain_surfaces};
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{DomainGenerator, DomainGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
pub struct CliDomainContext {
    pub domain: String,
    pub domain_label: String,
    pub entities: Vec<CliSurface>,
}

pub struct CliDomainGenerator {
    output_dir: PathBuf,
}

impl CliDomainGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl DomainGenerator for CliDomainGenerator {
    fn kind(&self) -> DomainGeneratorKind {
        DomainGeneratorKind::CliDomain
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        domain: &str,
        entity_titles: &[String],
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let entities = domain_surfaces(db, config, project, domain, entity_titles).await?;
        if entities.is_empty() {
            return Ok(Vec::new());
        }
        let domain_label = config
            .domains
            .get(domain)
            .map(|d| d.label.clone())
            .unwrap_or_else(|| domain.to_string());

        let ctx = CliDomainContext {
            domain: domain.to_string(),
            domain_label,
            entities,
        };

        let content = render_template_with_project(tera, "cli/domain_command.tera", &ctx, project)?;
        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("cli")
                .join("src")
                .join("commands")
                .join(domain)
                .join("mod.rs"),
            content,
        }])
    }
}
