//! The pre-generation validation surface. A broken model or config never
//! half-generates: every gate here runs before any tree is written.

use std::path::Path;

use codegraph_backend::Backend;

use crate::error::Result;

/// The pre-generation validation surface: ValidationPass (topology-aware,
/// issue #663), the #450 function-binding checks, and the #625 media
/// config validation. A broken config never half-generates.
pub(super) async fn run_validation_gates(
    be: &Backend,
    domain_config: &codegraph_config::config::DomainConfig,
    build_plan: Option<&crate::profile::BuildPlan>,
) -> Result<()> {
    run_validation(
        be.querier(),
        domain_config,
        crate::validate::ValidationOptions::from_plan(build_plan),
    )
    .await?;

    // Function bindings (issue #450): unknown function names are hard
    // config errors naming the offender; `sql` bindings are refused on
    // the sqlite dialect, `sql` and `external` ones on Workers. No-op when
    // the `[functions]` table is absent.
    let binding_errors = crate::validate::check_function_bindings(
        be.querier(),
        domain_config,
        &build_plan
            .map(|p| p.database_target().to_string())
            .unwrap_or_else(|| "postgres".to_string()),
        build_plan.is_some_and(|p| {
            p.deployment_topology() == crate::profile::DeploymentTopology::Workers
        }),
    )
    .await;
    if !binding_errors.is_empty() {
        return Err(crate::error::Error::Config(binding_errors.join("; ")));
    }
    // Issue #337: every HTTP-exposed function's signature must resolve to
    // generated Rust types — a broken binding never half-generates.
    let binding_errors = codegraph_generate::ddd::functions_api::check_exposed_function_types(
        be.querier(),
        domain_config,
    )
    .await;
    if !binding_errors.is_empty() {
        return Err(crate::error::Error::Config(binding_errors.join("; ")));
    }

    // Media storage (issue #625 PR-A): provider capability matrix, key
    // template, and graph resolution are hard config errors naming the
    // domain — a broken media config never half-generates. No-op when no
    // domain declares [media].
    codegraph_generate::media::validate_media_configs(be.querier(), domain_config).await?;
    Ok(())
}

#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) async fn run_validation(
    querier: &dyn codegraph_core::traits::GraphQuerier,
    config: &codegraph_config::DomainConfig,
    options: crate::validate::ValidationOptions,
) -> Result<()> {
    let issues = crate::validate::ValidationPass::run_with_options(querier, config, options).await;
    let errors: Vec<_> = issues
        .iter()
        .filter(|i| matches!(i.severity, crate::validate::Severity::Error))
        .collect();
    if !errors.is_empty() {
        for e in &errors {
            eprintln!("  ERR  {} [{}]: {}", e.entity, e.check, e.message);
        }
        return Err(crate::error::Error::Validation(format!(
            "{} validation errors found",
            errors.len()
        )));
    }
    for w in issues
        .iter()
        .filter(|i| matches!(i.severity, crate::validate::Severity::Warning))
    {
        eprintln!("  WARN {} [{}]: {}", w.entity, w.check, w.message);
    }
    Ok(())
}

/// Case versioning (issue #881): the committed `cases.lock.json` beside
/// domains.toml (`lock_dir`) pins every deployed case definition; a
/// breaking change without a declared migration (or a version-rule
/// violation) is refused before any tree is written. Skipped under the
/// workers topology, where the case plane itself is refused
/// (`check_case_deployment`, #878).
///
/// Its own function, awaited BOXED: inlined, its locals and the case
/// planning future widened `run_with_graph_cache`'s debug-build poll frame,
/// which every later stage (generation, the Tera parse) runs beneath — the
/// 2 MiB test-thread stack of `boot_migration_tests` overflowed on a
/// case-free model (PR #927 CI).
pub(super) async fn check_case_versions(
    db: &dyn codegraph_core::traits::GraphQuerier,
    domain_config: &codegraph_config::DomainConfig,
    build_plan: Option<&codegraph_generate::profile::BuildPlan>,
    lock_dir: &Path,
    project_config: &codegraph_generate::ProjectConfig,
) -> Result<()> {
    if build_plan.is_some_and(|plan| {
        plan.deployment_topology == codegraph_generate::profile::DeploymentTopology::Workers
    }) {
        return Ok(());
    }
    let refusals = Box::pin(codegraph_generate::cases::versioned_refusals(
        db,
        domain_config,
        lock_dir,
        &codegraph_generate::ddd::service_ops::BodyRenderContext::from_project(project_config),
    ))
    .await
    .map_err(|error| crate::error::Error::Config(format!("case versioning: {error}")))?;
    match refusals.first() {
        Some(refusal) => Err(crate::error::Error::Config(format!(
            "case versioning: {refusal}"
        ))),
        None => Ok(()),
    }
}
