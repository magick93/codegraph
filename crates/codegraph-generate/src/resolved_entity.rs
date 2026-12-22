//! The facts every generator needs about one entity, resolved in one place.
//!
//! An entity's settings, URL segment, exposed operations and persistence
//! lifecycle each combine the graph, `domains.toml` and the `.ddd` design.
//! Generators that combined them on their own disagreed (a handler emitted
//! for a route the router did not mount). They resolve a [`ResolvedEntity`]
//! instead and read the answer.

use codegraph_config::{DomainConfig, EntityConfig};
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::SchemaNode;

use crate::ddd::design::DddDesignSurface;
use crate::error::{Error, Result};
use crate::lifecycle::EntityLifecycle;

/// One entity of one domain.
pub struct ResolvedEntity<'a> {
    pub schema: SchemaNode,
    /// The entity's `domains.toml` entry.
    pub config: Option<&'a EntityConfig>,
    /// The `.ddd` designs of the graph.
    pub designs: DddDesignSurface,
    /// The operations the entity exposes: its design's repository built-ins,
    /// else the configured, graph or default set.
    pub operations: Vec<String>,
    /// The entity's segment in route paths.
    pub path_segment: String,
    pub lifecycle: EntityLifecycle,
}

impl<'a> ResolvedEntity<'a> {
    /// Resolve `title` in `domain`; `None` when the graph has no such schema.
    pub async fn find(
        db: &dyn GraphQuerier,
        config: &'a DomainConfig,
        domain: &str,
        title: &str,
    ) -> Result<Option<Self>> {
        let Some(schema) = db.get_schema_in_domain(title, domain).await? else {
            return Ok(None);
        };
        let entity_config = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(title));
        let designs = DddDesignSurface::from_graph(db).await?;
        let operations =
            crate::ddd::query::effective_operations(db, &designs, config, domain, title).await;
        let lifecycle = EntityLifecycle::of(config, domain, title, &operations, &designs);
        let path_segment = crate::api::api_model::resolve_path_segment(entity_config, &schema);
        Ok(Some(Self {
            schema,
            config: entity_config,
            designs,
            operations,
            path_segment,
            lifecycle,
        }))
    }

    /// [`Self::find`], with a missing schema as an error.
    pub async fn resolve(
        db: &dyn GraphQuerier,
        config: &'a DomainConfig,
        domain: &str,
        title: &str,
    ) -> Result<Self> {
        Self::find(db, config, domain, title)
            .await?
            .ok_or_else(|| Error::SchemaNotFound(title.into()))
    }

    /// Whether the entity exposes `operation` (`create`, `read`, …).
    #[must_use]
    pub fn has(&self, operation: &str) -> bool {
        self.operations.iter().any(|op| op == operation)
    }

    /// Whether the entity serves full-text search (issue #1085).
    #[must_use]
    pub fn has_fts(&self) -> bool {
        crate::filter_fields::entity_has_fts(&self.designs, &self.schema.title, self.config)
    }

    /// Whether the entity serves semantic search.
    #[must_use]
    pub fn has_embeddings(&self) -> bool {
        self.config
            .is_some_and(|config| !config.search.embedding_columns.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::mock::MockEngine;

    fn config() -> DomainConfig {
        toml::from_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"

[domains.sales.entity_config.Receipt]
operations = ["create", "read"]
path_segment = "receipts"
search = { fts_columns = ["number"] }
"#,
        )
        .unwrap()
    }

    fn engine() -> MockEngine {
        let schema = crate::ifml::api_paths::tests::schema;
        MockEngine::builder()
            .with_schema(schema("Receipt", "sales", true))
            .with_schema(schema("Customer", "sales", true))
            .build()
    }

    #[tokio::test]
    async fn the_entity_config_decides_operations_segment_and_search() {
        let (engine, config) = (engine(), config());
        let receipt = ResolvedEntity::resolve(&engine, &config, "sales", "Receipt")
            .await
            .unwrap();
        assert_eq!(receipt.operations, ["create", "read"]);
        assert_eq!(receipt.path_segment, "receipts");
        assert!(receipt.has("read") && !receipt.has("delete"));
        assert!(receipt.has_fts() && !receipt.has_embeddings());
        // Neither update nor delete: insert-only.
        assert!(receipt.lifecycle.append_only);
    }

    #[tokio::test]
    async fn an_unconfigured_entity_takes_the_defaults() {
        let (engine, config) = (engine(), config());
        let customer = ResolvedEntity::resolve(&engine, &config, "sales", "Customer")
            .await
            .unwrap();
        assert!(customer.config.is_none());
        assert_eq!(customer.operations, config.defaults.operations);
        assert_eq!(customer.path_segment, "customer");
        assert!(customer.lifecycle.auditable && !customer.has_fts());
    }

    #[tokio::test]
    async fn a_missing_schema_is_none_or_a_named_error() {
        let (engine, config) = (engine(), config());
        assert!(
            ResolvedEntity::find(&engine, &config, "sales", "Ghost")
                .await
                .unwrap()
                .is_none()
        );
        assert!(matches!(
            ResolvedEntity::resolve(&engine, &config, "sales", "Ghost").await,
            Err(Error::SchemaNotFound(title)) if title == "Ghost"
        ));
    }
}
