//! The interaction, design, event, deployment and case ingestion passes: IFML,
//! `.ddd` (with the cases it owns), `.evt`, `.deploy`, the config-defined API
//! model, modeled charts and OpenAPI. They run AFTER the domain-plane passes so
//! every reference resolves against the full ingested title set; `.deploy`
//! compiles against its own `.ddd`/`.ifml` imports.

use codegraph_backend::Backend;

use crate::driver::args::SourceArgs;
use crate::error::Result;

/// The interaction/design/event/deployment/API-model/chart/OpenAPI ingest
/// passes. Skipped entirely by the caller when the graph cache reused the
/// persisted graph.
pub(in crate::driver) async fn run_design_ingest_passes(
    be: &Backend,
    domain_config: &codegraph_config::config::DomainConfig,
    sources: &SourceArgs<'_>,
) -> Result<()> {
    // Pass actors: standalone actor policies (issue #236). Runs before the
    // IFML pass so the flows' own policy imports meet the standalone
    // declarations through the divergence check (issue #238).
    ingest_actor_files(be, sources.actor_files).await?;

    // Pass ifml: Ingest IFML DSL files (if provided) through the shared
    // front door (issue #591, see `ingestion::ifml`).
    if !sources.ifml_files.is_empty() {
        super::ifml::ingest_ifml_files(be, sources.ifml_files, &domain_config.defaults.type_suffix)
            .await?;
    }

    // Pass ddd: Ingest pherolang .ddd design files (issue #449): compiled
    // against their imported .mox domains and landed as the DDD design
    // plane. Runs AFTER the schema passes so design classes resolve
    // against the full ingested title set; a compile error is a hard
    // error (the RosettaModel precedent).
    if !sources.ddd_files.is_empty() {
        println!("Pass ddd: {} ddd files to ingest", sources.ddd_files.len());
        let ddd_stats = crate::ingest::ddd_ingest::ingest_ddd_files(
            be.ingestor(),
            be.querier(),
            sources.ddd_files,
            domain_config,
        )
        .await?;
        println!("Pass ddd complete: {ddd_stats}");
    }

    // Pass evt: Ingest pherolang .evt event-contract files (issue #454):
    // compiled against their imported .mox domains and landed as the
    // events plane. Runs AFTER the schema passes so payload field types
    // resolve against the full ingested title set; a compile error is a
    // hard error (the DddModel precedent).
    if !sources.evt_files.is_empty() {
        println!("Pass evt: {} evt files to ingest", sources.evt_files.len());
        let evt_stats = crate::ingest::evt_ingest::ingest_evt_files(
            be.ingestor(),
            be.querier(),
            sources.evt_files,
            domain_config,
        )
        .await?;
        println!("Pass evt complete: {evt_stats}");
    }

    // Pass deploy: Ingest pherolang .deploy deployment files (pherolang #49):
    // compiled against their imported .ddd designs and .ifml flows and
    // landed as the deployment plane. A compile error is a hard error
    // (the EvtModel precedent).
    if !sources.deploy_files.is_empty() {
        println!(
            "Pass deploy: {} deploy files to ingest",
            sources.deploy_files.len()
        );
        let deploy_stats =
            crate::ingest::deploy_ingest::ingest_deploy_files(be.ingestor(), sources.deploy_files)
                .await?;
        println!("Pass deploy complete: {deploy_stats}");
    }

    // Pass api-model: Ingest API model from domain configuration
    ingest_api_model(be, domain_config).await?;

    // Pass charts: Ingest modeled charts from the `[charts]` config table
    // (issue #577). Runs AFTER the schema passes so entity refs resolve
    // against the full ingested title set; the deprecated
    // `has_orgchart` sugar synthesizes org entries here (WARN).
    if !domain_config.charts.is_empty()
        || crate::ingest::chart_ingest::has_orgchart_sugar(domain_config)
    {
        let chart_stats = crate::ingest::chart_ingest::ingest_chart_definitions(
            be.ingestor(),
            be.querier(),
            domain_config,
        )
        .await?;
        println!("Pass charts complete: {chart_stats}");
    }

    // Pass openapi: Ingest OpenAPI spec files (if provided)
    if !sources.openapi_files.is_empty() {
        println!(
            "Pass openapi: {} OpenAPI files to ingest",
            sources.openapi_files.len()
        );
        for openapi_path in sources.openapi_files {
            let stats =
                crate::ingest::openapi_ingest::ingest_openapi_file(be.ingestor(), openapi_path)
                    .await?;
            println!("  ingested {}: {stats}", openapi_path.display());
        }
    }
    Ok(())
}

/// Pass actors: ingest the `--actor-files` policies (issue #236) — shared by
/// the full pipeline and the IFML-only path. A no-op without files.
pub(in crate::driver) async fn ingest_actor_files(
    be: &Backend,
    actor_files: &[std::path::PathBuf],
) -> Result<()> {
    if actor_files.is_empty() {
        return Ok(());
    }
    println!(
        "Pass actors: {} actor policy files to ingest",
        actor_files.len()
    );
    let ingested =
        crate::policy_sources::ingest_actor_files(be.ingestor(), be.querier(), actor_files).await?;
    let actors = be
        .querier()
        .get_actors()
        .await
        .map_err(crate::error::Error::Graph)?;
    println!(
        "Pass actors complete: {ingested} policy files, {} actors in the authorization plane",
        actors.len()
    );
    Ok(())
}

/// Pass api-model: ingest the API model from the domain configuration — shared by
/// the full pipeline and the IFML-only path.
pub(in crate::driver) async fn ingest_api_model(
    be: &Backend,
    domain_config: &codegraph_config::config::DomainConfig,
) -> Result<()> {
    let api_stats =
        crate::ingest::api_ingest::ingest_api_model(be.ingestor(), domain_config).await?;
    println!("Pass api-model complete: {api_stats}");
    Ok(())
}
