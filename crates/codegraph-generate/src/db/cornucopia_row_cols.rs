//! The column lists of an entity's cornucopia row queries (issue #1091):
//! one SELECT list and one hint list per query, both closed by the same
//! [`RowTail`] (`updated_at`, `lock_version`). Split out of
//! `cornucopia_queries` for the file-length budget.

use crate::ddd::repository_emitter::{EntityTree, TreeColumn};

/// The synthetic columns that close an entity's row (issue #1091): its
/// `updated_at` (not on an append-only table, #284) and its `lock_version`
/// (a versioned entity).
#[derive(Debug, Clone, Copy)]
pub(crate) struct RowTail {
    pub(crate) append_only: bool,
    pub(crate) lock_version: bool,
}

impl RowTail {
    pub(crate) fn of(tree: &EntityTree) -> Self {
        Self {
            append_only: tree.append_only,
            lock_version: tree.optimistic_lock,
        }
    }
}

pub(super) fn row_col_list(
    cols: &[&TreeColumn],
    pg_types: &std::collections::HashMap<String, String>,
    tail: RowTail,
) -> String {
    let mut names: Vec<String> = vec!["\"id\"".to_string()];
    for c in cols {
        names.push(select_col(
            c.field_name.trim_start_matches("r#"),
            c,
            pg_types,
        ));
    }
    names.push("\"created_at\"".to_string());
    // Append-only entities (#284) carry no updated_at column.
    if !tail.append_only {
        names.push("\"updated_at\"".to_string());
    }
    if tail.lock_version {
        names.push(format!("\"{}\"", crate::lifecycle::LOCK_VERSION_COLUMN));
    }
    names.join(", ")
}

/// One SELECT column, aliased to the Rust field name the row hints (and
/// the repository emitter's `row.<field>` accessors) use: physical columns
/// renamed at the DDL (codelist-ref `reward` → `reward_code`) must still
/// surface under their field names, and cornucopia validates the hints
/// against the RETURNED column names.
pub(super) fn select_col(
    field_name: &str,
    c: &TreeColumn,
    pg_types: &std::collections::HashMap<String, String>,
) -> String {
    let expr = if needs_text_cast(c, pg_types) {
        format!("\"{}\"::text", c.pg_column_name)
    } else {
        format!("\"{}\"", c.pg_column_name)
    };
    if c.pg_column_name == field_name {
        expr
    } else {
        format!("{expr} AS \"{field_name}\"")
    }
}

/// Whether a column's DB type needs an explicit `::text` cast in SELECT lists
/// because its mapped Rust type (String) cannot be read directly by
/// tokio-postgres (ranges, geometry/geography, vector, numeric — `String`'s
/// `FromSql` rejects all of these, even for NULL values, because
/// `Row::try_get` type-checks `accepts()` before checking for NULL).
pub(super) fn needs_text_cast(
    col: &TreeColumn,
    pg_types: &std::collections::HashMap<String, String>,
) -> bool {
    if col.pg_cast.is_some() {
        return true;
    }
    let Some(pg) = pg_types.get(&col.pg_column_name) else {
        return false;
    };
    let pg_upper = pg.to_uppercase();
    pg_upper.contains("GEOMETRY")
        || pg_upper.contains("GEOGRAPHY")
        || pg_upper.contains("VECTOR")
        || pg_upper.contains("RANGE")
        || pg_upper.contains("NUMERIC")
}

pub(super) fn row_hints(cols: &[&TreeColumn], tail: RowTail) -> String {
    let mut hints: Vec<String> = vec!["id".to_string()];
    for c in cols {
        // Hints name the cornucopia-generated struct fields — the Rust
        // field names the repository emitter reads (`row.reward`). The
        // SELECT list aliases each physical column to its field name (see
        // `select_col`), so hint == returned column == struct field.
        let name = c.field_name.trim_start_matches("r#");
        hints.push(if c.is_nullable {
            format!("{}?", name)
        } else {
            name.to_string()
        });
    }
    hints.push("created_at".to_string());
    // Append-only entities (#284) carry no updated_at column.
    if !tail.append_only {
        hints.push("updated_at".to_string());
    }
    if tail.lock_version {
        hints.push(crate::lifecycle::LOCK_VERSION_COLUMN.to_string());
    }
    hints.join(", ")
}
