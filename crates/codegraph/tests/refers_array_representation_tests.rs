//! Issue #1046: a many-valued `refers X[]` has exactly one representation.
//!
//! `contains` and `refers` arrays share the graph's `ItemsOf` edge, so the
//! parent-candidate scan used to read both as ownership: a bare
//! `refers Holding[] holdings` emitted the junction table AND a synthetic
//! `firm_id … ON DELETE CASCADE` column on `holding`, and deleting a firm
//! deleted the holdings it only referred to. The junction is now the only
//! representation; the injected column belongs to `contains`.

use std::fs;
use std::path::{Path, PathBuf};

const REFERS: &str = r#"
package structure

class Firm {
    String name
    refers Holding[] holdings
}

class Holding {
    String note
}
"#;

/// `Holding` stays an entity ("refers wins") because `Auditor` refers to it.
const CONTAINS: &str = r#"
package structure

class Firm {
    String name
    contains Holding[] holdings
}

class Holding {
    String note
}

class Auditor {
    String name
    refers Holding[1] sample
}
"#;

/// The target declares the back-reference column itself, as a plain key.
const DECLARED_KEY: &str = r#"
package structure

type FirmKey wraps String {
    format "uuid"
}

class Firm {
    String name
    refers Holding[] holdings
}

class Holding {
    FirmKey[0..1] firmId
    String note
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
parent = "Firm"
parent_ref = "firm_id"
"#;

const INCLUDE_CONFIG: &str = r#"
[domains.structure.entity_config.Firm]
allow_include = ["holding"]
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

fn all_ddl(output: &Path) -> String {
    let mut files: Vec<PathBuf> = fs::read_dir(output.join("migrations"))
        .expect("migrations dir")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "sql"))
        .collect();
    files.sort();
    files
        .iter()
        .map(|p| fs::read_to_string(p).unwrap())
        .collect()
}

/// The `CREATE TABLE` body of `structure.{table}`.
fn table_body<'a>(ddl: &'a str, table: &str) -> &'a str {
    let head = format!("structure.{table} (");
    let start = ddl
        .find(&head)
        .unwrap_or_else(|| panic!("no table {table}"));
    let body = &ddl[start..];
    &body[..body.find("\n);").expect("table end")]
}

/// The FK statements `structure.{table}` carries on `column`.
fn fks<'a>(ddl: &'a str, table: &str, column: &str) -> Vec<&'a str> {
    let head = format!("ALTER TABLE structure.{table} ");
    let on = format!("FOREIGN KEY ({column})");
    ddl.lines()
        .filter(|l| l.contains(&head) && l.contains(&on))
        .collect()
}

#[tokio::test]
async fn a_refers_array_is_a_junction_table_only() {
    let (_root, output) = generate(REFERS, DOMAINS_TOML).await;
    let ddl = all_ddl(&output);

    let junction = table_body(&ddl, "firm_holdings");
    assert!(junction.contains("firm_id"), "{junction}");
    assert!(junction.contains("holding_id"), "{junction}");

    let holding = table_body(&ddl, "holding");
    assert!(!holding.contains("firm_id"), "{holding}");
    assert!(fks(&ddl, "holding", "firm_id").is_empty());

    // The entity model moves in step with the table.
    let entity = fs::read_to_string(output.join("src/entity/structure_holding.rs")).unwrap();
    assert!(!entity.contains("firm_id"), "{entity}");
}

#[tokio::test]
async fn a_contained_entity_keeps_its_owning_column() {
    let (_root, output) = generate(CONTAINS, DOMAINS_TOML).await;
    let ddl = all_ddl(&output);
    assert!(!ddl.contains("structure.firm_holdings"), "no junction");
    assert!(table_body(&ddl, "holding").contains("firm_id"));
    let fks = fks(&ddl, "holding", "firm_id");
    assert_eq!(fks.len(), 1, "{fks:#?}");
    assert!(fks[0].contains("ON DELETE CASCADE"), "{fks:#?}");

    let entity = fs::read_to_string(output.join("src/entity/structure_holding.rs")).unwrap();
    assert!(entity.contains("pub firm_id: Option<Uuid>"), "{entity}");
}

/// With a declared back-reference column there is no junction: the column is
/// the one representation, and it stays a reference.
#[tokio::test]
async fn a_declared_back_reference_column_is_a_reference_not_ownership() {
    let (_root, output) = generate(DECLARED_KEY, DOMAINS_TOML).await;
    let ddl = all_ddl(&output);
    assert!(!ddl.contains("structure.firm_holdings"), "no junction");
    let fks = fks(&ddl, "holding", "firm_id");
    assert_eq!(fks.len(), 1, "{fks:#?}");
    assert!(fks[0].contains("ON DELETE SET NULL"), "{fks:#?}");
}

#[tokio::test]
async fn a_configured_child_keeps_its_owning_column() {
    let domains = format!("{DOMAINS_TOML}{CHILD_CONFIG}");
    let (_root, output) = generate(REFERS, &domains).await;
    let ddl = all_ddl(&output);
    let fks = fks(&ddl, "holding", "firm_id");
    assert_eq!(fks.len(), 1, "{fks:#?}");
    assert!(fks[0].contains("ON DELETE CASCADE"), "{fks:#?}");
}

/// An `allow_include` naming the junction's target is skipped, not an error.
#[tokio::test]
async fn an_include_over_the_junction_is_skipped() {
    let domains = format!("{DOMAINS_TOML}{INCLUDE_CONFIG}");
    generate(REFERS, &domains).await;
}
