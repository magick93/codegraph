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
        ) {
            Ok(refusals) => refusals
                .into_iter()
                .map(|message| format!("FAIL case deployment — {message}"))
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
    )
}

fn analyze(
    ddd: Vec<PathBuf>,
    deploy: Vec<PathBuf>,
    config: DomainConfig,
    workers_topology: bool,
    database_target: codegraph_generate::db::dialect::DatabaseTarget,
    workflows_preview: bool,
) -> Result<Vec<String>, String> {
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
        codegraph_generate::cases::case_deployment_refusals(
            backend.querier(),
            workers_topology,
            database_target,
            workflows_preview,
        )
        .await
        .map_err(|e| e.to_string())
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
