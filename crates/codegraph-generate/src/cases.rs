//! Embedded CMMN case runtime (issue #873, epic #872 C1).
//!
//! The compiled `.cmmn` artifacts (pherolang#436, CM6) reach the graph as
//! [`codegraph_core::types::CaseModelGraph`]s whose cases carry the
//! engine-ready `CaseDefinition` JSON — the ONE reference lowering
//! (`phero_backend_cmmn::generate`) the compiler's own goldens also pin.
//! This generator makes that plane a running part of the generated app:
//!
//! - **Definitions** are embedded `include_str!` constants (the machine
//!   kernel precedent): `src/cases/definitions/{case_snake}.json`, byte for
//!   byte the lowered definition, with the FNV-1a content hash as the
//!   definition version every instance records.
//! - **Startup validation** (`CaseRuntime::new`): every embedded definition
//!   is deserialized with `cmmn-json` and validated by `CaseEngine::new`;
//!   an error NAMES the case and aborts boot (fail fast — never a silently
//!   disabled case plane).
//! - **The store** (`migrations/024000_case_runtime.sql`, the static band
//!   after media): `platform.case_definition` (name + version + JSON),
//!   `platform.case_instance` (the engine snapshot body + CAS `sequence` +
//!   definition version), and the projections — `case_plan_item`,
//!   `case_file_item` (aggregate references by id), `case_sentry_history` —
//!   with tenant RLS on the instance and `EXISTS`-scoped child policies.
//! - **The repository** (`src/cases/repository.rs`): `PgCaseRepository`
//!   implements `cmmn_engine::CaseRepository` (the engine's synchronous
//!   port) over the generated app's Postgres, in the #169 scoped session
//!   (the five `app.*` GUCs + `SET LOCAL ROLE app_user`), refreshing the
//!   projections inside the save transaction.
//!
//! Presence-gated: a graph with no case models emits ZERO files (the
//! `media_storage`/`machine_kernel` pattern — registers unconditionally,
//! gates inside). Workers topology is a named warning + no emission until
//! the deployment projection (epic #872 C6) routes the engine per target.

use std::collections::BTreeMap;
use std::path::PathBuf;

use async_trait::async_trait;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::CaseModelGraph;

use crate::error::Error;
use crate::project_config::ProjectConfig;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};

/// The static migration band (after `023000_media_storage.sql`).
pub const CASE_RUNTIME_MIGRATION_BAND: u32 = 24_000;

/// The migration file name.
pub const CASE_RUNTIME_MIGRATION_FILE: &str = "024000_case_runtime.sql";

/// Whether the graph carries any compiled case artifact.
pub async fn graph_has_cases(db: &dyn GraphQuerier) -> Result<bool, GraphError> {
    Ok(!db.get_case_models().await?.is_empty())
}

/// One embedded case: the owning domain (hosting component), the case name,
/// its definition JSON, and the content-hash version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseEntry {
    /// The domain key of the module the case's design resolves into (the
    /// hosting component); empty when the case resolves to no design.
    pub domain: String,
    /// The case name.
    pub name: String,
    /// The lowered engine `CaseDefinition` JSON.
    pub definition_json: String,
    /// FNV-1a 64-bit hex over `definition_json`.
    pub version: String,
}

/// The host resolution of one case: the `.deploy` design binding whose
/// resolved path hosts the case's design module, mapped to the component's
/// name and kind. `None` when no `.deploy` artifact binds the case's design
/// (the monolith app is the default host).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseHost {
    /// The hosting component name (as declared in `.deploy`).
    pub component: String,
    /// The hosting component kind keyword (`api` / `worker` / ...).
    pub kind: String,
}

/// Resolve the hosting component for a case's imported design sources
/// against the graph's `.deploy` applications.
///
/// A component "hosts" a case when one of its `design "<path>[#<Module>]"`
/// bindings resolves to the same file as one of the case's `.ddd` imports
/// (both normalized against their declaring file's directory — never the
/// as-written spelling, which is relative to a different file).
pub async fn resolve_case_hosts(
    db: &dyn GraphQuerier,
    models: &[CaseModelGraph],
) -> Result<BTreeMap<String, CaseHost>, GraphError> {
    let deploys = db.get_deploy_models().await?;
    let mut hosts: BTreeMap<String, CaseHost> = BTreeMap::new();
    for model in models {
        let case_dir = std::path::Path::new(&model.source_path);
        let case_dir = case_dir
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let imported: Vec<PathBuf> = model
            .design_imports
            .iter()
            .map(|import| normalize_path(&case_dir.join(&import.source)))
            .collect();
        if imported.is_empty() {
            continue;
        }
        'deploy: for deploy in &deploys {
            let deploy_dir = std::path::Path::new(&deploy.source_path);
            let deploy_dir = deploy_dir
                .parent()
                .unwrap_or_else(|| std::path::Path::new("."));
            for application in &deploy.applications {
                for component in &application.components {
                    for binding in &component.designs {
                        let resolved = normalize_path(&deploy_dir.join(&binding.source));
                        if imported.contains(&resolved) {
                            for case in &model.cases {
                                hosts.entry(case.name.clone()).or_insert(CaseHost {
                                    component: component.name.clone(),
                                    kind: component.kind.clone(),
                                });
                            }
                            continue 'deploy;
                        }
                    }
                }
            }
        }
    }
    Ok(hosts)
}

/// Canonicalized where the file exists, lexically normalized otherwise — the
/// `doctor_graph` path rule, shared by hosting resolution.
fn normalize_path(path: &std::path::Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Collect every embedded case, domain-major then declaration order.
pub async fn collect_case_entries(db: &dyn GraphQuerier) -> Result<Vec<CaseEntry>, GraphError> {
    let models = db.get_case_models().await?;
    let hosts = resolve_case_hosts(db, &models).await?;
    let mut entries = Vec::new();
    for model in &models {
        for case in &model.cases {
            let domain = hosts
                .get(&case.name)
                .map(|host| host.component.clone())
                .unwrap_or_else(|| "app".to_string());
            entries.push(CaseEntry {
                domain,
                name: case.name.clone(),
                definition_json: case.definition_json.clone(),
                version: case.definition_hash.clone(),
            });
        }
    }
    Ok(entries)
}

/// The snake_case file stem of a case name.
pub fn case_file_stem(name: &str) -> String {
    codegraph_naming::to_snake_case(name)
}

/// The generated `src/cases/mod.rs` source for the embedded definitions.
pub fn case_runtime_module(entries: &[CaseEntry]) -> String {
    // The emitted Rust string literal: every name quoted and escaped.
    let known = entries
        .iter()
        .map(|entry| format!("\\\"{}\\\"", entry.name))
        .collect::<Vec<_>>()
        .join(", ");
    let mut module = String::new();
    module.push_str(
        r#"//! Embedded CMMN case runtime (issue #873, epic #872 C1).
//! Generated by codegraph. DO NOT EDIT.
//!
//! Every compiled `.cmmn` case is embedded as the cmmn-rs engine's
//! `CaseDefinition` JSON — the ONE reference lowering (`phero-backend-cmmn`),
//! validated at startup (a deserialization or engine error aborts boot) and
//! executed in-process against the Postgres case store
//! (`platform.case_*`, migration `024000_case_runtime.sql`).

mod repository;

pub use repository::PgCaseRepository;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::Utc;
use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseAction, CaseEngine, CaseRepository, CaseService, CaseUpdate};

use crate::app_state::AppState;

/// Every embedded case name, for error messages.
pub const KNOWN_CASES: &str = "#,
    );
    module.push_str(&format!("\"{known}\";\n\n"));
    module.push_str(
        r#"/// One embedded case definition.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedDefinition {
    /// Case name, as declared in the `.cmmn` artifact.
    pub name: &'static str,
    /// FNV-1a 64-bit content hash of `definition_json` — the definition
    /// version every stored instance records.
    pub version: &'static str,
    /// The engine-ready `CaseDefinition` JSON.
    pub definition_json: &'static str,
}

/// Every embedded definition, in declaration order.
pub const DEFINITIONS: &[EmbeddedDefinition] = &[
"#,
    );
    for entry in entries {
        module.push_str(&format!(
            "    EmbeddedDefinition {{\n        name: \"{}\",\n        version: \"{}\",\n        definition_json: include_str!(\"definitions/{}.json\"),\n    }},\n",
            entry.name,
            entry.version,
            case_file_stem(&entry.name),
        ));
    }
    module.push_str(
        r#"];

/// A failure raised by the case runtime.
#[derive(Debug, thiserror::Error)]
pub enum CaseRuntimeError {
    /// An embedded definition is not valid `cmmn-json`.
    #[error("case '{case}' definition is not valid case JSON: {source}")]
    Definition {
        /// The case name.
        case: &'static str,
        /// The `cmmn-json` failure.
        #[source]
        source: cmmn_json::JsonError,
    },
    /// The engine rejected a (valid JSON) definition.
    #[error("case '{case}' engine rejected its definition: {source}")]
    Engine {
        /// The case name.
        case: &'static str,
        /// The engine's refusal.
        #[source]
        source: cmmn_engine::EngineError,
    },
    /// The case is not embedded.
    #[error("case '{case}' is not embedded — one of: {known}")]
    UnknownCase {
        /// The requested case.
        case: String,
        /// The embedded names.
        known: &'static str,
    },
    /// The case service failed (engine, store, or concurrency).
    #[error(transparent)]
    Service(#[from] cmmn_engine::ServiceError),
    /// A blocking task or the store failed before a service call.
    #[error("case store: {0}")]
    Store(String),
}

/// The embedded case runtime: one validated engine per case plus the
/// Postgres store every operation persists through.
pub struct CaseRuntime {
    engines: BTreeMap<&'static str, CaseEngine>,
    database_url: String,
}

impl CaseRuntime {
    /// Validate every embedded definition and build its engine.
    ///
    /// FAIL FAST: `server.rs` aborts boot on the error — a deserialization
    /// error or an engine rejection names the case, never a silently
    /// disabled case plane.
    pub fn new(database_url: impl Into<String>) -> Result<Self, CaseRuntimeError> {
        let mut engines = BTreeMap::new();
        for definition in DEFINITIONS {
            let model = cmmn_json::deserialize_case_definition(definition.definition_json)
                .map_err(|source| CaseRuntimeError::Definition {
                    case: definition.name,
                    source,
                })?;
            let engine = CaseEngine::new(model).map_err(|source| CaseRuntimeError::Engine {
                case: definition.name,
                source,
            })?;
            engines.insert(definition.name, engine);
        }
        Ok(Self {
            engines,
            database_url: database_url.into(),
        })
    }

    /// The embedded definitions.
    pub fn definitions(&self) -> &'static [EmbeddedDefinition] {
        DEFINITIONS
    }

    /// The content-hash version of an embedded case.
    pub fn definition_version(&self, case: &str) -> Option<&'static str> {
        DEFINITIONS
            .iter()
            .find(|definition| definition.name == case)
            .map(|definition| definition.version)
    }

    fn engine(&self, case: &str) -> Result<&CaseEngine, CaseRuntimeError> {
        self.engines.get(case).ok_or_else(|| CaseRuntimeError::UnknownCase {
            case: case.to_string(),
            known: KNOWN_CASES,
        })
    }

    /// A store scoped to `organization_id` (the tenancy column plus the
    /// #169 session bundle on every statement).
    pub fn repository(&self, organization_id: uuid::Uuid) -> PgCaseRepository {
        PgCaseRepository::new(&self.database_url, organization_id)
    }

    /// Builds the case service for `case` over ANY repository.
    ///
    /// Production dispatches through the app's Postgres store; tests inject
    /// an in-memory repository over the SAME validated engine and definitions
    /// (the generated-project "cases load and start" contract).
    pub fn service_with(
        &self,
        case: &str,
        repository: Arc<dyn CaseRepository>,
    ) -> Result<CaseService, CaseRuntimeError> {
        let engine = self.engine(case)?.clone();
        Ok(CaseService::new(engine, repository))
    }

    /// The service for `case`, driving the engine over an org-scoped store.
    fn service(
        &self,
        case: &str,
        organization_id: uuid::Uuid,
    ) -> Result<(CaseService, &'static str), CaseRuntimeError> {
        let engine = self.engine(case)?.clone();
        let version = self.definition_version(case).unwrap_or("");
        let repository: Arc<dyn CaseRepository> = Arc::new(self.repository(organization_id));
        Ok((CaseService::new(engine, repository), version))
    }

    /// Start `case` as `case_id` for the organization, persisting the
    /// instance and its projections. The definition row is upserted first so
    /// the instance's version is referenceable.
    pub async fn start_case(
        &self,
        organization_id: uuid::Uuid,
        case: &str,
        case_id: CaseId,
    ) -> Result<CaseUpdate, CaseRuntimeError> {
        let (service, version) = self.service(case, organization_id)?;
        let repository = self.repository(organization_id);
        let definition_json = DEFINITIONS
            .iter()
            .find(|definition| definition.name == case)
            .map(|definition| definition.definition_json)
            .unwrap_or("{}");
        // The blocking closure must own the case name ('static).
        let case = case.to_string();
        let outcome = tokio::task::spawn_blocking(move || {
            repository.upsert_definition(&case, version, definition_json)?;
            service.start_case(case_id, Utc::now())
        })
        .await
        .map_err(|error| CaseRuntimeError::Store(format!("case worker join: {error}")))?
        .map_err(|error| match error {
            cmmn_engine::ServiceError::Repository(repo) => {
                CaseRuntimeError::Store(repo.to_string())
            }
            other => CaseRuntimeError::Service(other),
        })?;
        Ok(outcome)
    }

    /// Apply `action` to the stored case, compare-and-swap on the sequence
    /// that was loaded.
    pub async fn apply_case(
        &self,
        organization_id: uuid::Uuid,
        case: &str,
        case_id: CaseId,
        action: CaseAction,
    ) -> Result<CaseUpdate, CaseRuntimeError> {
        let (service, _version) = self.service(case, organization_id)?;
        let outcome = tokio::task::spawn_blocking(move || {
            service.apply_case(&case_id, action, Utc::now())
        })
        .await
        .map_err(|error| CaseRuntimeError::Store(format!("case worker join: {error}")))?
        .map_err(|error| match error {
            cmmn_engine::ServiceError::Repository(repo) => {
                CaseRuntimeError::Store(repo.to_string())
            }
            other => CaseRuntimeError::Service(other),
        })?;
        Ok(outcome)
    }

    /// Load a stored case snapshot.
    pub async fn load_case(
        &self,
        organization_id: uuid::Uuid,
        case_id: CaseId,
    ) -> Result<Option<CaseInstance>, CaseRuntimeError> {
        let repository = self.repository(organization_id);
        tokio::task::spawn_blocking(move || repository.load(&case_id))
            .await
            .map_err(|error| CaseRuntimeError::Store(format!("case worker join: {error}")))?
            .map_err(|error| CaseRuntimeError::Store(error.to_string()))
    }

    /// The stored case ids for the organization.
    pub async fn list_cases(
        &self,
        organization_id: uuid::Uuid,
    ) -> Result<Vec<CaseId>, CaseRuntimeError> {
        let repository = self.repository(organization_id);
        tokio::task::spawn_blocking(move || repository.list())
            .await
            .map_err(|error| CaseRuntimeError::Store(format!("case worker join: {error}")))?
            .map_err(|error| CaseRuntimeError::Store(error.to_string()))
    }
}

/// The app-wide case runtime, when the plan carries the case plane.
pub fn app_state_runtime(state: &AppState) -> Option<&CaseRuntime> {
    state.case_runtime.as_deref()
}
"#,
    );
    module
}

/// The generated `src/cases/repository.rs` source: the Postgres store over
/// the synchronous `cmmn_engine::CaseRepository` port.
pub fn case_repository_module() -> String {
    r#"//! The Postgres case store (issue #873, epic #872 C1).
//! Generated by codegraph. DO NOT EDIT.
//!
//! Implements the engine's SYNCHRONOUS `CaseRepository` port over the
//! generated app's Postgres, inside the #169 scoped session (the five
//! `app.*` GUCs + `SET LOCAL ROLE app_user`), so RLS sees the request's
//! organization. Every operation is one transaction: the session bundle,
//! then the optimistic-concurrency compare-and-swap on the instance row,
//! then the projection refresh (plan items, case file, sentry history)
//! from the persisted snapshot.

use cmmn_core::ids::CaseId;
use cmmn_core::runtime::CaseInstance;
use cmmn_engine::{CaseRepository, RepoError};
use postgres::Transaction;
use uuid::Uuid;

/// The `platform`-schema case store, scoped to one organization.
pub struct PgCaseRepository {
    database_url: String,
    organization_id: Uuid,
}

fn backend(what: &str, error: impl std::fmt::Display) -> RepoError {
    RepoError::Backend {
        message: format!("{what}: {error}"),
    }
}

fn case_uuid(case_id: &CaseId) -> Result<Uuid, RepoError> {
    Uuid::parse_str(&case_id.0).map_err(|error| RepoError::Backend {
        message: format!("case id: {error}"),
    })
}

impl PgCaseRepository {
    /// Creates a store scoped to `organization_id`.
    pub fn new(database_url: impl Into<String>, organization_id: Uuid) -> Self {
        Self {
            database_url: database_url.into(),
            organization_id,
        }
    }

    /// Opens a connection (one per operation; the engine port is
    /// synchronous and runs on a blocking thread).
    fn connect(&self) -> Result<postgres::Client, RepoError> {
        postgres::Client::connect(&self.database_url, postgres::NoTls)
            .map_err(|error| backend("connect", error))
    }

    /// Installs the #169 session bundle on an OPEN transaction: the five
    /// GUCs plus the `app_user` role flip (RLS is only a fence while the
    /// role is installed).
    fn scoped_session(&self, tx: &mut Transaction<'_>) -> Result<(), RepoError> {
        let bundle = format!(
            "SET LOCAL ROLE app_user; \
             SELECT set_config('app.organization_id', '{org}', true), \
                    set_config('app.current_api_key_id', '', true), \
                    set_config('app.current_api_key', '', true), \
                    set_config('app.correlation_id', '', true), \
                    set_config('app.user_id', '', true), \
                    set_config('app.role', 'api_key', true);",
            org = self.organization_id,
        );
        tx.batch_execute(&bundle)
            .map_err(|error| backend("session bundle", error))
    }

    /// Upserts the embedded definition row (idempotent, version = content
    /// hash) — the row an instance's `definition_version` references.
    pub fn upsert_definition(
        &self,
        case: &str,
        version: &str,
        definition_json: &str,
    ) -> Result<(), RepoError> {
        let mut client = self.connect()?;
        let mut tx = client
            .transaction()
            .map_err(|error| backend("transaction", error))?;
        self.scoped_session(&mut tx)?;
        tx.execute(
            "INSERT INTO platform.case_definition (name, version, definition) \
             VALUES ($1, $2, $3::jsonb) \
             ON CONFLICT (name) DO UPDATE SET version = EXCLUDED.version, \
               definition = EXCLUDED.definition, updated_at = now()",
            &[&case, &version, &definition_json],
        )
        .map_err(|error| backend("upsert definition", error))?;
        tx.commit().map_err(|error| backend("commit", error))?;
        Ok(())
    }
}

impl CaseRepository for PgCaseRepository {
    fn load(&self, case_id: &CaseId) -> Result<Option<CaseInstance>, RepoError> {
        let id = case_uuid(case_id)?;
        let mut client = self.connect()?;
        let mut tx = client
            .transaction()
            .map_err(|error| backend("transaction", error))?;
        self.scoped_session(&mut tx)?;
        let row = tx
            .query_opt(
                "SELECT body, sequence FROM platform.case_instance \
                 WHERE id = $1 AND tenant_id = $2",
                &[&id, &self.organization_id],
            )
            .map_err(|error| backend("load", error))?;
        tx.commit().map_err(|error| backend("commit", error))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let body: serde_json::Value = row.get(0);
        let stored: i64 = row.get(1);
        let case: CaseInstance =
            serde_json::from_value(body).map_err(|error| RepoError::Deserialize {
                case_id: case_id.to_string(),
                message: error.to_string(),
            })?;
        if stored as u64 != case.history().len() as u64 {
            return Err(RepoError::Corrupt {
                case_id: case_id.to_string(),
                message: format!(
                    "stored sequence {stored} disagrees with the body history length {}",
                    case.history().len()
                ),
            });
        }
        Ok(Some(case))
    }

    fn save(&self, case: &CaseInstance, expected_sequence: Option<u64>) -> Result<(), RepoError> {
        let id = case_uuid(&case.id)?;
        let body = serde_json::to_value(case).map_err(|error| RepoError::Serialize {
            case_id: case.id.to_string(),
            message: error.to_string(),
        })?;
        let sequence = case.history().len() as i64;
        let mut client = self.connect()?;
        let mut tx = client
            .transaction()
            .map_err(|error| backend("transaction", error))?;
        self.scoped_session(&mut tx)?;
        let definition_version = tx
            .query_opt(
                "SELECT version FROM platform.case_definition WHERE name = $1",
                &[&case.definition_id.0],
            )
            .map_err(|error| backend("definition version", error))?
            .map(|row| row.get::<_, String>(0))
            .unwrap_or_default();
        match expected_sequence {
            None => {
                let inserted = tx
                    .execute(
                        "INSERT INTO platform.case_instance \
                           (id, case_name, definition_version, tenant_id, case_state, sequence, body, created_at) \
                         VALUES ($1, $2, $3, $4, $5, $6, $7::jsonb, $8) \
                         ON CONFLICT (id) DO NOTHING",
                        &[
                            &id,
                            &case.definition_id.0,
                            &definition_version,
                            &self.organization_id,
                            &case_state_name(case),
                            &sequence,
                            &body,
                            &case.created_at,
                        ],
                    )
                    .map_err(|error| backend("insert instance", error))?;
                if inserted == 0 {
                    return Err(RepoError::AlreadyExists {
                        case_id: case.id.to_string(),
                    });
                }
            }
            Some(expected) => {
                let updated = tx
                    .execute(
                        "UPDATE platform.case_instance \
                            SET case_state = $3, sequence = $4, body = $5::jsonb, updated_at = now() \
                          WHERE id = $1 AND tenant_id = $2 AND sequence = $6",
                        &[
                            &id,
                            &self.organization_id,
                            &case_state_name(case),
                            &sequence,
                            &body,
                            &(expected as i64),
                        ],
                    )
                    .map_err(|error| backend("update instance", error))?;
                if updated == 0 {
                    let stored: Option<i64> = tx
                        .query_opt(
                            "SELECT sequence FROM platform.case_instance \
                             WHERE id = $1 AND tenant_id = $2",
                            &[&id, &self.organization_id],
                        )
                        .map_err(|error| backend("conflict probe", error))?
                        .map(|row| row.get(0));
                    return match stored {
                        None => Err(RepoError::NotFound {
                            case_id: case.id.to_string(),
                        }),
                        Some(actual) => Err(RepoError::Conflict {
                            case_id: case.id.to_string(),
                            expected: Some(expected),
                            actual: Some(actual as u64),
                        }),
                    };
                }
            }
        }
        refresh_projections(&mut tx, id, case)?;
        tx.commit().map_err(|error| backend("commit", error))?;
        Ok(())
    }

    fn delete(&self, case_id: &CaseId) -> Result<bool, RepoError> {
        let id = case_uuid(case_id)?;
        let mut client = self.connect()?;
        let mut tx = client
            .transaction()
            .map_err(|error| backend("transaction", error))?;
        self.scoped_session(&mut tx)?;
        let removed = tx
            .execute(
                "DELETE FROM platform.case_instance WHERE id = $1 AND tenant_id = $2",
                &[&id, &self.organization_id],
            )
            .map_err(|error| backend("delete", error))?;
        tx.commit().map_err(|error| backend("commit", error))?;
        Ok(removed > 0)
    }

    fn list(&self) -> Result<Vec<CaseId>, RepoError> {
        let mut client = self.connect()?;
        let mut tx = client
            .transaction()
            .map_err(|error| backend("transaction", error))?;
        self.scoped_session(&mut tx)?;
        let rows = tx
            .query(
                "SELECT id FROM platform.case_instance WHERE tenant_id = $1 ORDER BY id",
                &[&self.organization_id],
            )
            .map_err(|error| backend("list", error))?;
        tx.commit().map_err(|error| backend("commit", error))?;
        Ok(rows
            .iter()
            .map(|row| CaseId::new(row.get::<_, Uuid>(0).to_string()))
            .collect())
    }
}

fn case_state_name(case: &CaseInstance) -> String {
    format!("{:?}", case.state())
}

/// Replaces the instance's projections from the persisted snapshot.
fn refresh_projections(
    tx: &mut Transaction<'_>,
    instance_id: Uuid,
    case: &CaseInstance,
) -> Result<(), RepoError> {
    tx.execute(
        "DELETE FROM platform.case_plan_item WHERE instance_id = $1",
        &[&instance_id],
    )
    .map_err(|error| backend("clear plan items", error))?;
    for item in case.plan_items.values() {
        let parent = item.parent.as_ref().map(|parent| parent.0.clone());
        tx.execute(
            "INSERT INTO platform.case_plan_item \
               (instance_id, item_id, definition_id, parent_id, kind, state, performer) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
            &[
                &instance_id,
                &item.id.0,
                &item.definition_id.0,
                &parent,
                &format!("{:?}", item.kind_class()),
                &format!("{:?}", item.state()),
                &item.performer,
            ],
        )
        .map_err(|error| backend("plan item projection", error))?;
    }
    tx.execute(
        "DELETE FROM platform.case_file_item WHERE instance_id = $1",
        &[&instance_id],
    )
    .map_err(|error| backend("clear case file", error))?;
    for item in case.case_file.items.values() {
        let state = item.state().map(|state| format!("{state:?}"));
        tx.execute(
            "INSERT INTO platform.case_file_item \
               (instance_id, item_id, definition_id, value, state) \
             VALUES ($1, $2, $3, $4::jsonb, $5)",
            &[
                &instance_id,
                &item.id.0,
                &item.definition_id.0,
                &item.value,
                &state,
            ],
        )
        .map_err(|error| backend("case file projection", error))?;
    }
    tx.execute(
        "DELETE FROM platform.case_sentry_history WHERE instance_id = $1",
        &[&instance_id],
    )
    .map_err(|error| backend("clear sentry history", error))?;
    for record in case.history() {
        tx.execute(
            "INSERT INTO platform.case_sentry_history \
               (instance_id, sequence, event_type, occurred_at, detail) \
             VALUES ($1, $2, $3, $4, $5::jsonb)",
            &[
                &instance_id,
                &(record.sequence as i64),
                &event_type(&record.event),
                &record.timestamp,
                &serde_json::to_value(&record.event).map_err(|error| RepoError::Serialize {
                    case_id: case.id.to_string(),
                    message: error.to_string(),
                })?,
            ],
        )
        .map_err(|error| backend("sentry projection", error))?;
    }
    Ok(())
}

/// The event's wire tag (`caseStarted`, `sentrySatisfied`, ...): the
/// single top-level key of the externally-tagged serde enum.
fn event_type(event: &cmmn_core::event::CaseEvent) -> String {
    serde_json::to_value(event)
        .ok()
        .and_then(|value| {
            value
                .as_object()
                .and_then(|object| object.keys().next().cloned())
        })
        .unwrap_or_else(|| "unknown".to_string())
}
"#
    .to_string()
}

/// The generated store migration SQL.
pub fn case_runtime_migration() -> String {
    r#"-- Case runtime store (issue #873, epic #872 C1): the instance snapshot
-- (the engine's source of truth, serialized whole) plus the queryable
-- projections — plan-item states, the case file (aggregate references by
-- id), the sentry history, and the definition version every instance pins.
-- Static band 024000 (after the media band). Idempotent.
CREATE SCHEMA IF NOT EXISTS platform;

CREATE TABLE IF NOT EXISTS platform.case_definition (
    name TEXT PRIMARY KEY,
    version TEXT NOT NULL,
    definition JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS platform.case_instance (
    id UUID PRIMARY KEY,
    case_name TEXT NOT NULL,
    definition_version TEXT NOT NULL,
    tenant_id UUID NOT NULL,
    case_state TEXT NOT NULL,
    sequence BIGINT NOT NULL,
    body JSONB NOT NULL,
    created_at TIMESTAMPTZ NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS ix_case_instance_tenant
    ON platform.case_instance (tenant_id, case_name);

CREATE TABLE IF NOT EXISTS platform.case_plan_item (
    instance_id UUID NOT NULL REFERENCES platform.case_instance(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    definition_id TEXT NOT NULL,
    parent_id TEXT,
    kind TEXT NOT NULL,
    state TEXT NOT NULL,
    performer TEXT,
    PRIMARY KEY (instance_id, item_id)
);

CREATE TABLE IF NOT EXISTS platform.case_file_item (
    instance_id UUID NOT NULL REFERENCES platform.case_instance(id) ON DELETE CASCADE,
    item_id TEXT NOT NULL,
    definition_id TEXT NOT NULL,
    value JSONB,
    state TEXT,
    PRIMARY KEY (instance_id, item_id)
);

CREATE TABLE IF NOT EXISTS platform.case_sentry_history (
    instance_id UUID NOT NULL REFERENCES platform.case_instance(id) ON DELETE CASCADE,
    sequence BIGINT NOT NULL,
    event_type TEXT NOT NULL,
    occurred_at TIMESTAMPTZ NOT NULL,
    detail JSONB NOT NULL,
    PRIMARY KEY (instance_id, sequence)
);

-- Tenant isolation: the instance carries the tenant column; the projection
-- tables inherit it through the parent row (one EXISTS per child).
ALTER TABLE platform.case_instance ENABLE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_case_instance ON platform.case_instance;
CREATE POLICY tenant_isolation_case_instance ON platform.case_instance
    USING (tenant_id = public.get_current_org_id())
    WITH CHECK (tenant_id = public.get_current_org_id());

ALTER TABLE platform.case_plan_item ENABLE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_case_plan_item ON platform.case_plan_item;
CREATE POLICY tenant_isolation_case_plan_item ON platform.case_plan_item
    USING (EXISTS (
        SELECT 1 FROM platform.case_instance i
        WHERE i.id = instance_id AND i.tenant_id = public.get_current_org_id()
    ))
    WITH CHECK (EXISTS (
        SELECT 1 FROM platform.case_instance i
        WHERE i.id = instance_id AND i.tenant_id = public.get_current_org_id()
    ));

ALTER TABLE platform.case_file_item ENABLE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_case_file_item ON platform.case_file_item;
CREATE POLICY tenant_isolation_case_file_item ON platform.case_file_item
    USING (EXISTS (
        SELECT 1 FROM platform.case_instance i
        WHERE i.id = instance_id AND i.tenant_id = public.get_current_org_id()
    ))
    WITH CHECK (EXISTS (
        SELECT 1 FROM platform.case_instance i
        WHERE i.id = instance_id AND i.tenant_id = public.get_current_org_id()
    ));

ALTER TABLE platform.case_sentry_history ENABLE ROW LEVEL SECURITY;
DROP POLICY IF EXISTS tenant_isolation_case_sentry_history ON platform.case_sentry_history;
CREATE POLICY tenant_isolation_case_sentry_history ON platform.case_sentry_history
    USING (EXISTS (
        SELECT 1 FROM platform.case_instance i
        WHERE i.id = instance_id AND i.tenant_id = public.get_current_org_id()
    ))
    WITH CHECK (EXISTS (
        SELECT 1 FROM platform.case_instance i
        WHERE i.id = instance_id AND i.tenant_id = public.get_current_org_id()
    ));

-- The serving role's DML grants (the platform-grants band's shape).
DO $$
BEGIN
    IF EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'app_user') THEN
        GRANT SELECT, INSERT, UPDATE, DELETE ON platform.case_definition TO app_user;
        GRANT SELECT, INSERT, UPDATE, DELETE ON platform.case_instance TO app_user;
        GRANT SELECT, INSERT, UPDATE, DELETE ON platform.case_plan_item TO app_user;
        GRANT SELECT, INSERT, UPDATE, DELETE ON platform.case_file_item TO app_user;
        GRANT SELECT, INSERT, UPDATE, DELETE ON platform.case_sentry_history TO app_user;
    END IF;
END $$;
"#
    .to_string()
}

/// The embedded case runtime generator.
pub struct CaseRuntimeGenerator {
    /// The monolith app crate root (`src/` is appended internally).
    src_dir: PathBuf,
    /// The generated `migrations/` directory.
    migrations_dir: PathBuf,
    /// Whether the run targets the workers topology (the case plane is
    /// monolith-only until epic #872 C6 routes the engine per target).
    workers_topology: bool,
}

impl CaseRuntimeGenerator {
    /// Creates a generator writing under `app_dir`.
    pub fn new_with_base(app_dir: PathBuf, workers_topology: bool) -> Self {
        Self {
            migrations_dir: app_dir.join("migrations"),
            src_dir: app_dir.join("src"),
            workers_topology,
        }
    }
}

#[async_trait]
impl GlobalGenerator for CaseRuntimeGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::CaseRuntime
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        _config: &codegraph_config::DomainConfig,
        _generation_order: &[crate::GenerationEntry],
        _tera: &tera::Tera,
        _project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>, Error> {
        let entries = collect_case_entries(db).await?;
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        if self.workers_topology {
            eprintln!(
                "Warning: case runtime — {} embedded case(s) are not emitted under the workers \
                 topology; the case plane is monolith-only until the deployment projection \
                 (epic #872 C6) routes the engine per target",
                entries.len()
            );
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in &entries {
            files.push(GeneratedFile {
                path: self
                    .src_dir
                    .join("cases/definitions")
                    .join(format!("{}.json", case_file_stem(&entry.name))),
                content: format!("{}\n", entry.definition_json),
            });
        }
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/mod.rs"),
            content: case_runtime_module(&entries),
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/repository.rs"),
            content: case_repository_module(),
        });
        files.push(GeneratedFile {
            path: self.migrations_dir.join(CASE_RUNTIME_MIGRATION_FILE),
            // The band number rides the file name; the allocator skips
            // pre-numbered files, so a static band is safe.
            content: case_runtime_migration(),
        });
        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(domain: &str, name: &str) -> CaseEntry {
        CaseEntry {
            domain: domain.to_string(),
            name: name.to_string(),
            definition_json: "{\"id\":\"x\"}".to_string(),
            version: "0123456789abcdef".to_string(),
        }
    }

    #[test]
    fn module_embeds_one_definition_per_case() {
        let module = case_runtime_module(&[
            entry("support", "RefundDesk"),
            entry("lending", "CommercialLoan"),
        ]);
        assert!(module.contains("name: \"RefundDesk\""));
        assert!(module.contains("name: \"CommercialLoan\""));
        assert!(module.contains("include_str!(\"definitions/refund_desk.json\")"));
        assert!(module.contains("include_str!(\"definitions/commercial_loan.json\")"));
        assert!(module.contains("version: \"0123456789abcdef\""));
        assert!(
            module.contains("KNOWN_CASES: &str = \"\\\"RefundDesk\\\", \\\"CommercialLoan\\\"\"")
        );
    }

    #[test]
    fn migration_carries_the_store_tables_and_tenancy() {
        let sql = case_runtime_migration();
        for table in [
            "platform.case_definition",
            "platform.case_instance",
            "platform.case_plan_item",
            "platform.case_file_item",
            "platform.case_sentry_history",
        ] {
            assert!(sql.contains(table), "missing {table}");
        }
        assert!(sql.contains("tenant_isolation_case_instance"));
        assert!(sql.contains("public.get_current_org_id()"));
        assert!(sql.contains("024000") || !sql.contains("023000"));
    }
}
