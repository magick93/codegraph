use crate::ProjectConfig;
use crate::resolved_entity::ResolvedEntity;
use crate::route_topology::RouteTopology;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::ParentCandidate;
use serde::Serialize;

use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

/// Parent entity metadata exposed to the store template.
#[derive(Debug, Clone, Serialize)]
pub struct UiParentInfo {
    pub domain: String,
    pub path_segment: String,
    pub module_name: String,
    pub entity_name: String,
    /// Named path parameter for the parent's ID (e.g. `"worker_id"`).
    pub param_name: String,
    /// When the parent is itself a child, this holds the grandparent info.
    pub grandparent: Option<Box<UiGrandparentInfo>>,
}

/// Grandparent entity metadata for depth-2 nested routes.
#[derive(Debug, Clone, Serialize)]
pub struct UiGrandparentInfo {
    pub domain: String,
    pub path_segment: String,
    pub entity_name: String,
    /// Named path parameter for the grandparent's ID (e.g. `"timecard_id"`).
    pub param_name: String,
}

#[derive(Debug, Serialize)]
pub struct UiStoreContext {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub path_segment: String,
    pub has_create: bool,
    pub has_read: bool,
    pub has_update: bool,
    pub has_delete: bool,
    pub has_list: bool,
    pub has_workflow: bool,
    /// Set when this entity is a child nested under a parent.
    pub parent: Option<UiParentInfo>,
}

impl UiParentInfo {
    /// The parent (and grandparent) the pages of an entity nest under.
    pub fn from_route(route: &RouteTopology, domain: &str) -> Option<Self> {
        let parent = route.parent()?;
        Some(Self {
            domain: domain.to_string(),
            path_segment: parent.path_segment.clone(),
            module_name: parent.module_name.clone(),
            entity_name: parent.entity_name.clone(),
            param_name: parent.param_name.clone(),
            grandparent: route.grandparent().map(|grandparent| {
                Box::new(UiGrandparentInfo {
                    domain: domain.to_string(),
                    path_segment: grandparent.path_segment.clone(),
                    entity_name: grandparent.entity_name.clone(),
                    param_name: grandparent.param_name.clone(),
                })
            }),
        })
    }
}

pub struct UiStoreGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<ParentCandidate>,
}

impl UiStoreGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
        }
    }

    pub fn with_parent_candidates(mut self, candidates: Vec<ParentCandidate>) -> Self {
        self.parent_candidates = candidates;
        self
    }
}

#[async_trait]
impl EntityGenerator for UiStoreGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::UiStore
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
        // Issue #574 S2: the browser store plane retires under the entity
        // remote-functions flag — the colocated `data.remote.ts` modules
        // own every fetch.
        if project.codegen.entity_remote_functions {
            return Ok(Vec::new());
        }
        let entity = ResolvedEntity::resolve(db, config, domain, schema_title).await?;
        let schema = &entity.schema;

        let entity_name = schema.rust_type_name().clone();
        let module_name = schema.pg_table_name().clone();
        let domain = domain.to_string();
        if module_name.is_empty() {
            return Ok(Vec::new());
        }

        let entity_cfg = entity.config;

        let path_segment = entity.path_segment.clone();

        let operations = entity.operations.clone();

        let workflow = entity_cfg.and_then(|ec| ec.workflow.as_ref());
        let has_workflow = workflow
            .map(|wf| wf.generate_action_endpoints)
            .unwrap_or(false);

        let route =
            RouteTopology::resolve(db, config, &domain, schema_title, &self.parent_candidates)
                .await?;
        let parent = UiParentInfo::from_route(&route, &domain);

        let ctx = UiStoreContext {
            entity_name,
            module_name: module_name.clone(),
            domain: domain.clone(),
            path_segment,
            has_create: operations.contains(&"create".to_string()),
            has_read: operations.contains(&"read".to_string()),
            has_update: operations.contains(&"update".to_string()),
            has_delete: operations.contains(&"delete".to_string()),
            has_list: operations.contains(&"list".to_string()),
            has_workflow,
            parent,
        };

        let content = render_template_with_project(tera, "ui/entity_store.tera", &ctx, project)?;
        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("ui")
                .join("src")
                .join("lib")
                .join("stores")
                .join(format!("{}_{}.ts", domain, module_name)),
            content,
        }])
    }
}
