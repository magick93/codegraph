//! The domain-plane ingestion passes: mox-first, then rosetta, then JSON
//! Schema, then the #230 alias wiring (driver passes 1/1b/1a).
//!
//! Ordering is load-bearing: every title a pass bridges joins the skip-set
//! the later passes honour, so mox wins over rosetta and both win over a
//! same-titled JSON schema; imported-schema aliases resolve only once both
//! the imported files and the `--schemas` pass have landed.

use std::collections::HashSet;

use codegraph_backend::Backend;

use super::PassLog;
use crate::driver::args::SourceArgs;
use crate::error::Result;

/// Ingest the domain-plane model sources. `run` reports each pass; the
/// `classify` report runs the SAME passes quietly so its stdout stays the
/// classification report alone (the JSON format is machine output).
pub(in crate::driver) async fn ingest_models(
    be: &Backend,
    domain_config: &codegraph_config::config::DomainConfig,
    classifier_config: &codegraph_classifier::config::ClassifierConfig,
    ui_overrides: &codegraph_config::UiOverrideConfig,
    sources: &SourceArgs<'_>,
    log: PassLog,
) -> Result<()> {
    // Pass 1: Ingest pherolang .mox domain sources FIRST (mox-first, issue
    // #231): vocabularies with facets, class operations, derived features,
    // and schema/property nodes for mox-authored classes and enums. The
    // bridged class titles win schema-title conflicts because the schema
    // pass below skips every title created here. Diagnostics warn and never
    // fail the run — except missing/invalid `import schema` targets, which
    // are a hard error (issue #230): the lowered model's structural
    // references depend on them.
    let mut mox_covered: HashSet<String> = HashSet::new();
    let mut mox_stats = crate::ingest::mox_ingest::MoxIngestStats::default();
    let mut pending_alias_refs: Vec<crate::ingest::mox_ingest::PendingAliasRef> = Vec::new();
    // Every JSON pass ingests the classifier's composite ranges itself; a run
    // with none gets them below, after the model passes.
    let mut json_pass_ran = false;
    if !sources.mox_files.is_empty() {
        if log.reports() {
            println!("Pass 1: {} mox files to ingest", sources.mox_files.len());
        }
        let outcome = crate::ingest::mox_ingest::ingest_mox_files(
            be.ingestor(),
            be.querier(),
            sources.mox_files,
            domain_config,
            &domain_config.defaults.type_suffix,
        )
        .await?;
        if log.reports() {
            println!("Pass 1 complete: {}", outcome.stats);
        }
        mox_covered.extend(outcome.stats.bridged_titles.iter().cloned());
        mox_stats = outcome.stats;
        pending_alias_refs = outcome.pending_alias_refs;

        // Pass 1 (imports): the .mox model's imported JSON schema files go
        // through the same pipeline as --schemas, BEFORE the schema pass so
        // their titles join the skip-set and a file passed both ways
        // ingests exactly once (issue #230).
        if !outcome.imported_files.is_empty() {
            let imported = crate::ingest::async_ingest::ingest_imported_schemas(
                be.ingestor(),
                &outcome.imported_files,
                classifier_config,
                ui_overrides,
                &domain_config.defaults.type_suffix,
            )
            .await?;
            json_pass_ran = true;
            if log.reports() {
                println!(
                    "Pass 1 imports: {} schema files ingested",
                    imported.ingested.schemas_created
                );
            }
            mox_covered.extend(imported.titles);
        }
    }

    // Pass 1b: Rosetta (Rune DSL) data-plane bridge (issues #256, #257).
    // Runs alongside mox and BEFORE the JSON schema pass: bridged titles
    // join the skip-set so a same-titled JSON schema never duplicates the
    // node. Mox keeps primary position (rosetta wins over JSON by passing
    // first; mox wins over rosetta). Rosetta provenance rides `origin` (not
    // mox's `source`), so the classifier auto-scores bridged types.
    if !sources.rosetta_files.is_empty() {
        if log.reports() {
            println!(
                "Pass 1b: {} rosetta files to ingest",
                sources.rosetta_files.len()
            );
        }
        let outcome = crate::ingest::rosetta_ingest::ingest_rosetta_files(
            be.ingestor(),
            be.querier(),
            sources.rosetta_files,
            domain_config,
            &domain_config.defaults.type_suffix,
        )
        .await?;
        if log.reports() {
            println!("Pass 1b complete: {}", outcome.stats);
        }
        mox_covered.extend(outcome.stats.bridged_titles.iter().cloned());
    }

    // Pass 1a: Ingest JSON schemas (no entity classification). Optional
    // under mox-first: skipped entirely when only .mox files are provided,
    // and titles already created from .mox are skipped within the pass.
    if let Some(schemas_dir) = sources.schemas {
        let empty_entities = HashSet::new();
        let ingest_result = crate::ingest::async_ingest::ingest_schemas_with_skips(
            be.ingestor(),
            schemas_dir,
            classifier_config,
            &empty_entities,
            ui_overrides,
            &domain_config.defaults.type_suffix,
            &mox_covered,
        )
        .await?;
        json_pass_ran = true;
        if log.reports() {
            println!(
                "Pass 1a: {} schemas ingested",
                ingest_result.schemas_created
            );
        }
    }

    // Pass 1a (alias wiring): imported-schema aliases resolve now that both
    // the imported files and the --schemas pass have run — exact title
    // match, then title + type suffix; misses warn and skip the edge
    // (issue #230).
    if !pending_alias_refs.is_empty() {
        crate::ingest::mox_ingest::wire_alias_refs(
            be.ingestor(),
            be.querier(),
            &pending_alias_refs,
            &domain_config.defaults.type_suffix,
            &mut mox_stats,
        )
        .await?;
        if log.reports() {
            println!(
                "Pass 1a wiring: {} aliases resolved, {} unresolved",
                mox_stats.resolved_aliases, mox_stats.unresolved_aliases
            );
        }
    }

    // Pass 1a (composite ranges): `[[composite_ranges]]` collapse a schema's
    // start/end fields into one range column (e.g. DATERANGE). The edges key
    // on schema title + property name, so the pass applies to mox and
    // rosetta classes too; before this, a run without a JSON pass never ran
    // it and the fields stayed two plain columns.
    if !json_pass_ran && !classifier_config.composite_ranges.is_empty() {
        crate::ingest::async_ingest::ingest_composite_ranges(be.ingestor(), classifier_config)
            .await?;
    }
    for gap in composite_range_gaps(be.querier(), classifier_config).await? {
        eprintln!("warning: classifier: {gap}");
    }
    Ok(())
}

/// The `[[composite_ranges]]` entries the graph cannot apply: the schema is
/// not defined by any model source, or it has no property named like the
/// configured start/end field. The edges such an entry produces match
/// nothing, so without this the range is dropped silently.
pub(in crate::driver) async fn composite_range_gaps(
    querier: &dyn codegraph_core::traits::GraphQuerier,
    classifier_config: &codegraph_classifier::config::ClassifierConfig,
) -> Result<Vec<String>> {
    let mut gaps = Vec::new();
    for cr in &classifier_config.composite_ranges {
        let column = &cr.column;
        if querier
            .get_schema(&cr.schema)
            .await
            .map_err(crate::error::Error::Graph)?
            .is_none()
        {
            gaps.push(format!(
                "composite range `{column}` names schema `{}`, which no model source defines; \
                 the range is not applied (the schema key is the type's title, e.g. the mox class name)",
                cr.schema
            ));
            continue;
        }
        let props = querier
            .get_properties(&cr.schema)
            .await
            .map_err(crate::error::Error::Graph)?;
        for (role, field) in [("start", &cr.start), ("end", &cr.end)] {
            if !props.iter().any(|p| &p.name == field) {
                gaps.push(format!(
                    "composite range `{column}`: schema `{}` has no field `{field}` (the {role} field); \
                     the range is not applied",
                    cr.schema
                ));
            }
        }
    }
    Ok(gaps)
}

#[cfg(test)]
mod tests {
    use super::composite_range_gaps;

    const MOX: &str = r#"
package common

class EmploymentType {
    String title
    date validFrom
    date[0..1] validTo
}
"#;

    const DOMAINS: &str = r#"
[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
"#;

    fn classifier(
        schema: &str,
        start: &str,
        end: &str,
    ) -> codegraph_classifier::config::ClassifierConfig {
        codegraph_classifier::config::parse_classifier_config_str(&format!(
            "[[composite_ranges]]\nschema = \"{schema}\"\nstart = \"{start}\"\nend = \"{end}\"\n\
             column = \"effective_period\"\npostgres = \"DATERANGE\"\nrust = \"DateRange\"\n"
        ))
        .unwrap()
    }

    async fn mox_graph() -> codegraph_core::mock::MockEngine {
        let dir = tempfile::tempdir().unwrap();
        let mox = dir.path().join("common.mox");
        std::fs::write(&mox, MOX).unwrap();
        let config = codegraph_config::config::parse_domain_config_str(DOMAINS).unwrap();
        let engine = codegraph_core::mock::MockEngine::new();
        crate::ingest::mox_ingest::ingest_mox_files(&engine, &engine, &[mox], &config, "Type")
            .await
            .unwrap();
        engine
    }

    #[tokio::test]
    async fn a_range_over_a_mox_class_resolves() {
        let engine = mox_graph().await;
        let gaps = composite_range_gaps(
            &engine,
            &classifier("EmploymentType", "validFrom", "validTo"),
        )
        .await
        .unwrap();
        assert!(gaps.is_empty(), "{gaps:?}");
    }

    #[tokio::test]
    async fn an_unknown_schema_or_field_is_named() {
        let engine = mox_graph().await;
        let gaps = composite_range_gaps(&engine, &classifier("Employment", "validFrom", "validTo"))
            .await
            .unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!(gaps[0].contains("names schema `Employment`"), "{gaps:?}");

        let gaps = composite_range_gaps(&engine, &classifier("EmploymentType", "start", "validTo"))
            .await
            .unwrap();
        assert_eq!(gaps.len(), 1, "{gaps:?}");
        assert!(
            gaps[0].contains("no field `start` (the start field)"),
            "{gaps:?}"
        );
    }
}
