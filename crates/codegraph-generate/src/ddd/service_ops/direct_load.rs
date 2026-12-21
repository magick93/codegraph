//! The Workers load of an injected-scope `when` guard (issue #1113): the
//! columns the guard reads from the related row, read with one statement on
//! the request's unit. Split out of `routes.rs` (the #751 size budget).

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::PropertyNode;
use codegraph_naming::to_snake_case;

/// The title a `ref_target` names: the target itself, or the file stem of a
/// raw JSON `$ref` path (`compensation/json/CompensationType.json` →
/// `CompensationType`).
pub(crate) fn ref_target_stem(target: &str) -> &str {
    let leaf = target.rsplit('/').next().unwrap_or(target);
    leaf.strip_suffix(".json").unwrap_or(leaf)
}

/// The Workers load of one injected scope (issue #1113): the columns the
/// guard's condition reads from that scope, the schema-qualified table, and
/// its live predicate. A field the condition reads that has no column is a
/// named error (never a silently narrower guard).
#[allow(clippy::too_many_arguments)]
pub(super) async fn direct_load(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    op: &codegraph_core::types::DddServiceOperation,
    repository: &str,
    title: &str,
    domain: &str,
    schema: &codegraph_core::types::SchemaNode,
    props: &[PropertyNode],
    fields: &std::collections::HashMap<String, super::types::FieldInfo>,
) -> Result<super::when_lower::DirectLoad, String> {
    let mut columns: Vec<super::when_lower::DirectColumn> = Vec::new();
    for path in &op.condition_paths {
        let codegraph_core::types::DddConditionScope::Injected {
            repository: root, ..
        } = &path.scope
        else {
            continue;
        };
        if root != repository {
            continue;
        }
        let name = path.field.split('.').next().unwrap_or(&path.field);
        let (Some(field), Some(prop)) = (
            fields.get(name),
            props
                .iter()
                .find(|p| p.name == name || to_snake_case(&p.name) == name),
        ) else {
            return Err(format!(
                "service op `{}`: the `when` guard reads `{repository}.{name}`, which is \
                 not a stored field of `{title}`",
                op.name
            ));
        };
        if columns.iter().any(|c| c.rust_name == field.rust_name) {
            continue;
        }
        if let Some(column) =
            super::when_lower::DirectColumn::for_field(field, &prop.pg_column_name())
        {
            columns.push(column);
        }
    }
    let live = crate::lifecycle::EntityLifecycle::resolve(db, config, domain, title)
        .await
        .map_err(|e| e.to_string())?
        .soft_delete
        .map(|marker| marker.sql_live(&format!("\"{}\"", marker.column)));
    Ok(super::when_lower::DirectLoad {
        table: format!("\"{domain}\".\"{}\"", schema.pg_table_name()),
        live,
        columns,
    })
}
