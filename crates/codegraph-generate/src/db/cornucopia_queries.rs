use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;

use crate::ProjectConfig;
use crate::error::Result;
use crate::persistence::build_persistence_entity;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

use super::cornucopia_lifecycle_ops::write_lifecycle_ops_queries;
use super::cornucopia_row_cols::{RowTail, needs_text_cast, row_col_list, row_hints};
use crate::ddd::repository_emitter::{
    ChildTableInfo, EntityTree, RepositoryImplEmitter, TreeColumn, include_soft_delete_marker,
};

/// Generates annotated Cornucopia SQL files for an entity's CRUD surface.
///
/// One file per entity at `queries/{domain}/{table}.sql`. Each annotated query
/// block (`--! name (params) : (returns)`) becomes a typed Rust function in the
/// generated `cornucopia-queries` crate.
///
/// Tenant isolation is NOT expressed in the SQL: the DDL trigger fills the
/// tenant column from `app.organization_id` on INSERT and Postgres RLS
/// (`SET LOCAL ROLE app_user` in the query/command layers) filters reads —
/// exactly like the SeaORM backend.
pub struct CornucopiaQueryGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<codegraph_core::types::ParentCandidate>,
}

impl CornucopiaQueryGenerator {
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
impl EntityGenerator for CornucopiaQueryGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::CornucopiaQueries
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
        if !project.is_cornucopia() {
            return Ok(Vec::new());
        }

        let Some((tree, pg_types)) =
            entity_tree_and_pg_types(db, schema_title, domain, config, &self.parent_candidates)
                .await?
        else {
            return Ok(Vec::new());
        };

        let mut sql = render_entity_sql(schema_title, domain, config, &tree, &pg_types);

        // `?sort=` (issue #1153): its own query, so the default list keeps
        // its statement (and the statement function built from it).
        if tree.has_list {
            let (_, sort_columns) = crate::ddd::repository_emitter::sort_columns_for_tree(
                &tree,
                project,
                db,
                config,
                schema_title,
                domain,
            )
            .await?;
            write_sorted_list_query(&mut sql, &tree, &pg_types, &sort_columns);
        }

        // `?include=` hydration queries (issue #781 P1, default ON).
        // Only the shapes the plane implements reach here — every other
        // modelled path stays un-hydratable (the handler answers its guarded
        // 501 naming the shape), so no query is emitted for it.
        sql.push_str(
            &render_include_queries(
                db,
                config,
                project,
                domain,
                schema_title,
                &tree,
                &self.parent_candidates,
            )
            .await,
        );

        // Deployed-worker query for tree_include entities: the resolution
        // needs the repository emitter's graph walk (the persistence tree
        // leaves tree_include empty), so it happens here in the async caller.
        if tree.hierarchy_field.is_some() {
            let resolved = RepositoryImplEmitter
                .query_entity_tree(db, schema_title, domain, config, None)
                .await?;
            if !resolved.tree_include.is_empty() {
                write_tree_workers_query(&mut sql, &resolved);
            }
        }

        // Statement functions (issue #1091): built from the queries above,
        // so they select exactly what the expanded path does.
        let mut files = Vec::new();
        let gathers =
            super::statement_fns_gather::gather_plans(db, config, project, domain, schema_title)
                .await;
        if let Some(fns) = super::statement_fns::entity_functions(
            &tree,
            domain,
            &sql,
            super::statement_fns::ServedReads::for_tree(project, &tree),
            &gathers,
        )? {
            sql.push_str(&fns.query_sql);
            files.push(GeneratedFile {
                path: self.output_dir.join(&fns.migration_path),
                content: fns.migration_sql,
            });
        }
        let rel_path = format!("queries/{}/{}.sql", domain, tree.table_name);
        files.insert(
            0,
            GeneratedFile {
                path: self.output_dir.join(&rel_path),
                content: sql,
            },
        );
        Ok(files)
    }
}

/// The entity's repository tree (its parent reference resolved the way the
/// query plane resolves it) and each column's PostgreSQL type from the
/// persistence IR — the inputs of [`render_entity_sql`]. `None` for a title
/// with no table. Shared by the cornucopia generator and the SeaORM
/// statement functions (issue #1091), so both render the same queries.
pub(crate) async fn entity_tree_and_pg_types(
    db: &dyn GraphQuerier,
    schema_title: &str,
    domain: &str,
    config: &DomainConfig,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
) -> Result<Option<(EntityTree, std::collections::HashMap<String, String>)>> {
    let parent_ref = crate::resolve_parent_fk_column_same_domain(
        schema_title,
        parent_candidates,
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
        return Ok(None);
    }
    // Column → PostgreSQL type name, from the persistence IR (used to
    // derive SQL casts for columns whose rust_type doesn't reveal the DB
    // type, e.g. geometry/geography columns stored as String).
    let entity_ir =
        build_persistence_entity(db, schema_title, domain, config, parent_candidates).await?;
    let pg_types = entity_ir
        .columns
        .iter()
        .map(|c| (c.column_name.clone(), c.pg_type()))
        .collect();
    Ok(Some((tree, pg_types)))
}

/// The Postgres cast target for a column — explicit range casts win; otherwise
/// derive from the DTO rust type. Scalar params bind as text (Option<String>
/// binds NULL cleanly) and cast in SQL.
fn pg_cast_for(col: &TreeColumn, pg_types: &std::collections::HashMap<String, String>) -> String {
    if let Some(ref cast) = col.pg_cast {
        return cast.clone();
    }
    if let Some(pg) = pg_types.get(&col.pg_column_name) {
        let pg_upper = pg.to_uppercase();
        if pg_upper.contains("GEOMETRY") {
            return "geometry".to_string();
        }
        if pg_upper.contains("GEOGRAPHY") {
            return "geography".to_string();
        }
        if pg_upper.contains("VECTOR") {
            return "vector".to_string();
        }
        if pg_upper.contains("TSTZRANGE") {
            return "tstzrange".to_string();
        }
        if pg_upper.contains("DATERANGE") {
            return "daterange".to_string();
        }
    }
    match col.rust_type.as_str() {
        "Uuid" | "uuid::Uuid" => "uuid",
        "i32" => "int4",
        "i64" => "int8",
        "f32" => "float4",
        "f64" => "float8",
        "bool" => "bool",
        "Decimal" | "rust_decimal::Decimal" => "numeric",
        "NaiveDate" | "chrono::NaiveDate" => "date",
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => "timestamptz",
        "serde_json::Value" | "Vec<serde_json::Value>" => "jsonb",
        _ => "text",
    }
    .to_string()
}

/// Postgres cast target for a child-table column.
fn child_pg_cast_for(col: &crate::ddd::repository_emitter::ChildColumn) -> String {
    if let Some(ref cast) = col.pg_cast {
        return cast.clone();
    }
    match col.rust_type.as_str() {
        "Uuid" | "uuid::Uuid" => "uuid",
        "i32" => "int4",
        "i64" => "int8",
        "f32" => "float4",
        "f64" => "float8",
        "bool" => "bool",
        "Decimal" | "rust_decimal::Decimal" => "numeric",
        "NaiveDate" | "chrono::NaiveDate" => "date",
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => "timestamptz",
        "serde_json::Value" | "Vec<serde_json::Value>" => "jsonb",
        _ => "text",
    }
    .to_string()
}

/// Whether the column is bound typed (arrays) rather than as text.
fn is_array_col(col: &TreeColumn) -> bool {
    col.is_array || col.rust_type.starts_with("Vec<")
}

/// The snake_case entity name used to prefix query function names.
pub(super) fn snake_name(tree: &EntityTree) -> String {
    codegraph_naming::to_snake_case(&tree.entity_name)
}

/// Render the full SQL file for one entity.
pub(super) fn render_entity_sql(
    schema_title: &str,
    domain: &str,
    config: &DomainConfig,
    tree: &EntityTree,
    pg_types: &std::collections::HashMap<String, String>,
) -> String {
    let mut sql = String::with_capacity(16 * 1024);

    let table = format!("\"{}\".\"{}\"", tree.schema_name, tree.table_name);
    let entity_name = snake_name(tree);
    // ONE derivation for the whole CRUD plane (issue #788): the read plane's
    // auditable decision (`include_soft_delete_marker`, issue #784, which
    // reads `EntityTree.is_auditable` — the one `EntityLifecycle` source, #786).
    // Every writer below — list/count/get/scoped/update/delete/search/
    // embeddings/design finders — filters on it, so the cornucopia plane
    // matches the SeaORM twin's soft-delete semantics exactly.
    // Issue #1049: the CRUD plane filters on the lifecycle's marker even
    // when its reads show deleted rows by default (the `_including_deleted`
    // twins and the delete still need it); only includes follow visibility.
    let soft_delete = tree.soft_delete();
    let soft_delete_col = soft_delete.as_ref();

    // Direct columns participating in row returns. A composite range is
    // read (as text) only when its bounds resolve: the adapter splits it
    // into the modeled start/end fields (issue #1053).
    let row_cols: Vec<&TreeColumn> = tree
        .direct_columns
        .iter()
        .filter(|c| !c.is_composite_range || c.range_bounds.is_some())
        .collect();

    sql.push_str(&format!(
        "-- Cornucopia queries for {} (domain: {})\n\
         -- Generated by codegraph — persistence_provider = \"cornucopia\"\n\n",
        schema_title, domain,
    ));

    // ── list (+ count) ─────────────────────────────────────────────────
    write_list_queries(
        &mut sql,
        &table,
        &entity_name,
        soft_delete_col,
        &row_cols,
        pg_types,
        tree,
    );

    // ── get by id ──────────────────────────────────────────────────────
    write_get_queries(
        &mut sql,
        &table,
        &entity_name,
        soft_delete_col,
        &row_cols,
        pg_types,
        RowTail::of(tree),
    );
    if let Some(ref parent_fk) = tree.parent_ref {
        write_get_scoped_queries(
            &mut sql,
            &table,
            &entity_name,
            soft_delete_col,
            &row_cols,
            parent_fk,
            pg_types,
            RowTail::of(tree),
        );
    }

    // ── create ─────────────────────────────────────────────────────────
    write_create_query(&mut sql, &table, &entity_name, tree, pg_types, false);

    // ── update (COALESCE so missing Option fields keep existing values) ─
    write_update_query(
        &mut sql,
        &table,
        &entity_name,
        tree,
        soft_delete_col,
        pg_types,
    );

    // ── lock version bump (issue #1091): before every update ─────────────
    if tree.optimistic_lock {
        let live = soft_delete_col.map(|sd| sd.sql_live(&format!("\"{}\"", sd.column)));
        sql.push_str(&format!(
            "--! bump_version_{entity_name} (id) : (previous)\n\
             --- Bump {entity_name}'s lock_version, locking the row; returns the previous version.\n\
             {};\n\n",
            super::lock_version::bump_sql(&table, ":id", live.as_deref())
        ));
    }

    // ── delete ─────────────────────────────────────────────────────────
    let marker_rust_type = soft_delete_col
        .map(|sd| tree.marker_rust_type(sd))
        .unwrap_or_default();
    write_delete_query(
        &mut sql,
        &table,
        &entity_name,
        soft_delete_col,
        &marker_rust_type,
    );
    write_lifecycle_ops_queries(&mut sql, &table, &entity_name, tree);
    super::cornucopia_lifecycle_ops::write_propagation_queries(&mut sql, &entity_name, tree);

    // ── child tables (VO tables) ───────────────────────────────────────
    for child in &tree.child_tables {
        write_child_queries(&mut sql, &tree.schema_name, &entity_name, child);
    }

    // ── junction tables (array-of-entity-ref `refers`, issue #539) ─────
    for j in &tree.junction_tables {
        super::cornucopia_junction_queries::write_junction_queries(&mut sql, tree, j);
    }

    // Nested filters are `EXISTS` predicates of the list/count statements
    // (issue #999) — no per-filter helper queries.

    // ── FTS / embeddings / tree ────────────────────────────────────────
    if tree.has_fts {
        write_search_queries(
            &mut sql,
            &table,
            &entity_name,
            soft_delete_col,
            &tree.fts_language,
        );
    }
    if tree.has_embeddings
        && let Some(ec) = config
            .domains
            .get(domain)
            .and_then(|d| d.get_entity_config(schema_title))
        && let Some(first) = ec.search.embedding_columns.first()
    {
        let emb_col = format!("{}_embedding", first);
        write_embedding_queries(&mut sql, &table, &entity_name, soft_delete_col, &emb_col);
    }
    if let Some(ref hf) = tree.hierarchy_field {
        write_tree_query(
            &mut sql,
            &table,
            &entity_name,
            hf,
            &row_cols,
            pg_types,
            RowTail::of(tree),
        );
    }

    // ── declared .ddd design finders (issue #449) ──────────────────────
    write_design_finder_queries(
        &mut sql,
        &table,
        &entity_name,
        tree,
        soft_delete_col,
        &row_cols,
        pg_types,
    );

    // ── append-only lineage (issue #284) ───────────────────────────────
    if let Some(lineage) = tree.lineage() {
        write_create_query(&mut sql, &table, &entity_name, tree, pg_types, true);
        write_lineage_queries(
            &mut sql,
            &table,
            &entity_name,
            tree,
            &lineage,
            &row_cols,
            pg_types,
        );
    }

    sql
}

/// The append-only lineage reads (issue #284 — see `crate::lineage`):
/// `successors_of_{e}` (oldest first) and, with a root scope column,
/// `latest_for_root_{e}` / `as_of_{e}` (newest first, identity breaking
/// `created_at` ties). Append-only tables are never auditable, so no
/// soft-delete predicate applies.
fn write_lineage_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    tree: &EntityTree,
    lineage: &crate::ddd::repository_emitter::Lineage,
    row_cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
) {
    let cols = row_col_list(row_cols, pg_types, RowTail::of(tree));
    let hints = row_hints(row_cols, RowTail::of(tree));
    let predecessor = crate::lineage::PREDECESSOR_COLUMN;
    sql.push_str(&format!(
        "--! successors_of_{entity_name} ({predecessor}) : ({hints})\n\
         --- Snapshots superseding a predecessor, oldest first (append-only lineage).\n\
         SELECT {cols}\n\
         FROM {table}\n\
         WHERE \"{predecessor}\" = :{predecessor}\n\
         ORDER BY \"created_at\" ASC, \"id\" ASC;\n\n",
    ));
    if let Some(root) = &lineage.root {
        let param = root.field_name.trim_start_matches("r#");
        let column = &root.pg_column_name;
        sql.push_str(&format!(
            "--! latest_for_root_{entity_name} ({param}) : ({hints})\n\
             --- The newest snapshot within a root (append-only lineage).\n\
             SELECT {cols}\n\
             FROM {table}\n\
             WHERE \"{column}\" = :{param}\n\
             ORDER BY \"created_at\" DESC, \"id\" DESC\n\
             LIMIT 1;\n\n\
             --! as_of_{entity_name} ({param}, as_of) : ({hints})\n\
             --- The newest snapshot within a root created at or before a timestamp (append-only lineage).\n\
             SELECT {cols}\n\
             FROM {table}\n\
             WHERE \"{column}\" = :{param}\n\
             \x20   AND \"created_at\" <= :as_of::text::timestamptz\n\
             ORDER BY \"created_at\" DESC, \"id\" DESC\n\
             LIMIT 1;\n\n",
        ));
    }
}

/// One annotated equality query per declared design finder. Parameter
/// columns resolve exactly like the SeaORM emitter's (the same
/// `finder_columns` contract), so both providers emit the same finders.
///
/// Binding: `String`/`bool`/`i64`/`f64`/`Uuid` params bind their natural
/// rust type (tokio-postgres infers the column type from the prepared
/// comparison, exactly like `get_{entity} (id)`); `Decimal`/`NaiveDate`
/// params bind as text with an explicit `::text` cast on the column to
/// avoid depending on the generated queries crate's numeric/chrono
/// features.
fn write_design_finder_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    tree: &EntityTree,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    row_cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
) {
    if tree.design_finders.is_empty() {
        return;
    }
    let cols = row_col_list(row_cols, pg_types, RowTail::of(tree));
    let hints = row_hints(row_cols, RowTail::of(tree));

    for finder in &tree.design_finders {
        // DD10 checked SQL read models (pherolang#505) render the authored
        // statement, wrapped so the row type follows the DTO.
        if finder.kind == crate::ddd::design::FinderKind::Sql {
            if let Some(plan) = &finder.sql {
                sql.push_str(&crate::ddd::repository_sql::render_cornucopia_query(
                    plan,
                    &design_finder_query_name(finder, entity_name),
                    &finder.name,
                ));
            }
            continue;
        }
        // DD9 typed queries (issue #659) carry their own resolved plan and
        // render a parameterized predicate + ORDER BY + page window.
        if finder.kind == crate::ddd::design::FinderKind::Query {
            if let Some(plan) = &finder.query {
                write_design_query_sql(
                    sql,
                    table,
                    entity_name,
                    finder,
                    plan,
                    soft_delete_col,
                    &cols,
                    &hints,
                );
            }
            continue;
        }
        let Ok(bindings) = crate::ddd::repository_emitter::finder_columns(
            finder,
            &tree.direct_columns,
            &tree.child_tables,
        ) else {
            continue;
        };
        // `findByExample`'s Option params use the nullability idiom:
        // `(:p IS NULL OR col = :p)` — a None param filters its column out.
        // The FIRST reference needs an explicit cast: Postgres cannot infer
        // a bare parameter's type from `IS NULL` alone.
        let example = finder.kind == crate::ddd::design::FinderKind::FindByExample;
        let mut clauses = Vec::with_capacity(bindings.len() + 1);
        // Contained-value params (issue #523) group per child table into
        // one EXISTS — same-row semantics, matching the SeaORM emitter.
        let mut exists_groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, binding) in bindings.iter().enumerate() {
            if let crate::ddd::repository_emitter::FinderBinding::Child(child) = binding {
                match exists_groups.iter_mut().find(|(g, _)| g == &child.group) {
                    Some((_, idxs)) => idxs.push(i),
                    None => exists_groups.push((child.group.clone(), vec![i])),
                }
            }
        }
        for (param, binding) in finder.params.iter().zip(bindings.iter()) {
            let Some(col) = binding.direct() else {
                // Contained-value params ride their EXISTS clause below.
                continue;
            };
            let pg_col = format!("\"{}\"", col.pg_column_name);
            if example {
                // `:p IS NULL` stays bare — cornucopia's derive detects the
                // nullability idiom textually and binds Option; the cast
                // rides the EQUALITY so Postgres can type the parameter
                // (a bare param used only in IS NULL has no inferable type).
                // Fully cast on BOTH references: Postgres must type the
                // parameter without relying on cross-reference inference,
                // and the header's `?` (below) is what makes cornucopia
                // bind Option — never the SQL text.
                if crate::ddd::repository_emitter::finder_param_binds_as_text(&param.rust_type) {
                    clauses.push(format!(
                        "(:{p}::text IS NULL OR {pg_col}::text = :{p}::text)",
                        p = param.name
                    ));
                } else {
                    let pg_type = pg_types
                        .get(&col.pg_column_name)
                        .map(String::as_str)
                        .unwrap_or("text");
                    clauses.push(format!(
                        "(:{p}::{t} IS NULL OR {pg_col} = :{p}::{t})",
                        p = param.name,
                        t = pg_type
                    ));
                }
            } else if crate::ddd::repository_emitter::finder_param_binds_as_text(&param.rust_type) {
                clauses.push(format!("{pg_col}::text = :{}", param.name));
            } else {
                clauses.push(format!("{pg_col} = :{}", param.name));
            }
        }
        for (_, idxs) in &exists_groups {
            let crate::ddd::repository_emitter::FinderBinding::Child(child) = &bindings[idxs[0]]
            else {
                continue;
            };
            let alias = if child.intermediate.is_some() {
                "_gc"
            } else {
                "_child"
            };
            let preds = idxs
                .iter()
                .map(|i| {
                    let param = &finder.params[*i];
                    let crate::ddd::repository_emitter::FinderBinding::Child(c) = &bindings[*i]
                    else {
                        return String::new();
                    };
                    if crate::ddd::repository_emitter::finder_param_binds_as_text(&param.rust_type)
                    {
                        format!(
                            "{alias}.\"{}\"::text = :{}::text",
                            c.pg_column_name, param.name
                        )
                    } else {
                        format!("{alias}.\"{}\" = :{}", c.pg_column_name, param.name)
                    }
                })
                .collect::<Vec<_>>()
                .join(" AND ");
            clauses.push(match &child.intermediate {
                None => format!(
                    "EXISTS (SELECT 1 FROM \"{}\".\"{}\" _child WHERE _child.\"{}\" = {table}.\"id\" AND {preds})",
                    child.sql_schema,
                    child.sql_table_name,
                    child.parent_fk_column,
                    table = table,
                    preds = preds
                ),
                Some(ij) => format!(
                    "EXISTS (SELECT 1 FROM \"{}\".\"{}\" _intermediate WHERE _intermediate.\"{}\" = {table}.\"id\" AND EXISTS (SELECT 1 FROM \"{}\".\"{}\" _gc WHERE _gc.\"{}\" = _intermediate.\"id\" AND {preds}))",
                    ij.sql_schema,
                    ij.sql_table_name,
                    ij.parent_fk_column,
                    child.sql_schema,
                    child.sql_table_name,
                    child.parent_fk_column,
                    table = table,
                    preds = preds
                ),
            });
        }
        // The declared signature carries no include_deleted parameter —
        // soft-deleted rows always stay invisible to design finders
        // (TRUE since #788: the marker derives from the auditable decision).
        if let Some(sd) = soft_delete_col {
            clauses.push(sd.sql_live(&format!("\"{}\"", sd.column)));
        }
        sql.push_str(&format!(
            "--! {fn_name} ({params}) : ({hints})\n\
             --- Design finder `{author}` (declared in the .ddd design): equality query.\n\
             SELECT {cols}\n\
             FROM {table}\n\
             WHERE {};\n\n",
            clauses.join("\n    AND "),
            fn_name = design_finder_query_name(finder, entity_name),
            params = finder
                .params
                .iter()
                .map(|p| {
                    // `?` marks the header param nullable — cornucopia binds
                    // Option<T> for it. Every findByExample parameter binds
                    // as Option (the None-filters idiom); other finders bind
                    // their declared type directly.
                    if example || p.rust_type.starts_with("Option<") {
                        format!("{}?", p.name)
                    } else {
                        p.name.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(", "),
            author = finder.name,
        ));
    }
}

/// One annotated query per DD9 `query`-carrying design operation (issue
/// #659): the predicate renders parameterized (named binds, in first-
/// occurrence order), the sort keys become the ORDER BY (with the identity
/// tiebreaker), and a declared `page` appends `LIMIT`/`OFFSET` binds.
///
/// The header parameter list is the bind order the adapter passes to
/// `bind(…)`: predicate binds first, then `limit`/`offset`.
#[allow(clippy::too_many_arguments)]
fn write_design_query_sql(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    finder: &crate::ddd::design::DesignFinder,
    plan: &crate::ddd::repository_query::QueryPlan,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    cols: &str,
    hints: &str,
) {
    let rendered = crate::ddd::repository_query::render_sql(plan, &finder.params);
    let mut clauses = vec![rendered.predicate.clone()];
    if let Some(sd) = soft_delete_col {
        clauses.push(sd.sql_live(&format!("\"{}\"", sd.column)));
    }
    let mut header_params: Vec<String> = rendered.args.iter().map(|arg| arg.name.clone()).collect();
    if plan.has_page() {
        header_params.push(crate::ddd::repository_query::PAGE_SIZE_BIND.to_string());
        header_params.push(crate::ddd::repository_query::PAGE_OFFSET_BIND.to_string());
    }
    let mut statement = format!(
        "--! {fn_name} ({params}) : ({hints})\n\
         --- Design query `{author}` (declared in the .ddd design): typed predicate, \
         parameterized.\n\
         SELECT {cols}\n\
         FROM {table}\n\
         WHERE {where_clause}\n\
         ORDER BY {order_by}\n",
        fn_name = design_finder_query_name(finder, entity_name),
        params = header_params.join(", "),
        author = finder.name,
        where_clause = clauses.join("\n    AND "),
        order_by = rendered.order_by,
    );
    if plan.has_page() {
        statement.push_str(&format!(
            "LIMIT :{} OFFSET :{}\n",
            crate::ddd::repository_query::PAGE_SIZE_BIND,
            crate::ddd::repository_query::PAGE_OFFSET_BIND
        ));
    }
    statement.push_str(";\n\n");
    sql.push_str(&statement);
}

/// The cornucopia query function name for a design finder:
/// `{method_name}_{entity_snake}` (e.g. `find_by_title_book`).
fn design_finder_query_name(
    finder: &crate::ddd::design::DesignFinder,
    entity_name: &str,
) -> String {
    format!("{}_{}", finder.method_name, entity_name)
}

pub(crate) fn write_list_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    row_cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
    tree: &EntityTree,
) {
    let tail = RowTail::of(tree);
    let cols = row_col_list(row_cols, pg_types, tail);
    let hints = row_hints(row_cols, tail);
    // Issue #999: filters are optional parameters of the list AND the count,
    // so paging and `total` describe the filtered set.
    let filters = super::cornucopia_list_filters::list_filter_params(tree);
    let annotations = super::cornucopia_list_filters::param_annotations(&filters);
    let list_params = annotations
        .iter()
        .cloned()
        .chain(["offset".to_string(), "page_size".to_string()])
        .collect::<Vec<_>>()
        .join(", ");
    let count_params = if annotations.is_empty() {
        String::new()
    } else {
        format!(" ({})", annotations.join(", "))
    };

    // Rows of one transaction share `created_at`, so `id` ends the order:
    // without it tied rows repeat on or vanish from pages (issue #1144).
    for (suffix, include_deleted) in [("", false), ("_including_deleted", true)] {
        let marker = if include_deleted {
            None
        } else {
            soft_delete_col
        };
        let where_clause = super::cornucopia_list_filters::list_where_clause(marker, &filters);
        sql.push_str(&format!(
            "--! list_{entity_name}{suffix} ({list_params}) : ({hints})\n\
             --- List {entity_name} records.\n\
             SELECT {cols}\n\
             FROM {table}{where_clause}\n\
             ORDER BY \"created_at\" DESC, \"id\" DESC\n\
             LIMIT :page_size OFFSET :offset;\n\n",
        ));
        sql.push_str(&format!(
            "--! count_{entity_name}{suffix}{count_params} : (count)\n\
             --- Count of {entity_name} records.\n\
             SELECT COUNT(*) AS \"count\"\n\
             FROM {table}{where_clause};\n\n",
        ));
    }
}

/// `list_{e}_sorted`: the list ordered by one of `columns`, chosen at run
/// time by `:sort` (a `?sort=` key) and `:descending`.
///
/// A static statement cannot take a column name, so each column has an
/// ascending and a descending `CASE` term; the terms of the other columns
/// are NULL for every row and order nothing. `id` ends the order, as on
/// SeaORM (`emit_sort_ordering`). Nothing is emitted without columns.
pub(crate) fn write_sorted_list_query(
    sql: &mut String,
    tree: &EntityTree,
    pg_types: &std::collections::HashMap<String, String>,
    columns: &[crate::ddd::repository_emitter::UxSortColumn],
) {
    if columns.is_empty() {
        return;
    }
    let table = format!("\"{}\".\"{}\"", tree.schema_name, tree.table_name);
    let entity_name = snake_name(tree);
    let row_cols: Vec<&TreeColumn> = tree
        .direct_columns
        .iter()
        .filter(|c| !c.is_composite_range || c.range_bounds.is_some())
        .collect();
    let tail = RowTail::of(tree);
    let cols = row_col_list(&row_cols, pg_types, tail);
    let hints = row_hints(&row_cols, tail);
    let filters = super::cornucopia_list_filters::list_filter_params(tree);
    let mut params = super::cornucopia_list_filters::param_annotations(&filters);
    let mut where_clause = super::cornucopia_list_filters::list_where_clause(None, &filters);
    if let Some(marker) = tree.soft_delete() {
        where_clause.push_str(if where_clause.is_empty() {
            "\n  WHERE "
        } else {
            "\n    AND "
        });
        where_clause.push_str(&format!(
            "(:include_deleted::bool OR {})",
            marker.sql_live(&format!("\"{}\"", marker.column))
        ));
        params.push("include_deleted".to_string());
    }
    params.extend(["sort", "descending", "page_size", "offset"].map(String::from));
    let terms: String = columns
        .iter()
        .map(|col| {
            let value = match col.range_bound {
                Some(bound) => format!("{bound}(\"{}\")", col.column),
                None => format!("\"{}\"", col.column),
            };
            let key = &col.key;
            format!(
                "    CASE WHEN :sort::text = '{key}' AND NOT :descending::bool THEN {value} END ASC,\n\
                 \x20   CASE WHEN :sort::text = '{key}' AND :descending::bool THEN {value} END DESC,\n"
            )
        })
        .collect();
    sql.push_str(&format!(
        "--! list_{entity_name}_sorted ({params}) : ({hints})\n\
         --- List {entity_name} records ordered by one sortable column.\n\
         SELECT {cols}\n\
         FROM {table}{where_clause}\n\
         ORDER BY\n{terms}    \"id\" ASC\n\
         LIMIT :page_size OFFSET :offset;\n\n",
        params = params.join(", "),
    ));
}

#[allow(clippy::too_many_arguments)]
fn write_get_scoped_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    row_cols: &[&TreeColumn],
    parent_fk: &str,
    pg_types: &std::collections::HashMap<String, String>,
    tail: RowTail,
) {
    let cols = row_col_list(row_cols, pg_types, tail);
    let hints = row_hints(row_cols, tail);

    for (suffix, include_deleted) in [("", false), ("_including_deleted", true)] {
        let mut clauses = vec![
            "\"id\" = :id".to_string(),
            format!("\"{parent_fk}\" = :parent_id"),
        ];
        if !include_deleted && let Some(sd) = soft_delete_col {
            clauses.push(sd.sql_live(&format!("\"{}\"", sd.column)));
        }
        sql.push_str(&format!(
            "--! get_{entity_name}_scoped{suffix} (id, parent_id) : ({hints})\n\
             --- Get a single {entity_name} by ID, scoped to its parent.\n\
             SELECT {cols}\n\
             FROM {table}\n\
             WHERE {};\n\n",
            clauses.join("\n    AND "),
        ));
    }
}

fn write_get_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    row_cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
    tail: RowTail,
) {
    let cols = row_col_list(row_cols, pg_types, tail);
    let hints = row_hints(row_cols, tail);

    for (suffix, include_deleted) in [("", false), ("_including_deleted", true)] {
        let mut clauses = vec!["\"id\" = :id".to_string()];
        if !include_deleted && let Some(sd) = soft_delete_col {
            clauses.push(sd.sql_live(&format!("\"{}\"", sd.column)));
        }
        sql.push_str(&format!(
            "--! get_{entity_name}{suffix} (id) : ({hints})\n\
             --- Get a single {entity_name} by ID.\n\
             SELECT {cols}\n\
             FROM {table}\n\
             WHERE {};\n\n",
            clauses.join("\n    AND "),
        ));
    }
}

// ── `?include=` hydration queries (issue #781 P1) ─────────────────────

/// Generation-time facts for one cornucopia include query.
///
/// Plain data (no tree walk) so the SQL shape is unit-testable without a
/// graph: the emitters build it from the resolved include path + the target's
/// `EntityTree`, and the KATs build it by hand.
struct IncludeQueryFacts<'a> {
    /// The dot-notation alias exactly as the request spells it (the query
    /// function name is derived from it).
    alias: &'a str,
    /// The shape the SQL/adapter/query planes implement for this path (the
    /// SAME classifier the handler reads).
    shape: crate::api::include_plan::CornucopiaIncludeShape,
    /// FK column ON THE SOURCE table referencing the target (`person_id`).
    /// Read only by the scalar shape.
    fk_column: &'a str,
    /// FK column ON THE TARGET table referencing the source (`customer_id`).
    /// Read only by the array shape — it is the predicate of both queries and
    /// the selected group key of the batch query.
    reverse_fk_column: &'a str,
    /// Whether the reverse FK is a REQUIRED genuine `EntityReference`. It
    /// decides the batch key's nullability hint: required ⇒ `source_id`
    /// (a plain `Uuid` row field), optional ⇒ `source_id?` (`Option<Uuid>`),
    /// which is what the adapter's group-key arm matches.
    reverse_fk_is_required: bool,
    /// The target entity's tree (columns, table, soft delete).
    target: &'a EntityTree,
    /// Column → PG type for the target's casts.
    target_pg_types: &'a std::collections::HashMap<String, String>,
    /// The LEAF entity's tree for a one-hop dot path (`customer.org` → the
    /// `organization` tree). `None` for every single-segment shape.
    leaf: Option<&'a EntityTree>,
    /// FK column ON the intermediate (`target`) table referencing the leaf
    /// (`org_id` on `customer`). Read only by the dot shape.
    leaf_fk_column: &'a str,
    /// Column → PG type for the leaf's casts (dot shape only).
    leaf_pg_types: Option<&'a std::collections::HashMap<String, String>>,
}

/// Append one `include_*` query pair per implemented include path.
///
/// Resolution goes through the SAME gate the handler uses
/// ([`crate::api::include_path::resolve_include_paths_for_entity`]) and the
/// SAME per-path verdict ([`crate::api::include_plan::IncludeSupport`]), so the
/// emitted SQL surface cannot advertise a path the handler refuses.
async fn render_include_queries(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    domain: &str,
    schema_title: &str,
    tree: &EntityTree,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
) -> String {
    let entity_cfg = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(schema_title));
    let paths = crate::api::include_path::resolve_include_paths_for_entity(
        db,
        config,
        domain,
        schema_title,
        entity_cfg,
        project.is_workers_topology(),
    )
    .await
    .unwrap_or_default();
    let support = crate::api::include_plan::include_support_for(project);

    let mut sql = String::new();
    // Aliases whose single-segment pair is emitted in this file. A dot path
    // reuses its first hop's scalar query for the GET existence probe; when
    // that path is NOT modelled on its own, the pair is emitted here under the
    // first hop's module alias, so the adapter's call always resolves.
    let mut emitted_aliases: std::collections::HashSet<String> = support
        .supported_paths(&paths)
        .iter()
        .filter(|path| path.segments.len() == 1)
        .map(|path| path.alias.clone())
        .collect();

    for path in support.supported_paths(&paths) {
        let Some(seg) = path.segments.first() else {
            continue;
        };
        // The SAME classifier the handler reads: only an implemented shape
        // emits SQL (a refusal here is defensive — `supported_paths` already
        // filtered on it).
        let Ok(shape) = crate::api::include_plan::CornucopiaIncludeShape::classify(path) else {
            continue;
        };
        // A shape the plane implements always resolves its target tree; a
        // miss is a graph inconsistency, not a generation decision — skip it
        // (the handler's per-path verdict stays authoritative).
        let Ok(target) = RepositoryImplEmitter
            .query_entity_tree(db, &seg.schema_title, &seg.domain, config, None)
            .await
        else {
            continue;
        };
        let Ok(target_pg_types) =
            pg_types_for_entity(db, config, parent_candidates, seg, domain).await
        else {
            continue;
        };

        if shape == crate::api::include_plan::CornucopiaIncludeShape::Dot {
            // (a) The first hop's query pair, when no standalone single-segment
            // path already emits it under the same alias. The GET adapter
            // probes the intermediate row through the SINGLE query (a target
            // miss is `Ok(None)`); the batch query seeds the LIST map with
            // every source that HAS a target, matching the SeaORM dot batch's
            // "present combos only" contract.
            if emitted_aliases.insert(seg.module_name.clone()) {
                let facts = IncludeQueryFacts {
                    alias: &seg.module_name,
                    shape: crate::api::include_plan::CornucopiaIncludeShape::SingleScalar,
                    fk_column: &seg.fk_column,
                    reverse_fk_column: &seg.reverse_fk_column,
                    reverse_fk_is_required: seg.reverse_fk_is_required,
                    target: &target,
                    target_pg_types: &target_pg_types,
                    leaf: None,
                    leaf_fk_column: "",
                    leaf_pg_types: None,
                };
                sql.push_str(&render_include_sql(tree, &facts));
            }
            // (b) The leaf hop, addressed through the intermediate's FK.
            let leaf_seg = &path.segments[1];
            let Ok(leaf) = RepositoryImplEmitter
                .query_entity_tree(db, &leaf_seg.schema_title, &leaf_seg.domain, config, None)
                .await
            else {
                continue;
            };
            let Ok(leaf_pg_types) =
                pg_types_for_entity(db, config, parent_candidates, leaf_seg, domain).await
            else {
                continue;
            };
            let facts = IncludeQueryFacts {
                alias: &path.alias,
                shape,
                fk_column: &seg.fk_column,
                reverse_fk_column: &seg.reverse_fk_column,
                reverse_fk_is_required: seg.reverse_fk_is_required,
                target: &target,
                target_pg_types: &target_pg_types,
                leaf: Some(&leaf),
                leaf_fk_column: &leaf_seg.fk_column,
                leaf_pg_types: Some(&leaf_pg_types),
            };
            sql.push_str(&render_include_sql(tree, &facts));
            continue;
        }

        let facts = IncludeQueryFacts {
            alias: &path.alias,
            shape,
            fk_column: &seg.fk_column,
            reverse_fk_column: &seg.reverse_fk_column,
            reverse_fk_is_required: seg.reverse_fk_is_required,
            target: &target,
            target_pg_types: &target_pg_types,
            leaf: None,
            leaf_fk_column: "",
            leaf_pg_types: None,
        };
        sql.push_str(&render_include_sql(tree, &facts));
    }
    sql
}

/// Column → PG type for one entity (the text-cast decision input).
async fn pg_types_for_entity(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
    seg: &crate::api::include_path::IncludeSegment,
    _domain: &str,
) -> std::result::Result<std::collections::HashMap<String, String>, crate::error::Error> {
    let entity_ir = build_persistence_entity(
        db,
        &seg.schema_title,
        &seg.domain,
        config,
        parent_candidates,
    )
    .await?;
    Ok(entity_ir
        .columns
        .iter()
        .map(|c| (c.column_name.clone(), c.pg_type()))
        .collect())
}

/// Render the two annotated queries for one implemented include path.
///
/// **Single scalar** (`include_{alias}_for_{source} (source_id)`): the target
/// row addressed through the SOURCE's own FK column. The FK is read by a
/// correlated subquery rather than a JOIN so the SELECT list stays the plain
/// unqualified `row_col_list` every other query uses (a JOIN makes `"id"`
/// ambiguous), and so RLS applies to the source row as well: a tenant who
/// cannot see the source sees no include.
///
/// **Batch scalar** (`include_{alias}_batch_for_{source} (source_ids)`): one
/// row per (source, target) pair, keyed by `source_id`, so the adapter can
/// build the provider-identical `HashMap<Uuid, Option<{Target}Response>>` the
/// LIST envelope serializes. The inner derived table carries the source id +
/// FK under distinct names, so the target column list is unambiguous.
///
/// **Single array** (`include_{alias}_for_{source}` same signature): every
/// TARGET row whose reverse FK points at the source — the one-to-many shape.
/// No JOIN: the target table alone carries both the predicate column and the
/// selected columns, so the plain `row_col_list` renderer applies verbatim.
///
/// **Batch array** (`…_batch_for_…`): the same rows for many sources in one
/// query, with the reverse FK selected FIRST under the fixed alias
/// `"source_id"` so the adapter groups without depending on the target's
/// column list carrying the FK under its DTO field name (a config-declared
/// child's `parent_ref` column need not appear in the child's schema
/// properties). The annotation's `source_id`/`source_id?` hint is the row
/// type's nullability source — it mirrors `reverse_fk_is_required`, which is
/// exactly the split the adapter's group-key arm matches. Rows whose FK is
/// NULL never match `= ANY(...)`, so the optional arm's `None` is
/// unreachable-by-construction (but required by the type).
///
/// Soft-delete: the TARGET's auditable decision filters in both queries
/// (`include_soft_delete_marker`, issue #784 — the read plane's own
/// predicate, from the one `EntityLifecycle` source, #786), matching the
/// SeaORM include fetch. There is no
/// per-include `include_deleted` request parameter; a relation of a
/// soft-deleted source still hydrates, because the `include_deleted`
/// decision belongs to the CRUD read that produced the source row.
fn render_include_sql(tree: &EntityTree, facts: &IncludeQueryFacts<'_>) -> String {
    let src_table = format!("\"{}\".\"{}\"", tree.schema_name, tree.table_name);
    let target = facts.target;
    let target_table = format!("\"{}\".\"{}\"", target.schema_name, target.table_name);
    let source = &tree.table_name;
    let alias = facts.alias;
    let alias_snake = facts.alias.replace('.', "_");

    let row_cols: Vec<&TreeColumn> = target
        .direct_columns
        .iter()
        .filter(|c| !c.is_composite_range || c.range_bounds.is_some())
        .collect();
    let cols = row_col_list(&row_cols, facts.target_pg_types, RowTail::of(target));
    let hints = row_hints(&row_cols, RowTail::of(target));
    let soft_delete = include_soft_delete_marker(target);
    let soft_delete = soft_delete.as_ref();

    match facts.shape {
        crate::api::include_plan::CornucopiaIncludeShape::SingleArray => {
            let reverse_fk = facts.reverse_fk_column;
            // `AND` joins the reverse-FK predicate on both queries.
            let single_soft = soft_delete
                .map(|sd| format!("\n  AND {}", sd.sql_live(&format!("\"{}\"", sd.column))))
                .unwrap_or_default();
            let batch_soft = soft_delete
                .map(|sd| format!("\n  AND {}", sd.sql_live(&format!("\"{}\"", sd.column))))
                .unwrap_or_default();
            let mut sql = String::new();
            sql.push_str(&format!(
                "--! include_{alias_snake}_for_{source} (source_id) : ({hints})\n\
                 --- Eager-load the `{alias}` collection for one {source} row through the \
                 target's reverse FK (issue #781 P1).\n\
                 SELECT {cols}\n\
                 FROM {target_table}\n\
                 WHERE \"{reverse_fk}\" = :source_id{single_soft};\n\n",
            ));
            // The hint is the row type's nullability source: a required FK is a
            // plain `Uuid`, a nullable one an `Option<Uuid>` — the same split
            // the adapter's group-key arm consumes.
            let key_hint = if facts.reverse_fk_is_required {
                "source_id"
            } else {
                "source_id?"
            };
            sql.push_str(&format!(
                "--! include_{alias_snake}_batch_for_{source} (source_ids) : ({key_hint}, {hints})\n\
                 --- Eager-load the `{alias}` collection for many {source} rows, grouped by the \
                 target's reverse FK (issue #781 P1).\n\
                 SELECT \"{reverse_fk}\" AS \"source_id\", {cols}\n\
                 FROM {target_table}\n\
                 WHERE \"{reverse_fk}\" = ANY(:source_ids::uuid[]){batch_soft};\n\n",
            ));
            return sql;
        }
        crate::api::include_plan::CornucopiaIncludeShape::Dot => {
            let Some(leaf) = facts.leaf else {
                return String::new();
            };
            let fk = facts.fk_column;
            let leaf_fk = facts.leaf_fk_column;
            let inter_table = target_table;
            let leaf_table = format!("\"{}\".\"{}\"", leaf.schema_name, leaf.table_name);
            let empty_pg_types = std::collections::HashMap::new();
            let leaf_pg_types = facts.leaf_pg_types.unwrap_or(&empty_pg_types);
            let leaf_cols: Vec<&TreeColumn> = leaf
                .direct_columns
                .iter()
                .filter(|c| !c.is_composite_range || c.range_bounds.is_some())
                .collect();
            let cols = prefixed_row_col_list("l", &leaf_cols, leaf_pg_types, RowTail::of(leaf));
            let hints = row_hints(&leaf_cols, RowTail::of(leaf));
            // Both hops' soft-delete markers apply (issue #784, derived from
            // the read plane's auditable decision — one derivation for both
            // providers): the intermediate row must be visible (the GET
            // probe's target fetch already filters it, but the leaf query
            // must not resurrect a deleted intermediate), and the leaf
            // itself is filtered like every other read.
            let mut marker_conds: Vec<String> = Vec::new();
            if let Some(sd) = include_soft_delete_marker(target) {
                marker_conds.push(sd.sql_live(&format!("\"i\".\"{}\"", sd.column)));
            }
            if let Some(sd) = include_soft_delete_marker(leaf) {
                marker_conds.push(sd.sql_live(&format!("\"l\".\"{}\"", sd.column)));
            }
            let single_markers: String = marker_conds
                .iter()
                .map(|cond| format!("\n  AND {cond}"))
                .collect();
            let batch_where = if marker_conds.is_empty() {
                String::new()
            } else {
                format!("\nWHERE {}", marker_conds.join("\n  AND "))
            };
            let mut sql = String::new();
            sql.push_str(&format!(
                "--! include_{alias_snake}_for_{source} (source_id) : ({hints})\n\
                 --- Eager-load `{alias}` (the `{leaf_alias}` hop of the `{inter}` intermediate) for one {source} row through the intermediate's own FK (issue #781 P1).\n\
                 SELECT {cols}\n\
                 FROM {leaf_table} AS \"l\"\n\
                 JOIN {inter_table} AS \"i\" ON \"i\".\"{leaf_fk}\" = \"l\".\"id\"\n\
                 WHERE \"i\".\"id\" = (SELECT \"{fk}\" FROM {src_table} WHERE \"id\" = :source_id){single_markers}\n\
                 LIMIT 1;\n\n",
                leaf_alias = leaf.table_name,
                inter = target.table_name,
            ));
            sql.push_str(&format!(
                "--! include_{alias_snake}_batch_for_{source} (source_ids) : (source_id, {hints})\n\
                 --- Eager-load `{alias}` for many {source} rows, keyed by source id (issue #781 P1).\n\
                 SELECT \"src\".\"source_id\" AS \"source_id\", {cols}\n\
                 FROM (\n\
                 \x20   SELECT \"id\" AS \"source_id\", \"{fk}\" AS \"target_id\"\n\
                 \x20   FROM {src_table}\n\
                 \x20   WHERE \"id\" = ANY(:source_ids::uuid[])\n\
                 ) AS \"src\"\n\
                 JOIN {inter_table} AS \"i\" ON \"i\".\"id\" = \"src\".\"target_id\"\n\
                 JOIN {leaf_table} AS \"l\" ON \"l\".\"id\" = \"i\".\"{leaf_fk}\"{batch_where};\n\n",
            ));
            return sql;
        }
        crate::api::include_plan::CornucopiaIncludeShape::SingleScalar => {}
    }

    let fk = facts.fk_column;
    let batch_cols =
        prefixed_row_col_list("t", &row_cols, facts.target_pg_types, RowTail::of(target));
    let single_soft = soft_delete
        .map(|sd| format!("\n  AND {}", sd.sql_live(&format!("\"{}\"", sd.column))))
        .unwrap_or_default();
    let batch_soft = soft_delete
        .map(|sd| {
            format!(
                "\nWHERE {}",
                sd.sql_live(&format!("\"t\".\"{}\"", sd.column))
            )
        })
        .unwrap_or_default();

    let mut sql = String::new();
    sql.push_str(&format!(
        "--! include_{alias_snake}_for_{source} (source_id) : ({hints})\n\
         --- Eager-load `{alias}` for one {source} row through its own FK (issue #781 P1).\n\
         SELECT {cols}\n\
         FROM {target_table}\n\
         WHERE \"id\" = (SELECT \"{fk}\" FROM {src_table} WHERE \"id\" = :source_id){single_soft}\n\
         LIMIT 1;\n\n",
    ));
    sql.push_str(&format!(
        "--! include_{alias_snake}_batch_for_{source} (source_ids) : (source_id, {hints})\n\
         --- Eager-load `{alias}` for many {source} rows, keyed by source id (issue #781 P1).\n\
         SELECT \"src\".\"source_id\" AS \"source_id\", {batch_cols}\n\
         FROM (\n\
         \x20   SELECT \"id\" AS \"source_id\", \"{fk}\" AS \"target_id\"\n\
         \x20   FROM {src_table}\n\
         \x20   WHERE \"id\" = ANY(:source_ids::uuid[])\n\
         ) AS \"src\"\n\
         JOIN {target_table} AS \"t\" ON \"t\".\"id\" = \"src\".\"target_id\"{batch_soft};\n\n",
    ));
    sql
}

/// `row_col_list` with every column qualified by the JOIN alias — needed when
/// the FROM clause carries more than one table (the batch include query).
fn prefixed_row_col_list(
    prefix: &str,
    cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
    tail: RowTail,
) -> String {
    let mut names: Vec<String> = vec![format!("\"{prefix}\".\"id\"")];
    for c in cols {
        names.push(select_col_prefixed(
            prefix,
            c.field_name.trim_start_matches("r#"),
            c,
            pg_types,
        ));
    }
    names.push(format!("\"{prefix}\".\"created_at\""));
    if !tail.append_only {
        names.push(format!("\"{prefix}\".\"updated_at\""));
    }
    if tail.lock_version {
        names.push(format!(
            "\"{prefix}\".\"{}\"",
            crate::lifecycle::LOCK_VERSION_COLUMN
        ));
    }
    names.join(", ")
}

/// [`select_col`] qualified by a table alias.
fn select_col_prefixed(
    prefix: &str,
    field_name: &str,
    c: &TreeColumn,
    pg_types: &std::collections::HashMap<String, String>,
) -> String {
    let expr = if needs_text_cast(c, pg_types) {
        format!("\"{prefix}\".\"{}\"::text", c.pg_column_name)
    } else {
        format!("\"{prefix}\".\"{}\"", c.pg_column_name)
    };
    if c.pg_column_name == field_name {
        expr
    } else {
        format!("{expr} AS \"{field_name}\"")
    }
}

/// Whether the create writes `col` from the request. A composite range is
/// written once its bounds resolve: the adapter binds the codec's literal
/// (issue #1053). The update rebuilds it separately
/// ([`range_bound_set_clause`]).
fn is_writable_col(col: &TreeColumn) -> bool {
    !col.is_workflow_managed
        && !col.is_media
        && (!col.is_composite_range || col.range_bounds.is_some())
}

/// The update's SET clause for a composite range (issue #1053): the column
/// is rebuilt from the request bounds, a bound the request leaves out
/// keeping its stored value. The bound params bind as text, like every
/// update param.
fn range_bound_set_clause(tree: &EntityTree, col: &TreeColumn) -> Option<(String, Vec<String>)> {
    let b = col.range_bounds.as_ref()?;
    let c = &col.pg_column_name;
    let (range, elem) = (&b.pg_range, &b.element_type);
    // Per bound, in first-occurrence order: the value, then — for a
    // clearable bound (issue #1056) — its `_clear` flag. A clear flag opens
    // that side of the range; an absent bound keeps the stored one.
    let mut keep = Vec::new();
    let mut params = Vec::new();
    let mut bound_sql = Vec::new();
    for (field, stored) in [(&b.start, "lower"), (&b.end, "upper")] {
        let name = &field.dto_field;
        keep.push(format!(":{name}::text IS NULL"));
        params.push(format!("{name}?"));
        if tree.clearable_fields.contains(name) {
            keep.push(format!("NOT :{name}_clear::boolean"));
            params.push(format!("{name}_clear"));
            bound_sql.push(format!(
                "COALESCE(:{name}::text::{elem}, CASE WHEN :{name}_clear::boolean THEN NULL ELSE {stored}(\"{c}\") END)"
            ));
        } else {
            bound_sql.push(format!(
                "COALESCE(:{name}::text::{elem}, {stored}(\"{c}\"))"
            ));
        }
    }
    Some((
        format!(
            "\"{c}\" = CASE WHEN {keep} THEN \"{c}\" \
             ELSE {range}({start}, \
             {end}, '[)') END",
            keep = keep.join(" AND "),
            start = bound_sql[0],
            end = bound_sql[1],
        ),
        params,
    ))
}
fn param_name(col: &TreeColumn) -> String {
    col.field_name.trim_start_matches("r#").to_string()
}

/// Annotation param name with the cornucopia `?` nullable marker.
fn param_sig(col: &TreeColumn) -> String {
    if col.is_nullable {
        format!("{}?", param_name(col))
    } else {
        param_name(col)
    }
}

fn write_create_query(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    tree: &EntityTree,
    pg_types: &std::collections::HashMap<String, String>,
    successor: bool,
) {
    // `create_successor_{e}` (issue #284) is the create query plus the
    // lineage pointer, bound from the trailing `:predecessor_id` param.
    let fn_name = if successor {
        format!("create_successor_{entity_name}")
    } else {
        format!("create_{entity_name}")
    };
    // The parent FK column (when present in direct_columns) is bound from the
    // path parameter as a trailing :parent_id — keep it out of the DTO-driven
    // column list.
    let writable: Vec<&TreeColumn> = tree
        .direct_columns
        .iter()
        .filter(|c| is_writable_col(c))
        .filter(|c| {
            !tree
                .parent_ref
                .as_ref()
                .is_some_and(|pr| c.pg_column_name.eq_ignore_ascii_case(pr))
        })
        .collect();

    if writable.is_empty() && !successor {
        // Entities whose data lives entirely in child tables (or system-managed
        // columns) still need a create query — Postgres fills the defaults.
        sql.push_str(&format!(
            "--! {fn_name} : (id)\n\
             --- Create a new {entity_name} (defaults only).\n\
             INSERT INTO {table} DEFAULT VALUES\n\
             RETURNING \"id\";\n\n",
        ));
        return;
    }

    let mut insert_cols: Vec<String> = writable
        .iter()
        .map(|c| format!("\"{}\"", c.pg_column_name))
        .collect();
    let mut insert_params: Vec<String> = writable
        .iter()
        .map(|c| {
            if c.is_structured_wrapper || is_array_col(c) {
                format!(":{}", param_name(c))
            } else {
                format!(":{}::text::{}", param_name(c), pg_cast_for(c, pg_types))
            }
        })
        .collect();
    let mut param_defs: Vec<String> = writable.iter().map(|c| param_sig(c)).collect();
    // Child entities: the parent FK column is not part of the DTO — bind it
    // from the path parameter via a trailing :parent_id param.
    if let Some(ref parent_fk) = tree.parent_ref {
        insert_cols.push(format!("\"{parent_fk}\""));
        insert_params.push(":parent_id".to_string());
        param_defs.push("parent_id".to_string());
    }
    if successor {
        let predecessor = crate::lineage::PREDECESSOR_COLUMN;
        insert_cols.push(format!("\"{predecessor}\""));
        insert_params.push(format!(":{predecessor}"));
        param_defs.push(predecessor.to_string());
    }

    sql.push_str(&format!(
        "--! {fn_name} ({}) : (id)\n\
         --- Create a new {entity_name}{}.\n\
         INSERT INTO {table} ({})\n\
         VALUES ({})\n\
         RETURNING \"id\";\n\n",
        param_defs.join(", "),
        if successor {
            " as a successor snapshot (append-only lineage)"
        } else {
            ""
        },
        insert_cols.join(", "),
        insert_params.join(", "),
    ));
}

fn write_update_query(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    tree: &EntityTree,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    pg_types: &std::collections::HashMap<String, String>,
) {
    let updatable: Vec<&TreeColumn> = tree
        .direct_columns
        .iter()
        .filter(|c| is_writable_col(c) && !c.is_composite_range)
        .collect();
    let range_updates: Vec<(String, Vec<String>)> = tree
        .direct_columns
        .iter()
        .filter_map(|c| range_bound_set_clause(tree, c))
        .collect();

    // Append-only entities (#284) have no UPDATE path — the repository never
    // calls update for them, so no query is emitted (the table carries no
    // updated_at column to no-op-touch either).
    if tree.append_only {
        return;
    }

    if updatable.is_empty() && range_updates.is_empty() {
        sql.push_str(&format!(
            "--! update_{entity_name} (id)\n\
             --- No-op update for {entity_name}.\n\
             UPDATE {table}\n\
             SET \"updated_at\" = \"updated_at\"\n\
             WHERE \"id\" = :id;\n\n",
        ));
        return;
    }

    let set_clauses = updatable
        .iter()
        .map(|c| {
            // Issue #1056: a clearable column's `_clear` flag stores NULL
            // when the request sends `null`; an absent key keeps the value.
            if tree.is_clearable(c) {
                let value = if c.is_structured_wrapper {
                    format!(":{}", param_name(c))
                } else {
                    format!(":{}::text::{}", param_name(c), pg_cast_for(c, pg_types))
                };
                return format!(
                    "\"{col}\" = COALESCE({value}, CASE WHEN :{p}_clear::boolean THEN NULL ELSE \"{col}\" END)",
                    col = c.pg_column_name,
                    p = param_name(c),
                );
            }
            if c.is_structured_wrapper || is_array_col(c) {
                format!(
                    "\"{}\" = COALESCE(:{}, \"{}\")",
                    c.pg_column_name,
                    param_name(c),
                    c.pg_column_name
                )
            } else {
                format!(
                    "\"{}\" = COALESCE(:{}::text::{}, \"{}\")",
                    c.pg_column_name,
                    param_name(c),
                    pg_cast_for(c, pg_types),
                    c.pg_column_name
                )
            }
        })
        .chain(range_updates.iter().map(|(clause, _)| clause.clone()))
        .collect::<Vec<_>>()
        .join(",\n    ");

    let mut params = vec!["id".to_string()];
    for c in &updatable {
        // Update DTO fields are all Option<T> — mark every param nullable so
        // Option binds compile and NULL keeps existing values via COALESCE.
        params.push(format!("{}?", param_name(c)));
        if tree.is_clearable(c) {
            params.push(format!("{}_clear", param_name(c)));
        }
    }
    for (_, bound_params) in &range_updates {
        params.extend(bound_params.iter().cloned());
    }

    let mut where_clauses = vec!["\"id\" = :id".to_string()];
    if let Some(sd) = soft_delete_col {
        where_clauses.push(sd.sql_live(&format!("\"{}\"", sd.column)));
    }

    sql.push_str(&format!(
        "--! update_{entity_name} ({})\n\
         --- Update an existing {entity_name}.\n\
         UPDATE {table}\n\
         SET {set_clauses}\n\
         WHERE {};\n\n",
        params.join(", "),
        where_clauses.join("\n  AND "),
    ));
}

fn write_delete_query(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    marker_rust_type: &str,
) {
    let mut where_clauses = vec!["\"id\" = :id".to_string()];
    if let Some(sd) = soft_delete_col {
        where_clauses.push(sd.sql_live(&format!("\"{}\"", sd.column)));
    }
    match soft_delete_col {
        Some(sd) => {
            sql.push_str(&format!(
                "--! delete_{entity_name} (id)\n\
                 --- Soft-delete a {entity_name} by setting the deletion marker.\n\
                 UPDATE {table}\n\
                 SET {}\n\
                 WHERE {};\n\n",
                sd.sql_mark(&format!("\"{}\"", sd.column), marker_rust_type),
                where_clauses.join("\n  AND "),
            ));
        }
        None => {
            sql.push_str(&format!(
                "--! delete_{entity_name} (id)\n\
                 --- Hard-delete a {entity_name}.\n\
                 DELETE FROM {table}\n\
                 WHERE {};\n\n",
                where_clauses.join("\n  AND "),
            ));
        }
    }
}

/// Emit list/insert/delete queries for a child (value-object) table.
fn write_child_queries(
    sql: &mut String,
    schema_name: &str,
    entity_name: &str,
    child: &ChildTableInfo,
) {
    let child_table = format!("\"{}\".\"{}\"", schema_name, child.sql_table_name);
    let fk = &child.parent_fk_column;
    // All child columns participate in the row return (the FK is a real
    // property on the child DTO); only the INSERT excludes it.
    let data_cols: Vec<_> = child.columns.iter().collect();
    // Issue #1059: a soft-deleted contained entity is not read into its root.
    let live = child
        .live_filter
        .as_ref()
        .map_or(String::new(), |l| format!(" AND {l}"));
    // Aliased to the child DTO field names — same contract as `select_col`
    // (hints name struct fields; the returned columns must match them).
    let col_names: Vec<String> = data_cols
        .iter()
        .map(|c| {
            let field = c.field_name.trim_start_matches("r#");
            let expr = if c.pg_cast.is_some()
                || matches!(
                    c.rust_type.as_str(),
                    "String" | "Decimal" | "rust_decimal::Decimal"
                ) {
                // Range/geometry/numeric columns: the DTO holds strings — cast
                // to text so tokio-postgres can deserialize them.
                format!("\"{}\"::text", c.pg_column_name)
            } else {
                format!("\"{}\"", c.pg_column_name)
            };
            if c.pg_column_name == field {
                expr
            } else {
                format!("{expr} AS \"{field}\"")
            }
        })
        .collect();

    if col_names.is_empty() {
        sql.push_str(&format!(
            "--! list_{entity_name}_{child} ({fk}) : (id)\n\
             --- Child rows for {entity_name}.\n\
             SELECT \"id\"\n\
             FROM {table}\n\
             WHERE \"{fk}\" = :{fk}{live};\n\n",
            child = child.sql_table_name,
            table = child_table,
        ));
        // Issue #997: one statement per child table for a whole page of
        // parents (the adapter groups by `batch_parent_id` in memory).
        sql.push_str(&format!(
            "--! list_{entity_name}_{child}_batch (parent_ids) : (id, batch_parent_id)\n\
             --- Child rows for many {entity_name} parents in one round trip.\n\
             SELECT \"id\", \"{fk}\" AS \"batch_parent_id\"\n\
             FROM {table}\n\
             WHERE \"{fk}\" = ANY(:parent_ids::uuid[]){live};\n\n",
            child = child.sql_table_name,
            table = child_table,
        ));
    } else {
        let hints: Vec<String> = data_cols
            .iter()
            .map(|c| {
                let name = c.field_name.trim_start_matches("r#");
                if c.is_nullable {
                    format!("{}?", name)
                } else {
                    name.to_string()
                }
            })
            .collect();
        sql.push_str(&format!(
            "--! list_{entity_name}_{child} ({fk}) : (id, {hints})\n\
             --- Child rows for {entity_name}.\n\
             SELECT \"id\", {cols}\n\
             FROM {table}\n\
             WHERE \"{fk}\" = :{fk}{live};\n\n",
            child = child.sql_table_name,
            hints = hints.join(", "),
            cols = col_names.join(", "),
            table = child_table,
        ));
        // Issue #997: the batched twin — same columns, keyed by parent.
        sql.push_str(&format!(
            "--! list_{entity_name}_{child}_batch (parent_ids) : (id, batch_parent_id, {hints})\n\
             --- Child rows for many {entity_name} parents in one round trip.\n\
             SELECT \"id\", \"{fk}\" AS \"batch_parent_id\", {cols}\n\
             FROM {table}\n\
             WHERE \"{fk}\" = ANY(:parent_ids::uuid[]){live};\n\n",
            child = child.sql_table_name,
            hints = hints.join(", "),
            cols = col_names.join(", "),
            table = child_table,
        ));
    }

    // Insert a child row (id generated by the adapter).
    //
    // Issue #707: a MEDIA reference is written only by the dedicated upload
    // handler — the request DTOs omit it, so the adapter never calls these.
    // Emitting them would ship dead SQL that a future caller could reach for.
    if child.is_media {
        return;
    }
    let mut insert_cols = vec!["\"id\"".to_string(), format!("\"{}\"", fk)];
    let mut insert_vals = vec![":id".to_string(), format!(":{}", fk)];
    let mut param_defs = vec!["id".to_string(), fk.clone()];
    for c in &data_cols {
        if c.pg_column_name == *fk {
            continue;
        }
        insert_cols.push(format!("\"{}\"", c.pg_column_name));
        let pname = c.field_name.trim_start_matches("r#");
        if c.rust_type.starts_with("Vec<") {
            insert_vals.push(format!(":{}", pname));
        } else {
            insert_vals.push(format!(":{}::text::{}", pname, child_pg_cast_for(c)));
        }
        param_defs.push(if c.is_nullable {
            format!("{}?", pname)
        } else {
            pname.to_string()
        });
    }
    sql.push_str(&format!(
        "--! insert_{entity_name}_{child} ({})\n\
         --- Insert a child row for {entity_name}.\n\
         INSERT INTO {table} ({})\n\
         VALUES ({}){on_conflict};\n\n",
        param_defs.join(", "),
        insert_cols.join(", "),
        insert_vals.join(", "),
        // Issue #664: a distinct codelist collection dedupes on write.
        on_conflict = if child.collection.is_distinct() {
            format!(
                "\nON CONFLICT (\"{fk}\", {}) DO NOTHING",
                insert_cols[2..].join(", ")
            )
        } else {
            String::new()
        },
        child = child.sql_table_name,
        table = child_table,
    ));

    // Delete child rows by parent FK (used when replacing children on update).
    sql.push_str(&format!(
        "--! delete_{entity_name}_{child} ({fk})\n\
         --- Delete child rows for {entity_name}.\n\
         DELETE FROM {table}\n\
         WHERE \"{fk}\" = :{fk};\n\n",
        child = child.sql_table_name,
        table = child_table,
    ));

    // Nested grandchildren.
    for grandchild in &child.child_tables {
        write_child_queries(sql, schema_name, entity_name, grandchild);
    }
}

fn write_search_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    fts_language: &str,
) {
    for (suffix, include_deleted) in [("", false), ("_including_deleted", true)] {
        let extra = if !include_deleted {
            soft_delete_col
                .map(|sd| format!(" AND {}", sd.sql_live(&format!("\"{}\"", sd.column))))
                .unwrap_or_default()
        } else {
            String::new()
        };
        sql.push_str(&format!(
            "--! search_{entity_name}{suffix} (q, offset, page_size) : (id)\n\
             --- Full-text search over {entity_name}.\n\
             SELECT \"id\"\n\
             FROM {table}\n\
             WHERE search_tsv @@ websearch_to_tsquery('{fts_language}', :q){extra}\n\
             ORDER BY ts_rank(search_tsv, websearch_to_tsquery('{fts_language}', :q)) DESC, \"id\"\n\
             LIMIT :page_size OFFSET :offset;\n\n",
        ));
        sql.push_str(&format!(
            "--! search_count_{entity_name}{suffix} (q) : (count)\n\
             --- Count of full-text search matches for {entity_name}.\n\
             SELECT COUNT(*) AS \"count\"\n\
             FROM {table}\n\
             WHERE search_tsv @@ websearch_to_tsquery('{fts_language}', :q){extra};\n\n",
        ));
    }
}

/// The order has no `id` tiebreaker: the query takes a limit but no page, and
/// before PostgreSQL 17 a second sort key keeps the HNSW index from being used.
fn write_embedding_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    emb_col: &str,
) {
    for (suffix, include_deleted) in [("", false), ("_including_deleted", true)] {
        let extra = if !include_deleted {
            soft_delete_col
                .map(|sd| format!(" AND {}", sd.sql_live(&format!("\"{}\"", sd.column))))
                .unwrap_or_default()
        } else {
            String::new()
        };
        sql.push_str(&format!(
            "--! semantic_{entity_name}{suffix} (embedding, limit) : (id)\n\
             --- Semantic similarity search over {entity_name}.\n\
             SELECT \"id\"\n\
             FROM {table}\n\
             WHERE \"{emb_col}\" IS NOT NULL{extra}\n\
             ORDER BY \"{emb_col}\" <=> :embedding::text::vector\n\
             LIMIT :limit;\n\n",
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn write_tree_query(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    hierarchy_field: &str,
    row_cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
    tail: RowTail,
) {
    let cols = row_col_list(row_cols, pg_types, tail);
    let prefixed: Vec<String> = std::iter::once("c.\"id\"".to_string())
        .chain(row_cols.iter().map(|c| {
            if needs_text_cast(c, pg_types) {
                format!("c.\"{}\"::text", c.pg_column_name)
            } else {
                format!("c.\"{}\"", c.pg_column_name)
            }
        }))
        .chain(std::iter::once("c.\"created_at\"".to_string()))
        .chain(std::iter::once("c.\"updated_at\"".to_string()).filter(|_| !tail.append_only))
        .chain(
            std::iter::once(format!("c.\"{}\"", crate::lifecycle::LOCK_VERSION_COLUMN))
                .filter(|_| tail.lock_version),
        )
        .collect();
    let hints = row_hints(row_cols, tail);
    sql.push_str(&format!(
        "--! tree_{entity_name} (root_id, max_depth?) : ({hints})\n\
         --- Recursive subtree rooted at a {entity_name}.\n\
         WITH RECURSIVE tree AS (\n\
         \x20 SELECT {cols}, 0 AS _tree_depth FROM {table} WHERE \"id\" = :root_id\n\
         \x20 UNION ALL\n\
         \x20 SELECT {prefixed}, t._tree_depth + 1 AS _tree_depth FROM {table} c JOIN tree t ON c.\"{hierarchy_field}\" = t.\"id\"\n\
         \x20 WHERE (:max_depth::int4 IS NULL OR t._tree_depth < :max_depth::int4)\n\
         )\n\
         SELECT {cols} FROM tree ORDER BY _tree_depth, \"created_at\", \"id\";\n\n",
        prefixed = prefixed.join(", "),
    ));
}

/// Worker-map query for `tree_include` hydration: deployments ⨝ workers ⨝
/// person ⨝ person-name, keyed by position id — the cornucopia counterpart
/// of the SeaORM find_tree's `deployed_worker` fetch, so both persistence
/// providers return identical tree rows.
fn write_tree_workers_query(sql: &mut String, tree: &EntityTree) {
    let Some(inc) = tree.tree_include.first() else {
        return;
    };
    let mut from_clause = format!(
        "{} d JOIN {} w ON w.\"id\" = d.\"{}\" AND w.deleted_at IS NULL",
        inc.via_table, inc.parent_table, inc.parent_ref_column
    );
    for (i, (table, fk_col, parent_alias)) in inc.worker_detail_joins.iter().enumerate() {
        let alias = if i == 0 { "wp" } else { "wpn" };
        from_clause.push_str(&format!(
            " JOIN {table} {alias} ON {alias}.\"{fk_col}\" = {parent_alias}.\"id\""
        ));
    }
    let worker_json = if inc.worker_detail_joins.is_empty() {
        "jsonb_build_object('id', w.\"id\")".to_string()
    } else {
        "jsonb_build_object('id', w.\"id\", 'given_name', wpn.given, 'family_name', wpn.family, 'avatar_url', wp.avatar_url)".to_string()
    };
    sql.push_str(&format!(
        "--! tree_{snake}_workers (position_ids) : (position_id, deployed_worker)\n\
         --- Deployed-worker map for tree rows, keyed by position id.\n\
         SELECT d.\"{fk}\" AS \"position_id\", {worker_json} AS \"deployed_worker\"\n\
         FROM {from_clause}\n\
         WHERE d.\"{fk}\" = ANY(:position_ids::uuid[]) AND d.deleted_at IS NULL;\n\n",
        snake = tree.table_name,
        fk = inc.via_fk_column,
    ));
}

#[cfg(test)]
#[path = "cornucopia_queries_tests.rs"]
mod include_query_tests;

// Issue #788: the CRUD plane's soft-delete contract (a sibling module — the
// file itself sits at the #751 line budget).
#[cfg(test)]
#[path = "cornucopia_crud_soft_delete_tests.rs"]
mod crud_soft_delete_tests;

// Issue #852: the update statement the cornucopia parent-row lock rides on.
#[cfg(test)]
#[path = "cornucopia_update_lock_tests.rs"]
mod update_lock_tests;

// Issue #997: batched child reads (one statement per child table per page).
#[cfg(test)]
#[path = "cornucopia_batch_queries_tests.rs"]
mod batch_queries_tests;

// Issue #1053: composite ranges on the cornucopia plane.
#[cfg(test)]
#[path = "cornucopia_composite_range_tests.rs"]
mod composite_range_tests;
