use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::db::dialect::DatabaseTarget;
use crate::error::{Error, Result};
use crate::events::{EnvelopeVariant, EventsTransport};

use super::api_key_authz::ApiKeyAuthz;
use super::capabilities::{CapabilityRegistry, GeneratorKind};
use super::resolve::{
    IfmlFrameworkTarget, ResolvedProfile, ResolvedSection, default_framework_target,
};
use super::types::{
    CaseWorkflowsRuntime, DependencyStrategy, DeploymentTopology, PersistenceProvider,
};

// ── Build Plan ───────────────────────────────────────────────────────────────

/// Resolved execution plan for a profile.
///
/// Groups generator names by their [`GeneratorKind`] so the generator dispatch
/// in `run_generators_with_opts` can filter which generators to instantiate.
#[derive(Debug, Clone)]
pub struct BuildPlan {
    /// Entity generator names to run (per-entity, across all sections).
    pub entity_generators: Vec<String>,
    /// Domain generator names to run (per-domain, across all sections).
    pub domain_generators: Vec<String>,
    /// Global generator names to run (once, across all sections).
    pub global_generators: Vec<String>,
    /// Post-gen scripts collected from all sections, ordered alphabetically by section name.
    pub post_gen_scripts: Vec<(String, Vec<String>)>,
    /// IFML framework targets configured for this build.
    pub ifml_frameworks: Vec<IfmlFrameworkTarget>,
    /// Optional template pack directory override from the selected variant.
    pub template_pack_path: Option<PathBuf>,
    /// Database target dialect for SQL generation (default: Postgres).
    pub database_target: DatabaseTarget,
    /// Whether atproto generators are enabled (from `atproto_backend` feature).
    pub has_atproto: bool,
    /// AT Protocol tenancy mode: "shared_pds" or "per_org_pds".
    pub atproto_tenancy: String,
    /// Whether Fern SDK generation is enabled (from `fern_sdk` feature).
    pub has_fern: bool,
    /// Fern SDK languages to generate (from `fern_sdk_languages` feature, defaults to ["typescript"]).
    pub fern_sdk_languages: Vec<String>,
    /// Whether EmDash plugin generation is enabled (from `emdash_plugins` feature).
    pub has_emdash: bool,
    /// Persistence provider for entity/repository code generation (default: SeaOrm).
    pub persistence_provider: PersistenceProvider,
    /// DTO serde key casing for domain-types DTOs (default: "snake").
    /// "camel" emits `#[serde(rename_all = "camelCase")]` on create/update/response
    /// DTOs (community-os wire contract); "snake" leaves keys at the Rust field
    /// names (hr-specs wire contract).
    pub dto_key_casing: String,
    /// Deployment topology for the generated application (default: Monolith).
    pub deployment_topology: DeploymentTopology,
    /// How the generated app's Cargo.toml references codegraph crates
    /// (issue #347; default: `Rev` = the historical git+rev pins).
    /// `Path` emits ABSOLUTE `path` dependencies into the checkout that ran
    /// generation (`project.codegraph_path_root`), so the generated output
    /// carries build-machine paths and is only buildable on the generating
    /// machine (or wherever that checkout lives) — that is the documented
    /// cost of the flag, which exists for local development loops.
    pub dependency_strategy: DependencyStrategy,
    /// The wire envelope variant for the events plane (issue #609;
    /// default `Native` = the historical 11-key envelope). `CloudEvents`
    /// emits CloudEvents 1.0 structured JSON from the publish fns and the
    /// domain-event triggers, with the drains + webhook POST speaking both
    /// shapes. Unknown values are a hard configuration error.
    pub event_envelope: EnvelopeVariant,
    /// The DSL channel substrate (issue #543): pgmq (default) or Cloudflare
    /// Queues (workers topology only).
    pub events_transport: EventsTransport,
    /// API-key authorization modes (issue #635): `api_key_mode`,
    /// `unmodified_grants`, `session_kind_planes`. Default = today's
    /// bypass semantics, byte-identical. Unknown / reserved values are
    /// hard configuration errors.
    pub api_key_authz: ApiKeyAuthz,
    /// Generated consumer idempotency (issue #612): when true, the
    /// drain's dispatch path keys each delivery on (pgmq msg_id,
    /// consumer) through `platform.event_consumption` — an at-least-once
    /// redelivery runs the handler once. Default OFF = byte-identical.
    pub event_idempotency: bool,
    /// The generated identity + API-key admin routes (issue #993):
    /// `GET /api/{v}/auth/whoami` and `/api/{v}/api-keys`. Default ON;
    /// a profile opts out with `auth_api_routes = false`.
    pub auth_api_routes: bool,
    /// Pipelined request transactions (issue #1086): on the cornucopia
    /// plane the unit of work sends `BEGIN` with the RLS session bundle in
    /// one round trip, and independent reads (a child level of a nested GET,
    /// a decision op's read models) go out together. Default ON; a profile
    /// opts out with `db_pipelining = false` (every statement then waits for
    /// the previous one).
    pub db_pipelining: bool,
    /// Generated statement functions (issue #1091): on the cornucopia plane
    /// an operation reaches Postgres as one generated function call that
    /// installs the RLS session and does the whole read. Default OFF; a
    /// profile opts in with `db_statement_functions = true`.
    pub db_statement_functions: bool,
    /// Cloudflare Workflows case backend preview (issue #917, W3 #931):
    /// when true, a case hosted on `cloudflare.workflows` emits the
    /// TypeScript cases worker instead of the pending named refusal. Its
    /// engine is a stub until `cases-core` lands (#930, blocked on #936), so
    /// the flag defaults OFF.
    pub case_workflows_preview: bool,
    /// The edge case runtime (issue #971): `"compiled"` (default) compiles
    /// each case plan to native Workflow code; `"interpreted"` keeps the
    /// #917 cmmn-rs run loop. Unknown values are a configuration error.
    pub case_workflows_runtime: CaseWorkflowsRuntime,
    /// Event archive + replay substrate (issue #615): when true, the
    /// drain archives delivered envelopes into `platform.event_archive`
    /// (with a retention sweep) and the ops harness gains the replay
    /// verb. Default OFF — archiving doubles write volume, it must never
    /// silently turn on.
    pub event_archive: bool,
    /// Events producer planner (issue #820 slice a): when true, the
    /// pre-generation validation lowers `.ddd` op `emits` onto `.evt`
    /// payloads and HARD-fails unmatchable bindings (the
    /// `docs/events-producer.md` contract). Default OFF = zero
    /// diagnostics, byte-identical output.
    pub events_producer: bool,
    /// Namespace-aware module layout (issue #268): when true, schemas that
    /// carry a namespace emit under namespace-derived module paths
    /// (`cdm.base.datetime` → `cdm/base/datetime/...`) instead of the flat
    /// domain layout. Default OFF = byte-identical flat output.
    pub namespace_layout: bool,
    /// UX rules plane (issue #293): when true, the built-in `ux-default`
    /// pack resolves into `ProjectConfig.ux` for every template and
    /// generator. Default OFF = `ProjectConfig.ux` stays `None`,
    /// byte-identical output.
    pub ux_rules: bool,
    /// IFML test-side auth surface (issue #463): `ifml_e2e_auth` feature.
    pub ifml_e2e_auth: bool,
    /// IFML remote-functions data plane (issue #557): `ifml_remote_functions`
    /// feature — view loads/posts run through server-executed SvelteKit
    /// remote functions instead of client fetches.
    pub ifml_remote_functions: bool,
    /// Entity remote-functions data plane (issue #574 S2):
    /// `entity_remote_functions` feature — the entity plane's CRUD surface
    /// runs through server-executed `data.remote.ts` exports; the browser
    /// stores (`#lib/stores/*`) and the `PUBLIC_API_KEY` client plane
    /// retire. Default false = byte-identical.
    pub entity_remote_functions: bool,
    /// TanStack Form layer on the entity plane (issue #580): `entity_form`
    /// feature — the generated `{Entity}Form` component and its page
    /// wrappers render through `@tanstack/svelte-form` with a zod schema
    /// lowered from DTO required/optionality + #261 constraints. Default
    /// false = the hand-rolled form, byte-identical.
    pub entity_form: bool,
    /// TanStack Form layer on the IFML plane (issue #580):
    /// `ifml_tanstack_forms` feature — typed form components render
    /// `AppField`s with a zod schema lowered from the DSL validations +
    /// messages. Default false = the hand-rolled form, byte-identical.
    pub ifml_tanstack_forms: bool,
    /// Live-query plane (issue #574 S4c): `ui_live_queries` feature — the
    /// webhook delivery log + entity detail workflow state consume kit
    /// `query.live` streams (requires `entity_remote_functions`). Default
    /// false = byte-identical.
    pub ui_live_queries: bool,
    /// One testid vocabulary (issue #468 W3): `testid_module` feature —
    /// emits `ui/src/lib/testids.js` + `testids.d.ts` and switches the
    /// POM/spec templates to import it. Default false = byte-identical.
    pub testid_module: bool,
    /// Post-generation structural gates (issue #468): `structural_gates`
    /// feature — the run hard-fails on retired vocabulary in the emitted
    /// tree. Default false = zero behavior.
    pub structural_gates: bool,
    /// Canonical expression IR (issue #278): when true, IFML guards render
    /// from the persisted `expr_json` AST via the TypeScript lowering
    /// instead of raw source interpolation. Default OFF = byte-identical.
    pub expr_ir: bool,
    /// Public-operations consumer (issue #279): when true, schemas carrying
    /// `access = Public` whose entity config declares `public_operations`
    /// emit permissive `TO PUBLIC` RLS policies (`public_operations_rls`
    /// global generator) and mount their routes without the permission
    /// layers. Default OFF = byte-identical.
    pub public_operations_rls: bool,
    /// Feature flags from the profile (e.g., has_admin_cli, auth, etc.).
    pub features: toml::Table,
}

impl BuildPlan {
    /// Construct a build plan from a resolved profile and the capability registry.
    ///
    /// Returns an error if any generator name is unknown or if feature requirements
    /// are not met.
    pub fn from_profile(profile: &ResolvedProfile, registry: &CapabilityRegistry) -> Result<Self> {
        let expanded_sections =
            Self::expand_ifml_sections(&profile.sections, &profile.ifml_frameworks);

        let validation_profile = ResolvedProfile {
            sections: expanded_sections.clone(),
            ..profile.clone()
        };
        registry.validate_profile(&validation_profile)?;

        let mut entity_gens = Vec::new();
        let mut domain_gens = Vec::new();
        let mut global_gens = Vec::new();
        let mut post_gen_scripts = Vec::new();

        let mut section_names: Vec<&String> = expanded_sections.keys().collect();
        section_names.sort();
        for section_name in section_names {
            let section = &expanded_sections[section_name];
            if section.generators.is_empty() {
                continue;
            }
            for gen_name in &section.generators {
                // Issue #897: a retired generator still parses (old profiles
                // keep loading) but never joins the plan.
                if let Some(reason) = super::capabilities::retired_generator_reason(gen_name) {
                    eprintln!(
                        "warning: profile: generator \"{gen_name}\" in [{section_name}] is retired \
                         and will not run — {reason}. Remove it from the profile."
                    );
                    continue;
                }
                let cap = registry.get(gen_name).expect("already validated");
                match cap.kind {
                    GeneratorKind::Entity => {
                        if !entity_gens.contains(gen_name) {
                            entity_gens.push(gen_name.clone());
                        }
                    }
                    GeneratorKind::Domain => {
                        if !domain_gens.contains(gen_name) {
                            domain_gens.push(gen_name.clone());
                        }
                    }
                    GeneratorKind::Global => {
                        if !global_gens.contains(gen_name) {
                            global_gens.push(gen_name.clone());
                        }
                    }
                }
            }
            if !section.scripts.is_empty() {
                post_gen_scripts.push((section_name.clone(), section.scripts.clone()));
            }
        }

        // Parse database_target from features (default: Postgres)
        let database_target = profile
            .features
            .get("database_target")
            .and_then(|v| v.as_str())
            .map(DatabaseTarget::from_config)
            .unwrap_or_default();

        // Parse atproto features
        let has_atproto = profile
            .features
            .get("atproto_backend")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let atproto_tenancy = profile
            .features
            .get("atproto_tenancy")
            .and_then(|v| v.as_str())
            .unwrap_or("shared_pds")
            .to_string();

        // Parse fern sdk features
        let has_fern = profile
            .features
            .get("fern_sdk")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let fern_sdk_languages: Vec<String> = profile
            .features
            .get("fern_sdk_languages")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_else(|| vec!["typescript".to_string()]);

        // Parse emdash plugin feature
        let has_emdash = profile
            .features
            .get("emdash_plugins")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Parse persistence_provider from features (default: SeaOrm)
        let persistence_provider = profile
            .features
            .get("persistence_provider")
            .and_then(|v| v.as_str())
            .map(PersistenceProvider::from_config)
            .unwrap_or_default();

        // Parse deployment_topology from features (default: Monolith).
        // Unlike persistence_provider, unknown values are a hard error.
        let deployment_topology = match profile.features.get("deployment_topology") {
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::Config("feature \"deployment_topology\" must be a string".to_string())
                })?;
                DeploymentTopology::from_config(s)?
            }
            None => DeploymentTopology::default(),
        };

        // Parse dependency_strategy from features (issue #347; default: Rev
        // = byte-identical). Same strictness as deployment_topology: unknown
        // values are a hard error (a typo must not silently flip the emitted
        // dependency shape) and a non-string value is a parse error naming
        // the key.
        let dependency_strategy = match profile.features.get("dependency_strategy") {
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::Config("feature \"dependency_strategy\" must be a string".to_string())
                })?;
                DependencyStrategy::from_config(s)?
            }
            None => DependencyStrategy::default(),
        };

        // Parse event_envelope from features (issue #609; default: Native
        // = byte-identical). Same strictness as deployment_topology:
        // unknown values are a hard error and a non-string value is a
        // parse error naming the key.
        let event_envelope = match profile.features.get("event_envelope") {
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::Config("feature \"event_envelope\" must be a string".to_string())
                })?;
                EnvelopeVariant::from_config(s)?
            }
            None => EnvelopeVariant::default(),
        };

        // The DSL channel substrate (issue #543; default pgmq =
        // byte-identical). Strict like event_envelope.
        let events_transport = match profile.features.get("events_transport") {
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::Config("feature \"events_transport\" must be a string".to_string())
                })?;
                EventsTransport::from_config(s)?
            }
            None => EventsTransport::default(),
        };

        // API-key authorization modes (issue #635).
        let api_key_authz = ApiKeyAuthz::from_features(&profile.features)?;

        // Parse event_idempotency (issue #612) and event_archive (issue
        // #615) from features (default: false = byte-identical). Same
        // strictness as ux_rules: a non-bool value is a parse error
        // naming the key.
        let event_idempotency = match profile.features.get("event_idempotency") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"event_idempotency\" must be a boolean".to_string())
            })?,
            None => false,
        };
        let auth_api_routes = match profile.features.get("auth_api_routes") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"auth_api_routes\" must be a boolean".to_string())
            })?,
            None => true,
        };
        let db_pipelining = match profile.features.get("db_pipelining") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"db_pipelining\" must be a boolean".to_string())
            })?,
            None => true,
        };
        let db_statement_functions = match profile.features.get("db_statement_functions") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"db_statement_functions\" must be a boolean".to_string())
            })?,
            None => false,
        };
        let case_workflows_preview = match profile.features.get("case_workflows_preview") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"case_workflows_preview\" must be a boolean".to_string())
            })?,
            None => false,
        };
        let case_workflows_runtime = match profile.features.get("case_workflows_runtime") {
            Some(v) => CaseWorkflowsRuntime::from_config(v.as_str().ok_or_else(|| {
                Error::Config("feature \"case_workflows_runtime\" must be a string".to_string())
            })?)?,
            None => CaseWorkflowsRuntime::default(),
        };
        let event_archive = match profile.features.get("event_archive") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"event_archive\" must be a boolean".to_string())
            })?,
            None => false,
        };
        // Events producer planner (issue #820 slice a; default false =
        // byte-identical). Strict like the other booleans: a non-bool value
        // is a parse error naming the key.
        let events_producer = match profile.features.get("events_producer") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"events_producer\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Cloudflare Queues are a Workers binding (issue #543): there is no
        // Cloudflare Queue outside a Worker, and the consumption shape is the
        // worker's `#[event(queue)]` entry point.
        if events_transport == EventsTransport::CloudflareQueues {
            if deployment_topology != DeploymentTopology::Workers {
                return Err(Error::Config(
                    "events_transport = \"cloudflare_queues\" requires \
                     deployment_topology = \"workers\" (a Cloudflare Queue is a Worker \
                     binding)"
                        .to_string(),
                ));
            }
            // Both key on the pgmq `msg_id` the drain reads — a Cloudflare
            // Queue message has none. A recorded v1 deferral, never a silent
            // no-op.
            for (flag, on) in [
                ("event_idempotency", event_idempotency),
                ("event_archive", event_archive),
            ] {
                if on {
                    return Err(Error::Config(format!(
                        "events_transport = \"cloudflare_queues\" does not support \
                         {flag} = true yet: the ledger keys on the pgmq message id, which a \
                         Cloudflare Queue message does not carry"
                    )));
                }
            }
        }

        // Topology × provider rule: the workers scaffold emits per-domain
        // Cloudflare Worker crates whose wasm32 slice cannot link SeaORM
        // (sqlx/mio do not compile to wasm32-unknown-unknown). Cornucopia is
        // the only supported persistence provider for workers topology.
        if deployment_topology == DeploymentTopology::Workers
            && persistence_provider != PersistenceProvider::Cornucopia
        {
            return Err(Error::Config(format!(
                "workers topology requires the cornucopia persistence provider \
                 (deployment_topology = \"workers\" with persistence_provider = \
                 \"{}\" is not supported)",
                persistence_provider.as_str()
            )));
        }

        // Hooks × topology (issue #509): the #502 refusal is RETIRED — the
        // lifecycle-hooks surface is persistence-agnostic since the
        // context types moved to `generated::types` (erased HookTx /
        // HookConnSource handles, adapters in the app crate's
        // `hook_adapters` module). Transactional hooks run on the open
        // transaction on both providers (Abort ⇒ rollback preserved) and
        // post-commit hooks fire from the wasm32 worker slice through the
        // cornucopia ClientSource.

        // Parse dto_key_casing from features (default: "snake").
        // Unknown values fall back to "snake" — worst case the wire keys
        // stay at the Rust field names (the historical contract).
        let dto_key_casing = match profile.features.get("dto_key_casing") {
            Some(v) => match v.as_str() {
                Some("camel") => "camel".to_string(),
                _ => "snake".to_string(),
            },
            None => "snake".to_string(),
        };

        // Parse namespace_layout from features (default: false = flat).
        let namespace_layout = profile
            .features
            .get("namespace_layout")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Parse ux_rules from features (default: false = byte-identical).
        // Unlike namespace_layout's lenient swallow, a non-bool value is a
        // parse error naming the key (the flag gates an output plane, so a
        // typo'd `ux_rules = "yes"` must not silently disable it).
        let ux_rules = match profile.features.get("ux_rules") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"ux_rules\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Parse expr_ir from features (issue #278; default: false).
        let expr_ir = profile
            .features
            .get("expr_ir")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Parse ifml_e2e_auth from features (issue #463; default: false).
        let ifml_e2e_auth = profile
            .features
            .get("ifml_e2e_auth")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Parse ifml_remote_functions from features (issue #557; default:
        // false). Like ux_rules, a non-bool value is a parse error naming
        // the key — the flag gates an output plane, so a typo'd
        // `ifml_remote_functions = "yes"` must not silently disable it.
        let ifml_remote_functions = match profile.features.get("ifml_remote_functions") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"ifml_remote_functions\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Parse entity_remote_functions from features (issue #574 S2;
        // default: false). Same non-bool-is-an-error rule as the IFML flag.
        let entity_remote_functions = match profile.features.get("entity_remote_functions") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"entity_remote_functions\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Parse entity_form from features (issue #580; default: false).
        // Same non-bool-is-an-error rule: the flag gates an output plane.
        let entity_form = match profile.features.get("entity_form") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"entity_form\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Parse ui_live_queries from features (issue #574 S4c; default:
        // false). Same non-bool-is-an-error rule. The live-query plane
        // also requires entity_remote_functions (the streams ride the
        // remote modules); emission gates on BOTH.
        let ui_live_queries = match profile.features.get("ui_live_queries") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"ui_live_queries\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Parse ifml_tanstack_forms from features (issue #580; default:
        // false). Same non-bool-is-an-error rule.
        let ifml_tanstack_forms = match profile.features.get("ifml_tanstack_forms") {
            Some(v) => v.as_bool().ok_or_else(|| {
                Error::Config("feature \"ifml_tanstack_forms\" must be a boolean".to_string())
            })?,
            None => false,
        };

        // Parse testid_module from features (issue #468 W3; default: false).
        let testid_module = profile
            .features
            .get("testid_module")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Parse structural_gates from features (issue #468; default: false).
        let structural_gates = profile
            .features
            .get("structural_gates")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Parse public_operations_rls from features (issue #279; default: false).
        let public_operations_rls = profile
            .features
            .get("public_operations_rls")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Ok(BuildPlan {
            entity_generators: entity_gens,
            domain_generators: domain_gens,
            global_generators: global_gens,
            post_gen_scripts,
            ifml_frameworks: profile.ifml_frameworks.clone(),
            template_pack_path: profile.template_pack_path.clone(),
            database_target,
            has_atproto,
            atproto_tenancy,
            has_fern,
            fern_sdk_languages,
            has_emdash,
            persistence_provider,
            dto_key_casing,
            deployment_topology,
            dependency_strategy,
            event_envelope,
            events_transport,
            api_key_authz,
            event_idempotency,
            auth_api_routes,
            db_pipelining,
            db_statement_functions,
            case_workflows_preview,
            case_workflows_runtime,
            event_archive,
            events_producer,
            namespace_layout,
            ux_rules,
            expr_ir,
            ifml_e2e_auth,
            ifml_remote_functions,
            entity_remote_functions,
            entity_form,
            ui_live_queries,
            ifml_tanstack_forms,
            testid_module,
            structural_gates,
            public_operations_rls,
            features: profile.features.clone(),
        })
    }

    /// Construct a minimal IFML-only build plan for the given frameworks.
    ///
    /// Used by the `ifml_generate` driver when no profiles.toml is provided
    /// (or when the provided profile does not declare per-framework IFML
    /// generators). Each framework gets `ifml_skeleton_{fw}`, `ifml_route_{fw}`,
    /// `ifml_navigation_{fw}`, and `ifml_e2e_test_{fw}` in the global
    /// generator list, the `ifml_backend` + `framework_{fw}` features, and a
    /// default `IfmlFrameworkTarget`. Unknown framework names are rejected
    /// against the capability registry.
    pub fn ifml_only(frameworks: &[String]) -> Result<Self> {
        let registry = CapabilityRegistry::new();
        let mut features = toml::Table::new();
        features.insert("ifml_backend".to_string(), toml::Value::Boolean(true));
        let mut global_generators = Vec::new();
        let mut ifml_frameworks = Vec::new();
        for fw in frameworks {
            let route_name = format!("ifml_route_{fw}");
            if registry.get(&route_name).is_none() {
                return Err(Error::Config(format!(
                    "unknown IFML framework \"{fw}\"; known frameworks: \
                     svelte, react, vue, flutter, swiftui"
                )));
            }
            features.insert(format!("framework_{fw}"), toml::Value::Boolean(true));
            global_generators.push(format!("ifml_skeleton_{fw}"));
            global_generators.push(route_name);
            global_generators.push(format!("ifml_navigation_{fw}"));
            global_generators.push(format!("ifml_e2e_test_{fw}"));
            ifml_frameworks.push(IfmlFrameworkTarget {
                name: fw.clone(),
                output: None,
                target: default_framework_target(),
            });
        }
        Ok(BuildPlan {
            entity_generators: Vec::new(),
            domain_generators: Vec::new(),
            global_generators,
            post_gen_scripts: Vec::new(),
            ifml_frameworks,
            template_pack_path: None,
            database_target: DatabaseTarget::default(),
            has_atproto: false,
            atproto_tenancy: "shared_pds".to_string(),
            has_fern: false,
            fern_sdk_languages: vec!["typescript".to_string()],
            has_emdash: false,
            persistence_provider: PersistenceProvider::default(),
            dto_key_casing: "snake".to_string(),
            deployment_topology: DeploymentTopology::default(),
            dependency_strategy: DependencyStrategy::default(),
            event_envelope: EnvelopeVariant::default(),
            events_transport: EventsTransport::default(),
            api_key_authz: ApiKeyAuthz::default(),
            event_idempotency: false,
            auth_api_routes: true,
            db_pipelining: true,
            db_statement_functions: false,
            case_workflows_preview: false,
            case_workflows_runtime: CaseWorkflowsRuntime::default(),
            event_archive: false,
            events_producer: false,
            namespace_layout: false,
            ux_rules: false,
            expr_ir: false,
            ifml_e2e_auth: false,
            ifml_remote_functions: false,
            entity_remote_functions: false,
            entity_form: false,
            ui_live_queries: false,
            ifml_tanstack_forms: false,
            testid_module: false,
            structural_gates: false,
            public_operations_rls: false,
            features,
        })
    }

    /// Expand IFML generators in sections based on configured frameworks.
    ///
    /// When `ifml_frameworks` is non-empty, each `ifml_route` generator is
    /// replaced with `ifml_route_{framework}` for every configured framework,
    /// and similarly for `ifml_skeleton`, `ifml_navigation`, and
    /// `ifml_e2e_test`. If no frameworks are configured, sections are
    /// returned unchanged (backward compatible).
    fn expand_ifml_sections(
        sections: &HashMap<String, ResolvedSection>,
        ifml_frameworks: &[IfmlFrameworkTarget],
    ) -> HashMap<String, ResolvedSection> {
        if ifml_frameworks.is_empty() {
            return sections.clone();
        }

        sections
            .iter()
            .map(|(name, section)| {
                let generators: Vec<String> = section
                    .generators
                    .iter()
                    .flat_map(|generator| match generator.as_str() {
                        "ifml_skeleton" | "ifml_route" | "ifml_navigation" | "ifml_e2e_test" => {
                            ifml_frameworks
                                .iter()
                                .map(|fw| format!("{}_{}", generator, fw.name))
                                .collect::<Vec<_>>()
                        }
                        _ => vec![generator.clone()],
                    })
                    .collect();

                (
                    name.clone(),
                    ResolvedSection {
                        generators,
                        ..section.clone()
                    },
                )
            })
            .collect()
    }

    /// Returns true if the named entity generator is in the plan.
    ///
    /// Names compare with `-` and `_` treated as equal (issue #859): profiles
    /// list some generators hyphenated (`playwright-entity`) while the run
    /// path asks for the underscored form, and a verbatim comparison silently
    /// dropped every hyphenated generator from profile runs.
    pub fn has_entity_gen(&self, name: &str) -> bool {
        self.entity_generators
            .iter()
            .any(|g| same_generator(g, name))
    }

    /// Returns true if the named domain generator is in the plan.
    pub fn has_domain_gen(&self, name: &str) -> bool {
        self.domain_generators
            .iter()
            .any(|g| same_generator(g, name))
    }

    /// Returns true if the named global generator is in the plan.
    pub fn has_global_gen(&self, name: &str) -> bool {
        self.global_generators
            .iter()
            .any(|g| same_generator(g, name))
    }

    /// Returns the database target dialect for this build plan.
    pub fn database_target(&self) -> DatabaseTarget {
        self.database_target
    }

    /// Returns the persistence provider for this build plan.
    pub fn persistence_provider(&self) -> PersistenceProvider {
        self.persistence_provider
    }

    /// Returns the deployment topology for this build plan.
    pub fn deployment_topology(&self) -> DeploymentTopology {
        self.deployment_topology
    }

    /// Returns the IFML framework targets configured for this build plan.
    pub fn ifml_framework_targets(&self) -> Vec<&IfmlFrameworkTarget> {
        self.ifml_frameworks.iter().collect()
    }

    /// Returns the template override directories for template resolution.
    ///
    /// When the profile variant specifies a `template_pack`, the resolved
    /// directory is returned so generators can look there first for overrides.
    pub fn template_override_dirs(&self) -> Vec<&Path> {
        self.template_pack_path
            .iter()
            .map(|p| p.as_path())
            .collect()
    }
}

/// Whether two generator names denote the same generator: `-` and `_` are
/// interchangeable (issue #859).
pub(crate) fn same_generator(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(x, y)| x == y || (matches!(x, b'-' | b'_') && matches!(y, b'-' | b'_')))
}
