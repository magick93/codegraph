//! List filters pushed down into the cornucopia list/count SQL (issue #999).
//!
//! The cornucopia `list` used to page with `LIMIT/OFFSET` and then drop
//! non-matching rows in memory, while `count` ignored filters, so `total` was
//! the org-wide count and filtered pages came back short or empty. Every
//! filter is now an OPTIONAL parameter of `list_{e}` / `count_{e}`:
//! `(:f_x::text IS NULL OR "col" = :f_x::text::{cast})` — a NULL bind is a
//! no-op, so one static statement serves every filter combination.
//!
//! ONE derivation ([`list_filter_params`]) feeds both the SQL writer and the
//! adapter's bind list: cornucopia numbers `$n` by FIRST OCCURRENCE in the
//! statement body, so the WHERE parameters bind first, in this order, then
//! `page_size`, `offset`. [`filter_value_kind`] is the same type mapping the
//! generated handler validates with (an unparseable value is a 400 before
//! it reaches SQL), so the SQL cast can never fail on handler input.

use crate::ddd::repository_emitter::{ChildTableInfo, EntityTree};

/// One optional filter parameter of the list/count statements.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ListFilterParam {
    /// The cornucopia parameter name (`f_worker_id`, `f_items__note`).
    pub param: String,
    /// The `filters` map key the handler sends (`worker_id`, `items.note`).
    pub filter_key: String,
    /// The parenthesized predicate, NULL-tolerant.
    pub predicate: String,
}

/// The value kind of a filter's Rust type: how the handler validates it and
/// which Postgres cast the SQL applies. `text` takes any value.
pub(crate) fn filter_value_kind(rust_type: &str) -> &'static str {
    let base = rust_type
        .strip_prefix("Option<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(rust_type);
    match base {
        "Uuid" | "uuid::Uuid" => "uuid",
        // Entity reference types (e.g. "OrganizationType") are UUID FK columns.
        ty if ty.ends_with("Type") && ty.chars().next().is_some_and(|c| c.is_uppercase()) => "uuid",
        "i32" => "i32",
        "i64" => "i64",
        "f32" => "f32",
        "f64" => "f64",
        "bool" => "bool",
        "Decimal" | "rust_decimal::Decimal" => "decimal",
        "NaiveDate" | "chrono::NaiveDate" => "date",
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => "datetime",
        _ => "text",
    }
}

/// The range operators of `filter[x][op]` (issue #1001), with their SQL
/// comparison, in parameter order.
pub(crate) const RANGE_OPERATORS: [(&str, &str); 4] =
    [("gte", ">="), ("lte", "<="), ("gt", ">"), ("lt", "<")];

/// Whether a filter of value `kind` takes range operators: numbers, decimals,
/// dates and datetimes. uuid, bool and text are equality-only.
pub(crate) fn is_orderable_kind(kind: &str) -> bool {
    matches!(
        kind,
        "i32" | "i64" | "f32" | "f64" | "decimal" | "date" | "datetime"
    )
}

/// The `filters` map key the handler sends for `filter[{field}][{op}]`.
pub(crate) fn range_filter_key(field: &str, op: &str) -> String {
    format!("{field}[{op}]")
}

/// Postgres cast target for a filter value of `rust_type` ("" = plain text).
pub(crate) fn filter_value_cast(rust_type: &str) -> &'static str {
    match filter_value_kind(rust_type) {
        "uuid" => "uuid",
        "i32" => "int4",
        "i64" => "int8",
        "f32" => "float4",
        "f64" => "float8",
        "bool" => "bool",
        "decimal" => "numeric",
        "date" => "date",
        "datetime" => "timestamptz",
        _ => "",
    }
}

/// The cornucopia parameter name for a filter key.
fn param_name(filter_key: &str) -> String {
    let bare = filter_key.trim_start_matches("r#").replace("r#", "");
    format!("f_{}", bare.replace('.', "__"))
}

/// `:p::text`, cast to the column's type when it has one.
fn value_expr(param: &str, cast: &str) -> String {
    if cast.is_empty() {
        format!(":{param}::text")
    } else {
        format!(":{param}::text::{cast}")
    }
}

fn collect_child_table_names(
    children: &[ChildTableInfo],
    out: &mut std::collections::HashSet<String>,
) {
    for child in children {
        out.insert(child.sql_table_name.clone());
        collect_child_table_names(&child.child_tables, out);
    }
}

/// Every optional filter parameter of `tree`'s list/count statements, in
/// bind order: direct filter fields, the parent FK (child-role lists are
/// scoped by it), then nested child/grandchild filters as `EXISTS`.
pub(crate) fn list_filter_params(tree: &EntityTree) -> Vec<ListFilterParam> {
    let table = format!("\"{}\".\"{}\"", tree.schema_name, tree.table_name);
    let mut out: Vec<ListFilterParam> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    for ff in &tree.filter_fields {
        if !seen.insert(ff.field_name.clone()) {
            continue;
        }
        let param = param_name(&ff.field_name);
        let value = value_expr(&param, filter_value_cast(&ff.rust_type));
        out.push(ListFilterParam {
            predicate: format!(
                "(:{param}::text IS NULL OR \"{col}\" = {value})",
                col = ff.pg_column_name
            ),
            filter_key: ff.field_name.clone(),
            param,
        });
        // Range operators (issue #1001): `filter[x][gte]=v` reaches the
        // repository as the key `x[gte]`, one more nullable parameter each.
        if is_orderable_kind(filter_value_kind(&ff.rust_type)) {
            let cast = filter_value_cast(&ff.rust_type);
            for (op, sql_op) in RANGE_OPERATORS {
                let param = format!("{}__{op}", param_name(&ff.field_name));
                let value = value_expr(&param, cast);
                out.push(ListFilterParam {
                    predicate: format!(
                        "(:{param}::text IS NULL OR \"{col}\" {sql_op} {value})",
                        col = ff.pg_column_name
                    ),
                    filter_key: range_filter_key(&ff.field_name, op),
                    param,
                });
            }
        }
    }

    // The handler scopes a child-role list by inserting `filters[parent_ref]`.
    if let Some(parent_fk) = tree.parent_ref.as_deref()
        && seen.insert(parent_fk.to_string())
    {
        let param = param_name(parent_fk);
        let value = value_expr(&param, "uuid");
        out.push(ListFilterParam {
            predicate: format!("(:{param}::text IS NULL OR \"{parent_fk}\" = {value})"),
            filter_key: parent_fk.to_string(),
            param,
        });
    }

    // Nested filters. The resolver over-generates VO child tables (the DDL may
    // flatten a VO into a scalar column instead): only tables that exist get a
    // predicate — VO children the DDL materialized (in `child_tables`), or
    // child entities (parent FK is not the plain `{parent_table}_id`).
    let vo_pattern = format!("{}_id", tree.table_name);
    let mut real_vo_tables = std::collections::HashSet::new();
    collect_child_table_names(&tree.child_tables, &mut real_vo_tables);
    for nf in &tree.nested_filter_fields {
        let is_vo_style = nf.parent_fk_column == vo_pattern;
        let is_child_entity = nf.intermediate_join.is_none() && !is_vo_style;
        if !real_vo_tables.contains(&nf.sql_table_name) && !is_child_entity {
            continue;
        }
        if !seen.insert(nf.filter_key.clone()) {
            continue;
        }
        let param = param_name(&nf.filter_key);
        assert!(
            out.iter().all(|p| p.param != param),
            "nested filter `{}` collides with parameter `{param}`",
            nf.filter_key
        );
        let value = value_expr(&param, filter_value_cast(&nf.rust_type));
        let exists = match nf.intermediate_join {
            Some(ref ij) => format!(
                "EXISTS (SELECT 1 FROM \"{ij_schema}\".\"{ij_table}\" _i \
                 WHERE _i.\"{ij_fk}\" = {table}.\"id\" AND EXISTS (SELECT 1 FROM \
                 \"{schema}\".\"{child}\" _gc WHERE _gc.\"{gc_fk}\" = _i.\"id\" AND _gc.\"{col}\" = {value}))",
                ij_schema = ij.sql_schema,
                ij_table = ij.sql_table_name,
                ij_fk = ij.parent_fk_column,
                schema = nf.sql_schema,
                child = nf.sql_table_name,
                gc_fk = nf.parent_fk_column,
                col = nf.pg_column_name,
            ),
            None => format!(
                "EXISTS (SELECT 1 FROM \"{schema}\".\"{child}\" _c \
                 WHERE _c.\"{fk}\" = {table}.\"id\" AND _c.\"{col}\" = {value})",
                schema = nf.sql_schema,
                child = nf.sql_table_name,
                fk = nf.parent_fk_column,
                col = nf.pg_column_name,
            ),
        };
        out.push(ListFilterParam {
            predicate: format!("(:{param}::text IS NULL OR {exists})"),
            filter_key: nf.filter_key.clone(),
            param,
        });
    }
    out
}

/// The `WHERE` clause of a list/count statement: the soft-delete marker (when
/// given) AND every filter predicate. Empty when there is neither.
pub(crate) fn list_where_clause(
    soft_delete_col: Option<&crate::lifecycle::SoftDeleteMarker>,
    params: &[ListFilterParam],
) -> String {
    let mut conds: Vec<String> = Vec::new();
    if let Some(sd) = soft_delete_col {
        conds.push(sd.sql_live(&format!("\"{}\"", sd.column)));
    }
    conds.extend(params.iter().map(|p| p.predicate.clone()));
    if conds.is_empty() {
        String::new()
    } else {
        format!("\n  WHERE {}", conds.join("\n    AND "))
    }
}

/// The nullable annotation entries (`f_x?`) of the filter parameters.
pub(crate) fn param_annotations(params: &[ListFilterParam]) -> Vec<String> {
    params.iter().map(|p| format!("{}?", p.param)).collect()
}
