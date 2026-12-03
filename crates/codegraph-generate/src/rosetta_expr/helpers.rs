use codegraph_naming::to_snake_case;
use phero_ir::rune::{RuneExpr, SymbolReference};

use super::error::TranspileError;

/// The rejected-node name a [`TranspileError`] carries for an expression:
/// the PascalCase family names the transpiler has always reported
/// (`"Binary"`, `"Switch"`, …), so generated `TODO(#262)` markers do not
/// move with the wire shape.
pub fn kind_name(expr: &RuneExpr) -> &'static str {
    match expr {
        RuneExpr::Boolean(_) => "Boolean",
        RuneExpr::String(_) => "String",
        RuneExpr::Number(_) => "Number",
        RuneExpr::Int(_) => "Int",
        RuneExpr::List(_) => "List",
        RuneExpr::SymbolReference(_) => "SymbolReference",
        RuneExpr::ImplicitVariable => "ImplicitVariable",
        RuneExpr::FeatureCall(_) => "FeatureCall",
        RuneExpr::DeepFeatureCall(_) => "DeepFeatureCall",
        RuneExpr::Binary(_) => "Binary",
        RuneExpr::Join(_) => "Join",
        RuneExpr::Conditional(_) => "Conditional",
        RuneExpr::OnlyExists(_) => "OnlyExists",
        RuneExpr::Exists(_) => "Exists",
        RuneExpr::Absent(_) => "Absent",
        RuneExpr::OnlyElement(_) => "OnlyElement",
        RuneExpr::Count(_) => "Count",
        RuneExpr::Flatten(_) => "Flatten",
        RuneExpr::Distinct(_) => "Distinct",
        RuneExpr::Reverse(_) => "Reverse",
        RuneExpr::First(_) => "First",
        RuneExpr::Last(_) => "Last",
        RuneExpr::Sum(_) => "Sum",
        RuneExpr::AsKey(_) => "AsKey",
        RuneExpr::OneOf(_) => "OneOf",
        RuneExpr::Choice(_) => "Choice",
        RuneExpr::ToString(_) => "ToString",
        RuneExpr::ToNumber(_) => "ToNumber",
        RuneExpr::ToInt(_) => "ToInt",
        RuneExpr::ToTime(_) => "ToTime",
        RuneExpr::ToEnum(_) => "ToEnum",
        RuneExpr::ToDate(_) => "ToDate",
        RuneExpr::ToDateTime(_) => "ToDateTime",
        RuneExpr::ToZonedDateTime(_) => "ToZonedDateTime",
        RuneExpr::Switch(_) => "Switch",
        RuneExpr::WithMeta(_) => "WithMeta",
        RuneExpr::As(_) => "As",
        RuneExpr::Then(_) => "Then",
        RuneExpr::Filter(_) => "Filter",
        RuneExpr::Map(_) => "Map",
        RuneExpr::Reduce(_) => "Reduce",
        RuneExpr::Sort(_) => "Sort",
        RuneExpr::Min(_) => "Min",
        RuneExpr::Max(_) => "Max",
        RuneExpr::Constructor(_) => "Constructor",
    }
}

/// The argument a postfix / functional / cast operation chains onto, if
/// the expression is one.
fn chained_argument(expr: &RuneExpr) -> Option<&RuneExpr> {
    match expr {
        RuneExpr::Flatten(a)
        | RuneExpr::Distinct(a)
        | RuneExpr::Reverse(a)
        | RuneExpr::First(a)
        | RuneExpr::Last(a)
        | RuneExpr::Sum(a)
        | RuneExpr::OnlyElement(a)
        | RuneExpr::Count(a)
        | RuneExpr::ToString(a)
        | RuneExpr::ToNumber(a)
        | RuneExpr::ToInt(a)
        | RuneExpr::ToDate(a)
        | RuneExpr::ToDateTime(a)
        | RuneExpr::ToZonedDateTime(a)
        | RuneExpr::ToTime(a) => Some(a),
        RuneExpr::Min(f)
        | RuneExpr::Max(f)
        | RuneExpr::Filter(f)
        | RuneExpr::Map(f)
        | RuneExpr::Reduce(f)
        | RuneExpr::Sort(f)
        | RuneExpr::Then(f) => Some(&f.argument),
        RuneExpr::WithMeta(w) => Some(&w.argument),
        _ => None,
    }
}

/// The snake_case symbol at the root of a receiver/argument chain, if the
/// chain bottoms out in a plain field reference. Used for collection /
/// numeric knowledge gating: `prices filter [...] sum` roots at `prices`.
pub(super) fn root_symbol(expr: &RuneExpr) -> Option<String> {
    match expr {
        RuneExpr::SymbolReference(s) => Some(to_snake_case(&s.symbol)),
        RuneExpr::FeatureCall(c) | RuneExpr::DeepFeatureCall(c) => root_symbol(&c.receiver),
        other => root_symbol(chained_argument(other)?),
    }
}

/// Flatten a receiver chain into its `SymbolReference` root plus the
/// features outermost-last (`FeatureCall{recv: sym(a), feature: b}` →
/// `(sym(a), ["b"])`). `None` when the chain does not bottom out in a
/// plain `SymbolReference` (wrappers, literals, calls) — callers fall
/// back to the generic emission path.
pub(super) fn chain_parts(expr: &RuneExpr) -> Option<(&SymbolReference, Vec<String>)> {
    match expr {
        RuneExpr::SymbolReference(s) => Some((s, Vec::new())),
        RuneExpr::FeatureCall(c) | RuneExpr::DeepFeatureCall(c) => {
            let feature = c.feature.as_deref()?;
            let (root, mut rest) = chain_parts(&c.receiver)?;
            rest.push(feature.to_string());
            Some((root, rest))
        }
        _ => None,
    }
}

/// Kinds whose fragment must be parenthesized when composed as an operand —
/// their surface form can bind differently in Rust.
pub(super) fn wraps_as_operand(expr: &RuneExpr) -> bool {
    matches!(
        expr,
        RuneExpr::Binary(_) | RuneExpr::Conditional(_) | RuneExpr::Switch(_) | RuneExpr::Then(_)
    )
}

pub(super) fn wrap_operand(expr: &RuneExpr, code: String) -> String {
    if wraps_as_operand(expr) {
        format!("({code})")
    } else {
        code
    }
}

pub(super) fn kind_for(op: &str) -> &'static str {
    match op {
        "filter" => "Filter",
        "map" => "Map",
        "min" => "Min",
        "max" => "Max",
        "sum" => "Sum",
        _ => "Reduce",
    }
}

pub(super) fn date_time_gap(kind: &str) -> String {
    format!(
        "{kind} needs a date-time library (chrono is absent from codegraph-generate by design; documented gap)"
    )
}

pub(super) fn reduce_gap() -> String {
    "reduce has no init field in the Rune serialization: the a,b[body] form needs \
     first-element-as-init (Iterator::reduce yields a non-composable Option) and the \
     [init] bracket form is stored as an empty-parameter inline function — documented gap"
        .to_string()
}

pub(super) fn optional_field_error(field: &str) -> TranspileError {
    TranspileError::new(
        "SymbolReference",
        format!("optional field '{field}' accessed bare (touch optionals via exists/absent)"),
    )
}

/// Re-wrap a bare-optional-field error raised for a feature-call receiver:
/// the optional rule is the same, but the call is the rejected node.
pub(super) fn optional_receiver_error(call: &str, err: TranspileError) -> TranspileError {
    if err.kind == "SymbolReference"
        && let Some(field) = err
            .detail
            .strip_prefix("optional field '")
            .and_then(|rest| rest.split('\'').next())
    {
        return TranspileError::new(
            call,
            format!("optional receiver requires exists-guard: '{field}'"),
        );
    }
    err
}
/// A Rust string literal with `"` / `\` (and control-char) escaping.
pub(super) fn string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}
