//! Generated statement functions (issue #1091, Phase 1): one Postgres
//! function call per operation.
//!
//! On Workers + Hyperdrive every statement is a pool→origin round trip, so a
//! GET that sends `BEGIN`, the session bundle, the root read and one batch
//! read per child level costs that many round trips. With
//! `db_statement_functions = true` the cornucopia plane instead calls ONE
//! generated function: it installs the RLS session from a JSON parameter
//! (`set_config(…, true)` + the `app_user` role flip), reads the root and
//! every child level, and returns them as one `jsonb`.
//!
//! # One derivation
//!
//! The function is built from the entity's own generated cornucopia queries:
//! the root `SELECT` is the body of `get_{e}` (`get_{e}_including_deleted`
//! for a deleted read) and each child level is the body of its
//! `list_{e}_{child}_batch` (`= ANY(…)`) with the parent ids supplied in SQL.
//! The JSON object carries those rows under the query names, so the adapter
//! decodes them into cornucopia's own row structs (they derive
//! `Deserialize`) and hydrates the response with the code the expanded path
//! uses. The function cannot select anything the expanded path does not.
//!
//! # Names and files
//!
//! A function is named `cg_get_{e}_v{hash}` (the hash is FNV-1a over its
//! body), so a changed shape is a new function and a worker still running
//! the old release keeps calling the old one. Its migration file's version
//! is derived from the same hash (`9` + 12 digits), so Supabase applies a
//! new shape as a new version and the boot runner never sees a tracked file
//! change. The pipeline does not renumber these files
//! ([`is_statement_fn_migration`]).

use std::fmt::Write as _;

use crate::ddd::repository_emitter::{ChildTableInfo, EntityTree};
use crate::error::{Error, Result};

/// The file-name marker of a statement-function migration.
const MIGRATION_MARKER: &str = "_statement_fns_";

/// Whether the project calls statement functions at all: the flag is on and
/// the database is Postgres (a plpgsql function has no sqlite counterpart).
/// Both providers call them (issue #1091 slice 4: the SeaORM monolith calls
/// the same functions as the cornucopia worker).
#[must_use]
pub fn statement_fns_target(project: &crate::ProjectConfig) -> bool {
    project.codegen.db_statement_functions
        && project.database.database_target == crate::db::dialect::DatabaseTarget::Postgres
}

/// Whether the SeaORM unit of work begins lazily (issue #1091 slice 4): with
/// the flag on, a SeaORM unit sends `BEGIN` + the session only before its
/// first ordinary statement, so `Tx::conn()` is async. Keyed on the flag
/// alone, as `scaffold/uow.tera` is.
#[must_use]
pub fn lazy_seaorm_unit(project: &crate::ProjectConfig) -> bool {
    project.codegen.db_statement_functions && !project.is_cornucopia()
}

/// Which error a lazily begun unit's `BEGIN` maps to at a call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnError {
    /// A domain command/query method (`{Domain}Error: From<DbErr>`).
    Domain,
    /// A handler body (`AppError::from_db_error`).
    App,
}

/// The expression for the unit's transaction at a call site: `{var}.conn()`,
/// awaited (and its `BEGIN` error mapped) when the unit is lazy.
#[must_use]
pub fn unit_conn(project: &crate::ProjectConfig, var: &str, err: ConnError) -> String {
    if !lazy_seaorm_unit(project) {
        return format!("{var}.conn()");
    }
    match err {
        ConnError::Domain => format!("{var}.conn().await?"),
        ConnError::App => {
            format!("{var}.conn().await.map_err(crate::error::AppError::from_db_error)?")
        }
    }
}

/// Whether the one-statement GET serves this entity: the flag is on, the
/// plane is cornucopia, and the query handler has a `find_by_id` loader
/// (the same `QueryLoaders` derivation every plane reads, issue #869).
#[must_use]
pub fn serves_get(
    project: &crate::ProjectConfig,
    loaders: crate::ddd::loaders::QueryLoaders,
) -> bool {
    statement_fns_target(project) && loaders.find_by_id
}

/// Whether a migration file name is a statement-function migration: these
/// carry a content-derived version and keep it (the pipeline does not
/// renumber them).
#[must_use]
pub fn is_statement_fn_migration(name: &str) -> bool {
    let Some((version, rest)) = name.split_once('_') else {
        return false;
    };
    version.len() == 13
        && version.starts_with('9')
        && version.chars().all(|c| c.is_ascii_digit())
        && format!("_{rest}").starts_with(MIGRATION_MARKER)
}

/// Whether the one-statement list serves this entity: the flag is on, the
/// plane is cornucopia, and the entity lists.
#[must_use]
pub fn serves_list(project: &crate::ProjectConfig, has_list: bool) -> bool {
    statement_fns_target(project) && has_list
}

/// Whether the one-statement scoped GET serves this entity: the flag is on,
/// the plane is cornucopia, and the query handler has a `find_by_id_scoped`
/// loader (a nested child, issue #869's `QueryLoaders`).
#[must_use]
pub fn serves_get_scoped(
    project: &crate::ProjectConfig,
    loaders: crate::ddd::loaders::QueryLoaders,
) -> bool {
    statement_fns_target(project) && loaders.find_by_id_scoped
}

/// Whether the one-statement search serves this entity: the flag is on, the
/// plane is cornucopia, and the entity has full-text search.
#[must_use]
pub fn serves_search(project: &crate::ProjectConfig, has_fts: bool) -> bool {
    statement_fns_target(project) && has_fts
}

/// The reads an entity's statement functions serve (one `serves_*`
/// predicate each).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServedReads {
    pub get: bool,
    pub get_scoped: bool,
    pub list: bool,
    pub search: bool,
    /// The one-statement update (Phase 2): served with the GET it returns.
    pub update: bool,
    /// The one-statement create: served with the GET it returns.
    pub create: bool,
    /// The one-statement delete.
    pub delete: bool,
}

impl ServedReads {
    /// Every predicate for one entity.
    #[must_use]
    pub fn for_tree(project: &crate::ProjectConfig, tree: &EntityTree) -> Self {
        let loaders = tree.query_loaders();
        Self {
            get: serves_get(project, loaders),
            get_scoped: serves_get_scoped(project, loaders),
            list: serves_list(project, tree.has_list),
            search: serves_search(project, tree.has_fts),
            update: serves_update(project, tree),
            create: serves_create(project, tree),
            delete: serves_delete(project, tree),
        }
    }

    fn any(self) -> bool {
        self.get
            || self.get_scoped
            || self.list
            || self.search
            || self.update
            || self.create
            || self.delete
    }
}

/// Whether a PUT runs as one statement-function call (issue #1091, Phase
/// 2): the GET it returns is served and the update's shape fits the JSON
/// transport ([`super::statement_fns_write::update_shape_supported`]).
#[must_use]
pub fn serves_update(project: &crate::ProjectConfig, tree: &EntityTree) -> bool {
    serves_get(project, tree.query_loaders())
        && super::statement_fns_write::update_shape_supported(tree)
}

/// Whether a single-item create runs as one statement-function call (issue
/// #1091, Phase 2): the GET it returns is served and the create's shape fits
/// the JSON transport ([`super::statement_fns_write::create_shape_supported`]).
#[must_use]
pub fn serves_create(project: &crate::ProjectConfig, tree: &EntityTree) -> bool {
    serves_get(project, tree.query_loaders())
        && super::statement_fns_write::create_shape_supported(tree)
}

/// Whether a delete runs as one statement-function call: the flag is on and
/// the delete is the single `delete_{e}` statement
/// ([`super::statement_fns_write::delete_shape_supported`]).
#[must_use]
pub fn serves_delete(project: &crate::ProjectConfig, tree: &EntityTree) -> bool {
    statement_fns_target(project) && super::statement_fns_write::delete_shape_supported(tree)
}

/// The writes the statement functions serve for one entity (the command and
/// handler generators' view of [`ServedReads`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServedWrites {
    pub update: bool,
    pub create: bool,
    pub delete: bool,
    /// The GET function takes `include_deleted` (an auditable entity).
    pub is_auditable: bool,
}

/// [`ServedWrites`] for an entity the caller has not built a tree for (the
/// command and handler generators): builds the repository tree, so it costs
/// graph reads and runs only when the flag is on.
pub async fn served_writes_for(
    db: &dyn codegraph_core::traits::GraphQuerier,
    schema_title: &str,
    domain: &str,
    config: &codegraph_config::DomainConfig,
    project: &crate::ProjectConfig,
    parent_ref: Option<&str>,
) -> Result<ServedWrites> {
    served_writes_with(
        db,
        schema_title,
        domain,
        config,
        statement_fns_target(project),
        parent_ref,
    )
    .await
}

/// [`served_writes_for`] for a caller that holds the flag decision
/// ([`statement_fns_target`]) rather than the project (the service-op
/// plane's `BodyRenderContext`).
pub async fn served_writes_with(
    db: &dyn codegraph_core::traits::GraphQuerier,
    schema_title: &str,
    domain: &str,
    config: &codegraph_config::DomainConfig,
    enabled: bool,
    parent_ref: Option<&str>,
) -> Result<ServedWrites> {
    if !enabled {
        return Ok(ServedWrites::default());
    }
    Ok(
        served_writes_tree(db, schema_title, domain, config, parent_ref)
            .await?
            .0,
    )
}

/// [`served_writes_with`] with the flag on, returning the repository tree it
/// built (the service-op plane plans its gathers over it, issue #1091).
pub async fn served_writes_tree(
    db: &dyn codegraph_core::traits::GraphQuerier,
    schema_title: &str,
    domain: &str,
    config: &codegraph_config::DomainConfig,
    parent_ref: Option<&str>,
) -> Result<(ServedWrites, EntityTree)> {
    let tree = crate::ddd::repository_emitter::RepositoryImplEmitter
        .query_entity_tree(db, schema_title, domain, config, parent_ref)
        .await?;
    // The `serves_*` predicates with the flag already decided.
    let get = tree.query_loaders().find_by_id;
    let served = ServedWrites {
        update: get && super::statement_fns_write::update_shape_supported(&tree),
        create: get && super::statement_fns_write::create_shape_supported(&tree),
        delete: super::statement_fns_write::delete_shape_supported(&tree),
        is_auditable: tree.is_auditable,
    };
    Ok((served, tree))
}

/// Which `*_returning` command methods an entity's command plane emits
/// (issue #1091): the served write AND the operation in the entity's
/// effective set. The command generator emits `update_returning` /
/// `create_returning` exactly when these are true, and the service-op plane
/// calls them only then — one rule, so a call never names a missing method.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReturningWrites {
    pub update: bool,
    pub create: bool,
    /// The entity is versioned: `update_returning` takes `expected_version`.
    pub optimistic_lock: bool,
}

impl ReturningWrites {
    /// The decision over an entity's served writes and effective operations.
    #[must_use]
    pub fn decide(served: ServedWrites, operations: &[String], optimistic_lock: bool) -> Self {
        let has = |op: &str| operations.iter().any(|o| o == op);
        Self {
            update: served.update && has("update"),
            create: served.create && has("create"),
            optimistic_lock,
        }
    }
}

/// The cornucopia query that calls the update function.
#[must_use]
pub fn update_query_name(tree: &EntityTree) -> String {
    format!("cg_update_{}", tree.table_name)
}

/// The cornucopia query that calls the create function.
#[must_use]
pub fn create_query_name(tree: &EntityTree) -> String {
    format!("cg_create_{}", tree.table_name)
}

/// The cornucopia query that calls the bulk create function.
#[must_use]
pub fn bulk_create_query_name(tree: &EntityTree) -> String {
    format!("cg_bulk_create_{}", tree.table_name)
}

/// The cornucopia query that calls the delete function.
#[must_use]
pub fn delete_query_name(tree: &EntityTree) -> String {
    format!("cg_delete_{}", tree.table_name)
}

/// Where one aggregate read's parent ids come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParentIds {
    /// The root row(s).
    Root,
    /// Every row of an earlier read (by its index).
    Rows(usize),
}

/// One batched read folded into a function: its cornucopia query (also the
/// JSON key and the row struct's source), its parent ids, and the response
/// field it fills (the sparse-fieldset key of a top-level read).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AggregateRead {
    pub query: String,
    pub parent: ParentIds,
    pub field: String,
}

/// The child tables a level reads (content-free ones are not) — the rule
/// the hydration emitter applies, so the function returns exactly the rows
/// the adapter consumes.
pub(crate) fn is_read_child(child: &ChildTableInfo) -> bool {
    !(child.columns.is_empty() && child.child_tables.is_empty())
}

/// Every batched read of the entity's hydration, parents before children:
/// each read child table (depth first) then each junction.
pub(crate) fn aggregate_reads(tree: &EntityTree) -> Vec<AggregateRead> {
    fn walk(
        snake: &str,
        children: &[ChildTableInfo],
        parent: ParentIds,
        out: &mut Vec<AggregateRead>,
    ) {
        for child in children.iter().filter(|c| is_read_child(c)) {
            out.push(AggregateRead {
                query: format!("list_{snake}_{}_batch", child.sql_table_name),
                parent: parent.clone(),
                field: child.field_name.trim_start_matches("r#").to_string(),
            });
            let index = out.len() - 1;
            walk(snake, &child.child_tables, ParentIds::Rows(index), out);
        }
    }
    let snake = &tree.table_name;
    let mut out = Vec::new();
    walk(snake, &tree.child_tables, ParentIds::Root, &mut out);
    for j in &tree.junction_tables {
        out.push(AggregateRead {
            query: format!("list_{snake}_{}_batch", j.sql_table_name),
            parent: ParentIds::Root,
            field: j.field_name.trim_start_matches("r#").to_string(),
        });
    }
    out
}

/// The generated cornucopia row struct of a query (cornucopia names it after
/// the query, in upper camel case).
#[must_use]
pub fn row_struct(query: &str) -> String {
    query
        .split('_')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let mut chars = s.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// The cornucopia query that calls the GET function.
#[must_use]
pub fn get_query_name(tree: &EntityTree) -> String {
    format!("cg_get_{}", tree.table_name)
}

/// The cornucopia query that calls the scoped GET function.
#[must_use]
pub fn get_scoped_query_name(tree: &EntityTree) -> String {
    format!("cg_get_scoped_{}", tree.table_name)
}

/// The cornucopia query that calls the search function.
#[must_use]
pub fn search_query_name(tree: &EntityTree) -> String {
    format!("cg_search_{}", tree.table_name)
}

/// The cornucopia query that calls the list function.
#[must_use]
pub fn list_query_name(tree: &EntityTree) -> String {
    format!("cg_list_{}", tree.table_name)
}

/// The statement functions of one entity.
#[derive(Debug, Clone)]
pub struct EntityFunctions {
    /// The cornucopia queries calling them, appended to the entity's
    /// queries file.
    pub query_sql: String,
    /// The qualified function names, for a caller that does not go through
    /// cornucopia (the SeaORM repository).
    pub names: FunctionNames,
    /// `migrations/{version}_statement_fns_{domain}_{e}.sql`.
    pub migration_path: String,
    pub migration_sql: String,
}

/// The qualified name of each served function (`None` when not served).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionNames {
    pub get: Option<String>,
    pub get_scoped: Option<String>,
    pub list: Option<String>,
    pub search: Option<String>,
    pub update: Option<String>,
    pub create: Option<String>,
    /// The bulk create (issue #1091): served with the create.
    pub bulk_create: Option<String>,
    pub delete: Option<String>,
}

/// One rendered function: its qualified name, signature (for the grant)
/// and `CREATE` statement.
struct Function {
    qualified_name: String,
    signature: &'static str,
    create: String,
}

/// Build the entity's statement functions from its generated queries
/// (`queries`, the rendered `queries/{domain}/{e}.sql`): one per read
/// `served` names. `None` when none is served.
pub fn entity_functions(
    tree: &EntityTree,
    domain: &str,
    queries: &str,
    served: ServedReads,
    gathers: &super::statement_fns_batch::EntityGathers,
) -> Result<Option<EntityFunctions>> {
    if !served.any() {
        return Ok(None);
    }
    refuse_undecodable_columns(tree)?;
    let mut functions = Vec::new();
    let mut names = FunctionNames::default();
    let mut query_sql = String::new();
    if served.get {
        let f = get_function(tree, queries)?;
        names.get = Some(f.qualified_name.clone());
        let _ = write!(
            query_sql,
            "--! {query} (session, id, include_deleted) : (aggregate?)\n\
             --- One-statement GET (issue #1091): the session, the row and its children.\n\
             SELECT {name}(:session::text::jsonb, :id, :include_deleted) AS \"aggregate\";\n\n",
            query = get_query_name(tree),
            name = f.qualified_name,
        );
        functions.push(f);
    }
    if served.get_scoped {
        let f = get_scoped_function(tree, queries)?;
        names.get_scoped = Some(f.qualified_name.clone());
        let _ = write!(
            query_sql,
            "--! {query} (session, id, parent_id, include_deleted) : (aggregate?)\n\
             --- One-statement scoped GET (issue #1091): the session, the row under its parent and its children.\n\
             SELECT {name}(:session::text::jsonb, :id, :parent_id, :include_deleted) AS \"aggregate\";\n\n",
            query = get_scoped_query_name(tree),
            name = f.qualified_name,
        );
        functions.push(f);
    }
    if served.list {
        let f = list_function(tree, queries)?;
        names.list = Some(f.qualified_name.clone());
        let _ = write!(
            query_sql,
            "--! {query} (session, filters, page_size, offset, include_deleted, children?) : (aggregate)\n\
             --- One-statement list (issue #1091): the session, the total, the page and its children.\n\
             SELECT {name}(:session::text::jsonb, :filters::text::jsonb, :page_size, :offset, \
             :include_deleted, :children::text::jsonb) AS \"aggregate\";\n\n",
            query = list_query_name(tree),
            name = f.qualified_name,
        );
        functions.push(f);
    }
    if served.search {
        let f = search_function(tree, queries)?;
        names.search = Some(f.qualified_name.clone());
        let _ = write!(
            query_sql,
            "--! {query} (session, q, page_size, offset, include_deleted) : (aggregate)\n\
             --- One-statement search (issue #1091): the session, the total, the hits in rank order and their children.\n\
             SELECT {name}(:session::text::jsonb, :q, :page_size, :offset, :include_deleted) AS \"aggregate\";\n\n",
            query = search_query_name(tree),
            name = f.qualified_name,
        );
        functions.push(f);
    }
    if served.update {
        let get = names.get.clone().ok_or_else(|| {
            Error::Config(format!(
                "db_statement_functions: the update function of {} returns the GET, which is not served",
                tree.entity_name
            ))
        })?;
        let (qualified_name, create) =
            super::statement_fns_write::update_function(tree, queries, &get)?;
        names.update = Some(qualified_name.clone());
        // A versioned entity's function takes the expected version too
        // (`If-Match`, issue #1091).
        // The last parameter asks for the pre-write aggregate too (an event
        // binding the previous state).
        let (params, expected, signature) = if tree.optimistic_lock {
            (
                ", expected?",
                ", :expected::bigint",
                "jsonb, uuid, jsonb, bigint, boolean",
            )
        } else {
            ("", "", "jsonb, uuid, jsonb, boolean")
        };
        let _ = write!(
            query_sql,
            "--! {query} (session, id, patch{params}, previous) : (aggregate?)\n\
             --- One-statement update (issue #1091): the session, the write and the updated aggregate.\n\
             SELECT {name}(:session::text::jsonb, :id, :patch::text::jsonb{expected}, :previous::boolean) AS \"aggregate\";\n\n",
            query = update_query_name(tree),
            name = qualified_name,
        );
        functions.push(Function {
            qualified_name,
            signature,
            create,
        });
    }
    if served.create {
        let get = names.get.clone().ok_or_else(|| {
            Error::Config(format!(
                "db_statement_functions: the create function of {} returns the GET, which is not served",
                tree.entity_name
            ))
        })?;
        let (qualified_name, create) =
            super::statement_fns_write::create_function(tree, queries, &get)?;
        names.create = Some(qualified_name.clone());
        let (params, parent, signature) = if tree.parent_ref.is_some() {
            (", parent_id", ", :parent_id", "jsonb, jsonb, uuid")
        } else {
            ("", "", "jsonb, jsonb")
        };
        let _ = write!(
            query_sql,
            "--! {query} (session, body{params}) : (aggregate?)\n\
             --- One-statement create (issue #1091): the session, the row, its children and the created aggregate.\n\
             SELECT {name}(:session::text::jsonb, :body::text::jsonb{parent}) AS \"aggregate\";\n\n",
            query = create_query_name(tree),
            name = qualified_name,
        );
        functions.push(Function {
            qualified_name,
            signature,
            create,
        });
        let (qualified_name, create) =
            super::statement_fns_write::bulk_create_function(tree, queries, &get)?;
        names.bulk_create = Some(qualified_name.clone());
        let _ = write!(
            query_sql,
            "--! {query} (session, items{params}) : (results)\n\
             --- One-statement bulk create (issue #1091): the session, then each item in its own subtransaction; one result per item.\n\
             SELECT {name}(:session::text::jsonb, :items::text::jsonb{parent}) AS \"results\";\n\n",
            query = bulk_create_query_name(tree),
            name = qualified_name,
        );
        functions.push(Function {
            qualified_name,
            signature,
            create,
        });
    }
    if served.delete {
        let (qualified_name, create) = super::statement_fns_write::delete_function(tree, queries)?;
        names.delete = Some(qualified_name.clone());
        let _ = write!(
            query_sql,
            "--! {query} (session, id) : (aggregate)\n\
             --- One-statement delete (issue #1091): the session and the delete; true when a row was deleted.\n\
             SELECT {name}(:session::text::jsonb, :id) AS \"aggregate\";\n\n",
            query = delete_query_name(tree),
            name = qualified_name,
        );
        functions.push(Function {
            qualified_name,
            signature: "jsonb, uuid",
            create,
        });
    }
    // The gather of each decision op (issue #1091 Phase 3): the GET body and
    // the op's read models in one statement.
    if served.get {
        for plan in &gathers.plans {
            let (qualified_name, create) =
                super::statement_fns_gather::gather_function(tree, queries, plan)?;
            query_sql.push_str(&super::statement_fns_gather::gather_query_sql(
                tree,
                plan,
                &qualified_name,
            ));
            if plan.all {
                query_sql.push_str(&super::statement_fns_batch::gather_all_query_sql(
                    tree,
                    plan,
                    &qualified_name,
                ));
            }
            functions.push(Function {
                qualified_name,
                signature: "jsonb, uuid, boolean",
                create,
            });
        }
    }
    // The ops that run on many records: every record in one statement.
    if gathers.batch
        && let (Some(get), Some(update)) = (&names.get, &names.update)
    {
        query_sql.push_str(&super::statement_fns_batch::get_all_query_sql(tree, get));
        let (qualified_name, create) =
            super::statement_fns_batch::bulk_update_function(tree, update);
        query_sql.push_str(&super::statement_fns_batch::bulk_update_query_sql(
            tree,
            &qualified_name,
        ));
        functions.push(Function {
            qualified_name,
            signature: "jsonb, jsonb",
            create,
        });
    }
    let mut migration_sql = format!(
        "-- Statement functions for {entity} (issue #1091): one statement per operation.\n\
         -- Generated by codegraph — DO NOT EDIT. Each name and this file's version\n\
         -- follow the bodies' hash: a changed shape is a new function.\n",
        entity = tree.entity_name,
    );
    for f in &functions {
        let _ = write!(
            migration_sql,
            "\nCREATE OR REPLACE FUNCTION {}{}\n\
             GRANT EXECUTE ON FUNCTION {}({}) TO app_user;\n",
            f.qualified_name, f.create, f.qualified_name, f.signature
        );
    }
    let all: String = functions.iter().map(|f| f.create.as_str()).collect();
    let version = format!("9{:012}", fnv1a(all.as_bytes()) % 1_000_000_000_000);
    Ok(Some(EntityFunctions {
        query_sql,
        names,
        migration_path: format!(
            "migrations/{version}{MIGRATION_MARKER}{domain}_{}.sql",
            tree.table_name
        ),
        migration_sql,
    }))
}

/// The entity's repository tree and its statement functions, built from the
/// queries the cornucopia generator renders (`render_entity_sql`) — the
/// bodies the functions read (root, list, search and child batch reads) are
/// all there, so a SeaORM build gets the same functions and migration file
/// as a cornucopia build of the same model. `None` when nothing is served.
pub(crate) async fn statement_functions_for(
    db: &dyn codegraph_core::traits::GraphQuerier,
    schema_title: &str,
    domain: &str,
    config: &codegraph_config::DomainConfig,
    project: &crate::ProjectConfig,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
) -> Result<Option<(EntityTree, EntityFunctions)>> {
    if !statement_fns_target(project) {
        return Ok(None);
    }
    let Some((tree, pg_types)) = super::cornucopia_queries::entity_tree_and_pg_types(
        db,
        schema_title,
        domain,
        config,
        parent_candidates,
    )
    .await?
    else {
        return Ok(None);
    };
    let sql = super::cornucopia_queries::render_entity_sql(
        schema_title,
        domain,
        config,
        &tree,
        &pg_types,
    );
    let served = ServedReads::for_tree(project, &tree);
    Ok(entity_functions(&tree, domain, &sql, served, &Default::default())?.map(|fns| (tree, fns)))
}

/// `"schema"."{base}_v{hash}"` for a function body.
pub(super) fn function_name(tree: &EntityTree, base: &str, definition: &str) -> String {
    let hash = fnv1a(definition.as_bytes());
    let base: String = base.chars().take(52).collect();
    format!("\"{}\".\"{base}_v{:08x}\"", tree.schema_name, hash as u32)
}

/// The session install every function opens with: every `app.*` key of
/// `p_session`, then the role flip.
pub(super) const SESSION_INSTALL: &str = "    PERFORM set_config(s.key, s.value, true)\n\
     \x20     FROM jsonb_each_text(p_session) AS s\n\
     \x20    WHERE s.key LIKE 'app.%';\n\
     \x20   PERFORM set_config('role', 'app_user', true);\n";

/// Append every batched read to `declare`/`body` (`v_{i}`); the root ids
/// are `root_ids`. With `gate`, a top-level read runs only when the
/// `p_children` sparse fieldset (`NULL` = all) names its field. Returns the
/// `jsonb_build_object` entries.
fn emit_reads(
    tree: &EntityTree,
    queries: &str,
    root_ids: &str,
    gate: bool,
    declare: &mut String,
    body: &mut String,
) -> Result<Vec<String>> {
    let mut object = Vec::new();
    for (i, read) in aggregate_reads(tree).iter().enumerate() {
        let sql = query_body(queries, &read.query)?;
        let ids = match read.parent {
            ParentIds::Root => root_ids.to_string(),
            ParentIds::Rows(p) => {
                format!("ARRAY(SELECT (e->>'id')::uuid FROM jsonb_array_elements(v_{p}) AS e)")
            }
        };
        let _ = writeln!(declare, "    v_{i} jsonb := '[]'::jsonb;");
        let select = format!(
            "(SELECT coalesce(jsonb_agg(to_jsonb(r)), '[]'::jsonb) FROM (\n{}\n    ) AS r)",
            indent(&bind(&sql, "parent_ids", &format!("({ids})")), 8),
        );
        if gate && read.parent == ParentIds::Root {
            let _ = write!(
                body,
                "    IF p_children IS NULL OR p_children ? '{field}' THEN\n\
                 \x20       v_{i} := {select};\n\
                 \x20   END IF;\n",
                field = read.field,
            );
        } else {
            let _ = writeln!(body, "    v_{i} := {select};");
        }
        object.push(format!("'{}', v_{i}", read.query));
    }
    Ok(object)
}

/// The GET function: `(p_session jsonb, p_id uuid, p_include_deleted
/// boolean)`, the root under `root` (NULL when no row).
fn get_function(tree: &EntityTree, queries: &str) -> Result<Function> {
    let snake = &tree.table_name;
    let create = get_definition(
        tree,
        queries,
        &format!("get_{snake}"),
        &[("id", "p_id")],
        "(p_session jsonb, p_id uuid, p_include_deleted boolean)",
    )?;
    Ok(Function {
        qualified_name: function_name(tree, &format!("cg_get_{snake}"), &create),
        signature: "jsonb, uuid, boolean",
        create,
    })
}

/// The scoped GET function of a nested child: `(p_session jsonb, p_id uuid,
/// p_parent_id uuid, p_include_deleted boolean)` — the `get_{e}_scoped`
/// bodies, so a row under another parent is NULL.
fn get_scoped_function(tree: &EntityTree, queries: &str) -> Result<Function> {
    let snake = &tree.table_name;
    let create = get_definition(
        tree,
        queries,
        &format!("get_{snake}_scoped"),
        &[("id", "p_id"), ("parent_id", "p_parent_id")],
        "(p_session jsonb, p_id uuid, p_parent_id uuid, p_include_deleted boolean)",
    )?;
    Ok(Function {
        qualified_name: function_name(tree, &format!("cg_get_scoped_{snake}"), &create),
        signature: "jsonb, uuid, uuid, boolean",
        create,
    })
}

/// A GET definition over the root query `root` (and `{root}_including_deleted`),
/// its placeholders bound by `binds`, then every child read under `p_id`.
fn get_definition(
    tree: &EntityTree,
    queries: &str,
    root: &str,
    binds: &[(&str, &str)],
    params: &str,
) -> Result<String> {
    get_root_definition(tree, queries, root, binds, params, &[])
}

/// [`get_definition`] with `extra` `jsonb_build_object` entries after the
/// child reads (the gather function's read models, issue #1091).
pub(super) fn get_root_definition(
    tree: &EntityTree,
    queries: &str,
    root: &str,
    binds: &[(&str, &str)],
    params: &str,
    extra: &[String],
) -> Result<String> {
    let bind_all = |sql: String| {
        binds
            .iter()
            .fold(sql, |sql, (param, value)| bind(&sql, param, value))
    };
    let root_live = bind_all(query_body(queries, root)?);
    let root_all = bind_all(query_body(queries, &format!("{root}_including_deleted"))?);
    let mut declare = String::from("    v_root jsonb;\n");
    let mut body = String::from(SESSION_INSTALL);
    let _ = write!(
        body,
        "    IF p_include_deleted THEN\n\
         \x20       SELECT to_jsonb(r) INTO v_root FROM (\n{}\n        ) AS r;\n\
         \x20   ELSE\n\
         \x20       SELECT to_jsonb(r) INTO v_root FROM (\n{}\n        ) AS r;\n\
         \x20   END IF;\n\
         \x20   IF v_root IS NULL THEN\n\
         \x20       RETURN NULL;\n\
         \x20   END IF;\n",
        indent(&root_all, 12),
        indent(&root_live, 12),
    );
    let mut object = vec!["'root', v_root".to_string()];
    object.extend(emit_reads(
        tree,
        queries,
        "ARRAY[p_id]",
        false,
        &mut declare,
        &mut body,
    )?);
    object.extend(extra.iter().cloned());
    Ok(definition(params, &declare, &body, &object))
}

/// The search function: `(p_session jsonb, p_q text, p_page_size bigint,
/// p_offset bigint, p_include_deleted boolean)` → `{total, rows,
/// <batches>}`. The hits are the `search_{e}` ids in rank order; each row is
/// the `get_{e}` body's row for its id (a hit with no row is skipped) — what
/// the expanded path's per-hit `find_by_id` returns, without the round trips.
fn search_function(tree: &EntityTree, queries: &str) -> Result<Function> {
    let snake = &tree.table_name;
    let search = |suffix: &str| -> Result<(String, String, String)> {
        let bind_page = |sql: String| {
            let sql = bind(&sql, "q", "p_q");
            let sql = bind(&sql, "page_size", "p_page_size");
            bind(&sql, "offset", "p_offset")
        };
        Ok((
            bind_page(query_body(queries, &format!("search_{snake}{suffix}"))?),
            bind_page(query_body(
                queries,
                &format!("search_count_{snake}{suffix}"),
            )?),
            bind(
                &query_body(queries, &format!("get_{snake}{suffix}"))?,
                "id",
                "v_id",
            ),
        ))
    };
    let (ids_live, count_live, row_live) = search("")?;
    let (ids_all, count_all, row_all) = search("_including_deleted")?;
    let hits = |ids: &str, count: &str, row: &str| {
        format!(
            "        v_ids := ARRAY(\n{}\n        );\n\
             \x20       v_total := (\n{}\n        );\n\
             \x20       FOREACH v_id IN ARRAY v_ids LOOP\n\
             \x20           v_rows := v_rows || coalesce((SELECT jsonb_agg(to_jsonb(r)) FROM (\n{}\n            ) AS r), '[]'::jsonb);\n\
             \x20       END LOOP;\n",
            indent(ids, 12),
            indent(count, 12),
            indent(row, 16),
        )
    };
    let mut declare = String::from(
        "    v_ids uuid[];\n    v_id uuid;\n    v_total bigint;\n    v_rows jsonb := '[]'::jsonb;\n",
    );
    let mut body = String::from(SESSION_INSTALL);
    let _ = write!(
        body,
        "    IF p_include_deleted THEN\n{}    ELSE\n{}    END IF;\n",
        hits(&ids_all, &count_all, &row_all),
        hits(&ids_live, &count_live, &row_live),
    );
    let mut object = vec!["'total', v_total".to_string(), "'rows', v_rows".to_string()];
    object.extend(emit_reads(
        tree,
        queries,
        "ARRAY(SELECT (e->>'id')::uuid FROM jsonb_array_elements(v_rows) AS e)",
        false,
        &mut declare,
        &mut body,
    )?);
    let create = definition(
        "(p_session jsonb, p_q text, p_page_size bigint, p_offset bigint, p_include_deleted boolean)",
        &declare,
        &body,
        &object,
    );
    Ok(Function {
        qualified_name: function_name(tree, &format!("cg_search_{snake}"), &create),
        signature: "jsonb, text, bigint, bigint, boolean",
        create,
    })
}

/// The list function: `(p_session jsonb, p_filters jsonb, p_page_size
/// bigint, p_offset bigint, p_include_deleted boolean, p_children jsonb)`.
/// The filters travel as one JSON object keyed by the list query's filter
/// parameters (`cornucopia_list_filters::list_filter_params`, the one
/// derivation), so every list function has the same signature. Returns
/// `{total, rows, <batches>}`.
fn list_function(tree: &EntityTree, queries: &str) -> Result<Function> {
    let snake = &tree.table_name;
    let filters = super::cornucopia_list_filters::list_filter_params(tree);
    let bind_all = |sql: String| {
        let mut sql = bind(&sql, "page_size", "p_page_size");
        sql = bind(&sql, "offset", "p_offset");
        for f in &filters {
            sql = bind(&sql, &f.param, &format!("(p_filters->>'{}')", f.param));
        }
        sql
    };
    let page = |suffix: &str| -> Result<(String, String)> {
        Ok((
            bind_all(query_body(queries, &format!("list_{snake}{suffix}"))?),
            bind_all(query_body(queries, &format!("count_{snake}{suffix}"))?),
        ))
    };
    let (list_live, count_live) = page("")?;
    let (list_all, count_all) = page("_including_deleted")?;
    let rows = |sql: &str| {
        format!(
            "(SELECT coalesce(jsonb_agg(to_jsonb(r)), '[]'::jsonb) FROM (\n{}\n        ) AS r)",
            indent(sql, 12)
        )
    };
    let mut declare = String::from("    v_total bigint;\n    v_rows jsonb;\n");
    let mut body = String::from(SESSION_INSTALL);
    let _ = write!(
        body,
        "    IF p_include_deleted THEN\n\
         \x20       v_total := (\n{}\n        );\n\
         \x20       v_rows := {};\n\
         \x20   ELSE\n\
         \x20       v_total := (\n{}\n        );\n\
         \x20       v_rows := {};\n\
         \x20   END IF;\n",
        indent(&count_all, 12),
        rows(&list_all),
        indent(&count_live, 12),
        rows(&list_live),
    );
    let mut object = vec!["'total', v_total".to_string(), "'rows', v_rows".to_string()];
    object.extend(emit_reads(
        tree,
        queries,
        "ARRAY(SELECT (e->>'id')::uuid FROM jsonb_array_elements(v_rows) AS e)",
        true,
        &mut declare,
        &mut body,
    )?);
    let create = definition(
        "(p_session jsonb, p_filters jsonb, p_page_size bigint, p_offset bigint, \
         p_include_deleted boolean, p_children jsonb)",
        &declare,
        &body,
        &object,
    );
    Ok(Function {
        qualified_name: function_name(tree, &format!("cg_list_{snake}"), &create),
        signature: "jsonb, jsonb, bigint, bigint, boolean, jsonb",
        create,
    })
}

/// A function's definition after its name: parameters through `$cg$;`.
fn definition(params: &str, declare: &str, body: &str, object: &[String]) -> String {
    definition_returning(
        params,
        declare,
        body,
        &format!(
            "jsonb_build_object(\n        {}\n    )",
            object.join(",\n        ")
        ),
    )
}

/// A function's definition after its name, returning `result`.
pub(super) fn definition_returning(
    params: &str,
    declare: &str,
    body: &str,
    result: &str,
) -> String {
    format!(
        "{params}\n\
         RETURNS jsonb\n\
         LANGUAGE plpgsql\n\
         VOLATILE\n\
         SECURITY INVOKER\n\
         AS $cg$\n\
         DECLARE\n{declare}BEGIN\n{body}    RETURN {result};\n\
         END\n$cg$;"
    )
}

/// A column the JSON transport cannot carry to its cornucopia row type
/// (`bytea` → `Vec<u8>`, `inet` → `IpAddr`) is refused by name.
fn refuse_undecodable_columns(tree: &EntityTree) -> Result<()> {
    fn undecodable(rust_type: &str) -> bool {
        matches!(rust_type, "Vec<u8>" | "std::net::IpAddr" | "IpAddr")
    }
    fn walk(entity: &str, children: &[ChildTableInfo]) -> Result<()> {
        for child in children {
            if let Some(c) = child.columns.iter().find(|c| undecodable(&c.rust_type)) {
                return Err(refusal(entity, &c.field_name, &c.rust_type));
            }
            walk(entity, &child.child_tables)?;
        }
        Ok(())
    }
    if let Some(c) = tree
        .direct_columns
        .iter()
        .find(|c| undecodable(&c.rust_type))
    {
        return Err(refusal(&tree.entity_name, &c.field_name, &c.rust_type));
    }
    walk(&tree.entity_name, &tree.child_tables)
}

fn refusal(entity: &str, field: &str, rust_type: &str) -> Error {
    Error::Config(format!(
        "db_statement_functions: {entity}.{field} is a `{rust_type}` column, which the \
         statement function's JSON transport cannot carry; turn the feature off for this \
         model"
    ))
}

/// The SQL body of the generated query `name` (without its trailing `;`).
pub(super) fn query_body(queries: &str, name: &str) -> Result<String> {
    let header = format!("--! {name} ");
    let start = queries
        .lines()
        .position(|l| l.starts_with(&header) || l == format!("--! {name}"))
        .ok_or_else(|| {
            Error::Config(format!(
                "db_statement_functions: the generated query `{name}` is missing"
            ))
        })?;
    let mut body = Vec::new();
    for line in queries.lines().skip(start + 1) {
        if line.starts_with("---") {
            continue;
        }
        if line.trim().is_empty() || line.starts_with("--!") {
            break;
        }
        body.push(line);
    }
    let text = body.join("\n");
    Ok(text.trim_end().trim_end_matches(';').to_string())
}

/// Replace the cornucopia placeholder `:{param}` with `value`.
pub(crate) fn bind(sql: &str, param: &str, value: &str) -> String {
    let needle = format!(":{param}");
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut i = 0;
    while i < sql.len() {
        if sql[i..].starts_with(&needle) {
            let before = if i == 0 { b' ' } else { bytes[i - 1] };
            let after = bytes.get(i + needle.len()).copied().unwrap_or(b' ');
            let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
            if before != b':' && !ident(after) {
                out.push_str(value);
                i += needle.len();
                continue;
            }
        }
        let ch = sql[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(crate) fn indent(sql: &str, by: usize) -> String {
    let pad = " ".repeat(by);
    sql.lines()
        .map(|l| format!("{pad}{l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

#[cfg(test)]
#[path = "statement_fns_tests.rs"]
mod tests;
