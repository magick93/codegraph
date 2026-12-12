use codegraph_core::types::ColumnInfo;
use codegraph_type_contracts::RefClassificationKind;

use crate::db::ddl::types::{CheckConstraint, ColumnComment, ColumnDef, ForeignKeyDef};

use super::keywords::{dollar_quote, quote_if_reserved, strip_rsharp};

/// DDL artifacts produced from a single column classification.
type DdlArtifacts = (
    Vec<ColumnDef>,
    Vec<ForeignKeyDef>,
    Vec<CheckConstraint>,
    Vec<ColumnComment>,
);

/// Convert a `ColumnInfo` from the composition tree into DDL columns, FKs, and check constraints.
///
/// Returns `None` for ValueObject-classified columns — those are represented as child
/// `CompositionNode`s in the tree, not as columns.
pub(crate) fn column_info_to_ddl(col: &ColumnInfo, table_name: &str) -> Option<DdlArtifacts> {
    let raw_name = &col.name;
    let prop_name = raw_name.clone();
    let description = col.description.as_deref().unwrap_or("");

    let mut columns = Vec::new();
    let mut foreign_keys = Vec::new();
    let mut check_constraints = Vec::new();
    let mut comments = Vec::new();

    match col.classification.as_ref() {
        Some(RefClassificationKind::PrimitiveWrapper)
        | Some(RefClassificationKind::StructuredWrapper)
        | Some(RefClassificationKind::RangeWrapper) => {
            if !description.is_empty() {
                comments.push(ColumnComment {
                    column: prop_name.clone(),
                    comment: description.to_string(),
                });
            }
            let pg_type = if col.postgres_type.is_empty() {
                "TEXT".to_string()
            } else {
                col.postgres_type.clone()
            };
            if col.classification == Some(RefClassificationKind::PrimitiveWrapper) {
                check_constraints.extend(value_bound_checks(col, table_name, &pg_type));
            }
            columns.push(ColumnDef {
                name: prop_name,
                pg_type,
                nullable: col.is_optional,
                default: None,
                is_primary_key: false,
                is_array: false,
            });
        }
        Some(RefClassificationKind::ArrayWrapper) => {
            if !description.is_empty() {
                comments.push(ColumnComment {
                    column: prop_name.clone(),
                    comment: description.to_string(),
                });
            }
            let raw_base = col
                .postgres_type
                .strip_suffix("[]")
                .unwrap_or(&col.postgres_type);
            let pg_type = if raw_base.is_empty() {
                "TEXT".to_string()
            } else {
                raw_base.to_string()
            };
            columns.push(ColumnDef {
                name: prop_name,
                pg_type,
                nullable: col.is_optional,
                default: None,
                is_primary_key: false,
                is_array: true,
            });
        }
        Some(RefClassificationKind::CodelistReference) => {
            // Array codelists are represented as child CompositionNodes, not columns.
            if col.is_array {
                return None;
            }
            let col_name = prop_name;
            if !description.is_empty() {
                comments.push(ColumnComment {
                    column: col_name.clone(),
                    comment: description.to_string(),
                });
            }
            columns.push(ColumnDef {
                name: col_name.clone(),
                pg_type: "TEXT".to_string(),
                nullable: col.is_optional,
                default: None,
                is_primary_key: false,
                is_array: false,
            });
            if let Some(ref fk) = col.fk_target {
                foreign_keys.push(ForeignKeyDef {
                    column_name: strip_rsharp(raw_name),
                    column: col_name,
                    references_schema: fk.schema.clone(),
                    references_table: fk.table.clone(),
                    references_column: fk.column.clone(),
                    on_delete: fk.on_delete.clone(),
                    is_codelist: true,
                });
            }
        }
        Some(RefClassificationKind::EntityReference) => {
            // Array entity refs are represented as junction child tables
            // (CompositionNodes), never as columns on the parent table.
            if col.is_array {
                return None;
            }
            // Only append `_id` when the schema-side column name doesn't
            // already carry the suffix (e.g. `tenantId` -> `tenant_id`).
            let col_name = if raw_name.ends_with("_id") {
                raw_name.to_string()
            } else {
                format!("{}_id", raw_name)
            };
            if !description.is_empty() {
                comments.push(ColumnComment {
                    column: col_name.clone(),
                    comment: description.to_string(),
                });
            }
            columns.push(ColumnDef {
                name: col_name.clone(),
                pg_type: "UUID".to_string(),
                nullable: col.is_optional,
                default: None,
                is_primary_key: false,
                is_array: false,
            });
            if let Some(ref fk) = col.fk_target {
                foreign_keys.push(ForeignKeyDef {
                    column_name: strip_rsharp(&col_name),
                    column: col_name,
                    references_schema: fk.schema.clone(),
                    references_table: fk.table.clone(),
                    references_column: fk.column.clone(),
                    on_delete: fk.on_delete.clone(),
                    is_codelist: false,
                });
            }
        }
        Some(RefClassificationKind::CodelistCheck) | Some(RefClassificationKind::InlineEnum) => {
            // Array CodelistCheck properties are child CompositionNodes, not columns.
            if col.is_array && col.classification == Some(RefClassificationKind::CodelistCheck) {
                return None;
            }
            if !description.is_empty() {
                comments.push(ColumnComment {
                    column: prop_name.clone(),
                    comment: description.to_string(),
                });
            }
            columns.push(ColumnDef {
                name: prop_name.clone(),
                pg_type: "TEXT".to_string(),
                nullable: col.is_optional,
                default: None,
                is_primary_key: false,
                is_array: col.is_array,
            });
            if !col.is_array && !col.check_values.is_empty() {
                let expr = col
                    .check_values
                    .iter()
                    .map(|v| dollar_quote(v))
                    .collect::<Vec<_>>()
                    .join(", ");
                check_constraints.push(CheckConstraint {
                    name: codegraph_naming::truncate_pg_identifier(&format!(
                        "chk_{}_{}",
                        table_name, raw_name
                    )),
                    column: prop_name.clone(),
                    expression: format!("{} IN ({})", quote_if_reserved(raw_name), expr),
                    value_bound: false,
                });
            }
        }
        Some(RefClassificationKind::CompositeWrapper)
        | Some(RefClassificationKind::MediaWrapper) => {
            let is_media = col.classification == Some(RefClassificationKind::MediaWrapper);
            let mut col_names_for_check = Vec::new();
            for comp_col in &col.composite_columns {
                let composite_col_name = format!("{}{}", raw_name, comp_col.suffix);
                if !description.is_empty() {
                    comments.push(ColumnComment {
                        column: composite_col_name.clone(),
                        comment: description.to_string(),
                    });
                }
                if is_media {
                    col_names_for_check.push(quote_if_reserved(&composite_col_name));
                }
                columns.push(ColumnDef {
                    name: composite_col_name,
                    pg_type: comp_col.pg_type.clone(),
                    nullable: col.is_optional,
                    default: None,
                    is_primary_key: false,
                    is_array: false,
                });
            }
            if is_media && col_names_for_check.len() == 2 {
                let nulls = col_names_for_check
                    .iter()
                    .map(|c| format!("{c} IS NULL"))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                let not_nulls = col_names_for_check
                    .iter()
                    .map(|c| format!("{c} IS NOT NULL"))
                    .collect::<Vec<_>>()
                    .join(" AND ");
                check_constraints.push(CheckConstraint {
                    name: format!("chk_{}_complete", raw_name),
                    column: raw_name.clone(),
                    expression: format!("({nulls}) OR ({not_nulls})"),
                    value_bound: false,
                });
            }
        }
        Some(RefClassificationKind::ValueObject) => {
            // ValueObjects are represented as child CompositionNodes, not columns.
            return None;
        }
        None => {
            if !description.is_empty() {
                comments.push(ColumnComment {
                    column: prop_name.clone(),
                    comment: description.to_string(),
                });
            }
            let pg_type = if col.postgres_type.is_empty() {
                "TEXT".to_string()
            } else {
                col.postgres_type.clone()
            };
            check_constraints.extend(value_bound_checks(col, table_name, &pg_type));
            columns.push(ColumnDef {
                name: prop_name,
                pg_type,
                nullable: col.is_optional,
                default: None,
                is_primary_key: false,
                is_array: false,
            });
        }
    }

    Some((columns, foreign_keys, check_constraints, comments))
}

/// CHECK constraints enforcing a scalar column's declared value bounds
/// (issue #1044), so the database agrees with the request DTO's garde rules:
///
/// - `minLength`/`maxLength` on a text column → `char_length(col) …`
///   (characters, as JSON Schema and garde's `length(chars)` count);
/// - `minimum`/`maximum` on a numeric column → `col >= … AND col <= …`;
/// - `pattern` on a text column → `col ~ '…'`, using the PostgreSQL ARE
///   translation of the pattern. A pattern ARE cannot express is skipped with
///   a warning; the DTO still enforces it.
///
/// NULL satisfies a CHECK, so optional columns need no special case. Every
/// constraint is marked [`CheckConstraint::value_bound`], so dialects without
/// `has_value_checks` drop them.
fn value_bound_checks(col: &ColumnInfo, table_name: &str, pg_type: &str) -> Vec<CheckConstraint> {
    let mut checks = Vec::new();
    if col.is_array {
        return checks;
    }
    let bounds = &col.constraints;
    let column = quote_if_reserved(&col.name);
    let name = |suffix: &str| {
        codegraph_naming::truncate_pg_identifier(&format!(
            "chk_{}_{}_{}",
            table_name, col.name, suffix
        ))
    };
    let mut push = |suffix: &str, expression: String| {
        checks.push(CheckConstraint {
            name: name(suffix),
            column: col.name.clone(),
            expression,
            value_bound: true,
        });
    };

    if is_text_type(pg_type) {
        let length = match (bounds.min_length, bounds.max_length) {
            (Some(min), Some(max)) => {
                Some(format!("char_length({column}) BETWEEN {min} AND {max}"))
            }
            (Some(min), None) => Some(format!("char_length({column}) >= {min}")),
            (None, Some(max)) => Some(format!("char_length({column}) <= {max}")),
            (None, None) => None,
        };
        if let Some(expression) = length {
            push("len", expression);
        }
        if let Some(pattern) = bounds.pattern.as_deref() {
            match crate::validation::pattern::translate(pattern) {
                Ok(translated) => match translated.postgres {
                    Ok(are) => push(
                        "pattern",
                        format!("{column} ~ {}", tagged_dollar_quote(&are)),
                    ),
                    Err(reason) => eprintln!(
                        "warning: {table_name}.{}: pattern {pattern:?} has no PostgreSQL \
                         equivalent ({reason}); no CHECK emitted, the request DTO still \
                         enforces it",
                        col.name
                    ),
                },
                Err(reason) => eprintln!(
                    "warning: {table_name}.{}: pattern {pattern:?} is not a supported regex \
                     ({reason}); no CHECK emitted",
                    col.name
                ),
            }
        }
    } else if is_numeric_type(pg_type) {
        let range = match (bounds.minimum, bounds.maximum) {
            (Some(min), Some(max)) => Some(format!("{column} >= {min} AND {column} <= {max}")),
            (Some(min), None) => Some(format!("{column} >= {min}")),
            (None, Some(max)) => Some(format!("{column} <= {max}")),
            (None, None) => None,
        };
        if let Some(expression) = range {
            push("range", expression);
        }
    }
    checks
}

/// Dollar-quote a regex body. Patterns routinely end in `$`, which plain `$$…$$`
/// quoting would swallow (`$$^a$$$`), so use a named tag that provably closes
/// only at the end.
fn tagged_dollar_quote(body: &str) -> String {
    let mut n = 0usize;
    loop {
        let tag = if n == 0 {
            "$re$".to_string()
        } else {
            format!("$re{n}$")
        };
        let quoted = format!("{body}{tag}");
        if quoted.find(&tag) == Some(body.len()) {
            return format!("{tag}{body}{tag}");
        }
        n += 1;
    }
}

fn is_text_type(pg_type: &str) -> bool {
    let t = pg_type.trim().to_ascii_uppercase();
    t == "TEXT"
        || t.starts_with("VARCHAR")
        || t.starts_with("CHARACTER")
        || t.starts_with("CHAR")
        || t == "CITEXT"
}

fn is_numeric_type(pg_type: &str) -> bool {
    let t = pg_type.trim().to_ascii_uppercase();
    [
        "SMALLINT",
        "INTEGER",
        "INT",
        "INT2",
        "INT4",
        "INT8",
        "BIGINT",
        "REAL",
        "FLOAT4",
        "FLOAT8",
        "DOUBLE PRECISION",
        "NUMERIC",
        "DECIMAL",
        "SERIAL",
        "BIGSERIAL",
    ]
    .iter()
    .any(|n| t == *n || t.starts_with(&format!("{n}(")))
}

/// FK column a child table/entity uses to reference its parent. Suffix-aware
/// so parents whose table name already ends in `_id` don't double it
/// (`evidence_extracted_field_id` → `evidence_extracted_field_id`, not
/// `evidence_extracted_field_id_id`). Delegates to the codegraph-naming
/// single source of truth (issue #460) shared with entity/repository
/// generation.
pub(crate) fn child_parent_fk_column(parent_table_name: &str) -> String {
    codegraph_naming::child_parent_fk_column(parent_table_name)
}
