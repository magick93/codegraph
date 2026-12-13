//! `.mox` `example` values reach the OpenAPI schemas and the UI forms
//! (issue #1048).
//!
//! The hurl contract already seeds its fixtures from `PropertyNode.examples`
//! (#1043). The same known-valid values now render as:
//!
//! * the field's OpenAPI `examples` — `#[schema(examples(json!(..)))]` on the
//!   create, update and response DTO fields (merged into the merge-patch
//!   field's `value_type` attribute on update);
//! * the placeholder of the entity form's text-like inputs.
//!
//! Entity references and codelist-free unexemplified fields carry neither,
//! and a model without examples renders byte-identically (the standing
//! canaries). Node- and DB-free.

use std::fs;
use std::path::{Path, PathBuf};

const MODEL_MOX: &str = r#"
package geo

class RegionType {
    String name
}

class SiteType {
    String code { pattern "[A-Z]{2}-[A-Z]{3}" example "NZ-AUK" example "AU-NSW" }
    String[0..1] note { example "say \"hi\"" }
    int capacity { example 42 }
    String plain
    refers RegionType region
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.geo]
label = "Geo"
schema_dir = "geo"
postgres_schema = "geo"
"#;

async fn generate() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("domains.toml");
    let mox = root.path().join("model/geo.mox");
    fs::write(&config, DOMAINS_TOML).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    fs::write(&mox, MODEL_MOX).unwrap();
    let output = root.path().join("out");
    let mox_files = vec![mox];
    let missing_profiles = root.path().join("no-profiles.toml");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // A nonexistent path runs the plan-less (all generators) path.
            profiles_config_path: Some(missing_profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    (root, output)
}

fn emitted(dir: &Path, suffix: &str) -> String {
    let mut stack = vec![dir.to_path_buf()];
    let mut hits = Vec::new();
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                hits.push(path);
            }
        }
    }
    assert_eq!(hits.len(), 1, "exactly one `{suffix}`: {hits:#?}");
    fs::read_to_string(&hits[0]).unwrap()
}

/// The attribute lines directly above `pub {field}:` in a DTO struct.
fn attrs_above(dto: &str, struct_name: &str, field: &str) -> String {
    let body = &dto[dto
        .find(&format!("pub struct {struct_name} {{"))
        .unwrap_or_else(|| panic!("no `{struct_name}`:\n{dto}"))..];
    let body = &body[..body.find("\n}").unwrap()];
    let at = body
        .find(&format!("pub {field}:"))
        .unwrap_or_else(|| panic!("no `{field}` in {struct_name}:\n{body}"));
    let before = &body[..at];
    before
        .lines()
        .rev()
        .skip(1)
        .take_while(|l| l.trim_start().starts_with("#["))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
async fn examples_reach_the_dto_schemas_and_the_form_placeholders() {
    let (_root, out) = generate().await;

    let create = emitted(&out, "domain-types/src/geo/site/dto_create.rs");
    let code = attrs_above(&create, "CreateSiteRequest", "code");
    assert!(
        code.contains(r#"#[schema(examples(json!("NZ-AUK"), json!("AU-NSW")))]"#),
        "create `code` carries both examples:\n{code}"
    );
    let note = attrs_above(&create, "CreateSiteRequest", "note");
    assert!(
        note.contains(r#"#[schema(examples(json!("say \"hi\"")))]"#),
        "a quote is a Rust escape:\n{note}"
    );
    let capacity = attrs_above(&create, "CreateSiteRequest", "capacity");
    assert!(
        capacity.contains("#[schema(examples(json!(42)))]"),
        "{capacity}"
    );
    // No example, no attribute; an entity reference never carries one.
    assert!(!attrs_above(&create, "CreateSiteRequest", "plain").contains("schema("));
    assert!(!attrs_above(&create, "CreateSiteRequest", "region").contains("examples"));

    // Update: the optional `note` is a merge-patch field — ONE attribute.
    let update = emitted(&out, "domain-types/src/geo/site/dto_update.rs");
    let note = attrs_above(&update, "UpdateSiteRequest", "note");
    assert!(
        note.contains(r#"#[schema(value_type = Option<String>, examples(json!("say \"hi\"")))]"#),
        "{note}"
    );
    assert_eq!(note.matches("#[schema(").count(), 1, "{note}");
    let code = attrs_above(&update, "UpdateSiteRequest", "code");
    assert!(code.contains("examples(json!(\"NZ-AUK\")"), "{code}");

    let response = emitted(&out, "domain-types/src/geo/site/dto_response.rs");
    let code = attrs_above(&response, "SiteResponse", "code");
    assert!(code.contains("examples(json!(\"NZ-AUK\")"), "{code}");

    // The entity form: a text-like input shows the first example.
    let form = emitted(&out, "SiteForm.svelte");
    assert!(form.contains(r#"placeholder={"NZ-AUK"}"#), "{form}");
    assert!(form.contains(r#"placeholder={"42"}"#), "{form}");
    assert_eq!(form.matches("placeholder={").count(), 3, "{form}");
}
