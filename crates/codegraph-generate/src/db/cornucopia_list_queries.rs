//! The list and count queries of the cornucopia plane, split out of
//! `cornucopia_queries.rs` (issue #751 file budget).

use super::cornucopia_queries::snake_name;
use super::cornucopia_row_cols::{RowTail, row_col_list, row_hints};
use crate::ddd::repository_emitter::{EntityTree, TreeColumn};

pub(crate) fn write_list_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    row_cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
    tree: &EntityTree,
) {
    let tail = RowTail::of(tree);
    let cols = row_col_list(row_cols, pg_types, tail);
    let hints = row_hints(row_cols, tail);
    // Issue #999: filters are optional parameters of the list AND the count,
    // so paging and `total` describe the filtered set.
    let filters = super::cornucopia_list_filters::list_filter_params(tree);
    let annotations = super::cornucopia_list_filters::param_annotations(&filters);
    let list_params = annotations
        .iter()
        .cloned()
        .chain(["offset".to_string(), "page_size".to_string()])
        .collect::<Vec<_>>()
        .join(", ");
    let count_params = if annotations.is_empty() {
        String::new()
    } else {
        format!(" ({})", annotations.join(", "))
    };

    // Rows of one transaction share `created_at`, so `id` ends the order:
    // without it tied rows repeat on or vanish from pages (issue #1144).
    for (suffix, include_deleted) in [("", false), ("_including_deleted", true)] {
        let marker = if include_deleted {
            None
        } else {
            soft_delete_col
        };
        let where_clause = super::cornucopia_list_filters::list_where_clause(marker, &filters);
        sql.push_str(&format!(
            "--! list_{entity_name}{suffix} ({list_params}) : ({hints})\n\
             --- List {entity_name} records.\n\
             SELECT {cols}\n\
             FROM {table}{where_clause}\n\
             ORDER BY \"created_at\" DESC, \"id\" DESC\n\
             LIMIT :page_size OFFSET :offset;\n\n",
        ));
        sql.push_str(&format!(
            "--! count_{entity_name}{suffix}{count_params} : (count)\n\
             --- Count of {entity_name} records.\n\
             SELECT COUNT(*) AS \"count\"\n\
             FROM {table}{where_clause};\n\n",
        ));
    }
}

/// `list_{e}_sorted`: the list ordered by one of `columns`, chosen at run
/// time by `:sort` (a `?sort=` key) and `:descending`.
///
/// A static statement cannot take a column name, so each column has an
/// ascending and a descending `CASE` term; the terms of the other columns
/// are NULL for every row and order nothing. `id` ends the order, as on
/// SeaORM (`emit_sort_ordering`). Nothing is emitted without columns.
pub(crate) fn write_sorted_list_query(
    sql: &mut String,
    tree: &EntityTree,
    pg_types: &std::collections::HashMap<String, String>,
    columns: &[crate::ddd::repository_emitter::UxSortColumn],
) {
    if columns.is_empty() {
        return;
    }
    let table = format!("\"{}\".\"{}\"", tree.schema_name, tree.table_name);
    let entity_name = snake_name(tree);
    let row_cols: Vec<&TreeColumn> = tree
        .direct_columns
        .iter()
        .filter(|c| !c.is_composite_range || c.range_bounds.is_some())
        .collect();
    let tail = RowTail::of(tree);
    let cols = row_col_list(&row_cols, pg_types, tail);
    let hints = row_hints(&row_cols, tail);
    let filters = super::cornucopia_list_filters::list_filter_params(tree);
    let mut params = super::cornucopia_list_filters::param_annotations(&filters);
    let mut where_clause = super::cornucopia_list_filters::list_where_clause(None, &filters);
    if let Some(marker) = tree.soft_delete() {
        where_clause.push_str(if where_clause.is_empty() {
            "\n  WHERE "
        } else {
            "\n    AND "
        });
        where_clause.push_str(&format!(
            "(:include_deleted::bool OR {})",
            marker.sql_live(&format!("\"{}\"", marker.column))
        ));
        params.push("include_deleted".to_string());
    }
    params.extend(["sort", "descending", "page_size", "offset"].map(String::from));
    let terms: String = columns
        .iter()
        .map(|col| {
            let value = match col.range_bound {
                Some(bound) => format!("{bound}(\"{}\")", col.column),
                None => format!("\"{}\"", col.column),
            };
            let key = &col.key;
            format!(
                "    CASE WHEN :sort::text = '{key}' AND NOT :descending::bool THEN {value} END ASC,\n\
                 \x20   CASE WHEN :sort::text = '{key}' AND :descending::bool THEN {value} END DESC,\n"
            )
        })
        .collect();
    sql.push_str(&format!(
        "--! list_{entity_name}_sorted ({params}) : ({hints})\n\
         --- List {entity_name} records ordered by one sortable column.\n\
         SELECT {cols}\n\
         FROM {table}{where_clause}\n\
         ORDER BY\n{terms}    \"id\" ASC\n\
         LIMIT :page_size OFFSET :offset;\n\n",
        params = params.join(", "),
    ));
}
