//! Issue #664 — `.mox` collection kinds (`T[]` list, `T[] { unique }`
//! ordered distinct list, `T[] { set }` unordered distinct set) through the
//! generated planes.
//!
//! The first pin is the byte-identity oracle: a LIST-ONLY model
//! (`fixtures/collection_list_only/catalog.mox` — every list-shaped feature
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
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

struct Fixture {
    root: tempfile::TempDir,
    config: PathBuf,
    mox: PathBuf,
    profiles: PathBuf,
}

impl Fixture {
    fn new(model: &str) -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        fs::copy(
            fixture_dir().join("collection_sets/domains.toml"),
            root.path().join("domains.toml"),
        )
        .expect("copy domains.toml");
        fs::create_dir_all(root.path().join("model")).expect("model dir");
        let mox = root.path().join("model/catalog.mox");
        fs::copy(fixture_dir().join(model), &mox).expect("copy model");
        Fixture {
            config: root.path().join("domains.toml"),
            mox,
            profiles: repo_root().join("profiles.toml"),
            root,
        }
    }

    /// The shipped `default` profile with a companion domain-types crate
    /// (`crates/domain-types`, the consumer shape) — the codelist enums and
    /// the domain-types DTOs land in the emitted tree.
    fn with_domain_types(mut self) -> Self {
        let profiles = fs::read_to_string(repo_root().join("profiles.toml")).expect("profiles");
        let profiles = profiles.replacen(
            "[profiles.default.meta]\n",
            "[profiles.default.meta]\ndomain_types_base = \"crates/domain-types\"\n",
            1,
        );
        let path = self.root.path().join("profiles.toml");
        fs::write(&path, profiles).expect("write profiles");
        self.profiles = path;
        self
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
        profiles_config_path: Some(fixture.profiles.clone()),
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
    let fixture = Fixture::new("collection_list_only/catalog.mox");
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

/// Generate the set fixture and return the emitted tree (kept on disk under
/// `COLLECTION_KEEP=<dir>` for inspection).
async fn generate_sets() -> (Fixture, BTreeMap<String, Vec<u8>>) {
    let fixture = Fixture::new("collection_sets/catalog.mox").with_domain_types();
    generate(&fixture).await.expect("set generation");
    let tree = collect_tree(&fixture.out());
    if let Some(keep) = std::env::var_os("COLLECTION_KEEP") {
        let keep = PathBuf::from(keep);
        let _ = fs::remove_dir_all(&keep);
        for (rel, bytes) in &tree {
            let path = keep.join(rel);
            fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            fs::write(path, bytes).expect("write");
        }
    }
    (fixture, tree)
}

fn text<'a>(tree: &'a BTreeMap<String, Vec<u8>>, rel: &str) -> &'a str {
    std::str::from_utf8(
        tree.get(rel)
            .unwrap_or_else(|| panic!("`{rel}` was not emitted")),
    )
    .expect("utf-8")
}

const DT: &str = "crates/domain-types/src";

#[tokio::test]
async fn set_and_unique_fields_type_their_dtos_and_list_stays_vec() {
    let (_fixture, tree) = generate_sets().await;
    for file in ["dto_create.rs", "dto_update.rs", "dto_response.rs"] {
        let dto = text(&tree, &format!("{DT}/catalog/product/{file}"));
        // `{ set }` → BTreeSet (sorted, deduplicated, order-insensitive ==).
        assert!(
            dto.contains("pub tags: Option<std::collections::BTreeSet<String>>"),
            "{file}: a String set is a BTreeSet:\n{dto}"
        );
        assert!(
            dto.contains("pub categories: Option<std::collections::BTreeSet<uuid::Uuid>>"),
            "{file}: a refers set is a BTreeSet of ids:\n{dto}"
        );
        // `{ unique }` stays an ORDERED list — not a set.
        assert!(
            dto.contains("pub aliases: Option<Vec<String>>"),
            "{file}: a unique list stays a Vec:\n{dto}"
        );
        assert!(
            dto.contains("pub notes: Option<Vec<String>>"),
            "{file}: a list stays a Vec"
        );
    }
    let create = text(&tree, &format!("{DT}/catalog/product/dto_create.rs"));
    assert!(
        create.contains("pub palette: std::collections::BTreeSet<CreateProductPaletteRequest>"),
        "a codelist set is a BTreeSet of its child rows:\n{create}"
    );
    assert!(
        create.contains("pub sizes: Vec<CreateProductSizesRequest>"),
        "a codelist list stays a Vec"
    );
    // Only the set element enum is totally ordered.
    let color = text(&tree, &format!("{DT}/codelist/color.rs"));
    assert!(color.contains("PartialEq, Eq, PartialOrd, Ord,"), "{color}");
    let size = text(&tree, &format!("{DT}/codelist/size.rs"));
    assert!(
        !size.contains("Ord,"),
        "a list element enum never moves:\n{size}"
    );
}

#[tokio::test]
async fn distinct_collections_are_enforced_in_ddl_and_deduped_on_write() {
    let (_fixture, tree) = generate_sets().await;
    let migration = |suffix: &str| -> &str {
        let rel = tree
            .keys()
            .find(|k| k.starts_with("migrations/") && k.ends_with(suffix))
            .unwrap_or_else(|| panic!("no migration ending `{suffix}`"));
        text(&tree, rel)
    };
    let table = migration("_catalog_product.sql");
    for col in ["tags", "aliases"] {
        assert!(
            table.contains(&format!(
                "ADD CONSTRAINT chk_product_{col}_distinct CHECK (catalog.cg_array_is_distinct({col})) NOT VALID"
            )),
            "a distinct array column carries the element CHECK ({col}):\n{table}"
        );
    }
    assert!(
        !table.contains("chk_product_notes_distinct"),
        "a list carries no CHECK"
    );
    assert!(
        migration("_catalog_product_categories_rls.sql").contains(
            "CREATE UNIQUE INDEX IF NOT EXISTS uq_product_categories_product_id_category_id"
        ),
        "a refers set's junction is UNIQUE per (parent, target)"
    );
    assert!(
        migration("_catalog_product_palette_rls.sql")
            .contains("CREATE UNIQUE INDEX IF NOT EXISTS uq_product_palette_product_id_code"),
        "a codelist set's child table is UNIQUE per (parent, code)"
    );
    assert!(
        !migration("_catalog_product_sizes_rls.sql").contains("uq_product_sizes"),
        "a codelist list stays duplicate-tolerant"
    );

    let repo = text(&tree, "src/domain/catalog/product/repository_impl.rs");
    assert!(repo.contains(
        "INSERT INTO catalog.product_categories (product_id, category_id) VALUES ($1, $2) ON CONFLICT (product_id, category_id) DO NOTHING"
    ));
    assert!(repo.contains("ON CONFLICT (product_id, code) DO NOTHING"));
    assert!(
        repo.contains("tags: Set(cmd.tags.map(|v| v.into_iter().collect())),"),
        "a set writes its sorted, deduplicated elements:\n{repo}"
    );
    assert!(
        repo.contains("if !out.contains(&x) { out.push(x); }"),
        "a unique list dedupes in order on write:\n{repo}"
    );
    assert!(repo.contains("tags: row.tags.map(|v| v.into_iter().collect()),"));
    assert!(
        repo.contains("notes: Set(cmd.notes),"),
        "a list writes verbatim"
    );
}

#[tokio::test]
async fn distinct_collections_validate_and_add_only_unseen_values_in_the_form() {
    let (_fixture, tree) = generate_sets().await;
    let form = tree
        .keys()
        .find(|k| k.ends_with("ProductForm.svelte"))
        .map(|k| text(&tree, k))
        .expect("the product form");
    let refine = r#".refine((a) => new Set(a).size === a.length, "Values must be unique")"#;
    for field in ["tags", "aliases", "categories"] {
        let line = form
            .lines()
            .find(|l| l.trim_start().starts_with(&format!("{field}: z.")))
            .unwrap_or_else(|| panic!("no zod line for {field}"));
        assert!(line.contains(refine), "{field} refuses duplicates: {line}");
    }
    let notes = form
        .lines()
        .find(|l| l.trim_start().starts_with("notes: z."))
        .expect("notes zod line");
    assert!(
        !notes.contains("refine"),
        "a list stays duplicate-tolerant: {notes}"
    );
    assert!(
        form.contains("if (!field.state.value.includes('')) field.pushValue('');"),
        "the junction add pushes only an unseen value"
    );
    assert!(form.contains("field.handleChange([...new Set(v)])"));
}

#[tokio::test]
async fn float_set_refuses_naming_the_unique_list_fallback_and_writes_nothing() {
    let fixture = Fixture::new("collection_sets/catalog.mox");
    fs::write(
        &fixture.mox,
        "package catalog\n\nclass GaugeType {\n    String name\n    double[] readings { set }\n}\n",
    )
    .expect("write float model");
    let err = generate(&fixture)
        .await
        .expect_err("a double set must refuse");
    let message = err.to_string();
    assert!(
        message.contains("GaugeType.readings")
            && message.contains("`double[] readings { unique }`"),
        "the refusal names the feature and the fallback: {message}"
    );
    assert!(
        collect_tree(&fixture.out()).is_empty(),
        "a refused model writes no tree"
    );
}

/// The emitted DTOs, compiled verbatim into a scratch crate: a set
/// deduplicates, serializes sorted, and compares order-insensitively; a
/// unique list keeps its order (issue #664 acceptance).
#[tokio::test]
async fn emitted_set_dtos_dedupe_sort_and_compare_order_insensitively() {
    let (_fixture, tree) = generate_sets().await;
    let strip = |src: &str| {
        src.replace("use utoipa::ToSchema;\n", "")
            .replace(", ToSchema", "")
    };
    let create = strip(text(&tree, &format!("{DT}/catalog/product/dto_create.rs")));
    let color = strip(text(&tree, &format!("{DT}/codelist/color.rs")));
    let size = strip(text(&tree, &format!("{DT}/codelist/size.rs")));
    let lib = format!(
        "pub mod codelist {{\n pub mod color {{\n{color}\n}}\n pub mod size {{\n{size}\n}}\n pub use color::Color;\n pub use size::Size;\n}}\npub mod create {{\n{create}\n}}\n"
    );
    let kat = r##"
#[cfg(test)]
mod kat {
    use super::create::CreateProductRequest;
    const A: &str = "01933e2c-0000-7000-8000-000000000001";

    fn parse(json: &str) -> CreateProductRequest {
        serde_json::from_str(json).expect("valid create body")
    }

    #[test]
    fn a_set_dedupes_and_serializes_sorted() {
        let r = parse(&format!(
            r#"{{"name":"n","tags":["b","a","b"],"aliases":["z","y","z"],"categories":["{A}","{A}"],"palette":[{{"code":"Blue"}},{{"code":"Red"}},{{"code":"Blue"}}],"sizes":[]}}"#
        ));
        let tags: Vec<&String> = r.tags.as_ref().unwrap().iter().collect();
        assert_eq!(tags, vec!["a", "b"]);
        assert_eq!(r.categories.as_ref().unwrap().len(), 1);
        let palette: Vec<String> = r.palette.iter().map(|p| p.code.to_string()).collect();
        assert_eq!(palette, vec!["Red", "Blue"], "enum order is declaration order");
        let json = serde_json::to_value(&r).unwrap();
        assert_eq!(json["tags"], serde_json::json!(["a", "b"]));
        // A unique list keeps its order on the wire (the repository dedupes
        // in order on write — the first occurrence wins).
        assert_eq!(json["aliases"], serde_json::json!(["z", "y", "z"]));
    }

    #[test]
    fn set_equality_is_order_insensitive() {
        let a = parse(r#"{"name":"n","tags":["a","b"],"palette":[],"sizes":[]}"#);
        let b = parse(r#"{"name":"n","tags":["b","a","a"],"palette":[],"sizes":[]}"#);
        assert_eq!(a.tags, b.tags);
    }
}
"##;
    let scratch = tempfile::tempdir().expect("scratch");
    fs::write(
        scratch.path().join("Cargo.toml"),
        r#"[package]
name = "collection-set-kat"
version = "0.1.0"
edition = "2024"
publish = false

[lib]
path = "kat.rs"

[workspace]

[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
uuid = { version = "1", features = ["serde"] }
garde = { version = "0.23", features = ["derive", "regex"] }
"#,
    )
    .expect("Cargo.toml");
    fs::write(scratch.path().join("kat.rs"), format!("{lib}{kat}")).expect("kat.rs");
    let target = std::env::var_os("COLLECTION_KAT_TARGET")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("codegraph-collection-set-kat-target"));
    let out = std::process::Command::new("cargo")
        .arg("test")
        .arg("--manifest-path")
        .arg(scratch.path().join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", target)
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .expect("cargo test runs");
    assert!(
        out.status.success(),
        "the emitted set DTOs must satisfy the collection contract:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}
