//! The one-statement update (issue #1091, Phase 2): `cg_update_{e}`.
//!
//! A flagged PUT calls ONE generated function. It installs the session
//! (as the read functions do), then runs the entity's own generated
//! cornucopia write bodies — `update_{e}`, each child table's
//! `delete_{e}_{child}` + `insert_{e}_{child}` and each junction's
//! `unlink_…` + `link_…` — and returns the GET function's aggregate, which
//! the adapter already decodes. The bodies are read back from the rendered
//! queries file, so the function writes exactly what the expanded path
//! writes.
//!
//! # The patch
//!
//! The function reads the request as one JSON object (`p_patch`) keyed by
//! the QUERY PARAMETERS. The generated Rust builds it from the expressions
//! the cornucopia adapter binds for the same parameters
//! (`ddd::cornucopia_repo::update_patch_entries`), so a value reaches the
//! column as the same text either way. A key is present exactly when the
//! adapter would act on it: a scalar the request sets, a clear flag, a child
//! table or junction the request carries. A missing scalar key binds NULL,
//! which the update body's `COALESCE` reads as "keep".
//!
//! # What it does not cover
//!
//! An entity whose update binds a value the JSON text transport cannot
//! carry to an untyped placeholder (an array, a structured wrapper, a
//! composite range) or whose child replace is not a plain DELETE + INSERT
//! (a contained entity, a range or array child column) keeps the expanded
//! path ([`update_shape_supported`]).

use std::fmt::Write as _;

use super::statement_fns::{
    SESSION_INSTALL, bind, definition_returning, function_name, indent, query_body,
};
use crate::ddd::repository_emitter::{ChildTableInfo, EntityTree};
use crate::error::{Error, Result};

/// Whether the entity's update can run as one function call: an updatable,
/// non-append-only entity whose update and child replace bind only
/// text-castable scalars.
#[must_use]
pub fn update_shape_supported(tree: &EntityTree) -> bool {
    if !tree.has_update || tree.append_only {
        return false;
    }
    let direct_ok = tree.direct_columns.iter().all(|c| {
        if c.is_workflow_managed || c.is_media {
            return true;
        }
        !(c.is_structured_wrapper
            || c.is_composite_range
            || c.range_bounds.is_some()
            || c.is_array
            || c.rust_type.starts_with("Vec<"))
    });
    direct_ok && children_supported(&tree.child_tables)
}

fn children_supported(children: &[ChildTableInfo]) -> bool {
    children.iter().all(|child| {
        if child.is_media || !super::statement_fns::is_read_child(child) {
            return true;
        }
        !child.is_back_ref
            && child
                .columns
                .iter()
                .all(|c| c.range_bounds.is_none() && !c.rust_type.starts_with("Vec<"))
            && children_supported(&child.child_tables)
    })
}

/// Whether the entity's create can run as one function call: a creatable
/// entity whose create and child inserts bind only text-castable scalars
/// (the update's shape rule, over the create's columns).
#[must_use]
pub fn create_shape_supported(tree: &EntityTree) -> bool {
    if !tree.has_create {
        return false;
    }
    let direct_ok = tree.direct_columns.iter().all(|c| {
        if c.is_workflow_managed || c.is_media {
            return true;
        }
        !(c.is_structured_wrapper
            || c.is_composite_range
            || c.range_bounds.is_some()
            || c.is_array
            || c.rust_type.starts_with("Vec<"))
    });
    direct_ok && children_supported(&tree.child_tables)
}

/// Whether the entity's delete can run as one function call: a deletable
/// entity whose delete is the single `delete_{e}` statement (no lifecycle
/// propagation step runs before it).
#[must_use]
pub fn delete_shape_supported(tree: &EntityTree) -> bool {
    tree.has_delete && tree.propagation.soft.is_empty() && tree.propagation.hard.is_empty()
}

/// The parameters of the generated query `name`, from its `--!` header
/// (the cornucopia nullable marker stripped).
pub(crate) fn query_params(queries: &str, name: &str) -> Result<Vec<String>> {
    let header = format!("--! {name}");
    let rest = queries
        .lines()
        .find_map(|l| {
            l.strip_prefix(&header)
                .filter(|rest| rest.is_empty() || rest.starts_with(' '))
        })
        .ok_or_else(|| {
            Error::Config(format!(
                "db_statement_functions: the generated query `{name}` is missing"
            ))
        })?;
    // A query without parameters (`--! create_x : (id)`, the defaults-only
    // create) has no `(…)` list before its row type.
    let Some(inner) = rest.trim_start().strip_prefix('(') else {
        return Ok(Vec::new());
    };
    let inner = inner.split(')').next().unwrap_or("");
    Ok(inner
        .split(',')
        .map(|p| p.trim().trim_end_matches('?').to_string())
        .filter(|p| !p.is_empty())
        .collect())
}

/// The update function: `(p_session jsonb, p_id uuid, p_patch jsonb)` →
/// the GET aggregate (`get_function`, its qualified name) of the updated
/// row, NULL when no row was updated (missing, deleted, or not visible).
pub(crate) fn update_function(
    tree: &EntityTree,
    queries: &str,
    get_function: &str,
) -> Result<(String, String)> {
    let snake = &tree.table_name;
    let update = format!("update_{snake}");
    let mut sql = query_body(queries, &update)?;
    for param in query_params(queries, &update)? {
        let value = if param == "id" {
            "p_id".to_string()
        } else {
            format!("(p_patch->>'{param}')")
        };
        sql = bind(&sql, &param, &value);
    }
    let mut declare = String::from("    v_n bigint;\n    v_previous jsonb;\n");
    let mut body = String::from(SESSION_INSTALL);
    // `p_previous` (issue #1091): the pre-write aggregate, read in the same
    // transaction before the write, for an event that binds the previous
    // state. A versioned entity reads it after the row lock below.
    let previous_read = format!(
        "    IF p_previous THEN\n\
         \x20       v_previous := {get_function}(p_session, p_id, false);\n\
         \x20   END IF;\n"
    );
    if tree.optimistic_lock {
        // Issue #1091: lock the live row and read its version; a stale
        // `p_expected` writes nothing and returns the current version (the
        // adapter's `StaleVersion`). Then the bump query's body — the
        // expanded path's own statement.
        let table = format!("\"{}\".\"{}\"", tree.schema_name, tree.table_name);
        let live = tree
            .soft_delete()
            .map(|marker| marker.sql_live(&format!("\"{}\"", marker.column)));
        let bump = bind(
            &query_body(queries, &format!("bump_version_{snake}"))?,
            "id",
            "p_id",
        );
        declare.push_str("    v_prev bigint;\n");
        let _ = write!(
            body,
            "{};\n\
             \x20   IF NOT FOUND THEN\n\
             \x20       RETURN NULL;\n\
             \x20   END IF;\n\
             \x20   IF p_expected IS NOT NULL AND p_expected <> v_prev THEN\n\
             \x20       RETURN jsonb_build_object('stale_version', v_prev);\n\
             \x20   END IF;\n\
             {previous_read}\
             {} INTO v_prev;\n",
            indent(
                &super::lock_version::lock_sql(&table, "p_id", live.as_deref(), "v_prev"),
                4
            ),
            indent(&bump, 4)
        );
    } else {
        body.push_str(&previous_read);
    }
    let _ = write!(
        body,
        "{};\n\
         \x20   GET DIAGNOSTICS v_n = ROW_COUNT;\n\
         \x20   IF v_n = 0 THEN\n\
         \x20       RETURN NULL;\n\
         \x20   END IF;\n",
        indent(&sql, 4)
    );
    let mut counter = 0usize;
    for child in &tree.child_tables {
        if child.is_media || !super::statement_fns::is_read_child(child) {
            continue;
        }
        let field = child.field_name.trim_start_matches("r#");
        let delete = bind(
            &query_body(queries, &format!("delete_{snake}_{}", child.sql_table_name))?,
            &child.parent_fk_column,
            "p_id",
        );
        let _ = write!(
            body,
            "    IF p_patch ? '{field}' THEN\n{};\n",
            indent(&delete, 8)
        );
        emit_child_rows(
            tree,
            queries,
            child,
            &format!("p_patch->'{field}'"),
            "p_id",
            2,
            &mut counter,
            &mut declare,
            &mut body,
        )?;
        body.push_str("    END IF;\n");
    }
    for j in &tree.junction_tables {
        let field = j.field_name.trim_start_matches("r#");
        let unlink = bind(
            &query_body(queries, &format!("unlink_{snake}_{}", j.sql_table_name))?,
            &j.parent_fk_column,
            "p_id",
        );
        let row = format!("r{counter}");
        counter += 1;
        let _ = writeln!(declare, "    {row} record;");
        let link = bind(
            &bind(
                &query_body(queries, &format!("link_{snake}_{}", j.sql_table_name))?,
                &j.parent_fk_column,
                "p_id",
            ),
            &j.child_fk_column,
            &format!("(({row}.value #>> '{{}}')::uuid)"),
        );
        let _ = write!(
            body,
            "    IF p_patch ? '{field}' THEN\n{};\n\
             \x20       FOR {row} IN SELECT value FROM jsonb_array_elements(coalesce(p_patch->'{field}', '[]'::jsonb)) LOOP\n\
             {};\n\
             \x20       END LOOP;\n\
             \x20   END IF;\n",
            indent(&unlink, 8),
            indent(&link, 12),
        );
    }
    let params = if tree.optimistic_lock {
        "(p_session jsonb, p_id uuid, p_patch jsonb, p_expected bigint, p_previous boolean)"
    } else {
        "(p_session jsonb, p_id uuid, p_patch jsonb, p_previous boolean)"
    };
    // A NULL aggregate (no row updated) stays NULL after the merge.
    let create = definition_returning(
        params,
        &declare,
        &body,
        &format!(
            "{get_function}(p_session, p_id, false)\n\
             \x20       || CASE WHEN v_previous IS NULL THEN '{{}}'::jsonb\n\
             \x20               ELSE jsonb_build_object('previous', v_previous) END"
        ),
    );
    Ok((
        function_name(tree, &format!("cg_update_{snake}"), &create),
        create,
    ))
}

/// The create function: `(p_session jsonb, p_body jsonb[, p_parent_id
/// uuid])` → the GET aggregate of the created row. It runs the entity's own
/// `create_{e}` body (each parameter read from `p_body`, the parent FK of a
/// child entity from `p_parent_id`), then every child table's inserts and
/// every junction's links, as the expanded create does.
pub(crate) fn create_function(
    tree: &EntityTree,
    queries: &str,
    get_function: &str,
) -> Result<(String, String)> {
    let snake = &tree.table_name;
    let mut declare = String::from("    v_id uuid;\n");
    let mut body = String::from(SESSION_INSTALL);
    create_steps(tree, queries, "p_body", &mut declare, &mut body)?;
    let create = definition_returning(
        create_params(tree, "p_body"),
        &declare,
        &body,
        &format!("{get_function}(p_session, v_id, false)"),
    );
    Ok((
        function_name(tree, &format!("cg_create_{snake}"), &create),
        create,
    ))
}

/// The function's parameter list: the session, the request (`p_body` or
/// `p_items`), then a child entity's parent id.
fn create_params(tree: &EntityTree, request: &str) -> &'static str {
    match (tree.parent_ref.is_some(), request) {
        (true, "p_items") => "(p_session jsonb, p_items jsonb, p_parent_id uuid)",
        (false, "p_items") => "(p_session jsonb, p_items jsonb)",
        (true, _) => "(p_session jsonb, p_body jsonb, p_parent_id uuid)",
        (false, _) => "(p_session jsonb, p_body jsonb)",
    }
}

/// One item's create (4-space indented), reading the request from the JSON
/// object `source`: the entity's own `create_{e}` body `INTO v_id`, then
/// every child table's inserts and every junction's links.
fn create_steps(
    tree: &EntityTree,
    queries: &str,
    source: &str,
    declare: &mut String,
    body: &mut String,
) -> Result<()> {
    let snake = &tree.table_name;
    let create_query = format!("create_{snake}");
    let mut sql = query_body(queries, &create_query)?;
    for param in query_params(queries, &create_query)? {
        let value = if param == "parent_id" {
            "p_parent_id".to_string()
        } else {
            format!("({source}->>'{param}')")
        };
        sql = bind(&sql, &param, &value);
    }
    let _ = writeln!(body, "{} INTO v_id;", indent(&sql, 4));
    let mut counter = 0usize;
    for child in &tree.child_tables {
        if child.is_media || !super::statement_fns::is_read_child(child) {
            continue;
        }
        let field = child.field_name.trim_start_matches("r#");
        emit_child_rows(
            tree,
            queries,
            child,
            &format!("{source}->'{field}'"),
            "v_id",
            1,
            &mut counter,
            declare,
            body,
        )?;
    }
    for j in &tree.junction_tables {
        let field = j.field_name.trim_start_matches("r#");
        let row = format!("r{counter}");
        counter += 1;
        let _ = writeln!(declare, "    {row} record;");
        let link = bind(
            &bind(
                &query_body(queries, &format!("link_{snake}_{}", j.sql_table_name))?,
                &j.parent_fk_column,
                "v_id",
            ),
            &j.child_fk_column,
            &format!("(({row}.value #>> '{{}}')::uuid)"),
        );
        let _ = write!(
            body,
            "    FOR {row} IN SELECT value FROM jsonb_array_elements(coalesce({source}->'{field}', '[]'::jsonb)) LOOP\n\
             {};\n\
             \x20   END LOOP;\n",
            indent(&link, 8),
        );
    }
    Ok(())
}

/// The bulk create function: `(p_session jsonb, p_items jsonb[, p_parent_id
/// uuid])` → a JSON array with one entry per item, in order: `{"ok": <the
/// GET aggregate>}` or `{"err": {"code", "message", "constraint"}}`. Each
/// item runs the single create's steps inside its own `BEGIN … EXCEPTION`
/// block (a subtransaction), so a failing item rolls back alone — the
/// expanded path's one transaction per item.
pub(crate) fn bulk_create_function(
    tree: &EntityTree,
    queries: &str,
    get_function: &str,
) -> Result<(String, String)> {
    let snake = &tree.table_name;
    let mut declare = String::from(
        "    v_id uuid;\n    v_body jsonb;\n    v_out jsonb := '[]'::jsonb;\n    \
         v_code text;\n    v_msg text;\n    v_con text;\n",
    );
    let mut steps = String::new();
    create_steps(tree, queries, "v_body", &mut declare, &mut steps)?;
    let mut body = String::from(SESSION_INSTALL);
    let _ = write!(
        body,
        "    FOR i IN 0 .. coalesce(jsonb_array_length(p_items), 0) - 1 LOOP\n\
         \x20       BEGIN\n\
         \x20           v_body := p_items->i;\n\
         {}\n\
         \x20           v_out := v_out || jsonb_build_array(jsonb_build_object('ok', {get_function}(p_session, v_id, false)));\n\
         \x20       EXCEPTION WHEN OTHERS THEN\n\
         \x20           GET STACKED DIAGNOSTICS v_code = RETURNED_SQLSTATE, v_msg = MESSAGE_TEXT, v_con = CONSTRAINT_NAME;\n\
         \x20           v_out := v_out || jsonb_build_array(jsonb_build_object('err', jsonb_build_object('code', v_code, 'message', v_msg, 'constraint', nullif(v_con, ''))));\n\
         \x20       END;\n\
         \x20   END LOOP;\n",
        indent(steps.trim_end_matches('\n'), 8),
    );
    let bulk = definition_returning(create_params(tree, "p_items"), &declare, &body, "v_out");
    Ok((
        function_name(tree, &format!("cg_bulk_create_{snake}"), &bulk),
        bulk,
    ))
}

/// The delete function: `(p_session jsonb, p_id uuid)` → JSON `true` when a
/// row was deleted (the entity's own `delete_{e}` body: a soft delete marks
/// the row, a hard one removes it and its children by FK cascade), `false`
/// when none was (missing, already deleted, or not visible).
pub(crate) fn delete_function(tree: &EntityTree, queries: &str) -> Result<(String, String)> {
    let snake = &tree.table_name;
    let sql = bind(
        &query_body(queries, &format!("delete_{snake}"))?,
        "id",
        "p_id",
    );
    let mut body = String::from(SESSION_INSTALL);
    let _ = write!(
        body,
        "{};\n\
         \x20   GET DIAGNOSTICS v_n = ROW_COUNT;\n",
        indent(&sql, 4)
    );
    let create = definition_returning(
        "(p_session jsonb, p_id uuid)",
        "    v_n bigint;\n",
        &body,
        "to_jsonb(v_n > 0)",
    );
    Ok((
        function_name(tree, &format!("cg_delete_{snake}"), &create),
        create,
    ))
}

/// Insert the rows of `child` held at the JSON path `source` (an array, or
/// one object for a single-valued child), each under `parent_id`, then
/// their own children.
#[allow(clippy::too_many_arguments)]
fn emit_child_rows(
    tree: &EntityTree,
    queries: &str,
    child: &ChildTableInfo,
    source: &str,
    parent_id: &str,
    depth: usize,
    counter: &mut usize,
    declare: &mut String,
    body: &mut String,
) -> Result<()> {
    let snake = &tree.table_name;
    let row = format!("r{counter}");
    let id = format!("v_c{counter}");
    *counter += 1;
    let _ = writeln!(declare, "    {row} record;\n    {id} uuid;");
    let insert = format!("insert_{snake}_{}", child.sql_table_name);
    let mut sql = query_body(queries, &insert)?;
    for param in query_params(queries, &insert)? {
        let value = if param == "id" {
            id.clone()
        } else if param == child.parent_fk_column {
            parent_id.to_string()
        } else {
            format!("({row}.value->>'{param}')")
        };
        sql = bind(&sql, &param, &value);
    }
    let pad = "    ".repeat(depth);
    // An array child loops over its elements; a single-valued one reads
    // the object itself (JSON null or a missing key inserts nothing).
    let rows = if child.is_array {
        format!("SELECT value FROM jsonb_array_elements(coalesce({source}, '[]'::jsonb))")
    } else {
        format!("SELECT {source} AS value WHERE jsonb_typeof({source}) = 'object'")
    };
    let _ = write!(
        body,
        "{pad}FOR {row} IN {rows} LOOP\n\
         {pad}    {id} := gen_random_uuid();\n\
         {};\n",
        indent(&sql, (depth + 1) * 4),
    );
    for grandchild in &child.child_tables {
        if grandchild.is_media || !super::statement_fns::is_read_child(grandchild) {
            continue;
        }
        let field = grandchild.field_name.trim_start_matches("r#");
        emit_child_rows(
            tree,
            queries,
            grandchild,
            &format!("{row}.value->'{field}'"),
            &id,
            depth + 1,
            counter,
            declare,
            body,
        )?;
    }
    let _ = writeln!(body, "{pad}END LOOP;");
    Ok(())
}

#[cfg(test)]
#[path = "statement_fns_write_tests.rs"]
mod tests;
