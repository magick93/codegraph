//! End-to-end `.ddd` design-driven generation (issue #449 Phase 4): the
//! golden library fixture driven through `driver::run` (mox + ddd) with
//! assertions on the generated tree, run-to-run determinism, and the
//! config-vs-design equivalence gate (a purpose-built minimal model whose
//! config-authored and design-authored runs must produce byte-identical
//! entity files).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ddd")
        .join(name)
}

const LIBRARY_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.library]
label = "Library"
schema_dir = "library"
postgres_schema = "library"
"#;

/// The config-driven arm of the equivalence gate: the same operations the
/// design's repository built-ins map (save→create+update, findById→read,
/// delete→delete, findAll→list), filtering disabled (the design search
/// declares no filters), and the same FTS surface the design's search
/// declares ([title, synopsis], english).
const EQUIVALENCE_CONFIG_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.equivalence]
label = "Equivalence"
schema_dir = "equivalence"
postgres_schema = "equivalence"

[domains.equivalence.entity_config.WidgetType]
operations = ["create", "update", "read", "delete", "list"]
filter_fields = []

[domains.equivalence.entity_config.WidgetType.search]
fts_columns = ["title", "synopsis"]
fts_language = "english"
"#;

/// The design-driven arm: identical domain entry, NO entity config — the
/// `.ddd` design is the only source for operations, FTS, and filters.
const EQUIVALENCE_DESIGN_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.equivalence]
label = "Equivalence"
schema_dir = "equivalence"
postgres_schema = "equivalence"
"#;

/// One pipeline run: `driver::run` in the no-plan (all generators)
/// backward-compat mode, mox-first, with optional `.ddd` designs.
async fn run_pipeline(config: &Path, output: &Path, mox: &Path, ddd_files: &[PathBuf]) {
    let mox_files = vec![mox.to_path_buf()];
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: config,
        output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ddd_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            // Nonexistent path ⇒ the no-plan (all generators) backward-compat
            // path, the same mode the mox equivalence/pipeline tests use.
            profiles_config_path: Some(PathBuf::from("definitely-absent-profiles.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .unwrap();
}

/// Recursively collect `dir` into a `relative path → content` map.
fn collect_files(root: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    collect_into(root, root, &mut files);
    files
}

fn collect_into(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return,
    };
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.is_dir() {
            collect_into(root, &path, files);
        } else if let (Ok(rel), Ok(content)) = (
            path.strip_prefix(root)
                .map(|p| p.to_string_lossy().to_string()),
            fs::read_to_string(&path),
        ) {
            files.insert(rel.replace('\\', "/"), content);
        }
    }
}

fn read_out(files: &BTreeMap<String, String>, rel: &str) -> String {
    files
        .get(rel)
        .unwrap_or_else(|| {
            panic!(
                "{rel} missing from output (have: {:?})",
                files
                    .keys()
                    .filter(|k| k.contains("library") || k.contains("domain"))
                    .take(80)
                    .collect::<Vec<_>>()
            )
        })
        .clone()
}

// ── library fixture: the design drives the generated surface ────────────

#[tokio::test]
async fn library_design_drives_the_generated_repository_dto_and_search_surface() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), LIBRARY_DOMAINS_TOML).unwrap();
    let output = root.path().join("generated");
    let ddd = vec![fixture("library.ddd")];
    run_pipeline(
        &root.path().join("domains.toml"),
        &output,
        &fixture("library.mox"),
        &ddd,
    )
    .await;
    let files = collect_files(&output);

    // Movie (designed: findById/findAll/save/delete + findByTitle): full
    // CRUD surface from the builtins AND the declared finder.
    let movie_trait = read_out(&files, "src/domain/library/movie/repository.rs");
    assert!(
        movie_trait.contains("/// Design finder `findByTitle`"),
        "the declared finder's marker: {movie_trait}"
    );
    assert!(movie_trait.contains("async fn find_by_title("));
    assert!(movie_trait.contains("title: String,"));
    assert!(movie_trait.contains("async fn create("));
    assert!(movie_trait.contains("async fn update("));
    assert!(movie_trait.contains("async fn delete("));
    assert!(movie_trait.contains("async fn find_by_id("));
    assert!(movie_trait.contains("async fn list("));
    // Sculptor defaults (pherolang #47): an entity design is auditable unless
    // `!auditable` opts out — Movie's default-on flag drives the auditable
    // repository shape (the include_deleted parameter on find/list).
    assert!(
        movie_trait.contains("include_deleted"),
        "auditable defaults ON for entity designs: {movie_trait}"
    );

    let movie_impl = read_out(&files, "src/domain/library/movie/repository_impl.rs");
    assert!(movie_impl.contains("async fn find_by_title("));
    assert!(
        movie_impl.contains("Column::Title.eq(title.clone())"),
        "equality predicate on the title column: {movie_impl}"
    );
    assert!(movie_impl.contains(".one(db)"), "single finder → .one(db)");
    assert!(
        movie_impl.contains("async fn search_ids("),
        "the MediaSearch design turns the FTS surface on: {movie_impl}"
    );
    assert!(
        movie_impl.contains("websearch_to_tsquery('english'"),
        "the search's default analyzer becomes the FTS language: {movie_impl}"
    );
    let movie_query = read_out(&files, "src/domain/library/movie/query.rs");
    assert!(movie_query.contains("search_ids"));

    // Book (designed WITHOUT a repository): no CRUD ops mapped from a
    // design and no design finders — its schema-derived generation stays.
    let book_trait = read_out(&files, "src/domain/library/book/repository.rs");
    assert!(
        !book_trait.contains("Design finder"),
        "Book has no repository → no design finders: {book_trait}"
    );
    assert!(!book_trait.contains("find_by_title"));
    assert!(
        !book_trait.contains("async fn create("),
        "a design without a repository maps to an EMPTY operation set: {book_trait}"
    );

    // DTO gating: designs with `save` → dto_create/dto_update; designs
    // without (Book, Chapter, Media) → response only.
    for entity in ["library", "movie", "person", "physical_media"] {
        assert!(
            files.contains_key(&format!("src/domain/library/{entity}/dto_create.rs")),
            "{entity} design carries save → dto_create.rs"
        );
        assert!(
            files.contains_key(&format!("src/domain/library/{entity}/dto_update.rs")),
            "{entity} design carries save → dto_update.rs"
        );
    }
    for entity in ["book", "chapter", "media"] {
        assert!(
            !files.contains_key(&format!("src/domain/library/{entity}/dto_create.rs")),
            "{entity} has no save → no dto_create.rs"
        );
        assert!(
            files.contains_key(&format!("src/domain/library/{entity}/dto_response.rs")),
            "{entity} dto_response.rs always emits"
        );
    }

    // Person's MemberDirectory search covers fullName → its FTS surface is
    // on too, and its declared findByName finder lowers into the trait.
    let person_impl = read_out(&files, "src/domain/library/person/repository_impl.rs");
    assert!(person_impl.contains("async fn search_ids("));
    let person_trait = read_out(&files, "src/domain/library/person/repository.rs");
    assert!(person_trait.contains("async fn find_by_name("));
}

// ── issue #1085: declared search filters reach the handler ───────────────

/// The string literals of one `const NAME: &[&str] = &[...];` in a handler.
fn const_keys(src: &str, name: &str) -> Vec<String> {
    let start = src
        .find(&format!("const {name}: &[&str] = &["))
        .unwrap_or_else(|| panic!("{name} missing: {src}"));
    let rest = &src[start..];
    let body = &rest[rest.find("= &[").unwrap() + 4..rest.find("];").unwrap()];
    body.split(',')
        .map(|k| k.trim().trim_matches('"').to_string())
        .filter(|k| !k.is_empty())
        .collect()
}

#[tokio::test]
async fn declared_search_filters_reach_the_list_handler_with_range_operators() {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), LIBRARY_DOMAINS_TOML).unwrap();
    let output = root.path().join("generated");
    run_pipeline(
        &root.path().join("domains.toml"),
        &output,
        &fixture("library.mox"),
        &[fixture("library.ddd")],
    )
    .await;
    let files = collect_files(&output);

    // MemberDirectory declares `filters { joinedOn }` (a date): the handler
    // allows it AND admits range operators on it, and the heuristic adds
    // nothing beside it.
    let person = read_out(&files, "src/api/library/person_handler.rs");
    assert_eq!(const_keys(&person, "ALLOWED_FILTER_KEYS"), ["joined_on"]);
    assert_eq!(const_keys(&person, "ORDERABLE_FILTER_KEYS"), ["joined_on"]);

    // MediaSearch declares `filters { genre }` (a codelist): allowed,
    // equality only.
    let movie = read_out(&files, "src/api/library/movie_handler.rs");
    assert_eq!(const_keys(&movie, "ALLOWED_FILTER_KEYS"), ["genre"]);
    assert!(const_keys(&movie, "ORDERABLE_FILTER_KEYS").is_empty());

    // The hurl contract pins the range operator end to end.
    let person_hurl = read_out(&files, "hurl/20_library_person.hurl");
    assert!(
        person_hurl.contains(
            "&filter[joined_on][gte]=2000-01-01\nAuthorization: Bearer {{api_key}}\n\nHTTP 200"
        ),
        "the declared date filter's range leg: {person_hurl}"
    );

    // Agreement: every direct key the handler allows is one the repository
    // reads from the filter map, for every entity with a list handler.
    for (rel, handler) in files
        .iter()
        .filter(|(k, _)| k.starts_with("src/api/library/") && k.ends_with("_handler.rs"))
    {
        if !handler.contains("const ALLOWED_FILTER_KEYS") {
            continue;
        }
        let module = rel
            .trim_start_matches("src/api/library/")
            .trim_end_matches("_handler.rs");
        let repo = read_out(
            &files,
            &format!("src/domain/library/{module}/repository_impl.rs"),
        );
        for key in const_keys(handler, "ALLOWED_FILTER_KEYS")
            .iter()
            .filter(|k| !k.contains('.'))
        {
            assert!(
                repo.contains(&format!("\"{key}\"")),
                "{rel} allows `{key}` but {module}'s repository never reads it"
            );
        }
    }
}

/// A `.ddd` `search` alone (no `fts_columns` in domains.toml) serves the
/// dedicated `/search` endpoint: the handler and the router read one
/// full-text answer, and the API contract lists the route the router mounts.
#[tokio::test]
async fn design_search_mounts_the_dedicated_search_route() {
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join("domains.toml"),
        format!(
            "{LIBRARY_DOMAINS_TOML}\n[domains.library.entity_config.Movie.search]\nfts_rest_mode = \"dedicated\"\n"
        ),
    )
    .unwrap();
    let output = root.path().join("generated");
    run_pipeline(
        &root.path().join("domains.toml"),
        &output,
        &fixture("library.mox"),
        &[fixture("library.ddd")],
    )
    .await;
    let files = collect_files(&output);

    let handler = read_out(&files, "src/api/library/movie_handler.rs");
    assert!(
        handler.contains("pub async fn search("),
        "the design search emits the handler: {handler}"
    );
    let router = read_out(&files, "src/api/library/router.rs");
    assert!(
        router.contains("axum::routing::get(movie_handler::search)"),
        "the router mounts the emitted search handler: {router}"
    );
    let contract = read_out(&files, "api-contracts/library.json");
    assert!(
        contract.contains("/search\""),
        "the API contract lists the mounted search route: {contract}"
    );

    // The list page of the UI offers the search the backend serves.
    let page = files
        .iter()
        .find(|(path, _)| path.ends_with("library/movie/+page.svelte"))
        .map(|(_, page)| page.as_str())
        .expect("the movie list page");
    assert!(
        page.contains("function handleSearch("),
        "the list page has a search box: {page}"
    );
}

/// A `.mox` class title is usually bare (`Vendor`), a JSON Schema title
/// usually suffixed (`VendorType`). The spelling must not change the
/// generated backend: a bare-titled `refers` used to lose its related link
/// and its auto-discovered `?include=` path.
#[tokio::test]
async fn bare_and_suffixed_titles_generate_the_same_backend() {
    const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.shop]
label = "Shop"
schema_dir = "shop"
postgres_schema = "shop"

# A config entry turns on `?include=` auto-discovery.
[domains.shop.entity_config.Product]
operations = ["create", "read", "update", "delete", "list"]
"#;
    let model = |suffix: &str| {
        format!(
            "package nz.example.shop

class Vendor{suffix} {{
    String vendorName
}}

class Warehouse{suffix} {{
    String warehouseName
}}

class Product{suffix} {{
    String productName
    refers Vendor{suffix} vendor
    refers Warehouse{suffix}[0..1] warehouse
}}
"
        )
    };
    let mut trees = Vec::new();
    for suffix in ["", "Type"] {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("domains.toml"), DOMAINS).unwrap();
        fs::write(root.path().join("shop.mox"), model(suffix)).unwrap();
        let output = root.path().join("generated");
        run_pipeline(
            &root.path().join("domains.toml"),
            &output,
            &root.path().join("shop.mox"),
            &[],
        )
        .await;
        let mut files = collect_files(&output);
        files.retain(|path, _| path.starts_with("src/") || path.starts_with("migrations/"));
        trees.push(files);
    }
    let handler = read_out(&trees[0], "src/api/shop/product_handler.rs");
    assert!(
        handler.contains(r#"linked.with_related("warehouse""#),
        "the optional reference is linked: {handler}"
    );
    assert!(
        handler.contains("fetch_warehouse_for_product"),
        "the optional reference is includable: {handler}"
    );
    assert_eq!(
        trees[0].keys().collect::<Vec<_>>(),
        trees[1].keys().collect::<Vec<_>>()
    );
    for (path, bare) in &trees[0] {
        assert_eq!(
            bare, &trees[1][path],
            "{path} depends on the title spelling"
        );
    }
}

// ── determinism ─────────────────────────────────────────────────────────

#[tokio::test]
async fn library_generation_is_deterministic_across_runs() {
    let root_a = tempfile::tempdir().unwrap();
    let root_b = tempfile::tempdir().unwrap();
    for root in [root_a.path(), root_b.path()] {
        fs::write(root.join("domains.toml"), LIBRARY_DOMAINS_TOML).unwrap();
    }
    let out_a = root_a.path().join("generated");
    let out_b = root_b.path().join("generated");
    let ddd = vec![fixture("library.ddd")];
    run_pipeline(
        &root_a.path().join("domains.toml"),
        &out_a,
        &fixture("library.mox"),
        &ddd,
    )
    .await;
    run_pipeline(
        &root_b.path().join("domains.toml"),
        &out_b,
        &fixture("library.mox"),
        &ddd,
    )
    .await;

    let files_a = collect_files(&out_a);
    let files_b = collect_files(&out_b);
    assert_eq!(
        files_a.keys().collect::<Vec<_>>(),
        files_b.keys().collect::<Vec<_>>(),
        "file sets must agree across runs"
    );
    for (name, content_a) in &files_a {
        assert_eq!(
            content_a, &files_b[name],
            "{name} differs between two runs of identical inputs"
        );
    }
}

// ── config-vs-design equivalence ────────────────────────────────────────

/// The SAME entity (WidgetType) generated (a) schema/config-driven — mox +
/// `entity_config` carrying the design's operations and search — and (b)
/// design-driven via `equivalence.ddd` (full builtins + a search over the
/// text fields, NO declared finder). The entity's repository trait,
/// repository impl, all three DTO files, and query file must be
/// byte-identical: the design plane expresses nothing the config plane
/// cannot for this model.
#[tokio::test]
async fn design_driven_generation_is_byte_identical_to_config_driven_generation() {
    // (a) config-driven: mox + entity_config.
    let root_a = tempfile::tempdir().unwrap();
    fs::write(root_a.path().join("domains.toml"), EQUIVALENCE_CONFIG_TOML).unwrap();
    let out_a = root_a.path().join("generated");
    run_pipeline(
        &root_a.path().join("domains.toml"),
        &out_a,
        &fixture("equivalence.mox"),
        &[],
    )
    .await;

    // (b) design-driven: the same mox + equivalence.ddd, no entity config.
    let root_b = tempfile::tempdir().unwrap();
    fs::write(root_b.path().join("domains.toml"), EQUIVALENCE_DESIGN_TOML).unwrap();
    let out_b = root_b.path().join("generated");
    let ddd = vec![fixture("equivalence.ddd")];
    run_pipeline(
        &root_b.path().join("domains.toml"),
        &out_b,
        &fixture("equivalence.mox"),
        &ddd,
    )
    .await;

    let files_a = collect_files(&out_a);
    let files_b = collect_files(&out_b);

    let must_match = [
        "src/domain/equivalence/widget/repository.rs",
        "src/domain/equivalence/widget/repository_impl.rs",
        "src/domain/equivalence/widget/dto_create.rs",
        "src/domain/equivalence/widget/dto_update.rs",
        "src/domain/equivalence/widget/dto_response.rs",
        "src/domain/equivalence/widget/query.rs",
        // Issue #1085: the handler reads the same filter/FTS resolution.
        "src/api/equivalence/widget_handler.rs",
    ];
    for rel in must_match {
        let a = read_out(&files_a, rel);
        let b = read_out(&files_b, rel);
        assert_eq!(
            a, b,
            "{rel} must be byte-identical between the config-driven and design-driven runs"
        );
    }
}
