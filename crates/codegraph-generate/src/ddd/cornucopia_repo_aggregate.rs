//! The one-statement reads (issue #1091): `find_aggregate_by_id`,
//! `find_aggregate_by_id_scoped`, `list_aggregate` and `search_aggregate`.
//!
//! Each calls one generated statement function (`crate::db::statement_fns`)
//! through the unit's function connection: one statement that installs the
//! session and returns the rows with every child level as JSON. The JSON
//! carries the row shapes of the entity's cornucopia queries, and the
//! response is hydrated by the same emitter as the expanded cornucopia path,
//! reading each child level from the decoded rows instead of a batched query.
//!
//! Both providers call the same functions ([`Plane`]): the cornucopia
//! adapter decodes into cornucopia's own row structs and calls the function
//! through its generated query; the SeaORM repository (slice 4) decodes into
//! local row structs of the same shape ([`emit_seaorm_row_structs`]) and
//! calls the function with a raw statement on `crate::uow::FnConn`.

use crate::code_writer::{CodeWriter, wln};
use crate::db::statement_fns::{
    FunctionNames, aggregate_reads, bulk_create_query_name, create_query_name, delete_query_name,
    get_query_name, get_scoped_query_name, list_query_name, row_struct, search_query_name,
    update_query_name,
};

use super::cornucopia_repo::qmod;
use super::cornucopia_repo_hydrate::{
    emit_response_expr_from_aggregate, emit_response_expr_prefetched,
    emit_rows_prefetch_from_aggregate,
};
use super::repository_emitter::{ChildColumn, EntityTree};

/// Which provider the one-statement reads are emitted for.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Plane<'a> {
    /// The cornucopia adapter: cornucopia's row structs and queries.
    Cornucopia,
    /// The SeaORM repository: local row structs and a raw function call.
    SeaOrm(&'a FunctionNames),
}

/// The four reads, by their function.
#[derive(Debug, Clone, Copy)]
enum Read {
    Get,
    GetScoped,
    List,
    Search,
    Update,
    Create,
    BulkCreate,
    Delete,
}

/// One argument of a function call: its cornucopia `bind` argument, its
/// SeaORM value and its SQL cast.
struct Arg<'a> {
    cornucopia: String,
    seaorm: String,
    cast: &'a str,
}

fn arg<'a>(cornucopia: impl Into<String>, seaorm: impl Into<String>, cast: &'a str) -> Arg<'a> {
    Arg {
        cornucopia: cornucopia.into(),
        seaorm: seaorm.into(),
        cast,
    }
}

impl Plane<'_> {
    /// The decoded row type of `query`'s rows.
    fn row_type(self, tree: &EntityTree, query: &str) -> String {
        match self {
            Self::Cornucopia => format!("{}::{}", qmod(tree), row_struct(query)),
            Self::SeaOrm(_) => {
                if is_root_query(tree, query) {
                    root_row_struct(tree)
                } else {
                    row_struct(query)
                }
            }
        }
    }

    /// The connection parameter's type.
    fn conn_type(self) -> &'static str {
        match self {
            Self::Cornucopia => "&C",
            Self::SeaOrm(_) => "crate::uow::FnConn<'_>",
        }
    }

    /// Bind the function's JSON result to `value`: `Option` reads return
    /// `Ok(None)` when the function returns `NULL`.
    fn emit_call(self, tree: &EntityTree, code: &mut CodeWriter, read: Read, args: &[Arg<'_>]) {
        let optional = matches!(
            read,
            Read::Get | Read::GetScoped | Read::Update | Read::Create
        );
        match self {
            Self::Cornucopia => {
                let query = match read {
                    Read::Get => get_query_name(tree),
                    Read::GetScoped => get_scoped_query_name(tree),
                    Read::List => list_query_name(tree),
                    Read::Search => search_query_name(tree),
                    Read::Update => update_query_name(tree),
                    Read::Create => create_query_name(tree),
                    Read::BulkCreate => bulk_create_query_name(tree),
                    Read::Delete => delete_query_name(tree),
                };
                let binds: Vec<String> =
                    args.iter().map(|a| format!("&{}", a.cornucopia)).collect();
                let call = format!(
                    "{}::{query}().bind(db, {}).one().await.map_err(db_err)?",
                    qmod(tree),
                    binds.join(", ")
                );
                if optional {
                    wln!(code, "        let Some(value) = {call} else {{");
                    wln!(code, "            return Ok(None);");
                    wln!(code, "        }};");
                } else {
                    wln!(code, "        let value = {call};");
                }
            }
            Self::SeaOrm(names) => {
                let name = match read {
                    Read::Get => &names.get,
                    Read::GetScoped => &names.get_scoped,
                    Read::List => &names.list,
                    Read::Search => &names.search,
                    Read::Update => &names.update,
                    Read::Create => &names.create,
                    Read::BulkCreate => &names.bulk_create,
                    Read::Delete => &names.delete,
                };
                let name = name.as_deref().unwrap_or_default();
                let params: Vec<String> = args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| format!("${}::{}", i + 1, a.cast))
                    .collect();
                let sql = format!("SELECT {name}({}) AS \"aggregate\"", params.join(", "));
                let values: Vec<String> = args
                    .iter()
                    .map(|a| format!("{}.into()", a.seaorm))
                    .collect();
                wln!(
                    code,
                    "        let row = db.call_function(Statement::from_sql_and_values("
                );
                wln!(code, "            DatabaseBackend::Postgres,");
                wln!(code, "            {sql:?},");
                wln!(code, "            vec![{}],", values.join(", "));
                wln!(code, "        )).await?;");
                if optional {
                    wln!(
                        code,
                        "        let Some(value) = row.map(|r| r.try_get::<Option<serde_json::Value>>(\"\", \"aggregate\")).transpose()?.flatten() else {{"
                    );
                    wln!(code, "            return Ok(None);");
                    wln!(code, "        }};");
                } else {
                    wln!(
                        code,
                        "        let value: serde_json::Value = row.ok_or(\"the statement function returned no row\")?.try_get(\"\", \"aggregate\")?;"
                    );
                }
            }
        }
    }
}

/// The session argument every function takes first.
fn session_arg<'a>() -> Arg<'a> {
    arg("session", "session.to_string()", "text::jsonb")
}

/// The `include_deleted` argument (`false` for a non-auditable entity).
fn include_deleted_arg<'a>(tree: &EntityTree) -> Arg<'a> {
    let value = if tree.is_auditable {
        "include_deleted"
    } else {
        "false"
    };
    arg(value, value, "boolean")
}

/// Whether `query` returns root rows (`get_{e}`, `get_{e}_scoped`,
/// `list_{e}`): the SeaORM plane decodes all of them into one struct.
fn is_root_query(tree: &EntityTree, query: &str) -> bool {
    let snake = &tree.table_name;
    query == format!("get_{snake}")
        || query == format!("get_{snake}_scoped")
        || query == format!("list_{snake}")
}

/// The SeaORM plane's root row struct.
fn root_row_struct(tree: &EntityTree) -> String {
    format!("{}AggregateRow", tree.entity_name)
}

/// The decoded statement function: the root row (`get_{e}`'s row struct)
/// and one field per batched read, named after its query.
pub(crate) fn emit_aggregate_struct(plane: Plane<'_>, tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "/// One-statement GET (issue #1091): the decoded `{}` result.",
        get_query_name(tree)
    );
    wln!(code, "#[derive(serde::Deserialize)]");
    wln!(code, "struct {entity}Aggregate {{");
    wln!(
        code,
        "    root: {},",
        plane.row_type(tree, &format!("get_{}", tree.table_name))
    );
    for read in aggregate_reads(tree) {
        wln!(
            code,
            "    {}: Vec<{}>,",
            read.query,
            plane.row_type(tree, &read.query)
        );
    }
    wln!(code, "}}");
}

/// `find_aggregate_by_id(db, session, id[, include_deleted])`.
pub(crate) fn emit_adapter_find_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "    async fn find_aggregate_by_id(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,",
        plane.conn_type()
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<Option<{entity}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    plane.emit_call(
        tree,
        code,
        Read::Get,
        &[
            session_arg(),
            arg("id", "id", "uuid"),
            include_deleted_arg(tree),
        ],
    );
    emit_decode(code, tree, "Aggregate");
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Ok(Some(");
    wln!(code, "        ))");
    wln!(code, "    }}");
}

/// `update_aggregate(db, session, id, cmd)` (issue #1091, Phase 2): the
/// update as one function call returning the updated aggregate, `None` when
/// no row was updated. The request travels as the JSON patch
/// `ddd::update_patch` builds from the adapter's own bind expressions.
/// Then `update_aggregate_with_previous`: the same call, also returning the
/// pre-write aggregate when `previous` is set (an event binding the previous
/// state reads it without a separate statement).
pub(crate) fn emit_adapter_update_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    emit_update_aggregate_method(plane, tree, code, false);
    emit_update_aggregate_method(plane, tree, code, true);
}

fn emit_update_aggregate_method(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
    with_previous: bool,
) {
    let entity = &tree.entity_name;
    let (name, previous_param, returns) = if with_previous {
        (
            "update_aggregate_with_previous",
            "\n        previous: bool,",
            format!("({entity}Response, Option<{entity}Response>)"),
        )
    } else {
        ("update_aggregate", "", format!("{entity}Response"))
    };
    wln!(code);
    wln!(
        code,
        "    async fn {name}(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,\n\
         \x20       cmd: &Update{entity}Request,{expected}{previous_param}\n\
         \x20   ) -> Result<Option<{returns}>, Box<dyn std::error::Error + Send + Sync>> {{",
        plane.conn_type(),
        expected = if tree.optimistic_lock {
            "\n        expected_version: Option<i64>,"
        } else {
            ""
        },
    );
    wln!(
        code,
        "        let patch = {}(cmd).to_string();",
        super::update_patch::patch_fn_name(tree)
    );
    let mut args = vec![
        session_arg(),
        arg("id", "id", "uuid"),
        arg("patch", "patch", "text::jsonb"),
    ];
    if tree.optimistic_lock {
        args.push(arg("expected_version", "expected_version", "bigint"));
    }
    if with_previous {
        args.push(arg("previous", "previous", "boolean"));
    } else {
        args.push(arg("false", "false", "boolean"));
    }
    plane.emit_call(tree, code, Read::Update, &args);
    if tree.optimistic_lock {
        // Issue #1091: a stale `If-Match` wrote nothing; the function
        // returns the row's current version instead of the aggregate.
        wln!(
            code,
            "        if let Some(current) = value.get(\"stale_version\").and_then(serde_json::Value::as_i64) {{"
        );
        wln!(
            code,
            "            return Err(Box::new(super::repository::StaleVersion {{ current }}));"
        );
        wln!(code, "        }}");
    }
    if with_previous {
        // The pre-write aggregate rides under `previous`; it hydrates
        // exactly like the updated one.
        wln!(
            code,
            "        let previous = match value.get(\"previous\").filter(|v| !v.is_null()).cloned() {{"
        );
        wln!(code, "            Some(value) => {{");
        emit_decode(code, tree, "Aggregate");
        wln!(code, "        let row = aggregate.root;");
        emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Some(");
        wln!(code, "        )");
        wln!(code, "            }}");
        wln!(code, "            None => None,");
        wln!(code, "        }};");
    }
    emit_decode(code, tree, "Aggregate");
    wln!(code, "        let row = aggregate.root;");
    let open = if with_previous {
        "        Ok(Some(("
    } else {
        "        Ok(Some("
    };
    emit_response_expr_from_aggregate(tree, code, "row", "        ", open);
    if with_previous {
        wln!(code, "        , previous)))");
    } else {
        wln!(code, "        ))");
    }
    wln!(code, "    }}");
}

/// `create_aggregate(db, session, cmd[, parent_id])`: the create, its child
/// rows and links and the read-back as one function call; `None` when the
/// created row is not visible to the session.
pub(crate) fn emit_adapter_create_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "    async fn create_aggregate(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       cmd: &Create{entity}Request,{parent}\n\
         \x20   ) -> Result<Option<{entity}Response>, Box<dyn std::error::Error + Send + Sync>> {{",
        plane.conn_type(),
        parent = if tree.parent_ref.is_some() {
            "\n        parent_id: Uuid,"
        } else {
            ""
        },
    );
    wln!(
        code,
        "        let body = {}(cmd).to_string();",
        super::update_patch::create_body_fn_name(tree)
    );
    let mut args = vec![session_arg(), arg("body", "body", "text::jsonb")];
    if tree.parent_ref.is_some() {
        args.push(arg("parent_id", "parent_id", "uuid"));
    }
    plane.emit_call(tree, code, Read::Create, &args);
    emit_decode(code, tree, "Aggregate");
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Ok(Some(");
    wln!(code, "        ))");
    wln!(code, "    }}");
}

/// `bulk_create_aggregate(db, session, items[, parent_id])`: every item's
/// create as ONE function call (issue #1091). One result per item, in
/// order: the created aggregate (`None` when the session cannot see it) or
/// the database error the item's subtransaction raised, as `(SQLSTATE,
/// message, constraint)` for the caller's classifier.
pub(crate) fn emit_adapter_bulk_create_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(code, "    #[allow(clippy::type_complexity)]");
    wln!(
        code,
        "    async fn bulk_create_aggregate(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       items: &[Create{entity}Request],{parent}\n\
         \x20   ) -> Result<Vec<Result<Option<{entity}Response>, (Option<String>, String, Option<String>)>>, Box<dyn std::error::Error + Send + Sync>> {{",
        plane.conn_type(),
        parent = if tree.parent_ref.is_some() {
            "\n        parent_id: Uuid,"
        } else {
            ""
        },
    );
    wln!(
        code,
        "        let items = serde_json::Value::Array(items.iter().map({}).collect()).to_string();",
        super::update_patch::create_body_fn_name(tree)
    );
    let mut args = vec![session_arg(), arg("items", "items", "text::jsonb")];
    if tree.parent_ref.is_some() {
        args.push(arg("parent_id", "parent_id", "uuid"));
    }
    plane.emit_call(tree, code, Read::BulkCreate, &args);
    emit_item_outcomes(tree, code);
}

/// The end of a bulk method: `value`, one `{"ok"}` / `{"err"}` entry per item,
/// decoded into the outcomes it answers.
pub(crate) fn emit_item_outcomes(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    let mutability = if aggregate_reads(tree).is_empty() {
        ""
    } else {
        "mut "
    };
    wln!(
        code,
        "        let entries: Vec<serde_json::Value> = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;\n\
         \x20       let mut results = Vec::with_capacity(entries.len());\n\
         \x20       for entry in entries {{\n\
         \x20           if let Some(err) = entry.get(\"err\") {{\n\
         \x20               let text = |key: &str| err.get(key).and_then(serde_json::Value::as_str).map(str::to_string);\n\
         \x20               results.push(Err((text(\"code\"), text(\"message\").unwrap_or_default(), text(\"constraint\"))));\n\
         \x20               continue;\n\
         \x20           }}\n\
         \x20           let Some(value) = entry.get(\"ok\").filter(|v| !v.is_null()).cloned() else {{\n\
         \x20               results.push(Ok(None));\n\
         \x20               continue;\n\
         \x20           }};\n\
         \x20           let {mutability}aggregate: {entity}Aggregate = serde_json::from_value(value)\n\
         \x20               .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;\n\
         \x20           let row = aggregate.root;"
    );
    emit_response_expr_from_aggregate(
        tree,
        code,
        "row",
        "            ",
        "            let response = ",
    );
    wln!(code, "            ;");
    wln!(code, "            results.push(Ok(Some(response)));");
    wln!(code, "        }}");
    wln!(code, "        Ok(results)");
    wln!(code, "    }}");
}

/// `delete_aggregate(db, session, id)`: the delete as one function call;
/// `true` when a row was deleted.
pub(crate) fn emit_adapter_delete_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    wln!(code);
    wln!(
        code,
        "    async fn delete_aggregate(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,\n\
         \x20   ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {{",
        plane.conn_type(),
    );
    let args = vec![session_arg(), arg("id", "id", "uuid")];
    plane.emit_call(tree, code, Read::Delete, &args);
    wln!(code, "        Ok(value.as_bool().unwrap_or(false))");
    wln!(code, "    }}");
}

/// `let [mut ]aggregate: {entity}{suffix} = serde_json::from_value(value)?;`
/// (`mut` when batched reads are taken out of it).
pub(crate) fn emit_decode(code: &mut CodeWriter, tree: &EntityTree, suffix: &str) {
    let entity = &tree.entity_name;
    let mutability = if aggregate_reads(tree).is_empty() {
        ""
    } else {
        "mut "
    };
    wln!(
        code,
        "        let {mutability}aggregate: {entity}{suffix} = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;"
    );
}

/// The decoded list function: the filtered total, the page rows
/// (`list_{e}`'s row struct) and one field per batched read.
pub(crate) fn emit_list_aggregate_struct(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "/// One-statement list (issue #1091): the decoded `{}` result.",
        list_query_name(tree)
    );
    wln!(code, "#[derive(serde::Deserialize)]");
    wln!(code, "struct {entity}ListAggregate {{");
    wln!(code, "    total: i64,");
    wln!(
        code,
        "    rows: Vec<{}>,",
        plane.row_type(tree, &format!("list_{}", tree.table_name))
    );
    for read in aggregate_reads(tree) {
        wln!(
            code,
            "    {}: Vec<{}>,",
            read.query,
            plane.row_type(tree, &read.query)
        );
    }
    wln!(code, "}}");
}

/// `list_aggregate(db, session, page, page_size, filters[, include_deleted]
/// [, sort], children)`: `list` as one function call. The filters travel as
/// one JSON object keyed by the list query's filter parameters
/// (`cornucopia_list_filters::list_filter_params`, the one derivation), the
/// sparse fieldset as a JSON array (`None` = every child).
pub(crate) fn emit_adapter_list_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
    ux_sort: bool,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "    async fn list_aggregate(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,\n\
         \x20       filters: &std::collections::HashMap<String, String>,",
        plane.conn_type()
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    if ux_sort {
        wln!(code, "        sort: Option<(String, bool)>,");
    }
    wln!(
        code,
        "        children: Option<&std::collections::HashSet<String>>,"
    );
    wln!(
        code,
        "    ) -> Result<(Vec<{entity}Response>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    if ux_sort {
        // As the cornucopia `list`: the function takes no dynamic ORDER BY
        // (the SeaORM query handler calls the expanded `list` for a sorted
        // request).
        wln!(code, "        let _ = sort;");
    }
    wln!(
        code,
        "        let offset = page.saturating_mul(page_size) as i64;"
    );
    wln!(code, "        let page_size_i = page_size as i64;");
    let filters = crate::db::cornucopia_list_filters::list_filter_params(tree);
    if filters.is_empty() {
        wln!(code, "        let _ = filters;");
        wln!(code, "        let filter_values = serde_json::Map::new();");
    } else {
        wln!(
            code,
            "        let mut filter_values = serde_json::Map::new();"
        );
        for f in &filters {
            wln!(
                code,
                "        if let Some(v) = filters.get(\"{key}\") {{ filter_values.insert(\"{param}\".to_string(), serde_json::Value::String(v.clone())); }}",
                key = f.filter_key,
                param = f.param,
            );
        }
    }
    wln!(
        code,
        "        let filters_json = serde_json::Value::Object(filter_values).to_string();"
    );
    wln!(
        code,
        "        let children_json: Option<String> = children.map(|c| {{\n\
         \x20           serde_json::Value::Array(c.iter().cloned().map(serde_json::Value::String).collect()).to_string()\n\
         \x20       }});"
    );
    plane.emit_call(
        tree,
        code,
        Read::List,
        &[
            session_arg(),
            arg("filters_json", "filters_json", "text::jsonb"),
            arg("page_size_i", "page_size_i", "bigint"),
            arg("offset", "offset", "bigint"),
            include_deleted_arg(tree),
            arg("children_json", "children_json", "text::jsonb"),
        ],
    );
    emit_page_hydration(code, tree, "ListAggregate");
}

/// Decode a paged result (`{total, rows, <batches>}`) and hydrate its rows.
fn emit_page_hydration(code: &mut CodeWriter, tree: &EntityTree, suffix: &str) {
    let entity = &tree.entity_name;
    wln!(
        code,
        "        let mut aggregate: {entity}{suffix} = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;"
    );
    wln!(code, "        let total = aggregate.total as u64;");
    wln!(
        code,
        "        let rows = std::mem::take(&mut aggregate.rows);"
    );
    emit_rows_prefetch_from_aggregate(tree, code, "rows", "        ");
    wln!(
        code,
        "        let mut items = Vec::with_capacity(rows.len());"
    );
    wln!(code, "        for row in rows {{");
    emit_response_expr_prefetched(tree, code, "row", "            ", "            let resp = ");
    wln!(code, "            ;");
    wln!(code, "            items.push(resp);");
    wln!(code, "        }}");
    wln!(code, "        Ok((items, total))");
    wln!(code, "    }}");
}

/// One decoded aggregate struct: `{entity}{suffix}` with `head` fields
/// first, then one field per batched read, named after its query.
fn emit_struct(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
    suffix: &str,
    doc: &str,
    head: &[String],
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(code, "/// {doc}");
    wln!(code, "#[derive(serde::Deserialize)]");
    wln!(code, "struct {entity}{suffix} {{");
    for field in head {
        wln!(code, "    {field},");
    }
    for read in aggregate_reads(tree) {
        wln!(
            code,
            "    {}: Vec<{}>,",
            read.query,
            plane.row_type(tree, &read.query)
        );
    }
    wln!(code, "}}");
}

/// The decoded scoped GET function: the root row (`get_{e}_scoped`'s row
/// struct) and one field per batched read.
pub(crate) fn emit_scoped_aggregate_struct(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    emit_struct(
        plane,
        tree,
        code,
        "ScopedAggregate",
        &format!(
            "One-statement scoped GET (issue #1091): the decoded `{}` result.",
            get_scoped_query_name(tree)
        ),
        &[format!(
            "root: {}",
            plane.row_type(tree, &format!("get_{}_scoped", tree.table_name))
        )],
    );
}

/// The decoded search function: the match total, the hits (`get_{e}`'s row
/// struct, rank order) and one field per batched read.
pub(crate) fn emit_search_aggregate_struct(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    emit_struct(
        plane,
        tree,
        code,
        "SearchAggregate",
        &format!(
            "One-statement search (issue #1091): the decoded `{}` result.",
            search_query_name(tree)
        ),
        &[
            "total: i64".to_string(),
            format!(
                "rows: Vec<{}>",
                plane.row_type(tree, &format!("get_{}", tree.table_name))
            ),
        ],
    );
}

/// `find_aggregate_by_id_scoped(db, session, id, parent_id[, include_deleted])`.
pub(crate) fn emit_adapter_find_aggregate_scoped(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "    async fn find_aggregate_by_id_scoped(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,\n\
         \x20       parent_id: Uuid,",
        plane.conn_type()
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<Option<{entity}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    plane.emit_call(
        tree,
        code,
        Read::GetScoped,
        &[
            session_arg(),
            arg("id", "id", "uuid"),
            arg("parent_id", "parent_id", "uuid"),
            include_deleted_arg(tree),
        ],
    );
    emit_decode(code, tree, "ScopedAggregate");
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Ok(Some(");
    wln!(code, "        ))");
    wln!(code, "    }}");
}

/// `search_aggregate(db, session, query, page, page_size[, include_deleted])`:
/// `search_ids` plus the per-hit hydration as one function call. The page
/// arithmetic is each provider's own `search_ids`'s.
pub(crate) fn emit_adapter_search_aggregate(
    plane: Plane<'_>,
    tree: &EntityTree,
    code: &mut CodeWriter,
) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "    async fn search_aggregate(\n\
         \x20       &self,\n\
         \x20       db: {},\n\
         \x20       session: &str,\n\
         \x20       query: &str,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,",
        plane.conn_type()
    );
    if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
    }
    wln!(
        code,
        "    ) -> Result<(Vec<{entity}Response>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    // Each provider keeps its expanded search's paging: the cornucopia
    // `search_ids` is 1-based, the SeaORM `search_ids` 0-based (as the list).
    let offset = match plane {
        Plane::Cornucopia => "((page.saturating_sub(1)).saturating_mul(page_size)) as i64",
        Plane::SeaOrm(_) => "page.saturating_mul(page_size) as i64",
    };
    wln!(code, "        let offset = {offset};");
    wln!(code, "        let page_size_i = page_size as i64;");
    plane.emit_call(
        tree,
        code,
        Read::Search,
        &[
            session_arg(),
            arg("query.to_string()", "query.to_string()", "text"),
            arg("page_size_i", "page_size_i", "bigint"),
            arg("offset", "offset", "bigint"),
            include_deleted_arg(tree),
        ],
    );
    emit_page_hydration(code, tree, "SearchAggregate");
}

/// The SeaORM plane's row structs (issue #1091 slice 4): the shapes of the
/// cornucopia rows the function's JSON carries, typed the way the shared
/// hydration reads them — a column the queries select as text (numeric,
/// ranges) and a column parsed at the DTO boundary (codelists) decode as
/// `String`, every other column as its entity type. Public with public
/// fields: a field the hydration does not read is not dead code.
pub(crate) fn emit_seaorm_row_structs(tree: &EntityTree, code: &mut CodeWriter) {
    let opt = |ty: &str, nullable: bool| {
        if nullable && !ty.starts_with("Option<") {
            format!("Option<{ty}>")
        } else {
            ty.to_string()
        }
    };
    let is_decimal = |ty: &str| ty == "Decimal" || ty.ends_with("::Decimal");
    wln!(code);
    wln!(
        code,
        "/// A root row of the one-statement reads (issue #1091): `get_{}`'s columns.",
        tree.table_name
    );
    wln!(code, "#[derive(serde::Deserialize)]");
    wln!(code, "pub struct {} {{", root_row_struct(tree));
    wln!(code, "    pub id: Uuid,");
    for col in &tree.direct_columns {
        if col.is_composite_range && col.range_bounds.is_none() {
            continue;
        }
        let ty = if col.dto_rust_type.is_none()
            && is_decimal(&col.rust_type)
            && !col.is_structured_wrapper
        {
            "String".to_string()
        } else {
            col.rust_type.clone()
        };
        wln!(
            code,
            "    pub {}: {},",
            col.field_name,
            opt(&ty, col.is_nullable)
        );
    }
    wln!(code, "    pub created_at: chrono::DateTime<chrono::Utc>,");
    if !tree.append_only {
        wln!(code, "    pub updated_at: chrono::DateTime<chrono::Utc>,");
    }
    if tree.optimistic_lock {
        wln!(code, "    pub lock_version: i64,");
    }
    wln!(code, "}}");
    fn child_type(col: &ChildColumn, opt: &dyn Fn(&str, bool) -> String) -> String {
        if col.range_bounds.is_some() {
            return "Option<String>".to_string();
        }
        let parsed = col.dto_rust_type.is_some()
            || col.rust_type == "Decimal"
            || col.rust_type.ends_with("::Decimal");
        let ty = if parsed {
            "String".to_string()
        } else {
            col.rust_type.clone()
        };
        opt(&ty, col.is_nullable)
    }
    let children = super::repository_emitter::flatten_child_tables(&tree.child_tables);
    for read in aggregate_reads(tree) {
        wln!(code);
        wln!(
            code,
            "/// A `{}` row of the one-statement reads (issue #1091).",
            read.query
        );
        wln!(code, "#[derive(serde::Deserialize)]");
        wln!(code, "pub struct {} {{", row_struct(&read.query));
        if let Some(j) = tree
            .junction_tables
            .iter()
            .find(|j| read.query == format!("list_{}_{}_batch", tree.table_name, j.sql_table_name))
        {
            wln!(code, "    pub batch_parent_id: Uuid,");
            wln!(code, "    pub {}: Uuid,", j.child_fk_column);
        } else if let Some(child) = children
            .iter()
            .find(|c| read.query == format!("list_{}_{}_batch", tree.table_name, c.sql_table_name))
        {
            wln!(code, "    pub id: Uuid,");
            wln!(code, "    pub batch_parent_id: Uuid,");
            for col in &child.columns {
                wln!(
                    code,
                    "    pub {}: {},",
                    col.field_name,
                    child_type(col, &opt)
                );
            }
        }
        wln!(code, "}}");
    }
}
