//! The statement text the DD10 schema check validates (issue #978).
//!
//! polyglot-sql (`=0.14.4`, the latest release) types `temporal - temporal`
//! as the LEFT operand's family, so `as_of - hire_date` reads as a `date`
//! and every arithmetic or numeric function over it is refused (E212/E213),
//! although Postgres answers an `integer` day count. Until upstream fixes
//! its inference, the check validates a copy of the statement in which each
//! `date - date` subtraction is wrapped in `CAST(… AS INT)` — Postgres'
//! own result type, so nothing the database would refuse is let through.
//! The EMITTED query keeps the authored text: only the check sees the copy.
//!
//! The same copy states `array_to_string(…)` as `text` (issue #1080): the
//! function returns text in Postgres, but polyglot types it as its array
//! argument, which refused a UNION against a text column (E215).
//!
//! The operand types come from polyglot's own annotator over the same
//! physical schema the check validates against, so alias resolution and
//! column typing are polyglot's, not a second copy.

use polyglot_sql::dialects::transform_recursive;
use polyglot_sql::expressions::{Cast, DataType, Expression, Paren};
use polyglot_sql::validation::{
    ValidationSchema, mapping_schema_from_validation_schema_with_dialect,
};
use polyglot_sql::{DialectType, ExpressionWalk, annotate_types};

/// The statement the schema check should validate: `body` with every
/// `date - date` wrapped as an integer, or `body` unchanged when the
/// statement has no such subtraction (or cannot be parsed/regenerated —
/// the check then reports on the authored text as before).
pub(crate) fn check_text(body: &str, schema: &ValidationSchema) -> String {
    rewrite(body, schema).unwrap_or_else(|| body.to_string())
}

fn rewrite(body: &str, schema: &ValidationSchema) -> Option<String> {
    let mut expression = polyglot_sql::parse_one(body, DialectType::PostgreSQL).ok()?;
    let mapping =
        mapping_schema_from_validation_schema_with_dialect(schema, DialectType::PostgreSQL);
    annotate_types(
        &mut expression,
        Some(&mapping),
        Some(DialectType::PostgreSQL),
    );
    let changed = std::cell::Cell::new(false);
    let rewritten = transform_recursive(expression, &|node| {
        // `array_to_string(…)` returns text (issue #1080); polyglot types it
        // as its array argument, so a UNION against a text column, or a
        // `nullif(…, '')` over it, is refused. The copy states the text.
        if is_array_to_string(&node) {
            changed.set(true);
            return Ok(cast_to(node, text()));
        }
        let Expression::Sub(mut op) = node else {
            return Ok(node);
        };
        let is_date = |e: &Expression| matches!(e.inferred_type(), Some(DataType::Date));
        // A subtraction already rewritten carries the INT marker.
        let marked = matches!(op.inferred_type, Some(DataType::Int { .. }));
        if marked || !is_date(&op.left) || !is_date(&op.right) {
            return Ok(Expression::Sub(op));
        }
        changed.set(true);
        op.inferred_type = Some(int());
        Ok(cast_to(Expression::Sub(op), int()))
    })
    .ok()?;
    if !changed.get() {
        return None;
    }
    polyglot_sql::generate(&rewritten, DialectType::PostgreSQL).ok()
}

/// `CAST((expression) AS to)`, typed `to`.
fn cast_to(expression: Expression, to: DataType) -> Expression {
    Expression::Cast(Box::new(Cast {
        this: Expression::Paren(Box::new(Paren {
            this: expression,
            trailing_comments: Vec::new(),
        })),
        to: to.clone(),
        trailing_comments: Vec::new(),
        double_colon_syntax: false,
        format: None,
        default: None,
        inferred_type: Some(to),
    }))
}

fn is_array_to_string(node: &Expression) -> bool {
    match node {
        Expression::ArrayToString(_) => true,
        Expression::Function(f) => f.name.eq_ignore_ascii_case("array_to_string"),
        _ => false,
    }
}

fn text() -> DataType {
    DataType::Text
}

fn int() -> DataType {
    DataType::Int {
        length: None,
        integer_spelling: false,
    }
}

/// The table references of `body` that cannot resolve at runtime (issue
/// #1115). The serving role's search_path holds no domain schema
/// (`public, extensions`), so a read model must spell every table as
/// `schema.table`, and polyglot matches a table by name alone, so a wrong
/// schema would otherwise pass the check. A name the statement's own `WITH`
/// clause defines is a CTE, not a table. A statement that does not parse
/// yields nothing here: the schema validation reports it.
pub(crate) fn table_refusals(body: &str, schema: &ValidationSchema) -> Vec<String> {
    let Ok(expression) = polyglot_sql::parse_one(body, DialectType::PostgreSQL) else {
        return Vec::new();
    };
    let ctes: std::collections::BTreeSet<String> = expression
        .find_all(|e| matches!(e, Expression::Cte(_)))
        .into_iter()
        .filter_map(|e| match e {
            Expression::Cte(cte) => Some(cte.alias.name.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let mut refusals = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for node in expression.find_all(|e| matches!(e, Expression::Table(_))) {
        let Expression::Table(table) = node else {
            continue;
        };
        let name = table.name.name.to_ascii_lowercase();
        let qualifier = table.schema.as_ref().map(|s| s.name.to_ascii_lowercase());
        if !seen.insert((qualifier.clone(), name.clone())) {
            continue;
        }
        let schemas: Vec<&str> = schema
            .tables
            .iter()
            .filter(|t| t.name.eq_ignore_ascii_case(&name))
            .filter_map(|t| t.schema.as_deref())
            .collect();
        match qualifier {
            None if ctes.contains(&name) => {}
            // An unknown table is the schema validation's refusal.
            None if schemas.is_empty() => {}
            None => refusals.push(format!(
                "table `{name}` is not schema-qualified; the serving role's search_path holds \
                 no domain schema, so write {}",
                schemas
                    .iter()
                    .map(|s| format!("`{s}.{name}`"))
                    .collect::<Vec<_>>()
                    .join(" or ")
            )),
            Some(qualifier) if schemas.iter().any(|s| s.eq_ignore_ascii_case(&qualifier)) => {}
            Some(qualifier) if schemas.is_empty() => {
                // Not a domain table (pgmq, a platform table): left to the
                // database.
                let _ = qualifier;
            }
            Some(qualifier) => refusals.push(format!(
                "table `{qualifier}.{name}` does not exist; `{name}` lives in {}",
                schemas
                    .iter()
                    .map(|s| format!("`{s}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
    refusals
}
