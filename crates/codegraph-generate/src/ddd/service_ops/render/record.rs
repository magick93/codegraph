//! The record-answering form of a service operation's lowering (issue
//! #1115).
//!
//! A hand-written body composes generated operations through their
//! `{fn}_in` callables, which run on the body's unit of work and answer the
//! saved record. Both forms come from ONE lowering: this pass replaces each
//! data envelope of the rendered HTTP arm (`Ok(axum::Json(json!({ "data":
//! X, … })).into_response())`, early returns included) with `Ok(X)`. A block
//! holding an answer it does not recognise has no record form, rather than
//! one that would not compile.

use super::super::types::{ChildAction, ExecutionKind, ServiceOpRoute};
use super::{create, render_execution_block};

/// The answer openings an arm may render.
const OPENINGS: &[&str] = &[
    "Ok(axum::Json(serde_json::json!({",
    "Ok((StatusCode::CREATED, Json(serde_json::json!({",
];

/// The end of every answer.
const CLOSING: &str = ".into_response())";

/// The body of the operation's `{fn}_in` callable, or `None` for an
/// operation that does not answer its entity's record.
#[must_use]
pub fn render_in_block(op: &ServiceOpRoute) -> Option<String> {
    match &op.execution {
        ExecutionKind::Create { plan } => Some(create::create_record_block(op, plan)),
        ExecutionKind::Body { plan } if plan.returns_value => None,
        // A background operation answers before its body runs.
        ExecutionKind::Manual {
            background: Some(_),
            ..
        } => None,
        ExecutionKind::Read
        | ExecutionKind::Update { .. }
        | ExecutionKind::Body { .. }
        | ExecutionKind::Manual { .. }
        | ExecutionKind::ChildOp {
            action: ChildAction::Add | ChildAction::Save,
            ..
        } => record_answers(&render_execution_block(op)),
        _ => None,
    }
}

/// Replace every data envelope of `block` with the record it carries.
fn record_answers(block: &str) -> Option<String> {
    let mut out = String::with_capacity(block.len());
    let mut rest = block;
    let mut answers = 0usize;
    while let Some((at, opening)) = OPENINGS
        .iter()
        .filter_map(|opening| rest.find(opening).map(|at| (at, *opening)))
        .min_by_key(|(at, _)| *at)
    {
        out.push_str(&rest[..at]);
        let after = &rest[at + opening.len()..];
        let end = after.find(CLOSING)?;
        let data = after[..end]
            .trim_start()
            .strip_prefix("\"data\": ")?
            .split_once(",\n")?
            .0
            .trim();
        // A body's `return x;` answers `&(x)`, which borrows a local.
        let record = match data.strip_prefix("&(").and_then(|d| d.strip_suffix(')')) {
            Some(local) => format!("{local}.clone()"),
            None => data.to_string(),
        };
        if !record
            .trim_end_matches(".clone()")
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '#'))
        {
            return None;
        }
        out.push_str(&format!("Ok({record})"));
        rest = &after[end + CLOSING.len()..];
        answers += 1;
    }
    out.push_str(rest);
    (answers > 0 && !out.contains("into_response()")).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddd::service_ops::render::test_support;

    fn route(execution: ExecutionKind) -> ServiceOpRoute {
        test_support::route(
            "PayRunService",
            "submit",
            test_support::payroll_facts(),
            execution,
            true,
        )
    }

    /// The update arm answers twice (the idempotent read and the write):
    /// both answer the record, and the statements are otherwise the arm's.
    #[test]
    fn every_answer_of_the_update_arm_becomes_the_record() {
        let op = route(ExecutionKind::Update { state: None });
        let block = render_in_block(&op).expect("an update answers its record");
        assert!(block.contains("        return Ok(response);\n"), "{block}");
        assert!(block.ends_with("    Ok(updated)"), "{block}");
        assert!(!block.contains("into_response"), "{block}");
        assert_eq!(
            block.matches("_commands.update_in(").count(),
            1,
            "one write, as the route: {block}"
        );
    }

    #[test]
    fn a_read_answers_the_loaded_record() {
        assert_eq!(
            render_in_block(&route(ExecutionKind::Read)).as_deref(),
            Some("    Ok(response)")
        );
    }

    /// An op that answers something else has no record form.
    #[test]
    fn a_delete_or_a_seam_has_no_record_form() {
        assert!(render_in_block(&route(ExecutionKind::Delete)).is_none());
        let seam = ExecutionKind::Seam {
            reason: "no lowering".to_string(),
        };
        assert!(render_in_block(&route(seam)).is_none());
    }

    #[test]
    fn a_body_local_is_cloned_and_an_unknown_answer_refuses() {
        let body = "    return Ok(axum::Json(serde_json::json!({\n        \"data\": &(saved),\n        \"meta\": {}\n    })).into_response());\n";
        assert_eq!(
            record_answers(body).as_deref(),
            Some("    return Ok(saved.clone());\n")
        );
        let odd = body.replace("&(saved)", "&(saved.total + 1)");
        assert!(record_answers(&odd).is_none());
    }
}
