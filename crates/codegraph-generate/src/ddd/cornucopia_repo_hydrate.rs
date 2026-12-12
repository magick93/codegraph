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
        emit_children_prefetch(tree, code, "hydrate_ids", pad, None);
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
    emit_children_prefetch(tree, code, "hydrate_ids", pad, None);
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
    emit_children_prefetch(tree, code, "hydrate_ids", pad, Some(gate_var));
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
) {
    emit_child_level_prefetch(tree, code, &tree.child_tables, ids_var, pad, gate);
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
            "{pad}    for link in {qmod}::list_{snake}_{junction}_batch().bind(db, &{ids_var}).all().await.map_err(db_err)? {{",
            junction = j.sql_table_name,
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
) {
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
            "{pad}    let rows = {qmod}::list_{snake}_{child_table}_batch().bind(db, &{ids_var}).all().await.map_err(db_err)?;",
            child_table = child.sql_table_name,
        );
        let inner = format!("{pad}    ");
        if !child.child_tables.is_empty() {
            wln!(
                code,
                "{inner}let child_ids: Vec<Uuid> = rows.iter().map(|r| r.id).collect();"
            );
            emit_child_level_prefetch(tree, code, &child.child_tables, "child_ids", &inner, None);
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
        wln!(code, "{pad}}}");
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
