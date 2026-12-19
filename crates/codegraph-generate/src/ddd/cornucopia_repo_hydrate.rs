//! Cornucopia response hydration (issue #997): batched child reads.
//!
//! Split out of `cornucopia_repo.rs` (issue #751 file budget). Every child
//! level is read with ONE `list_{e}_{child}_batch` statement (`= ANY(...)`)
//! for all of its parents and grouped in memory, so the statement count of a
//! get or a list page is constant in its row count.

use crate::code_writer::{CodeWriter, wln};

use super::cornucopia_repo::qmod;
use super::repository_emitter::{
    ChildColumn, ChildTableInfo, EntityTree, emit_child_field_population, emit_entity_to_dto_field,
};

/// Where a batched child read's rows come from.
#[derive(Clone, Copy)]
enum Source {
    /// Its `list_{e}_{child}_batch` statement.
    Query,
    /// The decoded statement function (issue #1091): the `aggregate`
    /// variable's field named after that query.
    Aggregate,
}

/// The rows of batched read `query` (bound to `ids_var` when queried).
fn batch_rows(source: Source, qmod: &str, query: &str, ids_var: &str) -> String {
    match source {
        Source::Query => {
            format!("{qmod}::{query}().bind(db, &{ids_var}).all().await.map_err(db_err)?")
        }
        Source::Aggregate => format!("std::mem::take(&mut aggregate.{query})"),
    }
}

/// [`emit_response_expr`] over a decoded statement function (issue #1091):
/// the children come from the `aggregate` variable, whose fields hold every
/// batched read's rows ([`crate::db::statement_fns::aggregate_reads`]).
pub(crate) fn emit_response_expr_from_aggregate(
    tree: &EntityTree,
    code: &mut CodeWriter,
    row_var: &str,
    pad: &str,
    prefix: &str,
) {
    if needs_child_prefetch(tree) {
        wln!(
            code,
            "{pad}let hydrate_ids: Vec<Uuid> = Vec::from([{row_var}.id]);"
        );
        emit_children_prefetch(tree, code, "hydrate_ids", pad, None, Source::Aggregate);
    }
    emit_response_expr_prefetched(tree, code, row_var, pad, prefix);
}

/// Emit a response construction expression for ONE row: the batched child
/// prefetch keyed on `{row_var}.id` + the `{Entity}Response { ... }` struct
/// literal. The caller supplies the prefix (`Ok(Some(`, `let resp = `) and
/// closing punctuation.
///
/// Issue #997: every child level is read with ONE `= ANY(...)` statement
/// (`list_{e}_{child}_batch`), never one statement per child row, so a get
/// costs one round trip per child table whatever its row count. Row loops
/// hoist the prefetch over the whole page instead ([`emit_rows_prefetch`] +
/// [`emit_response_expr_prefetched`]).
pub(crate) fn emit_response_expr(
    tree: &EntityTree,
    code: &mut CodeWriter,
    row_var: &str,
    pad: &str,
    prefix: &str,
) {
    if needs_child_prefetch(tree) {
        wln!(
            code,
            "{pad}let hydrate_ids: Vec<Uuid> = Vec::from([{row_var}.id]);"
        );
        emit_children_prefetch(tree, code, "hydrate_ids", pad, None, Source::Query);
    }
    emit_response_expr_prefetched(tree, code, row_var, pad, prefix);
}

/// Whether `tree` hydrates anything through a child or junction query (an
/// entity with neither emits byte-identical code to pre-#997).
pub(crate) fn needs_child_prefetch(tree: &EntityTree) -> bool {
    !tree.junction_tables.is_empty()
        || tree
            .child_tables
            .iter()
            .any(|c| !(c.columns.is_empty() && c.child_tables.is_empty()))
}

/// Hoisted prefetch for a row loop (issue #997): collect the page's ids from
/// `{rows_var}` and load every child level for all of them at once. Pair with
/// [`emit_response_expr_prefetched`] inside the loop.
pub(crate) fn emit_rows_prefetch(
    tree: &EntityTree,
    code: &mut CodeWriter,
    rows_var: &str,
    pad: &str,
) {
    if !needs_child_prefetch(tree) {
        return;
    }
    wln!(
        code,
        "{pad}let hydrate_ids: Vec<Uuid> = {rows_var}.iter().map(|r| r.id).collect();"
    );
    emit_children_prefetch(tree, code, "hydrate_ids", pad, None, Source::Query);
}

/// [`emit_rows_prefetch`] for a list page whose sparse fieldset (issue
/// #1002, `?fields[{type}]=…`) names the child collections to hydrate: each
/// top-level child table and junction is read only when `{gate_var}`
/// (`Option<&HashSet<String>>`, `None` = all) admits its field, so a
/// root-only page costs count + page and nothing else. Grandchild levels of
/// a skipped child are skipped with it; a skipped field stays empty.
pub(crate) fn emit_rows_prefetch_gated(
    tree: &EntityTree,
    code: &mut CodeWriter,
    rows_var: &str,
    pad: &str,
    gate_var: &str,
) {
    if !needs_child_prefetch(tree) {
        wln!(code, "{pad}let _ = {gate_var};");
        return;
    }
    wln!(
        code,
        "{pad}let hydrate_ids: Vec<Uuid> = {rows_var}.iter().map(|r| r.id).collect();"
    );
    emit_children_prefetch(
        tree,
        code,
        "hydrate_ids",
        pad,
        Some(gate_var),
        Source::Query,
    );
}

/// [`emit_rows_prefetch`] over a decoded list function (issue #1091): every
/// child level of the page comes from the `aggregate` variable. The sparse
/// fieldset was applied by the function (a skipped field's rows are empty).
pub(crate) fn emit_rows_prefetch_from_aggregate(
    tree: &EntityTree,
    code: &mut CodeWriter,
    rows_var: &str,
    pad: &str,
) {
    if !needs_child_prefetch(tree) {
        return;
    }
    wln!(
        code,
        "{pad}let hydrate_ids: Vec<Uuid> = {rows_var}.iter().map(|r| r.id).collect();"
    );
    emit_children_prefetch(tree, code, "hydrate_ids", pad, None, Source::Aggregate);
}

/// The guard of one top-level batch read: non-empty parents, and (when
/// gated) the sparse fieldset admits `field`.
fn batch_guard(ids_var: &str, gate: Option<&str>, field: &str) -> String {
    match gate {
        Some(g) => format!(
            "!{ids_var}.is_empty() && {g}.is_none_or(|c| c.contains(\"{}\"))",
            field.trim_start_matches("r#")
        ),
        None => format!("!{ids_var}.is_empty()"),
    }
}

/// The response literal for one row whose children were prefetched into the
/// `{field}_by_parent` maps ([`emit_rows_prefetch`] or the single-row
/// [`emit_response_expr`]).
pub(crate) fn emit_response_expr_prefetched(
    tree: &EntityTree,
    code: &mut CodeWriter,
    row_var: &str,
    pad: &str,
    prefix: &str,
) {
    emit_take_child_rows(code, &tree.child_tables, &format!("{row_var}.id"), pad);
    // Junction reads (issue #539): linked ids hydrate the same array field
    // the create/update DTO accepts.
    for j in &tree.junction_tables {
        wln!(
            code,
            "{pad}let {field}_rows: Vec<uuid::Uuid> = {field}_by_parent.remove(&{row_var}.id).unwrap_or_default();",
            field = j.field_name,
        );
    }
    wln!(code);
    wln!(code, "{pad}{prefix}{}Response {{", tree.entity_name);
    wln!(code, "{pad}    id: {row_var}.id,");
    for col in &tree.direct_columns {
        if col.is_composite_range && col.range_bounds.is_none() {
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
    if tree.optimistic_lock {
        wln!(code, "{pad}    lock_version: {row_var}.lock_version,");
    }
    // DTO fields the tree does not load (e.g. base-inherited junction arrays
    // under nested composition nodes) default to None instead of failing E0063.
    wln!(code, "{pad}    ..Default::default()");
    wln!(code, "{pad}}}");
}

/// Bind each child collection's `{field}_rows` for the parent keyed by
/// `key_expr`, taking it out of the prefetched `{field}_by_parent` map.
fn emit_take_child_rows(
    code: &mut CodeWriter,
    children: &[ChildTableInfo],
    key_expr: &str,
    pad: &str,
) {
    for child in children {
        if child.columns.is_empty() && child.child_tables.is_empty() {
            wln!(
                code,
                "{pad}let {field}_rows: Vec<{struct_name}Response> = Vec::new();",
                field = child.field_name,
                struct_name = child.struct_name,
            );
        } else {
            wln!(
                code,
                "{pad}let {field}_rows = {field}_by_parent.remove(&{key_expr}).unwrap_or_default();",
                field = child.field_name,
            );
        }
    }
}

/// Emit the batched prefetch for the root's children and junctions keyed by
/// the `Vec<Uuid>` named `ids_var`.
fn emit_children_prefetch(
    tree: &EntityTree,
    code: &mut CodeWriter,
    ids_var: &str,
    pad: &str,
    gate: Option<&str>,
    source: Source,
) {
    if matches!(source, Source::Query)
        && level_is_pipelined(tree, &tree.child_tables, tree.junction_tables.len())
    {
        emit_pipelined_level(tree, code, &tree.child_tables, true, ids_var, pad, gate);
        return;
    }
    emit_child_level_prefetch(tree, code, &tree.child_tables, ids_var, pad, gate, source);
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    for j in &tree.junction_tables {
        wln!(
            code,
            "{pad}let mut {field}_by_parent: std::collections::HashMap<Uuid, Vec<uuid::Uuid>> = std::collections::HashMap::new();",
            field = j.field_name,
        );
        wln!(
            code,
            "{pad}if {} {{",
            batch_guard(ids_var, gate, &j.field_name)
        );
        wln!(
            code,
            "{pad}    for link in {} {{",
            batch_rows(
                source,
                &qmod,
                &format!("list_{snake}_{}_batch", j.sql_table_name),
                ids_var
            ),
        );
        wln!(
            code,
            "{pad}        {field}_by_parent.entry(link.batch_parent_id).or_default().push(link.{cfk});",
            field = j.field_name,
            cfk = j.child_fk_column,
        );
        wln!(code, "{pad}    }}");
        wln!(code, "{pad}}}");
    }
}

/// Emit one child level's batched reads (issue #997): ONE
/// `list_{e}_{child}_batch` statement for every parent in `ids_var`, the
/// next level prefetched for all of that level's rows, then the responses
/// grouped by `batch_parent_id` into `{field}_by_parent`.
fn emit_child_level_prefetch(
    tree: &EntityTree,
    code: &mut CodeWriter,
    children: &[ChildTableInfo],
    ids_var: &str,
    pad: &str,
    gate: Option<&str>,
    source: Source,
) {
    if matches!(source, Source::Query) && level_is_pipelined(tree, children, 0) {
        emit_pipelined_level(tree, code, children, false, ids_var, pad, gate);
        return;
    }
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    for child in children {
        if child.columns.is_empty() && child.child_tables.is_empty() {
            continue;
        }
        let field = &child.field_name;
        let struct_name = &child.struct_name;
        wln!(
            code,
            "{pad}let mut {field}_by_parent: std::collections::HashMap<Uuid, Vec<{struct_name}Response>> = std::collections::HashMap::new();"
        );
        wln!(code, "{pad}if {} {{", batch_guard(ids_var, gate, field));
        wln!(
            code,
            "{pad}    let rows = {};",
            batch_rows(
                source,
                &qmod,
                &format!("list_{snake}_{}_batch", child.sql_table_name),
                ids_var
            ),
        );
        emit_child_rows_grouping(tree, code, child, &format!("{pad}    "), source);
        wln!(code, "{pad}}}");
    }
}

/// The child tables of a level that are read (content-free ones are not).
fn read_children(children: &[ChildTableInfo]) -> impl Iterator<Item = &ChildTableInfo> {
    children
        .iter()
        .filter(|c| !(c.columns.is_empty() && c.child_tables.is_empty()))
}

/// Whether a level's batch reads go out together (issue #1086): the tree is
/// pipelined and the level reads at least two tables. A single read keeps
/// the sequential form byte for byte.
fn level_is_pipelined(tree: &EntityTree, children: &[ChildTableInfo], junctions: usize) -> bool {
    tree.pipelined_reads && read_children(children).count() + junctions > 1
}

/// One child level's batch reads in ONE round trip (issue #1086): every
/// table of the level (and, at the root, every junction) is read for all
/// parents in `ids_var` by one `try_join!`, then each result is grouped as
/// the sequential form groups it. Deeper levels follow, one round trip each.
fn emit_pipelined_level(
    tree: &EntityTree,
    code: &mut CodeWriter,
    children: &[ChildTableInfo],
    with_junctions: bool,
    ids_var: &str,
    pad: &str,
    gate: Option<&str>,
) {
    let qmod = qmod(tree);
    let snake = &tree.table_name;
    let read: Vec<&ChildTableInfo> = read_children(children).collect();
    let junctions = if with_junctions {
        tree.junction_tables.as_slice()
    } else {
        &[]
    };
    let mut results = Vec::new();
    let mut reads = Vec::new();
    for child in &read {
        results.push(format!("{}_batch", child.field_name));
        reads.push((
            batch_guard(ids_var, gate, &child.field_name),
            format!("list_{snake}_{}_batch", child.sql_table_name),
        ));
    }
    for j in junctions {
        results.push(format!("{}_batch", j.field_name));
        reads.push((
            batch_guard(ids_var, gate, &j.field_name),
            format!("list_{snake}_{}_batch", j.sql_table_name),
        ));
    }
    wln!(
        code,
        "{pad}// This level's reads go out together: one round trip (issue #1086)."
    );
    wln!(
        code,
        "{pad}let ({}) = futures::try_join!(",
        results.join(", ")
    );
    for (guard, query) in &reads {
        wln!(code, "{pad}    async {{");
        wln!(code, "{pad}        if {guard} {{");
        wln!(
            code,
            "{pad}            {qmod}::{query}().bind(db, &{ids_var}).all().await.map(Some)"
        );
        wln!(code, "{pad}        }} else {{");
        wln!(code, "{pad}            Ok(None)");
        wln!(code, "{pad}        }}");
        wln!(code, "{pad}    }},");
    }
    wln!(code, "{pad}).map_err(db_err)?;");
    for child in &read {
        let field = &child.field_name;
        let struct_name = &child.struct_name;
        wln!(
            code,
            "{pad}let mut {field}_by_parent: std::collections::HashMap<Uuid, Vec<{struct_name}Response>> = std::collections::HashMap::new();"
        );
        wln!(code, "{pad}if let Some(rows) = {field}_batch {{");
        emit_child_rows_grouping(tree, code, child, &format!("{pad}    "), Source::Query);
        wln!(code, "{pad}}}");
    }
    for j in junctions {
        wln!(
            code,
            "{pad}let mut {field}_by_parent: std::collections::HashMap<Uuid, Vec<uuid::Uuid>> = std::collections::HashMap::new();",
            field = j.field_name,
        );
        wln!(code, "{pad}if let Some(links) = {}_batch {{", j.field_name);
        wln!(code, "{pad}    for link in links {{");
        wln!(
            code,
            "{pad}        {field}_by_parent.entry(link.batch_parent_id).or_default().push(link.{cfk});",
            field = j.field_name,
            cfk = j.child_fk_column,
        );
        wln!(code, "{pad}    }}");
        wln!(code, "{pad}}}");
    }
}

/// Group one child level's `rows` by parent into `{field}_by_parent`,
/// prefetching the next level for all of them first.
fn emit_child_rows_grouping(
    tree: &EntityTree,
    code: &mut CodeWriter,
    child: &ChildTableInfo,
    inner: &str,
    source: Source,
) {
    let field = &child.field_name;
    let struct_name = &child.struct_name;
    {
        let inner = inner.to_string();
        if !child.child_tables.is_empty() {
            wln!(
                code,
                "{inner}let child_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();"
            );
            emit_child_level_prefetch(
                tree,
                code,
                &child.child_tables,
                "child_ids",
                &inner,
                None,
                source,
            );
        }
        wln!(code, "{inner}for child_row in rows {{");
        emit_take_child_rows(
            code,
            &child.child_tables,
            "child_row.id",
            &format!("{inner}    "),
        );
        wln!(
            code,
            "{inner}    {field}_by_parent.entry(child_row.batch_parent_id).or_default().push({struct_name}Response {{"
        );
        for col in &child.columns {
            emit_child_col_read_value_cornucopia(code, col, &format!("{inner}        "));
        }
        emit_child_field_population(code, &child.child_tables, &format!("{inner}        "));
        // Child DTO fields the cornucopia read does not load (nested junction
        // arrays etc.) default to None instead of failing E0063.
        wln!(code, "{inner}        ..Default::default()");
        wln!(code, "{inner}    }});");
        wln!(code, "{inner}}}");
    }
}

/// Emit a single child column mapping from a typed Cornucopia row.
fn emit_child_col_read_value_cornucopia(code: &mut CodeWriter, col: &ChildColumn, pad: &str) {
    if let Some(bounds) = &col.range_bounds {
        // A composite range → its two modeled fields (issue #1053).
        let literal = format!("child_row.{}.as_deref()", col.field_name);
        for field in [&bounds.start, &bounds.end] {
            wln!(
                code,
                "{pad}{name}: {expr},",
                name = field.dto_field,
                expr = crate::composite_range::read_expr(bounds, field, &literal),
            );
        }
        return;
    }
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
