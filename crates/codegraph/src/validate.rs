use codegraph_config::DomainConfig;
use codegraph_core::caching_querier::CachingQuerier;
use codegraph_core::traits::GraphQuerier;
use codegraph_naming::to_snake_case;

#[derive(Debug)]
pub enum Severity {
    Error,
    Warning,
}

/// The approval states the workflow engine records
/// (`codegraph_workflow::engine::{APPROVED, REJECTED}`).
pub const WORKFLOW_APPROVAL_STATES: [&str; 2] = ["Approved", "Rejected"];

#[derive(Debug)]
pub struct ValidationIssue {
    pub severity: Severity,
    pub entity: String,
    pub check: &'static str,
    pub message: String,
}

/// The pre-generation validation options. `workers_topology` is the #663
/// topology gate; `events_producer` is the #820 slice (a) flag — both are
/// threaded from the build plan so a plan-less run (which validates with
/// monolith + flag-off defaults) cannot silently skip a refusal.
#[derive(Debug, Clone, Copy, Default)]
pub struct ValidationOptions {
    pub workers_topology: bool,
    /// The generation target — the events-producer channel binding (R12)
    /// resolves through the same dialect the events generator uses.
    pub database_target: codegraph_generate::db::dialect::DatabaseTarget,
    pub events_producer: bool,
    /// API-key authorization modes (issue #635) — the `api_key_authz`
    /// Warning check reads them.
    pub api_key_authz: codegraph_generate::profile::ApiKeyAuthz,
    /// The DSL channel substrate (issue #543) — the producer's R12 resolves
    /// channels through the same binding the events generator uses.
    pub events_transport: codegraph_generate::events::EventsTransport,
    /// The Cloudflare Workflows case backend preview (issue #917, W3): a
    /// resolved Workflows hosting is refused by name unless it is on.
    pub case_workflows_preview: bool,
    /// The edge case runtime (issue #971): under `Compiled` a Workflows-hosted
    /// case the compiler refuses fails validation by name.
    pub case_workflows_runtime: codegraph_generate::profile::CaseWorkflowsRuntime,
    /// The persistence provider (DD10, pherolang#505): checked SQL read
    /// models emit for cornucopia only, so the SeaORM default refuses them
    /// by name — the same provider a plan-less run generates with.
    pub persistence_provider: codegraph_generate::profile::PersistenceProvider,
    /// True when a build plan is known and does not carry the `rules`
    /// generator: modeled design invariants then have no enforcement plane
    /// (issue #1074 — the plane itself runs on both topologies).
    pub rules_plane_missing: bool,
}

impl ValidationOptions {
    /// The options a run validates with: everything the resolved plan
    /// decides, or the defaults of a plan-less run.
    pub fn from_plan(build_plan: Option<&crate::profile::BuildPlan>) -> Self {
        let Some(plan) = build_plan else {
            return Self::default();
        };
        Self {
            workers_topology: plan.deployment_topology
                == codegraph_generate::profile::DeploymentTopology::Workers,
            database_target: plan.database_target(),
            events_producer: plan.events_producer,
            api_key_authz: plan.api_key_authz,
            events_transport: plan.events_transport,
            case_workflows_preview: plan.case_workflows_preview,
            case_workflows_runtime: plan.case_workflows_runtime,
            persistence_provider: plan.persistence_provider,
            rules_plane_missing: !plan.has_domain_gen("rules"),
        }
    }
}

pub struct ValidationPass;

impl ValidationPass {
    /// The validation pass at the MONOLITH topology (the default; the 12
    /// node-free test callers). See [`Self::run_with_options`].
    pub async fn run(db: &dyn GraphQuerier, config: &DomainConfig) -> Vec<ValidationIssue> {
        Self::run_with_options(db, config, ValidationOptions::default()).await
    }

    /// The validation pass with the deployment topology threaded (issue
    /// #663 review): the injected-scope `when` refusal is a
    /// topology-dependent check, and the pre-generation pass must see it
    /// or a workers + injected-guard run fails validation, collects the
    /// refusal non-fatally in the domain phase, and exits 0 with the
    /// modeled action surface silently missing.
    ///
    /// The events-producer flag stays OFF here (the historical signature);
    /// the driver uses [`Self::run_with_options`].
    pub async fn run_with_topology(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        workers_topology: bool,
    ) -> Vec<ValidationIssue> {
        Self::run_with_options(
            db,
            config,
            ValidationOptions {
                workers_topology,
                events_producer: false,
                ..ValidationOptions::default()
            },
        )
        .await
    }

    /// The full pre-generation pass (issue #820 slice a adds the
    /// `events_producer` flag).
    pub async fn run_with_options(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        options: ValidationOptions,
    ) -> Vec<ValidationIssue> {
        // A check that cannot read the graph reports nothing, so the reads
        // are watched here: a failed one is an Error of its own.
        let watched = CachingQuerier::new(db);
        let db: &dyn GraphQuerier = &watched;
        type Check<'a> = std::pin::Pin<Box<dyn Future<Output = Vec<ValidationIssue>> + Send + 'a>>;
        let workers_topology = options.workers_topology;
        // Every check is independent; the issues are reported in list order.
        // Each future is boxed as it is built, so the list keeps this
        // function's poll frame small however many checks it holds.
        let checks: Vec<Check<'_>> = vec![
            Box::pin(Self::check_codelists(db)),
            Box::pin(Self::check_ref_targets(db, config)),
            Box::pin(Self::check_fk_targets(db, config)),
            Box::pin(Self::check_composition_depth(db, config)),
            Box::pin(Self::check_circular_entity_refs(db, config)),
            Box::pin(Self::check_phantom_fk_columns(db, config)),
            Box::pin(Self::check_namespace_imports_declared(db, config)),
            Box::pin(Self::check_namespace_import_dependencies(db, config)),
            Box::pin(Self::check_namespace_domain_conflicts(db, config)),
            Box::pin(Self::check_service_op_surface(db, config)),
            Box::pin(Self::check_status_bypass(db, config)),
            Box::pin(async { Self::check_required_approvals(config) }),
            Box::pin(Self::check_repository_queries(db)),
            Box::pin(Self::check_repository_sql(
                db,
                config,
                options.persistence_provider,
            )),
            Box::pin(Self::check_service_op_bodies(db, config)),
            Box::pin(Self::check_transition_bindings(db, config)),
            Box::pin(Self::check_service_op_guards(
                db,
                config,
                workers_topology,
                options.database_target
                    == codegraph_generate::db::dialect::DatabaseTarget::Postgres,
            )),
            Box::pin(Self::check_invariants(
                db,
                config,
                options.rules_plane_missing,
            )),
            Box::pin(Self::check_child_add_parent_load(db, config)),
            Box::pin(Self::check_aggregate_boundaries(db, config)),
            Box::pin(Self::check_service_op_throws(db, config)),
            Box::pin(Self::check_projection_boundaries(db, config)),
            Box::pin(Self::check_machine_kernel(db, config)),
            Box::pin(Self::check_machine_read_model(db, config)),
            Box::pin(Self::check_event_producers(
                db,
                config,
                options.events_producer,
                workers_topology,
                options.database_target,
                options.events_transport,
            )),
            Box::pin(Self::check_sole_identity_fk_collisions(db)),
            Box::pin(Self::check_api_key_authz(db, config, options.api_key_authz)),
            Box::pin(Self::check_optimistic_lock(db, config)),
            Box::pin(Self::check_separation_of_duties(
                db,
                config,
                workers_topology,
            )),
            Box::pin(Self::check_search_filters(db)),
            Box::pin(Self::check_mox_ops(db, config)),
            Box::pin(Self::check_case_executors(db, config, &options)),
            Box::pin(Self::check_case_events(db, config, &options)),
            Box::pin(Self::check_case_authorization(db, &options)),
            Box::pin(Self::check_rbac_role_actors(db, config)),
            Box::pin(Self::check_rbac_unreachable_actors(db, config)),
            Box::pin(Self::check_case_deployment(db, &options)),
            Box::pin(Self::check_event_transports(db, &options)),
            Box::pin(Self::check_entity_lifecycle(db, config)),
            Box::pin(Self::check_service_op_composites(db, config, &options)),
            Box::pin(Self::check_child_op_routes(db, config)),
        ];
        let mut issues: Vec<ValidationIssue> = futures::future::join_all(checks)
            .await
            .into_iter()
            .flatten()
            .collect();
        if let Err(error) = watched.check_reads() {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                entity: "(graph)".to_string(),
                check: "graph_read",
                message: format!("a graph read failed during validation: {error}"),
            });
        }
        issues
    }

    /// Composite service operations (issue #1104, pherolang#525): every
    /// composite the planner cannot lower is a named Error before any tree is
    /// written, never an operation that silently emits no API surface.
    async fn check_service_op_composites(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        options: &ValidationOptions,
    ) -> Vec<ValidationIssue> {
        let body = codegraph_generate::ddd::service_ops::BodyRenderContext {
            workers_topology: options.workers_topology,
            api_key_authz: options.api_key_authz,
            ..Default::default()
        };
        let Ok(refusals) =
            codegraph_generate::ddd::service_ops::composite_refusals(db, config, &body).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(service op composite)".into(),
                check: "service_op_composite",
                message,
            })
            .collect()
    }

    /// `child_op_route` (Warning, issue #1109): a non-protected aggregate
    /// child operation that gets no route is named with the reason and the
    /// fix — a child operation never vanishes silently.
    async fn check_child_op_routes(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        codegraph_generate::ddd::service_ops::contained::child_op_route_gaps(db, config)
            .await
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Warning,
                entity: "(child operation)".to_string(),
                check: "child_op_route",
                message,
            })
            .collect()
    }

    /// `entity_lifecycle` (Error, issue #1049 slice C): a `.ddd` lifecycle's
    /// propagation the planes cannot lower — `SoftCascade` over a contained
    /// entity that does not soft-delete — refuses the run BEFORE any tree is
    /// written (the tree builder plans nothing for it).
    async fn check_entity_lifecycle(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let refusals =
            match codegraph_generate::lifecycle_propagation::propagation_refusals(db, config).await
            {
                Ok(refusals) => refusals,
                Err(error) => vec![format!(
                    "lifecycle propagation could not be planned: {error}"
                )],
            };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(entity lifecycle)".to_string(),
                check: "entity_lifecycle",
                message,
            })
            .collect()
    }

    /// `rbac_role_actors` (Error, issue #239): a `[rbac.role_actors]` entry
    /// naming an actor the ingested policy does not declare. The resolver
    /// keeps only declared actors, so the role would silently hold nothing
    /// in the handler arms, the case gate and the IFML hydration. Silent
    /// without a mapping; a mapping with no policy at all names every actor.
    async fn check_rbac_role_actors(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        if config
            .rbac
            .as_ref()
            .and_then(|rbac| rbac.role_actors.as_ref())
            .is_none()
        {
            return Vec::new();
        }
        let actor_names: Vec<String> = db
            .get_actors()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|actor| actor.name)
            .collect();
        codegraph_generate::authz::unknown_role_actors(config.rbac.as_ref(), &actor_names)
            .into_iter()
            .map(|(role, actor)| ValidationIssue {
                severity: Severity::Error,
                entity: "(rbac)".to_string(),
                check: "rbac_role_actors",
                message: format!(
                    "[rbac.role_actors] maps role `{role}` to actor `{actor}`, which no \
                     ingested actor policy declares (pass the policy with --actor-files, an \
                     inline .mox actors block or an .ifml import, or fix the name)"
                ),
            })
            .collect()
    }

    /// `rbac_unreachable_actor` (Warning, crewbase#103): a human actor whose
    /// permits no session role can hold. A session acts as the actors its
    /// role maps to (`[rbac.role_actors]`, else the snake_case convention)
    /// and inherits through `extends`; an actor outside that closure gets no
    /// arm in any authorize fn, so its grants are dead for JWT sessions.
    /// Silent without a policy.
    async fn check_rbac_unreachable_actors(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let actors = db.get_actors().await.unwrap_or_default();
        codegraph_generate::authz::unreachable_actors(config.rbac.as_ref(), &actors)
            .into_iter()
            .map(|actor| ValidationIssue {
                severity: Severity::Warning,
                entity: "(rbac)".to_string(),
                check: "rbac_unreachable_actor",
                message: codegraph_generate::authz::unreachable_actor_message(&actor),
            })
            .collect()
    }

    /// Case deployment projection (issue #878, epic #872 C6): the engine
    /// runs in-host on `standalone`/`dockerCompose`/`kubernetes`; a case
    /// hosted on `cloudflareWorkers` — or a workers run, which IS the edge —
    /// hosts on Cloudflare Workflows only through a `cloudflare.workflows`
    /// mapping (#917) and is refused by NAME otherwise (upstream CM5: durable
    /// state + timers), as is a resolved Workflows hosting until its
    /// generator lands (#931) and an unsupported case store. Runs in BOTH
    /// topologies.
    async fn check_case_deployment(
        db: &dyn GraphQuerier,
        options: &ValidationOptions,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::cases::case_deployment_refusals(
            db,
            options.workers_topology,
            options.database_target,
            options.case_workflows_preview,
            options.case_workflows_runtime,
        )
        .await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(case deployment)".to_string(),
                check: "case_deployment",
                message,
            })
            .collect()
    }

    /// `.deploy` channel transport bindings (pherolang#462): a selected
    /// deployment that places a channel on a broker the generated app does
    /// not deliver over (`events_transport`) is refused by name.
    async fn check_event_transports(
        db: &dyn GraphQuerier,
        options: &ValidationOptions,
    ) -> Vec<ValidationIssue> {
        let Ok(deploys) = db.get_deploy_models().await else {
            return Vec::new();
        };
        codegraph_generate::events::transports::transport_binding_refusals(
            &deploys,
            options.workers_topology,
            options.events_transport,
        )
        .into_iter()
        .map(|message| ValidationIssue {
            severity: Severity::Error,
            entity: "(deploy transports)".to_string(),
            check: "event_transport_binding",
            message,
        })
        .collect()
    }

    /// Case lifecycle + events (issue #876, epic #872 C4; pherolang#452):
    /// every host-raised listener the reference lowering generated for a
    /// case's external triggers (a bare `.evt` on-part, an unobserved machine
    /// transition, a domain event) is a named refusal until the runtime
    /// raises it — on BOTH topologies (the edge does not raise them either).
    async fn check_case_events(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        options: &ValidationOptions,
    ) -> Vec<ValidationIssue> {
        let body = codegraph_generate::ddd::service_ops::BodyRenderContext {
            workers_topology: options.workers_topology,
            api_key_authz: options.api_key_authz,
            ..Default::default()
        };
        let Ok(refusals) = codegraph_generate::cases::case_event_refusals(db, config, &body).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(case events)".to_string(),
                check: "case_events",
                message,
            })
            .collect()
    }

    /// Case authorization (issue #877, epic #872 C5): the cases' actor
    /// policy must lower to Cedar through the ONE upstream lowering
    /// (`phero_backend_cedar`). Its refusal (a session-kind grant, a `when`
    /// outside Cedar's decidable subset) is a HARD error naming why —
    /// before any tree is written, never a policy-less case gate.
    async fn check_case_authorization(
        db: &dyn GraphQuerier,
        options: &ValidationOptions,
    ) -> Vec<ValidationIssue> {
        if options.workers_topology {
            return Vec::new();
        }
        let Ok(refusal) = codegraph_generate::cases::case_cedar_refusal(db).await else {
            return Vec::new();
        };
        refusal
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(case authorization)".to_string(),
                check: "case_authorization",
                message,
            })
            .collect()
    }

    /// Case task executors (issue #875, epic #872 C3): every case `service`
    /// task's `executeRef` must resolve to a generated, callable action route
    /// (through `routes_for_entity`, the handler plane's own resolver), and
    /// every `decision` task to an embedded `.dmn` decision service. An
    /// unbindable task is a HARD error naming the case, the task and the
    /// reason — before any tree is written. Under the workers topology the
    /// case plane is not emitted (epic #872 C6), so nothing is checked.
    ///
    /// Plans with the generation-time route context: the topology and the
    /// API-key modes ride the options exactly as `from_project` sets them;
    /// the context's remaining fields (crate name, DTO casing, ux sort) only
    /// shape rendered text and never decide a refusal.
    async fn check_case_executors(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        options: &ValidationOptions,
    ) -> Vec<ValidationIssue> {
        // Both topologies: under workers the cases run on Cloudflare
        // Workflows, which binds the same task table (issue #932).
        let body = codegraph_generate::ddd::service_ops::BodyRenderContext {
            workers_topology: options.workers_topology,
            api_key_authz: options.api_key_authz,
            ..Default::default()
        };
        let Ok(refusals) =
            codegraph_generate::cases::case_executor_refusals(db, config, &body).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(case executor)".to_string(),
                check: "case_executor",
                message,
            })
            .collect()
    }

    /// `api_key_authz` (Warning, issue #635): under `api_key_mode =
    /// "bypass"` the service ops whose grant `when` / `never_both` gates
    /// API-key sessions skip; under `"agent"` the capabilities no
    /// agent-admitting grant holds. Advisory — the mode is the consumer's
    /// choice, the warning makes its consequence visible.
    async fn check_api_key_authz(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        authz: codegraph_generate::profile::ApiKeyAuthz,
    ) -> Vec<ValidationIssue> {
        let mut messages =
            codegraph_generate::ddd::service_ops::api_key_authz_warnings(db, config, authz)
                .await
                .unwrap_or_default();
        messages.extend(
            codegraph_generate::ddd::service_ops::session_kind_never_both_warnings(db, authz)
                .await
                .unwrap_or_default(),
        );
        messages
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Warning,
                entity: "(api-key authorization)".to_string(),
                check: "api_key_authz",
                message,
            })
            .collect()
    }

    /// `sole_identity_fk_collision` (Warning, issue #821): a class with
    /// exactly ONE `id` feature keeps that feature as its OWN column (the
    /// declared datatype forced to `UUID`); the generated surrogate `id UUID`
    /// stays the primary key and the target of every FK, and the feature is
    /// UNIQUE (per tenant) in the DDL. When the feature's
    /// column is spelled exactly like the parent-FK column child tables
    /// derive for the class (`codegraph_naming::child_parent_fk_column` —
    /// the ONE helper the child/DDL planes use), the same name means two
    /// different things: the business id on the root table, the surrogate
    /// reference on every child table. Name-based binders (event payloads,
    /// `?include=`, hand-written handlers) cannot tell them apart. Advisory
    /// only.
    async fn check_sole_identity_fk_collisions(db: &dyn GraphQuerier) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let Ok(schemas) = db.list_schemas(None).await else {
            return issues;
        };
        for schema in schemas.iter().filter(|s| s.is_entity) {
            if schema.pg_table_name().is_empty() {
                continue;
            }
            let props = match schema.domain.as_deref() {
                Some(domain) => db.get_properties_in_domain(&schema.title, domain).await,
                None => db.get_properties(&schema.title).await,
            };
            let Ok(props) = props else {
                continue;
            };
            // Composite natural keys (2+ `id` features) keep their declared
            // mapping and are not the surrogate-looking shape. The column
            // comes from the ONE derivation the DDL's UNIQUE index reads.
            let Some(column) = codegraph_generate::db::ddl::sole_identity_column(&props) else {
                continue;
            };
            let Some(sole) = props.iter().find(|p| p.is_id) else {
                continue;
            };
            let derived_fk = codegraph_naming::child_parent_fk_column(&schema.pg_table_name());
            if column != derived_fk {
                continue;
            }
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: schema.title.clone(),
                check: "sole_identity_fk_collision",
                message: format!(
                    "class `{}`: the sole `id` feature `{}` is stored as its own column `{column}` \
                     (a UUID business id), but `{column}` is also the column every child table of \
                     `{}` uses to reference the generated surrogate `id` primary key — the same \
                     name carries two different values. Rename the feature (e.g. `{}Number`) so \
                     name-based binding cannot confuse them (issue #821)",
                    schema.title,
                    sole.name,
                    schema.pg_table_name(),
                    lower_camel(&schema.pg_table_name()),
                ),
            });
        }
        issues
    }

    /// Events producer bindings (issue #820 slice a): when the profile
    /// enables `events_producer`, every `.ddd` service-op `emits` binding
    /// must lower onto its `.evt` payload. Refusals are HARD errors
    /// (`docs/events-producer.md`); warnings are advisory. Flag OFF ⇒ this
    /// check contributes NOTHING (byte-identical, and doctor is the
    /// diagnostic surface).
    async fn check_event_producers(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        events_producer: bool,
        workers_topology: bool,
        database_target: codegraph_generate::db::dialect::DatabaseTarget,
        events_transport: codegraph_generate::events::EventsTransport,
    ) -> Vec<ValidationIssue> {
        if !events_producer {
            return Vec::new();
        }
        let Ok(report) = codegraph_generate::events::producer::plan_for_graph_with(
            db,
            config,
            workers_topology,
            database_target,
            codegraph_generate::events::TransportSelection {
                transport: events_transport,
                app_name: String::new(),
            },
        )
        .await
        else {
            // A graph/lowering failure is reported by its own check; never
            // invent a producer diagnostic from it.
            return Vec::new();
        };
        let mut issues = Vec::new();
        for refusal in report.refusals {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                entity: "(events producer)".to_string(),
                check: "events_producer",
                message: refusal.sentence(),
            });
        }
        for warning in report.warnings {
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: "(events producer)".to_string(),
                check: "events_producer",
                message: warning.sentence(),
            });
        }
        issues
    }

    /// Machine read models (issue #824): a machine-bearing design whose
    /// query plane exposes no unscoped `find_by_id` gets NO read model —
    /// the route module used to be rendered regardless, and a consumer's
    /// build failed on the method that does not exist (`E0599`). The
    /// withholding is VISIBLE as a Warning naming the class and the
    /// reason — never a silent omission. The kernel (registry embed,
    /// seed, guards) is untouched; only the read model is withheld.
    /// Optimistic locking (issue #1091): a versioned entity's model must not
    /// already declare a `lock_version` feature (the generated column would
    /// collide with it).
    async fn check_optimistic_lock(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        codegraph_generate::lifecycle::lock_version_refusals(db, config)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(optimistic lock)".to_string(),
                check: "optimistic_lock",
                message,
            })
            .collect()
    }

    async fn check_machine_read_model(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        codegraph_generate::machines::machine_read_model_withheld_warnings(db, config)
            .await
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Warning,
                entity: "(machine read model)".to_string(),
                check: "machine_read_model",
                message,
            })
            .collect()
    }

    /// Machine kernel (issue #815): every referenced machine must be
    /// structurally valid (the restingstate `validate_machine_json`
    /// boundary) and every machine state must be a value of its bound
    /// codelist enum (the enum correspondence is ours — the artifact
    /// validates machine-internal structure only). A broken machine
    /// refuses the run BEFORE any tree is written (the DD9
    /// `query_refusals` posture).
    async fn check_machine_kernel(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::machines::machine_kernel_refusals(db, config).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(machine kernel)".to_string(),
                check: "machine_kernel",
                message,
            })
            .collect()
    }

    /// Declared `throws` vocabularies (DD7, issue #665): every entry must
    /// resolve against the shared error derivation. An entry naming no
    /// prelude error and no declared variant is a HARD error naming the op
    /// and the entry — the `body_refusals` posture, before any tree is
    /// written.
    async fn check_service_op_throws(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::ddd::service_ops::throws_refusals(db, config).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(service op throws)".to_string(),
                check: "service_op_throws",
                message,
            })
            .collect()
    }

    /// Executable service-op statement bodies (issue #662): every bodied
    /// operation must lower into the generated action handler. A construct
    /// outside the documented subset is a HARD error naming the op and the
    /// construct — the generator's own refusal is collected non-fatally by
    /// the domain phase, so this pre-generation pass is what makes it fail
    /// BEFORE any tree is written (the DD9 `query_refusals` precedent).
    async fn check_service_op_bodies(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::ddd::service_ops::body_refusals(db, config).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(service op body)".to_string(),
                check: "service_op_body",
                message,
            })
            .collect()
    }

    /// Projection read models (issue #768): every projection boundary's
    /// `from_row` constructor must plan — a select that matches no response
    /// field, a derive expression outside the arithmetic subset, or a lossy
    /// adaptation is a HARD error naming the boundary + member, before any
    /// tree is written.
    async fn check_projection_boundaries(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) =
            codegraph_generate::ddd::boundary_derive::projection_refusals(db, config).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(projection boundary)".to_string(),
                check: "projection_boundary",
                message,
            })
            .collect()
    }

    /// `search_filter` (Error, issue #1085): a `.ddd` search filter the list
    /// endpoint cannot serve — naming no stored property, or a many-valued
    /// one — refuses the run before any tree is written, instead of being
    /// dropped so the declared filter answers 400 at runtime.
    async fn check_search_filters(db: &dyn GraphQuerier) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::ddd::design::search_filter_refusals(db).await else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "ddd".to_string(),
                check: "search_filter",
                message,
            })
            .collect()
    }

    /// The mox behavior plane (issue #916): an op or derived feature outside
    /// the emitted subset fails the run BEFORE any tree, so the domain-types
    /// scaffold never declares a `mox_types` module that is not written.
    async fn check_mox_ops(db: &dyn GraphQuerier, config: &DomainConfig) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::ddd::mox_ops::mox_op_refusals(db, config).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(mox ops)".to_string(),
                check: "mox_ops",
                message,
            })
            .collect()
    }

    /// Injected-scope `when` guards (issue #663): every guarded operation's
    /// injected paths must resolve and the whole condition must lower. The
    /// same hard-error posture as `check_service_op_bodies` — the generator
    /// collects its own refusal non-fatally, so this pre-generation pass is
    /// what makes it fail BEFORE any tree is written.
    async fn check_service_op_guards(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        workers_topology: bool,
        postgres: bool,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) =
            codegraph_generate::ddd::service_ops::guard_refusals(db, config, workers_topology)
                .await
        else {
            return Vec::new();
        };
        let routes = codegraph_generate::ddd::service_ops::operations_route_refusals(db, config)
            .await
            .unwrap_or_else(|e| vec![e.to_string()]);
        // Issue #1115: the config half of a background operation.
        refusals
            .into_iter()
            .chain(routes)
            .chain(
                codegraph_generate::ddd::service_ops::background_config_refusals(config, postgres),
            )
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(service op guard)".to_string(),
                check: "service_op_guard",
                message,
            })
            .collect()
    }

    /// `[rbac.separation_of_duties]` (issue #968): a rule whose two sides
    /// never meet on one record would silently guard nothing, so it fails
    /// before any tree is written.
    async fn check_separation_of_duties(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        workers_topology: bool,
    ) -> Vec<ValidationIssue> {
        codegraph_generate::ddd::service_ops::separation_refusals(db, config, workers_topology)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(separation of duties)".to_string(),
                check: "separation_of_duties",
                message,
            })
            .collect()
    }

    /// Collection-level child `add` parent loads (issue #692): every
    /// lowered `add` must resolve the parent's plain by-id query slot —
    /// the handler renders a parent load-or-404 BEFORE the create, so the
    /// method it calls must provably exist. Same hard-error posture (the
    /// `check_service_op_guards` precedent): a parent with no plain
    /// `find_by_id`, and a cross-domain parent, fail BEFORE any tree is
    /// written.
    async fn check_child_add_parent_load(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let Ok(refusals) =
            codegraph_generate::ddd::service_ops::child_parent_load_refusals(db, config).await
        else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "(child op parent load)".to_string(),
                check: "child_op_parent_load",
                message,
            })
            .collect()
    }

    /// Authored aggregate boundaries (DD4, issue #666 slice 4b): the
    /// authored verdict and the config/route plane disagree — WARN only
    /// (the `dead_surface_warnings` posture; the routing itself consumes
    /// the authored verdict, so the WARN records the override or the
    /// unresolvable shape, it never blocks).
    async fn check_aggregate_boundaries(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let warnings =
            codegraph_generate::ddd::aggregate::aggregate_boundary_warnings(db, config).await;
        warnings
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Warning,
                entity: "(aggregate boundary)".to_string(),
                check: "aggregate_boundary",
                message,
            })
            .collect()
    }

    /// DD9 typed repository queries (issue #659): every query-carrying
    /// declared operation must lower to a parameterized store query. A
    /// construct outside the documented subset is a HARD error naming the
    /// repository, the operation, and the construct — the upstream consumer
    /// contract forbids silently broadening the result set, and the
    /// generator's own error would only surface after files were written.
    async fn check_repository_queries(db: &dyn GraphQuerier) -> Vec<ValidationIssue> {
        let Ok(refusals) = codegraph_generate::ddd::design::query_refusals(db).await else {
            return Vec::new();
        };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "ddd".to_string(),
                check: "repository_query",
                message,
            })
            .collect()
    }

    /// Checked SQL repository queries (DD10, pherolang#505): every `sql`
    /// operation's statement is checked against the physical schema
    /// codegraph derives — unknown tables and columns, ill-typed
    /// expressions, a column type that cannot fill its DTO member, and a
    /// nullable column bound to a required member are HARD errors naming
    /// the repository, the operation, and the `.sql` file. Under the SeaORM
    /// provider the operation itself refuses (no emitter exists there).
    async fn check_repository_sql(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        provider: codegraph_generate::profile::PersistenceProvider,
    ) -> Vec<ValidationIssue> {
        let cornucopia = provider == codegraph_generate::profile::PersistenceProvider::Cornucopia;
        let refusals =
            match codegraph_generate::ddd::repository_sql::sql_refusals(db, config, cornucopia)
                .await
            {
                Ok(refusals) => refusals,
                Err(error) => vec![format!(
                    "checked SQL repository queries could not be checked: {error}"
                )],
            };
        refusals
            .into_iter()
            .map(|message| ValidationIssue {
                severity: Severity::Error,
                entity: "ddd".to_string(),
                check: "repository_sql",
                message,
            })
            .collect()
    }

    /// Design invariants (DD5, issue #666 slice 2): every authored
    /// `invariant <expr>;` must lower into a typed predicate fn. A
    /// construct outside the closed subset is a HARD error naming the
    /// domain, the class, the invariant index, and the construct — the
    /// generator emits refused invariants NOWHERE, so this pre-generation
    /// pass is what makes the refusal fail BEFORE any tree is written (the
    /// `check_service_op_bodies` posture).
    ///
    /// The enforcement half: the predicate fns and every handler call
    /// site live in the `rules` generator's plane (emitted per domain
    /// worker under the workers topology — issue #1074), so a build plan
    /// that does not carry `rules` enforces NO modeled invariant. That gap
    /// is made VISIBLE as a Warning-severity finding naming the counts —
    /// never a silent no-op. A plan-less run (no plan to consult) stays
    /// quiet.
    async fn check_invariants(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        rules_plane_missing: bool,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        if rules_plane_missing
            && let Some((entities, invariants)) =
                codegraph_generate::ddd::invariants::modeled_invariant_counts(db).await
        {
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: "(design invariant)".to_string(),
                check: "invariant",
                message: format!(
                    "{invariants} design invariant(s) on {entities} entity/entities are \
                     not enforced — the build plan does not carry the `rules` \
                     generator, where the predicate fns and their handler call \
                     sites live (opt in with `rosetta_backend = true` and \
                     \"rules\" in the [api] generators)"
                ),
            });
        }
        let Ok(refusals) =
            codegraph_generate::ddd::invariants::all_invariant_refusals(db, config).await
        else {
            return issues;
        };
        issues.extend(refusals.into_iter().map(|message| ValidationIssue {
            severity: Severity::Error,
            entity: "(design invariant)".to_string(),
            check: "invariant",
            message,
        }));
        issues
    }

    /// A `dual_status_guards` entry the engine can never satisfy: it records
    /// only `Approved` and `Rejected`, and only an approval chain sets them.
    fn check_required_approvals(config: &DomainConfig) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        for (domain, entry) in &config.domains {
            for (entity, workflow) in entry
                .entity_config
                .iter()
                .filter_map(|(entity, ec)| Some((entity, ec.workflow.as_ref()?)))
            {
                let mut guards: Vec<_> = workflow.dual_status_guards.iter().collect();
                guards.sort();
                for (status, required) in guards {
                    let known = WORKFLOW_APPROVAL_STATES
                        .iter()
                        .any(|state| state.eq_ignore_ascii_case(required));
                    let reason = if !known {
                        format!(
                            "the workflow records only {}",
                            WORKFLOW_APPROVAL_STATES.join(" and ")
                        )
                    } else if !workflow.has_approval_steps() {
                        "no approval chain is configured, so nothing sets it".to_string()
                    } else {
                        continue;
                    };
                    issues.push(ValidationIssue {
                        severity: Severity::Warning,
                        entity: format!("{domain}.{entity}"),
                        check: "required_approval",
                        message: format!(
                            "status '{status}' requires approval state '{required}' \
                             (dual_status_guards), but {reason}: no record can reach it"
                        ),
                    });
                }
            }
        }
        issues.sort_by(|a, b| a.entity.cmp(&b.entity));
        issues
    }

    /// Scaffold-path transition bypass (issue #590, Ask 3): an entity with
    /// a configured workflow whose status field is a bare `String` accepts
    /// arbitrary status values on create/update — every state machine is
    /// bypassable via scaffold CRUD. WARN until typed lifecycles land
    /// (pherolang #114): bind the field to a codelist or await machine
    /// validation on the scaffold path.
    async fn check_status_bypass(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        for (domain_name, entry) in &config.domains {
            for entity_name in &entry.entities {
                let Some(workflow) = entry
                    .get_entity_config(entity_name)
                    .and_then(|ec| ec.workflow.as_ref())
                else {
                    continue;
                };
                let props = match db.get_properties_in_domain(entity_name, domain_name).await {
                    Ok(props) => props,
                    Err(_) => continue,
                };
                let Some(status) = props.iter().find(|p| {
                    p.rust_field_name() == workflow.status_field
                        || to_snake_case(&p.name) == workflow.status_field
                }) else {
                    continue;
                };
                let is_codelist = matches!(
                    status.effective_kind(),
                    Some(codegraph_type_contracts::RefClassificationKind::CodelistReference)
                        | Some(codegraph_type_contracts::RefClassificationKind::CodelistCheck)
                );
                if is_codelist {
                    continue;
                }
                issues.push(ValidationIssue {
                    severity: Severity::Warning,
                    entity: format!("{domain_name}.{entity_name}"),
                    check: "status_bypass",
                    message: format!(
                        "workflow status field '{}' is a bare {} — create/update \
                         accept arbitrary status values, so the {} state machine is \
                         bypassable via scaffold CRUD; bind the field to a codelist \
                         or adopt typed lifecycles (pherolang #114)",
                        workflow.status_field,
                        status.rust_field_type(),
                        workflow.states.len(),
                    ),
                });
            }
        }
        issues
    }

    /// Authored machine-transition bindings (issue #660). An op declaring
    /// `transition <Trigger>` must resolve it against the machine bound to
    /// its entity — an unresolvable spelling, a qualifier naming another
    /// machine, or an unqualified binding in a multi-machine module is a
    /// HARD error naming the op and the machines (the upstream compiler
    /// validates the binding on a fresh artifact; this pass is what makes a
    /// hand-built/stale graph fail BEFORE any tree is written, the DD9
    /// `query_refusals`/`check_service_op_bodies` posture).
    ///
    /// An op that resolves its transition through the no-binding heuristic
    /// is a WARN naming the binding it lacks — the fallback stays for models
    /// that predate the syntax, but the inference must be visible.
    async fn check_transition_bindings(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let errors =
            match codegraph_generate::ddd::service_ops::transition_binding_errors(db, config).await
            {
                Ok(e) => e,
                Err(_) => return issues,
            };
        for e in errors {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                entity: "(service op transition)".into(),
                check: "service_op_transition_binding",
                message: e,
            });
        }
        let warnings =
            match codegraph_generate::ddd::service_ops::transition_binding_warnings(db, config)
                .await
            {
                Ok(w) => w,
                Err(_) => return issues,
            };
        for w in warnings {
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: "(service op transition)".into(),
                check: "service_op_transition_binding",
                message: w,
            });
        }
        issues
    }

    /// Dead service-op surface (issue #590, Ask 1 — WARN minimum while the
    /// diagnostics are transitional; narrowed by issue #619):
    ///
    /// - `service_op_dead_surface` — ops that are a DEFECT: a public op
    ///   binding no entity (`dead_surface_warnings`);
    /// - `ifml_action_dead_surface` — `.ifml` actions bound to an op that
    ///   emits no API surface (`ifml_dead_triggers`). This is the ONLY
    ///   check that reports a `protected` op: Sculptor `protected` is a
    ///   valid, intentional visibility, so an op no action binds is by
    ///   design, and a bound one is reported here exactly once.
    async fn check_service_op_surface(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let warnings =
            match codegraph_generate::ddd::service_ops::dead_surface_warnings(db, config).await {
                Ok(w) => w,
                Err(_) => return issues,
            };
        for w in warnings {
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: "(service ops)".into(),
                check: "service_op_dead_surface",
                message: w,
            });
        }
        let triggers =
            match codegraph_generate::ddd::service_ops::ifml_dead_triggers(db, config).await {
                Ok(t) => t,
                Err(_) => return issues,
            };
        for (action, op, reason) in triggers {
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: action.clone(),
                check: "ifml_action_dead_surface",
                message: codegraph_generate::ddd::service_ops::dead_trigger_message(
                    &action, &op, &reason,
                ),
            });
        }
        issues
    }

    async fn check_codelists(db: &dyn GraphQuerier) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let codelists = match db.list_codelists().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("list_codelists failed: {e}"),
                });
                return issues;
            }
        };
        for cl in codelists {
            let values = match db.get_enum_values(&cl.name).await {
                Ok(v) => v,
                Err(e) => {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: cl.name.clone(),
                        check: "graph_query_failed",
                        message: format!("get_enum_values failed: {e}"),
                    });
                    continue;
                }
            };
            if values.is_empty() {
                issues.push(ValidationIssue {
                    severity: Severity::Warning,
                    entity: cl.name,
                    check: "empty_codelist",
                    message: "Codelist has no enum values".into(),
                });
            }
        }
        issues
    }

    async fn check_ref_targets(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let entity_names = match db.get_entity_names().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("get_entity_names failed: {e}"),
                });
                return issues;
            }
        };

        for title in &entity_names {
            let props = match db.get_properties(title).await {
                Ok(v) => v,
                Err(e) => {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: title.clone(),
                        check: "graph_query_failed",
                        message: format!("get_properties failed: {e}"),
                    });
                    continue;
                }
            };
            for prop in &props {
                if let Some(ref ref_target) = prop.ref_target {
                    // Check that the ref target exists as a schema in the graph
                    if let Ok(None) = db.get_schema(ref_target).await {
                        // Only flag as error if it looks like an entity reference
                        // that should be in the graph
                        if prop.classification.as_deref() == Some("entity_reference") {
                            let domain = config
                                .domains
                                .values()
                                .find(|d| d.entities.contains(ref_target));
                            if domain.is_none() {
                                issues.push(ValidationIssue {
                                    severity: Severity::Error,
                                    entity: title.clone(),
                                    check: "ref_target_missing",
                                    message: format!(
                                        "Property '{}' references '{}' which is not in any domain",
                                        prop.name, ref_target
                                    ),
                                });
                            }
                        }
                    }
                }
            }
        }
        issues
    }

    /// Checks that entity references classified as `entity_reference` point to
    /// entities that belong to the same domain or a declared dependency domain.
    async fn check_fk_targets(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let entity_names = match db.get_entity_names().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("get_entity_names failed: {e}"),
                });
                return issues;
            }
        };

        // Build entity→domain lookup
        let mut entity_domain: std::collections::HashMap<&str, &str> =
            std::collections::HashMap::new();
        for (domain_name, domain_entry) in &config.domains {
            for e in &domain_entry.entities {
                entity_domain.insert(e.as_str(), domain_name.as_str());
            }
        }

        for title in &entity_names {
            let source_domain = match entity_domain.get(title.as_str()) {
                Some(d) => *d,
                None => continue,
            };
            let props = match db.get_properties(title).await {
                Ok(v) => v,
                Err(e) => {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: title.clone(),
                        check: "graph_query_failed",
                        message: format!("get_properties failed: {e}"),
                    });
                    continue;
                }
            };
            for prop in &props {
                if prop.classification.as_deref() != Some("entity_reference") {
                    continue;
                }
                if let Some(ref ref_target) = prop.ref_target
                    && let Some(&target_domain) = entity_domain.get(ref_target.as_str())
                    && target_domain != source_domain
                {
                    // Cross-domain FK — check dependency is declared
                    let source_entry = &config.domains[source_domain];
                    if !source_entry.depends_on.contains(&target_domain.to_string()) {
                        issues.push(ValidationIssue {
                                    severity: Severity::Error,
                                    entity: title.clone(),
                                    check: "fk_target_undeclared_dependency",
                                    message: format!(
                                        "Property '{}' references '{}' in domain '{}', but '{}' does not declare depends_on '{}'",
                                        prop.name, ref_target, target_domain, source_domain, target_domain
                                    ),
                                });
                    }
                }
                // If target isn't in any domain, check_ref_targets already catches it
            }
        }
        issues
    }

    async fn check_composition_depth(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let entity_names = match db.get_entity_names().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("get_entity_names failed: {e}"),
                });
                return issues;
            }
        };

        for title in &entity_names {
            let in_config = config.domains.values().any(|d| d.entities.contains(title));
            if !in_config {
                continue;
            }
            if let Ok(tree) = db.get_composition_tree(title).await {
                let depth = max_depth(&tree.root);
                if depth > 3 {
                    issues.push(ValidationIssue {
                        severity: Severity::Warning,
                        entity: title.clone(),
                        check: "composition_depth",
                        message: format!("Composition tree depth is {} (max supported: 3)", depth),
                    });
                }
            }
        }
        issues
    }

    /// Detects circular entity references: A→B→A. These can cause issues
    /// with DDL ordering and repository generation.
    async fn check_circular_entity_refs(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let entity_names = match db.get_entity_names().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("get_entity_names failed: {e}"),
                });
                return issues;
            }
        };

        // Only check entities that are in config
        let config_entities: std::collections::HashSet<&str> = config
            .domains
            .values()
            .flat_map(|d| d.entities.iter().map(|e| e.as_str()))
            .collect();

        for title in &entity_names {
            if !config_entities.contains(title.as_str()) {
                continue;
            }
            let props = match db.get_properties(title).await {
                Ok(v) => v,
                Err(e) => {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: title.clone(),
                        check: "graph_query_failed",
                        message: format!("get_properties failed: {e}"),
                    });
                    continue;
                }
            };
            for prop in &props {
                if prop.classification.as_deref() != Some("entity_reference") {
                    continue;
                }
                if let Some(ref ref_target) = prop.ref_target {
                    if !config_entities.contains(ref_target.as_str()) {
                        continue;
                    }
                    // Check if the target references back to us
                    let target_props = match db.get_properties(ref_target).await {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    for target_prop in &target_props {
                        if target_prop.classification.as_deref() == Some("entity_reference")
                            && target_prop.ref_target.as_deref() == Some(title.as_str())
                        {
                            issues.push(ValidationIssue {
                                severity: Severity::Warning,
                                entity: title.clone(),
                                check: "circular_entity_ref",
                                message: format!(
                                    "Circular reference: {} -> {} -> {} (via properties '{}' and '{}')",
                                    title, ref_target, title, prop.name, target_prop.name
                                ),
                            });
                        }
                    }
                }
            }
        }
        issues
    }

    /// Detects phantom FK columns: array properties classified as EntityReference
    /// that would produce an invalid single UUID FK column on the parent table.
    /// A one-to-many relationship requires the FK on the child table, not the parent.
    async fn check_phantom_fk_columns(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let entity_names = match db.get_entity_names().await {
            Ok(v) => v,
            Err(_) => return issues,
        };

        for title in &entity_names {
            let in_config = config.domains.values().any(|d| d.entities.contains(title));
            if !in_config {
                continue;
            }
            if let Ok(tree) = db.get_composition_tree(title).await {
                check_node_for_phantom_fks(&tree.root, &mut issues);
            }
        }
        issues
    }

    // ── Namespace plane checks (issue #267) ─────────────────────────────

    /// `namespace_import_undeclared` (Error): every NamespaceImports target
    /// must exist as a namespace in the graph OR be declared in
    /// domains.toml (`[namespaces.*]` — the declared set is the validation
    /// baseline; source-discovered namespaces are allowed without entries).
    /// Mirrors `fk_target_undeclared_dependency` in shape.
    async fn check_namespace_imports_declared(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let namespaces = match db.list_namespaces().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("list_namespaces failed: {e}"),
                });
                return issues;
            }
        };
        if namespaces.is_empty() {
            return issues;
        }
        for ns in &namespaces {
            let imports = match db.get_namespace_imports(&ns.fqn).await {
                Ok(v) => v,
                Err(e) => {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: ns.fqn.clone(),
                        check: "graph_query_failed",
                        message: format!("get_namespace_imports failed: {e}"),
                    });
                    continue;
                }
            };
            for import in imports {
                let in_graph = namespaces.iter().any(|n| n.fqn == import.to_ns);
                let in_allowlist = config.namespaces.contains_key(&import.to_ns);
                if !in_graph && !in_allowlist {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: ns.fqn.clone(),
                        check: "namespace_import_undeclared",
                        message: format!(
                            "Namespace '{}' imports '{}' which is neither in the graph nor declared in domains.toml",
                            import.from_ns, import.to_ns
                        ),
                    });
                }
            }
        }
        issues
    }

    /// Cross-domain namespace imports require the importing namespace's
    /// assigned domain to declare `depends_on` on the imported namespace's
    /// assigned domain (reuses the domain `depends_on` gate behind
    /// `fk_target_undeclared_dependency`). Namespaces without a resolvable
    /// domain assignment are skipped.
    async fn check_namespace_import_dependencies(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let namespaces = match db.list_namespaces().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("list_namespaces failed: {e}"),
                });
                return issues;
            }
        };
        if namespaces.is_empty() {
            return issues;
        }
        let assignments = namespace_domain_assignments(db, config, &namespaces).await;
        // One finding per undeclared DOMAIN pair (issue #281): a real-CDM
        // model imports many namespaces across the same two domains, and
        // per-import errors buried the one `depends_on` edge each pair
        // needs. The message lists every import the edge would cover.
        let mut missing: std::collections::BTreeMap<
            (String, String),
            std::collections::BTreeSet<(String, String)>,
        > = std::collections::BTreeMap::new();
        for ns in &namespaces {
            let imports = match db.get_namespace_imports(&ns.fqn).await {
                Ok(v) => v,
                Err(e) => {
                    issues.push(ValidationIssue {
                        severity: Severity::Error,
                        entity: ns.fqn.clone(),
                        check: "graph_query_failed",
                        message: format!("get_namespace_imports failed: {e}"),
                    });
                    continue;
                }
            };
            for import in imports {
                let (Some(source_domain), Some(target_domain)) = (
                    assignments.get(&import.from_ns),
                    assignments.get(&import.to_ns),
                ) else {
                    continue;
                };
                if source_domain == target_domain {
                    continue;
                }
                let declared = config
                    .domains
                    .get(source_domain.as_str())
                    .map(|d| d.depends_on.contains(target_domain))
                    .unwrap_or(false);
                if !declared {
                    missing
                        .entry((source_domain.clone(), target_domain.clone()))
                        .or_default()
                        .insert((import.from_ns.clone(), import.to_ns.clone()));
                }
            }
        }
        for ((source_domain, target_domain), pairs) in missing {
            let listed: Vec<String> = pairs
                .iter()
                .map(|(from, to)| format!("'{from}' -> '{to}'"))
                .collect();
            let entity = pairs
                .iter()
                .next()
                .map(|(from, _)| from.clone())
                .unwrap_or_else(|| source_domain.clone());
            issues.push(ValidationIssue {
                severity: Severity::Error,
                entity,
                check: "namespace_import_undeclared_dependency",
                message: format!(
                    "Namespace imports cross from domain '{source_domain}' into domain '{target_domain}', but domain '{source_domain}' does not declare depends_on '{target_domain}' ({} import(s): {}). Declare `depends_on = [\"{target_domain}\"]` on `[domains.{source_domain}]`, or assign both namespaces to one domain with `[namespaces.\"<fqn>\"] domain = ...` (an ancestor's declaration covers every descendant).",
                    pairs.len(),
                    listed.join(", ")
                ),
            });
        }
        issues
    }

    /// `namespace_domain_conflict` (Warning): a namespace is assigned to
    /// more than one domain — either via conflicting `[namespaces.*]`
    /// declarations... (config allows one `domain` per entry, so conflicts
    /// surface when the namespace's member schemas carry dir-derived
    /// domains that disagree with the declared assignment or each other).
    async fn check_namespace_domain_conflicts(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
    ) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        // `namespace_domain_unknown` (Error, issue #281): a declared
        // `domain` naming no `[domains]` key would place the namespace's
        // schemas in a bounded context nothing generates. Producers skip
        // the declaration (falling back to the last-segment rule), so the
        // config error is the only signal.
        for (fqn, domain) in config.unknown_namespace_domains() {
            issues.push(ValidationIssue {
                severity: Severity::Error,
                entity: fqn.clone(),
                check: "namespace_domain_unknown",
                message: format!(
                    "Namespace '{fqn}' declares domain '{domain}', which is not a [domains] key; declare [domains.{domain}] or fix the assignment"
                ),
            });
        }
        let graph_namespaces = match db.list_namespaces().await {
            Ok(v) => v,
            Err(e) => {
                issues.push(ValidationIssue {
                    severity: Severity::Error,
                    entity: "(graph)".into(),
                    check: "graph_query_failed",
                    message: format!("list_namespaces failed: {e}"),
                });
                return issues;
            }
        };
        // Union of graph namespaces and config-declared fqns, sorted.
        let mut fqns: Vec<String> = graph_namespaces.iter().map(|n| n.fqn.clone()).collect();
        for fqn in config.namespaces.keys() {
            if !fqns.contains(fqn) {
                fqns.push(fqn.clone());
            }
        }
        fqns.sort();
        if fqns.is_empty() {
            return issues;
        }
        for fqn in &fqns {
            // Effective assignment set: the declared domain (own entry or
            // nearest declared ancestor) + observed domains of the
            // namespace's DIRECT member schemas. Direct, not recursive
            // (issue #281): an intermediate parent (`cdm.base`) whose
            // children legitimately live in different domains is not
            // itself assigned to all of them — each child is judged on
            // its own members.
            let declared = config.declared_namespace_domain(fqn).map(str::to_string);
            let mut domains: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
            if let Some(declared) = declared.clone() {
                domains.insert(declared);
            }
            if let Ok(schemas) = db.list_schemas_by_namespace(fqn, false).await {
                for schema in schemas {
                    if let Some(d) = schema.domain {
                        domains.insert(d);
                    }
                }
            }
            if domains.len() > 1 {
                issues.push(ValidationIssue {
                    severity: Severity::Warning,
                    entity: fqn.clone(),
                    check: "namespace_domain_conflict",
                    message: format!(
                        "Namespace '{}' is assigned to multiple domains: {} (declared in config: {}; observed on member schemas: {})",
                        fqn,
                        {
                            let all: Vec<String> = domains.iter().cloned().collect();
                            all.join(", ")
                        },
                        declared.clone().unwrap_or_else(|| "(none)".into()),
                        {
                            let observed: Vec<String> = domains
                                .iter()
                                .filter(|d| declared.as_deref() != Some(d.as_str()))
                                .cloned()
                                .collect();
                            if observed.is_empty() {
                                "(none)".to_string()
                            } else {
                                observed.join(", ")
                            }
                        }
                    ),
                });
            }
        }
        issues
    }
}

/// Namespace → domain assignment resolution: the config-declared `domain`
/// (own entry or nearest declared ancestor, restricted to configured
/// domains — the producers' rule, issue #281) wins; other namespaces fall
/// back to the unique domain among their member schemas (ambiguous →
/// unresolved).
async fn namespace_domain_assignments(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    graph_namespaces: &[codegraph_core::types::NamespaceNode],
) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let mut fqns: Vec<&str> = graph_namespaces.iter().map(|n| n.fqn.as_str()).collect();
    for fqn in config.namespaces.keys() {
        if !fqns.contains(&fqn.as_str()) {
            fqns.push(fqn.as_str());
        }
    }
    for fqn in fqns {
        if let Some(domain) = config.declared_namespace_domain_known(fqn) {
            out.insert(fqn.to_string(), domain.to_string());
            continue;
        }
        // Fallback: unique domain among the namespace's member schemas.
        if let Ok(schemas) = db.list_schemas_by_namespace(fqn, false).await {
            let mut observed: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();
            for schema in &schemas {
                if let Some(d) = schema.domain.as_deref() {
                    observed.insert(d);
                }
            }
            if observed.len() == 1
                && let Some(d) = observed.iter().next()
            {
                out.insert(fqn.to_string(), d.to_string());
            }
        }
    }
    out
}

/// Recursively check a composition node and its children for phantom FK columns.
/// `worker_profile` → `workerProfile` (the rename hint's spelling).
fn lower_camel(snake: &str) -> String {
    let pascal = codegraph_naming::to_pascal_case(snake);
    let mut chars = pascal.chars();
    match chars.next() {
        Some(first) => first.to_lowercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn check_node_for_phantom_fks(
    node: &codegraph_core::types::CompositionNode,
    issues: &mut Vec<ValidationIssue>,
) {
    use codegraph_type_contracts::RefClassificationKind;

    for col in &node.columns {
        if col.is_array
            && col.classification == Some(RefClassificationKind::EntityReference)
            && col.fk_target.is_some()
        {
            issues.push(ValidationIssue {
                severity: Severity::Warning,
                entity: node.schema_title.clone(),
                check: "phantom_fk_column",
                message: format!(
                    "Array property '{}' classified as EntityReference would produce \
                     phantom FK column '{}_id' — one-to-many relationships need the FK \
                     on the child table, not a single UUID on the parent",
                    col.name, col.name,
                ),
            });
        }
    }

    for child in &node.children {
        check_node_for_phantom_fks(child, issues);
    }
}

fn max_depth(node: &codegraph_core::types::CompositionNode) -> usize {
    if node.children.is_empty() {
        1
    } else {
        1 + node.children.iter().map(max_depth).max().unwrap_or(0)
    }
}

/// Function-binding validation (issue #450 B0). Returns human-readable
/// error strings (empty = valid) for everything the `[functions]` table
/// can get wrong: reserved implementation/exposure values and bindings
/// naming no modeled function. Shared by the driver (hard `Error::Config`)
/// and doctor (FAIL lines) so the two cannot drift. No-op when the table
/// is absent — the standing byte-identity default.
pub async fn check_function_bindings(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    database_target: &str,
    workers_topology: bool,
) -> Vec<String> {
    let mut errors = Vec::new();
    if config.functions.is_empty() {
        return errors;
    }
    if let Err(e) = config
        .functions
        .validate_for_target(database_target, workers_topology)
    {
        errors.push(e.to_string());
        return errors;
    }
    let known: std::collections::HashSet<String> = match db.list_functions().await {
        Ok(functions) => functions.into_iter().map(|f| f.name).collect(),
        Err(e) => {
            errors.push(format!(
                "[functions] bindings could not be checked against the graph: {e}"
            ));
            return errors;
        }
    };
    for (name, _) in config.functions.iter() {
        if !known.contains(name) {
            errors.push(format!(
                "functions.\"{name}\": no modeled function with this name — the \
                 [functions] key must match a `func` declared in the .rosetta model"
            ));
        }
    }
    errors
}
