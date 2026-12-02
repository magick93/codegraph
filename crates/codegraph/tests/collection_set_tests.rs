//! Issue #664 — `.mox` collection kinds (`T[]` list, `T[] { unique }`
//! ordered distinct list, `T[] { set }` unordered distinct set) through the
//! generated planes.
//!
//! The first pin is the byte-identity oracle: a LIST-ONLY model
//! (`fixtures/collection_sets/list_only.mox` — every list-shaped feature
//! kind: primitive arrays, a codelist array, a `refers` junction and a
//! contained value-object collection) generates through the shipped
//! `default` profile and every emitted file's normalized sha256 must match
//! `fixtures/collection_list_only_tree.sha256`, which was blessed on the
//! generator BEFORE the collection plane existed. A list-only model must
//! never move. Re-bless (only for a deliberate, enumerated output change):
//! `COLLECTION_BLESS=1 cargo test -p codegraph --test collection_set_tests
//! -- list_only_model_is_byte_identical`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .to_path_buf()
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/collection_sets")
}

struct Fixture {
    root: tempfile::TempDir,
    config: PathBuf,
    mox: PathBuf,
}

impl Fixture {
    fn new(model: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        fs::copy(
            fixture_dir().join("domains.toml"),
            root.path().join("domains.toml"),
        )
        .expect("copy domains.toml");
        fs::create_dir_all(root.path().join("model")).expect("model dir");
        let mox = root.path().join("model/catalog.mox");
        fs::copy(fixture_dir().join(model), &mox).expect("copy model");
        Fixture {
            config: root.path().join("domains.toml"),
            mox,
            root,
        }
    }

    fn out(&self) -> PathBuf {
        self.root.path().join("generated")
    }
}

/// Generate through the shipped `default` profile (the repo's
/// `profiles.toml`), so the oracle covers exactly what a consumer gets.
async fn generate(fixture: &Fixture) -> Result<(), codegraph::error::Error> {
    let mox_files = vec![fixture.mox.clone()];
    let output = fixture.out();
    let args = codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &fixture.config,
        output: &output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(repo_root().join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: Some("0000000000000000000000000000000000000000".to_string()),
        check: false,
        ux_rules: None,
    };
    codegraph::driver::run(args).await.map(|_| ())
}

/// Every generated file, keyed by its output-relative path. The generation
/// manifest carries timestamps, so it is not part of the oracle.
fn collect_tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(dir: &Path, root: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let rel = path
                    .strip_prefix(root)
                    .expect("under root")
                    .to_string_lossy()
                    .replace('\\', "/");
                if rel == ".codegraph-manifest.json" {
                    continue;
                }
                out.insert(rel, fs::read(&path).expect("read file"));
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Per-file normalized sha256: machine paths become placeholders so the
/// oracle is checkout-independent.
fn file_hashes(tree: &BTreeMap<String, Vec<u8>>, out_dir: &Path) -> BTreeMap<String, String> {
    let repo = repo_root();
    tree.iter()
        .map(|(rel, bytes)| {
            let text = String::from_utf8_lossy(bytes)
                .replace(out_dir.to_string_lossy().as_ref(), "OUT")
                .replace(repo.to_string_lossy().as_ref(), "REPO");
            let digest = Sha256::digest(text.as_bytes());
            let hex = digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            (rel.clone(), hex)
        })
        .collect()
}

fn snapshot_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/collection_list_only_tree.sha256")
}

fn render_snapshot(hashes: &BTreeMap<String, String>) -> String {
    hashes
        .iter()
        .map(|(rel, hex)| format!("{hex}  {rel}\n"))
        .collect()
}

fn parse_snapshot(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.split_once("  "))
        .map(|(hex, rel)| (rel.to_string(), hex.to_string()))
        .collect()
}

#[tokio::test]
async fn list_only_model_is_byte_identical() {
    let fixture = Fixture::new("list_only.mox");
    generate(&fixture).await.expect("list-only generation");
    let tree = collect_tree(&fixture.out());
    assert!(!tree.is_empty(), "the list-only run emitted nothing");
    let hashes = file_hashes(&tree, &fixture.out());

    if std::env::var_os("COLLECTION_BLESS").is_some() {
        fs::write(snapshot_path(), render_snapshot(&hashes)).expect("bless");
        return;
    }
    let expected = parse_snapshot(
        &fs::read_to_string(snapshot_path()).expect("the committed list-only oracle"),
    );
    let mut drift = Vec::new();
    for (rel, hex) in &hashes {
        match expected.get(rel) {
            None => drift.push(format!("added    {rel}")),
            Some(want) if want != hex => drift.push(format!("changed  {rel}")),
            Some(_) => {}
        }
    }
    for rel in expected.keys() {
        if !hashes.contains_key(rel) {
            drift.push(format!("removed  {rel}"));
        }
    }
    assert!(
        drift.is_empty(),
        "a list-only model's generated output moved (issue #664 byte identity):\n{}",
        drift.join("\n")
    );
}
