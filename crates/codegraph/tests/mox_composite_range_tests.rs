//! `classifier.toml` `[[composite_ranges]]` apply to `.mox` classes.
//!
//! The range pass (a `CompositeRange` node + `CollapsesTo` / `ConsumesField`
//! edges) used to run only inside the JSON Schema passes, so a mox-only run
//! never collapsed `start`/`end` features into one Postgres range column:
//! they stayed two plain `DATE` columns. The driver now runs the pass once
//! per run whatever the model source.
//!
//! The collapse is storage only (issues #1051–#1053): the API keeps the two
//! modeled fields and the repository converts them to and from the range
//! column through the generated `pg_range` codec.

use std::fs;
use std::path::{Path, PathBuf};

const MODEL_MOX: &str = r#"
package common

class EmploymentType {
    String title
    date validFrom
    date[0..1] validTo
}

class WorkerType {
    String name
    refers EmploymentType employment
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
"#;

const CLASSIFIER_TOML: &str = r#"
[[composite_ranges]]
schema = "EmploymentType"
start = "validFrom"
end = "validTo"
column = "effective_period"
postgres = "DATERANGE"
rust = "DateRange"
"#;

struct Fixture {
    root: tempfile::TempDir,
    config: PathBuf,
    classifier: PathBuf,
    mox: Vec<PathBuf>,
}

fn write_fixture(classifier_toml: &str) -> Fixture {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(root.path().join("classifier.toml"), classifier_toml).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    fs::write(root.path().join("model/common.mox"), MODEL_MOX).unwrap();
    Fixture {
        config: root.path().join("domains.toml"),
        classifier: root.path().join("classifier.toml"),
        mox: vec![root.path().join("model/common.mox")],
        root,
    }
}

async fn generate(fixture: &Fixture, with_classifier: bool) -> PathBuf {
    let output = fixture.root.path().join("generated");
    let args = codegraph::driver::RunArgs {
        config_path: &fixture.config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &fixture.mox,
            classifier: with_classifier.then_some(fixture.classifier.as_path()),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // Nonexistent path → the no-plan (all generators) path runs.
            profiles_config_path: Some(fixture.root.path().join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    };
    codegraph::driver::run(args)
        .await
        .expect("generation failed");
    output
}

/// The migration that creates `common.employment`.
fn employment_ddl(output: &Path) -> String {
    let dir = output.join("migrations");
    for entry in fs::read_dir(&dir).expect("migrations dir").flatten() {
        let text = fs::read_to_string(entry.path()).unwrap_or_default();
        if text.contains("CREATE TABLE IF NOT EXISTS common.employment ") {
            return text;
        }
    }
    panic!("no migration creates common.employment");
}

fn table_body(ddl: &str) -> &str {
    let start = ddl
        .find("CREATE TABLE IF NOT EXISTS common.employment ")
        .unwrap();
    let end = ddl[start..].find(");").unwrap();
    &ddl[start..start + end]
}

#[tokio::test(flavor = "multi_thread")]
async fn composite_range_collapses_mox_start_and_end_into_one_column() {
    let fixture = write_fixture(CLASSIFIER_TOML);
    let output = generate(&fixture, true).await;
    let ddl = employment_ddl(&output);
    let body = table_body(&ddl);

    assert!(
        body.contains("effective_period DATERANGE"),
        "the range column is missing:\n{body}"
    );
    assert!(
        !body.contains("valid_from") && !body.contains("valid_to"),
        "the consumed start/end fields must not keep their own columns:\n{body}"
    );
    // The title column is untouched.
    assert!(body.contains("title TEXT"), "{body}");
}

#[tokio::test(flavor = "multi_thread")]
async fn mox_run_without_a_composite_range_keeps_plain_date_columns() {
    let fixture = write_fixture("");
    let output = generate(&fixture, false).await;
    let ddl = employment_ddl(&output);
    let body = table_body(&ddl);

    assert!(body.contains("valid_from DATE"), "{body}");
    assert!(body.contains("valid_to DATE"), "{body}");
    assert!(!body.contains("DATERANGE"), "{body}");
}

/// Issue #1053: the request and response DTOs keep the modeled bounds, the
/// repository writes and reads the range through the codec, and the hurl
/// contract (which always sent the modeled fields) now matches the DTO.
#[tokio::test(flavor = "multi_thread")]
async fn composite_range_keeps_the_modeled_fields_on_the_api() {
    let fixture = write_fixture(CLASSIFIER_TOML);
    let output = generate(&fixture, true).await;
    let dto_dir = output.join("crates/domain-types/src/common/employment");
    let create = fs::read_to_string(dto_dir.join("dto_create.rs")).unwrap();
    assert!(
        create.contains("pub valid_from: chrono::NaiveDate,"),
        "{create}"
    );
    assert!(
        create.contains("pub valid_to: Option<chrono::NaiveDate>,"),
        "{create}"
    );
    let update = fs::read_to_string(dto_dir.join("dto_update.rs")).unwrap();
    assert!(
        update.contains("pub valid_from: Option<chrono::NaiveDate>,"),
        "{update}"
    );
    let response = fs::read_to_string(dto_dir.join("dto_response.rs")).unwrap();
    assert!(response.contains("valid_from"), "{response}");
    assert!(!response.contains("effective_period"), "{response}");

    let repo =
        fs::read_to_string(output.join("src/domain/common/employment/repository_impl.rs")).unwrap();
    assert!(
        repo.contains("pg_range::write::<chrono::NaiveDate>(Some(cmd.valid_from), cmd.valid_to)?"),
        "{repo}"
    );
    assert!(
        repo.contains(
            "valid_to: pg_range::end::<chrono::NaiveDate>(row.effective_period.as_deref())?,"
        ),
        "{repo}"
    );
    let hurl = fs::read_to_string(output.join("hurl/20_common_employment.hurl")).unwrap();
    assert!(hurl.contains("\"valid_from\": \"2026-01-01\""), "{hurl}");
}
