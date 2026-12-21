//! The client-side copy of an op-level `when` guard (issue #1113 ask 3):
//! the generated UI hides an action button whose guard the server would
//! refuse, instead of letting the user find the rule through a 403.
//!
//! Only guards over the bound record's OWN fields are lowered — the page
//! holds the record, nothing else. Anything outside the closed subset
//! (injected or root paths, arithmetic, calls, ordering over non-numbers)
//! lowers to `None`: the button stays and the server decides. The client
//! copy is a convenience; the handler's gate is the rule.
//!
//! The expression reads the record through the placeholder [`RECORD`],
//! which the page generator replaces with its own record expression. Wire
//! keys follow the project's DTO casing; a codelist compares by its wire
//! value, which is the code its `Display` prints — the same comparison the
//! handler makes.

use std::collections::HashMap;

use phero_expr::{BinOp, Expr, ExprKind, UnOp};

use super::transitions::dto_wire_key;
use super::types::{FieldInfo, FieldKind};
use crate::project_config::DtoKeyCasing;

/// The record placeholder in a lowered client guard.
pub const RECORD: &str = "__record__";

/// The TypeScript form of `condition`, or `None` when it is not decidable
/// from the record alone.
pub fn lower_client_guard(
    condition: &str,
    fields: &HashMap<String, FieldInfo>,
    states: &[String],
    casing: DtoKeyCasing,
) -> Option<String> {
    let parsed = phero_expr::parse(condition);
    let ast = parsed.ast.filter(|_| parsed.errors.is_empty())?;
    lower(&ast, fields, states, casing)
}

enum Operand {
    Field(FieldInfo, String),
    Literal(String, Literal),
}

#[derive(PartialEq, Eq)]
enum Literal {
    Number,
    Text,
    Bool,
    Null,
}

fn operand(
    expr: &Expr,
    fields: &HashMap<String, FieldInfo>,
    states: &[String],
    casing: DtoKeyCasing,
) -> Option<Operand> {
    let text = |s: &str| serde_json::to_string(s).ok();
    match &expr.kind {
        ExprKind::Int(v) => Some(Operand::Literal(v.to_string(), Literal::Number)),
        ExprKind::Float(v) => Some(Operand::Literal(format!("{v:?}"), Literal::Number)),
        ExprKind::String(s) => Some(Operand::Literal(text(s)?, Literal::Text)),
        ExprKind::Bool(b) => Some(Operand::Literal(b.to_string(), Literal::Bool)),
        ExprKind::Null => Some(Operand::Literal("null".to_string(), Literal::Null)),
        ExprKind::Date { text: t, .. } => {
            crate::db::expr_sql::parse_date_text(t)?;
            Some(Operand::Literal(text(t)?, Literal::Text))
        }
        ExprKind::Unary {
            op: UnOp::Neg,
            expr: inner,
        } => match &inner.kind {
            ExprKind::Int(v) => Some(Operand::Literal(format!("-{v}"), Literal::Number)),
            ExprKind::Float(v) => Some(Operand::Literal(format!("-{v:?}"), Literal::Number)),
            _ => None,
        },
        ExprKind::Name(name) => {
            if let Some(field) = fields.get(name) {
                let key = dto_wire_key(&field.rust_name, casing);
                return Some(Operand::Field(field.clone(), format!("{RECORD}?.{key}")));
            }
            states
                .iter()
                .any(|s| s == name)
                .then(|| Some(Operand::Literal(text(name)?, Literal::Text)))
                .flatten()
        }
        // A qualified enum literal (`PayRunStatus.Draft`).
        ExprKind::FeatureAccess { receiver, name, .. }
            if matches!(&receiver.kind, ExprKind::Name(n) if !fields.contains_key(n))
                && states.iter().any(|s| s == &name.value) =>
        {
            Some(Operand::Literal(text(&name.value)?, Literal::Text))
        }
        _ => None,
    }
}

fn comparable(field: &FieldInfo, literal: &Literal, ordering: bool) -> bool {
    if *literal == Literal::Null {
        return !ordering;
    }
    match field.kind {
        FieldKind::Integer | FieldKind::Float => *literal == Literal::Number,
        FieldKind::String | FieldKind::Codelist | FieldKind::Date => {
            !ordering && *literal == Literal::Text
        }
        FieldKind::Bool => !ordering && *literal == Literal::Bool,
        FieldKind::Unsupported => false,
    }
}

fn lower(
    expr: &Expr,
    fields: &HashMap<String, FieldInfo>,
    states: &[String],
    casing: DtoKeyCasing,
) -> Option<String> {
    match &expr.kind {
        ExprKind::Bool(b) => Some(b.to_string()),
        ExprKind::Unary {
            op: UnOp::Not,
            expr: inner,
        } => Some(format!("!({})", lower(inner, fields, states, casing)?)),
        ExprKind::Name(name) => {
            let field = fields.get(name)?;
            (field.kind == FieldKind::Bool).then(|| {
                format!(
                    "({RECORD}?.{} === true)",
                    dto_wire_key(&field.rust_name, casing)
                )
            })
        }
        ExprKind::Binary { op, lhs, rhs } => match op {
            BinOp::And | BinOp::Or => Some(format!(
                "({} {} {})",
                lower(lhs, fields, states, casing)?,
                if *op == BinOp::And { "&&" } else { "||" },
                lower(rhs, fields, states, casing)?
            )),
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let ordering = matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
                let (field, path, literal, lit_kind, flipped) = match (
                    operand(lhs, fields, states, casing)?,
                    operand(rhs, fields, states, casing)?,
                ) {
                    (Operand::Field(f, p), Operand::Literal(l, k)) => (f, p, l, k, false),
                    (Operand::Literal(l, k), Operand::Field(f, p)) => (f, p, l, k, true),
                    _ => return None,
                };
                if !comparable(&field, &lit_kind, ordering) {
                    return None;
                }
                let js_op = match (op, flipped) {
                    (BinOp::Eq, _) if lit_kind == Literal::Null => "==",
                    (BinOp::Ne, _) if lit_kind == Literal::Null => "!=",
                    (BinOp::Eq, _) => "===",
                    (BinOp::Ne, _) => "!==",
                    (BinOp::Lt, false) | (BinOp::Gt, true) => "<",
                    (BinOp::Le, false) | (BinOp::Ge, true) => "<=",
                    (BinOp::Gt, false) | (BinOp::Lt, true) => ">",
                    (BinOp::Ge, false) | (BinOp::Le, true) => ">=",
                    _ => return None,
                };
                if ordering {
                    // An absent value never satisfies an ordering (the
                    // handler's `is_some_and`).
                    Some(format!(
                        "(typeof {path} === \"number\" && {path} {js_op} {literal})"
                    ))
                } else {
                    Some(format!("({path} {js_op} {literal})"))
                }
            }
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> HashMap<String, FieldInfo> {
        let mut map = HashMap::new();
        for (name, rust, kind, optional) in [
            ("payRunStatus", "pay_run_status", FieldKind::Codelist, false),
            ("total", "total", FieldKind::Integer, false),
            ("note", "note", FieldKind::String, true),
            ("locked", "locked", FieldKind::Bool, false),
        ] {
            map.insert(
                name.to_string(),
                FieldInfo {
                    rust_name: rust.to_string(),
                    kind,
                    optional,
                },
            );
        }
        map
    }

    fn states() -> Vec<String> {
        vec!["Draft".to_string(), "Posted".to_string()]
    }

    #[test]
    fn own_record_guards_lower_to_typescript() {
        assert_eq!(
            lower_client_guard(
                "payRunStatus == Draft && total > 0",
                &fields(),
                &states(),
                DtoKeyCasing::Snake
            )
            .as_deref(),
            Some(
                "((__record__?.pay_run_status === \"Draft\") && (typeof __record__?.total === \"number\" && __record__?.total > 0))"
            )
        );
        assert_eq!(
            lower_client_guard(
                "note != null || !locked",
                &fields(),
                &states(),
                DtoKeyCasing::Camel
            )
            .as_deref(),
            Some("((__record__?.note != null) || !((__record__?.locked === true)))")
        );
        assert_eq!(
            lower_client_guard(
                "PayRunStatus.Posted != payRunStatus",
                &fields(),
                &states(),
                DtoKeyCasing::Camel
            )
            .as_deref(),
            Some("(__record__?.payRunStatus !== \"Posted\")")
        );
    }

    #[test]
    fn guards_the_record_cannot_decide_stay_with_the_server() {
        for condition in [
            "TimecardRepository.timecardStatus == Approved",
            "total + 1 > 2",
            "payRunStatus > Draft",
            "unknownField == 1",
            "note == 3",
        ] {
            assert_eq!(
                lower_client_guard(condition, &fields(), &states(), DtoKeyCasing::Snake),
                None,
                "{condition}"
            );
        }
    }
}
