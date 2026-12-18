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
use crate::ddd::cornucopia_repo::{child_bind_expr, update_bind_entries};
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
