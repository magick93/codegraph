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
use polyglot_sql::{DialectType, annotate_types};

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
