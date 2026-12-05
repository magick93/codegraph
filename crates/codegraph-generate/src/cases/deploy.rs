//! The case plane's deployment projection (issue #878, epic #872 C6).
//!
//! A case runs where its owning module is hosted ([`super::hosts`]). This
//! module reads the hosting component's `.deploy` TARGET and decides how
//! the engine is projected onto it:
//!
//! - **`standalone` / `dockerCompose` / `kubernetes`** run the engine
//!   IN-HOST: the embedded runtime, its dispatcher, its event consumer and
//!   its timer worker live in the hosting app process. A `dockerCompose`
//!   deployment additionally emits `docker-compose.yml` ([`super::compose`]).
//! - **`cloudflareWorkers`** hosts a case on **Cloudflare Workflows** (issue
//!   #917) when the profile maps the hosting component's kind to
//!   `cloudflare.workflows` (`api -> cloudflare.workflows`): each case
//!   becomes a Workflow whose instances hold the authoritative case state,
//!   and the read model is a projection store — `postgres` (Hyperdrive) or
//!   `d1` — chosen by the same `caseStore` resolution as in-host. Without
//!   that mapping the edge is a NAMED rejection naming it (upstream CM5: the
//!   engine needs durable state and timers). The Workflows backend is being
//!   delivered in slices (#928–#934); until its generator lands, a resolved
//!   Workflows hosting is refused by name too ([`workflows_pending_refusal`]).
//!
//! The case STORE follows the effective `caseStore` setting of the hosting
//! component — upstream rule 12: the component's own setting, else the
//! `engine` of the database component it `connects` to, layered component
//! baseline → profile defaults → deployment `configure` — else the run's
//! `database_target`. In-host supports `postgres`; `sqlite`, `d1` and
//! `durableObjects` are named refusals there. A Workflows hosting accepts
//! `postgres` and `d1` as its projection store.
//!
//! Which deployments a run projects onto is the run's topology: a monolith
//! run selects the in-host deployments of the hosting application (a
//! `.deploy` may also declare an edge deployment, as upstream
//! `examples/support` does — that one belongs to a workers run); a workers
//! run selects the `cloudflareWorkers` ones, and with no `.deploy` at all the
//! workers topology IS the edge.

use std::collections::BTreeMap;

use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{
    DeployApplicationNode, DeployModelGraph, DeployProfileNode, DeploySettingNode, DeployValueNode,
};

use super::hosts::{CaseHost, resolve_case_hosts};
use crate::db::dialect::DatabaseTarget;

/// The deploy target keyword of the edge.
pub const CLOUDFLARE_WORKERS: &str = "cloudflareWorkers";

/// The deploy target keyword that emits `docker-compose.yml`.
pub const DOCKER_COMPOSE: &str = "dockerCompose";

/// The superseded CM5 edge mapping. codegraph no longer hosts cases on
/// Durable Objects (#917): the case backend is chosen by
/// [`WORKFLOWS_MAPPING`], which since pherolang fe7aa85 (#478) supplies the
/// `durableState` + `timers` capabilities on its own — a `.deploy` no
/// longer needs this mapping beside it. A profile that maps only this one is
/// refused by name with a pointer to the Workflows mapping.
pub const DURABLE_OBJECTS_MAPPING: &str = "cloudflare.durableObjects";

/// The mapping resource that hosts cases at the edge on Cloudflare
/// Workflows (issue #917).
pub const WORKFLOWS_MAPPING: &str = "cloudflare.workflows";

/// The projection stores a Workflows hosting accepts (#931 postgres via
/// Hyperdrive, #918 D1).
pub const WORKFLOWS_CASE_STORES: [&str; 2] = ["postgres", "d1"];

/// The one case store v1 supports.
pub const SUPPORTED_CASE_STORE: &str = "postgres";

/// One in-host deployment of a case-hosting component.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseDeployment {
    /// The deployment name.
    pub deployment: String,
    /// The profile it uses.
    pub profile: String,
    /// The profile's target keyword.
    pub target: String,
    /// The hosting component.
    pub component: String,
    /// The effective case store.
    pub case_store: String,
    /// The hosting component's effective settings (`setting -> value`).
    pub settings: BTreeMap<String, DeployValueNode>,
    /// The hosting component's `env { … }` block, as authored.
    pub env: Vec<(String, String)>,
    /// The database component the host `connects` to, with its effective
    /// settings.
    pub database: Option<(String, BTreeMap<String, DeployValueNode>)>,
}

/// One case hosted on Cloudflare Workflows (issue #917).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseWorkflowHosting {
    /// The case.
    pub case: String,
    /// The `cloudflareWorkers` deployment.
    pub deployment: String,
    /// The profile mapping the host to `cloudflare.workflows`.
    pub profile: String,
    /// The hosting component.
    pub component: String,
    /// The projection store: one of [`WORKFLOWS_CASE_STORES`].
    pub case_store: String,
}

/// The case plane's deployment projection for one run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseProjection {
    /// The in-host deployments the run projects the case plane onto.
    pub deployments: Vec<CaseDeployment>,
    /// The cases hosted on Cloudflare Workflows.
    pub workflows: Vec<CaseWorkflowHosting>,
    /// Named refusals: a case that cannot be projected onto its target or
    /// store. Each fails the run pre-generation.
    pub refusals: Vec<String>,
    /// The refusals of resolved Workflows hostings while the backend is a
    /// preview ([`workflows_pending_refusal`]): enforced unless the run
    /// opts into `case_workflows_preview` ([`Self::refusals_with`]).
    pub pending: Vec<String>,
}

impl CaseProjection {
    /// The refusals a run enforces: the pending Workflows refusals count
    /// unless the run opts into the preview.
    pub fn refusals_with(&self, workflows_preview: bool) -> Vec<String> {
        let mut refusals = self.refusals.clone();
        if !workflows_preview {
            refusals.extend(self.pending.iter().cloned());
        }
        refusals
    }

    /// The `dockerCompose` deployment, when the run projects onto one.
    pub fn compose(&self) -> Option<&CaseDeployment> {
        self.deployments
            .iter()
            .find(|deployment| deployment.target == DOCKER_COMPOSE)
    }
}

/// Project every owned case of the graph onto its deployment target.
pub async fn project_cases(
    db: &dyn GraphQuerier,
    workers_topology: bool,
    database_target: DatabaseTarget,
) -> Result<CaseProjection, GraphError> {
    let models = db.get_case_models().await?;
    if models.iter().all(|model| model.cases.is_empty()) {
        return Ok(CaseProjection::default());
    }
    let deploys = db.get_deploy_models().await?;
    let hosts = resolve_case_hosts(db, &models).await?;
    let cases: Vec<String> = models
        .iter()
        .flat_map(|model| model.cases.iter().map(|case| case.name.clone()))
        .collect();
    Ok(project(
        &cases,
        &hosts,
        &deploys,
        workers_topology,
        database_target,
    ))
}

/// The pure projection over resolved hosts and the ingested `.deploy`
/// models (the unit-test seam).
pub fn project(
    cases: &[String],
    hosts: &BTreeMap<String, CaseHost>,
    deploys: &[DeployModelGraph],
    workers_topology: bool,
    database_target: DatabaseTarget,
) -> CaseProjection {
    let mut projection = CaseProjection::default();
    if database_target == DatabaseTarget::Sqlite {
        // The generated app IS a sqlite app (repository, no pgmq, no RLS):
        // whatever a `.deploy` says, the case plane cannot run in it.
        for case in cases {
            projection.refusals.push(format!(
                "case `{case}`: the run's `database_target` is `sqlite`, and the case plane \
                 runs only in a postgres app (the v1 case store is `{SUPPORTED_CASE_STORE}`, \
                 and its events ride pgmq) — target postgres"
            ));
        }
        return projection;
    }
    let default_store = match database_target {
        DatabaseTarget::Postgres => "postgres",
        DatabaseTarget::Sqlite => "sqlite",
    };
    for case in cases {
        let Some(host) = hosts.get(case) else {
            // No `.deploy` binding: the monolith app hosts the case.
            if workers_topology {
                projection.refusals.push(edge_refusal(case, None, None));
            } else if default_store != SUPPORTED_CASE_STORE {
                projection.refusals.push(store_refusal(
                    case,
                    "the monolith app",
                    default_store,
                    "the run's `database_target`",
                ));
            }
            continue;
        };
        let Some((model, application)) = find_application(deploys, host) else {
            // Unreachable for an ingested binding (the host was resolved
            // from these models); kept total: the run's database decides.
            if default_store != SUPPORTED_CASE_STORE {
                projection.refusals.push(store_refusal(
                    case,
                    &format!("component `{}`", host.component),
                    default_store,
                    "the run's `database_target`",
                ));
            }
            continue;
        };
        let deployments: Vec<(&str, &str, &DeployProfileNode)> = model
            .deployments
            .iter()
            .filter(|deployment| deployment.application == application.name)
            .filter_map(|deployment| {
                model
                    .profiles
                    .iter()
                    .find(|profile| profile.name == deployment.profile)
                    .map(|profile| {
                        (
                            deployment.name.as_str(),
                            deployment.profile.as_str(),
                            profile,
                        )
                    })
            })
            .collect();
        let (edge, in_host): (Vec<_>, Vec<_>) = deployments
            .into_iter()
            .partition(|(_, _, profile)| profile.target == CLOUDFLARE_WORKERS);
        if workers_topology || (in_host.is_empty() && !edge.is_empty()) {
            // The edge: Cloudflare Workflows when an edge profile maps the
            // host to `cloudflare.workflows`, else refused by name.
            let workflows = edge.iter().find(|(_, _, profile)| {
                profile.mappings.iter().any(|mapping| {
                    mapping.kind == host.kind && mapping.resource == WORKFLOWS_MAPPING
                })
            });
            let Some((deployment_name, profile_name, profile)) = workflows else {
                let (deployment, profile) = edge
                    .first()
                    .map(|(name, _, profile)| (Some(*name), Some(*profile)))
                    .unwrap_or((None, None));
                projection.refusals.push(edge_refusal(
                    case,
                    deployment.map(|name| (name, host)),
                    profile,
                ));
                continue;
            };
            let (settings, database) = host_settings(
                model,
                application,
                deployment_name,
                profile,
                &host.component,
            );
            // A Workflows hosting has no run-level database default: its
            // projection is Postgres unless the `.deploy` says otherwise.
            let (case_store, source) = resolve_case_store(&settings, &database, "postgres");
            if !WORKFLOWS_CASE_STORES.contains(&case_store.as_str()) {
                projection.refusals.push(format!(
                    "case `{case}` hosted by component `{}` on Cloudflare Workflows (deployment \
                     `{deployment_name}`) projects its read model into `{case_store}` (from \
                     {source}): a Workflows hosting projects into `postgres` (Hyperdrive) or \
                     `d1` — set `caseStore: postgres` or `caseStore: d1`",
                    host.component
                ));
                continue;
            }
            if !workers_topology {
                // The Workflows plane is a set of workers: a monolith run has
                // no worker tree to host it.
                projection.refusals.push(format!(
                    "case `{case}` is hosted by component `{}` on Cloudflare Workflows \
                     (deployment `{deployment_name}`), which the workers topology generates — \
                     set `deployment_topology = \"workers\"`, or deploy the hosting component \
                     in-host",
                    host.component
                ));
                continue;
            }
            let entry = CaseWorkflowHosting {
                case: case.clone(),
                deployment: deployment_name.to_string(),
                profile: profile_name.to_string(),
                component: host.component.clone(),
                case_store,
            };
            projection.pending.push(workflows_pending_refusal(&entry));
            projection.workflows.push(entry);
            continue;
        }
        if in_host.is_empty() {
            // A binding with no deployment: the hosting component runs the
            // engine in-host, its store following the run's database.
            if default_store != SUPPORTED_CASE_STORE {
                projection.refusals.push(store_refusal(
                    case,
                    &format!("component `{}`", host.component),
                    default_store,
                    "the run's `database_target`",
                ));
            }
            continue;
        }
        for (deployment_name, profile_name, profile) in in_host {
            let (settings, database) = host_settings(
                model,
                application,
                deployment_name,
                profile,
                &host.component,
            );
            let (case_store, source) = resolve_case_store(&settings, &database, default_store);
            if case_store != SUPPORTED_CASE_STORE {
                projection.refusals.push(store_refusal(
                    case,
                    &format!(
                        "component `{}` (deployment `{deployment_name}`, target `{}`)",
                        host.component, profile.target
                    ),
                    &case_store,
                    source,
                ));
                continue;
            }
            let env = application
                .components
                .iter()
                .find(|component| component.name == host.component)
                .map(|component| {
                    component
                        .env
                        .iter()
                        .map(|env| (env.name.clone(), env.value.clone()))
                        .collect()
                })
                .unwrap_or_default();
            let entry = CaseDeployment {
                deployment: deployment_name.to_string(),
                profile: profile_name.to_string(),
                target: profile.target.clone(),
                component: host.component.clone(),
                case_store,
                settings,
                env,
                database,
            };
            if !projection.deployments.contains(&entry) {
                projection.deployments.push(entry);
            }
        }
    }
    // Issue #970 §3: the edge cases worker is named after, and wired like,
    // the component that hosts them. Cases of several components would
    // share one worker, deploy, blast radius and secret set, so that is
    // refused by name until each component gets its own case worker.
    let mut edge_components: Vec<&str> = projection
        .workflows
        .iter()
        .map(|hosting| hosting.component.as_str())
        .collect();
    edge_components.sort_unstable();
    edge_components.dedup();
    if edge_components.len() > 1 {
        let cases: Vec<String> = projection
            .workflows
            .iter()
            .map(|hosting| format!("`{}` (component `{}`)", hosting.case, hosting.component))
            .collect();
        projection.refusals.push(format!(
            "cases on Cloudflare Workflows are hosted by {} components ({}) — the edge case \
             worker belongs to ONE component (`workers/{{component}}-cases`); host every \
             Workflows case in the same component, or keep the others in-host",
            edge_components.len(),
            cases.join(", ")
        ));
    }
    // One generated `docker-compose.yml` per app: several distinct
    // dockerCompose deployments would silently project onto the first, so
    // they are refused by name.
    let composes: Vec<&CaseDeployment> = projection
        .deployments
        .iter()
        .filter(|deployment| deployment.target == DOCKER_COMPOSE)
        .collect();
    if composes.len() > 1 {
        let names: Vec<String> = composes
            .iter()
            .map(|deployment| {
                format!(
                    "`{}` (component `{}`)",
                    deployment.deployment, deployment.component
                )
            })
            .collect();
        projection.refusals.push(format!(
            "the case plane projects onto {} `{DOCKER_COMPOSE}` deployments ({}) — the app emits \
             ONE docker-compose.yml; keep one dockerCompose deployment of the hosting \
             application",
            composes.len(),
            names.join(", ")
        ));
    }
    projection
}

/// The hosting component's effective settings on one deployment, and the
/// database component it `connects` to with that one's effective settings.
#[allow(clippy::type_complexity)]
fn host_settings(
    model: &DeployModelGraph,
    application: &DeployApplicationNode,
    deployment_name: &str,
    profile: &DeployProfileNode,
    component: &str,
) -> (
    BTreeMap<String, DeployValueNode>,
    Option<(String, BTreeMap<String, DeployValueNode>)>,
) {
    let configure = model
        .deployments
        .iter()
        .find(|deployment| deployment.name == deployment_name)
        .map(|deployment| deployment.configure.as_slice())
        .unwrap_or_default();
    let settings = effective_settings(application, profile, configure, component);
    let database = application
        .connections
        .iter()
        .filter(|connection| connection.from == component)
        .find_map(|connection| {
            application
                .components
                .iter()
                .find(|candidate| candidate.name == connection.to && candidate.kind == "database")
                .map(|database| {
                    (
                        database.name.clone(),
                        effective_settings(application, profile, configure, &database.name),
                    )
                })
        });
    (settings, database)
}

/// Upstream rule 12: the hosting component's `caseStore`, else the `engine`
/// of the database component it connects to, else `default_store`. Returns
/// the store and where it came from (for the refusal texts).
fn resolve_case_store(
    settings: &BTreeMap<String, DeployValueNode>,
    database: &Option<(String, BTreeMap<String, DeployValueNode>)>,
    default_store: &str,
) -> (String, &'static str) {
    match settings.get("caseStore").and_then(word) {
        Some(store) => (store.to_string(), "the hosting component's `caseStore`"),
        None => match database
            .as_ref()
            .and_then(|(_, settings)| settings.get("engine").and_then(word))
        {
            Some(engine) => (
                engine.to_string(),
                "the `engine` of the database component it connects to",
            ),
            None => (default_store.to_string(), "the run's `database_target`"),
        },
    }
}

fn find_application<'a>(
    deploys: &'a [DeployModelGraph],
    host: &CaseHost,
) -> Option<(&'a DeployModelGraph, &'a DeployApplicationNode)> {
    deploys
        .iter()
        .filter(|model| model.source_path == host.deploy_source)
        .find_map(|model| {
            model
                .applications
                .iter()
                .find(|application| application.name == host.application)
                .map(|application| (model, application))
        })
}

/// The effective settings of `component`: its baseline, then the profile's
/// defaults, then the deployment's `configure` (upstream rule 8).
fn effective_settings(
    application: &DeployApplicationNode,
    profile: &DeployProfileNode,
    configure: &[DeploySettingNode],
    component: &str,
) -> BTreeMap<String, DeployValueNode> {
    let mut settings = BTreeMap::new();
    if let Some(node) = application
        .components
        .iter()
        .find(|candidate| candidate.name == component)
    {
        for setting in &node.settings {
            settings.insert(setting.path.clone(), setting.value.clone());
        }
    }
    let prefix = format!("{component}.");
    for setting in profile.defaults.iter().chain(configure) {
        if let Some(name) = setting.path.strip_prefix(&prefix) {
            settings.insert(name.to_string(), setting.value.clone());
        }
    }
    settings
}

fn word(value: &DeployValueNode) -> Option<&str> {
    match value {
        DeployValueNode::Word(word) | DeployValueNode::Text(word) => Some(word.as_str()),
        DeployValueNode::Int(_) => None,
    }
}

fn edge_refusal(
    case: &str,
    deployment: Option<(&str, &CaseHost)>,
    profile: Option<&DeployProfileNode>,
) -> String {
    let place = match deployment {
        Some((name, host)) => format!(
            "is hosted by component `{}` on the `{CLOUDFLARE_WORKERS}` deployment `{name}`",
            host.component
        ),
        None => format!("would run under the workers topology (`{CLOUDFLARE_WORKERS}`)"),
    };
    let mapping = match (deployment, profile) {
        (Some((_, host)), Some(profile))
            if profile.mappings.iter().any(|mapping| {
                mapping.kind == host.kind && mapping.resource == DURABLE_OBJECTS_MAPPING
            }) =>
        {
            format!(
                "profile `{}` maps `{kind} -> {DURABLE_OBJECTS_MAPPING}`, but the edge case \
                 backend is Cloudflare Workflows, not Durable Objects (#917) — add a `{kind} -> \
                 {WORKFLOWS_MAPPING}` mapping (the pinned pherolang still requires the Durable \
                 Objects mapping for its CM5 `durableState`/`timers` check, so keep both)",
                profile.name,
                kind = host.kind
            )
        }
        (Some((_, host)), _) => format!(
            "the edge hosts cases only on Cloudflare Workflows, through a `{} -> \
             {WORKFLOWS_MAPPING}` profile mapping (#917)",
            host.kind
        ),
        _ => format!(
            "the edge hosts cases only on Cloudflare Workflows, through a `<kind> -> \
             {WORKFLOWS_MAPPING}` profile mapping on a `.deploy` binding of the owning design \
             (#917)"
        ),
    };
    format!(
        "case `{case}` {place}: the case engine needs durable state and timers, which \
         `{CLOUDFLARE_WORKERS}` provides only through Cloudflare Workflows — {mapping}. \
         Otherwise deploy the hosting component to `standalone`, `dockerCompose` or \
         `kubernetes`, which run the engine in-host"
    )
}

/// The refusal of a RESOLVED Workflows hosting while the backend is a
/// preview: the TypeScript worker is generated (#931), but its engine is a
/// stub until `cases-core` lands (#930, blocked on #936). A run opts in with
/// `case_workflows_preview = true`; otherwise this refusal is enforced.
pub fn workflows_pending_refusal(hosting: &CaseWorkflowHosting) -> String {
    format!(
        "case `{}` is hosted by component `{}` on Cloudflare Workflows (deployment `{}`, \
         projection store `{}`), and the Cloudflare Workflows case backend is a preview: its \
         wasm engine is not built yet (#930, blocked on #936) — set \
         `case_workflows_preview = true` under `[features]` to generate it anyway, or deploy \
         the hosting component in-host",
        hosting.case, hosting.component, hosting.deployment, hosting.case_store
    )
}

fn store_refusal(case: &str, host: &str, store: &str, source: &str) -> String {
    format!(
        "case `{case}` hosted by {host} stores its instances in `{store}` (from {source}): \
         the v1 case store is `{SUPPORTED_CASE_STORE}` only — set `caseStore: postgres` or \
         connect the hosting component to a postgres database"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{
        DeployBindingNode, DeployComponentNode, DeployConnectionNode, DeployDeploymentNode,
        DeployMappingNode,
    };

    fn component(name: &str, kind: &str, settings: &[(&str, &str)]) -> DeployComponentNode {
        DeployComponentNode {
            application: "Desk".into(),
            name: name.into(),
            kind: kind.into(),
            requires: vec![],
            settings: settings
                .iter()
                .map(|(path, value)| DeploySettingNode {
                    path: (*path).into(),
                    value: DeployValueNode::Word((*value).into()),
                })
                .collect(),
            env: vec![],
            designs: vec![DeployBindingNode {
                source: "desk.ddd".into(),
                module: None,
            }],
            flows: vec![],
            ordinal: 0,
        }
    }

    fn profile(
        name: &str,
        target: &str,
        defaults: &[(&str, &str)],
        mappings: &[(&str, &str)],
    ) -> DeployProfileNode {
        DeployProfileNode {
            source_path: "desk.deploy".into(),
            name: name.into(),
            target: target.into(),
            defaults: defaults
                .iter()
                .map(|(path, value)| DeploySettingNode {
                    path: (*path).into(),
                    value: DeployValueNode::Word((*value).into()),
                })
                .collect(),
            policies: vec![],
            mappings: mappings
                .iter()
                .map(|(kind, resource)| DeployMappingNode {
                    profile: name.into(),
                    kind: (*kind).into(),
                    resource: (*resource).into(),
                })
                .collect(),
            transports: vec![],
        }
    }

    fn model(profiles: Vec<DeployProfileNode>, api_settings: &[(&str, &str)]) -> DeployModelGraph {
        let deployments = profiles
            .iter()
            .map(|profile| DeployDeploymentNode {
                source_path: "desk.deploy".into(),
                name: format!("{}Live", profile.name),
                application: "Desk".into(),
                profile: profile.name.clone(),
                configure: vec![],
            })
            .collect();
        DeployModelGraph {
            source_path: "desk.deploy".into(),
            applications: vec![DeployApplicationNode {
                source_path: "desk.deploy".into(),
                name: "Desk".into(),
                components: vec![
                    component("api", "api", api_settings),
                    component("db", "database", &[]),
                ],
                connections: vec![DeployConnectionNode {
                    application: "Desk".into(),
                    from: "api".into(),
                    to: "db".into(),
                }],
            }],
            profiles,
            deployments,
        }
    }

    fn hosts() -> BTreeMap<String, CaseHost> {
        BTreeMap::from([(
            "RefundDesk".to_string(),
            CaseHost {
                component: "api".into(),
                kind: "api".into(),
                application: "Desk".into(),
                deploy_source: "desk.deploy".into(),
            },
        )])
    }

    fn run(models: &[DeployModelGraph], workers: bool, target: DatabaseTarget) -> CaseProjection {
        project(
            &["RefundDesk".to_string()],
            &hosts(),
            models,
            workers,
            target,
        )
    }

    #[test]
    fn in_host_targets_run_the_engine_and_compose_is_selected() {
        for target in ["standalone", "dockerCompose", "kubernetes"] {
            let models = [model(
                vec![profile("local", target, &[("db.engine", "postgres")], &[])],
                &[],
            )];
            let projection = run(&models, false, DatabaseTarget::Postgres);
            assert!(
                projection.refusals.is_empty(),
                "{target}: {:?}",
                projection.refusals
            );
            assert_eq!(projection.deployments.len(), 1);
            assert_eq!(projection.deployments[0].case_store, "postgres");
            assert_eq!(projection.compose().is_some(), target == DOCKER_COMPOSE);
        }
    }

    #[test]
    fn the_case_store_follows_the_connected_database_engine() {
        for (engine, refused) in [("postgres", false), ("sqlite", true), ("d1", true)] {
            let models = [model(
                vec![profile(
                    "local",
                    "kubernetes",
                    &[("db.engine", engine)],
                    &[],
                )],
                &[],
            )];
            let projection = run(&models, false, DatabaseTarget::Postgres);
            assert_eq!(!projection.refusals.is_empty(), refused, "{engine}");
            if refused {
                assert!(
                    projection.refusals[0].contains(&format!("stores its instances in `{engine}`"))
                );
                assert!(projection.refusals[0].contains("database component it connects to"));
            }
        }
    }

    #[test]
    fn an_explicit_case_store_wins_and_is_refused_by_name() {
        let models = [model(
            vec![profile(
                "local",
                "standalone",
                &[("db.engine", "postgres"), ("api.caseStore", "sqlite")],
                &[],
            )],
            &[],
        )];
        let projection = run(&models, false, DatabaseTarget::Postgres);
        assert_eq!(projection.refusals.len(), 1);
        assert!(
            projection.refusals[0].contains("`sqlite` (from the hosting component's `caseStore`)")
        );
    }

    #[test]
    fn the_edge_without_a_workflows_mapping_is_a_named_rejection() {
        // The superseded Durable Objects mapping: refused, pointing at
        // the Workflows mapping that replaces it.
        let edge = profile(
            "edge",
            CLOUDFLARE_WORKERS,
            &[("db.engine", "d1")],
            &[("api", DURABLE_OBJECTS_MAPPING)],
        );
        let projection = run(&[model(vec![edge], &[])], false, DatabaseTarget::Postgres);
        assert_eq!(projection.refusals.len(), 1);
        assert!(projection.workflows.is_empty());
        let refusal = &projection.refusals[0];
        assert!(refusal.contains("deployment `edgeLive`"), "{refusal}");
        assert!(
            refusal.contains("maps `api -> cloudflare.durableObjects`"),
            "{refusal}"
        );
        assert!(
            refusal.contains("add a `api -> cloudflare.workflows` mapping"),
            "{refusal}"
        );
        // Without any mapping the refusal names the one it lacks.
        let bare = profile("edge", CLOUDFLARE_WORKERS, &[], &[]);
        let projection = run(&[model(vec![bare], &[])], false, DatabaseTarget::Postgres);
        assert!(
            projection.refusals[0]
                .contains("through a `api -> cloudflare.workflows` profile mapping"),
            "{}",
            projection.refusals[0]
        );
    }

    #[test]
    fn a_workflows_mapping_hosts_the_case_on_cloudflare_workflows() {
        // The projection store follows the CM5 rule-12 resolution: the
        // connected database's engine, else postgres.
        for (defaults, store) in [
            (vec![("db.engine", "d1")], "d1"),
            (vec![("db.engine", "postgres")], "postgres"),
            (vec![], "postgres"),
            (
                vec![("db.engine", "d1"), ("api.caseStore", "postgres")],
                "postgres",
            ),
        ] {
            let edge = profile(
                "edge",
                CLOUDFLARE_WORKERS,
                &defaults,
                &[("api", WORKFLOWS_MAPPING)],
            );
            {
                let projection = run(
                    &[model(vec![edge.clone()], &[])],
                    true,
                    DatabaseTarget::Postgres,
                );
                assert_eq!(
                    projection.workflows,
                    vec![CaseWorkflowHosting {
                        case: "RefundDesk".into(),
                        deployment: "edgeLive".into(),
                        profile: "edge".into(),
                        component: "api".into(),
                        case_store: store.into(),
                    }],
                    "{defaults:?}"
                );
                assert!(projection.deployments.is_empty());
                // The preview refusal is enforced unless the run opts in.
                assert!(projection.refusals.is_empty(), "{:?}", projection.refusals);
                let enforced = projection.refusals_with(false);
                assert_eq!(enforced.len(), 1, "{enforced:?}");
                assert!(enforced[0].contains("case_workflows_preview = true"));
                assert!(enforced[0].contains(&format!("projection store `{store}`")));
                assert!(projection.refusals_with(true).is_empty());
            }
            // A monolith run cannot host a Workflows case.
            let monolith = run(
                &[model(vec![edge.clone()], &[])],
                false,
                DatabaseTarget::Postgres,
            );
            assert!(monolith.workflows.is_empty());
            assert!(monolith.refusals[0].contains("deployment_topology = \"workers\""));
        }
    }

    #[test]
    fn both_mappings_host_the_case_on_workflows() {
        // The pinned compiler needs the Durable Objects mapping; codegraph
        // picks the Workflows one beside it.
        let edge = profile(
            "edge",
            CLOUDFLARE_WORKERS,
            &[("db.engine", "d1")],
            &[("api", DURABLE_OBJECTS_MAPPING), ("api", WORKFLOWS_MAPPING)],
        );
        let projection = run(&[model(vec![edge], &[])], true, DatabaseTarget::Postgres);
        assert_eq!(projection.workflows.len(), 1);
        assert_eq!(projection.workflows[0].case_store, "d1");
        assert!(projection.refusals_with(false)[0].contains("preview"));
    }

    #[test]
    fn a_workflows_hosting_refuses_an_unsupported_projection_store() {
        let edge = profile(
            "edge",
            CLOUDFLARE_WORKERS,
            &[("api.caseStore", "durableObjects")],
            &[("api", WORKFLOWS_MAPPING)],
        );
        let projection = run(&[model(vec![edge], &[])], true, DatabaseTarget::Postgres);
        assert!(projection.workflows.is_empty());
        assert_eq!(projection.refusals.len(), 1);
        assert!(
            projection.refusals[0].contains("projects its read model into `durableObjects`"),
            "{}",
            projection.refusals[0]
        );
        assert!(projection.refusals[0].contains("`caseStore: d1`"));
    }

    #[test]
    fn a_workflows_mapping_for_another_kind_does_not_host_the_case() {
        let edge = profile(
            "edge",
            CLOUDFLARE_WORKERS,
            &[],
            &[("worker", WORKFLOWS_MAPPING)],
        );
        let projection = run(&[model(vec![edge], &[])], true, DatabaseTarget::Postgres);
        assert!(projection.workflows.is_empty());
        assert!(projection.refusals[0].contains("`api -> cloudflare.workflows`"));
    }

    #[test]
    fn a_monolith_run_selects_the_in_host_deployment_beside_an_edge_one() {
        // Upstream examples/support: production on kubernetes, edgeLive on
        // the edge — the monolith run projects onto kubernetes only.
        let models = [model(
            vec![
                profile("k8s", "kubernetes", &[("db.engine", "postgres")], &[]),
                profile(
                    "edge",
                    CLOUDFLARE_WORKERS,
                    &[("db.engine", "d1")],
                    &[("api", DURABLE_OBJECTS_MAPPING)],
                ),
            ],
            &[],
        )];
        let projection = run(&models, false, DatabaseTarget::Postgres);
        assert!(projection.refusals.is_empty(), "{:?}", projection.refusals);
        assert_eq!(projection.deployments.len(), 1);
        assert_eq!(projection.deployments[0].target, "kubernetes");
        // ...and a workers run is the edge: refused (the profile maps the
        // superseded Durable Objects backend, not Workflows).
        let projection = run(&models, true, DatabaseTarget::Postgres);
        assert_eq!(projection.refusals.len(), 1);
        assert!(projection.refusals[0].contains("`cloudflareWorkers` deployment `edgeLive`"));
        assert!(projection.workflows.is_empty());
    }

    #[test]
    fn several_compose_deployments_are_refused_by_name() {
        let models = [model(
            vec![
                profile("one", DOCKER_COMPOSE, &[("db.engine", "postgres")], &[]),
                profile(
                    "two",
                    DOCKER_COMPOSE,
                    &[("db.engine", "postgres"), ("api.port", "x")],
                    &[],
                ),
            ],
            &[],
        )];
        let projection = run(&models, false, DatabaseTarget::Postgres);
        assert_eq!(projection.refusals.len(), 1, "{:?}", projection.refusals);
        assert!(projection.refusals[0].contains("`oneLive`"));
        assert!(projection.refusals[0].contains("`twoLive`"));
        assert!(projection.refusals[0].contains("ONE docker-compose.yml"));
    }

    #[test]
    fn a_sqlite_run_refuses_the_case_plane_whatever_the_deploy_says() {
        // `.deploy` says postgres; the run's database target is sqlite — the
        // generated app (repository, pgmq, RLS) is a sqlite app, so the
        // case plane is refused by name.
        let models = [model(
            vec![profile(
                "local",
                "dockerCompose",
                &[("db.engine", "postgres")],
                &[],
            )],
            &[],
        )];
        let projection = run(&models, false, DatabaseTarget::Sqlite);
        assert_eq!(projection.refusals.len(), 1, "{:?}", projection.refusals);
        assert!(projection.refusals[0].contains("database_target` is `sqlite`"));
        assert!(projection.deployments.is_empty());
    }

    #[test]
    fn without_a_deploy_binding_the_store_follows_the_database_target() {
        let none = BTreeMap::new();
        let cases = ["RefundDesk".to_string()];
        assert!(
            project(&cases, &none, &[], false, DatabaseTarget::Postgres)
                .refusals
                .is_empty()
        );
        let sqlite = project(&cases, &none, &[], false, DatabaseTarget::Sqlite);
        assert!(sqlite.refusals[0].contains("`database_target` is `sqlite`"));
        let workers = project(&cases, &none, &[], true, DatabaseTarget::Postgres);
        assert!(workers.refusals[0].contains("workers topology"));
    }
}
