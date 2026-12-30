//! Unit KATs for list filters pushed down into SQL (issue #999).
//!
//! The cornucopia list used to filter in memory after `LIMIT/OFFSET` while
//! `count` ignored filters, so `total` was wrong and filtered pages came back
//! short or empty. These KATs pin: every filter (direct, parent FK, nested
//! child / grandchild) is an optional parameter of BOTH the list and the
//! count statement; the adapter binds them in the order cornucopia numbers
//! the placeholders; nothing filters in memory; `page` is 0-based.

use super::*;
use crate::filter_fields::{FilterFieldInfo, IntermediateJoin, NestedFilterFieldInfo};

fn note_column() -> ChildColumn {
    ChildColumn {
        field_name: "note".to_string(),
        pg_column_name: "note".to_string(),
        rust_type: "String".to_string(),
        is_nullable: true,
        dto_rust_type: None,
        pg_cast: None,
        range_bounds: None,
    }
}

fn child(field: &str, table: &str, fk: &str, grandchildren: Vec<ChildTableInfo>) -> ChildTableInfo {
    ChildTableInfo {
        field_name: field.to_string(),
        struct_name: format!("Timecard{field}"),
        sql_table_name: table.to_string(),
        sql_schema_name: "time".to_string(),
        parent_fk_column: fk.to_string(),
        is_array: true,
        columns: vec![note_column()],
        child_tables: grandchildren,
        is_back_ref: false,
        live_filter: None,
        is_media: false,
        collection: Default::default(),
    }
}

fn filter(field: &str, rust_type: &str) -> FilterFieldInfo {
    FilterFieldInfo {
        field_name: field.to_string(),
        pg_column_name: field.to_string(),
        rust_type: rust_type.to_string(),
        is_nullable: false,
    }
}

fn nested(
    key: &str,
    table: &str,
    fk: &str,
    col: &str,
    rust_type: &str,
    intermediate: Option<IntermediateJoin>,
) -> NestedFilterFieldInfo {
    NestedFilterFieldInfo {
        filter_key: key.to_string(),
        sql_table: format!("\"time\".\"{table}\""),
        sql_schema: "time".to_string(),
        sql_table_name: table.to_string(),
        parent_fk_column: fk.to_string(),
        pg_column_name: col.to_string(),
        rust_type: rust_type.to_string(),
        is_nullable: false,
        intermediate_join: intermediate,
    }
}

fn tree(
    filter_fields: Vec<FilterFieldInfo>,
    nested_filter_fields: Vec<NestedFilterFieldInfo>,
    parent_ref: Option<&str>,
    is_auditable: bool,
) -> EntityTree {
    let allowances = child(
        "allowances",
        "timecard_items_allowances",
        "timecard_items_id",
        vec![],
    );
    let items = child("items", "timecard_items", "timecard_id", vec![allowances]);
    EntityTree {
        entity_name: "Timecard".into(),
        module_name: "timecard".into(),
        schema_name: "time".into(),
        table_name: "timecard".into(),
        entity_module: "time_timecard".into(),
        namespace: None,
        direct_columns: vec![],
        child_tables: vec![items],
        junction_tables: vec![],
        has_create: false,
        has_read: true,
        has_update: false,
        has_delete: false,
        has_list: true,
        has_workflow: false,
        has_fts: false,
        has_embeddings: false,
        fts_language: "english".into(),
        is_auditable,
        soft_delete_override: None,
        deleted_visible_by_default: false,
        lifecycle_ops: Default::default(),
        contained_adds: Vec::new(),
        propagation: Default::default(),
        clearable_fields: Default::default(),
        optimistic_lock: false,
        pipelined_reads: false,
        append_only: false,
        filter_fields,
        nested_filter_fields,
        parent_ref: parent_ref.map(str::to_string),
        hierarchy_field: None,
        tree_include: vec![],
        design_finders: vec![],
    }
}

/// root filters: worker_id (uuid), status (codelist text); parent FK
/// pay_run_id; nested: items.note (child VO), items.allowances.note
/// (grandchild), and a VO the DDL flattened (no table → no predicate).
fn filtered_tree(is_auditable: bool) -> EntityTree {
    tree(
        vec![filter("worker_id", "Uuid"), filter("status", "String")],
        vec![
            nested(
                "items.note",
                "timecard_items",
                "timecard_id",
                "note",
                "String",
                None,
            ),
            nested(
                "items.allowances.note",
                "timecard_items_allowances",
                "timecard_items_id",
                "note",
                "String",
                Some(IntermediateJoin {
                    sql_schema: "time".to_string(),
                    sql_table_name: "timecard_items".to_string(),
                    parent_fk_column: "timecard_id".to_string(),
                }),
            ),
            nested(
                "period.start",
                "timecard_period",
                "timecard_id",
                "start",
                "NaiveDate",
                None,
            ),
        ],
        Some("pay_run_id"),
        is_auditable,
    )
}

fn list_sql(tree: &EntityTree) -> String {
    let mut sql = String::new();
    let marker = tree.soft_delete();
    crate::db::cornucopia_list_queries::write_list_queries(
        &mut sql,
        "\"time\".\"timecard\"",
        "timecard",
        marker.as_ref(),
        &[],
        &std::collections::HashMap::new(),
        tree,
    );
    sql
}

fn list_body(tree: &EntityTree) -> String {
    let mut code = CodeWriter::new();
    emit_adapter_list(tree, &mut code, ListSort::default());
    code.as_str().to_string()
}

/// One emitted statement: from its `--! {name} ` header to the `;`.
fn statement<'a>(sql: &'a str, name: &str) -> &'a str {
    let header = format!("--! {name} ");
    let start = sql
        .find(&header)
        .unwrap_or_else(|| panic!("no `{name}`:\n{sql}"));
    let rest = &sql[start..];
    &rest[..rest
        .find(";\n")
        .unwrap_or_else(|| panic!("`{name}` unterminated"))]
}

/// Cornucopia's `$n` numbering: distinct `:name` placeholders of a statement
/// body, by first occurrence (casts `::` are not placeholders).
fn placeholder_order(stmt: &str) -> Vec<String> {
    let body = stmt.split_once('\n').map(|(_, b)| b).unwrap_or("");
    let bytes = body.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            if bytes.get(i + 1) == Some(&b':') || (i > 0 && bytes[i - 1] == b':') {
                i += 2;
                continue;
            }
            let name: String = body[i + 1..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() && !out.contains(&name) {
                out.push(name.clone());
            }
            i += 1 + name.len();
        } else {
            i += 1;
        }
    }
    out
}

/// The argument names of the adapter's `{fn_name}().bind(db, …)` call.
fn bind_args(body: &str, fn_name: &str) -> Vec<String> {
    let call = format!("::{fn_name}().bind(db");
    let start = body
        .find(&call)
        .unwrap_or_else(|| panic!("no `{call}`:\n{body}"))
        + call.len();
    let args = &body[start..start + body[start..].find(')').unwrap()];
    args.split(',')
        .map(|a| a.trim().trim_start_matches('&').to_string())
        .filter(|a| !a.is_empty())
        .map(|a| {
            if a == "page_size_i" {
                "page_size".to_string()
            } else {
                a
            }
        })
        .collect()
}

#[test]
fn every_filter_is_a_parameter_of_the_list_and_the_count() {
    let sql = list_sql(&filtered_tree(false));
    let predicates = [
        "(:f_worker_id::text IS NULL OR \"worker_id\" = :f_worker_id::text::uuid)",
        "(:f_status::text IS NULL OR \"status\" = :f_status::text)",
        "(:f_pay_run_id::text IS NULL OR \"pay_run_id\" = :f_pay_run_id::text::uuid)",
        "(:f_items__note::text IS NULL OR EXISTS (SELECT 1 FROM \"time\".\"timecard_items\" _c \
         WHERE _c.\"timecard_id\" = \"time\".\"timecard\".\"id\" AND _c.\"note\" = :f_items__note::text))",
        "(:f_items__allowances__note::text IS NULL OR EXISTS (SELECT 1 FROM \"time\".\"timecard_items\" _i \
         WHERE _i.\"timecard_id\" = \"time\".\"timecard\".\"id\" AND EXISTS (SELECT 1 FROM \
         \"time\".\"timecard_items_allowances\" _gc WHERE _gc.\"timecard_items_id\" = _i.\"id\" \
         AND _gc.\"note\" = :f_items__allowances__note::text)))",
    ];
    for name in ["list_timecard", "count_timecard"] {
        let stmt = statement(&sql, name);
        for predicate in predicates {
            assert!(
                stmt.contains(predicate),
                "`{name}` lacks `{predicate}`:\n{stmt}"
            );
        }
        assert!(
            !stmt.contains("period"),
            "a nested filter whose table the DDL never materialized gets no predicate:\n{stmt}"
        );
    }
    assert!(sql.contains(
        "--! list_timecard (f_worker_id?, f_status?, f_pay_run_id?, f_items__note?, \
         f_items__allowances__note?, offset, page_size)"
    ));
    assert!(sql.contains(
        "--! count_timecard (f_worker_id?, f_status?, f_pay_run_id?, f_items__note?, \
         f_items__allowances__note?) : (count)"
    ));
}

#[test]
fn soft_delete_marker_and_filters_combine() {
    let sql = list_sql(&filtered_tree(true));
    let live = statement(&sql, "list_timecard");
    assert!(
        live.contains("WHERE \"deleted_at\" IS NULL\n    AND (:f_worker_id::text IS NULL"),
        "{live}"
    );
    let all = statement(&sql, "list_timecard_including_deleted");
    assert!(!all.contains("deleted_at"), "{all}");
    assert!(all.contains("WHERE (:f_worker_id::text IS NULL"), "{all}");
}

#[test]
fn unfiltered_entity_keeps_its_statements() {
    let sql = list_sql(&tree(vec![], vec![], None, true));
    assert!(
        sql.contains(
            "--! list_timecard (offset, page_size) : (id, created_at, updated_at)\n\
         --- List timecard records.\n\
         SELECT \"id\", \"created_at\", \"updated_at\"\n\
         FROM \"time\".\"timecard\"\n  WHERE \"deleted_at\" IS NULL\n\
         ORDER BY \"created_at\" DESC, \"id\" DESC\n"
        ),
        "{sql}"
    );
    assert!(sql.contains("--! count_timecard : (count)"), "{sql}");
    assert!(!sql.contains("f_"), "{sql}");
}

/// The adapter's bind arguments ARE cornucopia's `$n` order of the emitted
/// statement — a drift would bind a filter value to the wrong placeholder.
#[test]
fn adapter_binds_follow_the_placeholder_order() {
    for auditable in [false, true] {
        let tree = filtered_tree(auditable);
        let sql = list_sql(&tree);
        let body = list_body(&tree);
        let mut names = vec!["list_timecard", "count_timecard"];
        if auditable {
            names.extend([
                "list_timecard_including_deleted",
                "count_timecard_including_deleted",
            ]);
        }
        for name in names {
            assert_eq!(
                bind_args(&body, name),
                placeholder_order(statement(&sql, name)),
                "`{name}` binds out of order:\n{body}"
            );
        }
    }
}

#[test]
fn nothing_filters_in_memory_and_page_is_zero_based() {
    let body = list_body(&filtered_tree(true));
    let loop_at = body.find("for row in rows {").expect("row loop");
    assert!(
        !body[loop_at..].contains("filters.get"),
        "no filter is applied inside the row loop:\n{body}"
    );
    assert!(
        !body.contains("items.len()"),
        "total is the filtered count:\n{body}"
    );
    assert!(
        !body.contains("::filter_"),
        "no per-filter helper query:\n{body}"
    );
    assert!(
        body.contains("let offset = page.saturating_mul(page_size) as i64;"),
        "page 0 is the first page:\n{body}"
    );
    assert!(
        body.contains("let f_worker_id: Option<String> = filters.get(\"worker_id\").cloned();")
            && body.contains(
                "let f_items__allowances__note: Option<String> = filters.get(\"items.allowances.note\").cloned();"
            ),
        "{body}"
    );
}

/// Issue #1001: an orderable direct filter (number, decimal, date,
/// datetime) takes `gte`/`lte`/`gt`/`lt`, one nullable parameter each,
/// keyed `x[op]` in the filter map; uuid/text/bool and nested filters stay
/// equality-only.
fn ranged_tree() -> EntityTree {
    tree(
        vec![
            filter("worker_id", "Uuid"),
            filter("work_date", "NaiveDate"),
            filter("hours", "Option<Decimal>"),
        ],
        vec![nested(
            "items.note",
            "timecard_items",
            "timecard_id",
            "note",
            "String",
            None,
        )],
        None,
        true,
    )
}

#[test]
fn orderable_filters_take_range_parameters() {
    let sql = list_sql(&ranged_tree());
    for name in ["list_timecard", "count_timecard"] {
        let stmt = statement(&sql, name);
        for (op, sql_op) in [("gte", ">="), ("lte", "<="), ("gt", ">"), ("lt", "<")] {
            for (field, cast) in [("work_date", "date"), ("hours", "numeric")] {
                let predicate = format!(
                    "(:f_{field}__{op}::text IS NULL OR \"{field}\" {sql_op} :f_{field}__{op}::text::{cast})"
                );
                assert!(
                    stmt.contains(&predicate),
                    "`{name}` lacks `{predicate}`:\n{stmt}"
                );
            }
        }
        assert!(
            !stmt.contains("f_worker_id__"),
            "uuid is equality-only:\n{stmt}"
        );
        assert!(
            !stmt.contains("f_items__note__"),
            "nested is equality-only:\n{stmt}"
        );
    }
    assert!(
        sql.contains(
            "--! count_timecard (f_worker_id?, f_work_date?, f_work_date__gte?, f_work_date__lte?, \
         f_work_date__gt?, f_work_date__lt?, f_hours?, f_hours__gte?, f_hours__lte?, f_hours__gt?, \
         f_hours__lt?, f_items__note?) : (count)"
        ),
        "{sql}"
    );
    let body = list_body(&ranged_tree());
    assert!(
        body.contains(
            "let f_work_date__gte: Option<String> = filters.get(\"work_date[gte]\").cloned();"
        ),
        "{body}"
    );
    for name in [
        "list_timecard",
        "count_timecard",
        "list_timecard_including_deleted",
        "count_timecard_including_deleted",
    ] {
        assert_eq!(
            bind_args(&body, name),
            placeholder_order(statement(&sql, name)),
            "`{name}` binds out of order:\n{body}"
        );
    }
}
