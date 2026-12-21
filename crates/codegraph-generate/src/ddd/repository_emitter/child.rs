use crate::api::include_path::ResolvedIncludePath;
use crate::code_writer::{CodeWriter, w, wln};

use super::dto::emit_child_field_population;
use super::helpers::{emit_child_raw_bind, q, turbofish};
use super::{ChildColumn, ChildTableInfo, EntityTree};

/// Flatten a nested child table tree into a depth-first ordered list.
/// Each entry retains its correct `parent_fk_column` and `sql_table_name`.
pub(crate) fn flatten_child_tables(children: &[ChildTableInfo]) -> Vec<&ChildTableInfo> {
    let mut result = Vec::new();
    for child in children {
        result.push(child);
        result.extend(flatten_child_tables(&child.child_tables));
    }
    result
}

/// The single-valued child tables an update replaces with DELETE + INSERT
/// (issue #852): the written children (see [`ChildTableInfo::is_written`])
/// minus the collections. A non-empty result means the update must serialize
/// on the parent row before it deletes — two interleaved replaces would
/// otherwise both delete nothing and both insert, which the child's UNIQUE
/// parent-FK index then refuses as a 23505 instead of serializing.
pub(crate) fn single_row_replaced_children(children: &[ChildTableInfo]) -> Vec<&ChildTableInfo> {
    children
        .iter()
        .filter(|c| c.is_written() && !c.is_array)
        .collect()
}

/// Build the parameterized INSERT statement text for a child-table row.
/// Shared by `emit_child_inserts` (create) and the update replace path in
/// `emit_update_body`; both previously duplicated this if/else verbatim.
pub(crate) fn child_insert_sql(
    child: &ChildTableInfo,
    col_names: &str,
    placeholders: &str,
) -> String {
    if col_names.is_empty() {
        format!(
            "INSERT INTO {}.{} (id, {}) VALUES ($1, $2)",
            child.sql_schema_name,
            q(&child.sql_table_name),
            child.parent_fk_column,
        )
    } else {
        let insert = format!(
            "INSERT INTO {}.{} (id, {}, {}) VALUES ($1, $2, {})",
            child.sql_schema_name,
            q(&child.sql_table_name),
            child.parent_fk_column,
            col_names,
            placeholders,
        );
        if child.collection.is_distinct() {
            // Issue #664: a distinct codelist collection dedupes on write
            // against the `uq_{table}_{parent}_{value}` index.
            format!(
                "{insert} ON CONFLICT ({}, {col_names}) DO NOTHING",
                child.parent_fk_column
            )
        } else {
            insert
        }
    }
}

/// Emit the shared tail of the child INSERT branches: the per-row id, the
/// INSERT statement, and recursion into grandchildren. The array and
/// optional branches differ only in how iteration is opened, so both
/// delegate here.
#[allow(clippy::too_many_arguments)]
fn emit_child_insert_body(
    code: &mut CodeWriter,
    child: &ChildTableInfo,
    sql: &str,
    row_id_var: &str,
    parent_id_var: &str,
    indent: usize,
    pad: &str,
) {
    wln!(code, "{pad}    let {row_id_var} = Uuid::new_v4();");
    wln!(code, "{pad}    let stmt = Statement::from_sql_and_values(");
    wln!(code, "{pad}        DatabaseBackend::Postgres,");
    wln!(code, "{pad}        \"{sql}\",", sql = sql);
    w!(
        code,
        "{pad}        vec![{row_id_var}.into(), {parent_id_var}.into()"
    );
    for col in &child.columns {
        emit_child_raw_bind(code, col);
    }
    wln!(code, "],");
    wln!(code, "{pad}    );");
    wln!(code, "{pad}    tx.execute_raw(stmt).await?;");
    emit_child_inserts(code, &child.child_tables, row_id_var, "item", indent + 1);
    wln!(code, "{pad}}}");
}

/// The parameterized INSERT of one row of `child` (`$1` the row id, `$2`
/// the parent id, then the columns).
fn child_insert_statement(child: &ChildTableInfo) -> String {
    let col_names: Vec<String> = child.columns.iter().map(|c| q(&c.pg_column_name)).collect();
    let placeholders: Vec<String> = child
        .columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            if let Some(ref cast) = col.pg_cast {
                if crate::is_geometry_cast(cast) {
                    format!("ST_GeomFromGeoJSON(${})", i + 3)
                } else {
                    format!("${}::{}", i + 3, cast)
                }
            } else {
                format!("${}", i + 3)
            }
        })
        .collect();
    child_insert_sql(child, &col_names.join(", "), &placeholders.join(", "))
}

/// Recursively emit INSERT statements for child tables and their nested children.
///
/// * `parent_id_var` — Rust variable name holding the parent's UUID (e.g. `"id"`, `"child_id"`)
/// * `item_accessor` — DTO access prefix (e.g. `"cmd"`, `"item"`)
/// * `indent` — indentation level (number of 4-space units)
pub(crate) fn emit_child_inserts(
    code: &mut CodeWriter,
    children: &[ChildTableInfo],
    parent_id_var: &str,
    item_accessor: &str,
    indent: usize,
) {
    let pad = "    ".repeat(indent);
    for child in children {
        // Media references are upload-handler-owned (issue #707) and
        // content-free children have nothing to insert — `is_written` is
        // the one rule, shared with update's replace loop.
        if !child.is_written() {
            continue;
        }

        wln!(code);
        let sql = child_insert_statement(child);

        // Use a unique variable name for this level's row ID to prevent
        // shadowing when grandchild inserts reference the parent FK.
        let row_id_var = format!("child_id_{}", child.sql_table_name.replace('.', "_"));

        if child.is_array {
            wln!(
                code,
                "{pad}// Insert child rows: {}.{}",
                child.sql_schema_name,
                child.sql_table_name
            );
            wln!(
                code,
                "{pad}for item in &{item_accessor}.{field} {{",
                field = child.field_name
            );
            emit_child_insert_body(code, child, &sql, &row_id_var, parent_id_var, indent, &pad);
        } else {
            wln!(
                code,
                "{pad}// Insert optional child row: {}.{}",
                child.sql_schema_name,
                child.sql_table_name
            );
            wln!(
                code,
                "{pad}if let Some(ref item) = {item_accessor}.{field} {{",
                field = child.field_name
            );
            emit_child_insert_body(code, child, &sql, &row_id_var, parent_id_var, indent, &pad);
        }
    }
}

/// The contained-collection inserts (issue #1109): `add_{field}_item`
/// writes ONE row (and its nested rows) into the root's child table, the
/// same statements the create runs per element.
pub(crate) fn emit_contained_add_fns(
    tree: &EntityTree,
    domain_types_crate: &str,
    code: &mut CodeWriter,
) {
    for add in &tree.contained_adds {
        let Some(child) = tree
            .child_tables
            .iter()
            .find(|c| c.field_name == add.field && !c.is_back_ref)
        else {
            continue;
        };
        let request = add.request_type(domain_types_crate, &tree.schema_name, &tree.module_name);
        wln!(code);
        wln!(
            code,
            "    /// Insert one `{}` row under `parent_id` (issue #1109).",
            add.field
        );
        wln!(code, "    async fn {}(", add.method);
        wln!(code, "        &self,");
        wln!(code, "        tx: &DatabaseTransaction,");
        wln!(code, "        parent_id: Uuid,");
        wln!(code, "        item: &{request},");
        wln!(
            code,
            "    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
        );
        let sql = child_insert_statement(child);
        let row_id_var = format!("child_id_{}", child.sql_table_name.replace('.', "_"));
        wln!(code, "        {{");
        emit_child_insert_body(code, child, &sql, &row_id_var, "parent_id", 2, "        ");
        wln!(code, "        Ok(())");
        wln!(code, "    }}");
    }
}

/// Recursively emit SELECT + Response-building code for child tables.
///
/// For each child table, emits code that:
/// 1. Queries child rows by parent FK
/// 2. For each child row, recursively queries nested grandchild tables
/// 3. Builds the child Response struct including nested children
///
/// * `parent_id_expr` — Rust expression for the parent row's ID (e.g. `"id"`, `"row.id"`)
/// * `indent` — indentation level (number of 4-space units)
pub(crate) fn emit_child_reads(
    code: &mut CodeWriter,
    children: &[ChildTableInfo],
    parent_id_expr: &str,
    indent: usize,
) {
    let pad = "    ".repeat(indent);
    for child in children {
        wln!(code);

        // Child tables with no data columns and no nested children — emit empty vec.
        if child.columns.is_empty() && child.child_tables.is_empty() {
            wln!(
                code,
                "{pad}let {field}_rows: Vec<{struct_name}Response> = Vec::new();",
                field = child.field_name,
                struct_name = child.struct_name,
            );
            continue;
        }

        // Child tables with no data columns but with nested children —
        // still need to query for ids to resolve grandchildren.
        let col_names: Vec<String> = child
            .columns
            .iter()
            .map(|c| {
                if let Some(ref cast) = c.pg_cast {
                    if crate::is_geometry_cast(cast) {
                        format!(
                            "ST_AsGeoJSON({})::text AS {}",
                            q(&c.pg_column_name),
                            q(&c.pg_column_name)
                        )
                    } else {
                        // A range column reads as its text form: the row
                        // value is a `String`. Selecting it as the range
                        // type failed the `String` decode, which the
                        // nullable read swallowed into `None` (issue #1053).
                        format!("{}::text AS {}", q(&c.pg_column_name), q(&c.pg_column_name))
                    }
                } else {
                    q(&c.pg_column_name)
                }
            })
            .collect();
        let select_cols = if col_names.is_empty() {
            "id".to_string()
        } else {
            format!("id, {}", col_names.join(", "))
        };
        let order_by = if child.is_back_ref {
            // Back-ref children live in the target entity's own table —
            // which may be non-auditable (no created_at). `id` is the only
            // column guaranteed present.
            "id"
        } else {
            "created_at"
        };
        // Issue #1059: a soft-deleted contained entity is not part of
        // its root's response.
        let live = child
            .live_filter
            .as_deref()
            .map(|l| format!(" AND {}", l.replace('"', "\\\"")))
            .unwrap_or_default();
        let select_sql = format!(
            "SELECT {} FROM {}.{} WHERE {} = $1{} ORDER BY {}",
            select_cols,
            child.sql_schema_name,
            q(&child.sql_table_name),
            child.parent_fk_column,
            live,
            order_by,
        );

        wln!(code, "{pad}let {field}_rows = {{", field = child.field_name);
        wln!(code, "{pad}    let stmt = Statement::from_sql_and_values(");
        wln!(code, "{pad}        DatabaseBackend::Postgres,");
        wln!(code, "{pad}        \"{}\",", select_sql);
        wln!(code, "{pad}        vec![{parent_id_expr}.into()],");
        wln!(code, "{pad}    );");
        wln!(code, "{pad}    let rows = db.query_all_raw(stmt).await?;");
        wln!(
            code,
            "{pad}    let mut items = Vec::with_capacity(rows.len());"
        );
        let child_row_var = if child.columns.is_empty() && child.child_tables.is_empty() {
            "_child_row"
        } else {
            "child_row"
        };
        wln!(code, "{pad}    for {} in &rows {{", child_row_var);
        if !child.columns.is_empty() || !child.child_tables.is_empty() {
            wln!(code, "{pad}        use sea_orm::TryGetable;");
        }

        // If there are nested children, extract the child row's id for sub-queries.
        // Only emit child_row_id when at least one grandchild actually needs
        // a parent-id query (has columns or its own children). Grandchildren
        // with neither are emitted as `Vec::new()` and never consume the id.
        if !child.child_tables.is_empty() {
            let needs_id = child
                .child_tables
                .iter()
                .any(|gc| !gc.columns.is_empty() || !gc.child_tables.is_empty());
            if needs_id {
                wln!(
                    code,
                    "{pad}        let child_row_id: Uuid = Uuid::try_get_by(child_row, \"id\").map_err(|e| format!(\"{{e:?}}\"))?;"
                );
            }
            // Recursively query nested grandchild tables using child_row_id.
            emit_child_reads(code, &child.child_tables, "child_row_id", indent + 2);
        }

        wln!(
            code,
            "{pad}        items.push({}Response {{",
            child.struct_name
        );
        for col in &child.columns {
            emit_child_col_read_value(code, col, &format!("{pad}            "));
        }
        // Wire nested children into the response struct.
        emit_child_field_population(code, &child.child_tables, &format!("{pad}            "));
        // DTO fields the child columns do not cover (e.g. scalar `*_id` mirrors
        // of array entity-ref properties that the DDL stores as junction
        // tables) default to None instead of failing E0063.
        wln!(code, "{pad}        ..Default::default()");
        wln!(code, "{pad}        }});");
        wln!(code, "{pad}    }}");
        wln!(code, "{pad}    items");
        wln!(code, "{pad}}};");
    }
}

/// Nested children of the source-tree child subtree matching a VO→entity
/// child-table override.
///
/// The override fetch queries the VO child table directly (e.g.
/// `worker_person`) and builds the scoped response (e.g.
/// `WorkerPersonLegalResponse`). Its nested children must hydrate from the
/// same subtree the main response hydration uses, so struct names align with
/// the scoped prefix by construction (`WorkerPersonLegal*`).
fn override_subtree_children<'a>(
    tree: &'a EntityTree,
    over: &crate::api::include_path::ChildTableOverride,
) -> &'a [ChildTableInfo] {
    tree.child_tables
        .iter()
        .find(|c| c.sql_table_name == over.child_table_name)
        .map(|c| c.child_tables.as_slice())
        .unwrap_or(&[])
}

/// Which child tables an include-fetch response should hydrate.
///
/// Two cases hydrate (everything else yields no children):
/// - `child_table_override` (VO→entity): the SOURCE tree's matching subtree's
///   nested children — struct names align with the scoped response prefix
///   (`WorkerPersonLegal*`) by construction (#162 phase 2).
/// - entity-native responses (`{Target}Response`): the TARGET tree's own
///   child tables (#161).
pub(crate) fn include_hydration_children<'a>(
    tree: &'a EntityTree,
    path: &ResolvedIncludePath,
    target_tree: Option<&'a EntityTree>,
) -> &'a [ChildTableInfo] {
    let seg = &path.segments[0];
    if let Some(ref over) = seg.child_table_override {
        return override_subtree_children(tree, over);
    }
    let entity_native = path.response_rust_type == format!("{}Response", seg.entity_name);
    match target_tree {
        Some(ttree) if entity_native => &ttree.child_tables,
        _ => &[],
    }
}

/// Emit a single child column read expression for response struct construction.
fn emit_child_col_read_value(code: &mut CodeWriter, col: &ChildColumn, pad: &str) {
    if let Some(bounds) = &col.range_bounds {
        // A composite range → its two modeled fields (issue #1053).
        let literal = format!(
            "Option::<String>::try_get_by(child_row, \"{pg}\").map_err(|e| format!(\"{{e:?}}\"))?.as_deref()",
            pg = col.pg_column_name,
        );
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
    if col.dto_rust_type.is_some() {
        if col.is_nullable {
            wln!(
                code,
                "{pad}{field}: Option::<String>::try_get_by(child_row, \"{pg}\").ok().flatten().and_then(|v| v.parse().ok()),",
                field = col.field_name,
                pg = col.pg_column_name,
            );
        } else {
            wln!(
                code,
                "{pad}{field}: String::try_get_by(child_row, \"{pg}\").map_err(|e| format!(\"{{e:?}}\"))?.parse().unwrap_or_default(),",
                field = col.field_name,
                pg = col.pg_column_name,
            );
        }
    } else if col.is_nullable {
        wln!(
            code,
            "{pad}{field}: Option::<{typ}>::try_get_by(child_row, \"{pg}\").ok().flatten(),",
            field = col.field_name,
            typ = col.rust_type,
            pg = col.pg_column_name,
        );
    } else {
        wln!(
            code,
            "{pad}{field}: {typ}::try_get_by(child_row, \"{pg}\").map_err(|e| format!(\"{{e:?}}\"))?,",
            field = col.field_name,
            typ = turbofish(&col.rust_type),
            pg = col.pg_column_name,
        );
    }
}
