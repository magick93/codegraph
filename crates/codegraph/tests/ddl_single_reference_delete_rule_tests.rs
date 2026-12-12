//! Issue #1042: a single entity reference keeps the delete rule its
//! multiplicity implies, even when the parent-candidate scan sees it.
//!
//! Every single `refers` to an entity is a `ScalarRef` parent candidate.
//! The DDL used to treat the first one (sorted by field) as the entity's
//! parent and stamp its FK `ON DELETE CASCADE`, although the entity
//! classified as a root: deleting an `Owner` deleted its `Holding`s, and two
//! references to the same class got different rules. The rule is now
//! `RESTRICT` for a required reference and `SET NULL` for an optional one
//! (issue #57), and `CASCADE` stays for a configured child.

use std::fs;
use std::path::{Path, PathBuf};

const MOX_REQUIRED: &str = r#"
package structure

class Owner {
    String name
}

class Holding {
    refers Owner[1] owner
    String note
}

class LegalEntity {
    String name
}

class Ownership {
    refers LegalEntity[1] parent
    refers LegalEntity[1] subsidiary
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.structure]
label = "Structure"
schema_dir = "structure"
postgres_schema = "structure"
"#;

const CHILD_CONFIG: &str = r#"
[domains.structure.entity_config.Holding]
role = "child"
parent = "Owner"
parent_ref = "owner_id"
"#;

async fn generate(mox: &str, domains: &str) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("domains.toml");
    fs::write(&config, domains).unwrap();
    let model = root.path().join("structure.mox");
    fs::write(&model, mox).unwrap();
    let output = root.path().join("generated");
    let mox_files = vec![model];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // Nonexistent path → the no-plan (all generators) path runs.
            profiles_config_path: Some(root.path().join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation succeeds");
    (root, output)
}

fn table_ddl(output: &Path, table: &str) -> String {
    let suffix = format!("_structure_{table}.sql");
    let entry = fs::read_dir(output.join("migrations"))
        .expect("migrations dir")
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(&suffix))
        .unwrap_or_else(|| panic!("no migration ending in {suffix}"));
    fs::read_to_string(entry.path()).unwrap()
}

/// The `ON DELETE` rule of the FK on `column`, asserting there is exactly one.
fn on_delete(ddl: &str, column: &str) -> String {
    let needle = format!("FOREIGN KEY ({column})");
    let lines: Vec<&str> = ddl.lines().filter(|l| l.contains(&needle)).collect();
    assert_eq!(lines.len(), 1, "one FK on {column}, got {lines:#?}");
    lines[0]
        .split("ON DELETE ")
        .nth(1)
        .expect("an ON DELETE clause")
        .trim_end_matches(';')
        .to_string()
}

#[tokio::test]
async fn required_single_references_restrict_and_never_cascade() {
    let (_root, output) = generate(MOX_REQUIRED, DOMAINS_TOML).await;
    let holding = table_ddl(&output, "holding");
    assert!(holding.contains("owner_id UUID NOT NULL"), "{holding}");
    assert_eq!(on_delete(&holding, "owner_id"), "RESTRICT");

    let ownership = table_ddl(&output, "ownership");
    assert_eq!(on_delete(&ownership, "parent_id"), "RESTRICT");
    assert_eq!(on_delete(&ownership, "subsidiary_id"), "RESTRICT");
    assert!(!ownership.contains("CASCADE"), "{ownership}");
}

#[tokio::test]
async fn optional_single_references_set_null_alike() {
    let optional = MOX_REQUIRED.replace("[1]", "[0..1]");
    let (_root, output) = generate(&optional, DOMAINS_TOML).await;
    let ownership = table_ddl(&output, "ownership");
    assert_eq!(on_delete(&ownership, "parent_id"), "SET NULL");
    assert_eq!(on_delete(&ownership, "subsidiary_id"), "SET NULL");
    assert_eq!(
        on_delete(&table_ddl(&output, "holding"), "owner_id"),
        "SET NULL"
    );
}

#[tokio::test]
async fn a_configured_child_keeps_cascade() {
    let domains = format!("{DOMAINS_TOML}{CHILD_CONFIG}");
    let (_root, output) = generate(MOX_REQUIRED, &domains).await;
    assert_eq!(
        on_delete(&table_ddl(&output, "holding"), "owner_id"),
        "CASCADE"
    );
    // The unconfigured entity is unaffected.
    assert_eq!(
        on_delete(&table_ddl(&output, "ownership"), "parent_id"),
        "RESTRICT"
    );
}
