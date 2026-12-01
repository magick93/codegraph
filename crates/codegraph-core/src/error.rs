/// The unified error type for ingest and generation pipelines.
///
/// Lives in `codegraph-core` so both the `codegraph` binary crate and the
/// `codegraph-generate` crate can share one `Result` alias; each crate
/// re-exports it as `crate::error`.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Graph error: {0}")]
    Graph(#[from] GraphError),
    #[error("Schema not found: {0}")]
    SchemaNotFound(String),
    #[error("Ref resolution failed: {0}")]
    RefResolution(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Config error: {0}")]
    Config(String),
    #[error("mox schema import '{import_path}' imported by '{mox_path}' {reason}")]
    MoxSchemaImport {
        /// The .mox file declaring the import (as compiled).
        mox_path: String,
        /// The import path exactly as written in the declaration.
        import_path: String,
        /// Failure cause ("could not be read: …" / "is not valid JSON: …").
        reason: String,
    },
    #[error("mox sigil import '{import_path}' imported by '{mox_path}' {reason}")]
    MoxSigilImport {
        /// The .mox file declaring the import (as compiled).
        mox_path: String,
        /// The import path exactly as written in the declaration.
        import_path: String,
        /// Failure cause ("could not be read (<resolved>): …").
        reason: String,
    },
    #[error("mox model error: {reason}")]
    MoxModel {
        /// Failure cause, including the rendered pherolang diagnostics
        /// (grouped per file) when a compile lowered no model at all.
        reason: String,
    },
    #[error("rosetta model error in '{file}': {reason}")]
    RosettaModel {
        /// The .rosetta file the error came from.
        file: String,
        /// Failure cause, including sigil diagnostic codes/spans when the
        /// error comes from parsing or resolution.
        reason: String,
    },
    #[error("ddd model error in '{file}': {reason}")]
    DddModel {
        /// The .ddd file the error came from.
        file: String,
        /// Failure cause, including the rendered pherolang diagnostics when the
        /// error comes from compilation (grouped per file).
        reason: String,
    },
    #[error("evt model error in '{file}': {reason}")]
    EvtModel {
        /// The .evt file the error came from.
        file: String,
        /// Failure cause, including the rendered pherolang diagnostics when the
        /// error comes from compilation (grouped per file).
        reason: String,
    },
    #[error("deploy model error in '{file}': {reason}")]
    DeployModel {
        /// The .deploy file the error came from.
        file: String,
        /// Failure cause, including the rendered pherolang diagnostics when the
        /// error comes from compilation (grouped per file).
        reason: String,
    },
    #[error("case model error in '{file}': {reason}")]
    CmmnModel {
        /// The owning `.ddd` design file the error came from (cases reach
        /// codegraph only inside their owning design, epic #872 B1).
        file: String,
        /// Failure cause, including the rendered pherolang diagnostics when the
        /// error comes from compilation (grouped per file) or from the
        /// reference lowering (the engine's named generate-time rejection).
        reason: String,
    },
    #[error("ifml model error in '{file}': {reason}")]
    IfmlModel {
        /// The .ifml file the error came from.
        file: String,
        /// Failure cause, including the checker diagnostic codes (E0104–E0108)
        /// and spans when the error comes from the interaction-reference or
        /// authorization pass.
        reason: String,
    },
    #[error("actor policy error in '{file}': {reason}")]
    ActorModel {
        /// The `.actor` / `.json` policy file (an explicit `--actor-files`
        /// input) the error came from.
        file: String,
        /// Failure cause, including the rendered pherolang diagnostics when
        /// the error comes from compilation.
        reason: String,
    },
    /// A divergent actor-policy redeclaration across sources (issue #238).
    /// Boxed: the payload would otherwise bloat every `Result<_, Error>`.
    #[error("{0}")]
    PolicyConflict(Box<PolicyConflict>),
    #[error("Template error: {0}")]
    Template(String),
    #[error("Validation error: {0}")]
    Validation(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// The payload of [`Error::PolicyConflict`]: one name declared differently
/// by two actor-policy sources.
#[derive(Debug, thiserror::Error)]
#[error(
    "actor policy conflict: {what} `{name}` is declared in '{first}' as {first_decl} \
     and in '{second}' as {second_decl}; declare it once (delete one declaration \
     or make both identical)"
)]
pub struct PolicyConflict {
    /// What is declared twice: `actor`, `capability`, or `grant`.
    pub what: &'static str,
    /// The declaration's name (`Actor` / `Capability` / `Actor -> Capability`).
    pub name: String,
    /// The source that declared it first (a policy file or `.mox` model).
    pub first: String,
    /// The first declaration, rendered.
    pub first_decl: String,
    /// The source that declared it again, differently.
    pub second: String,
    /// The conflicting declaration, rendered.
    pub second_decl: String,
}

#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error("Schema not found: {0}")]
    NotFound(String),
    #[error("Connection failed: {0}")]
    Connection(String),
    #[error("Query failed: {0}")]
    Query(String),
    #[error("Ingest failed: {0}")]
    Ingest(String),
    #[error("Internal error: {0}")]
    Internal(#[from] Box<dyn std::error::Error + Send + Sync>),
    #[error("Not implemented")]
    NotImplemented,
}
