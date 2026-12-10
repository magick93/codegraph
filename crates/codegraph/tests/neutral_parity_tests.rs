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
//! Parity rules:
//! - scalar, range and codelist properties: exact string parity for the
//!   Postgres column type, the Rust field type and the SeaORM type;
//! - references (`Ref`): structural parity — the classification kind and
//!   the reference target agree, because the legacy strings of a reference
//!   depend on the reference kind and the stored-key convention, which the
//!   realisation layer (M2) owns;
//! - every property carries a `logical_type`.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

use codegraph_core::mock::MockEngine;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::PropertyNode;
use codegraph_type_contracts::{RustType, TypeExpr};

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

async fn all_properties(engine: &MockEngine) -> BTreeMap<String, Vec<PropertyNode>> {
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

/// The legacy (pg, rust, sea) strings a scalar/range/codelist property must
/// carry, computed from the neutral type alone.
fn expected_strings(logical: &TypeExpr, source: Source) -> Option<(String, String, String)> {
    let (elem, list) = element(logical);
    let (pg, rust, sea) = match elem {
        TypeExpr::Codelist { .. } => ("TEXT".to_owned(), "String".to_owned(), "Text".to_owned()),
        TypeExpr::Scalar(_) | TypeExpr::Range(_) => {
            let pg = elem.lower_pg().ok()?;
            let rust = match elem {
                // Frozen quirk: ranges surface as `String` in Rust today.
                TypeExpr::Range(_) => RustType::String.as_rust_str(),
                _ => elem.lower_rust().ok()?.as_rust_str(),
            };
            (pg.pg_ddl(), rust, pg.sea_orm_type().to_owned())
        }
        _ => return None,
    };
    if !list {
        return Some((pg, rust, sea));
    }
    if matches!(elem, TypeExpr::Codelist { .. }) {
        // Frozen convention: a codelist collection lives in a junction
        // table, so the owning column keeps the element's scalar spelling.
        return Some((pg, rust, sea));
    }
    // Scalar arrays: Postgres comes from the array lowering. The SeaORM
    // spelling diverges by ingest path today (JSON Schema spells the array
    // column type, mox and rosetta keep the element type); the realisation
    // layer (M2) must reproduce both until that divergence is resolved.
    let array = logical.lower_pg().ok()?;
    let sea = match source {
        Source::JsonSchema => array.sea_orm_type().to_owned(),
        Source::Model => sea,
    };
    Some((array.pg_ddl(), format!("Vec<{rust}>"), sea))
}

/// Which ingest path produced a property.
#[derive(Clone, Copy)]
enum Source {
    JsonSchema,
    Model,
}

#[derive(Default)]
struct Tally {
    checked: usize,
    exact: usize,
    refs: usize,
    mismatches: Vec<String>,
}

impl Tally {
    fn check(&mut self, source: Source, corpus: &str, schema: &str, prop: &PropertyNode) {
        self.checked += 1;
        let at = format!("{corpus}:{schema}.{}", prop.name);
        let Some(logical) = prop.logical_type.as_ref() else {
            self.mismatches.push(format!("{at}: no logical_type"));
            return;
        };
        let (elem, _) = element(logical);
        if let TypeExpr::Ref { target, .. } = elem {
            self.refs += 1;
            let target_ok = prop
                .ref_target
                .as_deref()
                .is_some_and(|r| r.contains(target.as_str()))
                || prop.rust_field_type.contains(target.as_str());
            if !target_ok {
                self.mismatches.push(format!(
                    "{at}: Ref target {target} not in ref_target {:?} / rust {}",
                    prop.ref_target, prop.rust_field_type
                ));
            }
            return;
        }
        let Some((pg, rust, sea)) = expected_strings(logical, source) else {
            self.mismatches
                .push(format!("{at}: cannot lower {logical:?}"));
            return;
        };
        let got = (
            prop.pg_column_type.clone(),
            prop.rust_field_type.clone(),
            prop.sea_orm_type.clone(),
        );
        if got == (pg.clone(), rust.clone(), sea.clone()) {
            self.exact += 1;
        } else {
            self.mismatches.push(format!(
                "{at}: {logical:?} lowers to ({pg}, {rust}, {sea}) but stored {got:?}"
            ));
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

async fn json_corpus(tally: &mut Tally) {
    let engine = MockEngine::new();
    let config = domain_config(Path::new(FIXTURES));
    let classifier =
        codegraph_classifier::config::parse_classifier_config(&fixture("classifier.toml")).unwrap();
    let entity_names: HashSet<String> = config
        .domains
        .values()
        .flat_map(|d| d.entities.iter().cloned())
        .collect();
    codegraph::ingest::async_ingest::ingest_schemas(
        &engine,
        &fixture("schemas"),
        &classifier,
        &entity_names,
        &codegraph_config::UiOverrideConfig::default(),
        &config.defaults.type_suffix,
    )
    .await
    .unwrap();
    tally.check_all(
        Source::JsonSchema,
        "schemas",
        &all_properties(&engine).await,
    );
}

#[tokio::test]
async fn neutral_logical_types_lower_to_the_stored_legacy_strings() {
    let mut tally = Tally::default();
    json_corpus(&mut tally).await;

    let mut ingested = 0usize;
    for (corpora, ext) in [(MOX_CORPORA, "mox"), (ROSETTA_CORPORA, "rosetta")] {
        for corpus in corpora {
            let dir = fixture(corpus);
            let config = domain_config(&dir);
            for paths in batches(&dir, ext) {
                let engine = MockEngine::new();
                let result = if ext == "mox" {
                    codegraph::ingest::mox_ingest::ingest_mox_files(
                        &engine,
                        &engine,
                        &paths,
                        &config,
                        &config.defaults.type_suffix,
                    )
                    .await
                    .map(|_| ())
                } else {
                    codegraph::ingest::rosetta_ingest::ingest_rosetta_files(
                        &engine,
                        &engine,
                        &paths,
                        &config,
                        &config.defaults.type_suffix,
                    )
                    .await
                    .map(|_| ())
                };
                if let Err(err) = result {
                    eprintln!("skip {paths:?}: {err}");
                    continue;
                }
                ingested += 1;
                tally.check_all(Source::Model, corpus, &all_properties(&engine).await);
            }
        }
    }

    eprintln!(
        "checked {} properties: {} exact, {} references, {} mismatches, {} model batches",
        tally.checked,
        tally.exact,
        tally.refs,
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
        tally.exact >= 300,
        "only {} exact-parity properties",
        tally.exact
    );
    assert!(tally.refs >= 20, "only {} reference properties", tally.refs);
}
