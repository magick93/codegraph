//! Workers-topology scaffold generator.
//!
//! Emits, for every domain that owns entities in the generation order, a
//! self-contained Cloudflare Worker crate under `workers/{domain}/`
//! (Cargo.toml, native `main.rs`, wasm `worker.rs` + `lib.rs`, per-domain
//! `app_state.rs`, standalone `error.rs`, worker-mode auth middleware, and a
//! wrangler.toml), plus a shared workspace manifest and a thin gateway worker
//! crate under `workers/gateway/` that fans `/api/v1/{domain}/*` out to the
//! per-domain workers over Cloudflare service bindings.
//!
//! The monolith scaffold (`ScaffoldGenerator`) is gated off in Workers
//! topology, so this generator owns everything under `workers/`. It reuses the
//! exact same domain grouping as the monolith scaffold
//! ([`build_scaffold_domains`](super::generator::build_scaffold_domains)).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DeployComponentNode, DeployConnectionNode, DeployModelGraph};
use serde::Serialize;

use crate::error::Result;
use crate::render_template_with_project;
use crate::scaffold::generator::{
    ScaffoldDomain, ScaffoldEntity, build_scaffold_domains, resolve_path,
};
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use crate::{GenerationEntry, ProjectConfig};
use codegraph_config::DomainConfig;

/// Conventional default worker name for a domain: `{app_name}-{domain}`.
pub fn default_worker_name(app_name: &str, domain: &str) -> String {
    format!("{app_name}-{domain}")
}

/// Conventional service-binding name for a domain: uppercase, hyphens as
/// underscores (matches the binding strings used in code and wrangler.toml).
pub fn worker_binding_name(domain: &str) -> String {
    domain.replace('-', "_").to_ascii_uppercase()
}

/// Resolved deployed worker name for `domain`: the explicit `worker_name`
/// from config, or the `{app_name}-{domain}` convention.
pub(crate) fn resolved_worker_name(app_name: &str, config: &DomainConfig, domain: &str) -> String {
    config
        .domains
        .get(domain)
        .map(|e| e.worker_name_or(&default_worker_name(app_name, domain)))
        .unwrap_or_else(|| default_worker_name(app_name, domain))
}

/// The Workers-relevant projection of the ingested `.deploy` model(s): the
/// application deployed through the first `cloudflareWorkers` profile,
/// reduced to its components and `connects` edges.
///
/// When a shape exists it — not `domains.toml` `depends_on` — decides the
/// topology wiring: a component named like a domain (kind `api`/`worker`)
/// represents that domain's worker and its outgoing `connects` edges become
/// the domain's service bindings, and a `gateway` component's edges decide
/// which domains the gateway binds. Without a shape (no deploy file, or no
/// CloudflareWorkers deployment in it) the scaffold keeps the purely
/// config-derived behavior.
#[derive(Debug, Clone)]
pub struct DeployShape {
    /// Components of the deployed application, in declaration order.
    pub components: Vec<DeployComponentNode>,
    /// `connects` edges of the deployed application, in declaration order.
    pub connections: Vec<DeployConnectionNode>,
}

impl DeployShape {
    /// Resolve the shape from the ingested models: the first model carrying
    /// a `cloudflareWorkers` profile, that profile's first deployment, and
    /// that deployment's application. Profile/deployment/application
    /// references are intra-file names, so all three resolve within the same
    /// model (models arrive in `source_path` order). `None` when no model
    /// completes the profile → deployment → application chain, which the
    /// scaffold treats exactly as "no deploy file".
    pub fn from_models(models: &[DeployModelGraph]) -> Option<Self> {
        models.iter().find_map(|model| {
            let profile = model
                .profiles
                .iter()
                .find(|p| p.target == "cloudflareWorkers")?;
            let deployment = model
                .deployments
                .iter()
                .find(|d| d.profile == profile.name)?;
            let application = model
                .applications
                .iter()
                .find(|a| a.name == deployment.application)?;
            Some(Self {
                components: application.components.clone(),
                connections: application.connections.clone(),
            })
        })
    }

    /// Whether the application declares the conventional shared entry
    /// point: an `api` component named `gateway`. Its `connects` edges then
    /// decide which domains the gateway wrangler binds (vs bind-all when
    /// absent).
    fn has_gateway(&self) -> bool {
        self.components
            .iter()
            .any(|c| c.kind == "api" && c.name == "gateway")
    }
}

/// Path from a worker crate dir (`{output}/workers/{domain}/`) to a shared
/// crate whose base path is absolute or declared relative to the process
/// CWD (repo root) — e.g. the hand-written hooks-api crate lives in the
/// consuming repo, outside the generated output. Empty bases (disabled
/// crates) yield an empty path.
fn worker_crate_path(base: &str, abs_output: &Path, domain: &str) -> String {
    if base.is_empty() {
        return String::new();
    }
    let base_path = Path::new(base);
    let abs_base = if base_path.is_absolute() {
        base_path.to_path_buf()
    } else {
        std::env::current_dir()
            .expect("current_dir should be accessible")
            .join(base_path)
    };
    let worker_dir = abs_output.join("workers").join(domain);
    pathdiff::diff_paths(&abs_base, &worker_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Path from a worker crate dir to a shared crate whose base is
/// output-anchored (`{output}/{base}`) — the domain-types crate is
/// scaffolded inside the output, and the monolith root Cargo.toml renders
/// the same base manifest-relative. Empty bases yield an empty path.
fn output_crate_path(base: &str, abs_output: &Path, domain: &str) -> String {
    if base.is_empty() {
        return String::new();
    }
    let base_path = Path::new(base);
    let abs_base = if base_path.is_absolute() {
        base_path.to_path_buf()
    } else {
        abs_output.join(base_path)
    };
    let worker_dir = abs_output.join("workers").join(domain);
    pathdiff::diff_paths(&abs_base, &worker_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether any entity in a domain's config declares a workflow with SLA timers.
/// The service binding that serves `/api/{v}/webhooks/*` behind the gateway
/// (issue #1076): the first gateway-bound domain with webhooks enabled. A
/// domain literally named `webhooks` owns that path itself.
pub fn webhook_host_binding(domains: &[WorkerDomain]) -> Option<String> {
    if domains.iter().any(|d| d.name == "webhooks") {
        return None;
    }
    domains
        .iter()
        .find(|d| d.has_webhooks && d.in_gateway)
        .map(|d| d.binding.clone())
}

fn domain_has_workflow_timers(entry: &codegraph_config::DomainEntry) -> bool {
    entry
        .entity_config
        .values()
        .any(|ec| ec.workflow.as_ref().is_some_and(|wf| !wf.timers.is_empty()))
}

/// The folded queue-level delivery facts a worker's drain lowers (pherolang
/// #31's delivery model): present on the `WorkerDomain` context ONLY when
/// the model declared a non-default policy — absent (`null` in the Tera
/// context) keeps the template's hardcoded today-constants, byte-identical.
#[derive(Debug, Serialize)]
pub struct WorkerEvtDelivery {
    /// The `pgmq.read` visibility timeout seconds.
    pub vt_secs: u64,
    /// At-most-once disposition: the drain deletes messages whose
    /// consumer dispatches failed.
    pub drop_on_failure: bool,
}

/// A Cloudflare service binding declared by a domain worker.
#[derive(Debug, Serialize)]
pub struct WorkerServiceBinding {
    pub domain: String,
    /// Uppercase binding name used in `env.service(...)` calls and wrangler.
    pub binding: String,
    /// The target Worker's deployed name (its resolved `worker_name`).
    pub service_name: String,
}

/// One domain worker's scaffold context.
#[derive(Debug, Serialize)]
pub struct WorkerDomain {
    pub name: String,
    /// `compatibility_date` (`[workers] compatibility_date`, crewbase#111).
    pub compatibility_date: String,
    /// `[observability] head_sampling_rate` (`[workers] head_sampling_rate`).
    pub head_sampling_rate: f64,
    /// The rendered `[env.*]` deploy sections (`[workers.environments]`,
    /// crewbase#111); empty without environments.
    pub env_sections: String,
    pub label: String,
    pub postgres_schema: String,
    pub entities: Vec<ScaffoldEntity>,
    /// Deployed Cloudflare Worker name (`worker_name` or the convention).
    pub worker_name: String,
    /// Cargo `[lib]` name (valid identifier, snake_case of `worker_name`).
    pub worker_lib_name: String,
    /// This worker's own service-binding name (uppercase domain).
    pub binding: String,
    pub custom_domain: Option<String>,
    /// Service bindings this worker declares (explicit or `depends_on`).
    pub service_bindings: Vec<WorkerServiceBinding>,
    pub hyperdrive_binding: String,
    pub cron_triggers: Vec<String>,
    /// Whether any workflow entity in this domain declares SLA timers — the
    /// worker then emits a `#[event(scheduled)]` timer sweep and (unless the
    /// domain already lists crons) a default `*/1 * * * *` trigger.
    pub has_workflow_timers: bool,
    /// Whether webhooks are enabled for this domain (per-domain `webhooks`
    /// config key). When true the worker compiles and serves the webhook
    /// endpoint/subscription API, emits a cron drain handler, and declares a
    /// Cloudflare Queues producer + consumer for delivery jobs.
    pub has_webhooks: bool,
    /// Org roles that may administer webhooks (issue #1076): the shared
    /// `authz::admin_roles` floor the monolith's webhook API uses too.
    pub webhook_admin_roles: Vec<String>,
    /// Whether any machine IR names a guard (issue #816): the AppState's
    /// workflow service registers the generated machines module's
    /// `DefaultMachineGuards` (`with_guards`).
    pub has_machine_guards: bool,
    /// Resolved Cloudflare Queue name for webhook delivery jobs.
    pub queue_name: String,
    /// Resolved Cloudflare Queue binding name (used in `env.queue(binding)`
    /// and the wrangler queue config).
    pub queue_binding: String,
    /// Max delivery attempts before an endpoint is auto-deactivated.
    pub queue_max_retries: u32,
    /// Whether the gateway worker declares a `[[services]]` binding for this
    /// domain: always true without a deploy model (bind-all); with an `api`
    /// `gateway` component in the deploy model, only domains receiving a
    /// `connects gateway -> <component>` edge are bound.
    pub in_gateway: bool,
    /// Optional Cloudflare Queues consumer max_concurrency.
    pub queue_max_concurrency: Option<u32>,
    /// Whether Workers native observability is enabled for this domain
    /// (per-domain `observability` config key). When true the worker's
    /// wrangler.toml emits an `[observability]` block, the wasm entry installs
    /// a console panic hook + tracing subscriber, and the metrics middleware
    /// emits a structured per-request console log.
    pub observability: bool,
    /// Cloudflare observability destinations (OTel export) for this worker's
    /// logs and traces (per-domain `observability_destinations`, issue #960).
    pub observability_destinations: Vec<String>,
    /// Path to the domain-types crate relative to this worker's crate dir.
    pub domain_types_path: String,
    /// Path to the hooks-api crate relative to this worker's crate dir
    /// (empty when hooks are disabled).
    pub hooks_api_path: String,
    /// Whether this worker owns at least one event queue (issue #505): its
    /// own domain trigger queue and/or channel queues assigned by the event
    /// placement. Gates the `events` module, the scheduled drain, and the
    /// typed-dispatch delete condition.
    pub has_events: bool,
    /// Whether the worker calls generated write functions (issue #1091,
    /// `db_statement_functions`): a write must not run through the cached
    /// Hyperdrive binding, so the worker carries the cache-disabled one.
    pub fresh_writes: bool,
    /// Whether the auth middleware reads through the cache-disabled binding
    /// (issue #1106): the API-key check, the JWT org/role lookup and the
    /// usage log must not be answered from the Hyperdrive query cache, so
    /// every cornucopia worker carries it.
    pub fresh_auth: bool,
    /// Whether this domain's service ops invoke a `.dmn` decision service
    /// (issue #671): gates the `phero-ir`/`phero-backend-dmn` dependencies
    /// the generated `src/domain/<domain>/decisions.rs` evaluates through.
    /// Set by the generator once the graph is read.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub has_decisions: bool,
    /// Channel queues the event placement assigned to this worker beyond
    /// its own trigger queue (the extra dispatch-cycle drain targets, as
    /// channel names — `events_{name}` is derived at both ends).
    pub extra_event_queues: Vec<String>,
    /// Every Cloudflare-Queues-bound DSL channel (issue #543): an
    /// events-bearing worker publishes on all of them (wrangler producers).
    pub cf_event_producers: Vec<CfEventQueue>,
    /// The Cloudflare queues THIS worker consumes (issue #543): the event
    /// placement's one owner per queue (wrangler consumers + the
    /// `#[event(queue)]` dispatch branch).
    pub cf_event_consumers: Vec<CfEventQueue>,
    /// Whether this domain's worker carries the push-integration dispatcher
    /// (issue #553): the domain has at least one push-covered entity, i.e.
    /// the generator emits `src/integration_dispatch.rs` into THIS crate.
    /// Gates the module declaration (lib + main), the AppState dispatcher
    /// field/construction, and the command-plane dispatcher param — the
    /// per-domain half of the project-level `has_extension_points` flag
    /// (mirrors `has_webhooks`).
    pub has_integration_dispatch: bool,
    /// Media storage with provider `r2` on this domain (issue #625 PR-C):
    /// the wrangler config gains the `[[r2_buckets]]` block (binding +
    /// bucket). The adapter's env-credentialed S3 path is topology-shared;
    /// the binding is the workers-native PUT path (the worker AppState
    /// runtime wiring is the recorded deferral). Absent for supabase/no-
    /// media domains — byte-identical wrangler.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_r2: Option<WorkerMediaR2>,
    /// The folded queue-level delivery facts (pherolang #31's delivery
    /// model), when the model declared a non-default policy; `None` keeps
    /// the drain template's hardcoded constants (byte-identical).
    pub evt_delivery: Option<WorkerEvtDelivery>,
    /// The Cloudflare Queue carrying this domain's background operations
    /// (issue #1115, `run = "background"`): the job module, the consumer
    /// branch and the re-send sweep. `None` without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_queue: Option<String>,
    /// The binding both ends use ([`super::operation_jobs::QUEUE_BINDING`]).
    pub operation_queue_binding: &'static str,
}

impl WorkerDomain {
    /// Whether the worker drains webhooks or events, whose reads must bypass
    /// the Hyperdrive query cache (issue #1082), calls a generated write
    /// function, which must not be answered from it (issue #1091), or
    /// authenticates through the database (issue #1106).
    pub fn needs_fresh_reads(&self) -> bool {
        self.has_webhooks || self.has_events || self.fresh_writes || self.fresh_auth
    }

    /// The cache-disabled Hyperdrive binding those drains read through.
    pub fn hyperdrive_nocache_binding(&self) -> String {
        format!("{}_NOCACHE", self.hyperdrive_binding)
    }
}

/// The `[[r2_buckets]]` wrangler facts for one media domain.
#[derive(Debug, Clone, Serialize)]
pub struct WorkerMediaR2 {
    /// The `[[r2_buckets]]` binding name (the config's `media.r2.binding`).
    pub binding: String,
    /// The bucket name (the config's `media.bucket`).
    pub bucket: String,
}

/// Context for the workers scaffold templates.
#[derive(Debug, Serialize)]
pub struct WorkerScaffoldContext {
    pub app_name: String,
    pub gateway_name: String,
    pub gateway_lib_name: String,
    pub domains: Vec<WorkerDomain>,
    /// Path to the codegraph-workflow crate relative to the output root
    /// (empty → git+rev dependency).
    pub codegraph_workflow_path: String,
    /// Path to the codegraph-type-contracts crate relative to the output
    /// root (empty → git+rev dependency).
    pub type_contracts_path: String,
    /// Whether the gateway worker emits an `[observability]` block. Derived
    /// from the domains: true when any domain enables observability (the
    /// gateway is the shared entry point, so its logs are useful then too).
    pub gateway_observability: bool,
    /// Observability destinations of the gateway: every destination any
    /// observability-enabled domain names, in first-seen order.
    pub gateway_observability_destinations: Vec<String>,
    /// The cases worker's deployed name when the cases are hosted on
    /// Cloudflare Workflows (issue #917): the gateway binds it as `CASES`, so
    /// `/api/{v}/cases/*` forwards there. `None` = no binding (byte-identical).
    pub cases_worker: Option<String>,
    /// The service binding the gateway forwards `/api/{v}/webhooks/*` to
    /// (issue #1076): the first gateway-bound domain with `webhooks = true`.
    /// `None` (no webhook domain, or a domain itself named `webhooks`) keeps
    /// the gateway byte-identical.
    pub webhook_host_binding: Option<String>,
    /// The gateway's `compatibility_date` (`[workers] compatibility_date`).
    pub compatibility_date: String,
    /// The gateway's `[observability] head_sampling_rate`.
    pub head_sampling_rate: f64,
    /// The gateway's rendered `[env.*]` deploy sections (crewbase#111).
    pub gateway_env_sections: String,
    /// The gateway carries its DB-backed platform surface: the
    /// `PLATFORM_DB` binding, the cornucopia client, the shared auth
    /// middleware and a lean AppState (`ProjectConfig::gateway_hosts_platform`).
    pub gateway_platform: bool,
    /// The gateway serves `/auth/*` and `/api-keys` itself (issue #1094).
    pub gateway_auth_routes: bool,
}

/// One Cloudflare-Queues-bound event channel as a worker sees it (issue
/// #543).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CfEventQueue {
    /// The DSL channel name.
    pub channel: String,
    /// The wrangler queue binding.
    pub binding: String,
    /// The Cloudflare queue name.
    pub queue_name: String,
    /// Delivery attempts before the queue dead-letters the message.
    pub max_retries: u32,
}

/// Attach the Cloudflare queue facts (issue #543) to every events-bearing
/// worker: all CF channels as producers, the placed ones as consumers.
pub fn attach_cf_event_queues(
    domains: &mut [WorkerDomain],
    arch: &crate::events::EventArchitecture,
    placement: Option<&crate::events::placement::EventPlacement>,
) {
    let max_retries = crate::events::DeliveryPolicy::at_least_once_default().max_retries;
    let all: Vec<CfEventQueue> = arch
        .cf_channels()
        .map(|(channel, cf)| CfEventQueue {
            channel: channel.name.clone(),
            binding: cf.binding.clone(),
            queue_name: cf.queue_name.clone(),
            max_retries,
        })
        .collect();
    if all.is_empty() {
        return;
    }
    let Some(placement) = placement else {
        return;
    };
    for domain in domains.iter_mut() {
        if !domain.has_events {
            continue;
        }
        domain.cf_event_producers = all.clone();
        let consumed = placement.cf_queues_for(&domain.name);
        domain.cf_event_consumers = all
            .iter()
            .filter(|queue| consumed.contains(&queue.channel))
            .cloned()
            .collect();
    }
}

/// Build the per-domain worker contexts from the shared scaffold domains.
///
/// Resolves worker names, service bindings, hyperdrive bindings, cron
/// triggers and custom domains from the domain config. When `deploy` carries
/// a shape, a domain whose deploy component (kind `api`/`worker`, name ==
/// domain) exists gets its service bindings from that component's
/// `connects` edges — explicit `service_bindings` in config still win, and
/// domains without a matching component keep the `depends_on` fallback. The
/// shape's `gateway` component similarly narrows the gateway's
/// `[[services]]` set (`in_gateway`); without a shape the gateway binds all
/// domains. `domain_types_path` is filled in later (it depends on the
/// absolute output dir), so it starts empty here.
#[allow(clippy::too_many_arguments)]
pub fn build_worker_domains(
    app_name: &str,
    config: &DomainConfig,
    scaffold_domains: Vec<ScaffoldDomain>,
    deploy: Option<&DeployShape>,
    placement: Option<&crate::events::placement::EventPlacement>,
    push_covered_domains: &HashSet<String>,
    drain: crate::events::DrainDelivery,
    has_machine_guards: bool,
) -> Vec<WorkerDomain> {
    let domain_names: HashSet<String> = scaffold_domains.iter().map(|d| d.name.clone()).collect();
    // A component represents a domain's worker when its name equals a
    // scaffold domain and its kind maps to a worker runtime. Edges to any
    // other component (gateway, database, ...) carry no service binding.
    let is_worker_component = |name: &str| {
        deploy.is_some_and(|s| {
            s.components.iter().any(|c| {
                c.name == name
                    && (c.kind == "api" || c.kind == "worker")
                    && domain_names.contains(&c.name)
            })
        })
    };
    // With a gateway component, only domains receiving a
    // `connects gateway -> <component>` edge stay bound; without one the
    // gateway keeps binding every domain.
    let gateway_bound: Option<HashSet<String>> = deploy.filter(|s| s.has_gateway()).map(|s| {
        s.connections
            .iter()
            .filter(|e| e.from == "gateway" && is_worker_component(&e.to))
            .map(|e| e.to.clone())
            .collect()
    });
    scaffold_domains
        .into_iter()
        .map(|d| {
            let entry = config.domains.get(&d.name);
            let worker_name = entry
                .map(|e| e.worker_name_or(&default_worker_name(app_name, &d.name)))
                .unwrap_or_else(|| default_worker_name(app_name, &d.name));
            // Binding precedence: explicit config `service_bindings` > the
            // deploy model's `connects` edges (when the domain has a
            // component) > the `depends_on` fallback.
            let service_bindings =
                if let Some(configured) = entry.and_then(|e| e.service_bindings.as_ref()) {
                    configured
                        .iter()
                        .map(|dep| WorkerServiceBinding {
                            domain: dep.clone(),
                            binding: worker_binding_name(dep),
                            service_name: resolved_worker_name(app_name, config, dep),
                        })
                        .collect::<Vec<_>>()
                } else if let Some(shape) = deploy.filter(|_| is_worker_component(&d.name)) {
                    shape
                        .connections
                        .iter()
                        .filter(|e| e.from == d.name && is_worker_component(&e.to))
                        .map(|e| WorkerServiceBinding {
                            domain: e.to.clone(),
                            binding: worker_binding_name(&e.to),
                            service_name: resolved_worker_name(app_name, config, &e.to),
                        })
                        .collect()
                } else {
                    entry
                        .map(|e| e.service_bindings_or_depends())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|dep| WorkerServiceBinding {
                            domain: dep.to_string(),
                            binding: worker_binding_name(dep),
                            service_name: resolved_worker_name(app_name, config, dep),
                        })
                        .collect()
                };
            let in_gateway = gateway_bound
                .as_ref()
                .is_none_or(|bound| bound.contains(&d.name));
            let has_workflow_timers = entry.map(domain_has_workflow_timers).unwrap_or(false);
            let has_webhooks = entry.map(|e| e.webhooks_or(false)).unwrap_or(false);
            let mut cron_triggers = entry
                .and_then(|e| e.cron_triggers.clone())
                .unwrap_or_default();
            // A workflow-bearing domain needs a periodic timer sweep; fall back
            // to an every-minute cron unless the config already lists one.
            if cron_triggers.is_empty() && has_workflow_timers {
                cron_triggers.push("*/1 * * * *".to_string());
            }
            // A webhook-bearing domain needs a periodic pgmq drain sweep.
            if has_webhooks && !cron_triggers.iter().any(|c| c == "*/1 * * * *") {
                cron_triggers.push("*/1 * * * *".to_string());
            }
            // Event placement (issue #505): the queues this worker owns
            // beyond its own trigger queue, and the has_events gate.
            let (has_events, extra_event_queues) = match placement {
                Some(p) => {
                    let extra = p.extra_drains(&d.name);
                    (p.drains_any(&d.name) || !extra.is_empty(), extra)
                }
                None => (false, Vec::new()),
            };
            // An events-bearing domain needs the same periodic drain sweep
            // (the typed consumers + any assigned channel queues).
            if has_events && !cron_triggers.iter().any(|c| c == "*/1 * * * *") {
                cron_triggers.push("*/1 * * * *".to_string());
            }
            let queue_binding = entry
                .map(|e| e.queue_binding_or("WEBHOOK_QUEUE"))
                .unwrap_or_else(|| "WEBHOOK_QUEUE".to_string());
            let queue_name = entry
                .map(|e| e.queue_name_or(&format!("{app_name}-{}-webhooks", d.name)))
                .unwrap_or_else(|| format!("{app_name}-{}-webhooks", d.name));
            WorkerDomain {
                name: d.name.clone(),
                compatibility_date: config.workers.compatibility_date().to_string(),
                head_sampling_rate: config.workers.head_sampling_rate(),
                env_sections: String::new(),
                label: d.label.clone(),
                postgres_schema: d.postgres_schema.clone(),
                entities: d.entities,
                worker_lib_name: codegraph_naming::to_snake_case(&worker_name),
                worker_name,
                binding: worker_binding_name(&d.name),
                custom_domain: entry.and_then(|e| e.custom_domain.clone()),
                service_bindings,
                in_gateway,
                hyperdrive_binding: entry
                    .map(|e| e.hyperdrive_binding_or("HYPERDRIVE"))
                    .unwrap_or_else(|| "HYPERDRIVE".to_string()),
                cron_triggers,
                has_workflow_timers,
                has_webhooks,
                webhook_admin_roles: crate::authz::admin_roles(config.rbac.as_ref()),
                // The guard seam (issue #816): the AppState's workflow
                // service registers the generated machines module's
                // `DefaultMachineGuards` when any machine names a guard.
                has_machine_guards,
                queue_name,
                queue_binding,
                queue_max_retries: entry.map(|e| e.queue_max_retries_or(5)).unwrap_or(5),
                queue_max_concurrency: entry.and_then(|e| e.queue_max_concurrency),
                observability: entry.map(|e| e.observability_or(false)).unwrap_or(false),
                observability_destinations: entry
                    .and_then(|e| e.observability_destinations.clone())
                    .unwrap_or_default(),
                domain_types_path: String::new(),
                hooks_api_path: String::new(),
                has_events,
                fresh_writes: false,
                // Issue #1106: the workers topology is cornucopia-only, and
                // its auth middleware reads the database on every request.
                fresh_auth: true,
                has_decisions: false,
                extra_event_queues,
                cf_event_producers: Vec::new(),
                cf_event_consumers: Vec::new(),
                has_integration_dispatch: push_covered_domains.contains(&d.name),
                media_r2: d.media.as_ref().and_then(|m| {
                    if m.provider == "r2" {
                        m.r2_binding.clone().map(|binding| WorkerMediaR2 {
                            binding,
                            bucket: m.bucket.clone(),
                        })
                    } else {
                        None
                    }
                }),
                evt_delivery: if drain.is_default() {
                    None
                } else {
                    Some(WorkerEvtDelivery {
                        vt_secs: drain.vt_secs,
                        drop_on_failure: drain.drop_on_failure,
                    })
                },
                operation_queue: None,
                operation_queue_binding: super::operation_jobs::QUEUE_BINDING,
            }
        })
        .collect()
}

/// Global generator producing the per-domain worker crates, the workers
/// workspace manifest, and the gateway worker crate.
pub struct WorkerScaffoldGenerator {
    output_dir: PathBuf,
    /// Domains whose worker crate carries the push-integration dispatcher
    /// (issue #553 — the domains with push-covered entities). Empty without
    /// extension points: every worker's `has_integration_dispatch` is false
    /// and output is byte-identical to the pre-#503 scaffold.
    push_covered_domains: HashSet<String>,
}

impl WorkerScaffoldGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            push_covered_domains: HashSet::new(),
        }
    }

    /// Route the per-domain dispatch gating (issue #553): the same
    /// push-covered domain set the command layer's notify call sites and
    /// the dispatcher module emission use.
    pub fn with_push_covered_domains(mut self, domains: HashSet<String>) -> Self {
        self.push_covered_domains = domains;
        self
    }
}

/// The auth migrations the worker middleware depends on: `0002` (API-key
/// management), `0016` (active organization, #1092) and, in the delegated
/// key modes, `0012` (key kinds, #857). The monolith scaffold emits the
/// same files; workers topology gates that scaffold off, so the worker
/// scaffold owns them here (same numbering, same templates).
fn auth_migrations(
    tera: &tera::Tera,
    project: &ProjectConfig,
    output_dir: &std::path::Path,
    grant_schemas: Vec<String>,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    // `0002`: `public.verify_api_key` / `create_api_key` /
    // `log_api_key_usage` and the `api_keys_private` schema.
    let grant_ctx = serde_json::json!({ "grant_schemas": grant_schemas });
    let api_key_migration =
        render_template_with_project(tera, "db/api_key_migration.tera", &grant_ctx, project)?;
    files.push(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join("0002_api_key_management.sql"),
        content: api_key_migration,
    });
    // Issue #1092: the active-organization resolution the worker auth
    // middleware calls (0002 is an applied file).
    files.push(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join(crate::db::ACTIVE_ORG_MIGRATION),
        content: render_template_with_project(
            tera,
            "db/active_org_migration.tera",
            &grant_ctx,
            project,
        )?,
    });
    // Issue #1106: the fast API-key verification the worker auth middleware
    // calls on the cache-disabled binding.
    files.push(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join(crate::db::API_KEY_DIGEST_MIGRATION),
        content: render_template_with_project(
            tera,
            "db/api_key_digest_migration.tera",
            &grant_ctx,
            project,
        )?,
    });
    // Issue #1094: the API-key admin functions the gateway's `/api-keys`
    // and `whoami` call (the monolith scaffold emits the same file).
    if project.workers_gateway_auth_routes_enabled() {
        files.push(GeneratedFile {
            path: crate::db::migrations_root(output_dir).join("0011_api_keys_admin.sql"),
            content: render_template_with_project(
                tera,
                "db/api_key_admin_migration.tera",
                &grant_ctx,
                project,
            )?,
        });
    }
    // Issue #857: the key-kind stamp + delegated-principal resolution
    // ships as its OWN migration (0002 is an applied file), only for the
    // modes that need it — every other mode is byte-identical.
    if project.api_key_authz().mode.has_delegated_keys() {
        let kinds = render_template_with_project(
            tera,
            "db/api_key_kinds_migration.tera",
            &grant_ctx,
            project,
        )?;
        files.push(GeneratedFile {
            path: crate::db::migrations_root(output_dir).join("0012_api_key_kinds.sql"),
            content: kinds,
        });
    }
    Ok(files)
}

/// The gateway's DB-backed platform surface (issues #521, #1094): the lean
/// AppState, the cornucopia client, the error plane, the auth middleware,
/// and — with the auth routes — `auth_routes.rs` + `openapi.rs`.
fn gateway_platform_files(
    tera: &tera::Tera,
    config: &DomainConfig,
    project: &ProjectConfig,
    ctx: &WorkerScaffoldContext,
    gateway_dir: &std::path::Path,
    gateway_observability: bool,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    let gateway_shared_ctx = serde_json::json!({
        "gateway_name": &ctx.gateway_name,
        "worker_name": &ctx.gateway_name,
        "name": "gateway",
        "observability": gateway_observability,
        // The gateway carries no tokio-postgres/deadpool/sea-orm
        // dependencies, so the app error plane skips the SQLSTATE
        // classifier there (issue #828). The catalog handlers only
        // use `AppError`.
        "is_gateway": true,
        "gateway_auth_routes": ctx.gateway_auth_routes,
        "separation_of_duties":
            !crate::separation_of_duties::rules(config.rbac.as_ref()).is_empty(),
    });
    let mut gateway_project = project.clone();
    gateway_project.identity.hooks_api_crate = String::new();

    let gateway_app_state = render_template_with_project(
        tera,
        "scaffold/gateway_app_state.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("app_state.rs"),
        content: gateway_app_state,
    });

    let gateway_db_client = render_template_with_project(
        tera,
        "scaffold/db_client.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("db_client.rs"),
        content: gateway_db_client,
    });

    let gateway_error = render_template_with_project(
        tera,
        "scaffold/error.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("error.rs"),
        content: gateway_error,
    });

    let gateway_middleware = render_template_with_project(
        tera,
        "scaffold/worker_middleware.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("middleware.rs"),
        content: gateway_middleware,
    });

    // Issue #1094: `/auth/*` and `/api-keys` name no domain, so the
    // gateway answers them, with its own OpenAPI document.
    if ctx.gateway_auth_routes {
        let admin_roles = crate::authz::admin_roles(config.rbac.as_ref());
        let routes = render_template_with_project(
            tera,
            "scaffold/gateway_auth_routes.tera",
            &serde_json::json!({
                "admin_roles": admin_roles,
                "separation_rules": crate::separation_of_duties::rules(config.rbac.as_ref()),
                "gateway": true,
            }),
            &gateway_project,
        )?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("auth_routes.rs"),
            content: routes,
        });
        let openapi = render_template_with_project(
            tera,
            "scaffold/gateway_openapi.tera",
            &gateway_shared_ctx,
            &gateway_project,
        )?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("openapi.rs"),
            content: openapi,
        });
    }
    Ok(files)
}

#[async_trait]
impl GlobalGenerator for WorkerScaffoldGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::WorkerScaffold
    }

    #[expect(clippy::too_many_lines, reason = "split pending: #1121")]
    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let scaffold_domains = build_scaffold_domains(db, config, generation_order).await?;
        if scaffold_domains.is_empty() {
            return Ok(Vec::new());
        }

        // Absolute output dir (shared by all path calculations).
        let abs_output = if self.output_dir.is_absolute() {
            self.output_dir.clone()
        } else {
            std::env::current_dir()
                .expect("current_dir should be accessible")
                .join(&self.output_dir)
        };

        // Domain-types / hooks-api crate paths, re-based to each worker crate
        // dir (`workers/{domain}/`). Crate bases are declared relative to the
        // process CWD (repo root); a fixed `../../` prefix (as used by the
        // monolith scaffold's Cargo.toml, which sits directly at the output
        // root) would land one level short here because worker crates nest
        // under `workers/{domain}/`.
        let app_name = project.identity.app_name.clone();
        let gateway_name = format!("{app_name}-gateway");
        let gateway_lib_name = codegraph_naming::to_snake_case(&gateway_name);

        // The `.deploy` plane (pherolang #49) decides the Workers topology's
        // wiring when it deploys a CloudflareWorkers profile: per-domain
        // service bindings come from `connects` edges and the gateway binds
        // only the domains it connects to. An empty graph query (no deploy
        // file) or no CloudflareWorkers deployment keeps the config-derived
        // behavior.
        let deploy_models = db.get_deploy_models().await.unwrap_or_default();
        let deploy_shape = DeployShape::from_models(&deploy_models);

        // Event placement (issue #505): with a non-empty `.evt`
        // architecture every queue-owning worker gains the events module
        // and the drain gains the typed-dispatch delete condition. The
        // placement hard-errors on an unplaceable queue — a broken event
        // model never half-scaffolds.
        let arch = crate::evt_events::architecture_for(db, project, config).await?;
        let event_placement = if arch.is_empty() {
            None
        } else if project.is_cornucopia() {
            let worker_names: HashSet<String> =
                scaffold_domains.iter().map(|d| d.name.clone()).collect();
            Some(
                crate::events::placement::compute_placement(
                    &arch,
                    config,
                    &worker_names,
                    deploy_shape.as_ref(),
                )
                .map_err(|e| crate::error::Error::Config(format!("events under workers: {e}")))?,
            )
        } else {
            crate::events::model::warn_once(
                "events-workers-non-cornucopia",
                "the events plane under the workers topology requires the cornucopia provider; no events modules emitted",
            );
            None
        };

        // Shared codegraph crate paths. The workspace manifest lives in the
        // `workers/` directory, so dependency paths are re-based from there
        // (empty when the consuming project pins them via git rev).
        let workers_abs = abs_output.join("workers");
        let codegraph_workflow_rel =
            resolve_path(&project.paths.codegraph_workflow_base, &workers_abs);
        let type_contracts_rel = resolve_path(&project.paths.type_contracts_base, &workers_abs);

        // The guard seam (issue #816): any machine IR naming a guard wires
        // the generated `DefaultMachineGuards` into the worker AppState's
        // workflow service (`with_guards`).
        let has_machine_guards = crate::machines::graph_has_machine_guards(db).await;

        let mut domains = build_worker_domains(
            &app_name,
            config,
            scaffold_domains,
            deploy_shape.as_ref(),
            event_placement.as_ref(),
            &self.push_covered_domains,
            arch.drain,
            has_machine_guards,
        );
        attach_cf_event_queues(&mut domains, &arch, event_placement.as_ref());
        for domain in &mut domains {
            domain.fresh_writes = crate::db::statement_fns::statement_fns_target(project);
            // The domain-types crate is scaffolded INSIDE the output
            // (`{output}/crates/…`) — output-anchored, the same
            // manifest-relative convention the monolith root Cargo.toml
            // renders. The hooks-api crate is hand-written in the consuming
            // repo — CWD(repo)-anchored (see `worker_crate_path`).
            domain.domain_types_path =
                output_crate_path(&project.paths.domain_types_base, &abs_output, &domain.name);
            domain.hooks_api_path = if project.identity.hooks_api_crate.is_empty() {
                String::new()
            } else {
                worker_crate_path(&project.paths.hooks_api_base, &abs_output, &domain.name)
            };
        }
        let gateway_observability = domains.iter().any(|d| d.observability);
        let mut gateway_observability_destinations: Vec<String> = Vec::new();
        for dest in domains
            .iter()
            .filter(|d| d.observability)
            .flat_map(|d| &d.observability_destinations)
        {
            if !gateway_observability_destinations.contains(dest) {
                gateway_observability_destinations.push(dest.clone());
            }
        }

        // Schemas the API-key migration grants app_user DML on: every
        // domain schema plus common (codelists) and the platform infra
        // schema — the same list the monolith scaffold uses.
        let mut grant_schemas: Vec<String> = domains
            .iter()
            .map(|d| d.postgres_schema.clone())
            .chain(["common".to_string(), "platform".to_string()])
            .collect();
        grant_schemas.sort();
        grant_schemas.dedup();

        // Cases on Cloudflare Workflows (issue #917): the same projection the
        // case generator emits the cases worker from.
        let cases_worker = if project.codegen.case_workflows_preview {
            let projection =
                crate::cases::project_cases(db, true, project.database.database_target)
                    .await
                    .map_err(crate::error::Error::Graph)?;
            crate::cases::workflows::edge_host_component(&projection.workflows)
                .map(|component| crate::cases::workflows::cases_worker_name(&app_name, component))
        } else {
            None
        };

        // Background operations (issue #1115): their queue and, for the
        // re-send sweep, the every-minute cron.
        let operation_jobs = crate::ddd::service_ops::job_targets(db, config).await;
        for domain in &mut domains {
            if operation_jobs.iter().any(|job| job.domain == domain.name) {
                domain.operation_queue = Some(format!("{app_name}-{}-operations", domain.name));
                if !domain.cron_triggers.iter().any(|c| c == "*/1 * * * *") {
                    domain.cron_triggers.push("*/1 * * * *".to_string());
                }
            }
        }

        // Deploy environments (crewbase#111): refused before anything is
        // written when they could only render wrong.
        super::worker_env::validate(config, &domains).map_err(crate::error::Error::Config)?;
        for domain in &mut domains {
            domain.env_sections = super::worker_env::worker_env_sections(config, domain);
        }
        let gateway_env_sections = super::worker_env::gateway_env_sections(
            config,
            &domains,
            &super::worker_env::GatewayEnvFacts {
                gateway_name: &gateway_name,
                platform_db: project.gateway_hosts_platform(),
                cases_worker: cases_worker.as_deref(),
            },
        );

        let webhook_host_binding = webhook_host_binding(&domains);
        let mut ctx = WorkerScaffoldContext {
            compatibility_date: config.workers.compatibility_date().to_string(),
            head_sampling_rate: config.workers.head_sampling_rate(),
            gateway_env_sections,
            app_name,
            gateway_name,
            gateway_lib_name,
            domains,
            codegraph_workflow_path: codegraph_workflow_rel,
            type_contracts_path: type_contracts_rel,
            gateway_observability,
            gateway_observability_destinations,
            cases_worker,
            webhook_host_binding,
            gateway_platform: project.gateway_hosts_platform(),
            gateway_auth_routes: project.workers_gateway_auth_routes_enabled(),
        };

        let workers_dir = self.output_dir.join("workers");
        let gateway_dir = workers_dir.join("gateway");

        // ── API-key management migrations ────────────────────────────────
        let mut files = auth_migrations(tera, project, &self.output_dir, grant_schemas)?;

        if !operation_jobs.is_empty() {
            files.push(super::operation_jobs::migration(tera, &self.output_dir)?);
        }
        // Issue #968: the duties ledger and its functions.
        files.extend(crate::separation_of_duties::migration(
            tera,
            config,
            &self.output_dir,
        )?);

        // ── Workspace manifest ───────────────────────────────────────────
        let workspace_cargo = render_template_with_project(
            tera,
            "scaffold/workers_workspace_cargo_toml.tera",
            &ctx,
            project,
        )?;
        files.push(GeneratedFile {
            path: workers_dir.join("Cargo.toml"),
            content: workspace_cargo,
        });

        // ── Gateway worker crate ─────────────────────────────────────────
        let gateway_cargo =
            render_template_with_project(tera, "scaffold/gateway_cargo_toml.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: gateway_dir.join("Cargo.toml"),
            content: gateway_cargo,
        });
        let gateway_main =
            render_template_with_project(tera, "scaffold/gateway_main.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("main.rs"),
            content: gateway_main,
        });
        let gateway_lib =
            render_template_with_project(tera, "scaffold/gateway_lib.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("lib.rs"),
            content: gateway_lib,
        });
        let gateway_cors =
            render_template_with_project(tera, "scaffold/gateway_cors.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("cors.rs"),
            content: gateway_cors,
        });
        let gateway_worker =
            render_template_with_project(tera, "scaffold/gateway.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("worker.rs"),
            content: gateway_worker,
        });
        let gateway_wrangler =
            render_template_with_project(tera, "scaffold/gateway_wrangler.tera", &ctx, project)?;
        files.push(GeneratedFile {
            path: gateway_dir.join("wrangler.toml"),
            content: gateway_wrangler,
        });

        // ── Gateway platform surface (issues #521, #1094) ─────────────────
        // The gateway hosts the integration catalog/installations API (with
        // extension points) and the identity + API-key routes (#1094)
        // directly: it gains the cornucopia client plumbing, the shared
        // worker auth middleware, and a lean AppState. The catalog
        // handler/router/config FILES themselves are emitted by the
        // integration generators' gateway branch; this block is the shared
        // compile closure they ride on. The gateway crate never depends on
        // the hooks-api crate, so the shared templates render with the hooks
        // re-export stripped.
        if ctx.gateway_platform {
            files.extend(gateway_platform_files(
                tera,
                config,
                project,
                &ctx,
                &gateway_dir,
                gateway_observability,
            )?);
        }

        // ── Per-domain worker crates ─────────────────────────────────────
        mark_decision_domains(db, config, generation_order, &mut ctx.domains).await;
        for domain in &ctx.domains {
            let base = workers_dir.join(&domain.name);

            let cargo = render_template_with_project(
                tera,
                "scaffold/worker_cargo_toml.tera",
                domain,
                project,
            )?;
            files.push(GeneratedFile {
                path: base.join("Cargo.toml"),
                content: cargo,
            });

            let main =
                render_template_with_project(tera, "scaffold/worker_main.tera", domain, project)?;
            files.push(GeneratedFile {
                path: base.join("src").join("main.rs"),
                content: main,
            });

            let lib =
                render_template_with_project(tera, "scaffold/worker_lib.tera", domain, project)?;
            files.push(GeneratedFile {
                path: base.join("src").join("lib.rs"),
                content: lib,
            });

            let worker =
                render_template_with_project(tera, "scaffold/worker.tera", domain, project)?;
            files.push(GeneratedFile {
                path: base.join("src").join("worker.rs"),
                content: worker,
            });

            let app_state = render_template_with_project(
                tera,
                "scaffold/worker_app_state.tera",
                domain,
                project,
            )?;
            files.push(GeneratedFile {
                path: base.join("src").join("app_state.rs"),
                content: app_state,
            });

            // Per-domain webhooks: when enabled, the worker compiles and serves
            // the webhook endpoint/subscription API plus a Queue-backed
            // dispatch/delivery module. These are provider-conditional
            // templates (cornucopia `DbClient`), unlike the monolith's SeaORM
            // `webhook/*.tera` generators which stay byte-identical.
            // The dispatch module is also the drain home for the events
            // plane (issue #505): a worker owning event queues without
            // webhooks still emits it (the wrangler queue blocks stay
            // has_webhooks-gated).
            if (domain.has_webhooks || domain.has_events) && project.is_cornucopia() {
                if domain.has_webhooks {
                    let webhook_api = render_template_with_project(
                        tera,
                        "webhook/api_endpoints_cornucopia.tera",
                        domain,
                        project,
                    )?;
                    files.push(GeneratedFile {
                        path: base.join("src").join("webhook_api.rs"),
                        content: webhook_api,
                    });

                    let webhook_router = render_template_with_project(
                        tera,
                        "webhook/api_router_cornucopia.tera",
                        domain,
                        project,
                    )?;
                    files.push(GeneratedFile {
                        path: base.join("src").join("webhook_router.rs"),
                        content: webhook_router,
                    });
                }

                let webhook_dispatch = render_template_with_project(
                    tera,
                    "webhook/dispatch_worker.tera",
                    domain,
                    project,
                )?;
                files.push(GeneratedFile {
                    path: base.join("src").join("webhook_dispatch.rs"),
                    content: webhook_dispatch,
                });
            }

            // Cornucopia client plumbing: deadpool pool (native) / per-request
            // Hyperdrive client (wasm32) behind a single ClientSource trait.
            if project.is_cornucopia() {
                let db_client =
                    render_template_with_project(tera, "scaffold/db_client.tera", domain, project)?;
                files.push(GeneratedFile {
                    path: base.join("src").join("db_client.rs"),
                    content: db_client,
                });

                // Request unit of work (issue #1086).
                let uow = render_template_with_project(tera, "scaffold/uow.tera", domain, project)?;
                files.push(GeneratedFile {
                    path: base.join("src").join("uow.rs"),
                    content: uow,
                });

                if domain.operation_queue.is_some() {
                    let targets: Vec<_> = operation_jobs
                        .iter()
                        .filter(|job| job.domain == domain.name)
                        .cloned()
                        .collect();
                    files.push(super::operation_jobs::module(
                        tera,
                        project,
                        &targets,
                        &base,
                        Some(super::operation_jobs::QUEUE_BINDING),
                    )?);
                }

                // Client-generic workflow engine adapter: bridges
                // codegraph_workflow's WorkflowTx/WorkflowClient to the
                // cornucopia client (per-request Hyperdrive client on wasm).
                let workflow_client = render_template_with_project(
                    tera,
                    "scaffold/worker_workflow_client.tera",
                    domain,
                    project,
                )?;
                files.push(GeneratedFile {
                    path: base.join("src").join("workflow_client.rs"),
                    content: workflow_client,
                });
            }

            let error = render_template_with_project(tera, "scaffold/error.tera", domain, project)?;
            files.push(GeneratedFile {
                path: base.join("src").join("error.rs"),
                content: error,
            });

            // Query-string extractor used by generated list handlers
            // (`crate::qs_query::QsQuery`) — reuses the monolith template.
            let qs_query =
                render_template_with_project(tera, "scaffold/qs_query.tera", domain, project)?;
            files.push(GeneratedFile {
                path: base.join("src").join("qs_query.rs"),
                content: qs_query,
            });

            let middleware = render_template_with_project(
                tera,
                "scaffold/worker_middleware.tera",
                domain,
                project,
            )?;
            files.push(GeneratedFile {
                path: base.join("src").join("middleware.rs"),
                content: middleware,
            });

            // API-key scope enforcement is DB-level (#169): RESTRICTIVE
            // scope_enforced_* RLS policies + the error mapper replace the
            // former per-worker scope guard module.

            // Shared API metadata type — routed handlers reference
            // `crate::api::meta::Meta`, so each worker crate needs its own
            // copy (same template as the monolith scaffold).
            let meta = render_template_with_project(tera, "scaffold/meta.tera", domain, project)?;
            files.push(GeneratedFile {
                path: base.join("src").join("api").join("meta.rs"),
                content: meta,
            });

            // Hook registry re-export — worker_app_state.rs references
            // `crate::hooks::HookRegistry`; the registry itself lives in the
            // shared hooks-api crate (single source of truth for all domains'
            // lifecycle traits), so each worker re-exports it from there.
            // The handle adapters (issue #509) ride alongside: they adapt
            // the worker's cornucopia DbTx/ClientSource to the hooks
            // crate's persistence-agnostic SPI, so hooks fire in wasm32 too.
            if !project.identity.hooks_api_crate.is_empty() {
                let hooks_mod = render_template_with_project(
                    tera,
                    "scaffold/worker_hooks_mod.tera",
                    domain,
                    project,
                )?;
                files.push(GeneratedFile {
                    path: base.join("src").join("hooks").join("mod.rs"),
                    content: hooks_mod,
                });
                let hook_adapters = render_template_with_project(
                    tera,
                    "scaffold/hook_adapters.tera",
                    domain,
                    project,
                )?;
                files.push(GeneratedFile {
                    path: base.join("src").join("hook_adapters.rs"),
                    content: hook_adapters,
                });
            }

            let wrangler = render_template_with_project(
                tera,
                "scaffold/worker_wrangler.tera",
                domain,
                project,
            )?;
            files.push(GeneratedFile {
                path: base.join("wrangler.toml"),
                content: wrangler,
            });
        }

        Ok(files)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_config::config::parse_domain_config_str;

    use crate::profile::{DeploymentTopology, PersistenceProvider};
    use crate::project_config::{DatabaseConfig, DeploymentConfig, IdentityConfig};

    fn test_config() -> DomainConfig {
        parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
worker_name = "hr-payroll-worker"
custom_domain = "payroll.example.com/*"
hyperdrive_binding = "PAYROLL_DB"
cron_triggers = ["0 0 * * *"]
depends_on = ["common"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
depends_on = ["payroll"]
service_bindings = ["timecard"]
"#,
        )
        .unwrap()
    }

    fn scaffold_domain(name: &str) -> ScaffoldDomain {
        ScaffoldDomain {
            name: name.to_string(),
            label: format!("{name} label"),
            postgres_schema: name.to_string(),
            entities: vec![ScaffoldEntity {
                name: "PayRun".to_string(),
                module_name: "pay_run".to_string(),
                domain: name.to_string(),
                table_name: "pay_run".to_string(),
                has_commands: true,
                append_only: false,
                has_query_hooks: true,
            }],
            has_custom_routes: false,
            has_manual_functions: false,
            has_external_functions: false,
            media: None,
        }
    }

    /// Issue #958: Hyperdrive drops the client connection on a frontend
    /// statement `Close`, which tokio-postgres sends whenever a prepared
    /// statement drops. The wasm32 client must connect through the filtering
    /// `HyperdriveStream`, never the bare socket + `PassthroughTls`. The
    /// filter itself runs against a fake server in
    /// `crates/codegraph/tests/hyperdrive_wire_tests.rs`.
    #[test]
    fn hyperdrive_client_filters_statement_close() {
        let db_client = include_str!("../../templates/scaffold/db_client.tera");
        let stream = include_str!("../../templates/scaffold/db_client/hyperdrive_stream.tera");
        let wire = include_str!("../../templates/scaffold/db_client/pg_wire.tera");
        assert!(db_client.contains(r#"{% include "scaffold/db_client/hyperdrive_stream.tera" %}"#));
        assert!(
            db_client.contains(
                ".connect_raw(HyperdriveStream::new(socket, trace.clone()), HyperdriveTls)"
            ),
            "the Hyperdrive client must connect through HyperdriveStream"
        );
        assert!(
            !db_client.contains(".connect_raw(socket,"),
            "a bare-socket connect_raw lets statement Close reach Hyperdrive"
        );
        assert!(stream.contains(r#"{% include "scaffold/db_client/pg_wire.tera" %}"#));
        assert!(stream.contains(
            "pub type HyperdriveStream = pg_wire::PgWireStream<worker::Socket, WireTrace>;"
        ));
        assert!(wire.contains("const MSG_CLOSE: u8 = b'C';"));
        assert!(wire.contains("const CLOSE_STATEMENT: u8 = b'S';"));
        assert!(wire.contains("f.dropping = h[0] == MSG_CLOSE && h[5] == CLOSE_STATEMENT;"));
        // The upgraded stream keeps filtering, and keeps the connection's trace.
        assert!(stream.contains("let (socket, trace) = stream.into_parts();"));
        assert!(stream.contains("HyperdriveStream::new(socket.start_tls(), trace)"));
    }

    /// Issue #960: tokio-postgres names no message in `unexpected message
    /// from server`, so the Hyperdrive connection keeps a ring buffer of the
    /// message tags it wrote, read and inserted, and every client call and
    /// the connection task dump it on their first non-`DbError` failure.
    #[test]
    fn hyperdrive_client_dumps_wire_trace_on_client_errors() {
        let db_client = include_str!("../../templates/scaffold/db_client.tera");
        let wire = include_str!("../../templates/scaffold/db_client/pg_wire.tera");
        let trace = include_str!("../../templates/scaffold/db_client/wire_trace.tera");
        let generic = include_str!("../../templates/scaffold/db_client/generic_client.tera");
        assert!(db_client.contains(r#"{% include "scaffold/db_client/wire_trace.tera" %}"#));
        assert!(db_client.contains(r#"{% include "scaffold/db_client/generic_client.tera" %}"#));
        assert!(db_client.contains("Direct(tokio_postgres::Client, WireTrace),"));
        assert!(db_client.contains("Direct(tokio_postgres::Transaction<'a>, WireTrace),"));
        assert!(db_client.contains(r#"connection_trace.report("connection", None, &e);"#));
        assert!(db_client.contains(r#"trace.report("connect", None, &e);"#));
        // Both directions are traced, plus the inserted ParseCompletes.
        assert!(wire.contains("self.observer.record(dir, h[0], len, detail);"));
        assert!(wire.contains("self.observer.record(WireDir::Received, h[0], len, detail);"));
        assert!(
            wire.contains("self.observer.record(WireDir::Synthesized, MSG_PARSE_COMPLETE, 4, 0);")
        );
        assert!(trace.contains("impl WireObserver for WireTrace {"));
        assert!(trace.contains("WireDir::Synthesized => '+',"));
        // Only non-server errors dump, once per connection, to the console.
        assert!(trace.contains("if err.as_db_error().is_some() {"));
        assert!(trace.contains("std::mem::replace(&mut state.dumped, true)"));
        assert!(trace.contains("worker::console_error!("));
        // Every wasm32 GenericClient arm goes through the trace: one per
        // method of cornucopia 1.1's trait, in the one `generic_client!` body
        // both client enums expand.
        let direct_arms = generic.matches("Self::Direct(").count();
        let checked_arms = generic.matches("trace.check(").count();
        assert_eq!(direct_arms, 10);
        assert_eq!(
            checked_arms, direct_arms,
            "a wasm32 GenericClient arm skips the wire trace"
        );
    }

    /// Issue #964: Hyperdrive can leave out `ParseComplete`, which breaks
    /// the named prepare behind plain `query`/`execute`. cornucopia's string
    /// SQL goes through the unnamed typed protocol, with the parameter types
    /// the `cornucopia-queries` build script records in `param_types`; the
    /// stream inserts the missing message for the named prepares that remain.
    #[test]
    fn hyperdrive_client_uses_the_typed_protocol() {
        let db_client = include_str!("../../templates/scaffold/db_client.tera");
        let generic = include_str!("../../templates/scaffold/db_client/generic_client.tera");
        let typed = include_str!("../../templates/scaffold/db_client/typed.tera");
        let wire = include_str!("../../templates/scaffold/db_client/pg_wire.tera");
        assert!(
            db_client.contains("mod typed {\n{% include \"scaffold/db_client/typed.tera\" %}\n}")
        );
        assert!(db_client.contains(
            "const PARAM_TYPES: typed::ParamTypes = cornucopia_queries::param_types::param_types;"
        ));
        // The untyped calls (query / query_one / query_opt / execute /
        // query_raw) plan against the table on both targets.
        assert_eq!(generic.matches("match typed::plan(").count(), 10);
        for (native, wasm) in [
            (
                "GenericClient::execute_typed(client, sql, &params)",
                "client.execute_typed(sql, &params)",
            ),
            (
                "GenericClient::query_typed_one(client, sql, &params)",
                "client.query_typed_one(sql, &params)",
            ),
            (
                "GenericClient::query_typed_opt(client, sql, &params)",
                "client.query_typed_opt(sql, &params)",
            ),
            (
                "client.query_typed(sql, &params)",
                "client.query_typed(sql, &params)",
            ),
            (
                "GenericClient::query_typed_raw(client, sql, &params)",
                "client.query_typed_raw(sql, params)",
            ),
        ] {
            assert!(generic.contains(native), "{native}");
            assert!(generic.contains(wasm), "{wasm}");
        }
        // cornucopia's own typed calls forward to tokio-postgres's typed
        // protocol on wasm32 too.
        for typed_call in [
            "client.execute_typed(statement, typed_params)",
            "client.query_typed_one(statement, typed_params)",
            "client.query_typed_opt(statement, typed_params)",
            "client.query_typed_raw(statement, typed_params.iter().cloned())",
        ] {
            assert!(generic.contains(typed_call), "{typed_call}");
        }
        assert!(generic.contains("generic_client!(DbClient);"));
        assert!(generic.contains("generic_client!(DbTx<'_>, Unit);"));
        // Every fallback is counted in the wire trace.
        assert_eq!(generic.matches("trace.fallback(").count(), 5);
        assert!(typed.contains("pub fn sql_of<T: ?Sized + ToStatement>"));
        // The included templates must stay free of template syntax: the
        // codegraph tests `include!` them verbatim.
        for (name, src) in [("typed.tera", typed), ("pg_wire.tera", wire)] {
            for tag in ["{{", "{%", "{#"] {
                assert!(!src.contains(tag), "{name} contains template syntax {tag}");
            }
        }
        // The read-side repair.
        assert!(wire.contains("self.ready.extend(PARSE_COMPLETE);"));
        assert!(wire.contains("} else if tag == MSG_ERROR {\n                    *owed = 0;"));
    }

    /// Issue #1080: the gateway answers CORS preflights for every header the
    /// generated UI client sends. A header missing here makes every browser
    /// write die in the preflight ("Failed to fetch"), while reads work.
    #[test]
    fn gateway_cors_allows_every_header_the_ui_client_sends() {
        let client = include_str!("../../templates/ui/scaffold/api_client.tera");
        let cors = include_str!("../../templates/scaffold/gateway_cors.tera");
        let allow_line = cors
            .lines()
            .find(|l| l.contains("authorization, content-type"))
            .expect("gateway_cors.tera declares the allow-header list");
        let allowed: Vec<String> = allow_line
            .trim()
            .trim_matches(|c| c == '"' || c == ';')
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .collect();
        // CORS-safelisted request headers need no allow-list entry.
        const SAFELISTED: [&str; 3] = ["accept", "accept-language", "content-language"];
        let mut sent = Vec::new();
        for line in client.lines() {
            let t = line.trim_start();
            let Some(rest) = t.strip_prefix('\'') else {
                continue;
            };
            let Some((name, tail)) = rest.split_once('\'') else {
                continue;
            };
            if !tail.trim_start().starts_with(':') || name.is_empty() {
                continue;
            }
            if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
            {
                sent.push(name.to_ascii_lowercase());
            }
        }
        assert!(
            sent.contains(&"x-correlation-id".to_string()),
            "scan found {sent:?}"
        );
        for header in sent {
            if SAFELISTED.contains(&header.as_str()) {
                continue;
            }
            assert!(
                allowed.contains(&header),
                "the UI client sends `{header}` but the gateway CORS allow list is {allowed:?}"
            );
        }
    }

    /// Issue #964: the generated worker's own SQL goes through `TypedClient`
    /// with explicit parameter types, never through cornucopia's untyped
    /// `GenericClient` methods (whose `param_types` table does not cover
    /// hand-written SQL). Scans every template whose Rust is compiled into
    /// a Workers crate and talks to Postgres.
    #[test]
    fn worker_templates_send_hand_written_sql_typed() {
        const METHODS: [&str; 5] = ["query", "query_one", "query_opt", "execute", "query_raw"];
        // Templates that only talk cornucopia: no untyped call at all.
        let cornucopia_only = [
            (
                "scaffold/worker_middleware.tera",
                include_str!("../../templates/scaffold/worker_middleware.tera"),
            ),
            (
                "scaffold/worker_workflow_client.tera",
                include_str!("../../templates/scaffold/worker_workflow_client.tera"),
            ),
            (
                "webhook/api_endpoints_cornucopia.tera",
                include_str!("../../templates/webhook/api_endpoints_cornucopia.tera"),
            ),
            (
                "webhook/api_endpoints_cornucopia/support.tera",
                include_str!("../../templates/webhook/api_endpoints_cornucopia/support.tera"),
            ),
            (
                "webhook/dispatch_worker.tera",
                include_str!("../../templates/webhook/dispatch_worker.tera"),
            ),
            (
                "integration/catalog_handler_cornucopia.tera",
                include_str!("../../templates/integration/catalog_handler_cornucopia.tera"),
            ),
        ];
        // Templates with a SeaORM branch too: no string-SQL untyped call.
        let mixed = [
            (
                "scaffold/worker.tera",
                include_str!("../../templates/scaffold/worker.tera"),
            ),
            (
                "scaffold/hook_adapters.tera",
                include_str!("../../templates/scaffold/hook_adapters.tera"),
            ),
            (
                "ddd/_session_context.tera",
                include_str!("../../templates/ddd/_session_context.tera"),
            ),
            (
                "events/emit.tera",
                include_str!("../../templates/events/emit.tera"),
            ),
            (
                "events/consumers.tera",
                include_str!("../../templates/events/consumers.tera"),
            ),
            (
                "integration/dispatcher.tera",
                include_str!("../../templates/integration/dispatcher.tera"),
            ),
        ];
        let mut violations = Vec::new();
        for (name, src) in cornucopia_only.iter().chain(mixed.iter()) {
            if src.contains("GenericClient::") {
                violations.push(format!("{name}: calls cornucopia's GenericClient directly"));
            }
            for method in METHODS {
                let call = format!(".{method}(");
                for (at, _) in src.match_indices(&call) {
                    let args = src[at + call.len()..].trim_start();
                    let only_cornucopia = cornucopia_only.iter().any(|(n, _)| n == name);
                    if only_cornucopia || args.starts_with('"') {
                        let line = src[..at].lines().count();
                        violations.push(format!("{name}:{line}: untyped `{call}`"));
                    }
                }
            }
        }
        assert!(
            violations.is_empty(),
            "hand-written SQL must go through TypedClient (issue #964):\n{}",
            violations.join("\n")
        );
    }

    #[test]
    fn worker_name_defaults_to_app_domain() {
        let config = test_config();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("common")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert_eq!(domains.len(), 1);
        assert_eq!(domains[0].worker_name, "hr-common");
        assert_eq!(domains[0].worker_lib_name, "hr_common");
    }

    #[test]
    fn explicit_worker_name_wins_over_convention() {
        let config = test_config();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert_eq!(domains[0].worker_name, "hr-payroll-worker");
        assert_eq!(domains[0].worker_lib_name, "hr_payroll_worker");
    }

    #[test]
    fn service_bindings_fallback_to_depends_on() {
        let config = test_config();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert_eq!(domains.len(), 1);
        let bindings = &domains[0].service_bindings;
        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].domain, "common");
        assert_eq!(bindings[0].binding, "COMMON");
        assert_eq!(bindings[0].service_name, "hr-common");
    }

    #[test]
    fn explicit_service_bindings_override_depends_on() {
        // `common` declares both `depends_on = ["payroll"]` and an explicit
        // `service_bindings = ["timecard"]` — the explicit list must win.
        let config = test_config();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("common"), scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let common = domains.iter().find(|d| d.name == "common").unwrap();
        assert_eq!(common.service_bindings.len(), 1);
        assert_eq!(common.service_bindings[0].domain, "timecard");
        assert_eq!(common.service_bindings[0].binding, "TIMECARD");
        assert_eq!(common.service_bindings[0].service_name, "hr-timecard");
    }

    #[test]
    fn hyperdrive_binding_and_cron_passthrough() {
        let config = test_config();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("common"), scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let payroll = domains.iter().find(|d| d.name == "payroll").unwrap();
        assert_eq!(payroll.hyperdrive_binding, "PAYROLL_DB");
        assert_eq!(payroll.cron_triggers, vec!["0 0 * * *"]);
        assert_eq!(
            payroll.custom_domain.as_deref(),
            Some("payroll.example.com/*")
        );
        assert_eq!(payroll.binding, "PAYROLL");

        let common = domains.iter().find(|d| d.name == "common").unwrap();
        assert_eq!(common.hyperdrive_binding, "HYPERDRIVE");
        assert!(common.cron_triggers.is_empty());
        assert!(common.custom_domain.is_none());
        assert_eq!(common.binding, "COMMON");
    }

    #[test]
    fn binding_names_are_uppercase_with_underscores() {
        assert_eq!(worker_binding_name("common"), "COMMON");
        assert_eq!(worker_binding_name("pay-roll"), "PAY_ROLL");
        assert_eq!(default_worker_name("hr", "payroll"), "hr-payroll");
    }

    #[test]
    fn workflow_timers_enable_scheduled_sweep_and_default_cron() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.recruiting]
label = "Recruiting"
schema_dir = "recruiting"
postgres_schema = "recruiting"
entities = ["CandidateType"]

[domains.recruiting.entity_config.CandidateType.workflow]
status_field = "candidate_status_code"
initial_state = "new"
terminal_states = ["hired", "rejected"]

[domains.recruiting.entity_config.CandidateType.workflow.timers.sla]
trigger_on_enter = "screening"
type = "deadline"
duration_hours = 48
target_state = "escalated"
"#,
        )
        .unwrap();

        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("recruiting")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert_eq!(domains.len(), 1);
        assert!(domains[0].has_workflow_timers);
        assert_eq!(domains[0].cron_triggers, vec!["*/1 * * * *"]);

        // A domain without workflow timers does not get the default cron.
        let no_timers = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
"#,
        )
        .unwrap();
        let common = build_worker_domains(
            "hr",
            &no_timers,
            vec![scaffold_domain("common")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert!(!common[0].has_workflow_timers);
        assert!(common[0].cron_triggers.is_empty());
    }

    #[test]
    fn webhooks_resolve_queue_binding_name_and_drain_cron() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.timecard]
label = "Timecard"
schema_dir = "timecard"
postgres_schema = "timecard"
entities = ["TimeEntryType"]
webhooks = true
queue_binding = "TIMECARD_WEBHOOKS"
queue_max_retries = 7
queue_max_concurrency = 10
"#,
        )
        .unwrap();

        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("timecard")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert_eq!(domains.len(), 1);
        let d = &domains[0];
        assert!(d.has_webhooks);
        assert_eq!(d.queue_binding, "TIMECARD_WEBHOOKS");
        assert_eq!(d.queue_name, "hr-timecard-webhooks");
        assert_eq!(d.queue_max_retries, 7);
        assert_eq!(d.queue_max_concurrency, Some(10));
        // Webhook-bearing domains get a periodic drain cron.
        assert_eq!(d.cron_triggers, vec!["*/1 * * * *"]);
    }

    #[test]
    fn webhooks_use_defaults_when_config_keys_absent() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
webhooks = true
"#,
        )
        .unwrap();

        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let d = &domains[0];
        assert!(d.has_webhooks);
        assert_eq!(d.queue_binding, "WEBHOOK_QUEUE");
        assert_eq!(d.queue_name, "hr-payroll-webhooks");
        assert_eq!(d.queue_max_retries, 5);
        assert_eq!(d.queue_max_concurrency, None);
        assert_eq!(d.cron_triggers, vec!["*/1 * * * *"]);

        // Webhooks default off for domains that don't opt in.
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
"#,
        )
        .unwrap();
        let common = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("common")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert!(!common[0].has_webhooks);
    }

    #[test]
    fn integration_dispatch_flag_rides_push_covered_domains() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.compensation]
label = "Compensation"
schema_dir = "compensation"
postgres_schema = "compensation"
entities = ["PayRunType"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
"#,
        )
        .unwrap();

        // Only compensation carries a push-covered entity (issue #553).
        let covered: HashSet<String> = ["compensation".to_string()].into_iter().collect();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("compensation"), scaffold_domain("common")],
            None,
            None,
            &covered,
            Default::default(),
            false,
        );
        let compensation = domains.iter().find(|d| d.name == "compensation").unwrap();
        let common = domains.iter().find(|d| d.name == "common").unwrap();
        assert!(compensation.has_integration_dispatch);
        assert!(!common.has_integration_dispatch);

        // Without extension points every worker is uncovered — flag-off
        // byte-identity.
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("compensation"), scaffold_domain("common")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert!(domains.iter().all(|d| !d.has_integration_dispatch));
    }

    /// Issue #625 PR-C: the `[[r2_buckets]]` wrangler block renders ONLY for
    /// a domain whose media provider is r2 (binding + bucket from the plan);
    /// supabase / no-media domains keep the byte-identical wrangler.
    #[test]
    fn worker_wrangler_renders_r2_buckets_only_for_r2_media_domains() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();
        let config = test_config();

        // r2 media domain: the block renders and the toml parses.
        let mut domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        domains[0].media_r2 = Some(WorkerMediaR2 {
            binding: "MEDIA_BUCKET".to_string(),
            bucket: "person-media".to_string(),
        });
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
        assert_eq!(
            parsed["r2_buckets"][0]["binding"].as_str(),
            Some("MEDIA_BUCKET")
        );
        assert_eq!(
            parsed["r2_buckets"][0]["bucket_name"].as_str(),
            Some("person-media")
        );

        // No media ⇒ no block (byte-identity with the pre-#632 wrangler).
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
        assert!(
            parsed.get("r2_buckets").is_none(),
            "no media ⇒ no r2_buckets block: {rendered}"
        );
    }

    /// Render the per-domain wrangler template and assert the TOML output.
    #[test]
    fn worker_wrangler_renders_hyperdrive_services_crons_and_routes() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let config = test_config();
        let mut domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        domains[0].domain_types_path = "../../crates/hr-domain-types".to_string();

        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");

        assert_eq!(parsed["name"].as_str(), Some("hr-payroll-worker"));
        assert_eq!(parsed["main"].as_str(), Some("build/worker/shim.mjs"));
        assert!(
            parsed["build"]["command"]
                .as_str()
                .unwrap()
                .contains("--features cloudflare-worker"),
            "build command must enable the cloudflare-worker feature"
        );
        assert_eq!(
            parsed["hyperdrive"][0]["binding"].as_str(),
            Some("PAYROLL_DB")
        );
        assert_eq!(parsed["services"][0]["binding"].as_str(), Some("COMMON"));
        assert_eq!(parsed["services"][0]["service"].as_str(), Some("hr-common"));
        assert_eq!(parsed["triggers"]["crons"][0].as_str(), Some("0 0 * * *"));
        assert_eq!(
            parsed["routes"][0]["pattern"].as_str(),
            Some("payroll.example.com/*")
        );
    }

    /// Render the per-domain wrangler template for a webhook-bearing domain and
    /// assert the Cloudflare Queues producer + consumer + drain cron.
    #[test]
    fn worker_wrangler_renders_queues_when_webhooks_enabled() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.timecard]
label = "Timecard"
schema_dir = "timecard"
postgres_schema = "timecard"
entities = ["TimeEntryType"]
webhooks = true
queue_name = "hr-timecard-webhooks"
queue_binding = "TIMECARD_WEBHOOKS"
queue_max_retries = 7
queue_max_concurrency = 10
"#,
        )
        .unwrap();

        let mut domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("timecard")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        domains[0].domain_types_path = "../../crates/hr-domain-types".to_string();

        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");

        let producers = parsed["queues"]["producers"].as_array().expect("producers");
        assert_eq!(producers.len(), 1);
        assert_eq!(producers[0]["binding"].as_str(), Some("TIMECARD_WEBHOOKS"));
        assert_eq!(producers[0]["queue"].as_str(), Some("hr-timecard-webhooks"));

        let consumers = parsed["queues"]["consumers"].as_array().expect("consumers");
        assert_eq!(consumers.len(), 1);
        assert_eq!(consumers[0]["queue"].as_str(), Some("hr-timecard-webhooks"));
        assert_eq!(consumers[0]["max_retries"].as_integer(), Some(7));
        assert_eq!(consumers[0]["max_concurrency"].as_integer(), Some(10));

        // Webhook-bearing domains get the drain cron even without workflow timers.
        assert_eq!(parsed["triggers"]["crons"][0].as_str(), Some("*/1 * * * *"));
    }

    /// The `observability` config key resolves into `WorkerDomain.observability`
    /// (default off) and emits an `[observability]` block in the wrangler only
    /// when enabled.
    #[test]
    fn worker_wrangler_renders_observability_block_only_when_enabled() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let enabled = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
observability = true
"#,
        )
        .unwrap();

        let domains = build_worker_domains(
            "hr",
            &enabled,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert!(domains[0].observability);
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
        assert_eq!(parsed["observability"]["enabled"].as_bool(), Some(true));
        assert_eq!(
            parsed["observability"]["head_sampling_rate"].as_float(),
            Some(1.0)
        );
        // Issue #960: traces on; no destinations unless configured.
        assert_eq!(
            parsed["observability"]["traces"]["enabled"].as_bool(),
            Some(true)
        );
        assert!(
            parsed["observability"]["traces"]
                .get("destinations")
                .is_none()
        );
        assert!(parsed["observability"].get("logs").is_none());

        // `observability_destinations` exports logs and traces over OTel.
        let exporting = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
observability = true
observability_destinations = ["honeycomb-traces", "grafana"]
"#,
        )
        .unwrap();
        let domains = build_worker_domains(
            "hr",
            &exporting,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
        let expected = toml::Value::Array(vec!["honeycomb-traces".into(), "grafana".into()]);
        assert_eq!(parsed["observability"]["traces"]["destinations"], expected);
        assert_eq!(parsed["observability"]["logs"]["destinations"], expected);
        assert_eq!(
            parsed["observability"]["logs"]["enabled"].as_bool(),
            Some(true)
        );

        // A domain without the key does not get the block (byte-identical to
        // the pre-observability output).
        let disabled = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
"#,
        )
        .unwrap();
        let domains = build_worker_domains(
            "hr",
            &disabled,
            vec![scaffold_domain("common")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        assert!(!domains[0].observability);
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_wrangler.tera",
            &domains[0],
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
        assert!(parsed.get("observability").is_none());
    }

    /// Issue #917: with cases on Cloudflare Workflows the gateway binds the
    /// cases worker as `CASES`, so `/api/v1/cases/*` forwards there; without
    /// them neither template mentions it.
    /// Issue #1076: the UI addresses `/api/v1/webhooks/*`; the gateway
    /// forwards it to the first gateway-bound domain with webhooks enabled.
    /// Without one the gateway renders byte-identically.
    #[test]
    fn gateway_forwards_the_webhooks_path_to_a_webhook_domain() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]

[domains.timecard]
label = "Timecard"
schema_dir = "timecard"
postgres_schema = "timecard"
entities = ["TimeEntryType"]
webhooks = true
"#,
        )
        .unwrap();
        let build = || {
            build_worker_domains(
                "hr",
                &config,
                vec![scaffold_domain("payroll"), scaffold_domain("timecard")],
                None,
                None,
                &HashSet::new(),
                Default::default(),
                false,
            )
        };
        let domains = build();
        assert_eq!(webhook_host_binding(&domains).as_deref(), Some("TIMECARD"));
        assert_eq!(
            webhook_host_binding(&domains[..1]),
            None,
            "no webhook domain"
        );
        let mut named = build();
        named[0].name = "webhooks".to_string();
        assert_eq!(
            webhook_host_binding(&named),
            None,
            "a `webhooks` domain owns the path"
        );

        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();
        let render = |binding: Option<String>, template: &str| {
            let ctx = WorkerScaffoldContext {
                compatibility_date: codegraph_config::DEFAULT_COMPATIBILITY_DATE.to_string(),
                head_sampling_rate: 1.0,
                gateway_env_sections: String::new(),
                app_name: "hr".to_string(),
                gateway_name: "hr-gateway".to_string(),
                gateway_lib_name: "hr_gateway".to_string(),
                domains: build(),
                codegraph_workflow_path: String::new(),
                type_contracts_path: String::new(),
                gateway_observability: false,
                gateway_observability_destinations: Vec::new(),
                cases_worker: None,
                webhook_host_binding: binding,
                gateway_platform: false,
                gateway_auth_routes: false,
            };
            render_template_with_project(&tera, template, &ctx, &project).unwrap()
        };
        for template in ["scaffold/gateway.tera", "scaffold/gateway_main.tera"] {
            let routed = render(Some("TIMECARD".to_string()), template);
            assert!(
                routed.contains("let binding = if domain == \"webhooks\" {\n            \"TIMECARD\".to_string()"),
                "{template}: {routed}"
            );
            let plain = render(None, template);
            assert!(!plain.contains("domain == \"webhooks\""), "{template}");
            assert!(
                plain.contains(
                    "        let binding = domain.replace('-', \"_\").to_ascii_uppercase();\n"
                ),
                "{template}"
            );
        }
    }

    #[test]
    fn gateway_binds_the_cases_worker_only_when_cases_run_on_workflows() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();
        for cases_worker in [None, Some("hr-cases".to_string())] {
            let domains = build_worker_domains(
                "hr",
                &test_config(),
                vec![scaffold_domain("payroll")],
                None,
                None,
                &HashSet::new(),
                Default::default(),
                false,
            );
            let ctx = WorkerScaffoldContext {
                compatibility_date: codegraph_config::DEFAULT_COMPATIBILITY_DATE.to_string(),
                head_sampling_rate: 1.0,
                gateway_env_sections: String::new(),
                app_name: "hr".to_string(),
                gateway_name: "hr-gateway".to_string(),
                gateway_lib_name: "hr_gateway".to_string(),
                domains,
                codegraph_workflow_path: String::new(),
                type_contracts_path: String::new(),
                gateway_observability: false,
                gateway_observability_destinations: Vec::new(),
                cases_worker: cases_worker.clone(),
                webhook_host_binding: None,
                gateway_platform: false,
                gateway_auth_routes: false,
            };
            let wrangler = render_template_with_project(
                &tera,
                "scaffold/gateway_wrangler.tera",
                &ctx,
                &project,
            )
            .unwrap();
            let parsed: toml::Value = toml::from_str(&wrangler).expect("wrangler.toml must parse");
            let services = parsed["services"].as_array().unwrap();
            let bound = services
                .iter()
                .any(|service| service["binding"].as_str() == Some("CASES"));
            assert_eq!(bound, cases_worker.is_some(), "{wrangler}");
            let gateway =
                render_template_with_project(&tera, "scaffold/gateway.tera", &ctx, &project)
                    .unwrap();
            assert_eq!(
                gateway.contains("(\"CASES\", \"hr-cases\"),"),
                cases_worker.is_some(),
                "{gateway}"
            );
        }
    }

    /// Render the gateway wrangler + workspace manifest templates.
    #[test]
    fn gateway_wrangler_and_workspace_manifest_render() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let config = test_config();
        let mut domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("common"), scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        for domain in &mut domains {
            domain.domain_types_path = "../../crates/hr-domain-types".to_string();
        }
        // No deploy shape: every domain is gateway-bound (bind-all, the
        // pre-deploy behavior) and the rendered wrangler is unchanged.
        assert!(domains.iter().all(|d| d.in_gateway));
        let ctx = WorkerScaffoldContext {
            compatibility_date: codegraph_config::DEFAULT_COMPATIBILITY_DATE.to_string(),
            head_sampling_rate: 1.0,
            gateway_env_sections: String::new(),
            app_name: "hr".to_string(),
            gateway_name: "hr-gateway".to_string(),
            gateway_lib_name: "hr_gateway".to_string(),
            domains,
            codegraph_workflow_path: String::new(),
            type_contracts_path: String::new(),
            gateway_observability: false,
            gateway_observability_destinations: Vec::new(),
            cases_worker: None,
            webhook_host_binding: None,
            gateway_platform: false,
            gateway_auth_routes: false,
        };

        let rendered =
            render_template_with_project(&tera, "scaffold/gateway_wrangler.tera", &ctx, &project)
                .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("gateway wrangler must parse");
        assert_eq!(parsed["name"].as_str(), Some("hr-gateway"));
        let services = parsed["services"].as_array().expect("services array");
        assert_eq!(services.len(), 2, "one service binding per domain");
        let bindings: Vec<&str> = services
            .iter()
            .map(|s| s["binding"].as_str().unwrap())
            .collect();
        assert!(bindings.contains(&"COMMON"));
        assert!(bindings.contains(&"PAYROLL"));

        let manifest = render_template_with_project(
            &tera,
            "scaffold/workers_workspace_cargo_toml.tera",
            &ctx,
            &project,
        )
        .unwrap();
        let parsed: toml::Value = toml::from_str(&manifest).expect("workspace manifest must parse");
        let members = parsed["workspace"]["members"].as_array().unwrap();
        let member_names: Vec<&str> = members.iter().map(|m| m.as_str().unwrap()).collect();
        assert!(member_names.contains(&"gateway"));
        assert!(member_names.contains(&"common"));
        assert!(member_names.contains(&"payroll"));
        assert_eq!(member_names.len(), 3);
        assert!(parsed["workspace"]["dependencies"].get("worker").is_some());
    }

    /// Render worker_app_state.tera: command handlers are only emitted for
    /// entities with commands, and the query-handler hooks argument is only
    /// passed when the entity has query hooks (matches the generated
    /// command.rs/query.rs `new` signatures).
    #[test]
    fn worker_app_state_guards_commands_and_query_hooks() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig {
            deployment: DeploymentConfig {
                deployment_topology: DeploymentTopology::Workers,
            },
            identity: IdentityConfig {
                hooks_api_crate: "hr_hooks_api".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let config = test_config();

        let full = scaffold_domain("common");
        let query_only = ScaffoldDomain {
            name: "compliance".to_string(),
            label: "compliance label".to_string(),
            postgres_schema: "compliance".to_string(),
            entities: vec![ScaffoldEntity {
                name: "ComplianceCheckResult".to_string(),
                module_name: "compliance_check_result".to_string(),
                domain: "compliance".to_string(),
                table_name: "compliance_check_result".to_string(),
                has_commands: false,
                append_only: false,
                has_query_hooks: false,
            }],
            has_custom_routes: false,
            has_manual_functions: false,
            has_external_functions: false,
            media: None,
        };
        let mut domains = build_worker_domains(
            "hr",
            &config,
            vec![full, query_only],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        for d in &mut domains {
            d.domain_types_path = "crates/hr-domain-types".to_string();
            d.hooks_api_path = "crates/hr-hooks-api".to_string();
        }
        let full_domain = domains.iter().find(|d| d.name == "common").unwrap();
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_app_state.tera",
            full_domain,
            &project,
        )
        .unwrap();
        assert!(
            rendered.contains("common_pay_run_commands"),
            "entity with commands must get a command handler field:\n{rendered}"
        );
        assert!(
            rendered.contains("common_pay_run_queries"),
            "entity with query hooks must get a query handler field:\n{rendered}"
        );

        let query_only_domain = domains.iter().find(|d| d.name == "compliance").unwrap();
        let rendered = render_template_with_project(
            &tera,
            "scaffold/worker_app_state.tera",
            query_only_domain,
            &project,
        )
        .unwrap();
        assert!(
            !rendered.contains("compliance_compliance_check_result_commands"),
            "query-only entity must NOT get a command handler field:\n{rendered}"
        );
        assert!(
            rendered.contains("compliance_compliance_check_result_queries"),
            "query-only entity must still get a query handler field:\n{rendered}"
        );
    }

    /// Render worker_lib.tera: cornucopia workers keep `pub mod entity;` (the
    /// routed media handlers reference `crate::entity::...` even though CRUD
    /// persistence runs through cornucopia) in addition to the cornucopia
    /// client modules.
    #[test]
    fn worker_lib_declares_entity_in_cornucopia_workers() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig {
            deployment: DeploymentConfig {
                deployment_topology: DeploymentTopology::Workers,
            },
            database: DatabaseConfig {
                persistence_provider: PersistenceProvider::Cornucopia,
                ..Default::default()
            },
            identity: IdentityConfig {
                hooks_api_crate: "hr_hooks_api".to_string(),
                ..Default::default()
            },
            ..Default::default()
        };
        let config = test_config();
        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let rendered =
            render_template_with_project(&tera, "scaffold/worker_lib.tera", &domains[0], &project)
                .unwrap();
        for needle in [
            "pub mod entity;",
            "pub mod db_client;",
            "pub mod workflow_client;",
        ] {
            assert!(
                rendered.contains(needle),
                "worker lib.rs must declare `{needle}`, got:\n{rendered}"
            );
        }
    }

    /// Regression: `hooks_api_crate` is a Rust identifier (underscores).
    /// Code contexts must reference it verbatim — `hr_hooks_api::HookRegistry`
    /// — never the hyphenated package name (invalid as a Rust path). Hyphens
    /// belong only in Cargo.toml dependency tables, where cargo normalizes.
    #[test]
    fn hook_registry_references_use_the_identifier_not_the_package_name() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        // These monolith templates need a full run context to render here, so
        // assert on their sources: the HookRegistry references must use the
        // identifier verbatim, never the `replace("_" -> "-")` package-name
        // form (invalid as a Rust path).
        for template in ["scaffold/server.tera", "scaffold/app_state.tera"] {
            let src = std::fs::read_to_string(template_dir.join(template)).unwrap();
            assert!(
                src.contains("{{ project.hooks_api_crate }}::HookRegistry"),
                "{template} must reference the crate identifier verbatim in code position"
            );
            assert!(
                !src.contains("replace(from=\"_\", to=\"-\") }}::HookRegistry"),
                "{template} must not hyphenate the crate identifier in code position"
            );
        }
    }

    use codegraph_core::types::{DeployApplicationNode, DeployDeploymentNode, DeployProfileNode};

    fn deploy_component(
        application: &str,
        name: &str,
        kind: &str,
        ordinal: usize,
    ) -> DeployComponentNode {
        DeployComponentNode {
            application: application.to_string(),
            name: name.to_string(),
            kind: kind.to_string(),
            requires: vec![],
            settings: vec![],
            env: vec![],
            designs: vec![],
            flows: vec![],
            ordinal,
        }
    }

    fn deploy_connection(application: &str, from: &str, to: &str) -> DeployConnectionNode {
        DeployConnectionNode {
            application: application.to_string(),
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    fn deploy_shape(
        components: Vec<DeployComponentNode>,
        connections: Vec<DeployConnectionNode>,
    ) -> DeployShape {
        DeployShape {
            components,
            connections,
        }
    }

    /// Deploy-model `connects` edges drive the service bindings for domains
    /// with a matching component: the edge set replaces the `depends_on`
    /// fallback entirely (a component with no outgoing edges binds nothing).
    #[test]
    fn deploy_connections_replace_the_depends_on_fallback() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]
depends_on = ["audit"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
depends_on = ["core"]
"#,
        )
        .unwrap();
        let shape = deploy_shape(
            vec![
                deploy_component("hr", "core", "api", 0),
                deploy_component("hr", "payroll", "worker", 1),
            ],
            vec![deploy_connection("hr", "core", "payroll")],
        );

        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("core"), scaffold_domain("payroll")],
            Some(&shape),
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );

        let core = domains.iter().find(|d| d.name == "core").unwrap();
        assert_eq!(core.service_bindings.len(), 1);
        assert_eq!(core.service_bindings[0].domain, "payroll");
        assert_eq!(core.service_bindings[0].binding, "PAYROLL");
        assert_eq!(core.service_bindings[0].service_name, "hr-payroll");

        // payroll's component exists but has no outgoing edges: the deploy
        // model owns its bindings, so the `depends_on` fallback is not used.
        let payroll = domains.iter().find(|d| d.name == "payroll").unwrap();
        assert!(payroll.service_bindings.is_empty());
    }

    /// Explicit `domains.toml` `service_bindings` still win over the deploy
    /// model's `connects` edges.
    #[test]
    fn explicit_config_service_bindings_win_over_deploy_connections() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]
service_bindings = ["timecard"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
"#,
        )
        .unwrap();
        let shape = deploy_shape(
            vec![
                deploy_component("hr", "core", "api", 0),
                deploy_component("hr", "payroll", "api", 1),
            ],
            vec![deploy_connection("hr", "core", "payroll")],
        );

        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("core"), scaffold_domain("payroll")],
            Some(&shape),
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );

        let core = domains.iter().find(|d| d.name == "core").unwrap();
        assert_eq!(core.service_bindings.len(), 1);
        assert_eq!(core.service_bindings[0].domain, "timecard");
        assert_eq!(core.service_bindings[0].binding, "TIMECARD");
        assert_eq!(core.service_bindings[0].service_name, "hr-timecard");
    }

    /// Edges pointing at non-domain components (the gateway, a database)
    /// produce no service bindings; domains without a matching component
    /// keep the config-derived fallback.
    #[test]
    fn non_domain_edges_produce_no_service_bindings() {
        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]
depends_on = ["audit"]
"#,
        )
        .unwrap();
        let shape = deploy_shape(
            vec![
                deploy_component("hr", "core", "api", 0),
                deploy_component("hr", "gateway", "api", 1),
                deploy_component("hr", "pg", "database", 2),
            ],
            vec![
                deploy_connection("hr", "core", "gateway"),
                deploy_connection("hr", "core", "pg"),
                deploy_connection("hr", "gateway", "pg"),
            ],
        );

        let domains = build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("core")],
            Some(&shape),
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );

        // Every outgoing edge of `core` targets a non-domain component, so
        // the deploy-derived binding list is empty (the `audit` fallback is
        // gone with the deploy model in play).
        assert!(domains[0].service_bindings.is_empty());
    }

    /// With an `api` `gateway` component in the deploy model, the gateway
    /// wrangler binds exactly the domains receiving a
    /// `connects gateway -> <component>` edge, in domain order — not all
    /// domains. Edges to non-domain components don't bind anything.
    #[test]
    fn gateway_wrangler_binds_only_domains_receiving_a_deploy_connection() {
        let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let tera = crate::template_engine::create_tera(&template_dir).unwrap();
        let project = ProjectConfig::default();

        let config = parse_domain_config_str(
            r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]

[domains.timecard]
label = "Timecard"
schema_dir = "timecard"
postgres_schema = "timecard"
entities = ["TimeEntryType"]
"#,
        )
        .unwrap();
        let shape = deploy_shape(
            vec![
                deploy_component("hr", "gateway", "api", 0),
                deploy_component("hr", "core", "api", 1),
                deploy_component("hr", "payroll", "api", 2),
                deploy_component("hr", "timecard", "worker", 3),
                deploy_component("hr", "pg", "database", 4),
            ],
            vec![
                deploy_connection("hr", "gateway", "core"),
                deploy_connection("hr", "gateway", "pg"),
                deploy_connection("hr", "gateway", "payroll"),
                deploy_connection("hr", "core", "payroll"),
            ],
        );

        let mut domains = build_worker_domains(
            "hr",
            &config,
            vec![
                scaffold_domain("core"),
                scaffold_domain("payroll"),
                scaffold_domain("timecard"),
            ],
            Some(&shape),
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        for domain in &mut domains {
            domain.domain_types_path = "../../crates/hr-domain-types".to_string();
        }
        let in_gateway: Vec<bool> = domains.iter().map(|d| d.in_gateway).collect();
        assert_eq!(in_gateway, vec![true, true, false]);

        let ctx = WorkerScaffoldContext {
            compatibility_date: codegraph_config::DEFAULT_COMPATIBILITY_DATE.to_string(),
            head_sampling_rate: 1.0,
            gateway_env_sections: String::new(),
            app_name: "hr".to_string(),
            gateway_name: "hr-gateway".to_string(),
            gateway_lib_name: "hr_gateway".to_string(),
            domains,
            codegraph_workflow_path: String::new(),
            type_contracts_path: String::new(),
            gateway_observability: false,
            gateway_observability_destinations: Vec::new(),
            cases_worker: None,
            webhook_host_binding: None,
            gateway_platform: false,
            gateway_auth_routes: false,
        };
        let rendered =
            render_template_with_project(&tera, "scaffold/gateway_wrangler.tera", &ctx, &project)
                .unwrap();
        let parsed: toml::Value = toml::from_str(&rendered).expect("gateway wrangler must parse");
        let services = parsed["services"].as_array().expect("services array");
        assert_eq!(
            services
                .iter()
                .map(|s| s["binding"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["CORE", "PAYROLL"],
            "only the deploy-connected domains get a [[services]] entry"
        );
        // `/version` and `/health/all` list only the gateway-bound domains
        // (crewbase#116): `timecard` is not in UPSTREAMS.
        let gateway =
            render_template_with_project(&tera, "scaffold/gateway.tera", &ctx, &project).unwrap();
        assert!(gateway.contains("(\"CORE\", \"hr-core\"),"), "{gateway}");
        assert!(!gateway.contains("TIMECARD"), "{gateway}");

        // Incoming edges bind nothing: `core` receives gateway->core but its
        // own bindings come only from its outgoing core->payroll edge.
        let core = ctx.domains.iter().find(|d| d.name == "core").unwrap();
        assert_eq!(
            core.service_bindings
                .iter()
                .map(|b| b.binding.as_str())
                .collect::<Vec<_>>(),
            vec!["PAYROLL"]
        );
    }

    /// The shape resolves intra-file: the first `cloudflareWorkers` profile,
    /// that profile's first deployment, and that deployment's application —
    /// even when a non-Workers profile/application pair is declared first.
    #[test]
    fn deploy_shape_resolves_first_cloudflareworkers_profile_chain() {
        fn profile(name: &str, target: &str) -> DeployProfileNode {
            DeployProfileNode {
                source_path: "svc.deploy".to_string(),
                name: name.to_string(),
                target: target.to_string(),
                defaults: vec![],
                policies: vec![],
                mappings: vec![],
                transports: vec![],
            }
        }
        fn application(name: &str, components: Vec<DeployComponentNode>) -> DeployApplicationNode {
            DeployApplicationNode {
                source_path: "svc.deploy".to_string(),
                name: name.to_string(),
                components,
                connections: vec![],
            }
        }
        fn deployment(name: &str, application: &str, profile: &str) -> DeployDeploymentNode {
            DeployDeploymentNode {
                source_path: "svc.deploy".to_string(),
                name: name.to_string(),
                application: application.to_string(),
                profile: profile.to_string(),
                configure: vec![],
            }
        }

        let model = DeployModelGraph {
            source_path: "svc.deploy".to_string(),
            applications: vec![
                application(
                    "compose-app",
                    vec![deploy_component("compose-app", "db", "database", 0)],
                ),
                application(
                    "workers-app",
                    vec![
                        deploy_component("workers-app", "gateway", "api", 0),
                        deploy_component("workers-app", "core", "api", 1),
                    ],
                ),
            ],
            profiles: vec![
                profile("compose", "dockerCompose"),
                profile("cf", "cloudflareWorkers"),
            ],
            deployments: vec![
                deployment("local", "compose-app", "compose"),
                deployment("prod", "workers-app", "cf"),
            ],
        };
        let shape = DeployShape::from_models(std::slice::from_ref(&model))
            .expect("cloudflareWorkers chain must resolve");
        assert!(shape.has_gateway());
        let component_names: Vec<&str> = shape.components.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(component_names, vec!["gateway", "core"]);

        // No CloudflareWorkers profile anywhere → no shape (config-derived
        // behavior, exactly as when no deploy file exists).
        let compose_only = DeployModelGraph {
            source_path: "other.deploy".to_string(),
            applications: model.applications.clone(),
            profiles: vec![profile("compose", "dockerCompose")],
            deployments: vec![deployment("local", "compose-app", "compose")],
        };
        assert!(DeployShape::from_models(&[compose_only]).is_none());
    }
}

#[cfg(test)]
mod postgres_schema_source_tests {
    use super::*;
    use codegraph_config::config::parse_domain_config_str;

    /// Issue #702: the workers grant list is a projection of
    /// `ScaffoldDomain.postgres_schema`, so the worker scaffold inherits the
    /// domain-key resolution from `build_scaffold_domains` — both the
    /// per-worker context and the API-key grant schema list must use the
    /// DOMAIN key even when `postgres_schema` names a different schema.
    #[test]
    fn worker_domains_inherit_the_domain_key_schema() {
        let config = parse_domain_config_str(
            r#"
[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll_legacy"
custom_routes = true
"#,
        )
        .expect("config");
        let scaffold = futures::executor::block_on(async {
            let engine = codegraph_core::mock::MockEngine::builder().build();
            let empty: Vec<crate::GenerationEntry> = vec![];
            crate::scaffold::generator::build_scaffold_domains(&engine, &config, &empty)
                .await
                .expect("scaffold domains")
        });

        let domains = build_worker_domains(
            "hr",
            &config,
            scaffold,
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
        let payroll = domains
            .iter()
            .find(|d| d.name == "payroll")
            .expect("the custom-routes worker is emitted");
        assert_eq!(
            payroll.postgres_schema, "payroll",
            "the DOMAIN key wins (#702)"
        );
        assert_ne!(payroll.postgres_schema, "payroll_legacy");
    }
}

/// Issue #671: set `has_decisions` on every worker domain whose service ops
/// invoke a `.dmn` decision service — its crate carries the decision engine
/// (the graph is read once; no decision model means no lookups).
async fn mark_decision_domains(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
    domains: &mut [WorkerDomain],
) {
    let ddd_models = db.get_ddd_models().await.unwrap_or_default();
    if !ddd_models
        .iter()
        .any(|m| !m.application.decision_models.is_empty())
    {
        return;
    }
    for domain in domains {
        let titles: Vec<String> = generation_order
            .iter()
            .filter(|entry| entry.domain == domain.name)
            .map(|entry| entry.schema_title.clone())
            .collect();
        domain.has_decisions = !crate::ddd::decisions::domain_decision_keys(
            db,
            &ddd_models,
            &titles,
            &config.defaults.type_suffix,
        )
        .await
        .is_empty();
    }
}
