use crate::ProjectConfig;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::ParentCandidate;
use serde::Serialize;

use crate::api::api_model::resolve_entity_operations;
use crate::api::include_path::resolve_include_paths_for_entity;
use crate::ddd::design::{DddDesignSurface, DesignFinder};
use crate::error::Result;
use crate::filter_fields::FilterFieldInfo;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use crate::type_registry::TypeRegistryHandle;
use codegraph_config::DomainConfig;

use super::repository_emitter::RepositoryImplEmitter;

/// One contained-collection insert the trait declares (issue #1109).
#[derive(Debug, Clone, Serialize)]
pub struct ContainedAddCtx {
    pub method: String,
    pub field: String,
    pub request_type: String,
}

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
    /// `find_by_id` runs as one generated statement function call (issue
    /// #1091, [`crate::db::statement_fns::serves_get`]).
    pub one_statement_get: bool,
    /// `list` runs as one generated statement function call (issue #1091,
    /// [`crate::db::statement_fns::serves_list`]).
    pub one_statement_list: bool,
    /// `find_by_id_scoped` runs as one generated statement function call
    /// (issue #1091, [`crate::db::statement_fns::serves_get_scoped`]).
    pub one_statement_get_scoped: bool,
    /// `search` runs as one generated statement function call (issue #1091,
    /// [`crate::db::statement_fns::serves_search`]).
    pub one_statement_search: bool,
    /// `update` also runs as one generated statement function call (issue
    /// #1091 Phase 2, [`crate::db::statement_fns::serves_update`]).
    pub one_statement_update: bool,
    /// `create` / `delete` also run as one generated statement function call
    /// (issue #1091 Phase 2, [`crate::db::statement_fns::serves_create`],
    /// [`crate::db::statement_fns::serves_delete`]).
    #[serde(default)]
    pub one_statement_create: bool,
    #[serde(default)]
    pub one_statement_delete: bool,
    /// The entity is versioned (issue #1091): the trait declares
    /// `bump_version`, and `update_aggregate` takes the expected version.
    pub optimistic_lock: bool,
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
    /// Restore/purge (issue #1049 slice B) — the entity tree's own set.
    pub lifecycle_ops: crate::lifecycle_ops::LifecycleOps,
    /// The contained-collection inserts (issue #1109) — the entity tree's
    /// own set, so the trait declares what both impls emit.
    pub contained_adds: Vec<ContainedAddCtx>,
    /// A Status marker: `restore` takes the target state.
    pub restore_state: bool,
    /// The gather methods of the entity's decision ops (issue #1091 Phase
    /// 3): the route plane's own plans, so the trait declares exactly what
    /// the cornucopia adapter emits and the handlers call.
    pub gathers: Vec<TraitGather>,
}

/// One `gather_{op}` declaration and its result struct.
#[derive(Debug, Serialize)]
pub struct TraitGather {
    pub op_snake: String,
    pub method: String,
    pub struct_name: String,
    pub reads: Vec<TraitGatherRead>,
}

/// One read model a gather returns.
#[derive(Debug, Serialize)]
pub struct TraitGatherRead {
    pub method: String,
    pub dto: String,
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

        let entity_name = schema.rust_type_name().clone();
        let module_name = schema.pg_table_name().clone();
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

        let search = entity_cfg.map(|ec| &ec.search);
        let has_fts =
            crate::filter_fields::entity_has_fts(&design_surface, schema_title, entity_cfg);
        let has_embeddings = search
            .map(|s| !s.embedding_columns.is_empty())
            .unwrap_or(false);

        // Issue #1085: the ONE filter resolution every plane reads.
        let filter_fields = crate::filter_fields::entity_filter_fields_with(
            db,
            &design_surface,
            schema_title,
            entity_cfg,
        )
        .await?;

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

        // The handler's include gate (one function, shared with the hurl
        // contract): the impl carries exactly the fetch methods the handler
        // calls — an entity without a config entry hydrates nothing.
        let include_paths = resolve_include_paths_for_entity(
            db,
            config,
            &domain,
            schema_title,
            entity_cfg,
            project.is_workers_topology(),
        )
        .await?;

        // Issue #786: the ONE lifecycle decision. A design override feeds its
        // OWN mapped operation set into the append-only inference, exactly as
        // the repository emitter does.
        let lifecycle_ops = if design_surface.design_for(schema_title).is_some() {
            operations.clone()
        } else {
            crate::api::api_model::resolve_entity_operations(db, config, &domain, schema_title)
                .await
        };
        let is_auditable = crate::lifecycle::EntityLifecycle::decide_with(
            entity_cfg.as_ref().is_some_and(|ec| ec.is_append_only()),
            &lifecycle_ops,
            design_surface
                .design_for(schema_title)
                .map(|design| design.flags.auditable),
            config.domains.get(&domain).and_then(|d| d.auditable),
            design_surface
                .design_for(schema_title)
                .and_then(|design| design.lifecycle.as_ref()),
        )
        .auditable;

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
        let one_statement_update = crate::db::statement_fns::serves_update(project, &impl_tree);
        let one_statement_create = crate::db::statement_fns::serves_create(project, &impl_tree);
        let one_statement_delete = crate::db::statement_fns::serves_delete(project, &impl_tree);
        let lifecycle_ops = impl_tree.lifecycle_ops.clone();
        let contained_adds: Vec<ContainedAddCtx> = impl_tree
            .contained_adds
            .iter()
            .map(|add| ContainedAddCtx {
                method: add.method.clone(),
                field: add.field.clone(),
                request_type: add.request_type(
                    &project.identity.domain_types_crate,
                    &impl_tree.schema_name,
                    &impl_tree.module_name,
                ),
            })
            .collect();
        let restore_state = impl_tree
            .soft_delete()
            .is_some_and(|marker| marker.restore_takes_state());
        let design_finders = impl_tree.design_finders;
        // The route plane only plans a gather where the GET is served.
        let gathers: Vec<TraitGather> = crate::db::statement_fns_gather::gather_plans(
            db,
            config,
            project,
            &domain,
            schema_title,
        )
        .await
        .into_iter()
        .map(|plan| TraitGather {
            method: plan.method(),
            struct_name: plan.struct_name(&entity_name),
            reads: plan
                .reads
                .iter()
                .map(|r| TraitGatherRead {
                    method: r.method.clone(),
                    dto: r.dto.clone(),
                })
                .collect(),
            op_snake: plan.op_snake,
        })
        .collect();

        let loaders =
            crate::ddd::loaders::QueryLoaders::for_operations(&operations, parent_ref.is_some());
        let ctx = RepositoryContext {
            has_find_by_id: loaders.repository_find_by_id(has_fts, has_embeddings),
            has_find_by_id_scoped: loaders.find_by_id_scoped,
            one_statement_get: crate::db::statement_fns::serves_get(project, loaders),
            one_statement_get_scoped: crate::db::statement_fns::serves_get_scoped(project, loaders),
            one_statement_search: crate::db::statement_fns::serves_search(project, has_fts),
            one_statement_update,
            one_statement_create,
            one_statement_delete,
            optimistic_lock: impl_tree.optimistic_lock,
            one_statement_list: crate::db::statement_fns::serves_list(
                project,
                operations.contains(&"list".to_string()),
            ),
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
            lifecycle_ops,
            contained_adds,
            restore_state,
            gathers,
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
        // Every import of the trait file is a type or attribute macro, named
        // where it is used: an op-less trait imports none of them.
        let trait_content = crate::rust_usage::prune_unused_imports(
            &render_template_with_project(tera, "ddd/repository.tera", &ctx, project)?,
            |_| true,
        );
        files.push(GeneratedFile {
            path: base_dir.join("repository.rs"),
            content: trait_content,
        });

        // The SeaORM repository implementation (Rust emitter) is only
        // emitted for the SeaORM provider; cornucopia builds get
        // `cornucopia_repository_impl.rs` from the cornucopia_repo generator
        // instead.
        if !project.is_cornucopia() {
            // Statement functions (issue #1091 slice 4): the SeaORM monolith
            // calls the same generated functions as the cornucopia worker,
            // built from the same rendered queries, so this generator writes
            // their migration (cornucopia builds get it from the cornucopia
            // query generator).
            let functions = crate::db::statement_fns::statement_functions_for(
                db,
                schema_title,
                &domain,
                config,
                project,
                &self.parent_candidates,
            )
            .await?
            .map(|(_, fns)| fns);
            if let Some(fns) = &functions {
                files.push(GeneratedFile {
                    path: self.output_dir.join(&fns.migration_path),
                    content: fns.migration_sql.clone(),
                });
            }
            let emitter = RepositoryImplEmitter;
            let impl_content = emitter
                .emit_with_functions(
                    db,
                    schema_title,
                    &domain,
                    config,
                    parent_ref.as_deref(),
                    &include_paths,
                    project,
                    &self.type_registry,
                    functions.as_ref().map(|fns| &fns.names),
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
