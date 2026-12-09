//! The one reader of the stored IFML manifest (epic #578).
//!
//! The driver folds every `.ifml` file's `phero_ir::ifml_manifest::IfmlManifest`
//! and stores it whole as an `IfmlManifestNode` (`model_json`). Every
//! consumer (the IFML action e2e plane, and the CLI command plane of #578)
//! reads it back here, so they agree on what a stored manifest means.
//!
//! - **Versions 2 and 3 are accepted.** Version 3 (pherolang#514) adds the
//!   optional `ManifestCommand.output`, so a version-2 blob deserializes with
//!   every command's `output = None`. Upstream's `IfmlManifest::from_json`
//!   accepts only the current version; plain serde plus this explicit gate
//!   keeps v2 readable.
//! - **Anything else is a named error**, never "no manifest": a blob that
//!   does not parse, or carries another `formatVersion`, would otherwise
//!   silently drop every modeled action and command.

use codegraph_core::types::IfmlManifestNode;
use phero_ir::ifml_manifest::IfmlManifest;

use crate::error::{Error, Result};

/// The manifest `formatVersion`s this reader accepts, oldest first.
pub const SUPPORTED_MANIFEST_VERSIONS: &[u32] = &[2, 3];

/// Parses a stored manifest node, accepting format versions 2 and 3.
pub fn read_manifest(node: &IfmlManifestNode) -> Result<IfmlManifest> {
    parse_manifest_json(&node.model_json).map_err(|reason| {
        Error::Config(format!(
            "the stored IFML manifest (from {}) cannot be read: {reason}",
            if node.source_paths.is_empty() {
                "no recorded source".to_string()
            } else {
                node.source_paths.join(", ")
            }
        ))
    })
}

/// Parses a manifest JSON document, accepting format versions 2 and 3.
pub fn parse_manifest_json(json: &str) -> std::result::Result<IfmlManifest, String> {
    let manifest: IfmlManifest =
        serde_json::from_str(json).map_err(|e| format!("invalid manifest JSON: {e}"))?;
    if !SUPPORTED_MANIFEST_VERSIONS.contains(&manifest.format_version) {
        return Err(format!(
            "manifest formatVersion {} is not supported (supported: {:?})",
            manifest.format_version, SUPPORTED_MANIFEST_VERSIONS
        ));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use phero_ir::ifml::CommandOutput;
    use phero_ir::ifml_manifest::IFML_MANIFEST_FORMAT_VERSION;

    use super::*;

    const V2: &str =
        r#"{"formatVersion":2,"commands":[{"path":["tickets"],"description":"Work the queue"}]}"#;
    const V3: &str = r#"{"formatVersion":3,"commands":[{"path":["tickets","show"],"output":{"type":"details"}}]}"#;

    #[test]
    fn the_pinned_manifest_version_is_supported() {
        assert!(SUPPORTED_MANIFEST_VERSIONS.contains(&IFML_MANIFEST_FORMAT_VERSION));
    }

    #[test]
    fn a_version_two_manifest_reads_with_no_output() {
        let manifest = parse_manifest_json(V2).expect("v2 parses");
        assert_eq!(manifest.format_version, 2);
        assert_eq!(manifest.commands[0].path, vec!["tickets".to_string()]);
        assert_eq!(manifest.commands[0].output, None);
    }

    #[test]
    fn a_version_three_manifest_carries_the_output_kind() {
        let manifest = parse_manifest_json(V3).expect("v3 parses");
        assert_eq!(manifest.commands[0].output, Some(CommandOutput::Details));
    }

    #[test]
    fn a_v3_manifest_round_trips_through_the_stored_node() {
        let manifest = parse_manifest_json(V3).expect("v3 parses");
        let node = IfmlManifestNode {
            source_paths: vec!["cli.ifml".to_string()],
            model_json: serde_json::to_string(&manifest).expect("serializes"),
        };
        assert_eq!(read_manifest(&node).expect("reads back"), manifest);
    }

    #[test]
    fn an_unsupported_version_is_a_named_error() {
        let node = IfmlManifestNode {
            source_paths: vec!["cli.ifml".to_string()],
            model_json: r#"{"formatVersion":9}"#.to_string(),
        };
        let error = read_manifest(&node).expect_err("v9 is refused").to_string();
        assert!(error.contains("cli.ifml"), "{error}");
        assert!(
            error.contains("formatVersion 9 is not supported"),
            "{error}"
        );
    }

    #[test]
    fn an_unparsable_blob_is_a_named_error() {
        let node = IfmlManifestNode {
            source_paths: Vec::new(),
            model_json: "{not json".to_string(),
        };
        let error = read_manifest(&node)
            .expect_err("garbage is refused")
            .to_string();
        assert!(error.contains("invalid manifest JSON"), "{error}");
    }
}
