//! The update patch of a one-statement update (issue #1091, Phase 2).
//!
//! `cg_update_{e}` (`db::statement_fns_write`) reads the request as one JSON
//! object keyed by the generated queries' parameters. This module emits the
//! Rust that builds it, `{e}_update_patch(&cmd)`, from the expressions the
//! cornucopia adapter binds to the same parameters
//! (`cornucopia_repo::update_bind_entries`, `child_bind_expr`), so a column
//! receives the same text on both paths. Both repository planes emit it.
//!
//! A key is present exactly when the expanded path acts on it: a scalar the
//! request sets (a missing key binds NULL, which `COALESCE` keeps), a clear
//! flag that is set, and a child table or junction the request carries.

use crate::code_writer::{CodeWriter, wln};
use crate::ddd::cornucopia_repo::{child_bind_expr, create_bind_expr, update_bind_entries};
use crate::ddd::repository_emitter::{ChildTableInfo, EntityTree};

/// The name of the generated patch builder.
#[must_use]
pub fn patch_fn_name(tree: &EntityTree) -> String {
    format!("{}_update_patch", tree.table_name)
}

/// The top-level patch keys, in emission order (the scalar parameters of
/// `update_{e}` after `id`, then each written child table and junction).
#[must_use]
pub fn patch_keys(tree: &EntityTree) -> Vec<String> {
    let mut keys: Vec<String> = update_bind_entries(tree)
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    keys.extend(written_children(&tree.child_tables).map(field_key));
    keys.extend(
        tree.junction_tables
            .iter()
            .map(|j| j.field_name.trim_start_matches("r#").to_string()),
    );
    keys
}

fn field_key(child: &ChildTableInfo) -> String {
    child.field_name.trim_start_matches("r#").to_string()
}

/// The child tables an update replaces (the adapter's `emit_child_replace`
/// rule: media references and content-free tables are not).
fn written_children(children: &[ChildTableInfo]) -> impl Iterator<Item = &ChildTableInfo> {
    children
        .iter()
        .filter(|c| !c.is_media && !(c.columns.is_empty() && c.child_tables.is_empty()))
}

/// Emit `fn {e}_update_patch(cmd: &Update{E}Request) -> serde_json::Value`.
pub fn emit_update_patch(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "/// The JSON patch the one-statement update reads (issue #1091): keyed by the\n\
         /// update queries' parameters, each value the text the expanded path binds."
    );
    wln!(
        code,
        "fn {}(cmd: &Update{entity}Request) -> serde_json::Value {{",
        patch_fn_name(tree)
    );
    let has_keys = !update_bind_entries(tree).is_empty()
        || written_children(&tree.child_tables).next().is_some()
        || !tree.junction_tables.is_empty();
    if !has_keys {
        // Nothing the update can change: an empty patch (warning-free).
        wln!(code, "    let _ = cmd;");
        wln!(
            code,
            "    serde_json::Value::Object(serde_json::Map::new())"
        );
        wln!(code, "}}");
        return;
    }
    wln!(code, "    let mut patch = serde_json::Map::new();");
    for (param, expr) in update_bind_entries(tree) {
        if param.ends_with("_clear") && expr.starts_with("matches!(") {
            wln!(code, "    if {expr} {{");
            wln!(
                code,
                "        patch.insert(\"{param}\".to_string(), serde_json::Value::Bool(true));"
            );
        } else {
            wln!(code, "    if let Some(v) = {expr} {{");
            wln!(
                code,
                "        patch.insert(\"{param}\".to_string(), serde_json::json!(v));"
            );
        }
        wln!(code, "    }}");
    }
    for child in written_children(&tree.child_tables) {
        let key = field_key(child);
        wln!(
            code,
            "    if let Some(items) = &cmd.{} {{",
            child.field_name
        );
        let value = rows_value(child, "items", 0);
        wln!(
            code,
            "        patch.insert(\"{key}\".to_string(), {value});"
        );
        wln!(code, "    }}");
    }
    for j in &tree.junction_tables {
        let key = j.field_name.trim_start_matches("r#");
        wln!(code, "    if let Some(ids) = &cmd.{} {{", j.field_name);
        wln!(
            code,
            "        patch.insert(\"{key}\".to_string(), serde_json::Value::Array(ids.iter().map(|x| serde_json::Value::String(x.to_string())).collect()));"
        );
        wln!(code, "    }}");
    }
    wln!(code, "    serde_json::Value::Object(patch)");
    wln!(code, "}}");
}

/// The name of the generated create-body builder.
#[must_use]
pub fn create_body_fn_name(tree: &EntityTree) -> String {
    format!("{}_create_body", tree.table_name)
}

/// The `create_{e}` scalar parameters and the expressions the adapter binds
/// to them (`create_bind_expr`), in the query's order: the parent FK rides
/// the function's own parameter, workflow-managed, media and composite
/// columns are not written.
#[must_use]
pub fn create_bind_entries(tree: &EntityTree) -> Vec<(String, String)> {
    tree.direct_columns
        .iter()
        .filter(|c| !(c.is_workflow_managed || c.is_media || c.is_composite_range))
        .filter(|c| {
            !tree
                .parent_ref
                .as_ref()
                .is_some_and(|pr| c.pg_column_name.eq_ignore_ascii_case(pr))
        })
        .map(|c| {
            let expr = create_bind_expr(c);
            (
                c.field_name.trim_start_matches("r#").to_string(),
                expr.trim_start_matches('&').to_string(),
            )
        })
        .collect()
}

/// Emit `fn {e}_create_body(cmd: &Create{E}Request) -> serde_json::Value`:
/// the JSON object the one-statement create reads, keyed by `create_{e}`'s
/// parameters, then each written child table and junction (every key
/// present; an absent value is JSON null, which inserts nothing).
pub fn emit_create_body(tree: &EntityTree, code: &mut CodeWriter) {
    let entity = &tree.entity_name;
    wln!(code);
    wln!(
        code,
        "/// The JSON body the one-statement create reads (issue #1091): keyed by the\n\
         /// create queries' parameters, each value the text the expanded path binds."
    );
    wln!(
        code,
        "fn {}(cmd: &Create{entity}Request) -> serde_json::Value {{",
        create_body_fn_name(tree)
    );
    let has_keys = !create_bind_entries(tree).is_empty()
        || written_children(&tree.child_tables).next().is_some()
        || !tree.junction_tables.is_empty();
    if !has_keys {
        wln!(code, "    let _ = cmd;");
        wln!(
            code,
            "    serde_json::Value::Object(serde_json::Map::new())"
        );
        wln!(code, "}}");
        return;
    }
    wln!(code, "    let mut body = serde_json::Map::new();");
    for (param, expr) in create_bind_entries(tree) {
        wln!(
            code,
            "    body.insert(\"{param}\".to_string(), serde_json::json!({expr}));"
        );
    }
    for child in written_children(&tree.child_tables) {
        let key = field_key(child);
        if child.is_array {
            let value = rows_value(child, &format!("cmd.{}", child.field_name), 0);
            wln!(code, "    body.insert(\"{key}\".to_string(), {value});");
        } else {
            wln!(
                code,
                "    if let Some(items) = &cmd.{} {{",
                child.field_name
            );
            let value = rows_value(child, "items", 0);
            wln!(code, "        body.insert(\"{key}\".to_string(), {value});");
            wln!(code, "    }}");
        }
    }
    for j in &tree.junction_tables {
        let key = j.field_name.trim_start_matches("r#");
        let ids = "serde_json::Value::Array(ids.iter().map(|x| serde_json::Value::String(x.to_string())).collect())";
        if j.is_required {
            wln!(code, "    let ids = &cmd.{};", j.field_name);
            wln!(code, "    body.insert(\"{key}\".to_string(), {ids});");
        } else {
            wln!(code, "    if let Some(ids) = &cmd.{} {{", j.field_name);
            wln!(code, "        body.insert(\"{key}\".to_string(), {ids});");
            wln!(code, "    }}");
        }
    }
    wln!(code, "    serde_json::Value::Object(body)");
    wln!(code, "}}");
}

/// The JSON value of `child`'s rows held in `source` (a collection for an
/// array child, one item otherwise).
fn rows_value(child: &ChildTableInfo, source: &str, depth: usize) -> String {
    let item = format!("item{depth}");
    let object = row_object(child, &item, depth);
    if child.is_array {
        format!("serde_json::Value::Array({source}.iter().map(|{item}| {object}).collect())")
    } else {
        format!("{{ let {item} = {source}; {object} }}")
    }
}

/// One child row as a JSON object: each insert parameter's bound value, then
/// each nested child table.
fn row_object(child: &ChildTableInfo, item: &str, depth: usize) -> String {
    let mut out = String::from("{ let mut row = serde_json::Map::new(); ");
    for col in &child.columns {
        if col.pg_column_name == child.parent_fk_column {
            continue;
        }
        let param = col.field_name.trim_start_matches("r#");
        let expr = child_bind_expr(col, item);
        let expr = expr.trim_start_matches('&');
        out.push_str(&format!(
            "row.insert(\"{param}\".to_string(), serde_json::json!({expr})); "
        ));
    }
    for grandchild in written_children(&child.child_tables) {
        let key = field_key(grandchild);
        let field = &grandchild.field_name;
        if grandchild.is_array {
            let value = rows_value(grandchild, &format!("{item}.{field}"), depth + 1);
            out.push_str(&format!("row.insert(\"{key}\".to_string(), {value}); "));
        } else {
            let value = rows_value(grandchild, "g", depth + 1);
            out.push_str(&format!(
                "if let Some(g) = &{item}.{field} {{ row.insert(\"{key}\".to_string(), {value}); }} "
            ));
        }
    }
    out.push_str("serde_json::Value::Object(row) }");
    out
}
