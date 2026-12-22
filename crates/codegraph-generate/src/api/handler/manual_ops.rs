//! Hand-written service-operation bodies (issue #1115).
//!
//! `[service_ops."Service.op"] implemented = "manual"` in `domains.toml`
//! keeps the route generated — its capability and `when` checks, the caller
//! guard, the record load, the transaction and the RLS session — and calls
//! a consumer-owned function in place of the generated body:
//!
//! - the handler module carries the [`CONTEXT_BLOCK`] type the function
//!   receives (`ManualOpContext`: the request's unit of work, the app state,
//!   the caller and the correlation id);
//! - the function lives in `src/domain/{domain}/{module}/manual_ops.rs`,
//!   beside the entity's DTOs, in the monolith or the domain's worker crate.
//!   With `[manual_ops] dir` the file is copied from
//!   `{dir}/{domain}/{module}.rs` on every run (a committed source survives
//!   a clean regeneration); otherwise a stub is written once and never
//!   overwritten.

use std::path::Path;

use crate::ddd::service_ops::{ExecutionKind, ServiceOpRoute};
use crate::error::{Error, Result};
use crate::traits::GeneratedFile;

/// The type every hand-written body receives, emitted into the handler
/// module (no trailing newline: the template supplies it).
pub(super) const CONTEXT_BLOCK: &str = concat!(
    "\n",
    "/// What a hand-written service-operation body receives (issue #1115).\n",
    "///\n",
    "/// `unit` is the request's unit of work: one transaction under this\n",
    "/// session's RLS scope. Call any query or command handler's `*_in` twin\n",
    "/// on it (`context.state.{domain}_{entity}_commands.update_in(context.unit,\n",
    "/// …)`) so every read and write joins that transaction; returning `Err`\n",
    "/// rolls it back, `Ok` commits it. A handler method without `_in` opens a\n",
    "/// transaction of its own: never call one here.\n",
    "///\n",
    "/// To run a generated service operation of this domain (its gates,\n",
    "/// decisions, transition and write) inside this transaction, call its\n",
    "/// `service_op_{op}_in(context.unit, context.state, context.api_key_info,\n",
    "/// context.headers, id, body)`.\n",
    "pub struct ManualOpContext<'u, 'a> {\n",
    "    pub unit: &'u crate::uow::Tx<'a>,\n",
    "    pub state: &'u AppState,\n",
    "    pub api_key_info: &'u ApiKeyInfo,\n",
    "    pub headers: &'u HeaderMap,\n",
    "    pub correlation_id: uuid::Uuid,\n",
    "}",
);

/// One manual operation of an entity.
pub(super) struct ManualOp {
    pub service: String,
    pub op_name: String,
    pub function: String,
    /// The typed decision functions the op `invokes` (issue #1115).
    pub decisions: Vec<String>,
}

/// The entity's manual operations, in route order.
pub(super) fn manual_routes(routes: &[ServiceOpRoute]) -> Vec<ManualOp> {
    routes
        .iter()
        .filter_map(|route| match &route.execution {
            ExecutionKind::Manual {
                function,
                decisions,
                ..
            } => Some(ManualOp {
                service: route.service.clone(),
                op_name: route.op_name.clone(),
                function: function.clone(),
                decisions: decisions.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// The path of an entity's hand-written bodies under a crate root.
pub(super) fn body_path(crate_root: &Path, domain: &str, module: &str) -> std::path::PathBuf {
    crate_root
        .join("src")
        .join("domain")
        .join(domain)
        .join(module)
        .join("manual_ops.rs")
}

/// The file holding an entity's hand-written bodies: copied from the
/// committed `dir` when configured, else a stub written only when absent.
pub(super) fn body_file(
    crate_root: &Path,
    committed_dir: Option<&Path>,
    domain: &str,
    module: &str,
    entity_name: &str,
    ops: &[ManualOp],
) -> Result<Option<GeneratedFile>> {
    if ops.is_empty() {
        return Ok(None);
    }
    let path = body_path(crate_root, domain, module);
    if let Some(dir) = committed_dir {
        let source = dir.join(domain).join(format!("{module}.rs"));
        let content = std::fs::read_to_string(&source).map_err(|e| {
            Error::Config(format!(
                "cannot read the hand-written bodies `{}` (issue #1115): {e}. It must define {}",
                source.display(),
                signatures(entity_name, ops)
            ))
        })?;
        return Ok(Some(GeneratedFile { path, content }));
    }
    if path.exists() {
        return Ok(None);
    }
    Ok(Some(GeneratedFile {
        path,
        content: stub(domain, module, entity_name, ops),
    }))
}

fn signatures(entity_name: &str, ops: &[ManualOp]) -> String {
    ops.iter()
        .map(|op| {
            format!(
                "`pub async fn {}(&ManualOpContext<'_, '_>, {entity_name}Response, \
                 Option<serde_json::Value>) -> Result<{entity_name}Response, AppError>`",
                op.function
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// The write-once stub: one function per manual operation, answering 501
/// until it is implemented.
/// The stub's doc lines naming the decision services the op invokes, which
/// the body evaluates itself.
fn decision_doc(domain: &str, decisions: &[String]) -> String {
    if decisions.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n///\n/// It invokes these decision services, evaluated in process (nothing is\n/// persisted until the body writes):",
    );
    for name in decisions {
        out.push_str(&format!(
            "\n/// - `crate::domain::{domain}::decisions::services::{name}`"
        ));
    }
    out
}

pub(super) fn stub(domain: &str, module: &str, entity_name: &str, ops: &[ManualOp]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        concat!(
            "//! Hand-written service-operation bodies of `{entity}` (issue #1115).\n",
            "//!\n",
            "//! WRITE-ONCE: codegraph writes this file only when it is absent, so your\n",
            "//! edits survive regeneration. To keep it in version control, move it to\n",
            "//! `<dir>/{domain}/{module}.rs` and set `[manual_ops] dir = \"<dir>\"` in\n",
            "//! `domains.toml`: it is then copied in on every run.\n",
            "//!\n",
            "//! Each function runs inside the request that called the operation, after\n",
            "//! the route's capability, `when` and caller checks and the record load.\n",
            "//! `context.unit` is the request's transaction under the caller's RLS\n",
            "//! session; call the generated handlers' `*_in` methods on it, or the\n",
            "//! domain's `service_op_{{op}}_in` functions to run a generated operation\n",
            "//! whole. An operation's declared `transition` has already been applied:\n",
            "//! the body receives the moved record. Return the\n",
            "//! saved aggregate, or an `AppError` (a 4xx is a business refusal);\n",
            "//! `Err` rolls the transaction back.\n",
            "\n",
            "use crate::api::{domain}::{module}_handler::ManualOpContext;\n",
            "use crate::domain::{domain}::{module}::dto_response::{entity}Response;\n",
            "use crate::error::AppError;\n",
        ),
        entity = entity_name,
        domain = domain,
        module = module,
    ));
    for op in ops {
        out.push_str(&format!(
            concat!(
                "\n",
                "/// `{service}.{op}`: replace the 501 with the operation's body.{decisions}\n",
                "pub async fn {function}(\n",
                "    _context: &ManualOpContext<'_, '_>,\n",
                "    _record: {entity}Response,\n",
                "    _body: Option<serde_json::Value>,\n",
                ") -> Result<{entity}Response, AppError> {{\n",
                "    Err(AppError {{\n",
                "        status: axum::http::StatusCode::NOT_IMPLEMENTED,\n",
                "        code: \"NOT_IMPLEMENTED\",\n",
                "        message: \"`{service}.{op}` is implemented by hand and has no body yet \\\n",
                "                  (src/domain/{domain}/{module}/manual_ops.rs)\"\n",
                "            .to_string(),\n",
                "        details: None,\n",
                "        correlation_id: None,\n",
                "    }})\n",
                "}}\n",
            ),
            service = op.service,
            op = op.op_name,
            function = op.function,
            entity = entity_name,
            domain = domain,
            module = module,
            decisions = decision_doc(domain, &op.decisions),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ops() -> Vec<ManualOp> {
        vec![ManualOp {
            service: "PayRunService".to_string(),
            op_name: "calculate".to_string(),
            function: "calculate".to_string(),
            decisions: vec!["paye".to_string()],
        }]
    }

    #[test]
    fn the_stub_lists_the_invoked_decision_services() {
        let stub = stub("payroll", "pay_run", "PayRun", &ops());
        assert!(
            stub.contains(
                "/// - `crate::domain::payroll::decisions::services::paye`\npub async fn calculate("
            ),
            "{stub}"
        );
    }

    #[test]
    fn the_stub_names_the_context_and_answers_501() {
        let stub = stub("payroll", "pay_run", "PayRun", &ops());
        assert!(stub.contains("use crate::api::payroll::pay_run_handler::ManualOpContext;"));
        assert!(stub.contains("pub async fn calculate(\n    _context: &ManualOpContext<'_, '_>,"));
        assert!(stub.contains(") -> Result<PayRunResponse, AppError> {"));
        assert!(stub.contains("StatusCode::NOT_IMPLEMENTED"));
    }

    #[test]
    fn an_existing_body_is_never_overwritten_and_a_committed_one_is_copied() {
        let root = tempfile::tempdir().expect("tempdir");
        let first = body_file(root.path(), None, "payroll", "pay_run", "PayRun", &ops())
            .expect("stub")
            .expect("written when absent");
        std::fs::create_dir_all(first.path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&first.path, "// mine").expect("write");
        assert!(
            body_file(root.path(), None, "payroll", "pay_run", "PayRun", &ops())
                .expect("ok")
                .is_none(),
            "a hand-edited body survives regeneration"
        );

        let committed = tempfile::tempdir().expect("tempdir");
        let missing = body_file(
            root.path(),
            Some(committed.path()),
            "payroll",
            "pay_run",
            "PayRun",
            &ops(),
        );
        let Err(error) = missing else {
            panic!("a missing committed file is named");
        };
        let message = error.to_string();
        assert!(
            message.contains("payroll/pay_run.rs") && message.contains("pub async fn calculate")
        );

        std::fs::create_dir_all(committed.path().join("payroll")).expect("mkdir");
        std::fs::write(committed.path().join("payroll/pay_run.rs"), "// committed").expect("write");
        let copied = body_file(
            root.path(),
            Some(committed.path()),
            "payroll",
            "pay_run",
            "PayRun",
            &ops(),
        )
        .expect("ok")
        .expect("copied");
        assert_eq!(copied.content, "// committed");
    }

    #[test]
    fn no_manual_operation_writes_no_file() {
        let root = tempfile::tempdir().expect("tempdir");
        assert!(
            body_file(root.path(), None, "payroll", "pay_run", "PayRun", &[])
                .expect("ok")
                .is_none()
        );
    }
}
