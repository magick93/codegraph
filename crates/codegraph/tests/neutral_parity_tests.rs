//! Neutral-first parity gate (issue #1010, stage M1b).
//!
//! Every ingest path (JSON Schema, mox, rosetta) now computes a
//! target-neutral `PropertyNode::logical_type` from its real inputs, before
//! and independently of the legacy Postgres / Rust / SeaORM strings. This
//! test ingests every fixture corpus and checks that lowering the neutral
//! type reproduces the stored legacy strings exactly. Later stages flip the
//! legacy fields into realisations computed from `logical_type`; this gate
//! is what makes that flip safe.
//!
//! Since M2.0 the expectations come from the `codegraph-targets`
//! realisations (`Postgres`, `Rust`, `SeaOrm`), and the check
//! also covers names: property column and field names, and schema table
//! and type names.
//!
//! Since M2.1 ingest itself writes the realised spellings (see
//! `ingest::realise`), so for properties this gate now pins the wiring: a
//! property that reaches the graph carries the realised spellings. The
//! proof that realising changed nothing is the byte-identical output gates
//! (snapshots, goldens, canaries and the review tree).
//!
//! Since M2.2 `codegraph_targets::property::realise` covers references
//! too, and ingest asserts (in debug builds, so in every test that ingests
//! anything) that the realised spelling equals the one its path computed.
//!
//! Parity rules:
//! - every property carries a `logical_type`;
//! - every realised property's five stored spellings (column name and type,
//!   Rust field name and type, SeaORM type) equal the realisation exactly;
//! - only a type with a configured projection (a structured wrapper) is
//!   left to its ingest path;
//! - schema table and type names realise from the title's tokens.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use codegraph_core::mock::MockEngine;
use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use codegraph_core::types::{PropertyNode, SchemaNode};
use codegraph_grafeo::GrafeoEngine;
use codegraph_targets::property::{self, PropertySpelling};
use codegraph_targets::{NameKind, NameTokens, Postgres, Rust, TargetRealization};
use codegraph_type_contracts::TypeExpr;

const FIXTURES: &str = "tests/fixtures";

const MOX_CORPORA: &[&str] = &[
    "case_runtime",
    "collection_list_only",
    "collection_sets",
    "ddd",
    "dto_boundaries",
    "dto_boundaries_optional",
    "events_producer",
    "events_producer_corpus",
    "events_producer_declared_id",
    "evt",
    "graph_analytics",
    "ifml_commands",
    "ifml_gate",
    "machine_kernel",
    "machine_read_shapes",
    "media_cleanup",
    "media_runtime",
    "phantom_machine",
    "workers_gate",
];

const ROSETTA_CORPORA: &[&str] = &[
    "flywheel",
    "rosetta",
    "rosetta_bridge",
    "rosetta_regulatory",
    "rosetta_trade_state",
];

fn fixture(path: &str) -> PathBuf {
    Path::new(FIXTURES).join(path)
}

fn domain_config(dir: &Path) -> codegraph_config::config::DomainConfig {
    let own = dir.join("domains.toml");
    let path = if own.exists() {
        own
    } else {
        fixture("domains.toml")
    };
    codegraph_config::config::parse_domain_config(&path).unwrap()
}

fn files_with_extension(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == ext) {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Ingest batches: a corpus with its own `domains.toml` is one model and is
/// ingested together; a loose directory holds independent models, ingested
/// one file at a time.
fn batches(dir: &Path, ext: &str) -> Vec<Vec<PathBuf>> {
    let files = files_with_extension(dir, ext);
    if dir.join("domains.toml").exists() {
        vec![files]
    } else {
        files.into_iter().map(|f| vec![f]).collect()
    }
}

async fn all_properties(engine: &dyn GraphQuerier) -> BTreeMap<String, Vec<PropertyNode>> {
    engine
        .list_all_properties()
        .await
        .unwrap()
        .into_iter()
        .collect()
}

/// Strip one `List` layer, recording whether one was present.
fn element(logical: &TypeExpr) -> (&TypeExpr, bool) {
    match logical {
        TypeExpr::List(inner) => (inner, true),
        other => (other, false),
    }
}

/// Which ingest path produced a property.
#[derive(Clone, Copy)]
enum Source {
    JsonSchema,
    Mox,
    Rosetta,
}

#[derive(Default)]
struct Tally {
    checked: usize,
    exact: usize,
    refs: usize,
    mismatches: Vec<String>,
    unrealised: Vec<String>,
    stored_keys: usize,
    schemas: usize,
}

impl Tally {
    fn check(&mut self, source: Source, corpus: &str, schema: &str, prop: &PropertyNode) {
        self.checked += 1;
        if prop.stores_key {
            self.stored_keys += 1;
            if !matches!(source, Source::Mox) {
                self.mismatches.push(format!(
                    "{corpus}:{schema}.{}: only .mox stores key columns",
                    prop.name
                ));
            }
        }
        let at = format!("{corpus}:{schema}.{}", prop.name);
        let name = NameTokens::from_identifier(&prop.name);
        let Some(logical) = prop.logical_type.as_ref() else {
            self.mismatches.push(format!("{at}: no logical_type"));
            return;
        };
        if matches!(element(logical).0, TypeExpr::Ref { .. }) {
            self.refs += 1;
        }
        let Some(spelling) = property::realise(&name, logical, prop.stores_key) else {
            self.unrealised.push(format!("{at}: {logical:?}"));
            return;
        };
        let stored = PropertySpelling {
            pg_column_name: prop.pg_column_name.clone(),
            pg_column_type: prop.pg_column_type.clone(),
            rust_field_name: prop.rust_field_name.clone(),
            rust_field_type: prop.rust_field_type.clone(),
            sea_orm_type: prop.sea_orm_type.clone(),
        };
        if stored == spelling {
            self.exact += 1;
        } else {
            self.mismatches.push(format!(
                "{at}: realises to {spelling:?} but stored {stored:?}"
            ));
        }
    }

    /// Schema names: the table and the Rust type realise from the title's
    /// tokens (the type suffix stripped).
    fn check_schemas(&mut self, corpus: &str, schemas: &[SchemaNode], suffix: &str) {
        for schema in schemas {
            self.schemas += 1;
            let name =
                NameTokens::from_identifier(&codegraph_naming::strip_suffix(&schema.title, suffix));
            let names = (
                Postgres.name(&name, NameKind::Table),
                Rust.name(&name, NameKind::Type),
            );
            if names != (schema.pg_table_name.clone(), schema.rust_type_name.clone()) {
                self.mismatches.push(format!(
                    "{corpus}:{}: schema names realise to {names:?} but stored ({}, {})",
                    schema.title, schema.pg_table_name, schema.rust_type_name
                ));
            }
        }
    }

    fn check_all(
        &mut self,
        source: Source,
        corpus: &str,
        props: &BTreeMap<String, Vec<PropertyNode>>,
    ) {
        for (schema, list) in props {
            for prop in list {
                self.check(source, corpus, schema, prop);
            }
        }
    }
}

async fn ingest_json(engine: &dyn GraphIngestor) {
    let config = domain_config(Path::new(FIXTURES));
    let classifier =
        codegraph_classifier::config::parse_classifier_config(&fixture("classifier.toml")).unwrap();
    let entity_names: HashSet<String> = config
        .domains
        .values()
        .flat_map(|d| d.entities.iter().cloned())
        .collect();
    codegraph::ingest::async_ingest::ingest_schemas(
        engine,
        &fixture("schemas"),
        &classifier,
        &entity_names,
        &codegraph_config::UiOverrideConfig::default(),
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
}

async fn ingest_model(
    ingestor: &dyn GraphIngestor,
    querier: &dyn GraphQuerier,
    ext: &str,
    paths: &[PathBuf],
    config: &codegraph_config::config::DomainConfig,
) -> Result<(), String> {
    let suffix = &config.defaults.type_suffix;
    let result = if ext == "mox" {
        codegraph::ingest::mox_ingest::ingest_mox_files(ingestor, querier, paths, config, suffix)
            .await
            .map(|_| ())
    } else {
        codegraph::ingest::rosetta_ingest::ingest_rosetta_files(
            ingestor, querier, paths, config, suffix,
        )
        .await
        .map(|_| ())
    };
    result.map_err(|e| e.to_string())
}

/// `(schema, property) → (logical_type, stores_key)`, for comparing two
/// graphs.
type LogicalTypes = BTreeMap<(String, String), (Option<TypeExpr>, bool)>;

fn logical_types(props: &BTreeMap<String, Vec<PropertyNode>>) -> LogicalTypes {
    props
        .iter()
        .flat_map(|(schema, list)| {
            list.iter().map(|p| {
                (
                    (schema.clone(), p.name.clone()),
                    (p.logical_type.clone(), p.stores_key),
                )
            })
        })
        .collect()
}

/// M1c: the neutral type survives the Grafeo graph — what the in-memory
/// ingest computed is exactly what the persisted graph reads back.
async fn assert_grafeo_round_trip(label: &str, mock: &LogicalTypes, grafeo: &GrafeoEngine) {
    let persisted = logical_types(&all_properties(grafeo).await);
    assert_eq!(
        mock, &persisted,
        "{label}: neutral data differs after the Grafeo round trip"
    );
}

#[tokio::test]
async fn neutral_logical_types_lower_to_the_stored_legacy_strings() {
    let mut tally = Tally::default();
    let mock = MockEngine::new();
    ingest_json(&mock).await;
    let json_props = all_properties(&mock).await;
    tally.check_all(Source::JsonSchema, "schemas", &json_props);
    let json_suffix = domain_config(Path::new(FIXTURES)).defaults.type_suffix;
    tally.check_schemas(
        "schemas",
        &mock.list_schemas(None).await.unwrap(),
        &json_suffix,
    );
    let grafeo = GrafeoEngine::in_memory().unwrap();
    ingest_json(&grafeo).await;
    assert_grafeo_round_trip("schemas", &logical_types(&json_props), &grafeo).await;

    let mut ingested = 0usize;
    for (corpora, ext) in [(MOX_CORPORA, "mox"), (ROSETTA_CORPORA, "rosetta")] {
        for corpus in corpora {
            let dir = fixture(corpus);
            let config = domain_config(&dir);
            for paths in batches(&dir, ext) {
                let mock = MockEngine::new();
                if let Err(err) = ingest_model(&mock, &mock, ext, &paths, &config).await {
                    eprintln!("skip {paths:?}: {err}");
                    continue;
                }
                ingested += 1;
                let props = all_properties(&mock).await;
                let source = if ext == "mox" {
                    Source::Mox
                } else {
                    Source::Rosetta
                };
                tally.check_all(source, corpus, &props);
                let schemas = mock.list_schemas(None).await.unwrap();
                tally.check_schemas(corpus, &schemas, &config.defaults.type_suffix);
                let grafeo = GrafeoEngine::in_memory().unwrap();
                ingest_model(&grafeo, &grafeo, ext, &paths, &config)
                    .await
                    .unwrap();
                assert_grafeo_round_trip(corpus, &logical_types(&props), &grafeo).await;
            }
        }
    }

    eprintln!(
        "checked {} properties: {} exact, {} references, {} schemas, {} mismatches, {} model batches",
        tally.checked,
        tally.exact,
        tally.refs,
        tally.schemas,
        tally.mismatches.len(),
        ingested
    );
    assert!(
        tally.mismatches.is_empty(),
        "neutral parity mismatches:\n{}",
        tally.mismatches.join("\n")
    );
    assert!(ingested >= 25, "only {ingested} model batches ingested");
    assert!(
        tally.exact >= 1200,
        "only {} exact-parity properties",
        tally.exact
    );
    // Only types the realisations do not cover yet (a structured wrapper's
    // configured projection) keep their ingest path's spelling.
    assert!(
        tally.unrealised.len() <= 1,
        "unrealised properties:\n{}",
        tally.unrealised.join("\n")
    );
    assert!(
        tally.stored_keys >= 3,
        "only {} stored key columns",
        tally.stored_keys
    );
    assert!(tally.schemas >= 100, "only {} schemas", tally.schemas);
    assert!(tally.refs >= 20, "only {} reference properties", tally.refs);
}

/// M1c: reclassifying a reference after ingest (entity vs value object)
/// keeps the reference kind inside the persisted neutral type in step.
#[tokio::test]
async fn reclassification_updates_the_persisted_reference_kind() {
    use codegraph_type_contracts::RefClassificationKind;

    let grafeo = GrafeoEngine::in_memory().unwrap();
    ingest_json(&grafeo).await;
    let props = all_properties(&grafeo).await;
    let (schema, prop) = props
        .iter()
        .flat_map(|(s, list)| list.iter().map(move |p| (s, p)))
        .find(|(_, p)| matches!(p.logical_type, Some(TypeExpr::Ref { .. })))
        .expect("the JSON fixture corpus has a reference property");
    // Flip to whichever reference kind the property does not have now, so
    // the assertion below cannot pass by accident.
    let (tag, expected) = match &prop.logical_type {
        Some(TypeExpr::Ref {
            kind: Some(RefClassificationKind::EntityReference),
            ..
        }) => ("value_object", RefClassificationKind::ValueObject),
        _ => ("entity_reference", RefClassificationKind::EntityReference),
    };
    grafeo
        .update_property_classification(schema, &prop.name, tag)
        .await
        .unwrap();
    let reread = all_properties(&grafeo).await;
    let updated = reread[schema].iter().find(|p| p.name == prop.name).unwrap();
    match &updated.logical_type {
        Some(TypeExpr::Ref { kind, .. }) => {
            assert_eq!(kind, &Some(expected));
        }
        other => panic!("expected a reference, got {other:?}"),
    }
}
