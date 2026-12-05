//! The hand-owned (`implementation = "manual"`) surface of the functions
//! plane (issues #450, codegraph#671): the async trait signature, the
//! [`FunctionContext`] data handle, the write-once `provide.rs`
//! registration and the write-once `manual.rs` stub.

use std::collections::BTreeSet;

use super::{FunctionSurface, emit_external_hook, paren_tail, request_struct, response_struct};
use crate::ProjectConfig;
use crate::code_writer::{CodeWriter, wln};

/// `async fn f(&self, ctx: &FunctionContext, args…) -> Result<T, String>`
/// — the one manual-function signature the trait, the stub and the call
/// sites share.
pub(super) fn manual_signature(function: &FunctionSurface) -> String {
    let args = function
        .args
        .iter()
        .map(|(name, ty)| format!(", {name}: {ty}"))
        .collect::<String>();
    let out = function
        .output
        .as_ref()
        .map_or_else(|| "()".to_string(), |(_, ty)| ty.clone());
    format!(
        "async fn {fn}(&self, ctx: &FunctionContext{args}) -> Result<{out}, String>",
        fn = function.fn_name,
    )
}

/// The data handle manual functions read through (codegraph#671). Workers
/// on cornucopia get the per-request client source (deadpool natively, a
/// Hyperdrive client on wasm32); every other layout gets the SeaORM handle.
pub(super) fn emit_function_context(code: &mut CodeWriter, project: &ProjectConfig) {
    wln!(code);
    wln!(
        code,
        "/// Data access for hand-owned functions (codegraph#671): built per call"
    );
    wln!(code, "/// from the app state by the generated call sites.");
    wln!(code, "#[derive(Clone)]");
    wln!(code, "pub struct FunctionContext {{");
    if project.is_workers_topology() && project.is_cornucopia() {
        wln!(
            code,
            "    pub client_source: std::sync::Arc<dyn crate::db_client::ClientSource>,"
        );
        wln!(code, "}}");
        wln!(code);
        wln!(code, "impl FunctionContext {{");
        wln!(
            code,
            "    pub fn from_state(state: &crate::app_state::AppState) -> Self {{"
        );
        wln!(
            code,
            "        Self {{ client_source: state.client_source.clone() }}"
        );
    } else {
        wln!(code, "    pub db: sea_orm::DatabaseConnection,");
        wln!(code, "}}");
        wln!(code);
        wln!(code, "impl FunctionContext {{");
        wln!(
            code,
            "    pub fn from_state(state: &crate::app_state::AppState) -> Self {{"
        );
        wln!(code, "        Self {{ db: state.db.clone() }}");
    }
    wln!(code, "    }}");
    wln!(code, "}}");
}

/// The write-once `provide.rs` (codegraph#671): the one place the domain's
/// manual provider is chosen, so regeneration never resets it.
pub(super) fn emit_manual_provide(domain: &str) -> String {
    let mut code = CodeWriter::new();
    wln!(
        code,
        "//! Manual-function provider registration for the {domain} domain."
    );
    wln!(code, "//!");
    wln!(
        code,
        "//! WRITE-ONCE: emitted only when absent. The generated handlers and"
    );
    wln!(
        code,
        "//! decision ops call [`manual_impls`]; return your own provider here"
    );
    wln!(code, "//! to replace `DefaultManualImpls`.");
    wln!(code);
    wln!(
        code,
        "pub fn manual_impls() -> std::sync::Arc<dyn super::ManualImpls> {{"
    );
    wln!(
        code,
        "    std::sync::Arc::new(super::manual::DefaultManualImpls)"
    );
    wln!(code, "}}");
    code.into_string()
}

/// Emit the write-once `manual.rs` stub (issue #450): one
/// `DefaultManualImpls` with a `todo!` body per manual-bound function.
/// Hand implementations live HERE — the module is the record.
pub(super) fn emit_manual_stub(
    domain: &str,
    manual: &[FunctionSurface],
    external: &[FunctionSurface],
    imports: &BTreeSet<String>,
) -> String {
    let mut code = CodeWriter::new();
    let manual_only = external.is_empty();
    wln!(
        code,
        "//! Hand-owned implementations for the {domain} domain (issue #450).",
        domain = domain,
    );
    wln!(code, "//!");
    wln!(
        code,
        "//! WRITE-ONCE: this file is emitted only when absent — regeneration"
    );
    wln!(
        code,
        "//! never overwrites hand edits. The traits it implements are"
    );
    wln!(
        code,
        "//! re-emitted into `mod.rs` on every run, so a model change that"
    );
    wln!(
        code,
        "//! alters a signature fails to compile here instead of drifting."
    );
    wln!(code, "#![allow(dead_code)]");
    wln!(code);
    if !manual_only {
        wln!(code, "use async_trait::async_trait;");
    }
    if !manual.is_empty() {
        wln!(code, "use super::{{FunctionContext, ManualImpls}};");
    }
    if !external.is_empty() {
        wln!(code, "use super::ExternalFnImpls;");
        wln!(
            code,
            "use super::{{{}Request, {}Response}};",
            request_struct(&external[0].node.name),
            response_struct(&external[0].node.name)
        );
        for function in external.iter().skip(1) {
            wln!(
                code,
                "use super::{{{}Request, {}Response}};",
                request_struct(&function.node.name),
                response_struct(&function.node.name)
            );
        }
    }
    for path in imports {
        wln!(code, "use {path};");
    }
    if !manual.is_empty() {
        wln!(code);
        wln!(
            code,
            "/// Default hand-owned provider: replace the `todo!` bodies in place."
        );
        wln!(code, "pub struct DefaultManualImpls;");
        wln!(code);
        wln!(code, "#[async_trait::async_trait]");
        wln!(code, "impl ManualImpls for DefaultManualImpls {{");
        for function in manual {
            wln!(code);
            if let Some(definition) = &function.node.definition {
                code.push_doc_lines("    /// ", definition);
            }
            wln!(code, "    {} {{", manual_signature(function));
            // Silence unused-parameter warnings in the stub body; the args
            // stay named so the hand impl keeps the model's vocabulary.
            let mut owned: Vec<String> = vec!["ctx".to_string()];
            owned.extend(function.args.iter().map(|(name, _)| name.clone()));
            wln!(code, "        let _ = (self{});", paren_tail(&owned));
            wln!(
                code,
                "        todo!(\"hand-owned implementation of '{fn}' (modeled function '{name}')\")",
                fn = function.fn_name,
                name = function.node.name,
            );
            wln!(code, "    }}");
        }
        wln!(code, "}}");
    }
    if !external.is_empty() {
        emit_external_hook(&mut code, external);
    }

    code.into_string()
}
