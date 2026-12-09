//! Epic #578 / issue #991: the IFML manifest v3 command surface reaches the
//! graph intact.
//!
//! The fixture is pherolang's `examples/support/cli.ifml` + `support.mox`,
//! verbatim at the pinned rev. It goes through the production front door
//! (`compile_and_check_ifml`), the manifest ingest, and back out through
//! `GraphQuerier::get_ifml_manifest` + the shared reader, on both the mock
//! and the Grafeo engines. Each command's typed `output:` kind
//! (pherolang#514) must survive the trip.

use std::path::Path;

use codegraph::ifml_compile::compile_and_check_ifml;
use codegraph::ingest::ifml_ingest::ingest_ifml_manifest;
use codegraph_core::mock::MockEngine;
use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use codegraph_generate::ifml::manifest::read_manifest;
use codegraph_grafeo::GrafeoEngine;
use phero_ir::ifml::CommandOutput;
use phero_ir::ifml_manifest::{IFML_MANIFEST_FORMAT_VERSION, IfmlManifest};

fn fixture() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ifml_commands/cli.ifml")
}

/// `(joined path, output)` for every command, in manifest order.
fn outputs(manifest: &IfmlManifest) -> Vec<(String, Option<CommandOutput>)> {
    manifest
        .commands
        .iter()
        .map(|command| (command.path.join(" "), command.output.clone()))
        .collect()
}

fn expected() -> Vec<(String, Option<CommandOutput>)> {
    vec![
        ("tickets".to_string(), Some(CommandOutput::Table)),
        ("tickets show".to_string(), Some(CommandOutput::Details)),
        ("tickets claim".to_string(), None),
        ("tickets refund".to_string(), None),
    ]
}

async fn round_trip<E: GraphIngestor + GraphQuerier>(engine: &E) -> IfmlManifest {
    let path = fixture();
    let compiled = compile_and_check_ifml(&path).expect("the upstream CLI example compiles");
    assert_eq!(
        compiled.manifest.format_version,
        IFML_MANIFEST_FORMAT_VERSION
    );
    assert_eq!(outputs(&compiled.manifest), expected());
    ingest_ifml_manifest(engine, &compiled.manifest, &[path.display().to_string()])
        .await
        .expect("manifest ingests");
    let node = engine
        .get_ifml_manifest()
        .await
        .expect("manifest query")
        .expect("manifest stored");
    read_manifest(&node).expect("stored manifest reads back")
}

#[tokio::test]
async fn command_output_kinds_survive_the_mock_graph() {
    let manifest = round_trip(&MockEngine::new()).await;
    assert_eq!(manifest.format_version, 3);
    assert_eq!(outputs(&manifest), expected());
}

#[tokio::test]
async fn command_output_kinds_survive_the_grafeo_graph() {
    let engine = GrafeoEngine::in_memory().expect("grafeo engine");
    let manifest = round_trip(&engine).await;
    assert_eq!(outputs(&manifest), expected());
}
