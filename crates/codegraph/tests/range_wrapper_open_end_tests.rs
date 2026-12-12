//! `[range_wrappers.X] open_end = true` reaches the generated form (issue
//! #1055).
//!
//! The classifier computed `open_end` but ingest dropped it, and the UI read
//! it from the schema's composite range instead (always `false`), so every
//! range-wrapper form field required an end. The flag now rides
//! `PropertyNode.open_end` from ingest to the form.

use std::fs;
use std::path::{Path, PathBuf};

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["ContractType"]
"#;

const CLASSIFIER_TOML: &str = r#"
inline_enum_threshold = 20
required_extensions = []

[primitive_wrappers]

[array_wrappers]

[range_wrappers.TenurePeriodType]
postgres = "DATERANGE"
rust = "String"
open_end = true

[range_wrappers.NoticePeriodType]
postgres = "DATERANGE"
rust = "String"

[structured_wrappers]

[codelist_as_check]
schemas = []
"#;

const CONTRACT: &str = r#"{
  "$id": "ContractType.json",
  "title": "ContractType",
  "type": "object",
  "properties": {
    "name": { "type": "string" },
    "tenure": { "$ref": "TenurePeriodType.json" },
    "notice": { "$ref": "NoticePeriodType.json" }
  },
  "required": ["name"]
}"#;

const TENURE: &str = r#"{
  "$id": "TenurePeriodType.json",
  "title": "TenurePeriodType",
  "type": "string"
}"#;

const NOTICE: &str = r#"{
  "$id": "NoticePeriodType.json",
  "title": "NoticePeriodType",
  "type": "string"
}"#;

async fn generate(root: &Path) -> PathBuf {
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(root.join("classifier.toml"), CLASSIFIER_TOML).unwrap();
    let dir = root.join("schemas/core");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("ContractType.json"), CONTRACT).unwrap();
    fs::write(dir.join("TenurePeriodType.json"), TENURE).unwrap();
    fs::write(dir.join("NoticePeriodType.json"), NOTICE).unwrap();

    let config = root.join("domains.toml");
    let classifier = root.join("classifier.toml");
    let schemas = root.join("schemas");
    let output = root.join("generated");
    let args = codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            schemas: Some(schemas.as_path()),
            classifier: Some(classifier.as_path()),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // Nonexistent path → the no-plan (all generators) path runs.
            profiles_config_path: Some(root.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    };
    codegraph::driver::run(args)
        .await
        .expect("generation failed");
    output
}

/// Every generated file whose text mentions `needle`.
fn files_containing(root: &Path, needle: &str) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(text) = fs::read_to_string(&path) {
                if text.contains(needle) {
                    found.push((path, text));
                }
            }
        }
    }
    found
}

/// The `openEnd={…}` value the form passes for the field whose id ends in
/// `field`.
fn open_end_for(form: &str, field: &str) -> Option<String> {
    let anchor = form.find(&format!("\"{field}\""))?;
    let rest = &form[anchor..];
    let at = rest.find("openEnd={")?;
    let value = &rest[at + "openEnd={".len()..];
    Some(value[..value.find('}')?].to_string())
}

#[tokio::test(flavor = "multi_thread")]
async fn range_wrapper_open_end_reaches_the_form() {
    let root = tempfile::tempdir().unwrap();
    let output = generate(root.path()).await;

    let forms = files_containing(&output.join("ui"), "openEnd={");
    let (path, form) = forms
        .iter()
        .find(|(p, _)| p.to_string_lossy().contains("Contract"))
        .unwrap_or_else(|| panic!("no Contract form passes openEnd; forms: {forms:?}"));
    assert_eq!(
        open_end_for(form, "tenure").as_deref(),
        Some("true"),
        "the open_end range wrapper must render openEnd={{true}} in {path:?}:\n{form}"
    );
    assert_eq!(
        open_end_for(form, "notice").as_deref(),
        Some("false"),
        "a range wrapper without open_end must render openEnd={{false}} in {path:?}:\n{form}"
    );
}
