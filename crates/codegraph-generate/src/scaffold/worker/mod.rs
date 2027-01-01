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

mod crates;
mod deploy;
mod domain;
#[cfg(test)]
mod tests;

pub use deploy::*;
pub use domain::*;

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::error::Result;
use crate::scaffold::generator::{build_scaffold_domains, resolve_path};
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use crate::{GenerationEntry, ProjectConfig};

use crates::*;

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
    /// The package that writes the merged OpenAPI document the gateway
    /// serves (issue #1130). `None` when the plan has no `openapi`.
    pub openapi_crate: Option<String>,
    /// The mounted routes that document leaves out, with the reason.
    pub openapi_omissions: Vec<String>,
    /// The separation-of-duties routes (issue #968) are served with the auth
    /// routes.
    pub separation_of_duties: bool,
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
    /// The plan carries the `openapi` generator (issue #1130).
    openapi: bool,
}

impl WorkerScaffoldGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            push_covered_domains: HashSet::new(),
            openapi: false,
        }
    }

    /// Emit the domain workers' OpenAPI documents and the merged one the
    /// gateway serves (issue #1130).
    pub fn with_openapi(mut self, openapi: bool) -> Self {
        self.openapi = openapi;
        self
    }

    /// Route the per-domain dispatch gating (issue #553): the same
    /// push-covered domain set the command layer's notify call sites and
    /// the dispatcher module emission use.
    pub fn with_push_covered_domains(mut self, domains: HashSet<String>) -> Self {
        self.push_covered_domains = domains;
        self
    }
}

#[async_trait]
impl GlobalGenerator for WorkerScaffoldGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::WorkerScaffold
    }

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

        let arch = crate::evt_events::architecture_for(db, project, config).await?;
        let event_placement = place_events(
            &arch,
            config,
            project,
            &scaffold_domains,
            deploy_shape.as_ref(),
        )?;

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
        let gateway_observability_destinations = observability_destinations(&domains);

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

        let operation_jobs = crate::ddd::service_ops::job_targets(db, config).await;
        attach_operation_queues(&mut domains, &operation_jobs, &app_name);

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
        let openapi_crate = self.openapi.then(|| super::openapi::crate_name(&app_name));
        for domain in &mut domains {
            domain.has_openapi = self.openapi;
            domain.openapi_crate.clone_from(&openapi_crate);
        }
        let openapi_omissions = super::openapi::omissions(config, &domains);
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
            openapi_crate,
            openapi_omissions,
            separation_of_duties: !crate::separation_of_duties::rules(config.rbac.as_ref())
                .is_empty(),
        };

        let workers_dir = self.output_dir.join("workers");
        let gateway_dir = workers_dir.join("gateway");

        // ── API-key management migrations ────────────────────────────────
        let mut files = auth_migrations(tera, project, &self.output_dir, grant_schemas)?;

        if !operation_jobs.is_empty() {
            files.extend(super::operation_jobs::migrations(
                tera,
                project,
                &self.output_dir,
            )?);
        }
        // Issue #968: the duties ledger and its functions.
        files.extend(crate::separation_of_duties::migration(
            tera,
            config,
            &self.output_dir,
        )?);

        files.push(rendered(
            tera,
            project,
            "scaffold/workers_workspace_cargo_toml.tera",
            &ctx,
            workers_dir.join("Cargo.toml"),
        )?);
        files.extend(gateway_crate_files(tera, project, &ctx, &gateway_dir)?);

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

        mark_decision_domains(db, config, generation_order, &mut ctx.domains).await;
        for domain in &ctx.domains {
            let base = workers_dir.join(&domain.name);
            files.extend(worker_crate_files(
                tera,
                project,
                config,
                domain,
                &operation_jobs,
                &base,
            )?);
        }
        if self.openapi {
            files.extend(
                super::openapi::files(
                    db,
                    config,
                    generation_order,
                    tera,
                    project,
                    &ctx,
                    &workers_dir,
                )
                .await?,
            );
        }

        Ok(files)
    }
}
