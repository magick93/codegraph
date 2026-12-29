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

/// The data handle manual functions read through (codegraph#671), with the
/// calling request's identity (codegraph#976). Workers on cornucopia get the
/// per-request client source (deadpool natively, a Hyperdrive client on
/// wasm32); every other layout gets the SeaORM handle. The raw handle is
/// UNSCOPED; `scope`/`scoped` apply the query plane's RLS session bundle
/// (`session` — the rendered `ddd/_session_context.tera`).
pub(super) fn emit_function_context(code: &mut CodeWriter, project: &ProjectConfig, session: &str) {
    let cornucopia = project.is_workers_topology() && project.is_cornucopia();
    wln!(code);
    wln!(
        code,
        "/// The identity of the request a manual function runs for (codegraph#976):"
    );
    wln!(
        code,
        "/// the API key or JWT session the generated route authenticated."
    );
    wln!(code, "#[derive(Clone, Debug)]");
    wln!(code, "pub struct RequestIdentity {{");
    wln!(code, "    pub api_key_id: uuid::Uuid,");
    wln!(code, "    pub organization_id: uuid::Uuid,");
    wln!(code, "    pub user_id: uuid::Uuid,");
    wln!(code, "    pub role: String,");
    wln!(code, "}}");
    wln!(code);
    wln!(
        code,
        "/// Data access for hand-owned functions (codegraph#671): built per call"
    );
    wln!(
        code,
        "/// by the generated call sites from the app state and the request."
    );
    wln!(code, "///");
    wln!(
        code,
        "/// The raw handle is UNSCOPED: a query through it runs as the pool's login"
    );
    wln!(
        code,
        "/// role, outside row-level security, and sees every organization's rows."
    );
    wln!(
        code,
        "/// Read through a transaction scoped with [`FunctionContext::scope`]{}",
        if cornucopia { "" } else { " (or" }
    );
    if cornucopia {
        wln!(
            code,
            "/// instead — the same session the generated query plane installs (codegraph#976)."
        );
    } else {
        wln!(
            code,
            "/// [`FunctionContext::scoped`]) instead — the same session the generated query"
        );
        wln!(code, "/// plane installs (codegraph#976).");
    }
    wln!(code, "#[derive(Clone)]");
    wln!(code, "pub struct FunctionContext {{");
    if cornucopia {
        wln!(code, "    /// UNSCOPED client source (see the type docs).");
        wln!(
            code,
            "    pub client_source: std::sync::Arc<dyn crate::db_client::ClientSource>,"
        );
    } else {
        wln!(code, "    /// UNSCOPED connection (see the type docs).");
        wln!(code, "    pub db: sea_orm::DatabaseConnection,");
    }
    wln!(
        code,
        "    /// The calling request; `None` for a context built with `from_state`."
    );
    wln!(code, "    pub identity: Option<RequestIdentity>,");
    wln!(
        code,
        "    /// What [`FunctionContext::refuse`] recorded, for the HTTP endpoint."
    );
    wln!(
        code,
        "    refusal: std::sync::Arc<std::sync::Mutex<Option<crate::error::AppError>>>,"
    );
    wln!(code, "}}");
    wln!(code);
    wln!(code, "impl FunctionContext {{");
    let handle = if cornucopia {
        "client_source: state.client_source.clone()"
    } else {
        "db: state.db.clone()"
    };
    wln!(
        code,
        "    /// A context with no request identity: `scope` refuses on it."
    );
    wln!(
        code,
        "    pub fn from_state(state: &crate::app_state::AppState) -> Self {{"
    );
    wln!(
        code,
        "        Self {{ {handle}, identity: None, refusal: Default::default() }}"
    );
    wln!(code, "    }}");
    wln!(code);
    wln!(
        code,
        "    /// A context for the authenticated request `info` (an API key or a JWT session)."
    );
    wln!(code, "    pub fn from_request(");
    wln!(code, "        state: &crate::app_state::AppState,");
    wln!(code, "        info: &crate::middleware::ApiKeyInfo,");
    wln!(code, "    ) -> Self {{");
    wln!(code, "        Self {{");
    wln!(code, "            {handle},");
    wln!(code, "            identity: Some(RequestIdentity {{");
    wln!(code, "                api_key_id: info.api_key_id,");
    wln!(
        code,
        "                organization_id: info.organization_id,"
    );
    wln!(code, "                user_id: info.user_id,");
    wln!(code, "                role: info.role.clone(),");
    wln!(code, "            }}),");
    wln!(code, "            refusal: Default::default(),");
    wln!(code, "        }}");
    wln!(code, "    }}");
    for line in REFUSAL_METHODS.lines() {
        wln!(code, "{line}");
    }
    wln!(code);
    wln!(
        code,
        "    /// Install the request's RLS session on a transaction you opened: the"
    );
    wln!(
        code,
        "    /// organization, user, role and API-key GUCs plus `app_user`, exactly as"
    );
    wln!(
        code,
        "    /// the generated query plane does. Every query on that transaction is then"
    );
    wln!(code, "    /// tenant-scoped by the database.");
    let tx_bound = if cornucopia {
        "impl crate::db_client::TypedClient"
    } else {
        "impl sea_orm::ConnectionTrait"
    };
    wln!(
        code,
        "    pub async fn scope(&self, tx: &{tx_bound}) -> Result<(), String> {{"
    );
    wln!(
        code,
        "        let identity = self.identity.as_ref().ok_or_else(|| {{"
    );
    wln!(
        code,
        "            \"this FunctionContext carries no request identity (built with \\"
    );
    wln!(
        code,
        "             `from_state`), so it cannot be scoped to an organization\".to_string()"
    );
    wln!(code, "        }})?;");
    wln!(code, "        session::set_rls_session_vars(");
    wln!(code, "            tx,");
    wln!(code, "            identity.api_key_id,");
    wln!(code, "            identity.organization_id,");
    wln!(code, "            identity.user_id,");
    wln!(code, "            &identity.role,");
    wln!(code, "        )");
    wln!(code, "        .await");
    wln!(code, "    }}");
    wln!(code);
    if cornucopia {
        wln!(
            code,
            "    /// A fresh client: open a transaction on it, then [`Self::scope`] it."
        );
        wln!(
            code,
            "    pub async fn client(&self) -> Result<crate::db_client::DbClient, String> {{"
        );
        wln!(
            code,
            "        self.client_source.client().await.map_err(|e| e.to_string())"
        );
        wln!(code, "    }}");
    } else {
        wln!(
            code,
            "    /// A transaction already scoped with [`Self::scope`]; commit it (or let it"
        );
        wln!(
            code,
            "    /// roll back on drop) when the function is done."
        );
        wln!(
            code,
            "    pub async fn scoped(&self) -> Result<sea_orm::DatabaseTransaction, String> {{"
        );
        wln!(code, "        use sea_orm::TransactionTrait;");
        wln!(
            code,
            "        let tx = self.db.begin().await.map_err(|e| e.to_string())?;"
        );
        wln!(code, "        self.scope(&tx).await?;");
        wln!(code, "        Ok(tx)");
        wln!(code, "    }}");
    }
    wln!(code, "}}");
    wln!(code);
    wln!(
        code,
        "/// The query plane's RLS session bundle (`ddd/_session_context.tera`)."
    );
    wln!(code, "mod session {{");
    // The bundle names `Uuid` in its signatures on every render today;
    // imported only when it does.
    if crate::rust_usage::uses_ident(session, "Uuid") {
        wln!(code, "    use uuid::Uuid;");
    }
    if !cornucopia {
        wln!(code, "    use sea_orm::ConnectionTrait;");
    }
    for line in session.trim_matches('\n').lines() {
        if line.is_empty() {
            wln!(code);
        } else {
            wln!(code, "    {line}");
        }
    }
    wln!(code, "}}");
}

/// `refuse` and `refusal` (issue #1131). `ManualImpls` methods return
/// `Result<T, String>` and `manual.rs` is consumer-owned, so a refusal
/// travels beside the string: the context keeps it, and the endpoint answers
/// it only when the call really failed with that message.
const REFUSAL_METHODS: &str = r#"
    /// Refuse the request with a 4xx answer:
    /// `return Err(ctx.refuse(StatusCode::NOT_FOUND, "RATE_NOT_FOUND", "no such rate"));`
    ///
    /// Return the string unchanged: the HTTP endpoint then answers `status`
    /// with `code` and `message` in the app's error body. Any other error, and
    /// a status outside 4xx, answers 500; its text is logged, not sent.
    pub fn refuse(
        &self,
        status: axum::http::StatusCode,
        code: &'static str,
        message: impl Into<String>,
    ) -> String {
        let message = message.into();
        let refusal = crate::error::AppError {
            status,
            code,
            message: message.clone(),
            details: None,
            correlation_id: None,
        };
        *self.refusal.lock().unwrap_or_else(|e| e.into_inner()) = Some(refusal);
        message
    }

    /// The recorded refusal, when a call failed with exactly its message.
    pub fn refusal(&self, error: &str) -> Option<crate::error::AppError> {
        let recorded = self.refusal.lock().unwrap_or_else(|e| e.into_inner()).take();
        recorded.filter(|refusal| refusal.message == error && refusal.status.is_client_error())
    }"#;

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
