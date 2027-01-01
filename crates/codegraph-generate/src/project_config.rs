use std::path::Path;

use codegraph_config::{DomainConfig, UiDomainConfig, UiOverrideConfig};
use codegraph_core::traits::GraphQuerier;
use tera::Tera;

use crate::db::dialect::DatabaseTarget;
use crate::emdash;
use crate::profile::{
    ApiKeyAuthz, ApiKeyMode, DependencyStrategy, DeploymentTopology, PersistenceProvider,
};

// =============================================================================
// Project-level configuration for template rendering.
// Threaded explicitly: `run_generators_with_opts` receives a
// `ProjectConfig` (from `GeneratorOpts.project_config` or the default)
// and passes it to every generator and helper that needs it.
//
// The config is composed of cohesive sub-configs. Every sub-config field is
// `#[serde(flatten)]`-ed into the parent so the serialized `project` map the
// Tera templates see stays key-for-key FLAT (`{{ project.app_name }}`, …) —
// templates must never be edited for this structure.
// =============================================================================

/// DTO serde key casing for domain-types DTOs.
///
/// `Snake` (default) keeps keys at the Rust field names; `Camel` emits
/// `#[serde(rename_all = "camelCase")]` on create/update/response DTOs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DtoKeyCasing {
    #[default]
    Snake,
    Camel,
}

impl DtoKeyCasing {
    /// Parse from the normalized `BuildPlan.dto_key_casing` string.
    /// Unknown values fall back to `Snake` — worst case the wire keys stay
    /// at the Rust field names (the historical contract).
    pub fn from_config(s: &str) -> Self {
        match s {
            "camel" => Self::Camel,
            _ => Self::Snake,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Snake => "snake",
            Self::Camel => "camel",
        }
    }
}

/// What the generated app is called: crate names, API title, generator tag.
///
/// Serialization is hand-written (below) so the `project` map templates see
/// carries the RESOLVED `ui_package_scope` (issue #18): an explicit profile
/// `meta.ui_package_scope`, else the kebab-case of `app_name`.
#[derive(Debug, Clone)]
pub struct IdentityConfig {
    pub app_name: String,
    /// Rust crate name of the generated library (the `[lib] name` in the
    /// generated Cargo.toml). Test templates reference the crate by this name.
    pub lib_name: String,
    pub domain_types_crate: String,
    pub hooks_api_crate: String,
    pub api_title: String,
    /// What the OpenAPI document says about itself beyond title and version.
    pub api_info: ApiInfo,
    pub generator_name: String,
    /// API version prefix used in URL path construction (e.g. "v1" → `/api/v1/...`).
    pub api_version: String,
    /// Explicit npm scope of the generated UI's component packages
    /// (`@{scope}/ui`, `@{scope}/entities`, `@{scope}/common`; issue #18).
    /// `None` derives the scope from `app_name` — see
    /// [`IdentityConfig::ui_package_scope`].
    pub ui_package_scope: Option<String>,
}

/// What the OpenAPI document says about itself beyond its title and version
/// (`[profiles.<name>.meta.api_info]`). Everything is optional, and nothing
/// is written for what is left out.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiInfo {
    pub description: Option<String>,
    pub contact: Option<ApiContact>,
    pub license: Option<ApiLicense>,
    /// The addresses the API is served at. Without one, clients use the
    /// address they read the document from.
    pub servers: Vec<ApiServer>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ApiContact {
    pub name: Option<String>,
    pub url: Option<String>,
    pub email: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiLicense {
    /// OpenAPI requires a name.
    pub name: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiServer {
    pub url: String,
    #[serde(default)]
    pub description: Option<String>,
}

impl ApiInfo {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// A blank value would be published as it is, so it is refused.
    pub fn validate(&self) -> std::result::Result<(), String> {
        let contact = self.contact.as_ref();
        if contact.is_some_and(|c| *c == ApiContact::default()) {
            return Err("api_info.contact is empty: give a name, a url or an email".into());
        }
        let values = [
            ("description", self.description.as_ref()),
            ("contact.name", contact.and_then(|c| c.name.as_ref())),
            ("contact.url", contact.and_then(|c| c.url.as_ref())),
            ("contact.email", contact.and_then(|c| c.email.as_ref())),
            ("license.name", self.license.as_ref().map(|l| &l.name)),
            (
                "license.url",
                self.license.as_ref().and_then(|l| l.url.as_ref()),
            ),
        ]
        .into_iter()
        .chain(self.servers.iter().flat_map(|server| {
            [
                ("servers.url", Some(&server.url)),
                ("servers.description", server.description.as_ref()),
            ]
        }));
        for (key, value) in values {
            if value.is_some_and(|value| value.trim().is_empty()) {
                return Err(format!("api_info.{key} is blank"));
            }
        }
        Ok(())
    }
}

impl IdentityConfig {
    /// The npm scope (without `@`) the generated UI imports its component
    /// packages from: the explicit override, else the kebab-case of
    /// `app_name`. `codegraph init` vendors packages with exactly these
    /// names into `packages/` (issue #18).
    pub fn ui_package_scope(&self) -> String {
        match &self.ui_package_scope {
            Some(scope) => scope.clone(),
            None => codegraph_naming::to_kebab_case(&self.app_name),
        }
    }
}

/// Validate an npm package scope (without the leading `@`): lowercase
/// letters, digits, `-`, `.`, `_`, starting with a letter or digit.
pub fn validate_ui_package_scope(scope: &str) -> std::result::Result<(), String> {
    let mut chars = scope.chars();
    let valid_first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let valid_rest =
        chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.' | '_'));
    if valid_first && valid_rest {
        Ok(())
    } else {
        Err(format!(
            "invalid ui_package_scope {scope:?}: an npm scope must be lowercase letters, \
             digits, '-', '.' or '_', starting with a letter or digit (no leading '@')"
        ))
    }
}

impl serde::Serialize for IdentityConfig {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = serializer.serialize_struct("IdentityConfig", 9)?;
        st.serialize_field("app_name", &self.app_name)?;
        st.serialize_field("lib_name", &self.lib_name)?;
        st.serialize_field("domain_types_crate", &self.domain_types_crate)?;
        st.serialize_field("hooks_api_crate", &self.hooks_api_crate)?;
        st.serialize_field("api_title", &self.api_title)?;
        // Always present: a template may not read an undefined key's member.
        st.serialize_field("api_info", &self.api_info)?;
        st.serialize_field("generator_name", &self.generator_name)?;
        st.serialize_field("api_version", &self.api_version)?;
        st.serialize_field("ui_package_scope", &self.ui_package_scope())?;
        st.end()
    }
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            app_name: "app".into(),
            lib_name: "cosmos".into(),
            domain_types_crate: "domain_types".into(),
            hooks_api_crate: String::new(),
            api_title: "HR Open API".into(),
            api_info: ApiInfo::default(),
            generator_name: "codegraph".into(),
            api_version: "v1".into(),
            ui_package_scope: None,
        }
    }
}

/// Repo-relative target directories for the generated companion crates.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct PathsConfig {
    /// Path to the domain-types crate root (e.g. "crates/placekit-domain-types").
    /// Used by the scaffold generator to add a path dependency in Cargo.toml.
    /// Empty string means "no separate domain-types crate" (types live in the app).
    pub domain_types_base: String,
    pub hooks_api_base: String,
    pub codegraph_workflow_base: String,
    pub type_contracts_base: String,
}

/// Database generation targets: dialect and persistence provider.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct DatabaseConfig {
    /// Database target dialect for SQL generation. Used by DB templates to
    /// branch on dialect-specific syntax (serializes as "postgres"/"sqlite").
    pub database_target: DatabaseTarget,
    /// Persistence provider for entity/repository code generation. Used by
    /// templates to select provider-specific rendering paths (serializes as
    /// "sea_orm"/"cornucopia").
    pub persistence_provider: PersistenceProvider,
}

/// Deployment shape of the generated application.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct DeploymentConfig {
    /// Deployment topology for the generated application. Used by templates
    /// to select topology-specific rendering paths (serializes as
    /// "monolith"/"workers").
    pub deployment_topology: DeploymentTopology,
}

/// Code-emission toggles that are not tied to one generator.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CodegenConfig {
    /// DTO serde key casing for domain-types DTOs (serializes as
    /// "snake"/"camel").
    pub dto_key_casing: DtoKeyCasing,
    /// Namespace-aware module layout (issue #268): schemas carrying a
    /// namespace emit under namespace-derived module paths
    /// (`cdm.base.datetime` → `cdm/base/datetime/...`). Default false =
    /// flat domain layout, byte-identical output.
    #[serde(default)]
    pub namespace_layout: bool,
    /// Canonical expression IR (issue #278): IFML guards render from the
    /// persisted `expr_json` AST via the TypeScript lowering. Default false
    /// = byte-identical output.
    #[serde(default)]
    pub expr_ir: bool,
    /// IFML test-side auth surface (issue #463): when true the IFML e2e
    /// generator emits `tests/e2e/auth.setup.ts` (per-persona API-key
    /// provisioning), the persona fixtures, `{view}.auth.spec.ts`, journey
    /// specs, and the extended POM surface. Default false = byte-identical.
    #[serde(default)]
    pub ifml_e2e_auth: bool,
    /// IFML remote-functions data plane (issue #557): when true the svelte
    /// view loads/posts call server-executed `data.remote.ts` exports
    /// (`$app/server` query/command) — the API origin and its credentials
    /// never reach the browser. Requires SvelteKit >= 2.27 with the
    /// `remoteFunctions`/`async` experimental options (the ifml-skeleton
    /// emits both). Default false = the PUBLIC_API_URL/apiHeaders client
    /// plane, byte-identical.
    #[serde(default)]
    pub ifml_remote_functions: bool,
    /// Entity remote-functions data plane (issue #574 S2): when true the
    /// entity plane's CRUD surface runs through server-executed
    /// `data.remote.ts` exports (`$app/server` query/command) colocated
    /// with each route — the browser stores (`#lib/stores/*`) and the
    /// `PUBLIC_API_KEY` client plane retire, and the SvelteKit config
    /// opts into the `remoteFunctions`/`async` experimental options.
    /// Default false = byte-identical (stores + client plane stay).
    #[serde(default)]
    pub entity_remote_functions: bool,
    /// TanStack Form layer on the entity plane (issue #580): when true the
    /// generated `{Entity}Form` component renders through
    /// `@tanstack/svelte-form` fields with a zod schema lowered from DTO
    /// required/optionality + #261 constraints, and the form/edit page
    /// wrappers map 422 `VALIDATION_ERROR` field details onto the fields.
    /// Default false = the hand-rolled form, byte-identical.
    #[serde(default)]
    pub entity_form: bool,
    /// TanStack Form layer on the IFML plane (issue #580): when true typed
    /// form components render TanStack `AppField`s with a zod schema
    /// lowered from the DSL validations + messages. Default false = the
    /// hand-rolled form, byte-identical.
    #[serde(default)]
    pub ifml_tanstack_forms: bool,
    /// Live-query plane (issue #574 S4c, requires
    /// `entity_remote_functions`): the webhook delivery log and the entity
    /// detail workflow state consume kit `query.live` streams (a 5s poll
    /// in the generator) with the load payload as the SSR fallback.
    /// Default false = byte-identical.
    #[serde(default)]
    pub ui_live_queries: bool,
    /// One testid vocabulary (issue #468 W3): when true the `ui_testids`
    /// global generator emits `ui/src/lib/testids.js` + `testids.d.ts` and
    /// the generated POM/spec templates import it, binding the test surface
    /// to the same `ux::plan::ids` table the page markup renders from.
    /// Default false = byte-identical (POM/spec templates keep their
    /// literals).
    #[serde(default)]
    pub testid_module: bool,
    /// The wire envelope variant for the events plane (issue #609):
    /// `"native"` (default = the historical 11-key envelope, byte-identical)
    /// or `"cloudevents"` (CloudEvents 1.0 structured JSON from the publish
    /// fns + the domain-event triggers, drains + webhook POST speaking both
    /// shapes). Threaded from `BuildPlan.event_envelope`.
    #[serde(default)]
    pub event_envelope: String,
    /// The DSL channel substrate (issue #543): `"pgmq"` (default,
    /// byte-identical) or `"cloudflare_queues"` (workers topology only).
    /// Threaded from `BuildPlan.events_transport`.
    #[serde(default)]
    pub events_transport: String,
    /// Generated consumer idempotency (issue #612): the drain's dispatch
    /// path keys deliveries on (pgmq msg_id, consumer) through
    /// `platform.event_consumption`. Default false = byte-identical.
    #[serde(default)]
    pub event_idempotency: bool,
    /// The generated identity + API-key admin routes (issue #993). Default
    /// true; threaded from `BuildPlan.auth_api_routes`.
    pub auth_api_routes: bool,
    /// Pipelined request transactions (issue #1086). Default true;
    /// threaded from `BuildPlan.db_pipelining`.
    pub db_pipelining: bool,
    /// Generated statement functions (issue #1091). Default false;
    /// threaded from `BuildPlan.db_statement_functions`.
    #[serde(default)]
    pub db_statement_functions: bool,
    /// Cloudflare Workflows case backend preview (issue #917, W3): a case
    /// hosted on `cloudflare.workflows` emits the TypeScript cases worker.
    /// Threaded from `BuildPlan.case_workflows_preview`; default false.
    #[serde(default)]
    pub case_workflows_preview: bool,
    /// The edge case runtime (issue #971): `"compiled"` (default) or
    /// `"interpreted"`. Threaded from `BuildPlan.case_workflows_runtime`.
    #[serde(default = "default_case_workflows_runtime")]
    pub case_workflows_runtime: String,
    /// Event archive + replay substrate (issue #615): the drain archives
    /// delivered envelopes into `platform.event_archive` with a retention
    /// sweep; the ops harness gains the replay verb. Default false —
    /// archiving doubles write volume, it must never silently turn on.
    #[serde(default)]
    pub event_archive: bool,
    /// Events producer planner (issue #820 slice a): when true the
    /// pre-generation validation lowers `.ddd` op `emits` onto `.evt`
    /// payloads and hard-fails unmatchable bindings
    /// (`docs/events-producer.md`). Default false = zero diagnostics,
    /// byte-identical. Threaded from `BuildPlan.events_producer`.
    #[serde(default)]
    pub events_producer: bool,
    /// Post-generation structural gates (issue #468): when true the run
    /// scans the emitted tree and hard-fails on retired vocabulary
    /// (`-confirm-confirm`, raw POM compositions under `testid_module`).
    /// Default false = zero behavior.
    #[serde(default)]
    pub structural_gates: bool,
    /// API-key authorization mode (issue #635): `"bypass"` (default =
    /// today's documented v1 semantics, byte-identical) or `"agent"` (key
    /// sessions are agent principals). Threaded from `BuildPlan.api_key_authz`;
    /// templates read `project.api_key_mode`.
    pub api_key_mode: ApiKeyMode,
    /// Which session kind a grant with no `human`/`agent` modifier admits
    /// (issue #635; default `"any"`). Templates read `project.unmodified_grants`.
    pub unmodified_grants: codegraph_core::types::GrantSessionKind,
    /// `session_kind_planes` lists `"rls"` (issue #857 slice 3): the
    /// policy-derived RLS carries the session-kind predicate and the bundle
    /// sets `app.session_kind`. Templates read `project.session_kind_rls`.
    #[serde(default)]
    pub session_kind_rls: bool,
    /// Import prefix for structured wrapper types in generated re-exports.
    /// Default: "codegraph_type_contracts".
    /// Domain crates should set this to their own crate or module path (e.g. "crate").
    pub types_import_prefix: String,
}

fn default_case_workflows_runtime() -> String {
    "compiled".into()
}

impl Default for CodegenConfig {
    fn default() -> Self {
        Self {
            dto_key_casing: DtoKeyCasing::default(),
            namespace_layout: false,
            expr_ir: false,
            ifml_e2e_auth: false,
            ifml_remote_functions: false,
            entity_remote_functions: false,
            entity_form: false,
            ifml_tanstack_forms: false,
            ui_live_queries: false,
            testid_module: false,
            structural_gates: false,
            api_key_mode: ApiKeyMode::Bypass,
            unmodified_grants: codegraph_core::types::GrantSessionKind::Any,
            session_kind_rls: false,
            event_envelope: "native".into(),
            events_transport: "pgmq".into(),
            event_idempotency: false,
            auth_api_routes: true,
            db_pipelining: true,
            db_statement_functions: false,
            case_workflows_preview: false,
            case_workflows_runtime: default_case_workflows_runtime(),
            event_archive: false,
            events_producer: false,
            types_import_prefix: "codegraph_type_contracts".into(),
        }
    }
}

/// Cargo manifest emission: rev pins, patch section, extra dependencies.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct CargoConfig {
    /// Git revision SHA used for fallback path dependencies in generated Cargo.toml.
    /// When domain_types_base is empty, the domain types Cargo.toml uses this rev
    /// to reference codegraph-type-contracts as a git dependency.
    #[serde(default)]
    pub codegraph_rev: String,
    /// How the generated app's Cargo.toml references codegraph crates
    /// (issue #347; default `Rev` = the historical git+rev pins). `Path`
    /// switches the emitted `codegraph-*` deps to absolute path deps.
    #[serde(default)]
    pub dependency_strategy: DependencyStrategy,
    /// Absolute path of the codegraph checkout that ran generation (parent of
    /// the codegraph crate's compile-time `CARGO_MANIFEST_DIR`). Only read by
    /// templates when `dependency_strategy` is `Path` — the emitted path deps
    /// then carry BUILD-MACHINE paths by design (local development loops).
    #[serde(default)]
    pub codegraph_path_root: String,
    /// Raw `[patch.'https://github.com/magick93/codegraph.git']` entries emitted
    /// into the generated Cargo.toml (dev environments pin the local codegraph
    /// checkout via path overrides). Empty string = no patch section.
    #[serde(default)]
    pub cargo_patch: String,
    /// Raw extra lines appended to the generated Cargo.toml [dependencies]
    /// section (e.g. `url = "2"` or local path deps).
    #[serde(default)]
    pub extra_dependencies: String,
    /// Whether the generated Cargo.toml declares a `[workspace]` with a `cli/`
    /// member (hand-maintained CLI crates that are not emitted by the
    /// `cli_scaffold` generator). Defaults to false.
    #[serde(default)]
    pub cargo_workspace: bool,
}

/// Integration feature flags and their per-integration settings.
#[derive(Debug, Clone, serde::Serialize)]
pub struct IntegrationFlags {
    /// Whether Fern SDK generation is enabled via profile feature flag.
    #[serde(default)]
    pub has_fern: bool,
    /// Fern SDK languages to generate (e.g. ["typescript", "rust"]).
    #[serde(default)]
    pub fern_sdk_languages: Vec<String>,
    /// Whether EmDash plugin generation is enabled via profile feature flag.
    #[serde(default)]
    pub has_emdash: bool,
    /// Whether a parsed `--extension-points` config is in effect (issue
    /// #503): the integration plane is generated and the command layer /
    /// workflow transition handler carry dispatcher.notify call sites for
    /// covered entities. Absent config ⇒ false ⇒ byte-identical output.
    #[serde(default)]
    pub has_extension_points: bool,
    /// Public-operations consumer (issue #279): schemas carrying
    /// `access = Public` whose entity config declares `public_operations`
    /// emit `TO PUBLIC` RLS policies and mount routes without permission
    /// layers. Default false = byte-identical output.
    #[serde(default)]
    pub public_operations_rls: bool,
    /// Whether function post-conditions emit `debug_assert!` checks
    /// (issue #263). Gated by the `function_postconditions` profile
    /// feature; default OFF = the emitted functions module carries none.
    #[serde(default)]
    pub has_function_postconditions: bool,
    /// Repo-relative base path for the community site's public pages
    /// (emdash plugin generator). Default: "apps/community-site/src/pages".
    #[serde(default = "default_emdash_site_pages_base")]
    pub emdash_site_pages_base: String,
    /// Repo-relative base path for the community site's e2e suite
    /// (emdash plugin generator). Default: "apps/community-site/e2e".
    #[serde(default = "default_emdash_site_e2e_base")]
    pub emdash_site_e2e_base: String,
}

impl Default for IntegrationFlags {
    fn default() -> Self {
        Self {
            has_fern: false,
            fern_sdk_languages: vec!["typescript".into()],
            has_emdash: false,
            has_extension_points: false,
            public_operations_rls: false,
            has_function_postconditions: false,
            emdash_site_pages_base: default_emdash_site_pages_base(),
            emdash_site_e2e_base: default_emdash_site_e2e_base(),
        }
    }
}

/// UX rules integration (issue #293).
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct UxConfig {
    /// Resolved ux-rules: the built-in `ux-default` pack, optionally merged
    /// with a project `--ux-rules` file. `None` = flag off / plan-less run
    /// without a CLI file — templates see `project.ux` only when rules
    /// resolved, so unset keeps output byte-identical (the key is absent
    /// from the serialized map when `None`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ux: Option<codegraph_config::UxRules>,
}

/// Project-level configuration injected into every template context as
/// `project`. Sub-configs are flattened on serialize so the template-visible
/// map keeps the historical flat keys.
#[derive(Debug, Clone, serde::Serialize, Default)]
pub struct ProjectConfig {
    #[serde(flatten)]
    pub identity: IdentityConfig,
    #[serde(flatten)]
    pub paths: PathsConfig,
    #[serde(flatten)]
    pub database: DatabaseConfig,
    #[serde(flatten)]
    pub deployment: DeploymentConfig,
    #[serde(flatten)]
    pub codegen: CodegenConfig,
    #[serde(flatten)]
    pub cargo: CargoConfig,
    #[serde(flatten)]
    pub integration: IntegrationFlags,
    #[serde(flatten)]
    pub ux: UxConfig,
    /// Read by the CLI generators, never by a template.
    #[serde(skip)]
    pub cli: crate::profile::CliSettings,
}

fn default_emdash_site_pages_base() -> String {
    emdash::DEFAULT_SITE_PAGES_BASE.to_string()
}

fn default_emdash_site_e2e_base() -> String {
    emdash::DEFAULT_SITE_E2E_BASE.to_string()
}

impl ProjectConfig {
    /// The API address the generated CLI uses when nothing names one: the
    /// profile's, else the development port of the topology's entry point.
    pub fn cli_default_url(&self) -> String {
        self.cli.default_url.clone().unwrap_or_else(|| {
            let port = match self.deployment.deployment_topology {
                crate::profile::DeploymentTopology::Workers => 8787,
                crate::profile::DeploymentTopology::Monolith => 3000,
            };
            format!("http://localhost:{port}")
        })
    }

    /// Whether the generated CLI offers `domain`.
    pub fn cli_offers(&self, domain: &str) -> bool {
        self.cli
            .domains
            .as_ref()
            .is_none_or(|domains| domains.iter().any(|d| d == domain))
    }

    /// The API-key authorization configuration of this build (issue #635).
    pub fn api_key_authz(&self) -> ApiKeyAuthz {
        ApiKeyAuthz {
            mode: self.codegen.api_key_mode,
            unmodified_grants: self.codegen.unmodified_grants,
            rls_plane: self.codegen.session_kind_rls,
        }
    }

    /// True when entity/repository code generation targets the Cornucopia backend.
    pub fn is_cornucopia(&self) -> bool {
        matches!(
            self.database.persistence_provider,
            PersistenceProvider::Cornucopia
        )
    }

    /// True when the generated monolith carries the identity + API-key admin
    /// routes (issue #993): the `auth_api_routes` flag, on a Postgres
    /// monolith. The workers twin is
    /// [`Self::workers_gateway_auth_routes_enabled`].
    pub fn auth_api_routes_enabled(&self) -> bool {
        self.codegen.auth_api_routes
            && !self.is_workers_topology()
            && self.database.database_target == DatabaseTarget::Postgres
    }

    /// True when the workers gateway serves the identity + API-key admin
    /// routes itself (issue #1094): the same flag, under the workers
    /// topology (cornucopia, the provider it mandates). The paths name no
    /// domain, so no domain worker could serve them.
    pub fn workers_gateway_auth_routes_enabled(&self) -> bool {
        self.codegen.auth_api_routes
            && self.is_workers_topology()
            && self.is_cornucopia()
            && self.database.database_target == DatabaseTarget::Postgres
    }

    /// True when the generated app serves `/auth/*` and `/api-keys` on
    /// either topology: what the hurl contract tests.
    pub fn auth_api_routes_served(&self) -> bool {
        self.auth_api_routes_enabled() || self.workers_gateway_auth_routes_enabled()
    }

    /// True when the workers gateway carries its DB-backed platform surface
    /// (the `PLATFORM_DB` binding, the cornucopia client, the shared auth
    /// middleware): for the integration catalog (issue #521) or the auth
    /// routes (issue #1094).
    pub fn gateway_hosts_platform(&self) -> bool {
        self.is_cornucopia()
            && (self.integration.has_extension_points || self.workers_gateway_auth_routes_enabled())
    }

    /// True when the generated app is split into per-domain Cloudflare Workers.
    pub fn is_workers_topology(&self) -> bool {
        matches!(
            self.deployment.deployment_topology,
            DeploymentTopology::Workers
        )
    }
}

/// Namespace-derived module directory for a schema under the
/// `namespace_layout` gate (issue #268).
///
/// Returns `Some(("cdm/base/datetime", "cdm::base::datetime"))` when the
/// gate is ON and the schema carries a namespace, `None` otherwise (gate
/// OFF or namespace-less schema) — callers fall back to the flat
/// domain-derived paths, keeping default output byte-identical.
pub fn namespace_module_dir(
    schema: &codegraph_core::types::SchemaNode,
    project: &ProjectConfig,
) -> Option<(String, String)> {
    if !project.codegen.namespace_layout {
        return None;
    }
    let ns = schema.namespace.as_deref()?.trim();
    if ns.is_empty() {
        return None;
    }
    Some((
        codegraph_core::types::namespace_module_path(ns),
        codegraph_core::types::namespace_module_rust(ns),
    ))
}

/// The namespace-derived directory segment for a raw namespace FQN under
/// the `namespace_layout` gate (`Some("cdm/base/datetime")`), `None` when
/// flat (gate off / namespace-less). Path-form counterpart of
/// [`namespace_rust_prefix`].
pub fn namespace_dir_prefix(ns: Option<&str>, project: &ProjectConfig) -> Option<String> {
    if !project.codegen.namespace_layout {
        return None;
    }
    let ns = ns?.trim();
    (!ns.is_empty()).then(|| codegraph_core::types::namespace_module_path(ns))
}

/// The namespace-derived Rust module path prefix for a raw namespace FQN
/// under the `namespace_layout` gate (`Some("cdm::base::datetime")`),
/// `None` when flat.
pub fn namespace_rust_prefix(ns: Option<&str>, project: &ProjectConfig) -> Option<String> {
    if !project.codegen.namespace_layout {
        return None;
    }
    let ns = ns?.trim();
    (!ns.is_empty()).then(|| codegraph_core::types::namespace_module_rust(ns))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blank_in_the_api_info_is_refused() {
        let info = |toml: &str| toml::from_str::<ApiInfo>(toml).unwrap().validate();
        assert!(info("").is_ok());
        assert!(info("license = { name = \"MIT\" }\nservers = [{ url = \"/\" }]").is_ok());
        assert!(
            info("description = \" \"")
                .unwrap_err()
                .contains("description")
        );
        assert!(info("contact = {}").unwrap_err().contains("contact"));
        let error = info("servers = [{ url = \"\" }]").unwrap_err();
        assert!(error.contains("servers.url"), "{error}");
        // A misspelt key is an error, not a silent gap in the document.
        assert!(toml::from_str::<ApiInfo>("licence = { name = \"MIT\" }").is_err());
    }

    /// The serialized shape of `ProjectConfig` is FROZEN: templates read the
    /// `project` map FLAT (`{{ project.database_target }}`, …), so the
    /// `#[serde(flatten)]` sub-configs must keep producing exactly the
    /// historical key set with the historical values. `ux` is absent when
    /// `None` (`skip_serializing_if`), matching the pre-composition shape.
    #[test]
    fn serialized_shape_stays_flat_and_unchanged() {
        let json = serde_json::to_value(ProjectConfig::default()).unwrap();
        let obj = json.as_object().unwrap();
        let expected: serde_json::Map<String, serde_json::Value> = [
            ("app_name", serde_json::json!("app")),
            ("lib_name", serde_json::json!("cosmos")),
            ("domain_types_crate", serde_json::json!("domain_types")),
            ("hooks_api_crate", serde_json::json!("")),
            ("api_title", serde_json::json!("HR Open API")),
            (
                "api_info",
                serde_json::json!({
                    "description": null, "contact": null, "license": null, "servers": []
                }),
            ),
            ("generator_name", serde_json::json!("codegraph")),
            ("api_version", serde_json::json!("v1")),
            ("domain_types_base", serde_json::json!("")),
            ("hooks_api_base", serde_json::json!("")),
            ("codegraph_workflow_base", serde_json::json!("")),
            ("type_contracts_base", serde_json::json!("")),
            ("database_target", serde_json::json!("postgres")),
            ("persistence_provider", serde_json::json!("sea_orm")),
            ("dto_key_casing", serde_json::json!("snake")),
            ("deployment_topology", serde_json::json!("monolith")),
            ("namespace_layout", serde_json::json!(false)),
            ("expr_ir", serde_json::json!(false)),
            ("ifml_e2e_auth", serde_json::json!(false)),
            ("ifml_remote_functions", serde_json::json!(false)),
            ("entity_remote_functions", serde_json::json!(false)),
            ("entity_form", serde_json::json!(false)),
            ("ifml_tanstack_forms", serde_json::json!(false)),
            ("ui_live_queries", serde_json::json!(false)),
            ("ui_package_scope", serde_json::json!("app")),
            ("testid_module", serde_json::json!(false)),
            ("structural_gates", serde_json::json!(false)),
            ("api_key_mode", serde_json::json!("bypass")),
            ("unmodified_grants", serde_json::json!("any")),
            ("session_kind_rls", serde_json::json!(false)),
            ("event_envelope", serde_json::json!("native")),
            ("events_transport", serde_json::json!("pgmq")),
            ("event_idempotency", serde_json::json!(false)),
            ("auth_api_routes", serde_json::json!(true)),
            ("db_pipelining", serde_json::json!(true)),
            ("db_statement_functions", serde_json::json!(false)),
            ("case_workflows_preview", serde_json::json!(false)),
            ("case_workflows_runtime", serde_json::json!("compiled")),
            ("event_archive", serde_json::json!(false)),
            ("events_producer", serde_json::json!(false)),
            ("public_operations_rls", serde_json::json!(false)),
            (
                "types_import_prefix",
                serde_json::json!("codegraph_type_contracts"),
            ),
            ("codegraph_rev", serde_json::json!("")),
            ("dependency_strategy", serde_json::json!("rev")),
            ("codegraph_path_root", serde_json::json!("")),
            ("has_fern", serde_json::json!(false)),
            ("fern_sdk_languages", serde_json::json!(["typescript"])),
            ("has_emdash", serde_json::json!(false)),
            ("has_extension_points", serde_json::json!(false)),
            ("has_function_postconditions", serde_json::json!(false)),
            (
                "emdash_site_pages_base",
                serde_json::json!("apps/community-site/src/pages"),
            ),
            (
                "emdash_site_e2e_base",
                serde_json::json!("apps/community-site/e2e"),
            ),
            ("cargo_patch", serde_json::json!("")),
            ("extra_dependencies", serde_json::json!("")),
            ("cargo_workspace", serde_json::json!(false)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        assert_eq!(*obj, expected);
        assert!(
            !obj.contains_key("ux"),
            "`ux` must stay absent from the default serialized map (skip_serializing_if)"
        );
    }
}

/// An entity in the generation order with its graph schema_id and domain.
#[derive(Debug, Clone, serde::Serialize)]
pub struct GenerationEntry {
    pub schema_title: String,
    pub domain: String,
    pub pg_schema: String,
    pub is_cyclic: bool,
}

/// Configuration for the code generation pipeline.
///
/// Groups all the various config inputs so generator entry points
/// don't need 10+ positional arguments.
pub struct GeneratorOpts<'a> {
    pub db: &'a dyn GraphQuerier,
    pub config: &'a DomainConfig,
    pub output_dir: &'a Path,
    pub tera: &'a Tera,
    pub ui_overrides: &'a UiOverrideConfig,
    pub ui_domains: &'a UiDomainConfig,
    /// Root of the HR Open Standards schema tree.
    /// Pass an empty path for tests that don't need real codelist files.
    pub schema_base_dir: &'a Path,
    /// Path to the optional seed.toml config file for demo seed data.
    /// If `None` or the file doesn't exist, the generator falls back to
    /// hardcoded HR-specific demo data.
    pub seed_config: Option<&'a Path>,
    /// Override target dir for domain-types crate generators.
    /// `None` defaults to the main output directory.
    pub domain_types_base: Option<&'a Path>,
    /// Override target dir for hooks generators.
    pub hooks_base: Option<&'a Path>,
    /// Extension points config for integration infrastructure generators.
    pub ext_points: Option<&'a codegraph_ext_points::ExtensionPointsConfig>,
    /// Integration catalog manifests (issue #552). When present (and
    /// `ext_points` is set) the integration tables generator additionally
    /// emits `0010_integration_catalog_seed.sql` — the declarative
    /// replacement for hand-written `platform_integrations.catalog`
    /// bootstrap SQL.
    pub integration_manifests: Option<&'a codegraph_ext_points::IntegrationManifestSet>,
    /// Build profile plan controlling which generators to run.
    pub build_plan: Option<&'a crate::profile::BuildPlan>,
    /// The resolved profile name ("default" unless `--profile` overrides).
    /// Consumed by the ops manifest's `[workers]` plan so the harness
    /// regenerates the SAME profile that produced the tree.
    pub profile_name: &'a str,
    /// IFML framework targets (e.g. "svelte", "react").
    /// If empty, defaults to `["svelte"]` at dispatch.
    pub ifml_frameworks: Vec<String>,
    /// Optional IFML component mappings (`ifml-components.toml`). `None` or
    /// empty renders all components with the built-in templates.
    pub ifml_components: Option<&'a codegraph_config::IfmlComponentMappings>,
    /// Resolved ux-rules (issue #293): the built-in `ux-default` pack,
    /// optionally merged with a project `--ux-rules` file. `None` = flag
    /// off — generators keep their pre-#293 rendering byte-identical.
    pub ux_rules: Option<codegraph_config::UxRules>,
    /// Project-level config injected into all template contexts.
    pub project_config: Option<&'a ProjectConfig>,
    /// EmDash plugin packages config (plugins.toml), loaded by the CLI
    /// wrapper when the profile enables the `emdash_plugins` feature.
    /// `None` (or an empty map) disables the emdash generators.
    pub emdash_plugins: Option<crate::emdash::EmdashPluginsConfig>,
    /// Directory of the `domains.toml` config used for this run. Optional
    /// sibling configs (`reports.toml`) are discovered relative to this
    /// directory instead of the process current directory, so server
    /// composition no longer depends on the invoking shell's cwd.
    /// `None` falls back to the current directory (legacy behavior).
    pub domain_config_dir: Option<&'a Path>,
}
