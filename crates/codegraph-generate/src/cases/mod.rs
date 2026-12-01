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
pub mod compose;
pub mod deploy;
pub mod events;
pub mod executor;
pub mod hosts;
pub mod hurl;
pub mod migration;
pub mod repository;
pub mod routes;
pub mod runtime;
pub mod scenarios;
pub mod spec;
pub mod timers;
pub mod workflows;

use std::path::PathBuf;

use async_trait::async_trait;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;

use crate::error::Error;
use crate::project_config::ProjectConfig;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};

pub use deploy::{CaseDeployment, CaseProjection, project_cases};
pub use events::{
    AggregateTrigger, CASE_EMISSIONS_QUEUE, CASE_EVENTS_QUEUE, CaseEmission, CaseEventPlan,
    case_event_refusals, case_events_module, plan_case_events, trigger_for_entity,
};
pub use executor::{
    CaseExecutorPlan, case_executor_refusals, plan_case_executors, render_executor_plane,
};
pub use hosts::{CaseHost, resolve_case_hosts};
pub use migration::{
    CASE_AUTHZ_MIGRATION_FILE, CASE_RUNTIME_MIGRATION_BAND, CASE_RUNTIME_MIGRATION_FILE,
    case_authz_migration, case_runtime_migration,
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
) -> Result<Vec<String>, GraphError> {
    Ok(project_cases(db, workers_topology, database_target)
        .await?
        .refusals_with(workflows_preview))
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
    /// The monolith app crate root (`docker-compose.yml` lands here).
    root_dir: PathBuf,
    /// The app's `src/` directory.
    src_dir: PathBuf,
    /// The generated `migrations/` directory.
    migrations_dir: PathBuf,
    /// The generated `hurl/` contract directory.
    hurl_dir: PathBuf,
    /// The generated app root (the scenario tests land under `tests/`).
    app_dir: PathBuf,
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
        config: &codegraph_config::DomainConfig,
        _generation_order: &[crate::GenerationEntry],
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>, Error> {
        let entries = collect_case_entries(db).await?;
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
        // Cloudflare Workflows (issue #917): the cases are hosted at the edge,
        // so the case plane is the TypeScript cases worker plus the shared
        // projection band — none of the in-host Rust runtime below.
        if let Some(hosting) = projection.workflows.first() {
            return workflows::render_workflows_plane(
                tera,
                project,
                &entries,
                &hosting.case_store,
                &self.root_dir,
                &self.migrations_dir,
            );
        }
        // Executor wiring (issue #875): every service/decision task bound to
        // generated code. A refusal is surfaced pre-generation by
        // `ValidationPass::check_case_executors`; reaching it here means a
        // plan-less caller skipped validation, so it is a hard error.
        let plan = plan_case_executors(
            db,
            config,
            &crate::ddd::service_ops::BodyRenderContext::from_project(project),
        )
        .await?;
        if let Some(refusal) = plan.refusals.first() {
            return Err(Error::Config(format!("case executor: {refusal}")));
        }
        // Lifecycle + events (issue #876): aggregate triggers and the
        // case/milestone emissions. Refusals surface pre-generation through
        // `ValidationPass::check_case_events`.
        let events = plan_case_events(db, config).await?;
        if let Some(refusal) = events.refusals.first() {
            return Err(Error::Config(format!("case events: {refusal}")));
        }
        for warning in &events.warnings {
            eprintln!("warning: case events: {warning}");
        }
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
            content: case_runtime_module(tera, &entries, plan.has_decisions())?,
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/repository.rs"),
            content: case_repository_module(tera)?,
        });
        // The case API (issue #874): the authorization seam, the store
        // seam, the routes, and one hurl contract per case.
        let specs = collect_case_specs(db).await?;
        let authz_plan =
            authz::case_authz_plan(db, project.api_key_authz(), config.rbac.as_ref(), &specs)
                .await?;
        // Cedar case authorization (issue #877): the upstream actor-policy
        // sets + the case-action policies, evaluated by the generated gate.
        let mut cedar_plan = cedar::case_cedar_plan(
            db,
            project.api_key_authz(),
            config.rbac.as_ref(),
            &specs,
            &plan,
        )
        .await?;
        // The timer worker (issue #878): the System principal fires exactly
        // the embedded timer listeners.
        let case_timers = timers::collect_timers(&entries)?;
        cedar_plan.system_timers = case_timers
            .iter()
            .map(|timer| (timer.case.clone(), timer.item.clone()))
            .collect();
        if let Some(refusal) = &cedar_plan.refusal {
            return Err(Error::Config(format!("case authorization: {refusal}")));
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
        for (index, (spec, entry)) in specs.iter().zip(&entries).enumerate() {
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
        // The derived scenario tests (issue #880): one integration test file
        // the app's own `cargo test` runs over an in-memory repository.
        let mut scenarios = Vec::new();
        for entry in &entries {
            let derived = case_scenarios(&entry.name, &entry.definition_json)?;
            for reason in &derived.skipped {
                eprintln!(
                    "Warning: case scenarios — `{}`: {reason}; the scenario is not emitted",
                    entry.name
                );
            }
            scenarios.push(derived);
        }
        files.push(GeneratedFile {
            path: self.app_dir.join(SCENARIOS_FILE),
            content: case_scenarios_module(tera, &project.identity.lib_name, &scenarios)?,
        });
        files.push(GeneratedFile {
            path: self.migrations_dir.join(CASE_RUNTIME_MIGRATION_FILE),
            // The band number rides the file name; the allocator skips
            // pre-numbered files, so a static band is safe.
            content: case_runtime_migration(tera)?,
        });
        // The events band (issue #876): its own file, so the case runtime
        // band stays byte-stable for apps that already applied it.
        if let Some(sql) = events::case_events_migration(tera, &events)? {
            files.push(GeneratedFile {
                path: self.migrations_dir.join(events::CASE_EVENTS_MIGRATION_FILE),
                content: sql,
            });
        }
        files.push(GeneratedFile {
            path: self.migrations_dir.join(CASE_AUTHZ_MIGRATION_FILE),
            content: case_authz_migration(tera)?,
        });
        files.push(GeneratedFile {
            path: self.src_dir.join("cases/timers.rs"),
            content: timers::case_timers_module(tera, &case_timers)?,
        });
        if let Some(sql) = timers::case_timers_migration(tera, &case_timers)? {
            files.push(GeneratedFile {
                path: self.migrations_dir.join(timers::CASE_TIMERS_MIGRATION_FILE),
                content: sql,
            });
        }
        // The dockerCompose projection: emitted only for a `dockerCompose`
        // deployment of the hosting component.
        if let Some(deployment) = projection.compose() {
            files.push(GeneratedFile {
                path: self.root_dir.join(compose::COMPOSE_FILE),
                content: compose::compose_file(tera, deployment, &project.identity.app_name)?,
            });
            files.push(GeneratedFile {
                path: self.root_dir.join(compose::DOCKERFILE),
                content: compose::dockerfile(tera, deployment, &project.identity.app_name)?,
            });
            files.push(GeneratedFile {
                path: self.root_dir.join(compose::DOCKERIGNORE),
                content: compose::dockerignore(),
            });
        }
        Ok(files)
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
    const PRE_SPLIT_MODULE_HASH: &str = "4b54d41ceef89635";
    const PRE_SPLIT_REPOSITORY_HASH: &str = "3e919640b4a1df45";
    const PRE_SPLIT_MIGRATION_HASH: &str = "673ff72002e93ed5";
}
