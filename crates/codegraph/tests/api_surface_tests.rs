//! What the generated API offers for a model (issue #1138), on both topologies:
//! an enum without fields gets no routes and nothing that calls one, and a path
//! parameter is never named after another field of the record.
//!
//! ```text
//! cargo test -p codegraph --test api_surface_tests
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use codegraph::driver::{ExecutionArgs, GenerationArgs, RunArgs, SourceArgs, run};

/// `Gender` is an enum of an ordinary domain. `PayRun` has its own `payRunId`.
const PEOPLE_MOX: &str = r#"
package people

/// Gender
enum Gender {
    Female = 0
    Male = 1
}

class PersonType {
    String name
    Gender gender
    Gender[0..1] otherGender
}

class PayRunType {
    String title
    String payRunId
}

class PayRunLineType {
    String note
    String payRunId
    String lineId
}
"#;

/// The `common` domain's table for an enum is the seeded one, with `code` and
/// `display_name`: a codelist with stored values.
const COMMON_MOX: &str = r#"
package common

enum Colour {
    Red = 0
    Blue = 1
}

class ThingType {
    String name
    Colour colour
}
"#;

const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"

[domains.people]
label = "People"
schema_dir = "people"
postgres_schema = "people"
depends_on = ["common"]

[domains.people.entity_config.PayRunLineType]
role = "child"
parent = "PayRunType"
parent_ref = "run_id"
"#;

const MONOLITH: &str = "default";
const WORKERS: &str = "workers-cornucopia";

/// Generates with the workspace's own profile, the widest there is.
async fn generate(root: &Path, profile: &str, output: &Path) {
    let write = |name: &str, content: &str| -> PathBuf {
        let path = root.join(name);
        fs::write(&path, content).unwrap();
        path
    };
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let config = write("domains.toml", DOMAINS);
    let mox = [
        write("common.mox", COMMON_MOX),
        write("people.mox", PEOPLE_MOX),
    ];
    run(RunArgs {
        config_path: &config,
        output,
        sources: SourceArgs {
            mox_files: &mox,
            ..Default::default()
        },
        generation: GenerationArgs::default(),
        execution: ExecutionArgs {
            profile_name: profile,
            profiles_config_path: Some(workspace.join("profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("the fixture generates");
}

/// Every generated text file, by its path below `dir`.
fn files(dir: &Path) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Ok(text) = fs::read_to_string(&path) {
                let name = path.strip_prefix(dir).unwrap().display().to_string();
                out.push((name, text));
            }
        }
    }
    out.sort();
    out
}

fn text<'a>(files: &'a [(String, String)], end: &str) -> &'a str {
    files
        .iter()
        .find(|(name, _)| name.ends_with(end))
        .map(|(_, text)| text.as_str())
        .unwrap_or_else(|| panic!("no `{end}`: {:#?}", names(files)))
}

fn names(files: &[(String, String)]) -> Vec<&str> {
    files.iter().map(|(name, _)| name.as_str()).collect()
}

/// The enum's own artifacts stay: the Rust enum, the tables and the domain
/// modules over them. Nothing else may mention it as a resource.
fn assert_no_enum_api(files: &[(String, String)]) {
    let kept = |name: &str| {
        name.contains("migrations/")
            || name.contains("/codelist/")
            || name.contains("domain/people/")
            // The crate of shared types: the default profile writes it here.
            || name.contains("domain-types/")
            || name.starts_with("src/people/")
            || name.starts_with("queries/")
            || name.contains("entity/")
            || name.ends_with("app_state.rs")
            || name.ends_with("server.rs")
            || name.ends_with(".codegraph-manifest.json")
    };
    let left: Vec<&str> = files
        .iter()
        .filter(|(name, text)| {
            !kept(name)
                && (name.to_lowercase().contains("gender")
                    || [
                        "/gender",
                        "people:gender",
                        "people.gender",
                        "gender_handler",
                        "people_gender_",
                        "GenderBody",
                        "GenderResponse",
                        "GenderRequest",
                        "GenderService",
                        "GenderRepository",
                    ]
                    .iter()
                    .any(|resource| text.contains(resource)))
        })
        .map(|(name, _)| name.as_str())
        .collect();
    assert!(left.is_empty(), "these still offer or call it: {left:#?}");
}

#[tokio::test]
async fn an_enum_without_fields_gets_no_api() {
    for profile in [MONOLITH, WORKERS] {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("generated");
        generate(dir.path(), profile, &output).await;
        let files = files(&output);
        assert_no_enum_api(&files);

        // Its table and the values are as before.
        let table = text(&files, "_people_gender.sql");
        assert!(table.contains("CREATE TABLE IF NOT EXISTS people.gender"));
        assert!(table.contains("updated_at"), "the table keeps its columns");
        assert!(text(&files, "_common_gender_codelist.sql").contains("'Female'"));
        assert!(text(&files, "_people_person.sql").contains("REFERENCES common.gender(code)"));

        // A codelist with stored values keeps its routes.
        let router = text(&files, "api/common/router.rs");
        for route in ["get(colour_handler::list)", "post(colour_handler::create)"] {
            assert!(router.contains(route), "{router}");
        }
    }
}

/// Nothing loses the values: the form offers them and the document lists them.
#[tokio::test]
async fn a_form_still_offers_the_enums_values() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), MONOLITH, &output).await;
    let files = files(&output);
    let form = text(&files, "forms/PersonForm.svelte");
    assert!(
        form.contains(r#"gender: z.enum(["Female", "Male"])"#),
        "{form}"
    );
    for value in ["Female", "Male"] {
        assert!(
            form.split("name=\"gender\"")
                .nth(1)
                .unwrap()
                .contains(value),
            "the select offers {value}: {form}"
        );
    }
    let person = text(&files, "src/people/person/dto_response.rs");
    assert!(person.contains("pub gender: Gender"), "{person}");
}

/// Files an older revision left are removed where they would call or serve a
/// route that is gone.
#[tokio::test]
async fn a_regeneration_removes_the_enums_old_handler_pages_and_command() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), MONOLITH, &output).await;
    let stale = [
        "src/api/people/gender_handler.rs",
        "cli/src/commands/people/gender.rs",
        "tests/people/gender_test.rs",
        "ui/src/routes/(app)/people/gender/+page.svelte",
        "ui/tests/generated/people/gender.api.crud.test.ts",
    ];
    for file in stale {
        let path = output.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "stale").unwrap();
    }
    generate(dir.path(), MONOLITH, &output).await;
    for file in stale {
        assert!(!output.join(file).exists(), "{file} is left");
    }
    assert!(output.join("src/domain/people/gender/query.rs").exists());
}

#[tokio::test]
async fn a_path_parameter_is_not_named_after_another_field() {
    for profile in [MONOLITH, WORKERS] {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("generated");
        generate(dir.path(), profile, &output).await;
        let files = files(&output);

        let run = text(&files, "api/people/pay_run_handler.rs");
        assert!(
            run.contains("path = \"/api/v1/people/pay-run/{id}\""),
            "{run}"
        );
        assert!(!run.contains("{pay_run_id}"), "{run}");
        assert!(
            run.contains("PayRun ID: the record's `id`, not its `pay_run_id` field"),
            "{run}"
        );

        // The parent's parameter keeps its name under the child, which has an
        // `id` too, and says which value it takes.
        let line = text(&files, "api/people/pay_run_line_handler.rs");
        let path = "/api/v1/people/pay-run/{pay_run_id}/pay-run-line/{pay_run_line_id}";
        assert!(line.contains(&format!("path = \"{path}\"")), "{line}");
        assert!(
            line.contains("PayRun ID: the parent's `id`, not this record's `pay_run_id` field"),
            "{line}"
        );

        let person = text(&files, "api/people/person_handler.rs");
        assert!(person.contains("/people/person/{person_id}\""), "{person}");

        // The router mounts what the handlers document.
        let router = text(&files, "api/people/router.rs");
        let routes = router.split("fn pay_run_routes()").nth(1).unwrap();
        let routes = routes.split("\n}").next().unwrap();
        assert!(routes.contains("\"/{id}\"") && !routes.contains("\"/{pay_run_id}\""));
        assert!(
            routes.contains(".nest(\"/{pay_run_id}/pay-run-line\""),
            "{routes}"
        );
    }
}
