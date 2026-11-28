use crate::ProjectConfig;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{ParentCandidate, PolicyKind, SoftDeleteVisibility};
use serde::Serialize;

use crate::api::api_model::resolve_entity_operations;
use crate::api::include_path::resolve_include_paths_for_topology;
use crate::ddd::design::{DddDesignSurface, DesignFinder};
use crate::error::Result;
use crate::filter_fields::{FilterFieldInfo, resolve_filter_fields};
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use crate::type_registry::TypeRegistryHandle;
use codegraph_config::DomainConfig;

use super::repository_emitter::RepositoryImplEmitter;

#[derive(Debug, Serialize)]
pub struct RepositoryContext {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub operations: Vec<String>,
    pub has_create: bool,
    pub has_read: bool,
    pub has_update: bool,
    pub has_delete: bool,
    pub has_list: bool,
    pub has_fts: bool,
    pub has_embeddings: bool,
    /// The trait declares `find_by_id` (issue #869 — the query handler's
    /// need plus the search hydration, [`crate::ddd::loaders::QueryLoaders`]).
    pub has_find_by_id: bool,
    /// The trait declares `find_by_id_scoped` (issue #869).
    pub has_find_by_id_scoped: bool,
    pub filter_fields: Vec<FilterFieldInfo>,
    /// FK column for parent-scoped lookups (child entities only).
    pub parent_ref: Option<String>,
    /// Self-referential FK column for tree/hierarchy queries (e.g. "parent_id").
    pub hierarchy_field: Option<String>,
    /// Whether tree_include is configured (changes find_tree return type).
    #[serde(default)]
    pub tree_include: bool,
    /// Whether this entity has soft-delete / audit tracking enabled.
    #[serde(default)]
    pub is_auditable: bool,
    /// The soft-delete visibility mode: "exclude_by_default", "include_by_default", or "explicit_only".
    #[serde(default)]
    pub soft_delete_visibility: String,
    /// Whether the list query accepts the ux sort param (issue #306).
    /// When false, the trait keeps its pre-#306 signature so flag-off
    /// output stays byte-identical. Must agree with the query handler and
    /// both repository impls (same resolver).
    #[serde(default)]
    pub ux_sort: bool,
    /// Declared `.ddd` design finders (issue #449). Empty when no design
    /// applies — the design-gated template block renders nothing, keeping
    /// flag-off output byte-identical.
    #[serde(default)]
    pub design_finders: Vec<DesignFinder>,
    /// Distinct projection-boundary names the finders return (issue #768) —
    /// the trait's `super::dto_response` import list gains them (the app
    /// response module re-exports the boundary types).
    pub projection_imports: Vec<String>,
    /// Append-only lineage methods (issue #284) — taken from the entity
    /// tree ([`crate::ddd::repository_emitter::EntityTree::lineage`]) so
    /// the trait declares exactly what both impls emit. `None` renders
    /// nothing (byte-identical for every non-append-only entity).
    pub lineage: Option<crate::ddd::repository_emitter::Lineage>,
}

pub struct RepositoryTraitGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<ParentCandidate>,
    /// This run's type registry (issue #746). Defaults to the ambient
    /// registry for direct construction; the pipeline injects the run's own
    /// handle via [`Self::with_type_registry`].
    type_registry: TypeRegistryHandle,
}

impl RepositoryTraitGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
            type_registry: TypeRegistryHandle::ambient(),
        }
    }

    /// Use `registry` for the emitted implementation's import resolution.
    pub fn with_type_registry(mut self, registry: TypeRegistryHandle) -> Self {
        self.type_registry = registry;
        self
    }

    pub fn with_parent_candidates(mut self, candidates: Vec<ParentCandidate>) -> Self {
        self.parent_candidates = candidates;
        self
    }
}

#[async_trait]
impl EntityGenerator for RepositoryTraitGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::Repository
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
        let schema = db
            .get_schema_in_domain(schema_title, domain)
            .await?
            .ok_or_else(|| crate::error::Error::SchemaNotFound(schema_title.into()))?;

        let entity_name = schema.rust_type_name.clone();
        let module_name = schema.pg_table_name.clone();
        let domain = domain.to_string();

        if module_name.is_empty() {
            return Ok(Vec::new());
        }

        let entity_cfg = config
            .domains
            .get(&domain)
            .and_then(|d| d.get_entity_config(schema_title));

        // DDD design surface (issue #449): when a `.ddd` design covers this
        // schema title, its repository built-ins become the TOP-priority
        // operations source, its search definition drives the FTS surface
        // and the filter fields, and its flags override the audit
        // fallback. Empty surface (no designs in the graph) → everything
        // below keeps the schema-derived values, byte-identical.
        let design_surface = DddDesignSurface::from_graph(db).await?;
        design_surface.warn_stereotype_mismatch(schema_title, schema.is_entity);
        let mut operations = resolve_entity_operations(db, config, &domain, &entity_name).await;
        if let Some(design_ops) = design_surface.operations_for(schema_title) {
            operations = design_ops;
        }
        let design_search = design_surface.search_for(schema_title);

        let search = entity_cfg.map(|ec| &ec.search);
        let has_fts = match design_search {
            Some(design) => !design.text.is_empty(),
            None => search
                .and_then(|s| s.fts_columns.as_ref())
                .map(|cols| !cols.is_empty())
                .unwrap_or(false),
        };
        let has_embeddings = search
            .map(|s| !s.embedding_columns.is_empty())
            .unwrap_or(false);

        let filter_fields = match design_search {
            Some(design) => {
                crate::ddd::design::design_filter_fields(db, schema_title, design).await?
            }
            None => {
                resolve_filter_fields(
                    db,
                    schema_title,
                    entity_cfg
                        .and_then(|ec| ec.filter_fields.as_ref())
                        .map(|v| v.as_slice()),
                )
                .await?
            }
        };

        // Resolve parent_ref for child entities (graph-detected or manual config)
        let parent_ref = crate::resolve_parent_fk_column_same_domain(
            schema_title,
            &self.parent_candidates,
            entity_cfg,
            &domain,
            config,
            db,
        )
        .await;

        let hierarchy_field = entity_cfg
            .and_then(|ec| ec.hierarchy_field.as_ref())
            .cloned();

        // Derive tree_include from the emitter's resolved state rather than the
        // raw config. The emitter's resolution loop silently drops entries that
        // fail its FK/parent-ref guard, so checking the raw config can leave the
        // trait's `find_tree` return type (serde_json::Value vs typed Response)
        // out of sync with the emitted impl. Resolving via the emitter keeps both
        // sides agreeing on the same boolean.
        let tree_include = RepositoryImplEmitter
            .resolve_tree_include(db, schema_title, &domain, config, parent_ref.as_deref())
            .await?;

        // Skip non-root entities unless they have explicit allow_include.
        let has_explicit_include = entity_cfg
            .and_then(|ec| ec.allow_include.as_ref())
            .map(|v| !v.is_empty())
            .unwrap_or(false);
        let is_root = entity_cfg
            .and_then(|ec| ec.role.as_deref())
            .map(|r| r == "root")
            .unwrap_or(true);
        let include_paths = if has_explicit_include || is_root {
            resolve_include_paths_for_topology(
                db,
                config,
                &domain,
                schema_title,
                entity_cfg.and_then(|ec| ec.allow_include.as_ref()),
                project.is_workers_topology(),
            )
            .await?
        } else {
            Vec::new()
        };

        // Query policies to determine audit and soft-delete behavior.
        let policies = db.get_policies_for_schema(schema_title).await?;
        let has_audit_policy = policies
            .iter()
            .any(|p| matches!(p.kind, PolicyKind::Audit(_)));
        // Append-only snapshot semantics (issue #284) — same inference as
        // db/ddl.rs and the repository emitter: no update/delete ops (or an
        // explicit flag) means no audit columns, so the repository trait must
        // not declare `include_deleted` (the impl side omits it). A design
        // override feeds its OWN mapped operation set into the inference.
        let append_only = entity_cfg.as_ref().is_some_and(|ec| ec.is_append_only()) || {
            let ops = if design_surface.design_for(schema_title).is_some() {
                operations.clone()
            } else {
                crate::api::api_model::resolve_entity_operations(db, config, &domain, schema_title)
                    .await
            };
            !ops.iter().any(|op| op == "update" || op == "delete")
        };
        // Issue #449: when a design exists for this title, `flags.auditable`
        // WINS over the policy/domains.toml fallback ordering.
        let is_auditable = (if let Some(design) = design_surface.design_for(schema_title) {
            design.flags.auditable
        } else if has_audit_policy {
            policies
                .iter()
                .find_map(|p| {
                    if let PolicyKind::Audit(ref a) = p.kind {
                        Some(a.track_deleted)
                    } else {
                        None
                    }
                })
                .unwrap_or(false)
        } else {
            config
                .domains
                .get(&domain)
                .and_then(|d| d.auditable)
                .unwrap_or(true)
        } && !append_only);
        let soft_delete_visibility = policies
            .iter()
            .find_map(|p| {
                if let PolicyKind::SoftDelete(ref sd) = p.kind {
                    Some(match sd.visibility {
                        SoftDeleteVisibility::ExcludeByDefault => "exclude_by_default".to_string(),
                        SoftDeleteVisibility::IncludeByDefault => "include_by_default".to_string(),
                        SoftDeleteVisibility::ExplicitOnly => "explicit_only".to_string(),
                    })
                } else {
                    None
                }
            })
            .unwrap_or_else(|| "exclude_by_default".to_string());

        // ux sort plane (issue #306): must agree with the query handler and
        // both repository impls — all resolve through the same helper.
        let ux_sort = operations.contains(&"list".to_string())
            && crate::ux::sort::resolve_ux_sort_plan(db, config, project, schema_title, &domain)
                .await
                .map(|plan| !plan.is_empty())
                .unwrap_or(false);

        // Declared `.ddd` finders lower into trait + impl methods. The trait
        // must carry EXACTLY the finders the impl emits: take them from the
        // entity tree, which validates each finder's columns and drops the
        // unmappable ones (warning included). Rendering the raw design
        // surface here made the trait declare finders the impl skipped —
        // E0046 "not all trait items implemented" (crewbase compile gate).
        let impl_tree = RepositoryImplEmitter
            .query_entity_tree(db, schema_title, &domain, config, parent_ref.as_deref())
            .await?;
        let lineage = impl_tree.lineage();
        let design_finders = impl_tree.design_finders;

        let loaders =
            crate::ddd::loaders::QueryLoaders::for_operations(&operations, parent_ref.is_some());
        let ctx = RepositoryContext {
            has_find_by_id: loaders.repository_find_by_id(has_fts, has_embeddings),
            has_find_by_id_scoped: loaders.find_by_id_scoped,
            has_create: operations.contains(&"create".to_string()),
            has_read: operations.contains(&"read".to_string()),
            has_update: operations.contains(&"update".to_string()),
            has_delete: operations.contains(&"delete".to_string()),
            has_list: operations.contains(&"list".to_string()),
            has_fts,
            has_embeddings,
            filter_fields,
            parent_ref: parent_ref.clone(),
            hierarchy_field,
            tree_include,
            is_auditable,
            soft_delete_visibility,
            entity_name,
            module_name: module_name.clone(),
            domain: domain.clone(),
            operations,
            ux_sort,
            projection_imports: design_finders
                .iter()
                .filter_map(|finder| finder.projection.as_ref().map(|p| p.name.clone()))
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            design_finders,
            lineage,
        };

        // Issue #268 (namespace_layout): namespaced repositories emit
        // under `src/domain/{ns_dir}/{module}/`. Flat otherwise.
        let domain_dir_segment = crate::namespace_dir_prefix(schema.namespace.as_deref(), project)
            .unwrap_or_else(|| domain.clone());

        let base_dir = self
            .output_dir
            .join("src")
            .join("domain")
            .join(domain_dir_segment)
            .join(&module_name);

        let mut files = Vec::new();

        // Repository trait (Tera template) — provider-agnostic: both the
        // SeaORM and cornucopia impls target the same generic trait.
        let trait_content =
            render_template_with_project(tera, "ddd/repository.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: base_dir.join("repository.rs"),
            content: trait_content,
        });

        // The SeaORM repository implementation (Rust emitter) is only
        // emitted for the SeaORM provider; cornucopia builds get
        // `cornucopia_repository_impl.rs` from the cornucopia_repo generator
        // instead.
        if !project.is_cornucopia() {
            let emitter = RepositoryImplEmitter;
            let impl_content = emitter
                .emit_with_registry(
                    db,
                    schema_title,
                    &domain,
                    config,
                    parent_ref.as_deref(),
                    &include_paths,
                    project,
                    &self.type_registry,
                )
                .await?;
            files.push(GeneratedFile {
                path: base_dir.join("repository_impl.rs"),
                content: impl_content,
            });
        }

        Ok(files)
    }
}
