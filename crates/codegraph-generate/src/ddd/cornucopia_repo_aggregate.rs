//! The cornucopia adapter's one-statement GET (issue #1091).
//!
//! `find_aggregate_by_id` calls the generated statement function
//! (`crate::db::statement_fns`) through the unit's function connection: one
//! statement that installs the session and returns the row with every child
//! level as JSON. The JSON decodes into cornucopia's own row structs (they
//! derive `Deserialize`), and the response is hydrated by the same emitter
//! as `find_by_id`, reading each child level from the decoded rows instead
//! of a batched query.

use crate::code_writer::{CodeWriter, wln};
use crate::db::statement_fns::{
    aggregate_reads, get_query_name, get_scoped_query_name, list_query_name, row_struct,
    search_query_name,
};

use super::cornucopia_repo::qmod;
use super::cornucopia_repo_hydrate::{
    emit_response_expr_from_aggregate, emit_response_expr_prefetched,
    emit_rows_prefetch_from_aggregate,
};
use super::repository_emitter::EntityTree;

/// The decoded statement function: the root row (`get_{e}`'s row struct)
/// and one field per batched read, named after its query.
pub(super) fn emit_aggregate_struct(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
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
        "    root: {qmod}::{},",
        row_struct(&format!("get_{}", tree.table_name))
    );
    for read in aggregate_reads(tree) {
        wln!(
            code,
            "    {}: Vec<{qmod}::{}>,",
            read.query,
            row_struct(&read.query)
        );
    }
    wln!(code, "}}");
}

/// `find_aggregate_by_id(db, session, id[, include_deleted])`.
pub(super) fn emit_adapter_find_aggregate(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn find_aggregate_by_id(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,"
    );
    let include_deleted = if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
        "include_deleted"
    } else {
        "false"
    };
    wln!(
        code,
        "    ) -> Result<Option<{entity}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let Some(value) = {qmod}::{}().bind(db, &session, &id, &{include_deleted}).one().await.map_err(db_err)? else {{",
        get_query_name(tree)
    );
    wln!(code, "            return Ok(None);");
    wln!(code, "        }};");
    let mutability = if aggregate_reads(tree).is_empty() {
        ""
    } else {
        "mut "
    };
    wln!(
        code,
        "        let {mutability}aggregate: {entity}Aggregate = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;"
    );
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Ok(Some(");
    wln!(code, "        ))");
    wln!(code, "    }}");
}

/// The decoded list function: the filtered total, the page rows
/// (`list_{e}`'s row struct) and one field per batched read.
pub(super) fn emit_list_aggregate_struct(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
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
        "    rows: Vec<{qmod}::{}>,",
        row_struct(&format!("list_{}", tree.table_name))
    );
    for read in aggregate_reads(tree) {
        wln!(
            code,
            "    {}: Vec<{qmod}::{}>,",
            read.query,
            row_struct(&read.query)
        );
    }
    wln!(code, "}}");
}

/// `list_aggregate(db, session, page, page_size, filters[, include_deleted]
/// [, sort], children)`: `list` as one function call. The filters travel as
/// one JSON object keyed by the list query's filter parameters
/// (`cornucopia_list_filters::list_filter_params`, the one derivation), the
/// sparse fieldset as a JSON array (`None` = every child).
pub(super) fn emit_adapter_list_aggregate(tree: &EntityTree, code: &mut CodeWriter, ux_sort: bool) {
    let entity = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn list_aggregate(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,\n\
         \x20       filters: &std::collections::HashMap<String, String>,"
    );
    let include_deleted = if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
        "include_deleted"
    } else {
        "false"
    };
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
        // As `list`: the cornucopia list SQL takes no dynamic ORDER BY.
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
    wln!(
        code,
        "        let value = {qmod}::{}().bind(db, &session, &filters_json, &page_size_i, &offset, &{include_deleted}, &children_json).one().await.map_err(db_err)?;",
        list_query_name(tree)
    );
    wln!(
        code,
        "        let mut aggregate: {entity}ListAggregate = serde_json::from_value(value)\n\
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
fn emit_struct(tree: &EntityTree, code: &mut CodeWriter, suffix: &str, doc: &str, head: &[String]) {
    let qmod = qmod(tree);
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
            "    {}: Vec<{qmod}::{}>,",
            read.query,
            row_struct(&read.query)
        );
    }
    wln!(code, "}}");
}

/// The decoded scoped GET function: the root row (`get_{e}_scoped`'s row
/// struct) and one field per batched read.
pub(super) fn emit_scoped_aggregate_struct(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    emit_struct(
        tree,
        code,
        "ScopedAggregate",
        &format!(
            "One-statement scoped GET (issue #1091): the decoded `{}` result.",
            get_scoped_query_name(tree)
        ),
        &[format!(
            "root: {qmod}::{}",
            row_struct(&format!("get_{}_scoped", tree.table_name))
        )],
    );
}

/// The decoded search function: the match total, the hits (`get_{e}`'s row
/// struct, rank order) and one field per batched read.
pub(super) fn emit_search_aggregate_struct(tree: &EntityTree, code: &mut CodeWriter) {
    let qmod = qmod(tree);
    emit_struct(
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
                "rows: Vec<{qmod}::{}>",
                row_struct(&format!("get_{}", tree.table_name))
            ),
        ],
    );
}

/// `find_aggregate_by_id_scoped(db, session, id, parent_id[, include_deleted])`.
pub(super) fn emit_adapter_find_aggregate_scoped(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn find_aggregate_by_id_scoped(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       id: Uuid,\n\
         \x20       parent_id: Uuid,"
    );
    let include_deleted = if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
        "include_deleted"
    } else {
        "false"
    };
    wln!(
        code,
        "    ) -> Result<Option<{entity}Response>, Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let Some(value) = {qmod}::{}().bind(db, &session, &id, &parent_id, &{include_deleted}).one().await.map_err(db_err)? else {{",
        get_scoped_query_name(tree)
    );
    wln!(code, "            return Ok(None);");
    wln!(code, "        }};");
    let mutability = if aggregate_reads(tree).is_empty() {
        ""
    } else {
        "mut "
    };
    wln!(
        code,
        "        let {mutability}aggregate: {entity}ScopedAggregate = serde_json::from_value(value)\n\
         \x20           .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {{ Box::new(e) }})?;"
    );
    wln!(code, "        let row = aggregate.root;");
    emit_response_expr_from_aggregate(tree, code, "row", "        ", "        Ok(Some(");
    wln!(code, "        ))");
    wln!(code, "    }}");
}

/// `search_aggregate(db, session, query, page, page_size[, include_deleted])`:
/// `search_ids` plus the per-hit hydration as one function call. The page
/// arithmetic is `search_ids`'s own (1-based).
pub(super) fn emit_adapter_search_aggregate(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    let qmod = qmod(tree);
    wln!(code);
    wln!(
        code,
        "    async fn search_aggregate(\n\
         \x20       &self,\n\
         \x20       db: &C,\n\
         \x20       session: &str,\n\
         \x20       query: &str,\n\
         \x20       page: u64,\n\
         \x20       page_size: u64,"
    );
    let include_deleted = if tree.is_auditable {
        wln!(code, "        include_deleted: bool,");
        "include_deleted"
    } else {
        "false"
    };
    wln!(
        code,
        "    ) -> Result<(Vec<{entity}Response>, u64), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let offset = ((page.saturating_sub(1)).saturating_mul(page_size)) as i64;"
    );
    wln!(code, "        let page_size_i = page_size as i64;");
    wln!(
        code,
        "        let value = {qmod}::{}().bind(db, &session, &query.to_string(), &page_size_i, &offset, &{include_deleted}).one().await.map_err(db_err)?;",
        search_query_name(tree)
    );
    wln!(
        code,
        "        let mut aggregate: {entity}SearchAggregate = serde_json::from_value(value)\n\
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
