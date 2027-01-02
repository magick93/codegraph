use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
use crate::db::dialect::{DatabaseTarget, SqlDialect, db_template_for, dialect_for_target};
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;

/// The migration that scopes the webhook subscription lookup to the event's
/// tenant (issue #1076).
pub const WEBHOOK_TENANCY_MIGRATION: &str = "0013_platform_webhook_tenancy_rls.sql";

/// The indexes for cleaning up old webhook deliveries (issue #1145).
const WEBHOOK_RETENTION_MIGRATION: &str = "0020_webhook_retention.sql";

/// The index for one tenant's webhook deliveries (issue #1166).
const WEBHOOK_TENANT_INDEX_MIGRATION: &str = "0021_webhook_delivery_tenant_index.sql";

/// Context for the platform schema migration.
#[derive(Debug, Serialize)]
pub struct PlatformSchemaContext {
    pub is_tenant_scoped: bool,
}

pub struct PlatformSchemaGenerator {
    output_dir: PathBuf,
    dialect: Box<dyn SqlDialect>,
}

impl PlatformSchemaGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            dialect: dialect_for_target(DatabaseTarget::Postgres),
        }
    }

    pub fn with_dialect(mut self, dialect: Box<dyn SqlDialect>) -> Self {
        self.dialect = dialect;
        self
    }
}

#[async_trait]
impl GlobalGenerator for PlatformSchemaGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::PlatformSchema
    }

    fn supported_targets(&self) -> Option<Vec<DatabaseTarget>> {
        Some(vec![DatabaseTarget::Postgres])
    }

    async fn generate(
        &self,
        _db: &dyn GraphQuerier,
        _config: &DomainConfig,
        _generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        // Platform schema is PostgreSQL-only (uses schemas) — skip for dialects without schema support
        if !self.dialect.has_schemas() {
            return Ok(vec![]);
        }

        let ctx = PlatformSchemaContext {
            is_tenant_scoped: true,
        };

        let content = render_template_with_project(
            tera,
            &db_template_for(&*self.dialect, "platform_schema"),
            &ctx,
            project,
        )?;
        // Issue #1076: the tenant-scoped webhook subscription lookup. Its own
        // file because 0005 is applied; the `_rls` suffix puts it in the ops
        // harness's policy phase, after the tables exist, and its name sorts
        // after 0005_platform_schema.sql for the boot runner.
        let webhook_tenancy = render_template_with_project(
            tera,
            "db/webhook_tenancy_migration.tera",
            &serde_json::json!({}),
            project,
        )?;
        let webhook_retention = render_template_with_project(
            tera,
            "db/webhook_retention_migration.tera",
            &serde_json::json!({}),
            project,
        )?;
        let webhook_tenant_index = render_template_with_project(
            tera,
            "db/webhook_delivery_tenant_index_migration.tera",
            &serde_json::json!({}),
            project,
        )?;
        let migrations = crate::db::migrations_root(&self.output_dir);
        Ok(vec![
            GeneratedFile {
                path: migrations.join("0005_platform_schema.sql"),
                content,
            },
            GeneratedFile {
                path: migrations.join(WEBHOOK_TENANCY_MIGRATION),
                content: webhook_tenancy,
            },
            GeneratedFile {
                path: migrations.join(WEBHOOK_RETENTION_MIGRATION),
                content: webhook_retention,
            },
            GeneratedFile {
                path: migrations.join(WEBHOOK_TENANT_INDEX_MIGRATION),
                content: webhook_tenant_index,
            },
        ])
    }
}
