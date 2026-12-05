use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;

use crate::ProjectConfig;
use crate::code_writer::{CodeWriter, wln};
use crate::error::Result;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

use super::cornucopia_repo_include::{
    IncludeAdapterPlan, IncludeLeafPlan, emit_include_adapter, emit_include_imports,
    resolve_cornucopia_include_targets,
};
use super::repository_emitter::{
    ChildColumn, ChildTableInfo, EntityTree, RepositoryImplEmitter, emit_child_field_population,
    emit_entity_to_dto_field, finder_columns, finder_param_binds_as_text,
};

/// Generates the Cornucopia repository adapter implementing the entity's
/// `{Entity}Repository<C>` trait for any `C: cornucopia_queries::client::GenericClient`.
///
/// The trait itself is backend-generic; the SeaORM implementation lives in
/// `repository_impl.rs` and this Cornucopia adapter lives in
/// `cornucopia_repository_impl.rs`. The app wiring picks one per build.
pub struct CornucopiaRepoGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<codegraph_core::types::ParentCandidate>,
}

impl CornucopiaRepoGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
        }
    }

    pub fn with_parent_candidates(
        mut self,
        candidates: Vec<codegraph_core::types::ParentCandidate>,
    ) -> Self {
        self.parent_candidates = candidates;
        self
    }
}

#[async_trait]
impl EntityGenerator for CornucopiaRepoGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::CornucopiaRepo
    }

    fn supported_targets(&self) -> Option<Vec<crate::db::dialect::DatabaseTarget>> {
        None
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        _tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        // Cornucopia adapter only makes sense when the provider is cornucopia.
        if !project.is_cornucopia() {
            return Ok(Vec::new());
        }

        // Resolve the parent FK the same way the SeaORM emitter does.
        let parent_ref = crate::resolve_parent_fk_column_same_domain(
            schema_title,
            &self.parent_candidates,
            config
                .domains
                .get(domain)
                .and_then(|d| d.get_entity_config(schema_title)),
            domain,
            config,
            db,
        )
        .await;

        let tree = RepositoryImplEmitter
            .query_entity_tree(db, schema_title, domain, config, parent_ref.as_deref())
            .await?;

        if tree.table_name.is_empty() {
            return Ok(Vec::new());
        }

        // ux sort plane (issue #306): must agree with the trait (rendered
        // by the repository generator) — same resolver, same flag.
        let ux_sort =
            crate::ux::sort::resolve_ux_sort_plan(db, config, project, schema_title, domain)
                .await
                .map(|plan| !plan.is_empty())
                .unwrap_or(false);

        // `?include=` hydration (issue #781 P1, default ON): resolve the
        // SAME path set the handler plans against, keep the shapes the plane
        // implements, and build each target's tree so the response mapping
        // reuses `emit_response_expr`.
        let include_plans_data =
            resolve_cornucopia_include_targets(db, config, project, domain, schema_title).await;
        let include_plans: Vec<IncludeAdapterPlan<'_>> = include_plans_data
            .iter()
            .filter_map(|entry| {
                let path = &entry.path;
                let target = &entry.target;
                let seg = path.segments.first()?;
                // The SAME classifier the handler and the SQL plane read: a
                // shape this plane does not implement gets no adapter method
                // (its request answers a guarded 501).
                let shape =
                    crate::api::include_plan::CornucopiaIncludeShape::classify(path).ok()?;
                let alias_snake = path.alias.replace('.', "_");
                let (leaf, combined_type, intermediate_query_fn, intermediate_batch_query_fn) =
                    if shape == crate::api::include_plan::CornucopiaIncludeShape::Dot {
                        let leaf_seg = path.segments.get(1)?;
                        let leaf_tree = entry.leaf.as_ref()?;
                        (
                            Some(IncludeLeafPlan {
                                tree: leaf_tree,
                                domain: &leaf_seg.domain,
                                module_name: &leaf_seg.module_name,
                            }),
                            Some(format!("{}CombinedResponse", seg.entity_name)),
                            Some(format!(
                                "include_{}_for_{}",
                                seg.module_name, tree.table_name
                            )),
                            Some(format!(
                                "include_{}_batch_for_{}",
                                seg.module_name, tree.table_name
                            )),
                        )
                    } else {
                        (None, None, None, None)
                    };
                Some(IncludeAdapterPlan {
                    query_fn: format!("include_{alias_snake}_for_{}", tree.table_name),
                    batch_query_fn: format!("include_{alias_snake}_batch_for_{}", tree.table_name),
                    fetch_method: &path.fetch_method,
                    batch_fetch_method: &path.batch_fetch_method,
                    response_type: &path.response_rust_type,
                    target_domain: &seg.domain,
                    target_module: &seg.module_name,
                    target,
                    shape,
                    reverse_fk_is_required: seg.reverse_fk_is_required,
                    leaf,
                    combined_type,
                    intermediate_query_fn,
                    intermediate_batch_query_fn,
                })
            })
            .collect();

        let code = emit_adapter(&tree, domain, project, ux_sort, &include_plans);

        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("domain")
                .join(domain)
                .join(&tree.module_name)
                .join("cornucopia_repository_impl.rs"),
            content: code,
        }])
    }
}

/// Cornucopia module alias for this entity's generated queries.
/// The SQL file is `queries/{domain}/{table}.sql`, so the module path inside
/// the generated crate is `cornucopia_queries::queries::{domain}::{table}`.
fn query_module(tree: &EntityTree) -> String {
    tree.table_name.clone()
}

/// The as-json `find_tree` arm's serialization-error mapping (issue #813).
///
/// `db_err` takes the DATABASE error type (`tokio_postgres::Error`), so it
/// cannot map `serde_json::to_value`'s `serde_json::Error` — PR #811's
/// blanket replacement attached it there anyway, a type error no in-repo
/// cornucopia fixture reaches. This closure is that arm's own mapping: the
/// same box as the rest of the plane (`Send + Sync`, or the tree read's
/// future is `!Send`) holding the typed error (the #810 intent).
pub(super) const SERIALIZATION_ERROR_MAP: &str =
    "|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) }";

/// Emit the complete adapter file for one entity.
fn emit_adapter(
    tree: &EntityTree,
    domain: &str,
    project: &ProjectConfig,
    ux_sort: bool,
    includes: &[IncludeAdapterPlan<'_>],
) -> String {
    let entity_name = &tree.entity_name;
    let mut code = CodeWriter::new();

    wln!(
        code,
        "//! Cornucopia repository adapter for {entity_name}.\n\
         //! Generated by {} — DO NOT EDIT.",
        project.identity.generator_name
    );
    wln!(code);
    wln!(code, "use async_trait::async_trait;");
    wln!(code, "use uuid::Uuid;");
    wln!(code);
    wln!(code, "use cornucopia_queries::client::GenericClient;");
    wln!(
        code,
        "use cornucopia_queries::queries::{domain}::{qmod};",
        domain = domain,
        qmod = query_module(tree),
    );
    wln!(code, "use super::repository::{entity_name}Repository;");
    wln!(code, "use super::dto_response::{entity_name}Response;");
    // Projection boundary types (issue #768): re-exported by the response
    // module, spelled beside `{Entity}Response`.
    {
        let mut projection_names: Vec<&str> = tree
            .design_finders
            .iter()
            .filter_map(|finder| finder.projection.as_ref().map(|p| p.name.as_str()))
            .collect();
        projection_names.sort_unstable();
        projection_names.dedup();
        for name in projection_names {
            wln!(code, "use super::dto_response::{name};");
        }
    }
    let mut imported = std::collections::HashSet::new();
    for child in crate::ddd::repository_emitter::flatten_child_tables(&tree.child_tables) {
        if imported.insert(child.struct_name.clone()) {
            wln!(
                code,
                "use super::dto_response::{}Response;",
                child.struct_name
            );
        }
    }
    if tree.has_create {
        wln!(code, "use super::dto_create::Create{entity_name}Request;");
    }
    if tree.has_update {
        wln!(code, "use super::dto_update::Update{entity_name}Request;");
    }
    emit_include_imports(tree, domain, includes, &mut code);
    wln!(code);
    // Issue #810: preserve the typed database error. `tokio-postgres`'s
    // Display renders a server error as the bare string "db error" — the
    // SQLSTATE/message/detail/hint live on the error's source, so the
    // domain classifier (which logs the Debug form) must receive the real
    // error, never a stringified copy.
    wln!(
        code,
        "/// Preserve a database error's source detail (issue #810).\n\
         fn db_err(e: tokio_postgres::Error) -> Box<dyn std::error::Error + Send + Sync> {{\n\
         \x20   Box::new(e)\n\
         }}\n"
    );
    wln!(
        code,
        "/// Cornucopia (SQL-first) repository for {entity_name}.\n\
         #[derive(Clone)]\n\
         pub struct {entity_name}RepositoryImpl;"
    );
    wln!(code);
    wln!(code, "#[async_trait]");
    wln!(
        code,
        "impl<C> {entity_name}Repository<C> for {entity_name}RepositoryImpl"
    );
    wln!(code, "where");
    wln!(code, "    C: GenericClient + Sync,");
    wln!(code, "{{");

    // ── create ──────────────────────────────────────────────────────────
    if tree.has_create {
        emit_adapter_create(tree, &mut code);
    }

    // ── find_by_id ──────────────────────────────────────────────────────
    let loaders = tree.query_loaders();
    let needs_find_by_id = loaders.repository_find_by_id(tree.has_fts, tree.has_embeddings);
    if needs_find_by_id {
        emit_adapter_find_by_id(tree, &mut code);
    }

    // ── find_by_id_scoped ───────────────────────────────────────────────
    // Gated like the trait method (issue #869, `ddd::loaders`) — never an
    // impl method the trait lacks (E0407).
    if loaders.find_by_id_scoped {
        emit_adapter_find_by_id_scoped(tree, &mut code);
    }

    // ── update ──────────────────────────────────────────────────────────
    if tree.has_update {
        emit_adapter_update(tree, &mut code);
    }

    // ── delete ──────────────────────────────────────────────────────────
    if tree.has_delete {
        emit_adapter_delete(tree, &mut code);
    }

    // ── list (only when the trait declares it — matches the SeaORM
    // implementation) ─────────────────────────────────────────────────────
    if tree.has_list {
        emit_adapter_list(tree, &mut code, ux_sort);
    }

    // ── search (FTS) ────────────────────────────────────────────────────
    if tree.has_fts {
        emit_adapter_search(tree, &mut code);
    }

    // ── semantic search ─────────────────────────────────────────────────
    if tree.has_embeddings {
        emit_adapter_semantic_search(tree, &mut code);
    }

    // ── tree ────────────────────────────────────────────────────────────
    if tree.hierarchy_field.is_some() {
        emit_adapter_tree(tree, &mut code);
    }

    // ── declared .ddd design finders (issue #449) ───────────────────────
    emit_adapter_design_finders(tree, &mut code);

    // ── append-only lineage (issue #284) ────────────────────────────────
    super::cornucopia_repo_lineage::emit_adapter_lineage(tree, &mut code);

    wln!(code, "}}");

    // ── `?include=` hydration helpers (issue #781 P1) ───────────────────
    //
    // Inherent (not trait) methods, mirroring the SeaORM emitter's
    // `fetch_*_for_*` surface: the provider-generic trait stays CRUD-only, and
    // the handler hydrates through the query handler that owns the session.
    if !includes.is_empty() {
        emit_include_adapter(tree, includes, &mut code);
    }

    code.into_string()
}

pub(crate) fn qmod(tree: &EntityTree) -> String {
    tree.table_name.clone()
}

/// Emit create: insert parent row, then insert child rows.
fn emit_adapter_create(tree: &EntityTree, code: &mut CodeWriter) {
    emit_adapter_create_like(tree, false, code);
}

/// The create body, or — `successor` (issue #284) — `create_successor`:
/// the same inserts with the lineage pointer bound last
/// (`create_successor_{entity}`'s trailing `:predecessor_id`).
pub(crate) fn emit_adapter_create_like(tree: &EntityTree, successor: bool, code: &mut CodeWriter) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    if successor {
        wln!(
            code,
            "    /// Insert a successor snapshot of `predecessor_id` (append-only lineage)."
        );
    }
    wln!(
        code,
        "    async fn {}(\n\
         \x20       &self,\n\
         \x20       tx: &C,",
        if successor {
            "create_successor"
        } else {
            "create"
        }
    );
    if successor {
        wln!(code, "        predecessor_id: Uuid,");
    }
    wln!(code, "        cmd: Create{entity_name}Request,");
    if tree.parent_ref.is_some() {
        wln!(code, "        parent_id: Uuid,");
    }
    wln!(
        code,
        "    ) -> Result<Uuid, Box<dyn std::error::Error + Send + Sync>> {{"
    );

    // Bind args: data columns in tree order; child entities append the parent
    // FK bind at the end (the SQL's trailing :parent_id param).
    let mut args: Vec<String> = Vec::new();
    for col in &tree.direct_columns {
        if col.is_workflow_managed || col.is_composite_range || col.is_media {
            continue;
        }
        args.push(create_bind_expr(col));
    }
    if tree.parent_ref.is_some() {
        args.push("&parent_id".to_string());
    }
    if successor {
        // The SQL names its queries off the snake_cased entity name.
        args.push("&predecessor_id".to_string());
        wln!(
            code,
            "        let id = {qmod}::create_successor_{snake}().bind(tx, {args}).one().await.map_err(db_err)?;",
            snake = codegraph_naming::to_snake_case(entity_name),
            args = args.join(", "),
        );
    } else if args.is_empty() {
        wln!(
            code,
            "        let id = {qmod}::create_{snake}().bind(tx).one().await.map_err(db_err)?;",
            snake = tree.table_name
        );
    } else {
        wln!(
            code,
            "        let id = {qmod}::create_{snake}().bind(tx, {args}).one().await.map_err(db_err)?;",
            snake = tree.table_name,
            args = args.join(", "),
        );
    }

    // Child table inserts.
    for child in &tree.child_tables {
        // Issue #707: a media reference is upload-handler-owned — the request
        // DTO omits it, so there is nothing to bind.
        if child.is_media {
            continue;
        }
        if child.columns.is_empty() && child.child_tables.is_empty() {
            continue;
        }
        let field = &child.field_name;
        if child.is_array {
            wln!(code, "        for item in &cmd.{field} {{");
            emit_child_insert_one(code, tree, child, "item", "id", "child_id", 3);
            wln!(code, "        }}");
        } else {
            wln!(code, "        if let Some(item) = &cmd.{field} {{");
            emit_child_insert_one(code, tree, child, "item", "id", "child_id", 3);
            wln!(code, "        }}");
        }
    }

    // Junction links (array-of-entity-ref `refers`, issue #539): the DTO
    // carries the ids, so create writes one junction row per id.
    for j in &tree.junction_tables {
        wln!(code);
        wln!(
            code,
            "        // Junction links: {schema}.{table}",
            schema = j.sql_schema_name,
            table = j.sql_table_name
        );
        if j.is_required {
            wln!(code, "        for item in &cmd.{} {{", j.field_name);
            wln!(
                code,
                "            {qmod}::link_{snake}_{junction}().bind(tx, &id, item).await.map_err(db_err)?;",
                qmod = qmod,
                snake = tree.table_name,
                junction = j.sql_table_name
            );
            wln!(code, "        }}");
        } else {
            wln!(
                code,
                "        if let Some(ref ids) = cmd.{} {{",
                j.field_name
            );
            wln!(code, "            for item in ids {{");
            wln!(
                code,
                "                {qmod}::link_{snake}_{junction}().bind(tx, &id, item).await.map_err(db_err)?;",
                qmod = qmod,
                snake = tree.table_name,
                junction = j.sql_table_name
            );
            wln!(code, "            }}");
            wln!(code, "        }}");
        }
    }

    wln!(code, "        Ok(id)");
    wln!(code, "    }}");
}

/// Bind expression for a single column on the create path.
///
/// Scalar columns bind as text (`Option<String>` for nullable DTO fields —
/// NULL binds cleanly) because the SQL casts `:param::text::{type}`. Array
/// columns bind typed (`Vec<T>` / `Option<Vec<T>>`).
fn create_bind_expr(col: &crate::ddd::repository_emitter::TreeColumn) -> String {
    let field = &col.field_name;
    if col.is_structured_wrapper {
        if col.is_nullable {
            format!("&cmd.{field}.as_ref().map(|v| serde_json::to_value(v).unwrap_or_default())")
        } else {
            format!("&serde_json::to_value(&cmd.{field}).unwrap_or_default()")
        }
    } else if col.is_array || col.rust_type.starts_with("Vec<") {
        if col.dto_rust_type.is_some() {
            if col.is_nullable {
                format!(
                    "&cmd.{field}.as_ref().map(|v| v.iter().map(|x| x.to_string()).collect::<Vec<String>>())"
                )
            } else {
                format!("&cmd.{field}.iter().map(|x| x.to_string()).collect::<Vec<String>>()")
            }
        } else if let Some(bind) = distinct_array_bind(col, col.is_nullable) {
            bind
        } else {
            format!("&cmd.{field}")
        }
    } else if col.dto_rust_type.is_some() || col.pg_cast.is_some() {
        if col.is_nullable {
            format!("&cmd.{field}.as_ref().map(|v| v.to_string())")
        } else {
            format!("&cmd.{field}.to_string()")
        }
    } else if col.is_nullable {
        format!("&cmd.{field}.as_ref().map(|v| v.to_string())")
    } else {
        format!("&cmd.{field}.to_string()")
    }
}

/// The bind for a distinct array column (issue #664): a set (`BTreeSet` in
/// the DTO) binds as the sorted `Vec` the column stores; a unique list binds
/// deduplicated in order (first occurrence wins). `None` for a plain list —
/// its bind is unchanged.
fn distinct_array_bind(
    col: &crate::ddd::repository_emitter::TreeColumn,
    nullable: bool,
) -> Option<String> {
    use crate::ddd::repository_emitter::DEDUPE_ORDERED;
    let field = &col.field_name;
    if col.collection.is_set() {
        Some(if nullable {
            format!("&cmd.{field}.as_ref().map(|v| v.iter().cloned().collect::<Vec<_>>())")
        } else {
            format!("&cmd.{field}.iter().cloned().collect::<Vec<_>>()")
        })
    } else if col.collection.is_distinct() {
        Some(if nullable {
            format!("&cmd.{field}.clone().map(|v| {DEDUPE_ORDERED})")
        } else {
            format!("&{{ let v = cmd.{field}.clone(); {DEDUPE_ORDERED} }}")
        })
    } else {
        None
    }
}

/// Emit find_by_id: get row, hydrate children, build response.
fn emit_adapter_find_by_id(tree: &EntityTree, code: &mut CodeWriter) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn find_by_id(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       id: Uuid,"
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<Option<{entity_name}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    if tree.is_auditable {
        wln!(code, "        let response = if include_deleted {{");
        wln!(
            code,
            "            if let Some(row) = {qmod}::get_{snake}_including_deleted().bind(db, &id).opt().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_response_expr(
            tree,
            code,
            "row",
            "                ",
            "                Some(",
        );
        wln!(code, "                )");
        wln!(code, "            }} else {{");
        wln!(code, "                None");
        wln!(code, "            }}");
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            if let Some(row) = {qmod}::get_{snake}().bind(db, &id).opt().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_response_expr(
            tree,
            code,
            "row",
            "                ",
            "                Some(",
        );
        wln!(code, "                )");
        wln!(code, "            }} else {{");
        wln!(code, "                None");
        wln!(code, "            }}");
        wln!(code, "        }};");
    } else {
        wln!(
            code,
            "        let response = if let Some(row) = {qmod}::get_{snake}().bind(db, &id).opt().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_response_expr(tree, code, "row", "            ", "            Some(");
        wln!(code, "            )");
        wln!(code, "        }} else {{");
        wln!(code, "            None");
        wln!(code, "        }};");
    }
    wln!(code, "        Ok(response)");
    wln!(code, "    }}");
}

/// Emit find_by_id_scoped: get row and verify parent FK ownership.
fn emit_adapter_find_by_id_scoped(tree: &EntityTree, code: &mut CodeWriter) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    let _parent_fk = tree.parent_ref.as_deref().unwrap_or("parent_id");
    wln!(code);
    wln!(
        code,
        "    async fn find_by_id_scoped(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       id: Uuid,\n\
         \x20       parent_id: Uuid,"
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<Option<{entity_name}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    if tree.is_auditable {
        wln!(code, "        let response = if include_deleted {{");
        wln!(
            code,
            "            if let Some(row) = {qmod}::get_{snake}_scoped_including_deleted().bind(db, &id, &parent_id).opt().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_response_expr(
            tree,
            code,
            "row",
            "                ",
            "                Some(",
        );
        wln!(code, "                )");
        wln!(code, "            }} else {{");
        wln!(code, "                None");
        wln!(code, "            }}");
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            if let Some(row) = {qmod}::get_{snake}_scoped().bind(db, &id, &parent_id).opt().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_response_expr(
            tree,
            code,
            "row",
            "                ",
            "                Some(",
        );
        wln!(code, "                )");
        wln!(code, "            }} else {{");
        wln!(code, "                None");
        wln!(code, "            }}");
        wln!(code, "        }};");
    } else {
        wln!(
            code,
            "        let response = if let Some(row) = {qmod}::get_{snake}_scoped().bind(db, &id, &parent_id).opt().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_response_expr(tree, code, "row", "            ", "            Some(");
        wln!(code, "            )");
        wln!(code, "        }} else {{");
        wln!(code, "            None");
        wln!(code, "        }};");
    }
    wln!(code, "        Ok(response)");
    wln!(code, "    }}");
}

/// Emit update: COALESCE-based partial update, then replace child rows.
fn emit_adapter_update(tree: &EntityTree, code: &mut CodeWriter) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn update(\n\
         \x20       &self,\n\
         \x20       tx: &C,\n\
         \x20       id: Uuid,\n\
         \x20       cmd: Update{entity_name}Request,\n\
         \x20   ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    let binds = update_bind_args(tree);
    wln!(
        code,
        "        {qmod}::update_{snake}().bind(tx, {binds}{id_arg}).await.map_err(db_err)?;",
        snake = tree.table_name,
        binds = binds.join(", "),
        id_arg = if binds.is_empty() {
            "&id".to_string()
        } else {
            ", &id".to_string()
        },
    );
    // Issue #852: the unconditional parent UPDATE above (a no-op touch when
    // nothing is updatable) takes the parent's row lock, so concurrent
    // single-valued child replaces below serialize on it — the SeaORM leg
    // needs an explicit `FOR UPDATE` only because its ActiveModel update may
    // issue no SQL. The child's UNIQUE parent-FK index is the invariant.
    emit_child_replace(tree, &mut *code);
    // Junction replace (issue #539): when the update carries the field,
    // unlink existing rows and re-link the supplied ids.
    for j in &tree.junction_tables {
        wln!(code);
        wln!(
            code,
            "        // Replace junction rows: {schema}.{table}",
            schema = j.sql_schema_name,
            table = j.sql_table_name
        );
        wln!(
            code,
            "        if let Some(ref ids) = cmd.{} {{",
            j.field_name
        );
        wln!(
            code,
            "            {qmod}::unlink_{snake}_{junction}().bind(tx, &id).await.map_err(db_err)?;",
            qmod = qmod,
            snake = tree.table_name,
            junction = j.sql_table_name
        );
        wln!(code, "            for item in ids {{");
        wln!(
            code,
            "                {qmod}::link_{snake}_{junction}().bind(tx, &id, item).await.map_err(db_err)?;",
            qmod = qmod,
            snake = tree.table_name,
            junction = j.sql_table_name
        );
        wln!(code, "            }}");
        wln!(code, "        }}");
    }
    wln!(code, "        Ok(())");
    wln!(code, "    }}");
}

/// Emit delete: soft/hard delete of the parent row.
fn emit_adapter_delete(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn delete(\n\
         \x20       &self,\n\
         \x20       tx: &C,\n\
         \x20       id: Uuid,\n\
         \x20   ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    // Surface the rows-affected count: under RLS a cross-tenant (or already
    // deleted) row matches zero rows, which the handler maps to NotFound
    // (404) instead of a silent 204.
    wln!(
        code,
        "        let deleted = {qmod}::delete_{snake}().bind(tx, &id).await.map_err(db_err)?;",
        snake = tree.table_name
    );
    wln!(
        code,
        "        if deleted == 0 {{\n            return Err(\"not found\".into());\n        }}"
    );
    wln!(code, "        Ok(())");
    wln!(code, "    }}");
}

/// Emit list: paged rows + count, with in-memory filters.
fn emit_adapter_list(tree: &EntityTree, code: &mut CodeWriter, ux_sort: bool) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn list(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,\n\
         \x20       filters: &std::collections::HashMap<String, String>,"
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    if ux_sort {
        wln!(code, "        sort: Option<(String, bool)>,");
    }
    wln!(
        code,
        "    ) -> Result<(Vec<{entity_name}Response>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    if ux_sort {
        // Trait parity only: the static cornucopia list SQL cannot take a
        // dynamic ORDER BY, so the sort spec is accepted and ignored —
        // matches the includes precedent on this provider.
        wln!(code, "        let _ = sort;");
    }
    wln!(
        code,
        "        let offset = ((page.saturating_sub(1)).saturating_mul(page_size)) as i64;"
    );
    wln!(code, "        let page_size_i = page_size as i64;");
    // Append-only (#284): no deleted_at column — no include_deleted param,
    // single count/list query, no audit columns in the response.
    if tree.is_auditable {
        wln!(code, "        let total = if include_deleted {{");
        wln!(
            code,
            "            {qmod}::count_{snake}_including_deleted().bind(db).one().await.map_err(db_err)? as u64",
            snake = tree.table_name
        );
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            {qmod}::count_{snake}().bind(db).one().await.map_err(db_err)? as u64",
            snake = tree.table_name
        );
        wln!(code, "        }};");
    } else {
        wln!(
            code,
            "        let total = {qmod}::count_{snake}().bind(db).one().await.map_err(db_err)? as u64;",
            snake = tree.table_name
        );
    }
    wln!(code, "        let mut items = Vec::new();");
    if tree.is_auditable {
        wln!(code, "        if include_deleted {{");
        wln!(
            code,
            "            for row in {qmod}::list_{snake}_including_deleted().bind(db, &page_size_i, &offset).all().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_filter_checks(code, tree, "                ");
        emit_response_expr(
            tree,
            code,
            "row",
            "                    ",
            "                    let resp = ",
        );
        wln!(code, "                    ;");
        emit_nested_filter_checks(code, tree);
        wln!(code, "                    items.push(resp);");
        wln!(code, "            }}");
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            for row in {qmod}::list_{snake}().bind(db, &page_size_i, &offset).all().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_filter_checks(code, tree, "                ");
        emit_response_expr(
            tree,
            code,
            "row",
            "                    ",
            "                    let resp = ",
        );
        wln!(code, "                    ;");
        emit_nested_filter_checks(code, tree);
        wln!(code, "                    items.push(resp);");
        wln!(code, "            }}");
        wln!(code, "        }}");
    } else {
        wln!(
            code,
            "        for row in {qmod}::list_{snake}().bind(db, &page_size_i, &offset).all().await.map_err(db_err)? {{",
            snake = tree.table_name
        );
        emit_filter_checks(code, tree, "            ");
        emit_response_expr(
            tree,
            code,
            "row",
            "                ",
            "                let resp = ",
        );
        wln!(code, "                ;");
        emit_nested_filter_checks(code, tree);
        wln!(code, "                items.push(resp);");
        wln!(code, "            }}");
    }
    // Nested filters (dot-notation, e.g. deployment.organization_id) cannot
    // be expressed in the static list SQL — apply them on the hydrated
    // responses (matches the SeaORM EXISTS semantics: keep the row when ANY
    // matching child exists).
    // Nested filters are applied in memory after pagination, so the DB count
    // no longer reflects the filtered total — use the filtered page size.
    if !tree.nested_filter_fields.is_empty() {
        wln!(code, "        let total = items.len() as u64;");
    }
    wln!(code, "        Ok((items, total))");
    wln!(code, "    }}");
}

/// Emit nested-filter checks on the hydrated response `items`.
fn emit_nested_filter_checks(code: &mut CodeWriter, tree: &EntityTree) {
    for nf in &tree.nested_filter_fields {
        let mut path: Vec<(String, bool)> = Vec::new();
        if !find_child_path(&tree.child_tables, &nf.sql_table_name, &mut path) {
            continue;
        }
        let leaf_col = &nf.pg_column_name;
        let expr = nested_nav_expr(&path, leaf_col, nf.is_nullable, "resp");
        wln!(
            code,
            "        if let Some(val) = filters.get(\"{key}\") {{\n\
             \x20           if !({expr}) {{ continue; }}\n\
             \x20       }}",
            key = nf.filter_key,
            expr = expr,
        );
    }
}

/// Find the response field path from the entity to the child table with the
/// given SQL table name. Each entry is (response field name, is_array).
fn find_child_path(
    children: &[ChildTableInfo],
    target_table: &str,
    out: &mut Vec<(String, bool)>,
) -> bool {
    for child in children {
        if child.sql_table_name == target_table {
            out.push((child.field_name.clone(), child.is_array));
            return true;
        }
        let mut sub = vec![(child.field_name.clone(), child.is_array)];
        if find_child_path(&child.child_tables, target_table, &mut sub) {
            out.append(&mut sub);
            return true;
        }
    }
    false
}

/// Build a Rust expression that navigates from the list item to the leaf
/// child column and compares it to the filter value (bound as `val`).
///
/// `path` lists the response field names from the entity root to the leaf
/// child table, each with its array-ness. The expression returns `true` when
/// ANY descendant matches, mirroring the SeaORM EXISTS semantics.
fn nested_nav_expr(
    path: &[(String, bool)],
    leaf_col: &str,
    leaf_nullable: bool,
    var: &str,
) -> String {
    if path.len() == 1 {
        let (field, is_array) = &path[0];
        let container = format!("{var}.{field}");
        let leaf_check = if leaf_nullable {
            format!(
                "leaf.{leaf_col}.as_ref().map(|v| v.to_string()).as_deref() == Some(val.as_str())"
            )
        } else {
            format!("leaf.{leaf_col}.to_string() == *val")
        };
        if *is_array {
            format!("{container}.iter().any(|leaf| {leaf_check})")
        } else {
            format!("{container}.as_ref().map_or(false, |leaf| {leaf_check})")
        }
    } else {
        let (field, is_array) = &path[0];
        let inner = nested_nav_expr(&path[1..], leaf_col, leaf_nullable, "c");
        let sub = format!("{var}.{field}");
        if *is_array {
            format!("{sub}.iter().any(|c| {inner})")
        } else {
            format!("{sub}.as_ref().map_or(false, |c| {inner})")
        }
    }
}

/// Emit FTS search: ranked ids + count.
fn emit_adapter_search(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn search_ids(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       query: &str,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,"
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<(Vec<Uuid>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let offset = ((page.saturating_sub(1)).saturating_mul(page_size)) as i64;"
    );
    wln!(code, "        let page_size_i = page_size as i64;");
    if tree.is_auditable {
        wln!(code, "        let ids = if include_deleted {{");
        wln!(
            code,
            "            {qmod}::search_{snake}_including_deleted().bind(db, &query.to_string(), &page_size_i, &offset).all().await.map_err(db_err)?",
            snake = tree.table_name
        );
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            {qmod}::search_{snake}().bind(db, &query.to_string(), &page_size_i, &offset).all().await.map_err(db_err)?",
            snake = tree.table_name
        );
        wln!(code, "        }};");
        wln!(code, "        let total = if include_deleted {{");
        wln!(
            code,
            "            {qmod}::search_count_{snake}_including_deleted().bind(db, &query.to_string()).one().await.map_err(db_err)? as u64",
            snake = tree.table_name
        );
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            {qmod}::search_count_{snake}().bind(db, &query.to_string()).one().await.map_err(db_err)? as u64",
            snake = tree.table_name
        );
        wln!(code, "        }};");
    } else {
        wln!(
            code,
            "        let ids = {qmod}::search_{snake}().bind(db, &query.to_string(), &page_size_i, &offset).all().await.map_err(db_err)?;",
            snake = tree.table_name
        );
        wln!(
            code,
            "        let total = {qmod}::search_count_{snake}().bind(db, &query.to_string()).one().await.map_err(db_err)? as u64;",
            snake = tree.table_name
        );
    }
    wln!(code, "        Ok((ids, total))");
    wln!(code, "    }}");
}

/// Emit semantic (pgvector) search.
fn emit_adapter_semantic_search(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn semantic_search_ids(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       embedding: &[f32],\n\
         \x20       limit: u64,"
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<Vec<Uuid>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(code, "        let limit_i = limit as i64;");
    wln!(
        code,
        "        let vec_str = format!(\"[{{}}]\", embedding.iter().map(|f| f.to_string()).collect::<Vec<_>>().join(\",\"));"
    );
    if tree.is_auditable {
        wln!(code, "        let ids = if include_deleted {{");
        wln!(
            code,
            "            {qmod}::semantic_{snake}_including_deleted().bind(db, &vec_str, &limit_i).all().await.map_err(db_err)?",
            snake = tree.table_name
        );
        wln!(code, "        }} else {{");
        wln!(
            code,
            "            {qmod}::semantic_{snake}().bind(db, &vec_str, &limit_i).all().await.map_err(db_err)?",
            snake = tree.table_name
        );
        wln!(code, "        }};");
    } else {
        wln!(
            code,
            "        let ids = {qmod}::semantic_{snake}().bind(db, &vec_str, &limit_i).all().await.map_err(db_err)?;",
            snake = tree.table_name
        );
    }
    wln!(code, "        Ok(ids)");
    wln!(code, "    }}");
}

/// Emit recursive tree query.
pub(super) fn emit_adapter_tree(tree: &EntityTree, code: &mut CodeWriter) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    let as_json = !tree.tree_include.is_empty();
    let ret = if as_json {
        "serde_json::Value".to_string()
    } else {
        format!("{entity_name}Response")
    };
    wln!(code);
    wln!(
        code,
        "    async fn find_tree(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       root_id: Uuid,\n\
         \x20       max_depth: Option<i32>,\n\
         \x20   ) -> Result<Vec<{ret}>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let rows = {qmod}::tree_{snake}().bind(db, &root_id, &max_depth).all().await.map_err(db_err)?;",
        snake = tree.table_name
    );
    if as_json {
        // Deployed-worker map (deployments ⨝ workers ⨝ person ⨝ name),
        // keyed by position id — parity with the SeaORM find_tree merge.
        wln!(
            code,
            "        let pos_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();"
        );
        wln!(
            code,
            "        let worker_rows = {qmod}::tree_{snake}_workers().bind(db, &pos_ids).all().await.map_err(db_err)?;",
            snake = tree.table_name
        );
        wln!(
            code,
            "        let mut worker_map: std::collections::HashMap<Uuid, serde_json::Value> = std::collections::HashMap::new();"
        );
        wln!(code, "        for wr in worker_rows {{");
        wln!(
            code,
            "            worker_map.insert(wr.position_id, wr.deployed_worker);"
        );
        wln!(code, "        }}");
        wln!(code);
    }
    wln!(
        code,
        "        let mut items = Vec::with_capacity(rows.len());"
    );
    wln!(code, "        for row in rows {{");
    emit_response_expr(tree, code, "row", "            ", "            let resp = ");
    wln!(code, "            ;");
    if as_json {
        wln!(
            code,
            "            let mut val = serde_json::to_value(resp).map_err({SERIALIZATION_ERROR_MAP})?;"
        );
        for inc in &tree.tree_include {
            wln!(
                code,
                "            if let Some(worker) = worker_map.get(&row.id) {{"
            );
            wln!(
                code,
                "            if let Some(obj) = val.as_object_mut() {{"
            );
            wln!(
                code,
                "                obj.insert(\"{}\".to_string(), worker.clone());",
                inc.alias
            );
            wln!(code, "            }}");
            wln!(code, "            }}");
        }
        wln!(code, "            items.push(val);");
    } else {
        wln!(code, "            items.push(resp);");
    }
    wln!(code, "        }}");
    wln!(code, "        Ok(items)");
    wln!(code, "    }}");
}

/// Emit every declared `.ddd` design finder (issue #449) as adapter methods
/// calling the annotated queries generated for the same finders. Gated on
/// `tree.design_finders` — flag-off emits nothing.
///
/// DD9 typed queries (issue #659) ride the same plane: the query SQL is
/// rendered by `db::cornucopia_queries` and the adapter binds the predicate
/// arguments (in the SQL's first-occurrence order) plus the page window.
fn emit_adapter_design_finders(tree: &EntityTree, code: &mut CodeWriter) {
    for finder in &tree.design_finders {
        if finder.kind == crate::ddd::design::FinderKind::Query {
            if let Some(plan) = &finder.query {
                emit_adapter_design_query(tree, finder, plan, code);
            }
            continue;
        }
        if finder.kind == crate::ddd::design::FinderKind::Sql {
            if let Some(plan) = &finder.sql {
                emit_adapter_sql_query(tree, finder, plan, code);
            }
            continue;
        }
        // Validate columns exactly like the SeaORM emitter so both
        // providers emit the same finder set (and stay consistent with the
        // shared trait).
        if finder_columns(finder, &tree.direct_columns, &tree.child_tables).is_err() {
            continue;
        }
        emit_adapter_design_finder(tree, finder, code);
    }
}

/// Emit one DD9 query's adapter method: bind the rendered predicate's
/// arguments, compute the page window, and map rows to `{Entity}Response`.
fn emit_adapter_design_query(
    tree: &EntityTree,
    finder: &crate::ddd::design::DesignFinder,
    plan: &crate::ddd::repository_query::QueryPlan,
    code: &mut CodeWriter,
) {
    use crate::ddd::repository_query::{QueryLiteral, QueryOperand};

    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    let fn_name = format!(
        "{}_{}",
        finder.method_name,
        codegraph_naming::to_snake_case(entity_name)
    );
    let rendered = crate::ddd::repository_query::render_sql(plan, &finder.params);
    wln!(code);
    wln!(
        code,
        "    /// Design query `{}` (declared in the .ddd design): typed predicate, parameterized.",
        finder.name
    );
    if !plan.capabilities.is_empty() {
        wln!(
            code,
            "    /// Read capability: {}.",
            plan.capabilities.join(", ")
        );
    }
    wln!(code, "    async fn {}(", finder.method_name);
    wln!(code, "        &self,");
    wln!(code, "        db: &C,");
    for param in &finder.params {
        wln!(code, "        {}: {},", param.name, param.rust_type);
    }
    if plan.has_page() {
        wln!(code, "        limit: Option<u64>,");
        wln!(code, "        offset: Option<u64>,");
    }
    if finder.returns_many {
        wln!(
            code,
            "    ) -> Result<Vec<{}>, Box<dyn std::error::Error + Send + Sync>> {{",
            finder.return_rust_type
        );
    } else {
        wln!(
            code,
            "    ) -> Result<Option<{}>, Box<dyn std::error::Error + Send + Sync>> {{",
            finder.return_rust_type
        );
    }
    // Every bind is passed by reference: parameters are the method's own
    // arguments, literals ride a typed `let` temporary (a `&(expr)`
    // temporary would be dropped before the builder call completes). The
    // temporary name is the SQL placeholder name, so two distinct literals
    // of the same type cannot shadow each other.
    let mut binds: Vec<String> = Vec::with_capacity(rendered.args.len());
    for arg in &rendered.args {
        match &arg.source {
            QueryOperand::Param(index) => match finder.params.get(*index) {
                Some(param) => binds.push(format!("&{}", param.name)),
                // Unreachable: the plan's indices are validated against the
                // parameter list when it is lowered.
                None => binds.push("&()".to_string()),
            },
            QueryOperand::Literal(literal) => {
                let (rust_type, value) = match literal {
                    QueryLiteral::Int(value) => ("i64", format!("{value}i64")),
                    QueryLiteral::Float(value) => ("f64", format!("{value}f64")),
                    QueryLiteral::String(text) => ("String", format!("{text:?}.to_string()")),
                    QueryLiteral::Bool(value) => ("bool", value.to_string()),
                    QueryLiteral::Date(text) => ("String", format!("{text:?}.to_string()")),
                };
                wln!(code, "        let {}: {rust_type} = {value};", arg.name);
                binds.push(format!("&{}", arg.name));
            }
        }
    }
    if plan.has_page() {
        wln!(
            code,
            "        let page_size = {};",
            crate::ddd::repository_query::page_size_i64_expr(&plan.page.unwrap_or_default())
        );
        wln!(
            code,
            "        let page_offset = offset.unwrap_or(0) as i64;"
        );
        binds.push("&page_size".to_string());
        binds.push("&page_offset".to_string());
    }
    let bind_args = if binds.is_empty() {
        String::new()
    } else {
        format!(", {}", binds.join(", "))
    };
    if finder.returns_many {
        wln!(code, "        let mut items = Vec::new();");
        wln!(
            code,
            "        for row in {qmod}::{fn_name}().bind(db{bind_args}).all().await.map_err(db_err)? {{"
        );
        emit_response_expr(tree, code, "row", "            ", "            let resp = ");
        wln!(code, "            ;");
        wln!(code, "            items.push(resp);");
        wln!(code, "        }}");
        match &finder.projection {
            Some(projection) => {
                wln!(
                    code,
                    "        Ok(items.iter().map({}::from_row).collect())",
                    projection.name
                );
            }
            None => {
                wln!(code, "        Ok(items)");
            }
        }
    } else {
        wln!(
            code,
            "        let response = if let Some(row) = {qmod}::{fn_name}().bind(db{bind_args}).opt().await.map_err(db_err)? {{"
        );
        emit_response_expr(tree, code, "row", "            ", "            Some(");
        wln!(code, "            )");
        wln!(code, "        }} else {{");
        wln!(code, "            None");
        wln!(code, "        }};");
        match &finder.projection {
            Some(projection) => {
                wln!(
                    code,
                    "        Ok(response.map(|r| {}::from_row(&r)))",
                    projection.name
                );
            }
            None => {
                wln!(code, "        Ok(response)");
            }
        }
    }
    wln!(code, "    }}");
}

/// Emit one DD10 checked SQL read model's adapter method: bind the
/// parameters in placeholder order and build the DTO from each row. The
/// statement (rendered by `db::cornucopia_queries`) already casts every
/// column to its member's type, so the row fields map one to one.
fn emit_adapter_sql_query(
    tree: &EntityTree,
    finder: &crate::ddd::design::DesignFinder,
    plan: &crate::ddd::repository_sql::SqlPlan,
    code: &mut CodeWriter,
) {
    use crate::ddd::repository_sql::{bind_expr, field_expr};

    let qmod = qmod(tree);
    let fn_name = format!(
        "{}_{}",
        finder.method_name,
        codegraph_naming::to_snake_case(&tree.entity_name)
    );
    wln!(code);
    wln!(
        code,
        "    /// Checked SQL read model `{}` ({}), declared in the .ddd design.",
        finder.name,
        plan.path
    );
    if !plan.capabilities.is_empty() {
        wln!(
            code,
            "    /// Read capability: {}.",
            plan.capabilities.join(", ")
        );
    }
    wln!(code, "    async fn {}(", finder.method_name);
    wln!(code, "        &self,");
    wln!(code, "        db: &C,");
    for param in &finder.params {
        wln!(code, "        {}: {},", param.name, param.rust_type);
    }
    let ret = if finder.returns_many {
        format!("Vec<{}>", finder.return_rust_type)
    } else {
        format!("Option<{}>", finder.return_rust_type)
    };
    wln!(
        code,
        "    ) -> Result<{ret}, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    let binds: Vec<String> = plan.binds.iter().map(bind_expr).collect();
    let bind_args = if binds.is_empty() {
        String::new()
    } else {
        format!(", {}", binds.join(", "))
    };
    let build = |code: &mut CodeWriter, pad: &str| {
        wln!(code, "{pad}{} {{", plan.dto);
        for column in &plan.columns {
            wln!(
                code,
                "{pad}    {}: {},",
                column.field,
                field_expr(column, "row")
            );
        }
        wln!(code, "{pad}}}");
    };
    if finder.returns_many {
        wln!(
            code,
            "        let rows = {qmod}::{fn_name}().bind(db{bind_args}).all().await.map_err(db_err)?;"
        );
        wln!(
            code,
            "        let mut items = Vec::with_capacity(rows.len());"
        );
        wln!(code, "        for row in rows {{");
        wln!(code, "            items.push(");
        build(code, "                ");
        wln!(code, "            );");
        wln!(code, "        }}");
        wln!(code, "        Ok(items)");
    } else {
        wln!(
            code,
            "        let Some(row) = {qmod}::{fn_name}().bind(db{bind_args}).opt().await.map_err(db_err)? else {{"
        );
        wln!(code, "            return Ok(None);");
        wln!(code, "        }};");
        wln!(code, "        Ok(Some(");
        build(code, "            ");
        wln!(code, "        ))");
    }
    wln!(code, "    }}");
}

fn emit_adapter_design_finder(
    tree: &EntityTree,
    finder: &crate::ddd::design::DesignFinder,
    code: &mut CodeWriter,
) {
    let entity_name = &tree.entity_name;
    let qmod = qmod(tree);
    let fn_name = format!(
        "{}_{}",
        finder.method_name,
        codegraph_naming::to_snake_case(entity_name)
    );
    wln!(code);
    match finder.kind {
        crate::ddd::design::FinderKind::Declared => wln!(
            code,
            "    /// Design finder `{}` (declared in the .ddd design): equality query.",
            finder.name
        ),
        crate::ddd::design::FinderKind::FindByKeys => wln!(
            code,
            "    /// Design built-in `findByKeys`: equality on the natural key."
        ),
        crate::ddd::design::FinderKind::FindByExample => wln!(
            code,
            "    /// Design built-in `findByExample`: `None` fields filter out."
        ),
        // DD9 queries and DD10 SQL read models are emitted by their own
        // paths — this equality finder renderer never sees one.
        crate::ddd::design::FinderKind::Query | crate::ddd::design::FinderKind::Sql => {}
    }
    wln!(code, "    async fn {}(", finder.method_name);
    wln!(code, "        &self,");
    wln!(code, "        db: &C,");
    for param in &finder.params {
        if param.optional {
            wln!(code, "        {}: Option<{}>,", param.name, param.rust_type);
        } else {
            wln!(code, "        {}: {},", param.name, param.rust_type);
        }
    }
    if finder.returns_many {
        wln!(
            code,
            "    ) -> Result<Vec<{}>, Box<dyn std::error::Error + Send + Sync>> {{",
            finder.return_rust_type
        );
    } else {
        wln!(
            code,
            "    ) -> Result<Option<{}>, Box<dyn std::error::Error + Send + Sync>> {{",
            finder.return_rust_type
        );
    }

    // Bind args: natural rust types where tokio-postgres infers the column
    // type; text-bound types (`Decimal`/`NaiveDate`) stringify (the SQL
    // casts the column with `::text`). `findByExample`'s Option params bind
    // as `&Option<T>` — the query's nullability idiom types them nullable.
    let binds: Vec<String> = finder
        .params
        .iter()
        .map(|param| {
            if param.optional {
                if finder_param_binds_as_text(&param.rust_type) {
                    format!("&{name}.as_ref().map(|v| v.to_string())", name = param.name)
                } else {
                    format!("&{}", param.name)
                }
            } else if finder_param_binds_as_text(&param.rust_type) {
                format!("&{}.to_string()", param.name)
            } else {
                format!("&{}", param.name)
            }
        })
        .collect();
    let bind_args = if binds.is_empty() {
        String::new()
    } else {
        format!(", {}", binds.join(", "))
    };

    if finder.returns_many {
        wln!(code, "        let mut items = Vec::new();");
        wln!(
            code,
            "        for row in {qmod}::{fn_name}().bind(db{bind_args}).all().await.map_err(db_err)? {{"
        );
        emit_response_expr(tree, code, "row", "            ", "            let resp = ");
        wln!(code, "            ;");
        wln!(code, "            items.push(resp);");
        wln!(code, "        }}");
        match &finder.projection {
            Some(projection) => {
                wln!(
                    code,
                    "        Ok(items.iter().map({}::from_row).collect())",
                    projection.name
                );
            }
            None => {
                wln!(code, "        Ok(items)");
            }
        }
    } else {
        wln!(
            code,
            "        let response = if let Some(row) = {qmod}::{fn_name}().bind(db{bind_args}).opt().await.map_err(db_err)? {{"
        );
        emit_response_expr(tree, code, "row", "            ", "            Some(");
        wln!(code, "            )");
        wln!(code, "        }} else {{");
        wln!(code, "            None");
        wln!(code, "        }};");
        match &finder.projection {
            Some(projection) => {
                wln!(
                    code,
                    "        Ok(response.map(|r| {}::from_row(&r)))",
                    projection.name
                );
            }
            None => {
                wln!(code, "        Ok(response)");
            }
        }
    }
    wln!(code, "    }}");
}

/// Emit in-memory filter checks for a list row (continue-on-mismatch).
fn emit_filter_checks(code: &mut CodeWriter, tree: &EntityTree, pad: &str) {
    for ff in &tree.filter_fields {
        let field = &ff.field_name;
        if ff.is_nullable {
            wln!(
                code,
                "{pad}if let Some(val) = filters.get(\"{field}\") {{\n\
                 {pad}    if row.{field}.as_ref().map(|v| v.to_string()).as_deref() != Some(val.as_str()) {{ continue; }}\n\
                 {pad}}}"
            );
        } else {
            wln!(
                code,
                "{pad}if let Some(val) = filters.get(\"{field}\") {{\n\
                 {pad}    if row.{field}.to_string() != *val {{ continue; }}\n\
                 {pad}}}"
            );
        }
    }
    // Child-ENTITY nested filters (dot-notation referencing a real child
    // entity table, e.g. deployment.organization_id) cannot be expressed via
    // the response navigation — apply parent-id membership via the helper
    // query. VO-child nested filters are handled on the hydrated response.
    let qmod = qmod(tree);
    let vo_pattern = format!("{}_id", tree.table_name);
    let mut real_vo_tables = std::collections::HashSet::new();
    collect_child_table_names(&tree.child_tables, &mut real_vo_tables);
    for nf in &tree.nested_filter_fields {
        let is_vo_style = nf.parent_fk_column == vo_pattern;
        let is_child_entity = nf.intermediate_join.is_none() && !is_vo_style;
        if real_vo_tables.contains(&nf.sql_table_name) || !is_child_entity {
            continue;
        }
        let qname = nf.filter_key.replace('.', "_");
        wln!(
            code,
            "{pad}if let Some(val) = filters.get(\"{key}\") {{\n\
             {pad}    let ids = {qmod}::filter_{qname}().bind(db, val).all().await.map_err(db_err)?;\n\
             {pad}    if !ids.contains(&row.id) {{ continue; }}\n\
             {pad}}}",
            key = nf.filter_key,
            qmod = qmod,
            qname = qname,
            pad = pad,
        );
    }
}

/// Collect all (recursive) child-table SQL names for an entity.
fn collect_child_table_names(
    children: &[ChildTableInfo],
    out: &mut std::collections::HashSet<String>,
) {
    for child in children {
        out.insert(child.sql_table_name.clone());
        collect_child_table_names(&child.child_tables, out);
    }
}

/// Emit a response construction expression: child-table reads + the
/// `{Entity}Response { ... }` struct literal. The caller supplies the prefix
/// (`Ok(Some(`, `items.push(`, `let resp = `) and closing punctuation.
pub(crate) fn emit_response_expr(
    tree: &EntityTree,
    code: &mut CodeWriter,
    row_var: &str,
    pad: &str,
    prefix: &str,
) {
    emit_child_reads_cornucopia(
        tree,
        code,
        &tree.child_tables,
        &format!("{row_var}.id"),
        true,
        pad,
    );
    // Junction reads (issue #539): linked ids hydrate the same array field
    // the create/update DTO accepts. The cornucopia junction list query
    // selects ONE column, so its row type is the bare `uuid::Uuid` (no
    // struct to project a `{child_fk}` field from) — collect directly.
    for j in &tree.junction_tables {
        wln!(
            code,
            "{pad}let {field}_rows: Vec<uuid::Uuid> = {qmod}::list_{snake}_{junction}().bind(db, &{pid}).all().await.map_err(db_err)?.into_iter().collect();",
            field = j.field_name,
            qmod = qmod(tree),
            snake = tree.table_name,
            junction = j.sql_table_name,
            pid = format!("{row_var}.id"),
        );
    }
    wln!(code);
    wln!(code, "{pad}{prefix}{}Response {{", tree.entity_name);
    wln!(code, "{pad}    id: {row_var}.id,");
    for col in &tree.direct_columns {
        if col.is_composite_range {
            continue;
        }
        if col.dto_rust_type.is_none()
            && (col.rust_type == "Decimal" || col.rust_type.ends_with("::Decimal"))
            && !col.is_structured_wrapper
        {
            // Numeric columns travel as String through the SQL layer (see the
            // `pg_catalog.numeric` entry in the generated cornucopia.toml)
            // and are parsed back at the DTO boundary.
            let dto_field = col.dto_name();
            if col.is_nullable {
                wln!(
                    code,
                    "{pad}    {dto_field}: {row_var}.{field}.and_then(|v| v.parse().ok()),",
                    field = col.field_name,
                );
            } else {
                wln!(
                    code,
                    "{pad}    {dto_field}: {row_var}.{field}.parse().unwrap_or_default(),",
                    field = col.field_name,
                );
            }
        } else {
            emit_entity_to_dto_field(code, col, row_var, &format!("{pad}    "));
        }
    }
    emit_child_field_population(code, &tree.child_tables, &format!("{pad}    "));
    for j in &tree.junction_tables {
        if j.is_required {
            wln!(
                code,
                "{pad}    {field}: {field}_rows,",
                field = j.field_name
            );
        } else {
            wln!(
                code,
                "{pad}    {field}: Some({field}_rows),",
                field = j.field_name
            );
        }
    }
    if tree.has_workflow {
        wln!(code, "{pad}    workflow_state: None,");
    }
    wln!(code, "{pad}    created_at: {row_var}.created_at,");
    // Append-only entities (#284) carry no updated_at column.
    if !tree.append_only {
        wln!(code, "{pad}    updated_at: {row_var}.updated_at,");
    }
    // DTO fields the tree does not load (e.g. base-inherited junction arrays
    // under nested composition nodes) default to None instead of failing E0063.
    wln!(code, "{pad}    ..Default::default()");
    wln!(code, "{pad}}}");
}

/// Emit Cornucopia child-table reads (typed query functions instead of raw SQL).
fn emit_child_reads_cornucopia(
    tree: &EntityTree,
    code: &mut CodeWriter,
    children: &[ChildTableInfo],
    parent_id_expr: &str,
    _parent_has_cols: bool,
    pad: &str,
) {
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    for child in children {
        if child.columns.is_empty() && child.child_tables.is_empty() {
            wln!(
                code,
                "{pad}let {field}_rows: Vec<{struct_name}Response> = Vec::new();",
                field = child.field_name,
                struct_name = child.struct_name,
            );
            continue;
        }
        wln!(code, "{pad}let {field}_rows = {{", field = child.field_name);
        wln!(
            code,
            "{pad}    let rows = {qmod}::list_{snake}_{child_table}().bind(db, &{parent_id_expr}).all().await.map_err(db_err)?;",
            child_table = child.sql_table_name,
        );
        wln!(
            code,
            "{pad}    let mut items = Vec::with_capacity(rows.len());"
        );
        wln!(code, "{pad}    for child_row in rows {{");
        // Nested grandchildren.
        if !child.child_tables.is_empty() {
            let grandchild_id_expr = if child.columns.is_empty() {
                "child_row".to_string()
            } else {
                "child_row.id".to_string()
            };
            emit_child_reads_cornucopia(
                tree,
                code,
                &child.child_tables,
                &grandchild_id_expr,
                !child.columns.is_empty(),
                &format!("{pad}    "),
            );
        }
        wln!(
            code,
            "{pad}        items.push({}Response {{",
            child.struct_name
        );
        for col in &child.columns {
            emit_child_col_read_value_cornucopia(code, col, &format!("{pad}            "));
        }
        emit_child_field_population(code, &child.child_tables, &format!("{pad}            "));
        // Child DTO fields the cornucopia read does not load (nested junction
        // arrays etc.) default to None instead of failing E0063.
        wln!(code, "{pad}            ..Default::default()");
        wln!(code, "{pad}        }});");
        wln!(code, "{pad}    }}");
        wln!(code, "{pad}    items");
        wln!(code, "{pad}}};");
    }
}

/// Emit a single child column mapping from a typed Cornucopia row.
fn emit_child_col_read_value_cornucopia(code: &mut CodeWriter, col: &ChildColumn, pad: &str) {
    // Decimal columns travel as String through the SQL layer (see the
    // `pg_catalog.numeric` entry in the generated cornucopia.toml) and are
    // parsed back at the DTO boundary, same as codelist/typed columns.
    let needs_parse = col.dto_rust_type.is_some()
        || col.rust_type == "Decimal"
        || col.rust_type.ends_with("::Decimal");
    if needs_parse {
        if col.is_nullable {
            wln!(
                code,
                "{pad}{field}: child_row.{field}.and_then(|v| v.parse().ok()),",
                field = col.field_name,
            );
        } else {
            wln!(
                code,
                "{pad}{field}: child_row.{field}.parse().unwrap_or_default(),",
                field = col.field_name,
            );
        }
    } else if col.rust_type == "serde_json::Value" {
        // The DTO types this field as a structured wrapper; the DB column may
        // be JSONB (identity) or a scalar such as UUID (serialize to a JSON
        // string). serde_json::to_value handles both uniformly.
        if col.is_nullable {
            wln!(
                code,
                "{pad}{field}: child_row.{field}.map(|v| serde_json::to_value(v).ok()).flatten(),",
                field = col.field_name,
            );
        } else {
            wln!(
                code,
                "{pad}{field}: serde_json::to_value(child_row.{field}).unwrap_or(serde_json::Value::Null),",
                field = col.field_name,
            );
        }
    } else {
        wln!(
            code,
            "{pad}{field}: child_row.{field},",
            field = col.field_name,
        );
    }
}

/// Emit child replacement code for update (delete then insert).
fn emit_child_replace(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    for child in &tree.child_tables {
        // Issue #707 — THE TRAP: this path deletes every child row and
        // re-inserts it from the DTO. A media reference is written only by
        // the upload handler and is absent from the request DTO, so skipping
        // it on INSERT alone would make an ordinary `PUT` delete the uploaded
        // row. Skip the whole replace (delete AND insert).
        if child.is_media {
            continue;
        }
        if child.columns.is_empty() && child.child_tables.is_empty() {
            continue;
        }
        let field = &child.field_name;
        wln!(code, "        if let Some(items) = &cmd.{field} {{");
        wln!(
            code,
            "            {qmod}::delete_{snake}_{child_table}().bind(tx, &id).await.map_err(db_err)?;",
            child_table = child.sql_table_name,
        );
        if child.is_array {
            wln!(code, "            for item in items {{");
            emit_child_insert_one(code, tree, child, "item", "id", "child_id", 4);
            wln!(code, "            }}");
        } else {
            emit_child_insert_one(code, tree, child, "items", "id", "child_id", 4);
        }
        wln!(code, "        }}");
    }
}

/// Emit a single child insert call (+ nested children).
fn emit_child_insert_one(
    code: &mut CodeWriter,
    tree: &EntityTree,
    child: &ChildTableInfo,
    item_var: &str,
    parent_id_var: &str,
    id_var: &str,
    indent: usize,
) {
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    let pad = "    ".repeat(indent);
    wln!(code, "{pad}let {id_var} = Uuid::new_v4();");
    let mut binds: Vec<String> = vec![format!("&{id_var}"), format!("&{parent_id_var}")];
    for col in &child.columns {
        if col.pg_column_name == child.parent_fk_column {
            continue;
        }
        binds.push(child_bind_expr(col, item_var));
    }
    wln!(
        code,
        "{pad}{qmod}::insert_{snake}_{child_table}().bind(tx, {}).await.map_err(db_err)?;",
        binds.join(", "),
        child_table = child.sql_table_name,
    );
    let mut depth = 0usize;
    for grandchild in &child.child_tables {
        if grandchild.columns.is_empty() && grandchild.child_tables.is_empty() {
            continue;
        }
        let gc_id_var = format!("{id_var}_gc{depth}");
        depth += 1;
        if grandchild.is_array {
            wln!(
                code,
                "{pad}for gitem in &{item_var}.{} {{",
                grandchild.field_name
            );
            emit_child_insert_one(
                code,
                tree,
                grandchild,
                "gitem",
                id_var,
                &gc_id_var,
                indent + 1,
            );
            wln!(code, "{pad}}}");
        } else {
            wln!(
                code,
                "{pad}if let Some(gitem) = &{item_var}.{} {{",
                grandchild.field_name
            );
            emit_child_insert_one(
                code,
                tree,
                grandchild,
                "gitem",
                id_var,
                &gc_id_var,
                indent + 1,
            );
            wln!(code, "{pad}}}");
        }
    }
}

/// Rust bind expression for a child column.
fn child_bind_expr(col: &ChildColumn, item_var: &str) -> String {
    let field = &col.field_name;
    if col.rust_type.starts_with("Vec<") {
        if col.dto_rust_type.is_some() {
            if col.is_nullable {
                format!(
                    "&{item_var}.{field}.as_ref().map(|v| v.iter().map(|x| x.to_string()).collect::<Vec<String>>())"
                )
            } else {
                format!(
                    "&{item_var}.{field}.iter().map(|x| x.to_string()).collect::<Vec<String>>()"
                )
            }
        } else {
            format!("&{item_var}.{field}")
        }
    } else if col.dto_rust_type.is_some() || col.pg_cast.is_some() {
        if col.is_nullable {
            format!("&{item_var}.{field}.as_ref().map(|v| v.to_string())")
        } else {
            format!("&{item_var}.{field}.to_string()")
        }
    } else if col.is_nullable {
        format!("&{item_var}.{field}.as_ref().map(|v| v.to_string())")
    } else {
        format!("&{item_var}.{field}.to_string()")
    }
}

/// Rust bind expressions for the main update query (COALESCE semantics).
fn update_bind_args(tree: &EntityTree) -> Vec<String> {
    let mut args = Vec::new();
    for col in &tree.direct_columns {
        if col.is_workflow_managed || col.is_composite_range || col.is_media {
            continue;
        }
        let field = &col.field_name;
        if col.is_structured_wrapper {
            args.push(format!(
                "&cmd.{field}.as_ref().map(|v| serde_json::to_value(v).unwrap_or_default())"
            ));
        } else if col.is_array || col.rust_type.starts_with("Vec<") {
            if col.dto_rust_type.is_some() {
                args.push(format!(
                    "&cmd.{field}.as_ref().map(|v| v.iter().map(|x| x.to_string()).collect::<Vec<String>>())"
                ));
            } else if let Some(bind) = distinct_array_bind(col, true) {
                args.push(bind);
            } else {
                args.push(format!("&cmd.{field}"));
            }
        } else {
            args.push(format!("&cmd.{field}.as_ref().map(|v| v.to_string())"));
        }
    }
    args
}

// Issue #852: the cornucopia leg's parent-row lock is its unconditional
// parent UPDATE (a sibling module — the file sits near the #751 budget).
#[cfg(test)]
#[path = "cornucopia_repo_update_lock_tests.rs"]
mod update_lock_tests;
