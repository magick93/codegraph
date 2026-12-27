//! Reading the expressions a model author wrote (pherolang `when`
//! conditions, invariants, queries, derived members).
//!
//! Each target language keeps its own lowering, because each has its own
//! typing rules. What they share is here: accepting the source text, and
//! naming a construct in a refusal.

use phero_expr::{Expr, ExprKind};

/// Parse `source`, refusing text the parser only recovered from. The error
/// is the parser's own message.
pub(crate) fn parse(source: &str) -> Result<Expr, String> {
    let parsed = phero_expr::parse(source);
    if parsed.errors.is_empty()
        && let Some(expr) = parsed.ast
    {
        return Ok(expr);
    }
    let messages: Vec<String> = parsed.errors.iter().map(|e| e.message.clone()).collect();
    Err(if messages.is_empty() {
        "no expression".to_string()
    } else {
        messages.join("; ")
    })
}

/// `expr` as source text, for a diagnostic.
pub(crate) fn source_text(expr: &Expr) -> String {
    phero_expr::print(expr).unwrap_or_else(|_| "<expression>".to_string())
}

/// What a refusal calls `expr`'s construct.
pub(crate) fn construct(expr: &Expr) -> String {
    match &expr.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Date { .. } => format!("the literal `{}`", source_text(expr)),
        ExprKind::Null => "`null` (compare a field to null instead)".to_string(),
        ExprKind::Name(name) => format!("the name `{name}`"),
        ExprKind::FeatureAccess {
            optional_safe: true,
            ..
        } => "`?.` (safe navigation)".to_string(),
        ExprKind::FeatureAccess { .. } => format!("the navigation `{}`", source_text(expr)),
        ExprKind::Coalesce { .. } => "`?:`".to_string(),
        ExprKind::Call { receiver, name, .. } => format!(
            "an operation call (`{}.{}`)",
            source_text(receiver),
            name.value
        ),
        ExprKind::FunctionCall { name, .. } => {
            format!("a package-function call (`{}`)", name.value)
        }
        ExprKind::Algebra { kind, .. } => format!("collection algebra `{kind}`"),
        ExprKind::Binary { op, .. } if op.is_arithmetic() => format!("arithmetic (`{op}`)"),
        ExprKind::Binary { op, .. } => format!("the operator `{op}`"),
        ExprKind::Unary { op, .. } => format!("the operator `{op}`"),
        ExprKind::If { .. } => "`if`".to_string(),
        ExprKind::Let { .. } => "`let`".to_string(),
        ExprKind::Lambda { .. } => "a lambda".to_string(),
        ExprKind::ListLiteral(_) => "a list literal".to_string(),
    }
}

/// Parse a `YYYY-MM-DD` calendar date (proleptic Gregorian, optional `-` year
/// sign) into `(year, month, day)`.
///
/// Mirrors phero-expr's private `parse_date_text`, so both sides accept
/// exactly the same literal text.
pub(crate) fn parse_date_text(text: &str) -> Option<(i32, u32, u32)> {
    let (sign, rest) = match text.strip_prefix('-') {
        Some(rest) => (-1i64, rest),
        None => (1, text),
    };
    let mut parts = rest.split('-');
    let (year_text, month_text, day_text) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let number = |part: &str, min_width: usize| -> Option<i64> {
        if part.len() < min_width || !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse::<i64>().ok()
    };
    let year = i32::try_from(sign * number(year_text, 4)?).ok()?;
    let month = u32::try_from(number(month_text, 2)?).ok()?;
    let day = u32::try_from(number(day_text, 2)?).ok()?;
    if month == 0 || month > 12 {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let length = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    };
    if day == 0 || day > length {
        return None;
    }
    Some((year, month, day))
}
