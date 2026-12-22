//! `ifml-generate` renders from the same `ProjectConfig` the full pipeline
//! builds (issue #780 follow-up). The IFML-only path used to copy the
//! profile's settings field by field and missed `dto_key_casing`, so its
//! fixtures posted snake_case keys at a camelCase API.

use std::fs;
use std::path::{Path, PathBuf};

const DOMAINS_TOML: &str = r#"[defaults]
api_version = "v1"

[domains.sales]
label = "Sales"
schema_dir = "sales"
postgres_schema = "sales"
entities = ["CustomerType"]
"#;

const CLASSIFIER_TOML: &str = "";

const CUSTOMER_JSON: &str = r#"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "title": "CustomerType",
  "type": "object",
  "properties": {
    "displayName": { "type": "string" }
  },
  "required": ["displayName"]
}"#;

const APP_IFML: &str = r#"
domain "sales" { schema "sales"; }

view "CustomerForm" {
    params { id: Uuid };

    component "editor" {
        type: form;
        data: Customer;

        field displayName -> input text { required: true; }

        on save -> navigate("CustomerForm");
    }
}
"#;

/// The emitted e2e specs of an IFML-only run under `dto_key_casing`.
async fn specs_with_casing(casing: &str) -> String {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    fs::create_dir_all(dir.join("schemas/sales")).unwrap();
    fs::write(dir.join("schemas/sales/CustomerType.json"), CUSTOMER_JSON).unwrap();
    fs::write(dir.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(dir.join("classifier.toml"), CLASSIFIER_TOML).unwrap();
    fs::write(dir.join("app.ifml"), APP_IFML).unwrap();
    let profiles = format!(
        "[profiles.default.meta]\nname = \"default\"\nversion = \"1.0.0\"\n\
         description = \"test\"\n\n\
         [profiles.default.features]\n\
         ifml_backend = true\ndto_key_casing = \"{casing}\"\n"
    );
    fs::write(dir.join("profiles.toml"), profiles).unwrap();

    let output = dir.join("out");
    codegraph::driver::ifml_generate(codegraph::driver::IfmlGenerateArgs {
        config_path: &dir.join("domains.toml"),
        output: &output,
        ifml_files: &[dir.join("app.ifml")],
        actor_files: &[],
        schemas: Some(&dir.join("schemas")),
        classifier: Some(&dir.join("classifier.toml")),
        frameworks: &["svelte".to_string()],
        profiles_config_path: Some(dir.join("profiles.toml")),
        template_dir: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
    })
    .await
    .unwrap();

    let mut specs = String::new();
    collect_specs(&output, &mut specs);
    assert!(!specs.is_empty(), "the run must emit Playwright specs");
    specs
}

fn collect_specs(dir: &Path, out: &mut String) {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_specs(&path, out);
        } else if path.to_string_lossy().ends_with(".spec.ts") {
            out.push_str(&fs::read_to_string(&path).unwrap());
        }
    }
}

#[tokio::test]
async fn fixtures_follow_the_profiles_dto_key_casing() {
    let snake = specs_with_casing("snake").await;
    assert!(snake.contains("display_name"), "{snake}");

    let camel = specs_with_casing("camel").await;
    assert!(camel.contains("displayName"), "{camel}");
    assert!(
        !camel.contains("display_name"),
        "a camelCase API refuses snake_case keys:\n{camel}"
    );
}
