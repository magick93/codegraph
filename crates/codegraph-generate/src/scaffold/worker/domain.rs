//! One domain's worker as the scaffold templates read it.

use std::collections::HashSet;

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use super::{DeployShape, default_worker_name, resolved_worker_name, worker_binding_name};
use crate::error::Result;
use crate::scaffold::generator::{ScaffoldDomain, ScaffoldEntity};
use crate::{GenerationEntry, ProjectConfig};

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

pub(super) fn domain_has_workflow_timers(entry: &codegraph_config::DomainEntry) -> bool {
    entry
        .entity_config
        .values()
        .any(|ec| ec.workflow.as_ref().is_some_and(|wf| wf.has_timers()))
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
    /// The binding both ends use ([`crate::scaffold::operation_jobs::QUEUE_BINDING`]).
    pub operation_queue_binding: &'static str,
    /// Whether the crate carries its OpenAPI document (issue #1130).
    pub has_openapi: bool,
    /// The package that reads it ([`crate::scaffold::openapi::crate_name`]).
    pub openapi_crate: Option<String>,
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
                operation_queue_binding: crate::scaffold::operation_jobs::QUEUE_BINDING,
                has_openapi: false,
                openapi_crate: None,
            }
        })
        .collect()
}

/// Event placement (issue #505): with a non-empty `.evt`
/// architecture every queue-owning worker gains the events module
/// and the drain gains the typed-dispatch delete condition. The
/// placement hard-errors on an unplaceable queue — a broken event
/// model never half-scaffolds.
///
/// `None` without events, or (with a warning) on a non-cornucopia provider.
pub(super) fn place_events(
    arch: &crate::events::model::EventArchitecture,
    config: &DomainConfig,
    project: &ProjectConfig,
    scaffold_domains: &[ScaffoldDomain],
    deploy_shape: Option<&DeployShape>,
) -> Result<Option<crate::events::placement::EventPlacement>> {
    if arch.is_empty() {
        return Ok(None);
    }
    if !project.is_cornucopia() {
        crate::events::model::warn_once(
            "events-workers-non-cornucopia",
            "the events plane under the workers topology requires the cornucopia provider; no events modules emitted",
        );
        return Ok(None);
    }
    let worker_names: HashSet<String> = scaffold_domains.iter().map(|d| d.name.clone()).collect();
    crate::events::placement::compute_placement(arch, config, &worker_names, deploy_shape)
        .map(Some)
        .map_err(|e| crate::error::Error::Config(format!("events under workers: {e}")))
}

/// The observability destinations of every observed domain, first seen first:
/// the gateway exports to all of them.
pub(super) fn observability_destinations(domains: &[WorkerDomain]) -> Vec<String> {
    let mut destinations: Vec<String> = Vec::new();
    for dest in domains
        .iter()
        .filter(|d| d.observability)
        .flat_map(|d| &d.observability_destinations)
    {
        if !destinations.contains(dest) {
            destinations.push(dest.clone());
        }
    }
    destinations
}

/// Background operations (issue #1115): their queue and, for the re-send
/// sweep, the every-minute cron.
pub(super) fn attach_operation_queues(
    domains: &mut [WorkerDomain],
    operation_jobs: &[crate::ddd::service_ops::JobTarget],
    app_name: &str,
) {
    for domain in domains {
        if operation_jobs.iter().any(|job| job.domain == domain.name) {
            domain.operation_queue = Some(format!("{app_name}-{}-operations", domain.name));
            if !domain.cron_triggers.iter().any(|c| c == "*/1 * * * *") {
                domain.cron_triggers.push("*/1 * * * *".to_string());
            }
        }
    }
}

/// Issue #671: set `has_decisions` on every worker domain whose service ops
/// invoke a `.dmn` decision service — its crate carries the decision engine
/// (the graph is read once; no decision model means no lookups).
pub(super) async fn mark_decision_domains(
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
