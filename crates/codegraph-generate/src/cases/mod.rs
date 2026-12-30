//! Embedded CMMN case runtime (issue #873, epic #872 C1; rebased onto
//! pherolang CM1 by batch B1).
//!
//! The cases a compiled `.ddd` design application OWNS (`case "<path>";`
//! members, ADR 0014) reach the graph as
//! [`codegraph_core::types::CaseModelGraph`]s whose cases carry the
//! engine-ready `CaseDefinition` JSON — the ONE reference lowering
//! (`phero_backend_cmmn::generate_owned`) the compiler's own goldens also
//! pin. This generator makes that plane a running part of the generated app:
//!
//! - **Definitions** are embedded `include_str!` constants (the machine
//!   kernel precedent): `src/cases/definitions/{case_snake}.json`, byte for
//!   byte the lowered definition, with the FNV-1a content hash as the
//!   definition version every instance records.
//! - **Startup validation** (`CaseRuntime::new`, [`runtime`]): every
//!   embedded definition is deserialized with `cmmn-json` and validated by
//!   `CaseEngine::new`; an error NAMES the case and aborts boot (fail fast —
//!   never a silently disabled case plane).
//! - **The store** ([`migration`], `migrations/024000_case_runtime.sql`,
//!   the static band after media): `platform.case_definition`,
//!   `platform.case_instance` (the engine snapshot body + CAS `sequence` +
//!   definition version), and the projections — `case_plan_item`,
//!   `case_file_item` (aggregate references by id), `case_sentry_history` —
//!   with tenant RLS on the instance and `EXISTS`-scoped child policies.
//! - **The repository** ([`repository`], `src/cases/repository.rs`):
//!   `PgCaseRepository` implements `cmmn_engine::CaseRepository` (the
//!   engine's synchronous port) over the generated app's Postgres, in the
//!   #169 scoped session, refreshing the projections inside the save
//!   transaction.
//! - **Hosting** ([`hosts`]): the `.deploy` binding hosting the owning
//!   module names the component; no binding ⇒ the monolith app.
//!
//! Every emitted Rust/SQL body lives in a Tera template under
//! `templates/cases/` (one per output file), so follow-up batches touch
//! disjoint files.
//!
//! Presence-gated: a graph with no case models emits ZERO files (the
//! `media_storage`/`machine_kernel` pattern — registers unconditionally,
//! gates inside). The deployment projection ([`deploy`]) routes the engine
//! per target: in-host emits this Rust plane; a case hosted on Cloudflare
//! Workflows emits the TypeScript cases worker instead ([`workflows`],
//! issue #917).

pub mod authz;
pub mod cedar;
pub mod compile;
pub mod compose;
pub mod deploy;
pub mod events;
pub mod executor;
pub mod hosts;
pub mod hurl;
pub mod migration;
pub mod openapi;
pub mod repository;
pub mod routes;
pub mod runtime;
pub mod scenarios;
pub mod spec;
pub mod timers;
pub mod versions;
pub mod workflows;
pub mod workflows_compiled;
pub mod workflows_core;

use std::path::PathBuf;

use async_trait::async_trait;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::CaseModelGraph;

use crate::error::Error;
use crate::project_config::ProjectConfig;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};

pub use deploy::{CaseDeployment, CaseProjection, project_cases};
pub use events::{
    AggregateTrigger, CASE_EMISSIONS_QUEUE, CASE_EVENTS_QUEUE, CaseEmission, CaseEventPlan,
    case_event_refusals, case_events_module, plan_case_events, starts_on_create,
    trigger_for_entity,
};
pub use executor::{
    CaseExecutorPlan, case_executor_refusals, plan_case_executors, render_executor_plane,
};
pub use hosts::{CaseHost, resolve_case_hosts};
pub use migration::{
    CASE_AUTHZ_MIGRATION_FILE, CASE_RUNTIME_MIGRATION_BAND, CASE_RUNTIME_MIGRATION_FILE,
    CASE_VERSIONING_MIGRATION_FILE, case_authz_migration, case_runtime_migration,
    case_versioning_migration,
};
pub use repository::case_repository_module;
pub use runtime::case_runtime_module;
pub use scenarios::{CaseScenarios, SCENARIOS_FILE, case_scenarios, case_scenarios_module};
pub use spec::{CaseItemSpec, CaseRoleSpec, CaseSpec, case_spec};

/// The Cedar lowering's refusal of the cases' actor policy (issue #877) —
/// the `ValidationPass::check_case_authorization` source.
pub async fn case_cedar_refusal(db: &dyn GraphQuerier) -> Result<Option<String>, GraphError> {
    Ok(db
        .get_case_models()
        .await?
        .iter()
        .find_map(|model| model.cedar_refusal.clone()))
}

/// The case versioning plane's pre-generation refusals (issue #881): the
/// lock classification, then the task bindings of every OLDER deployed
/// definition (an instance pinned to one must keep its executors — a
/// version whose operation or decision no longer binds is named). The
/// driver runs this before any tree is written.
pub async fn versioned_refusals(
    db: &dyn GraphQuerier,
    config: &codegraph_config::DomainConfig,
    lock_dir: &std::path::Path,
    body: &crate::ddd::service_ops::BodyRenderContext,
) -> Result<Vec<String>, GraphError> {
    let versions = versions::plan_case_versions(db, config, lock_dir).await?;
    if !versions.refusals.is_empty() {
        return Ok(versions.refusals);
    }
    let models = db.get_case_models().await?;
    let keyed = versions::versioned_models(&models, &versions, true);
    Ok(executor::plan_case_executors_for(db, config, body, &keyed)
        .await?
        .refusals)
}

/// The case plane's deployment refusals (issue #878, epic #872 C6) — the
/// `ValidationPass::check_case_deployment` source: a case hosted on
/// `cloudflareWorkers` (or a workers run) without a `cloudflare.workflows`
/// mapping, a resolved Cloudflare Workflows hosting while its generator is
/// pending (#917/#931), or an unsupported case store is refused by name
/// before any tree is written.
pub async fn case_deployment_refusals(
    db: &dyn GraphQuerier,
    workers_topology: bool,
    database_target: crate::db::dialect::DatabaseTarget,
    workflows_preview: bool,
    workflows_runtime: crate::profile::CaseWorkflowsRuntime,
) -> Result<Vec<String>, GraphError> {
    let projection = project_cases(db, workers_topology, database_target).await?;
    let mut refusals = projection.refusals_with(workflows_preview);
    if workflows_preview && workflows_runtime == crate::profile::CaseWorkflowsRuntime::Compiled {
        let models = db.get_case_models().await?;
        for hosting in &projection.workflows {
            if let Some(case) = models
                .iter()
                .flat_map(|model| &model.cases)
                .find(|case| case.name == hosting.case)
                && let Some(refusal) = compiled_refusal(&case.name, &case.definition_json)
            {
                refusals.push(refusal);
            }
        }
    }
    Ok(refusals)
}

/// Issue #971: under `case_workflows_runtime = "compiled"` a case the
/// compiler cannot express is a named refusal — never a silent fallback to
/// the interpreter. `None` when the definition compiles.
pub fn compiled_refusal(case: &str, definition_json: &str) -> Option<String> {
    let refusals = compile::compile_case(case, definition_json).err()?;
    Some(format!(
        "case `{case}` does not compile to a native Cloudflare Workflow: {} — set \
         `case_workflows_runtime = \"interpreted\"` under `[features]` to run it on the cmmn-rs \
         interpreter, or host it in-host",
        refusals
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join("; ")
    ))
}

/// Whether the graph carries any owned case.
pub async fn graph_has_cases(db: &dyn GraphQuerier) -> Result<bool, GraphError> {
    Ok(!db.get_case_models().await?.is_empty())
}

/// Whether any owned case carries a decision task (issue #875) — gates the
/// generated app's `.dmn` evaluation dependencies.
pub async fn graph_has_case_decisions(db: &dyn GraphQuerier) -> Result<bool, GraphError> {
    Ok(db.get_case_models().await?.iter().any(|model| {
        model
            .cases
            .iter()
            .any(|case| case.plan_items.iter().any(|item| item.invokes.is_some()))
    }))
}

/// One embedded case: the hosting domain (component), the case name, its
/// definition JSON, and the content-hash version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseEntry {
    /// The hosting component name (`app` — the monolith — when no `.deploy`
    /// binding hosts the owning module).
    pub domain: String,
    /// The case name.
    pub name: String,
    /// The lowered engine `CaseDefinition` JSON.
    pub definition_json: String,
    /// FNV-1a 64-bit hex over `definition_json`.
    pub version: String,
    /// The `version "X.Y.Z"` the case declares (CM7), as written.
    pub release: Option<String>,
    /// The readable deployed name of this version (`v3`) from the cases
    /// lock (issue #970 §3); `None` before the version is locked, or for a
    /// version locked before readable names (hash-suffixed names).
    pub label: Option<String>,
    /// The compiled phero-ir `CaseDef` JSON (the versioning classification
    /// input, issue #881).
    pub case_def_json: String,
    /// The case's graph mirror (`CaseNode`) as JSON — locked per version so
    /// the static surfaces of an older definition can be re-planned.
    pub node_json: String,
}

/// Collect every embedded case, design-source then module/declaration
/// order.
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
                release: case.version.clone(),
                label: None,
                case_def_json: case.case_def_json.clone(),
                node_json: serde_json::to_string(case).unwrap_or_default(),
            });
        }
    }
    Ok(entries)
}

/// The static surface (gates, roles, case file, plan items) of every owned
/// case, in the same order as [`collect_case_entries`] (issue #874).
pub async fn collect_case_specs(db: &dyn GraphQuerier) -> Result<Vec<CaseSpec>, GraphError> {
    Ok(db
        .get_case_models()
        .await?
        .iter()
        .flat_map(|model| model.cases.iter().map(case_spec))
        .collect())
}

/// The snake_case file stem of a case name.
pub fn case_file_stem(name: &str) -> String {
    codegraph_naming::to_snake_case(name)
}

/// The embedded case runtime generator.
pub struct CaseRuntimeGenerator {
    /// The generated app root (the scenario tests land under `tests/`; the
    /// lock falls back here for a plan-less caller, issue #881).
    app_dir: PathBuf,
    /// The monolith app crate root (`docker-compose.yml` lands here).
    root_dir: PathBuf,
    /// The app's `src/` directory.
    src_dir: PathBuf,
    /// Where the committed `cases.lock.json` (and the migration hooks'
    /// source) live: the `domains.toml` directory (issue #881 review H1);
    /// `None` (a plan-less caller) falls back to the app root.
    lock_dir: Option<PathBuf>,
    /// The generated `migrations/` directory.
    migrations_dir: PathBuf,
    /// The generated `hurl/` contract directory.
    hurl_dir: PathBuf,
    /// Whether the run targets the workers topology — the edge, where cases
    /// host only on Cloudflare Workflows (issue #917).
    workers_topology: bool,
}

impl CaseRuntimeGenerator {
    /// Creates a generator writing under `app_dir`.
    pub fn new_with_base(app_dir: PathBuf, workers_topology: bool) -> Self {
        Self {
            migrations_dir: app_dir.join("migrations"),
            hurl_dir: app_dir.join("hurl"),
            src_dir: app_dir.join("src"),
            root_dir: app_dir.clone(),
            app_dir,
            lock_dir: None,
            workers_topology,
        }
    }

    /// Keeps the lock (and the migration hooks' source) in `dir` — the
    /// `domains.toml` directory.
    pub fn with_lock_dir(mut self, dir: Option<&std::path::Path>) -> Self {
        self.lock_dir = dir.map(std::path::Path::to_path_buf);
        self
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
        config: &codegraph_config::DomainConfig,
        _generation_order: &[crate::GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>, Error> {
        let entries = collect_case_entries(db).await?;
        // Case versioning (issue #881) FIRST: every deployed definition stays
        // embedded, and every per-version static surface below is planned
        // from the lock. Refusals surface pre-generation (the driver); a
        // lock that still pins a removed case refuses even with no cases
        // left (CV1).
        let lock_dir = self.lock_dir.as_deref().unwrap_or(&self.app_dir);
        let versions = versions::plan_case_versions(db, config, lock_dir).await?;
        if let Some(refusal) = versions.refusals.first() {
            return Err(Error::Config(format!("case versioning: {refusal}")));
        }
        if entries.is_empty() {
            return Ok(Vec::new());
        }
        // The deployment projection (issue #878, epic #872 C6): the engine
        // runs in-host on standalone/dockerCompose/kubernetes; the edge (until
        // the Cloudflare Workflows backend lands, #917) and an unsupported
        // case store are named refusals, surfaced pre-generation
        // by `ValidationPass::check_case_deployment` — reaching one here
        // means a plan-less caller skipped validation.
        let projection =
            project_cases(db, self.workers_topology, project.database.database_target).await?;
        if let Some(refusal) = projection
            .refusals_with(project.codegen.case_workflows_preview)
            .first()
        {
            return Err(Error::Config(format!("case deployment: {refusal}")));
        }
        for warning in &versions.warnings {
            eprintln!("warning: case versioning: {warning}");
        }
        self.warn_missing_lock(lock_dir);
        // Cloudflare Workflows (issue #917): the cases are hosted at the edge,
        // so the case plane is the TypeScript cases worker plus the shared
        // projection band — none of the in-host Rust runtime.
        let case_plane = CasePlane {
            tera,
            db,
            config,
            project,
            versions: &versions,
            entries: &entries,
            lock_dir,
        };
        match projection.workflows.first() {
            Some(hosting) => self.edge_files(&case_plane, hosting).await,
            None => self.in_host_files(&case_plane, projection.compose()).await,
        }
    }
}

/// The inputs both hostings of the case plane render from.
struct CasePlane<'a> {
    tera: &'a tera::Tera,
    db: &'a dyn GraphQuerier,
    config: &'a codegraph_config::DomainConfig,
    project: &'a ProjectConfig,
    versions: &'a versions::VersionPlan,
    entries: &'a [CaseEntry],
    lock_dir: &'a std::path::Path,
}

impl CasePlane<'_> {
    /// The executor wiring (issue #875): every service/decision task bound to
    /// generated code — per deployed version (`{case}:{hash}` keys). A
    /// refusal is surfaced pre-generation by
    /// `ValidationPass::check_case_executors` / the driver's versioned
    /// check; reaching it here means a plan-less caller skipped them.
    async fn executors(
        &self,
        keyed: &[CaseModelGraph],
    ) -> Result<executor::CaseExecutorPlan, Error> {
        let plan = executor::plan_case_executors_for(
            self.db,
            self.config,
            &crate::ddd::service_ops::BodyRenderContext::from_project(self.project),
            keyed,
        )
        .await?;
        match plan.refusals.first() {
            Some(refusal) => Err(Error::Config(format!("case executor: {refusal}"))),
            None => Ok(plan),
        }
    }

    /// The lifecycle + events plan (issue #876): aggregate triggers and the
    /// case/milestone emissions — the union over the deployed versions.
    async fn events(&self, models: &[CaseModelGraph]) -> Result<events::CaseEventPlan, Error> {
        let union = versions::versioned_models(models, self.versions, false);
        let plan = events::plan_case_events_for(
            self.db,
            self.config,
            &crate::ddd::service_ops::BodyRenderContext::from_project(self.project),
            &union,
        )
        .await?;
        if let Some(refusal) = plan.refusals.first() {
            return Err(Error::Config(format!("case events: {refusal}")));
        }
        for warning in &plan.warnings {
            eprintln!("warning: case events: {warning}");
        }
        Ok(plan)
    }

    /// The Cedar case authorization (issue #877): the upstream actor-policy
    /// sets + the case-action policies, evaluated by the generated gate.
    async fn cedar(
        &self,
        specs: &[CaseSpec],
        executors: &executor::CaseExecutorPlan,
        keyed: &[CaseModelGraph],
        case_timers: &[timers::CaseTimer],
    ) -> Result<cedar::CaseCedarPlan, Error> {
        let mut plan = cedar::case_cedar_plan_for(
            self.db,
            self.project.api_key_authz(),
            self.config.rbac.as_ref(),
            specs,
            executors,
            keyed,
        )
        .await?;
        // The timer worker (issue #878): the System principal fires exactly
        // the embedded timer listeners — of EVERY deployed version, under its
        // surface key (issue #881: a pinned instance's timers stay firable).
        plan.system_timers = case_timers
            .iter()
            .map(|timer| (timer.case.clone(), timer.item.clone()))
            .collect();
        // The host-raised domain-event and transition listeners
        // (pherolang#452): every deployed version's, under its surface key —
        // the events plan refused every listener the runtime cannot raise.
        plan.system_listeners = keyed
            .iter()
            .flat_map(|model| &model.cases)
            .flat_map(|case| {
                case.listeners
                    .iter()
                    .filter(|listener| {
                        !matches!(
                            listener.trigger,
                            codegraph_core::types::CaseListenerTriggerNode::Event { .. }
                        )
                    })
                    .map(|listener| (case.name.clone(), listener.listener.clone()))
            })
            .collect();
        match &plan.refusal {
            Some(refusal) => Err(Error::Config(format!("case authorization: {refusal}"))),
            None => Ok(plan),
        }
    }
}

impl CaseRuntimeGenerator {
    /// Warns when the output already carries a case plane but no lock names
    /// the definitions earlier generations deployed.
    fn warn_missing_lock(&self, lock_dir: &std::path::Path) {
        if versions::read_lock(lock_dir).ok().flatten().is_none()
            && self.src_dir.join("cases/mod.rs").exists()
        {
            eprintln!(
                "warning: case versioning: no {} in {} but the output already carries a case \
                 plane — the definitions earlier generations deployed are unknown, so instances \
                 pinned to them will not find their engine. Restore the committed lock (it \
                 belongs beside domains.toml, under version control) before deploying.",
                versions::CASES_LOCK_FILE,
                lock_dir.display()
            );
        }
    }

    /// The Cloudflare Workflows hosting (issue #917): the cases worker, its
    /// `cases-core` engine crate, and the lock.
    async fn edge_files(
        &self,
        plane: &CasePlane<'_>,
        hosting: &deploy::CaseWorkflowHosting,
    ) -> Result<Vec<GeneratedFile>, Error> {
        let CasePlane {
            tera,
            db,
            config,
            project,
            versions,
            entries,
            lock_dir,
        } = *plane;
        // Every deployed version stays a Workflow class of its own
        // (issue #934): an instance runs on the version it started on,
        // and the lock beside the config keeps retired versions embedded
        // while their instances run.
        let edge_entries = versions::deployed_entries(versions, entries);
        let gate = self
            .edge_gate(tera, db, config, project, versions, &edge_entries)
            .await?;
        // The edge leg of #876 (issue #934).
        let events = plane.events(&db.get_case_models().await?).await?;
        let mut files = workflows::render_workflows_plane(
            tera,
            project,
            &hosting.component,
            &edge_entries,
            &hosting.case_store,
            &workflows::operation_workers(project, config, &gate.executors),
            &events,
            &self.root_dir,
            &self.migrations_dir,
        )?;
        files.extend(workflows_core::render_cases_core(
            tera,
            project,
            &edge_entries,
            &gate,
            &self.root_dir,
        )?);
        if let Some(lock) = &versions.lock {
            files.push(GeneratedFile {
                path: lock_dir.join(versions::CASES_LOCK_FILE),
                content: versions::render_lock(lock).map_err(Error::Config)?,
            });
        }
        Ok(files)
    }

    /// The in-host hosting: the engine runs in the app process.
    async fn in_host_files(
        &self,
        plane: &CasePlane<'_>,
        compose: Option<&deploy::CaseDeployment>,
    ) -> Result<Vec<GeneratedFile>, Error> {
        let CasePlane {
            tera,
            db,
            config,
            project,
            versions,
            entries,
            lock_dir,
        } = *plane;
        let models = db.get_case_models().await?;
        let keyed = versions::versioned_models(&models, versions, true);
        let plan = plane.executors(&keyed).await?;
        let events = plane.events(&models).await?;
        if (!events.triggers.is_empty() || !events.emissions.is_empty())
            && project.database.database_target == crate::db::dialect::DatabaseTarget::Sqlite
        {
            return Err(Error::Config(
                "case events: the case plane observes aggregates or publishes emissions, \
                 which ride pgmq queues — a sqlite target has no pgmq; target postgres"
                    .to_string(),
            ));
        }
        let mut files = vec![GeneratedFile {
            path: self.src_dir.join("cases/events.rs"),
            content: case_events_module(
                tera,
                &events,
                project.codegen.event_envelope == "cloudevents",
            )?,
        }];
        for file in render_executor_plane(tera, &plan)? {
            files.push(GeneratedFile {
                path: self.src_dir.join("cases").join(file.relative),
                content: file.content,
            });
        }
        self.versioned_files(tera, lock_dir, versions, plan.has_decisions(), &mut files)?;
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/repository.rs"),
            content: case_repository_module(tera)?,
        });
        // The case API (issue #874): the authorization seam, the store
        // seam, the routes, and one hurl contract per case. The gate's specs
        // cover every deployed version (the pin selects them at runtime).
        let specs: Vec<CaseSpec> = keyed
            .iter()
            .flat_map(|model| model.cases.iter().map(case_spec))
            .collect();
        let authz_plan =
            authz::case_authz_plan(db, project.api_key_authz(), config.rbac.as_ref(), &specs)
                .await?;
        let case_timers = timers::collect_versioned_timers(versions)?;
        let cedar_plan = plane.cedar(&specs, &plan, &keyed, &case_timers).await?;
        for warning in cedar_plan.self_service_warnings(&specs) {
            eprintln!("warning: case authz: {warning}");
        }
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/authz.rs"),
            content: authz::case_authz_module(tera, &authz_plan, &cedar_plan, &specs)?,
        });
        // Two SEPARATE policy sets: the upstream actor policy (capability
        // holds only) and the case-action policies (case verbs, exercise,
        // the System principal) — no actor-policy splice reaches the latter.
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/actor_policies.cedar"),
            content: cedar::actor_policy_file(&cedar_plan),
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/case_policies.cedar"),
            content: cedar::case_policy_file(&cedar_plan, &specs),
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/pool.rs"),
            content: routes::case_pool_module(tera)?,
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/store.rs"),
            content: routes::case_store_module(tera)?,
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/routes.rs"),
            content: routes::case_routes_module(tera, &project.identity.api_version)?,
        });
        // The hurl contracts drive fresh instances: ONE per case, its latest
        // definition, paired by NAME — `specs` also carries every older
        // version under `{case}:{hash}` (PR #927 review), which gets none.
        let latest_specs = entries.iter().filter_map(|entry| {
            specs
                .iter()
                .find(|spec| spec.name == entry.name)
                .map(|spec| (spec, entry))
        });
        for (index, (spec, entry)) in latest_specs.enumerate() {
            files.push(GeneratedFile {
                path: self
                    .hurl_dir
                    .join(hurl::case_hurl_file_name(index, &spec.name)),
                content: hurl::case_hurl_contract(
                    tera,
                    &project.identity.api_version,
                    spec,
                    &entry.definition_json,
                    &authz_plan,
                )?,
            });
        }
        files.push(self.scenario_tests(tera, project, entries)?);
        self.timer_files(tera, &case_timers, &mut files)?;
        if let Some(deployment) = compose {
            files.extend(self.compose_files(tera, project, deployment)?);
        }
        self.migration_files(tera, &events, &mut files)?;
        Ok(files)
    }

    /// The derived scenario tests (issue #880): one integration test file
    /// the app's own `cargo test` runs over an in-memory repository.
    fn scenario_tests(
        &self,
        tera: &tera::Tera,
        project: &ProjectConfig,
        entries: &[CaseEntry],
    ) -> Result<GeneratedFile, Error> {
        let mut scenarios = Vec::new();
        for entry in entries {
            let derived = case_scenarios(&entry.name, &entry.definition_json)?;
            for reason in &derived.skipped {
                eprintln!(
                    "Warning: case scenarios — `{}`: {reason}; the scenario is not emitted",
                    entry.name
                );
            }
            scenarios.push(derived);
        }
        Ok(GeneratedFile {
            path: self.app_dir.join(SCENARIOS_FILE),
            content: case_scenarios_module(tera, &project.identity.lib_name, &scenarios)?,
        })
    }

    /// The timer worker and, when some deployed version arms a timer, its
    /// migrations.
    fn timer_files(
        &self,
        tera: &tera::Tera,
        case_timers: &[timers::CaseTimer],
        files: &mut Vec<GeneratedFile>,
    ) -> Result<(), Error> {
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/timers.rs"),
            content: timers::case_timers_module(tera, case_timers)?,
        });
        if let Some(sql) = timers::case_timers_migration(tera, case_timers)? {
            files.push(GeneratedFile {
                path: self.migrations_dir.join(timers::CASE_TIMERS_MIGRATION_FILE),
                content: sql,
            });
        }
        if let Some(sql) = timers::case_timer_backfill_migration(tera, case_timers)? {
            files.push(GeneratedFile {
                path: self
                    .migrations_dir
                    .join(timers::CASE_TIMER_BACKFILL_MIGRATION_FILE),
                content: sql,
            });
        }
        Ok(())
    }

    /// The dockerCompose projection: emitted only for a `dockerCompose`
    /// deployment of the hosting component.
    fn compose_files(
        &self,
        tera: &tera::Tera,
        project: &ProjectConfig,
        deployment: &deploy::CaseDeployment,
    ) -> Result<[GeneratedFile; 3], Error> {
        let app_name = &project.identity.app_name;
        Ok([
            GeneratedFile {
                path: self.root_dir.join(compose::COMPOSE_FILE),
                content: compose::compose_file(tera, deployment, app_name)?,
            },
            GeneratedFile {
                path: self.root_dir.join(compose::DOCKERFILE),
                content: compose::dockerfile(tera, deployment, app_name)?,
            },
            GeneratedFile {
                path: self.root_dir.join(compose::DOCKERIGNORE),
                content: compose::dockerignore(),
            },
        ])
    }

    /// The case gate of the Cloudflare Workflows `cases-core` crate (issue
    /// #930): the in-host `authz.rs` and Cedar policy files, planned over the
    /// deployed (latest) definitions. Automated tasks are not dispatched on
    /// the edge yet (#932), so no operation binding contributes.
    async fn edge_gate(
        &self,
        tera: &tera::Tera,
        db: &dyn GraphQuerier,
        config: &codegraph_config::config::DomainConfig,
        project: &ProjectConfig,
        versions: &versions::VersionPlan,
        entries: &[CaseEntry],
    ) -> Result<workflows_core::EdgeGate, Error> {
        // Every deployed version's static surface, an older one keyed
        // `{case}:{hash}` (the in-host H2 rule; `cases-core`'s `surface`
        // selects it by an instance's version).
        let models = versions::versioned_models(&db.get_case_models().await?, versions, true);
        let specs: Vec<CaseSpec> = models
            .iter()
            .flat_map(|model| model.cases.iter().map(case_spec))
            .collect();
        let authz_plan =
            authz::case_authz_plan(db, project.api_key_authz(), config.rbac.as_ref(), &specs)
                .await?;
        // The task bindings (issue #932): the Workflow calls each bound
        // operation over the domain worker's service binding and evaluates
        // each decision in the engine — the in-host binding table verbatim.
        let executors = executor::plan_case_executors_for(
            db,
            config,
            &crate::ddd::service_ops::BodyRenderContext::from_project(project),
            &models,
        )
        .await?;
        if let Some(refusal) = executors.refusals.first() {
            return Err(Error::Config(format!("case executor: {refusal}")));
        }
        let mut cedar_plan = cedar::case_cedar_plan_for(
            db,
            project.api_key_authz(),
            config.rbac.as_ref(),
            &specs,
            &executors,
            &models,
        )
        .await?;
        let latest = versions::latest_versions(entries);
        for entry in entries {
            let listeners = timers::timer_listeners(&entry.definition_json)
                .map_err(|error| Error::Config(format!("case `{}`: {error}", entry.name)))?;
            let surface = versions::entry_surface(entry, &latest);
            cedar_plan
                .system_timers
                .extend(listeners.into_iter().map(|item| (surface.clone(), item)));
        }
        if let Some(refusal) = &cedar_plan.refusal {
            return Err(Error::Config(format!("case authorization: {refusal}")));
        }
        Ok(workflows_core::EdgeGate {
            authz: authz::case_authz_module_for(tera, &authz_plan, &cedar_plan, &specs, true)?,
            actor_policies: cedar::actor_policy_file(&cedar_plan),
            case_policies: {
                for warning in cedar_plan.self_service_warnings(&specs) {
                    eprintln!("warning: case authz: {warning}");
                }
                cedar::case_policy_file(&cedar_plan, &specs)
            },
            executors,
        })
    }

    /// The versioned outputs (issue #881): one embedded definition per
    /// deployed version, the runtime registry, the lock beside the config,
    /// and the declared migration hooks.
    fn versioned_files(
        &self,
        tera: &tera::Tera,
        lock_dir: &std::path::Path,
        versions: &versions::VersionPlan,
        has_decisions: bool,
        files: &mut Vec<GeneratedFile>,
    ) -> Result<(), Error> {
        for case in &versions.cases {
            let last = case.versions.len().saturating_sub(1);
            for (index, version) in case.versions.iter().enumerate() {
                files.push(GeneratedFile {
                    path: self.src_dir.join("cases/definitions").join(format!(
                        "{}.json",
                        runtime::definition_file(&case.name, &version.hash, index == last)
                    )),
                    content: format!("{}\n", version.definition_json),
                });
            }
        }
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/mod.rs"),
            content: runtime::case_runtime_module_versioned(tera, versions, has_decisions)?,
        });
        if let Some(lock) = &versions.lock {
            files.push(GeneratedFile {
                path: lock_dir.join(versions::CASES_LOCK_FILE),
                content: versions::render_lock(lock).map_err(Error::Config)?,
            });
        }
        if versions.migrations.is_empty() {
            return Ok(());
        }
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/migrations/mod.rs"),
            content: runtime::case_migrations_module(tera, versions)?,
        });
        for migration in &versions.migrations {
            // The hook's SOURCE OF TRUTH lives beside the lock (the `[events]
            // handlers` precedent): scaffolded there ONCE, then copied
            // verbatim into the tree on every run — a fresh clone or a tree
            // wipe never loses a hand edit.
            let source = lock_dir
                .join(versions::CASE_MIGRATIONS_DIR)
                .join(format!("{}.rs", migration.module));
            let content = match std::fs::read_to_string(&source) {
                Ok(content) => content,
                Err(_) => {
                    let scaffold = runtime::case_migration_hook(tera, migration)?;
                    files.push(GeneratedFile {
                        path: source,
                        content: scaffold.clone(),
                    });
                    scaffold
                }
            };
            files.push(GeneratedFile {
                path: self
                    .src_dir
                    .join("cases/migrations")
                    .join(format!("{}.rs", migration.module)),
                content,
            });
        }
        Ok(())
    }

    /// The case plane's migration bands.
    fn migration_files(
        &self,
        tera: &tera::Tera,
        events: &CaseEventPlan,
        files: &mut Vec<GeneratedFile>,
    ) -> Result<(), Error> {
        files.push(GeneratedFile {
            path: self.migrations_dir.join(CASE_RUNTIME_MIGRATION_FILE),
            // The band number rides the file name; the allocator skips
            // pre-numbered files, so a static band is safe.
            content: case_runtime_migration(tera)?,
        });
        // The events band (issue #876): its own file, so the case runtime
        // band stays byte-stable for apps that already applied it.
        if let Some(sql) = events::case_events_migration(tera, events)? {
            files.push(GeneratedFile {
                path: self.migrations_dir.join(events::CASE_EVENTS_MIGRATION_FILE),
                content: sql,
            });
        }
        files.push(GeneratedFile {
            path: self.migrations_dir.join(CASE_AUTHZ_MIGRATION_FILE),
            content: case_authz_migration(tera)?,
        });
        // Versioned definitions + the audit table (issues #881, #879): its
        // own band, so every earlier case band stays byte-stable.
        files.push(GeneratedFile {
            path: self.migrations_dir.join(CASE_VERSIONING_MIGRATION_FILE),
            content: case_versioning_migration(tera)?,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tera() -> tera::Tera {
        crate::template_engine::create_tera_with_overrides(&[]).unwrap()
    }

    fn entry(domain: &str, name: &str) -> CaseEntry {
        CaseEntry {
            domain: domain.to_string(),
            name: name.to_string(),
            definition_json: "{\"id\":\"x\"}".to_string(),
            version: "0123456789abcdef".to_string(),
            release: None,
            label: None,
            case_def_json: String::new(),
            node_json: String::new(),
        }
    }

    #[test]
    fn module_embeds_one_definition_per_case() {
        let module = case_runtime_module(
            &tera(),
            &[
                entry("support", "RefundDesk"),
                entry("lending", "CommercialLoan"),
            ],
            false,
        )
        .unwrap();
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
        let sql = case_runtime_migration(&tera()).unwrap();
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
    }

    /// Byte identity across the #872 B1 restructure: the three emitted
    /// bodies moved from Rust string emitters into `templates/cases/*.tera`
    /// and must render exactly the pre-split bytes (FNV-1a pins captured
    /// from the pre-split emitters over the same entries). A deliberate
    /// template change re-pins here, with the diff enumerated in its PR.
    ///
    /// Re-pinned by issue #874 (the case API): `mod.tera` declares the
    /// `authz`/`routes`/`store` modules; `repository.tera` gains the history
    /// stamp, the claim-preserving UPSERT + append-only history refresh and
    /// the claim/claims/worklist/history reads; `migration.tera` appends the
    /// claim + actor/action columns. The B2 review then moved the module to
    /// the pooled store (`pub mod pool;`, the `CasePool` field) and the
    /// repository onto `CasePool::with_client` + the in-transaction claim
    /// guard.
    ///
    /// Then re-pinned by issue #875 (merged over B2) (epic #872 C3, the executor wiring), each a
    /// pure addition: `mod.rs` gains the `executor`/`dispatch`/
    /// `operations`/`outbox` (+ gated `decisions`) modules, the `Decision`
    /// error variant, the executor-registering `executing_engine`,
    /// `service_with_dispatch`, `settle_with`, `settle_task`,
    /// `claim_dispatches`/`finish_dispatch`, and the outbox buffer on the
    /// Postgres `service` (the private `engine` lookup it replaces is gone);
    /// `repository.rs` gains the optional dispatch buffer, its builder, and
    /// the outbox insert inside the save transaction; the migration gains
    /// the appended `platform.case_task_dispatch` block (its B3-review
    /// revision adds the `outcome`/`next_attempt_at` columns and the due
    /// index; `mod.rs` adds `record_outcome` and the conflict-retrying,
    /// claim-fenced settle/finish signatures).
    ///
    /// Re-pinned for the B3 × B2 merge: both features' additions together —
    /// `mod.tera` carries B2's `authz`/`pool`/`routes`/`store` modules beside
    /// the executor plane, whose outbox calls now run on B2's `CasePool`;
    /// `repository.tera` keeps B2's stamp + claim guard + pooled UPSERT save
    /// and adds the dispatch buffer, its builder and the outbox insert
    /// (recording the stamp's launcher) inside the SAME pooled save
    /// transaction; the migration appends B2's claim/actor block, then the
    /// outbox block (now with the `launcher_*` columns).
    ///
    /// Re-pinned by the second B3 review: `mod.tera` adds `settle_on_store`
    /// (the launcher-stamped settle), `touch_dispatch` and `verify_launcher`,
    /// and threads the buffer into `settle_retrying`; `repository.tera`
    /// passes the save's history length as the activation sequence; the
    /// migration's outbox block gains `activation_sequence` (in the key),
    /// `op_started_at`, tenant RLS, the `SECURITY DEFINER` claim function and
    /// the launcher key check.
    ///
    /// Re-pinned (migration only) by the live outbox gate: both `SECURITY
    /// DEFINER` functions now revoke `EXECUTE` from `PUBLIC` (and from
    /// `anon`/`authenticated`/`api_key` where those roles exist) — the
    /// default grant would have exposed them to every role.
    ///
    /// Re-pinned by issue #876 (lifecycle + events): `mod.tera` declares
    /// `pub mod events;`; `repository.tera` adds the in-save
    /// `events::publish_emissions` call after the projection refresh, widens
    /// the reads' `scoped` helper to `pub(super)` (the consumer's projection
    /// reads), and binds the definition upsert as `$3::text::jsonb` (the
    /// sync `postgres` client refuses a `&str` for a `jsonb` parameter — the
    /// live gate's first run caught `start_case` failing against real
    /// Postgres), and gains the `consumption` builder + the in-save
    /// `events::record_consumption` call (the ledger row and version marker
    /// commit with the update). The migration is UNCHANGED — the events
    /// schema is its own band (`024100_case_events.sql`), so the
    /// `024000_case_runtime.sql` an app already applied stays byte-stable.
    ///
    /// Re-pinned (module only) by issue #877 (Cedar case authorization):
    /// `mod.rs` gains the `CaseRuntimeError::Policies` variant and
    /// `CaseRuntime::new` validates the embedded `policies.cedar` first
    /// (`authz::validate_policies`, fail fast). Its review round then adds
    /// `repository_reads.tera`'s `key_owners` read (a pure addition). The
    /// 024000 migration stays at master's bytes: the key-owner lookup ships
    /// as its OWN file, `024200_case_authz.sql`, pinned separately
    /// (`AUTHZ_MIGRATION_HASH`) — an applied migration may never change.
    ///
    /// Re-pinned for the #876 × #877 merge: the module and repository pins
    /// are both features' additions together (no line changed on either
    /// side); the 024000 migration pin is untouched — 024100 (events) and
    /// 024200 (authz) are each their own file.
    ///
    /// Re-pinned by issue #878 (epic #872 C6), module AND repository, each
    /// a pure insertion: `mod.tera` declares `pub mod timers;`, the
    /// `CaseRuntime.timer_index` field, its construction in `new`, and
    /// `repository()` attaches it (`.with_timer_index`); `repository.tera`
    /// gains the `timer_index` field, its `None` default, the
    /// `with_timer_index` builder, and the in-save `index.refresh(...)`
    /// call after `record_consumption`. The 024000 migration pin is
    /// untouched; the due index and the worker's cross-tenant lease ship as
    /// their own `024300_case_timers.sql`.
    ///
    /// Re-pinned (module + repository) by issues #881/#879 (epic #872
    /// C9/C7). `mod.tera`: `EmbeddedDefinition` gains `release`/`latest`,
    /// the registry embeds every deployed version (oldest first) with the
    /// `latest_definition`/`definition_at` lookups, the gated `pub mod
    /// migrations;`, the `UnknownVersion` error, engines keyed by (case,
    /// version), `executing_engine_at`/`pinned_version`/`service_at`/
    /// `service_with_dispatch_at`/`record_audit`, the pinned engine on
    /// apply and settle, and the span entered across the blocking calls.
    /// `repository.tera`: the `definition_version` pin + builder, the
    /// `(name, version, hash)` definition insert (`ON CONFLICT DO NOTHING`
    /// — every deployed version keeps its row), the insert's pinned version
    /// from the runtime registry (no `case_definition` lookup), the
    /// post-commit `trace_transitions` spans, and the reads' `pinned_version`
    /// / `audit` / `stuck_cases`. The 024000 migration pin is untouched —
    /// both schema changes ship as `024400_case_versioning_audit.sql`.
    ///
    /// Re-pinned (module only) by the #881 review (H2 + LOW1): each
    /// `EmbeddedDefinition` carries its static-surface key (`surface`),
    /// `pinned_definition` resolves an instance's pin STRICTLY (the
    /// `Unpinned` error replaces the silent latest fallback), the instance
    /// paths (`apply_case`, the settles) run on the pinned definition, and the
    /// task executors register the version's own bindings
    /// (`with_task_executors(engine, name, surface, buffer)`).
    ///
    /// Re-pinned for the #878 × #881 merge (module + repository): both
    /// features' additions together, no line of either changed — `mod.tera`
    /// carries B6's `pub mod timers;`, `timer_index` field, construction and
    /// `.with_timer_index` beside B7's versioned registry (the TimerIndex is
    /// now built over the (case, version) engine map — the call is the same
    /// line); `repository.tera` carries both the `definition_version` and
    /// `timer_index` fields, defaults and builders. The 024000 pin is
    /// untouched (024300 timers and 024400 versioning are their own files).
    #[test]
    fn templates_render_the_pre_split_bytes() {
        let tera = tera();
        let entries = [
            entry("support", "RefundDesk"),
            entry("lending", "CommercialLoan"),
        ];
        let module = case_runtime_module(&tera, &entries, false).unwrap();
        let repository = case_repository_module(&tera).unwrap();
        let migration = case_runtime_migration(&tera).unwrap();
        let hash = |text: &str| codegraph_core::types::fnv1a64_hex(text.as_bytes());
        assert_eq!(
            (hash(&module), hash(&repository), hash(&migration),),
            (
                PRE_SPLIT_MODULE_HASH.to_string(),
                PRE_SPLIT_REPOSITORY_HASH.to_string(),
                PRE_SPLIT_MIGRATION_HASH.to_string(),
            )
        );
    }

    /// The `024200_case_authz.sql` bytes (issue #877) — a new file, its own
    /// pin; a change after release must ship as a NEW numbered migration.
    #[test]
    fn the_case_authz_migration_is_its_own_pinned_file() {
        let sql = case_authz_migration(&tera()).unwrap();
        assert!(sql.contains("CREATE OR REPLACE FUNCTION platform.case_api_key_owner"));
        assert!(
            !case_runtime_migration(&tera())
                .unwrap()
                .contains("case_api_key_owner")
        );
        assert_eq!(CASE_AUTHZ_MIGRATION_FILE, "024200_case_authz.sql");
        assert_eq!(
            codegraph_core::types::fnv1a64_hex(sql.as_bytes()),
            AUTHZ_MIGRATION_HASH
        );
    }

    const AUTHZ_MIGRATION_HASH: &str = "841949266ab3bd19";
    /// The `024400_case_versioning_audit.sql` bytes (issues #881, #879) — a
    /// new file, its own pin; 024000 stays frozen.
    #[test]
    fn the_case_versioning_migration_is_its_own_pinned_file() {
        let sql = case_versioning_migration(&tera()).unwrap();
        assert!(sql.contains("PRIMARY KEY (name, version, hash)"));
        assert!(sql.contains("CREATE TABLE IF NOT EXISTS platform.case_audit"));
        assert_eq!(
            CASE_VERSIONING_MIGRATION_FILE,
            "024400_case_versioning_audit.sql"
        );
        assert_eq!(
            codegraph_core::types::fnv1a64_hex(sql.as_bytes()),
            VERSIONING_MIGRATION_HASH
        );
    }

    const VERSIONING_MIGRATION_HASH: &str = "82bdd261572ad3b3";
    // Re-pinned for the warning-free sweep: the module drops the private
    // `executing_engine` wrapper nothing called (a dead-code warning).
    const PRE_SPLIT_MODULE_HASH: &str = "1e4a0beb83ea2b55";
    const PRE_SPLIT_REPOSITORY_HASH: &str = "edd63f41ead1b52e";
    const PRE_SPLIT_MIGRATION_HASH: &str = "673ff72002e93ed5";
}
