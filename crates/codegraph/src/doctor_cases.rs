//! Doctor parity for the case deployment projection (issue #921, epic #872).
//!
//! The run path's `ValidationPass::check_case_deployment` is the one
//! enforcement of the projection rules:
//! - the edge (cloudflareWorkers / the workers topology) without a
//!   `cloudflare.workflows` mapping;
//! - the case-store resolution and its unsupported stores;
//! - several dockerCompose deployments of one application.
//!
//! Doctor holds compiled artifacts but no codegraph graph. It therefore
//! ingests the same `.ddd` (with their owned cases) and `.deploy` sources
//! into a SCRATCH in-memory graph and runs the SAME function,
//! `codegraph_generate::cases::case_deployment_refusals`, so the refusal
//! text cannot drift. The `doctor_events` pattern: a scoped worker thread
//! with its own current-thread runtime keeps `cmd_doctor` synchronous.
//!
//! The decision-task bindings ride the same pass (issue #934, the edge's
//! "decision-task support"): a decision binds from the case models alone —
//! its gathered `.dmn` model and case-file inputs/outputs — so doctor runs
//! the run path's own `case_decision_refusals` and prints its text as
//! `FAIL case executor — …`. Service tasks bind to generated routes, which
//! need the schema graph doctor does not hold: they stay run-path-only.
//!
//! The host-raised listeners a case's external triggers lower to
//! (pherolang#452) ride it too: the run path's `case_event_refusals`, printed
//! as `FAIL case events — …`.
//!
//! Presence-gated: silent unless a `.ddd` design owns a case.

use std::path::PathBuf;

use codegraph_config::DomainConfig;

use crate::doctor_graph::UnionGather;

/// The doctor case-deployment lines over explicit sources: `FAIL case
/// deployment — …` per refusal (the run path hard-errors on each), or one
/// `INFO` line when the analysis cannot run.
#[must_use]
pub fn case_deployment_diagnostics(
    ddd: &[PathBuf],
    deploy: &[PathBuf],
    config: &DomainConfig,
    workers_topology: bool,
    database_target: codegraph_generate::db::dialect::DatabaseTarget,
    workflows_preview: bool,
    workflows_runtime: codegraph_generate::profile::CaseWorkflowsRuntime,
) -> Vec<String> {
    let ddd = ddd.to_vec();
    let deploy = deploy.to_vec();
    let config = config.clone();
    std::thread::spawn(move || {
        match analyze(
            ddd,
            deploy,
            config,
            workers_topology,
            database_target,
            workflows_preview,
            workflows_runtime,
        ) {
            Ok((refusals, infos)) => refusals
                .into_iter()
                .map(|(check, message)| format!("FAIL {check} — {message}"))
                .chain(infos.into_iter().map(|line| format!("INFO {line}")))
                .collect(),
            Err(reason) => vec![format!(
                "INFO case deployment — analysis skipped ({reason})"
            )],
        }
    })
    .join()
    .unwrap_or_else(|_| {
        vec!["INFO case deployment — analysis skipped (worker thread panicked)".to_string()]
    })
}

/// The doctor lines for a `codegraph doctor` run: silent unless a design
/// owns a case; the plan facts come from the resolved profile.
fn case_deployment_lines(
    args: &crate::init::commands::DoctorArgs,
    config: Option<&DomainConfig>,
    cross: &UnionGather,
    build_plan: Option<&crate::profile::BuildPlan>,
) -> Vec<String> {
    if cross.cases.is_empty() {
        return Vec::new();
    }
    let Some(config) = config else {
        return vec![
            "INFO case deployment — analysis skipped (domains.toml unparseable)".to_string(),
        ];
    };
    case_deployment_diagnostics(
        &args.ddd_files,
        &args.deploy_files,
        config,
        build_plan.is_some_and(|plan| {
            plan.deployment_topology == codegraph_generate::profile::DeploymentTopology::Workers
        }),
        build_plan
            .map(|plan| plan.database_target())
            .unwrap_or_default(),
        build_plan.is_some_and(|plan| plan.case_workflows_preview),
        build_plan
            .map(|plan| plan.case_workflows_runtime)
            .unwrap_or_default(),
    )
}

/// `(check, message)` refusals, each a doctor `FAIL` line.
type Refusals = Vec<(&'static str, String)>;

fn analyze(
    ddd: Vec<PathBuf>,
    deploy: Vec<PathBuf>,
    config: DomainConfig,
    workers_topology: bool,
    database_target: codegraph_generate::db::dialect::DatabaseTarget,
    workflows_preview: bool,
    workflows_runtime: codegraph_generate::profile::CaseWorkflowsRuntime,
) -> Result<(Refusals, Vec<String>), String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the doctor runtime: {e}"))?;
    runtime.block_on(async move {
        let backend =
            codegraph_backend::create_backend(&codegraph_backend::BackendConfig::default())
                .await
                .map_err(|e| e.to_string())?;
        crate::ingest::ddd_ingest::ingest_ddd_files(
            backend.ingestor(),
            backend.querier(),
            &ddd,
            &config,
        )
        .await
        .map_err(|e| e.to_string())?;
        if !deploy.is_empty() {
            crate::ingest::deploy_ingest::ingest_deploy_files(backend.ingestor(), &deploy)
                .await
                .map_err(|e| e.to_string())?;
        }
        let mut refusals: Vec<(&'static str, String)> =
            codegraph_generate::cases::case_deployment_refusals(
                backend.querier(),
                workers_topology,
                database_target,
                workflows_preview,
                workflows_runtime,
            )
            .await
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|message| ("case deployment", message))
            .collect();
        let models = backend
            .querier()
            .get_case_models()
            .await
            .map_err(|e| e.to_string())?;
        refusals.extend(
            codegraph_generate::cases::executor::case_decision_refusals(&models)
                .into_iter()
                .map(|message| ("case executor", message)),
        );
        // The host-raised listeners (pherolang#452): the run path's
        // graph-free refusals (a listener kind the runtime does not raise,
        // every listener at the edge). The route checks of a domain-event
        // listener need the entity schemas doctor does not hold — they stay
        // run-path-only.
        refusals.extend(
            models
                .iter()
                .flat_map(|model| &model.cases)
                .flat_map(|case| {
                    codegraph_generate::cases::events::listener_refusals(case, workers_topology)
                })
                .map(|message| ("case events", message)),
        );
        // Issue #971: whether each Workflows-hosted case compiles to a
        // native Workflow, or which constructs keep it off the compiler.
        let mut infos = Vec::new();
        if workers_topology {
            let projection =
                codegraph_generate::cases::project_cases(backend.querier(), true, database_target)
                    .await
                    .map_err(|e| e.to_string())?;
            for hosting in &projection.workflows {
                let Some(case) = models
                    .iter()
                    .flat_map(|model| &model.cases)
                    .find(|case| case.name == hosting.case)
                else {
                    continue;
                };
                infos.push(
                    match codegraph_generate::cases::compile::compile_case(
                        &case.name,
                        &case.definition_json,
                    ) {
                        Ok(plan) => format!(
                            "case workflows — `{}` compiles to a native Workflow ({} named \
                             steps/waits)",
                            case.name,
                            plan.steps.len()
                        ),
                        // Under the compiled runtime the refusal is a FAIL
                        // above; under the interpreter it is informational.
                        Err(_)
                            if workflows_preview
                                && workflows_runtime
                                    == codegraph_generate::profile::CaseWorkflowsRuntime::Compiled =>
                        {
                            continue;
                        }
                        Err(refusals) => format!(
                            "case workflows — `{}` does not compile to a native Workflow yet \
                             (it runs on the cmmn-rs interpreter): {}",
                            case.name,
                            refusals
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                                .join("; ")
                        ),
                    },
                );
            }
        }
        Ok((refusals, infos))
    })
}

/// Print the lines and return the hard-failure count.
pub(crate) fn report(
    args: &crate::init::commands::DoctorArgs,
    config: Option<&DomainConfig>,
    cross: &UnionGather,
    build_plan: Option<&crate::profile::BuildPlan>,
) -> usize {
    let lines = case_deployment_lines(args, config, cross, build_plan);
    for line in &lines {
        println!("  {line}");
    }
    lines.iter().filter(|line| line.starts_with("FAIL")).count()
}
