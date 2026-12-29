//! How an exposed function's endpoint answers a failure (issues #337, #1131).
//!
//! A `manual`, `sql` or `external` function can fail, so its endpoint answers
//! the app's error body (`crate::error::AppError`). A modeled (`dsl`) function
//! cannot: its endpoint only ever answers 501 for a body that did not
//! transpile, in the small JSON payload it has always had.

use crate::code_writer::{CodeWriter, wln};
use crate::rust_usage::uses_ident;

/// The `Err` type of an endpoint that can fail.
pub(super) const APP_ERROR: &str = "crate::error::AppError";
/// The `Err` type of a modeled function's endpoint.
pub(super) const MODELED_ERROR: &str = "(StatusCode, Json<serde_json::Value>)";

const NOT_IMPLEMENTED: &str = r#"
/// What a modeled function answers when its body did not transpile.
#[derive(ToSchema)]
#[schema(as = FunctionNotImplemented)]
pub struct FunctionNotImplemented {
    /// `not_implemented`.
    pub error: String,
    pub function: String,
    pub hint: String,
}

/// 501 payload naming the function and the gap.
fn not_implemented(function: &str, hint: &str) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(serde_json::json!({
            "error": "not_implemented",
            "function": function,
            "hint": hint,
        })),
    )
}
"#;

const INTERNAL_ERROR: &str = r#"
/// 500 payload for a failed sql-bound call (issue #450).
fn internal_error(function: &str, error: impl std::fmt::Display) -> (StatusCode, Json<serde_json::Value>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({
            "error": "internal_error",
            "function": function,
            "detail": error.to_string(),
        })),
    )
}
"#;

const NO_PROVIDER: &str = r#"
/// 501 naming the function and what it still needs.
fn no_provider(function: &str, hint: &str) -> crate::error::AppError {
    crate::error::AppError {
        status: StatusCode::NOT_IMPLEMENTED,
        code: "NOT_IMPLEMENTED",
        message: format!("{function}: {hint}"),
        details: None,
        correlation_id: None,
    }
}
"#;

const FUNCTION_FAILED: &str = r#"
/// 500 for a call that failed: the reason goes to the log, not to the caller.
fn function_failed(function: &str, error: impl std::fmt::Display) -> crate::error::AppError {
    tracing::error!(function, %error, "function call failed");
    crate::error::AppError::internal(format!("The function {function} failed"))
}
"#;

/// The imports and helpers the emitted `endpoints` name. A module whose
/// functions are all modeled keeps the pair it was first generated with.
pub(super) fn emit_helpers(code: &mut CodeWriter, endpoints: &str, can_fail: bool) {
    let helpers: Vec<&str> = if can_fail {
        [
            ("not_implemented", NOT_IMPLEMENTED),
            ("no_provider", NO_PROVIDER),
            ("function_failed", FUNCTION_FAILED),
        ]
        .into_iter()
        .filter(|(name, _)| uses_ident(endpoints, name))
        .map(|(_, source)| source)
        .collect()
    } else {
        vec![NOT_IMPLEMENTED, INTERNAL_ERROR]
    };
    for line in helpers.iter().flat_map(|source| source.lines()) {
        wln!(code, "{line}");
    }
}

/// Whether the module imports `StatusCode`.
pub(super) fn uses_status_code(endpoints: &str) -> bool {
    uses_ident(endpoints, "StatusCode") || uses_ident(endpoints, "no_provider")
}
