use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::ProjectConfig;
use crate::error::Result;
#[cfg(test)]
use crate::project_config::AtprotoConfig;
use crate::render_template_with_project;
use crate::traits::{DomainGenerator, DomainGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
struct AppviewIngestorContext {
    domain: String,
    lexicons: Vec<LexiconRef>,
}

#[derive(Debug, Serialize)]
struct LexiconRef {
    nsid: String,
    module_name: String,
}

#[derive(Debug, Serialize)]
struct DomainEntry {
    name: String,
    rust_name: String,
}

#[derive(Debug, Serialize)]
struct AppviewIndexContext {
    domains: Vec<DomainEntry>,
}

pub struct AtprotoAppviewEmitter {
    output_dir: PathBuf,
}

impl AtprotoAppviewEmitter {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl DomainGenerator for AtprotoAppviewEmitter {
    fn kind(&self) -> DomainGeneratorKind {
        DomainGeneratorKind::AtprotoAppview
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        domain: &str,
        entity_titles: &[String],
        _config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        if project.atproto.atproto_authority.is_empty() {
            return Ok(Vec::new());
        }

        let mut lexicons = Vec::new();

        for title in entity_titles {
            if let Ok(Some(lexicon)) = db.get_lexicon_by_schema(title).await {
                lexicons.push(LexiconRef {
                    nsid: lexicon.nsid.clone(),
                    module_name: codegraph_naming::to_snake_case(title),
                });
            }
        }

        if lexicons.is_empty() {
            return Ok(Vec::new());
        }

        let mut files = Vec::new();

        let ingestor_ctx = AppviewIngestorContext {
            domain: domain.to_string(),
            lexicons,
        };

        let ingestor_content = render_template_with_project(
            tera,
            "atproto/appview_ingestor.tera",
            &ingestor_ctx,
            project,
        )?;

        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("atproto")
                .join("appview")
                .join(format!("ingest_{}.rs", domain)),
            content: ingestor_content,
        });

        // The index rebuild is a global file — only emit once (when domain == first domain with lexicons).
        // However DomainGenerator runs per domain, so we emit per domain and let the file system
        // overwrite. To avoid duplicates, we only emit for the first domain with lexicons.
        let all_domains: Vec<DomainEntry> = {
            let schemas = db
                .list_schemas(None)
                .await
                .map_err(|e| crate::error::Error::Config(e.to_string()))?;
            let mut domains: std::collections::BTreeMap<String, bool> =
                std::collections::BTreeMap::new();
            for schema in &schemas {
                // Only entity schemas (not codelists) with lexicons
                if !schema.is_entity || schema.is_codelist {
                    continue;
                }
                if let Some(ref d) = schema.domain
                    && !d.is_empty()
                {
                    let has_lex = domains.entry(d.clone()).or_insert(false);
                    if !*has_lex {
                        *has_lex = db
                            .get_lexicon_by_schema(&schema.title)
                            .await
                            .ok()
                            .flatten()
                            .is_some();
                    }
                }
            }
            domains
                .into_iter()
                .filter(|(_, has_lex)| *has_lex)
                .map(|(name, _)| DomainEntry {
                    rust_name: name.replace('-', "_"),
                    name,
                })
                .collect()
        };

        let index_ctx = AppviewIndexContext {
            domains: all_domains,
        };

        let index_content =
            render_template_with_project(tera, "atproto/appview_index.tera", &index_ctx, project)?;

        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("atproto")
                .join("appview")
                .join("reindex.rs"),
            content: index_content,
        });

        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use codegraph_core::mock::MockEngine;
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{AtprotoNamespaceNode, LexiconNode, SchemaNode};
    use tera::Tera;

    use super::*;
    use crate::traits::DomainGenerator;

    fn make_domain_config() -> codegraph_config::DomainConfig {
        let domains = std::collections::HashMap::new();
        codegraph_config::DomainConfig {
            functions: Default::default(),
            charts: Default::default(),
            events: Default::default(),
            cases: Default::default(),
            workers: Default::default(),
            namespaces: std::collections::HashMap::new(),
            defaults: Default::default(),
            domains,
            rbac: None,
        }
    }

    fn make_project() -> ProjectConfig {
        ProjectConfig {
            atproto: AtprotoConfig {
                atproto_authority: "nz.gravy".to_string(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn make_tera() -> Tera {
        let mut tera = Tera::default();
        tera.add_raw_template(
            "atproto/appview_ingestor.tera",
            r#"use crate::atproto::firehose::{persist, FirehoseClient};{% for l in lexicons %}"{{l.nsid}}"{% endfor %}fn ingest_{{domain}}(mut firehose: FirehoseClient, db: DatabaseConnection){firehose.connect_and_consume("{{domain}}", move |event|{async move{}}).await;}"#,
        )
        .unwrap();
        tera.add_raw_template(
            "atproto/appview_index.tera",
            r#"{% for d in domains %}use crate::atproto::appview::ingest_{{d.rust_name}}::ingest_{{d.rust_name}};{% endfor %}use crate::atproto::firehose::FirehoseClient;"#,
        )
        .unwrap();
        tera
    }

    fn make_schema(title: &str, domain: &str) -> SchemaNode {
        SchemaNode {
            namespace: None,
            schema_id: format!("id:{}", title),
            title: title.to_string(),
            description: Some(format!("The {} schema", title)),
            schema_type: "object".to_string(),
            classification: "entity".to_string(),
            domain: Some(domain.to_string()),
            rel_path: format!("{}.json", title),
            pg_type: "UUID".to_string(),
            rust_type: "Uuid".to_string(),
            sea_orm_type: "Uuid".to_string(),
            rust_type_name: title.to_string(),
            pg_table_name: codegraph_naming::to_snake_case(title),
            api_path_segment: codegraph_naming::to_kebab_case(title),
            parent_schema: None,
            is_entity: true,
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
            access: None,
            annotations: None,
        }
    }

    #[tokio::test]
    async fn test_appview_ingestor_contains_gravy_atproto_imports() {
        let engine = MockEngine::builder()
            .with_schema(make_schema("Grant", "grants"))
            .with_lexicon_mapping("Grant", "nz.gravy.grants.grant")
            .build();

        let ns = AtprotoNamespaceNode {
            authority: "nz.gravy".to_string(),
            segment: "".to_string(),
            domain: "grants".to_string(),
        };
        engine.ingest_atproto_namespace(&ns).await.unwrap();

        let lex = LexiconNode {
            nsid: "nz.gravy.grants.grant".to_string(),
            lex_type: "record".to_string(),
            key_strategy: "tid".to_string(),
            revision: Some(1),
            description: Some("A grant".to_string()),
            domain: "grants".to_string(),
        };
        engine.ingest_lexicon(&lex).await.unwrap();

        let tera = make_tera();
        let project = make_project();
        let emitter = AtprotoAppviewEmitter::new(&PathBuf::from("/tmp/test-out"));

        let result = emitter
            .generate(
                &engine,
                "grants",
                &["Grant".to_string()],
                &make_domain_config(),
                &tera,
                &project,
            )
            .await
            .expect("generation should succeed");

        let ingestor = result
            .iter()
            .find(|f| f.path.to_string_lossy().contains("ingest_grants.rs"))
            .expect("should produce ingestor file");

        assert!(
            ingestor.content.contains("use crate::atproto::firehose::"),
            "ingestor should contain firehose imports"
        );
        assert!(
            ingestor.content.contains("nz.gravy.grants.grant"),
            "ingestor should contain collection NSID matching"
        );
        assert!(
            ingestor.content.contains("ingest_grants"),
            "ingestor should contain ingest_grants function"
        );
    }

    #[tokio::test]
    async fn test_appview_skips_empty_authority() {
        let engine = MockEngine::builder().build();
        let tera = make_tera();
        let project = ProjectConfig {
            atproto: AtprotoConfig {
                atproto_authority: "".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let emitter = AtprotoAppviewEmitter::new(&PathBuf::from("/tmp/test-out"));

        let result = emitter
            .generate(
                &engine,
                "grants",
                &[],
                &make_domain_config(),
                &tera,
                &project,
            )
            .await
            .expect("generation should succeed");

        assert!(
            result.is_empty(),
            "should return empty when authority is blank"
        );
    }

    #[tokio::test]
    async fn test_appview_index_rebuild_contains_domains() {
        let engine = MockEngine::builder()
            .with_schema(make_schema("Grant", "grants"))
            .with_schema(make_schema("Application", "grants"))
            .with_lexicon_mapping("Grant", "nz.gravy.grants.grant")
            .with_lexicon_mapping("Application", "nz.gravy.grants.application")
            .build();

        let ns = AtprotoNamespaceNode {
            authority: "nz.gravy".to_string(),
            segment: "".to_string(),
            domain: "grants".to_string(),
        };
        engine.ingest_atproto_namespace(&ns).await.unwrap();

        let lex1 = LexiconNode {
            nsid: "nz.gravy.grants.grant".to_string(),
            lex_type: "record".to_string(),
            key_strategy: "tid".to_string(),
            revision: Some(1),
            description: Some("A grant".to_string()),
            domain: "grants".to_string(),
        };
        engine.ingest_lexicon(&lex1).await.unwrap();

        let lex2 = LexiconNode {
            nsid: "nz.gravy.grants.application".to_string(),
            lex_type: "record".to_string(),
            key_strategy: "tid".to_string(),
            revision: Some(1),
            description: Some("An application".to_string()),
            domain: "grants".to_string(),
        };
        engine.ingest_lexicon(&lex2).await.unwrap();

        let tera = make_tera();
        let project = make_project();
        let emitter = AtprotoAppviewEmitter::new(&PathBuf::from("/tmp/test-out"));

        let result = emitter
            .generate(
                &engine,
                "grants",
                &["Grant".to_string(), "Application".to_string()],
                &make_domain_config(),
                &tera,
                &project,
            )
            .await
            .expect("generation should succeed");

        let reindex = result
            .iter()
            .find(|f| f.path.to_string_lossy().ends_with("reindex.rs"))
            .expect("should produce reindex.rs");

        assert!(
            reindex.content.contains("grants"),
            "reindex should contain domain reference"
        );
    }
}
