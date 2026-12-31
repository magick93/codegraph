use std::collections::HashMap;
use std::path::Path;

use serde::Deserialize;

use crate::error::DomainConfigError;

mod charts;
mod domain;
mod entity;
mod functions;
mod media;
mod namespace;
mod retention;
mod workers;

#[cfg(test)]
mod tests;

use namespace::deserialize_namespaces;

pub use charts::{
    Aggregate, ChartDefinitions, ChartEntry, ChartKind, ChartPayload, MetricChartConfig,
    OrgChartConfig, SeriesChartConfig,
};
pub use domain::{DomainDependency, DomainEntry};
pub use entity::{
    ApprovalChainDef, ApprovalStepDef, DataGuard, DtoConfig, EntityConfig, ErrorDefConfig,
    PermissionConfig, RbacConfig, SearchConfig, SeparationDefault, SeparationRule, TimerDef,
    TreeIncludeConfig, WorkflowConfig, default_min_roles, default_roles_hierarchy,
};
pub use functions::{FunctionBinding, FunctionBindings, FunctionExposure, FunctionImplementation};
pub use media::{
    MediaConfig, MediaProvider, MediaUploadMode, R2MediaConfig, S3MediaConfig, SupabaseMediaConfig,
    validate_media_config,
};
pub use namespace::NamespaceEntry;
pub use retention::{RetentionConfig, RetentionDays};
pub use workers::{DEFAULT_COMPATIBILITY_DATE, WORKER_SECRETS, WorkersConfig, WorkersEnvironment};

/// Default operations for entities.
fn default_operations() -> Vec<String> {
    vec![
        "create".to_string(),
        "read".to_string(),
        "update".to_string(),
        "delete".to_string(),
        "list".to_string(),
    ]
}

/// Raw TOML configuration file structure for domain boundaries.
///
/// This is the shared configuration consumed by `codegraph`.
#[derive(Debug, Clone, Deserialize)]
pub struct DomainConfig {
    #[serde(default)]
    pub defaults: DefaultsConfig,
    pub domains: HashMap<String, DomainEntry>,
    /// Namespace declarations (issue #267). Keys are dotted FQNs. Both TOML
    /// spellings are accepted and normalize to the same FQN:
    /// `[namespaces."cdm.base.datetime"]` (quoted — the recommended form)
    /// and `[namespaces.cdm.base.datetime]` (nested tables flattened to
    /// dotted paths). The optional `domain` key assigns the namespace to a
    /// bounded context (optional, many-to-one). Namespaces discovered from
    /// source without an explicit entry are allowed — the declared set is
    /// only the validation baseline.
    #[serde(default, deserialize_with = "deserialize_namespaces")]
    pub namespaces: HashMap<String, NamespaceEntry>,
    /// Role hierarchy for the DB-level role policies (#169). Absent → the
    /// basejump default hierarchy.
    #[serde(default)]
    pub rbac: Option<RbacConfig>,
    /// Per-function bindings (issue #450 B0): `[functions."Name"]` with
    /// `implementation` (dsl|manual|sql|external) and `exposure`
    /// (internal|http|event). Absent ⇒ every function keeps today's
    /// dsl/internal behavior (byte-identical output).
    #[serde(default)]
    pub functions: FunctionBindings,
    /// Modeled charts (issue #577): `[charts."name"]` with `kind`
    /// (org|bar|line|pie|radar|metric), `entity`, and a per-kind payload
    /// table. Absent ⇒ no chart nodes ⇒ byte-identical output. The
    /// deprecated per-entity `has_orgchart` boolean synthesizes org
    /// entries here (WARN) in the ingest bridge.
    #[serde(default)]
    pub charts: ChartDefinitions,
    /// Events-plane configuration (P1 follow-up): an optional committed
    /// consumer-handler source copied into the generated tree.
    #[serde(default)]
    pub events: EventsConfig,
    /// Case-plane configuration (issue #881, epic #872 C9): the declared
    /// migrations a breaking case-definition change requires.
    #[serde(default)]
    pub cases: CasesConfig,
    /// Workers-topology deploy settings (crewbase#111): the compatibility
    /// date, the observability sampling rate, and the deploy environments
    /// rendered as `[env.<env>]` wrangler sections. Absent: local-dev-only
    /// wrangler configs.
    #[serde(default)]
    pub workers: WorkersConfig,
    /// Per-service-operation guards the `.ddd` grammar cannot spell yet
    /// (issue #1113): `[service_ops."Service.op"]`, keyed by the service
    /// name and the operation name as authored. Absent: no extra guards
    /// (byte-identical output).
    #[serde(default)]
    pub service_ops: HashMap<String, ServiceOpGuardConfig>,
    /// Where the hand-written service-operation bodies live (issue #1115):
    /// `[manual_ops] dir = "manual_ops"`, relative to `domains.toml`. Each
    /// `{dir}/{domain}/{entity module}.rs` is copied verbatim into the
    /// generated tree on every run. Absent: the generator writes a
    /// write-once stub that a later run never overwrites.
    #[serde(default)]
    pub manual_ops: ManualOpsConfig,
}

/// `[manual_ops]` (issue #1115).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ManualOpsConfig {
    /// The committed directory of hand-written bodies, relative to
    /// `domains.toml`.
    pub dir: Option<std::path::PathBuf>,
}

/// How a service operation's body is implemented (issue #1115).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOpImplementation {
    /// A consumer-owned Rust function replaces the generated body; the
    /// route, its gates, the transaction and the RLS session stay generated.
    Manual,
}

/// `[service_ops."Service.op"]` — guards over the caller (issue #1113).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServiceOpGuardConfig {
    /// The record's subject, as a path from the bound record: a stored
    /// field (`userId`) or one scalar reference then a field of the record
    /// it names (`subject.userId`). The signed-in user acting on a record
    /// whose subject is themselves is refused (403).
    pub forbid_self: Option<String>,
    /// Org roles the self-check does not apply to (`["owner"]`).
    pub unless_roles: Vec<String>,
    /// `implemented = "manual"` (issue #1115): the handler calls a
    /// consumer-owned function on the request's unit of work in place of
    /// the generated body. The `.ddd` grammar cannot spell it yet.
    pub implemented: Option<ServiceOpImplementation>,
    /// Where the hand-written body runs (issue #1115): in the request
    /// (default), or in the background under the request's session.
    pub run: ServiceOpRun,
    /// What a background run that cannot finish does to the record.
    pub on_failure: Option<ServiceOpFailure>,
}

/// Where a hand-written operation's body runs (issue #1115).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceOpRun {
    /// Inside the request that called the operation.
    #[default]
    Request,
    /// As a job: the request applies the operation's declared transition,
    /// records the job in the same transaction and answers 202. The body
    /// then runs under the session of that request.
    Background,
}

/// `on_failure = { transition = "Fail", reason = "failureReason" }`: how a
/// background run that cannot finish is recorded (issue #1115).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceOpFailure {
    /// The machine trigger that moves the record out of its running state.
    pub transition: String,
    /// The optional `String` field that receives the reason.
    pub reason: String,
}

impl ServiceOpGuardConfig {
    /// The `forbid_self` path's segments, or an error naming the problem:
    /// one or two non-empty identifier segments.
    pub fn forbid_self_path(&self) -> Option<Result<Vec<String>, String>> {
        let path = self.forbid_self.as_deref()?;
        let segments: Vec<String> = path.split('.').map(str::to_string).collect();
        let valid = |s: &str| {
            !s.is_empty()
                && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !s.starts_with(|c: char| c.is_ascii_digit())
        };
        if segments.is_empty() || segments.len() > 2 || !segments.iter().all(|s| valid(s)) {
            return Some(Err(format!(
                "`forbid_self = \"{path}\"` must be a field (`userId`) or one reference \
                 then a field (`subject.userId`)"
            )));
        }
        Some(Ok(segments))
    }
}

/// `[cases]` — the embedded case runtime's versioning declarations.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CasesConfig {
    /// `[[cases.migrations]]`: one declared migration per breaking
    /// definition change. A breaking change (by the upstream CM7
    /// classification) the committed `cases.lock.json` sees with no
    /// matching declaration is refused before any tree is written.
    pub migrations: Vec<CaseMigrationDecl>,
}

/// One declared case migration: `case` moving from version `from` to `to`
/// (the `version "X.Y.Z"` each definition declares).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseMigrationDecl {
    /// The case name.
    pub case: String,
    /// The version running instances are pinned to.
    pub from: String,
    /// The version the migration maps them onto.
    pub to: String,
}

/// `[events]` — consumer-owned extension points for the events plane.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct EventsConfig {
    /// Path to a committed consumer handler source, relative to the
    /// `domains.toml` directory. The events generator copies it verbatim to
    /// `src/event_handlers/handlers.rs`, so a clean clone/regenerate keeps
    /// the implementation. Generated `mod.rs` still references every
    /// current consumer, so a new subscription fails to compile until the
    /// committed file implements it.
    pub handlers: Option<std::path::PathBuf>,
}

fn default_app_name() -> String {
    "codegraph-app".to_string()
}

fn default_max_bulk_size() -> usize {
    100
}

fn default_generation_mode() -> String {
    "full".to_string()
}

fn default_type_suffix() -> String {
    "Type".to_string()
}

fn default_types_import_prefix() -> String {
    "codegraph_type_contracts".to_string()
}

/// Global defaults for all entities.
#[derive(Debug, Clone, Deserialize)]
pub struct DefaultsConfig {
    #[serde(default = "default_operations")]
    pub operations: Vec<String>,
    /// When true, auto-discover entities from schema files for all domains.
    #[serde(default)]
    pub auto_discover: bool,
    /// When true, generate per-domain OpenAPI specs in addition to the unified spec.
    #[serde(default)]
    pub split_openapi_by_domain: bool,
    /// Application name used in generated scaffolding (package.json, etc.).
    #[serde(default = "default_app_name")]
    pub app_name: String,
    /// Maximum number of items allowed in a bulk create request (default: 100).
    #[serde(default = "default_max_bulk_size")]
    pub max_bulk_size: usize,
    /// Suffix to strip from schema titles (e.g. "Type" for HR Open). Default: "Type".
    #[serde(default = "default_type_suffix")]
    pub type_suffix: String,
    /// Import prefix for structured wrapper types in generated code.
    /// Default: "codegraph_type_contracts" (the crate where IdentifierType etc. live).
    /// Domain crates should set this to their own crate or module path (e.g. "crate").
    #[serde(default = "default_types_import_prefix")]
    pub types_import_prefix: String,
    /// Default generation mode for entities.
    /// "full" (default): generate everything.
    /// "handler_only": generate handler but not router.
    /// "ddd_only": generate DDD layer (repo, command, query) but not API layer.
    /// "none": skip all generation for this entity.
    #[serde(default = "default_generation_mode")]
    pub generation_mode: String,
    /// API version prefix used in URL path construction (e.g. "v1" → `/api/v1/...`).
    #[serde(default = "default_api_version")]
    pub api_version: String,
}

fn default_api_version() -> String {
    "v1".to_string()
}

impl Default for DefaultsConfig {
    fn default() -> Self {
        Self {
            operations: default_operations(),
            auto_discover: false,
            split_openapi_by_domain: false,
            app_name: default_app_name(),
            max_bulk_size: default_max_bulk_size(),
            type_suffix: default_type_suffix(),
            types_import_prefix: default_types_import_prefix(),
            generation_mode: default_generation_mode(),
            api_version: default_api_version(),
        }
    }
}

impl DefaultsConfig {
    /// Strip the configured type suffix from a schema title.
    pub fn strip_suffix(&self, title: &str) -> String {
        codegraph_naming::strip_suffix(title, &self.type_suffix)
    }
}

/// Parse a `domains.toml` file into a `DomainConfig`.
pub fn parse_domain_config(path: &Path) -> Result<DomainConfig, DomainConfigError> {
    let content = std::fs::read_to_string(path)?;
    parse_domain_config_str(&content)
}

/// Parse a TOML string into a `DomainConfig`.
pub fn parse_domain_config_str(content: &str) -> Result<DomainConfig, DomainConfigError> {
    let config: DomainConfig = toml::from_str(content)?;
    validate_rbac_config(&config)?;
    validate_append_only_config(&config)?;
    validate_dependencies(&config)?;
    validate_media_config(&config)?;
    Ok(config)
}

/// Validate the #169 RBAC config: `min_roles` keys are known operations and
/// `min_roles` values rank in the configured hierarchy. Unknown roles would
/// silently deny every request once the policies are generated, so this is a
/// hard parse error.
fn validate_rbac_config(config: &DomainConfig) -> Result<(), DomainConfigError> {
    const OPS: [&str; 5] = ["create", "read", "update", "delete", "list"];

    let hierarchy = config
        .rbac
        .as_ref()
        .map(|r| r.hierarchy_or_default())
        .unwrap_or_else(default_roles_hierarchy);
    if hierarchy.is_empty() {
        return Err(DomainConfigError::Invalid(
            "[rbac] roles_hierarchy must not be empty".into(),
        ));
    }
    let mut seen = std::collections::HashSet::new();
    for role in &hierarchy {
        if !seen.insert(role.as_str()) {
            return Err(DomainConfigError::Invalid(format!(
                "[rbac] roles_hierarchy lists {role:?} more than once"
            )));
        }
    }

    // Issue #239: a role→actor mapping keyed by a role the hierarchy does
    // not rank would never be consulted (no session carries it).
    if let Some(role_actors) = config.rbac.as_ref().and_then(|r| r.role_actors.as_ref()) {
        for (role, actors) in role_actors {
            if !hierarchy.contains(role) {
                return Err(DomainConfigError::Invalid(format!(
                    "[rbac.role_actors] role {role:?} is not in the [rbac] roles_hierarchy"
                )));
            }
            if actors.is_empty() {
                return Err(DomainConfigError::Invalid(format!(
                    "[rbac.role_actors] role {role:?} maps to no actor (list at least one, \
                     or remove the entry to use the naming convention)"
                )));
            }
        }
    }

    if let Some(rbac) = &config.rbac {
        validate_separation_rules(rbac)?;
    }

    for (domain, entry) in &config.domains {
        for (entity, ec) in &entry.entity_config {
            for (chain, def) in ec.workflow.iter().flat_map(|w| &w.approval_chains) {
                if let Some(step) = def.steps.iter().find(|s| !hierarchy.contains(&s.role)) {
                    return Err(DomainConfigError::Invalid(format!(
                        "[domains.{domain}.entity_config.{entity}.workflow.approval_chains.\
                         {chain}] role {:?} is not in the [rbac] roles_hierarchy",
                        step.role
                    )));
                }
            }
            let Some(min_roles) = &ec.permissions.min_roles else {
                continue;
            };
            for (op, role) in min_roles {
                if !OPS.contains(&op.as_str()) {
                    return Err(DomainConfigError::Invalid(format!(
                        "[domains.{domain}.entity_config.{entity}.permissions.min_roles] \
                         unknown operation {op:?} (expected one of {OPS:?})"
                    )));
                }
                if !hierarchy.contains(role) {
                    return Err(DomainConfigError::Invalid(format!(
                        "[domains.{domain}.entity_config.{entity}.permissions.min_roles] \
                         role {role:?} is not in the [rbac] roles_hierarchy"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Validate `[rbac.separation_of_duties]` (issue #968). The rule name is a
/// URL segment and a stored key; a pair is two different capabilities, named
/// by one rule only; a rule that is off and that nobody can switch on would
/// guard nothing.
fn validate_separation_rules(rbac: &RbacConfig) -> Result<(), DomainConfigError> {
    let mut pairs = std::collections::BTreeMap::new();
    for (name, rule) in &rbac.separation_of_duties {
        let fail = |reason: String| {
            Err(DomainConfigError::Invalid(format!(
                "[rbac.separation_of_duties] {name}: {reason}"
            )))
        };
        if name.is_empty()
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        {
            return fail("a rule name uses only a-z, 0-9, `_` and `-`".to_string());
        }
        let [a, b] = &rule.pair;
        for capability in [a, b] {
            if capability.is_empty()
                || !capability
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                return fail(format!("{capability:?} is not a capability name"));
            }
        }
        if a == b {
            return fail(format!("the pair names {a:?} twice"));
        }
        if rule.default == SeparationDefault::Off && !rule.tenant_configurable {
            return fail(
                "default = \"off\" without tenant_configurable = true would never apply"
                    .to_string(),
            );
        }
        let key = if a < b { (a, b) } else { (b, a) };
        if let Some(other) = pairs.insert(key, name) {
            return fail(format!("rule {other:?} already names this pair"));
        }
    }
    Ok(())
}

/// Append-only entities (`append_only = true`, issue #284) must not carry
/// `update`/`delete` in their effective operations — an append-only table
/// has no UPDATE/DELETE grants, so the API surface must agree (parse-time
/// config error, gRPC/ops strict-feature precedent).
fn validate_append_only_config(config: &DomainConfig) -> Result<(), DomainConfigError> {
    for (domain, entry) in &config.domains {
        for (entity, ec) in &entry.entity_config {
            if !ec.is_append_only() {
                continue;
            }
            let effective = ec
                .operations
                .clone()
                .unwrap_or_else(|| config.defaults.operations.clone());
            for op in ["update", "delete"] {
                if effective.iter().any(|o| o == op) {
                    return Err(DomainConfigError::Invalid(format!(
                        "[domains.{domain}.entity_config.{entity}] append_only = true \
                         forbids {op:?} in the effective operations (configured: {effective:?})"
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Domain dependencies (issue #276): every entry must name a foreign
/// domain, a source path, and a version pin; a domain cannot depend on
/// itself, and the same foreign domain cannot be pinned twice by one
/// consumer domain.
fn validate_dependencies(config: &DomainConfig) -> Result<(), DomainConfigError> {
    for (domain, entry) in &config.domains {
        let mut seen = std::collections::HashSet::new();
        for dep in &entry.dependencies {
            let at = format!("[domains.{domain}.dependencies]");
            if dep.domain.is_empty() {
                return Err(DomainConfigError::Invalid(format!(
                    "{at} dependency `domain` must not be empty"
                )));
            }
            if dep.source.trim().is_empty() {
                return Err(DomainConfigError::Invalid(format!(
                    "{at} dependency `{}` has an empty `source` path",
                    dep.domain
                )));
            }
            if dep.version.trim().is_empty() {
                return Err(DomainConfigError::Invalid(format!(
                    "{at} dependency `{}` has an empty `version` pin",
                    dep.domain
                )));
            }
            if dep.domain == *domain {
                return Err(DomainConfigError::Invalid(format!(
                    "{at} domain {domain:?} cannot depend on itself"
                )));
            }
            if !seen.insert(dep.domain.as_str()) {
                return Err(DomainConfigError::Invalid(format!(
                    "{at} domain {domain:?} is pinned more than once"
                )));
            }
        }
    }
    Ok(())
}

/// A single schema type's UI override — maps render contexts to component paths.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UiOverrideEntry {
    pub detail: Option<String>,
    #[serde(rename = "list-cell")]
    pub list_cell: Option<String>,
    pub form: Option<String>,
    pub inline: Option<String>,
}

/// Top-level ui-overrides.toml config.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UiOverrideConfig {
    #[serde(default)]
    pub overrides: HashMap<String, UiOverrideEntry>,
}

/// Parse a `ui-overrides.toml` file into a `UiOverrideConfig`.
pub fn parse_ui_overrides_config(path: &Path) -> Result<UiOverrideConfig, DomainConfigError> {
    let content = std::fs::read_to_string(path)?;
    parse_ui_overrides_config_str(&content)
}

/// Parse a TOML string into a `UiOverrideConfig`.
pub fn parse_ui_overrides_config_str(content: &str) -> Result<UiOverrideConfig, DomainConfigError> {
    if content.trim().is_empty() {
        return Ok(UiOverrideConfig::default());
    }
    Ok(toml::from_str(content)?)
}

/// Per-entity UI configuration from ui-domains.toml.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UiEntityEntry {
    pub wizard: Option<bool>,
    pub wizard_config: Option<UiWizardConfig>,
}

/// Explicit wizard step configuration.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UiWizardConfig {
    #[serde(default)]
    pub steps: Vec<String>,
}

/// Top-level ui-domains.toml config.
/// Structure: { domain_name: { entity_name: UiEntityEntry } }
#[derive(Debug, Clone, Default, Deserialize)]
pub struct UiDomainConfig {
    #[serde(flatten)]
    pub domains: HashMap<String, HashMap<String, UiEntityEntry>>,
}

impl UiDomainConfig {
    /// Look up UI config for a specific entity.
    pub fn get_entity(&self, domain: &str, entity: &str) -> Option<&UiEntityEntry> {
        self.domains.get(domain)?.get(entity)
    }
}

/// Parse a `ui-domains.toml` file into a `UiDomainConfig`.
pub fn parse_ui_domains_config(path: &Path) -> Result<UiDomainConfig, DomainConfigError> {
    let content = std::fs::read_to_string(path)?;
    parse_ui_domains_config_str(&content)
}

/// Parse a TOML string into a `UiDomainConfig`.
pub fn parse_ui_domains_config_str(content: &str) -> Result<UiDomainConfig, DomainConfigError> {
    if content.trim().is_empty() {
        return Ok(UiDomainConfig::default());
    }
    Ok(toml::from_str(content)?)
}
