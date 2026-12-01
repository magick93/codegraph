//! The scaffold front door (issue #285): ingest the domain-plane model
//! sources exactly as `run` does, classify them with the shared algorithm,
//! and stamp the entity flags — then hand the classified graph to an
//! authoring tool (`ifml-scaffold`) that renders from it. The scaffold
//! never re-implements ingestion or classification, so a `.mox` /
//! `.rosetta` model scaffolds the same entities `run` generates.

use std::path::{Path, PathBuf};

use codegraph_backend::Backend;
use codegraph_config::config::DomainConfig;

use crate::classify::DomainClassificationResult;
use crate::driver::config_files::{load_classifier_config, load_domain_config, load_ui_overrides};
use crate::driver::graph_cache::in_memory_backend;
use crate::driver::ingestion::{PassLog, classification, models};
use crate::driver::sources::ModelSources;
use crate::error::{Error, Result};

/// The model sources a scaffold reads. `.mox` / `.rosetta` are primary;
/// `schemas` (+ `classifier`) is the legacy JSON Schema surface. At least
/// one source is required.
#[derive(Debug, Clone, Copy)]
pub struct ScaffoldSources<'a> {
    pub schemas: Option<&'a Path>,
    pub classifier: Option<&'a Path>,
    pub config_path: &'a Path,
    pub mox_files: &'a [PathBuf],
    pub rosetta_files: &'a [PathBuf],
}

/// A classified in-memory graph: the backend the sources were ingested
/// into (entity flags applied), the parsed domains.toml, and the per-domain
/// classification in sorted domain order.
pub struct ClassifiedModel {
    pub backend: Backend,
    pub domain_config: DomainConfig,
    pub classification: Vec<DomainClassificationResult>,
}

/// Ingest `sources` through the run's domain-plane passes, classify every
/// domain, and apply the entity flags to the graph.
pub async fn ingest_classified_model(sources: ScaffoldSources<'_>) -> Result<ClassifiedModel> {
    if sources.schemas.is_none() && sources.mox_files.is_empty() && sources.rosetta_files.is_empty()
    {
        return Err(Error::Config(
            "no model source: provide --mox-files or --rosetta-files (primary) or --schemas"
                .to_string(),
        ));
    }
    let domain_config = load_domain_config(sources.config_path)?;
    let classifier_config = load_classifier_config(sources.classifier)?;
    let ui_overrides = load_ui_overrides(sources.config_path)?;
    let backend = in_memory_backend().await?;

    let model_sources = ModelSources {
        schemas: sources.schemas,
        classifier: sources.classifier,
        mox_files: sources.mox_files,
        rosetta_files: sources.rosetta_files,
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_files: &[],
        openapi_files: &[],
    };
    models::ingest_models(
        &backend,
        &domain_config,
        &classifier_config,
        &ui_overrides,
        &model_sources,
        PassLog::Report,
    )
    .await?;

    let classification =
        classification::classify_domains(&backend, &domain_config, &classifier_config).await?;
    let entity_names = classification::entity_names(&classification, &domain_config);
    crate::ingest::async_ingest::reclassify_with_entities(
        backend.ingestor(),
        backend.querier(),
        &entity_names,
    )
    .await?;

    Ok(ClassifiedModel {
        backend,
        domain_config,
        classification,
    })
}
