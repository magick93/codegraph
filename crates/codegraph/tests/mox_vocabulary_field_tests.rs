//! Issue #1047: a feature typed with a `.mox` vocabulary generates like an
//! enum-typed one — a seeded `common.<table>`, a Rust enum, a foreign key to
//! that table, and a hurl contract that sends real keys.
//!
//! A vocabulary that cannot supply values is refused by name before anything
//! is written.

use std::fs;
use std::path::{Path, PathBuf};

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.trade]
label = "Trade"
schema_dir = "trade"
postgres_schema = "trade"
"#;

const COUNTRY: &str = r#"
vocabulary Country from "iso:3166" {
    version "2024-01-01"
    key code
    facet String name
}
"#;

const FIRM: &str = r#"
class Firm {
    String name
    Country country
    Country[0..1] taxCountry
    Country[] branches
}
"#;

const SNAPSHOT: &str = r#"{
  "vocabulary": "iso:3166",
  "version": "2024-01-01",
  "entries": [
    { "code": "NZ", "name": "New Zealand" },
    { "code": "AU", "name": "Australia" },
    { "code": "CI", "name": "Côte d'Ivoire" }
  ]
}"#;

struct Fixture {
    root: tempfile::TempDir,
    mox: Vec<PathBuf>,
}

impl Fixture {
    /// One `.mox` model, with `snapshot` vendored beside it when given.
    fn new(body: &str, snapshot: Option<&str>) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::write(dir.join("domains.toml"), DOMAINS_TOML).unwrap();
        fs::create_dir_all(dir.join("vocab")).unwrap();
        if let Some(snapshot) = snapshot {
            fs::write(dir.join("vocab/iso-3166@2024-01-01.json"), snapshot).unwrap();
        }
        let mox = dir.join("trade.mox");
        fs::write(&mox, format!("package trade\n{body}")).unwrap();
        Self {
            mox: vec![mox],
            root,
        }
    }

    fn out(&self) -> PathBuf {
        self.root.path().join("generated")
    }

    fn config(&self) -> PathBuf {
        self.root.path().join("domains.toml")
    }

    async fn run(&self) -> Result<(), String> {
        let config = self.config();
        let out = self.out();
        codegraph::driver::run(codegraph::driver::RunArgs {
            config_path: &config,
            output: &out,
            sources: codegraph::driver::SourceArgs {
                mox_files: &self.mox,
                ..Default::default()
            },
            generation: codegraph::driver::GenerationArgs::default(),
            execution: codegraph::driver::ExecutionArgs {
                // Nonexistent path: every generator runs.
                profiles_config_path: Some(self.root.path().join("profiles.toml")),
                no_post_gen: true,
                ..Default::default()
            },
        })
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
    }
}

/// `(relative path, content)` of every text file under `dir`.
fn tree(dir: &Path) -> Vec<(String, String)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if let Ok(text) = fs::read_to_string(&path) {
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                out.push((rel, text));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn file<'a>(tree: &'a [(String, String)], needle: &str) -> &'a str {
    tree.iter()
        .find(|(path, _)| path.contains(needle))
        .map(|(_, text)| text.as_str())
        .unwrap_or_else(|| {
            let paths: Vec<_> = tree.iter().map(|(p, _)| p).collect();
            panic!("no generated file matches {needle:?} in {paths:#?}")
        })
}

#[tokio::test]
async fn vocabulary_fields_generate_like_enum_fields() {
    let fixture = Fixture::new(&format!("{COUNTRY}{FIRM}"), Some(SNAPSHOT));
    fixture.run().await.expect("generation succeeds");
    let tree = tree(&fixture.out());

    // The seeded reference table, in snapshot order with the `name` facet as
    // the display name.
    let seed = file(&tree, "common_country_codelist.sql");
    assert!(seed.contains("CREATE TABLE IF NOT EXISTS common.country"));
    assert!(seed.contains("'NZ', 'New Zealand', 0"), "{seed}");
    assert!(seed.contains("'AU', 'Australia', 1"), "{seed}");
    assert!(seed.contains("'CI', 'Côte d''Ivoire', 2"), "{seed}");

    // Every foreign key names that table: required, optional, many-valued.
    let ddl: String = tree
        .iter()
        .filter(|(path, _)| path.contains("migrations/"))
        .map(|(_, text)| text.as_str())
        .collect();
    assert!(!ddl.contains("Country.country"), "{ddl}");
    let references = ddl.matches("REFERENCES common.country(code)").count();
    assert_eq!(references, 3, "one foreign key per field");

    // The Rust enum the DTOs name, and their import of it.
    let rust_enum = file(&tree, "src/codelist/country.rs");
    assert!(rust_enum.contains("pub enum Country"), "{rust_enum}");
    assert!(rust_enum.contains("#[serde(rename = \"NZ\")]"));
    let dto = file(&tree, "firm/dto_create.rs");
    assert!(dto.contains("codelist::Country"), "{dto}");

    // The contract sends the required field, with a key the table holds.
    let hurl = file(&tree, "20_trade_firm.hurl");
    assert!(hurl.contains(r#""country": "NZ""#), "{hurl}");
    assert!(hurl.contains(r#""country": "AU""#), "{hurl}");
}

/// No value could be valid for a field over a vocabulary with no entries, so
/// a missing or empty snapshot stops the run.
#[tokio::test]
async fn a_vocabulary_without_entries_is_refused() {
    let empty = r#"{ "vocabulary": "iso:3166", "version": "2024-01-01", "entries": [] }"#;
    for snapshot in [None, Some(empty)] {
        let fixture = Fixture::new(&format!("{COUNTRY}{FIRM}"), snapshot);
        let err = fixture.run().await.expect_err("no value could be valid");
        assert!(err.contains("vocabulary 'Country'"), "{err}");
        assert!(err.contains("iso-3166@2024-01-01.json"), "{err}");
        assert!(!fixture.out().exists(), "nothing is written");
    }
}

const CLASHING: &str = r#"{
  "vocabulary": "iso:3166",
  "version": "2024-01-01",
  "entries": [
    { "code": "NZ", "name": "New Zealand" },
    { "code": "nz", "name": "new zealand" }
  ]
}"#;

#[tokio::test]
async fn keys_that_share_a_rust_variant_are_refused() {
    let fixture = Fixture::new(&format!("{COUNTRY}{FIRM}"), Some(CLASHING));
    let err = fixture.run().await.expect_err("the enum would not compile");
    assert!(err.contains("trade.Country"), "{err}");
    assert!(err.contains(r#""NZ", "nz""#), "{err}");
    assert!(!fixture.out().exists(), "nothing is written");
}

#[test]
fn doctor_reports_keys_that_share_a_rust_variant() {
    let doctor = |snapshot| {
        let fixture = Fixture::new(&format!("{COUNTRY}{FIRM}"), Some(snapshot));
        let output = std::process::Command::new(env!("CARGO_BIN_EXE_codegraph"))
            .arg("doctor")
            .arg("--config")
            .arg(fixture.config())
            .arg("--mox-files")
            .arg(&fixture.mox[0])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    let clash = "FAIL mox — vocabulary `trade.Country`";
    assert!(doctor(CLASHING).contains(clash));
    let clean = doctor(SNAPSHOT);
    assert!(clean.contains("PASS mox"), "{clean}");
    assert!(!clean.contains("FAIL mox"), "{clean}");
}
