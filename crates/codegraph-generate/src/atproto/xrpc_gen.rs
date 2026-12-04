use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::ProjectConfig;
use crate::domain_model::build_entity_model;
use crate::error::Result;
#[cfg(test)]
use crate::project_config::AtprotoConfig;
use crate::render_template_with_project;
use crate::traits::{
    DomainGenerator, DomainGeneratorKind, EntityGenerator, EntityGeneratorKind, GeneratedFile,
};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
struct XrpcQueryContext {
    lexicon: LexiconMeta,
    module_name: String,
    entity_name: String,
    fields: Vec<XrpcField>,
    imports: Vec<String>,
}

#[derive(Debug, Serialize)]
struct XrpcProcedureContext {
    lexicon: LexiconMeta,
    module_name: String,
    entity_name: String,
    imports: Vec<String>,
    /// Whether the entity's schema declares `x-selfLabels` — the generated
    /// create handler then runs the selfLabels bridge (consent flags →
    /// com.atproto.label.defs#selfLabels) before forwarding to the PDS.
    has_self_labels: bool,
}

#[derive(Debug, Serialize)]
struct XrpcRouterContext {
    domain: String,
    endpoints: Vec<RouterEndpoint>,
    procedures: Vec<RouterEndpoint>,
}

#[derive(Debug, Serialize)]
struct RouterEndpoint {
    nsid: String,
    module_name: String,
}

#[derive(Debug, Serialize)]
struct LexiconMeta {
    nsid: String,
    description: String,
}

#[derive(Debug, Serialize)]
struct XrpcField {
    name: String,
    rust_type: String,
    column: String,
    is_optional: bool,
    is_composite: bool,
    is_child_table: bool,
}

fn is_simple_scalar(rust_type: &str) -> bool {
    matches!(
        rust_type,
        "bool"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "f32"
            | "f64"
            | "isize"
            | "usize"
            | "String"
            | "Uuid"
            | "Decimal"
            | "NaiveDate"
            | "NaiveDateTime"
            | "DateTime"
            | "serde_json::Value"
    )
}

pub struct AtprotoXrpcEmitter {
    output_dir: PathBuf,
}

impl AtprotoXrpcEmitter {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl EntityGenerator for AtprotoXrpcEmitter {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::AtprotoXrpc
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
        if project.atproto.atproto_authority.is_empty() {
            return Ok(Vec::new());
        }

        let lexicon = match db.get_lexicon_by_schema(schema_title).await? {
            Some(l) => l,
            None => return Ok(Vec::new()),
        };

        let model = build_entity_model(
            db,
            schema_title,
            domain,
            config,
            &project.atproto.atproto_authority,
        )
        .await?;

        let fields: Vec<XrpcField> = model
            .fields
            .iter()
            .map(|f| XrpcField {
                name: f.name.clone(),
                rust_type: f.rust_type.to_rust_string(),
                column: f.rust_field.clone(),
                is_optional: f.is_model_optional,
                is_composite: !f.is_model_optional
                    && !f.is_child_table
                    && !is_simple_scalar(f.rust_type.inner_type()),
                is_child_table: f.is_child_table,
            })
            .collect();

        let imports = vec![format!("crate::entity::{}", model.entity_module)];

        let query_ctx = XrpcQueryContext {
            lexicon: LexiconMeta {
                nsid: lexicon.nsid.clone(),
                description: lexicon.description.clone().unwrap_or_default(),
            },
            module_name: model.entity_module.clone(),
            entity_name: model.name.clone(),
            fields,
            imports: imports.clone(),
        };

        let query_content =
            render_template_with_project(tera, "atproto/xrpc_query.tera", &query_ctx, project)?;

        let mut files = vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("atproto")
                .join("xrpc")
                .join(format!("get_{}.rs", model.entity_module)),
            content: query_content,
        }];

        let proc_ctx = XrpcProcedureContext {
            lexicon: LexiconMeta {
                nsid: lexicon.nsid.clone(),
                description: lexicon.description.clone().unwrap_or_default(),
            },
            module_name: model.entity_module.clone(),
            entity_name: model.name.clone(),
            imports,
            has_self_labels: db
                .get_schema_in_domain(schema_title, domain)
                .await?
                .map(|s| s.custom_annotations.contains_key("selfLabels"))
                .unwrap_or(false),
        };

        let proc_content =
            render_template_with_project(tera, "atproto/xrpc_procedure.tera", &proc_ctx, project)?;

        files.push(GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("atproto")
                .join("xrpc")
                .join(format!("create_{}.rs", model.entity_module)),
            content: proc_content,
        });

        Ok(files)
    }
}

#[async_trait]
impl DomainGenerator for AtprotoXrpcEmitter {
    fn kind(&self) -> DomainGeneratorKind {
        DomainGeneratorKind::AtprotoXrpcRouter
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        domain: &str,
        entity_titles: &[String],
        // Issue #702: no longer read — the domain key (`domain`) is the
        // Postgres schema source of truth. The parameter is the trait's.
        _config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        if project.atproto.atproto_authority.is_empty() {
            return Ok(Vec::new());
        }

        // Issue #702: the domain key is the single Postgres schema source
        // of truth — the `{schema}_{table}` module prefix must match the
        // entity module the entity plane emits (which keys off the domain
        // key).
        let pg_schema = domain.to_string();

        let mut endpoints = Vec::new();
        let mut procedures = Vec::new();

        for title in entity_titles {
            let lexicon = match db.get_lexicon_by_schema(title).await {
                Ok(Some(l)) => l,
                _ => continue,
            };

            let schema = match db.get_schema_in_domain(title, domain).await {
                Ok(Some(s)) => s,
                _ => continue,
            };

            let entity_module = format!("{}_{}", pg_schema, schema.pg_table_name);

            if lexicon.lex_type == "record" || lexicon.lex_type == "query" {
                endpoints.push(RouterEndpoint {
                    nsid: lexicon.nsid.clone(),
                    module_name: entity_module.clone(),
                });
            }

            if lexicon.lex_type == "procedure" {
                procedures.push(RouterEndpoint {
                    nsid: lexicon.nsid.clone(),
                    module_name: entity_module.clone(),
                });
            }
        }

        if endpoints.is_empty() && procedures.is_empty() {
            return Ok(Vec::new());
        }

        let router_ctx = XrpcRouterContext {
            domain: domain.to_string(),
            endpoints,
            procedures,
        };

        let router_content =
            render_template_with_project(tera, "atproto/xrpc_router.tera", &router_ctx, project)?;

        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("atproto")
                .join("xrpc")
                .join(format!("{}_router.rs", domain)),
            content: router_content,
        }])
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
    use crate::traits::{DomainGenerator, EntityGenerator};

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
            "atproto/xrpc_query.tera",
            r#"use axum::extract::Query;fn get_{{module_name}}(){}"#,
        )
        .unwrap();
        tera.add_raw_template(
            "atproto/xrpc_procedure.tera",
            r#"use gravy_atproto::AtprotoError;fn create_{{module_name}}(){}"#,
        )
        .unwrap();
        tera.add_raw_template(
            "atproto/xrpc_router.tera",
            r#"Router::new(){% for e in endpoints %}.route("/xrpc/{{e.nsid}}", get(...)){% endfor %}"#,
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
    async fn test_xrpc_query_contains_axum_extract() {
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
        let emitter = AtprotoXrpcEmitter::new(&PathBuf::from("/tmp/test-out"));

        let result = EntityGenerator::generate(
            &emitter,
            &engine,
            "Grant",
            "grants",
            &make_domain_config(),
            &tera,
            &project,
        )
        .await
        .expect("generation should succeed");

        assert!(!result.is_empty(), "should produce files");

        let query_file = result
            .iter()
            .find(|f| f.path.to_string_lossy().contains("get_"))
            .expect("should produce get_ handler");

        assert!(
            query_file.content.contains("axum::extract::Query"),
            "query handler should contain axum extract Query"
        );
    }

    #[tokio::test]
    async fn test_xrpc_router_contains_xrpc_path() {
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
        let emitter = AtprotoXrpcEmitter::new(&PathBuf::from("/tmp/test-out"));

        let result = DomainGenerator::generate(
            &emitter,
            &engine,
            "grants",
            &["Grant".to_string()],
            &make_domain_config(),
            &tera,
            &project,
        )
        .await
        .expect("domain generation should succeed");

        assert_eq!(result.len(), 1);
        let router_file = &result[0];

        assert!(
            router_file.content.contains("/xrpc/nz.gravy"),
            "router should contain /xrpc/nz.gravy path"
        );
    }

    #[tokio::test]
    async fn test_xrpc_procedure_uses_atproto_error() {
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
        let emitter = AtprotoXrpcEmitter::new(&PathBuf::from("/tmp/test-out"));

        let result = EntityGenerator::generate(
            &emitter,
            &engine,
            "Grant",
            "grants",
            &make_domain_config(),
            &tera,
            &project,
        )
        .await
        .expect("generation should succeed");

        let proc_file = result
            .iter()
            .find(|f| f.path.to_string_lossy().contains("create_"))
            .expect("should produce create_ handler");

        assert!(
            proc_file.content.contains("gravy_atproto::AtprotoError"),
            "procedure handler should use AtprotoError"
        );
    }
}
