//! Compile pin for the SeaORM repository plane (issue #551 — the
//! compile-pin policy: every Rust-emitting generator carries a test that
//! COMPILES its output; string-assert suites passed through both #517 and
//! #536).
//!
//! The emitted repository plane — the trait (`repository.tera`), the
//! SeaORM impl (`repository_emitter`, including child-table, junction,
//! include-path and design-finder emission) and the DTO re-export shims it
//! resolves through — must compile in a scratch crate carrying ONLY the
//! plane's dependency set. The full-app compile gate
//! (`grafeo_generated_code_compiles`) already exercises this code, but a
//! failure there is neither attributable to the plane nor cheap to run;
//! this pin makes repository-emitter breakages fail naming the plane.
//!
//! Template shape: `mox_plane_compile_tests` (issue #517). Materialization
//! uses a fixed root (the #550 convention) so a failed run's tree can be
//! inspected; `cargo check` shares a cached target dir across runs.
//!
//! Teeth (validated à la #550 — break the emitter, the pin must fail):
//! emitting an unresolvable import or a broken fetch method fails
//! `cargo check`; skipping the emission of `repository_impl.rs` fails the
//! presence guards below. The media variant's teeth (issue #719): removing
//! the `if child.is_media { continue; }` skip from the emitter's child
//! INSERT path re-binds the media child against the request DTO that omits
//! it — the pin's presence guard fails first naming the defect ("the
//! repository must never write the media child"), and the emitted binding
//! (`if let Some(ref item) = cmd.photo` on a `CreateAssetRequest` with no
//! `photo` member) is the E0609 the compile layer rejects if the guard text
//! is bypassed. Reverted. The DELETE guard's teeth (teeth run #2): narrowing
//! that skip to the INSERT half only — `crud.rs`'s replace loop then emits
//! the media child's delete-and-replace DELETE with no re-insert — fails the
//! DELETE guard first (the INSERT skip in `child.rs` keeps
//! `INSERT INTO assets.asset_photo` structurally unemittable), naming the
//! same #707 TRAP the shipped skip exists to prevent. Reverted. The media
//! leg's mox fixture root is pid-suffixed so concurrent checkouts building
//! the pin cannot cross-contaminate the fixture input.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph_grafeo::GrafeoEngine;

/// Junction/refs fixture (the `mox_plane_compile_tests` TRIO): a
/// refers-array materializes as a junction table, exercising the
/// junction-table branches of the repository emitter.
const TRIO_MOX: &str = r#"
package recruiting

enum ShelfKind {
    Fiction as "fiction" = 0
    Reference as "reference" = 1
}

class ShelfType {
    String label
}

class ReviewType {
    String comment
    ShelfKind kind
    refers ShelfType shelf
    refers ShelfType[] shelves

    op string labelOf(ShelfType s) {
        expr { comment }
    }
}
"#;

/// The ddd golden pipeline's library config (the `ddd_pipeline_tests`
/// recipe): design-driven operations, no entity config.
const LIBRARY_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.library]
label = "Library"
schema_dir = "library"
postgres_schema = "library"
"#;

/// Mixed-shape fixture (issue #459): an unformatted wraps-String datatype
/// (→ TEXT/String; the ingest WARN "declares no format — mapping to TEXT"
/// is expected) living BESIDE a scalar `refers` edge (uuid FK column) and a
/// `refers[]` junction, over the TRIO's recruiting package. The `id`
/// feature stays a separate uuid-formatted field so the sole-identity
/// override (#522) never touches the datatype field. The repository plane
/// for this shape must `cargo check` — the main row→Response hydrator and
/// the DTO type source agree on the FK's uuid even when TEXT-mapped
/// datatype fields surround it.
const MIXED_MOX: &str = r#"
package staff

/// A uuid-formatted surrogate identity.
type UUID wraps String {
    format "uuid"
}

/// A durable badge identifier (no format — maps to TEXT/String).
type Identifier wraps String

/// A duty roster.
class DutyType {
    UUID id
    String label
}

/// A crew member.
class CrewType {
    UUID id
    Identifier badge
    refers DutyType [0..1] duty
    refers DutyType[] duties
}
"#;

/// Config for the mixed fixture's `staff` package (exact domain-key match),
/// sharing the gate run with the TRIO's `recruiting` package.
const MIXED_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.recruiting]
label = "Recruiting"
schema_dir = "recruiting"
postgres_schema = "recruiting"

[domains.staff]
label = "Staff"
schema_dir = "staff"
postgres_schema = "staff"
"#;

/// Media-plane fixture (issue #719, the #707 shape): one entity with ONE
/// contained media reference. Through-app is deliberate — it is the only
/// upload mode whose route OWNS the reference row
/// (`media_upload_owned_fields` returns the field only there), so the
/// request DTO pair must omit the member and the repository's child
/// insert/replace loops must skip the media child. `media_classes` defaults
/// to `["MediaReference"]`, so no explicit declaration is needed.
const MEDIA_MOX: &str = r#"
package assets

class MediaReference {
    String url
    String mimeType
}

class Asset {
    String name
    contains MediaReference[0..1] photo
}
"#;

/// Config for the media fixture's `assets` package. `r2` + `through-app`
/// (the `media_runtime` fixture's provider/mode pair — a combination the
/// capability matrix admits) with the default `{org}/…` key template.
const MEDIA_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.assets]
label = "Assets"
schema_dir = "assets"
postgres_schema = "assets"

[domains.assets.media]
provider = "r2"
upload_mode = "through-app"
bucket = "repository-pin-media"
max_bytes = 1024
accept = ["image/png"]

[domains.assets.media.r2]
binding = "MEDIA_BUCKET"
"#;

/// Dot-include fixture (issue #789): the worker→deployment→position shape —
/// a scalar `refers` chain two hops deep (the explicit `[0..1]`
/// multiplicity keeps each hop a scalar FK column, not a junction). The
/// source's `allow_include` declares the dot path so the repository plane
/// emits the combined intermediate+leaf fetch (`emit_dot_fetch_method`),
/// the plane whose intermediate addressing the fix re-points through the
/// source's FK.
const DOT_MOX: &str = r#"
package staff

class WorkerType {
    String name
    refers DeploymentType [0..1] deployment
}

class DeploymentType {
    String reason
    refers PositionType [0..1] position
}

class PositionType {
    String title
}
"#;

/// Config for the dot-include fixture's `staff` package: the explicit
/// `allow_include` dot path on the source entity (the dot_notation mock's
/// shape — explicit paths are the documented way to opt into dot includes).
const DOT_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.staff]
label = "Staff"
schema_dir = "staff"
postgres_schema = "staff"

[domains.staff.entity_config.WorkerType]
allow_include = ["deployment.position"]
"#;

/// Fixed materialization root (the #550 convention): survives a failed run
/// so the generated tree can be inspected.
fn tree_root(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!("repository-pin-tree-{label}"))
}

/// Build cache shared across runs (and warmed by CI's rust-cache): a
/// subdir of the workspace `target/` so it never collides with the
/// workspace build's lock.
fn pin_target_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("REPOSITORY_PIN_TARGET_DIR") {
        return PathBuf::from(dir);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/repository-pin")
}

fn write_file(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn copy_file(from: &Path, to: &Path) {
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(from, to).unwrap();
}

fn copy_dir_recursive(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_recursive(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Ingest fixture schemas (+ optional mox and `.ddd` design), then run the
/// default-plan generation into `root/app` with domain types beside it.
/// Returns `(app_dir, domain_types_dir)`.
async fn generate_tree(
    label: &str,
    config_toml: Option<&str>,
    ingest_schemas: bool,
    mox: Option<&[std::path::PathBuf]>,
    ddd_fixture: Option<&str>,
) -> (PathBuf, PathBuf) {
    generate_tree_with_ranges(label, config_toml, ingest_schemas, mox, ddd_fixture, None).await
}

/// [`generate_tree`] plus a `classifier.toml` whose `[[composite_ranges]]`
/// apply to the mox classes (issue #1053).
async fn generate_tree_with_ranges(
    label: &str,
    config_toml: Option<&str>,
    ingest_schemas: bool,
    mox: Option<&[std::path::PathBuf]>,
    ddd_fixture: Option<&str>,
    classifier_toml: Option<&str>,
) -> (PathBuf, PathBuf) {
    generate_tree_full(
        label,
        config_toml,
        ingest_schemas,
        mox,
        ddd_fixture,
        classifier_toml,
        false,
    )
    .await
}

/// [`generate_tree_with_ranges`] with `db_statement_functions` (issue #1091).
async fn generate_tree_full(
    label: &str,
    config_toml: Option<&str>,
    ingest_schemas: bool,
    mox: Option<&[std::path::PathBuf]>,
    ddd_fixture: Option<&str>,
    classifier_toml: Option<&str>,
    statement_fns: bool,
) -> (PathBuf, PathBuf) {
    let root = tree_root(label);
    let _ = fs::remove_dir_all(&root);
    let app_dir = root.join("app");
    let domain_types_dir = root.join("domain-types");
    fs::create_dir_all(&app_dir).unwrap();

    let config_path = root.join("domains.toml");
    match config_toml {
        Some(toml) => write_file(&config_path, toml),
        None => copy_file(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/domains.toml"),
            &config_path,
        ),
    }
    let config = codegraph_config::config::parse_domain_config(&config_path).unwrap();

    let engine = GrafeoEngine::in_memory().unwrap();
    if ingest_schemas {
        let classifier = codegraph_classifier::config::parse_classifier_config(Path::new(
            "tests/fixtures/classifier.toml",
        ))
        .unwrap();
        let entity_names: std::collections::HashSet<String> = config
            .domains
            .values()
            .flat_map(|d| d.entities.iter().cloned())
            .collect();
        codegraph::ingest::async_ingest::ingest_schemas(
            &engine,
            Path::new("tests/fixtures/schemas"),
            &classifier,
            &entity_names,
            &codegraph_config::UiOverrideConfig::default(),
            &config.defaults.type_suffix,
        )
        .await
        .unwrap();
    }

    if let Some(mox_paths) = mox {
        codegraph::ingest::mox_ingest::ingest_mox_files(
            &engine,
            &engine,
            mox_paths,
            &config,
            &config.defaults.type_suffix,
        )
        .await
        .unwrap();
    }

    if let Some(toml) = classifier_toml {
        let path = root.join("classifier.toml");
        write_file(&path, toml);
        let classifier = codegraph_classifier::config::parse_classifier_config(&path).unwrap();
        codegraph::ingest::async_ingest::ingest_composite_ranges(&engine, &classifier)
            .await
            .unwrap();
    }

    if let Some(ddd) = ddd_fixture {
        let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        // A bare name resolves under `tests/fixtures/ddd/` (the golden
        // fixture shape); a path with a directory component is taken
        // verbatim (the dto-boundaries projection fixture lives in its own
        // directory).
        let ddd_path = if ddd.contains('/') {
            base.join(ddd)
        } else {
            base.join("ddd").join(ddd)
        };
        codegraph::ingest::ddd_ingest::ingest_ddd_files(&engine, &engine, &[ddd_path], &config)
            .await
            .unwrap();
    }

    let tera = codegraph::generate::template_engine::create_tera(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("templates"),
    )
    .unwrap();

    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir.parent().unwrap().parent().unwrap();
    let type_contracts_path = workspace_root
        .join("crates")
        .join("codegraph-type-contracts");
    let workflow_path = workspace_root.join("crates").join("codegraph-workflow");

    let registry = codegraph::profile::CapabilityRegistry::new();
    let mut resolved = codegraph::profile::load_and_resolve_profile(
        &workspace_root.join("profiles.toml"),
        "default",
        None,
    )
    .unwrap();
    for section in resolved.sections.values_mut() {
        section.generators.retain(|g| !g.starts_with("grpc_"));
    }
    let plan = codegraph::profile::BuildPlan::from_profile(&resolved, &registry).unwrap();

    let project_config = codegraph::generate::ProjectConfig {
        identity: codegraph::generate::IdentityConfig {
            app_name: "repo-pin".into(),
            domain_types_crate: "domain_types".into(),
            generator_name: "repository-compile-pin".into(),
            ..Default::default()
        },
        paths: codegraph::generate::PathsConfig {
            type_contracts_base: type_contracts_path.to_string_lossy().to_string(),
            codegraph_workflow_base: workflow_path.to_string_lossy().to_string(),
            domain_types_base: "domain-types".into(),
            ..Default::default()
        },
        codegen: codegraph::generate::CodegenConfig {
            types_import_prefix: "codegraph_type_contracts".into(),
            db_statement_functions: statement_fns,
            ..Default::default()
        },
        ..Default::default()
    };

    let report =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            db: &engine,
            config: &config,
            output_dir: &app_dir,
            tera: &tera,
            ui_overrides: &Default::default(),
            ui_domains: &Default::default(),
            schema_base_dir: Path::new(""),
            seed_config: None,
            domain_types_base: Some(&domain_types_dir),
            hooks_base: None,
            ext_points: None,
            integration_manifests: None,
            build_plan: Some(&plan),
            profile_name: "default",
            ifml_frameworks: vec![],
            ifml_components: None,
            ux_rules: None,
            project_config: Some(&project_config),
            emdash_plugins: None,
            domain_config_dir: None,
        })
        .await
        .unwrap();
    assert!(
        !report.has_errors(),
        "generation reported errors: {:#?}",
        report.errors
    );

    (app_dir, domain_types_dir)
}

/// The repository-plane files of one entity module: the trait, the SeaORM
/// impl, and every DTO shim the impl/trait reference (included DTOs when
/// include paths resolved).
const MODULE_FILES: &[&str] = &[
    "repository.rs",
    "repository_impl.rs",
    "dto_response.rs",
    "dto_create.rs",
    "dto_update.rs",
    "dto_included.rs",
];

/// Assemble the scratch cargo workspace: the emitted domain-types crate
/// (whole — its manifest path-deps codegraph-type-contracts) plus an app
/// crate carrying ONLY the repository plane (`src/entity/` for the SeaORM
/// models, the per-module repository/DTO files, `src/api/links.rs` and
/// `src/codelist/` for the enum column surface). Returns the number of
/// entity modules whose `repository_impl.rs` was assembled.
fn assemble_workspace(app_dir: &Path, domain_types_dir: &Path, ws: &Path) -> usize {
    // domain-types: the emitted crate, whole.
    copy_dir_recursive(domain_types_dir, &ws.join("domain-types"));

    // entity models: the SeaORM layer the repository impl drives.
    let entity_src = app_dir.join("src").join("entity");
    assert!(
        entity_src.exists(),
        "the generated tree must carry src/entity/: {:?}",
        app_dir.join("src")
    );
    copy_dir_recursive(&entity_src, &ws.join("app/src/entity"));

    // app-side codelist (enum column surface), when emitted.
    let codelist_src = app_dir.join("src").join("codelist");
    let has_codelist = codelist_src.exists();
    if has_codelist {
        copy_dir_recursive(&codelist_src, &ws.join("app/src/codelist"));
    }

    // api::links + api::meta — the DTO shim surface.
    let links = app_dir.join("src/api/links.rs");
    assert!(
        links.exists(),
        "the generated tree must carry src/api/links.rs"
    );
    copy_file(&links, &ws.join("app/src/api/links.rs"));
    let meta = app_dir.join("src/api/meta.rs");
    assert!(
        meta.exists(),
        "the generated tree must carry src/api/meta.rs"
    );
    copy_file(&meta, &ws.join("app/src/api/meta.rs"));

    // Per-entity module files, walked dynamically so the pin never
    // hardcodes fixture module names. Modules nest under `pub mod domain`
    // — the emitted imports use `crate::domain::...`.
    let mut impls = 0usize;
    let mut lib = String::from("pub mod api {\n    pub mod links;\n    pub mod meta;\n}\n");
    if has_codelist {
        lib.push_str("pub mod codelist;\n");
    }
    lib.push_str("pub mod entity;\npub mod domain {\n");
    let domain_root = app_dir.join("src").join("domain");
    for domain_entry in fs::read_dir(&domain_root).unwrap() {
        let domain_entry = domain_entry.unwrap();
        if !domain_entry.path().is_dir() {
            continue;
        }
        let domain = domain_entry.file_name().to_string_lossy().to_string();
        let mut domain_mod = format!("pub mod {domain} {{\n");
        let mut has_any = false;
        for module_entry in fs::read_dir(domain_entry.path()).unwrap() {
            let module_entry = module_entry.unwrap();
            if !module_entry.path().is_dir() {
                continue;
            }
            let module = module_entry.file_name().to_string_lossy().to_string();
            let mut module_mod = format!("    pub mod {module} {{\n");
            let mut copied = 0usize;
            for file in MODULE_FILES {
                let src = module_entry.path().join(file);
                if src.exists() {
                    copy_file(
                        &src,
                        &ws.join("app/src/domain")
                            .join(&domain)
                            .join(&module)
                            .join(file),
                    );
                    module_mod.push_str(&format!(
                        "        pub mod {};\n",
                        file.strip_suffix(".rs").unwrap()
                    ));
                    copied += 1;
                }
            }
            if copied > 0 {
                module_mod.push_str("    }\n");
                domain_mod.push_str(&module_mod);
                has_any = true;
                if module_entry.path().join("repository_impl.rs").exists() {
                    impls += 1;
                }
            }
        }
        domain_mod.push_str("}\n");
        if has_any {
            lib.push_str(&domain_mod);
        }
    }
    lib.push_str("}\n");
    assert!(
        impls > 0,
        "the generated tree must carry at least one repository_impl.rs"
    );
    write_file(&ws.join("app/src/lib.rs"), &lib);

    write_file(
        &ws.join("app/Cargo.toml"),
        r#"[package]
name = "repository-pin-app"
version = "0.1.0"
edition = "2021"
publish = false

[lib]
name = "repository_pin_app"
path = "src/lib.rs"

[dependencies]
async-trait = "0.1"
chrono = { version = "0.4", features = ["serde"] }
domain-types = { path = "../domain-types" }
rust_decimal = { version = "1", features = ["serde-with-str"] }
sea-orm = { version = "2", features = ["sqlx-postgres", "runtime-tokio-rustls"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tracing = "0.1"
utoipa = { version = "6", features = ["chrono", "uuid", "decimal"] }
uuid = { version = "1", features = ["v4", "serde"] }
"#,
    );

    impls
}

fn cargo_check(ws: &Path) {
    let out = Command::new("cargo")
        .arg("check")
        .arg("--manifest-path")
        .arg(ws.join("app/Cargo.toml"))
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TARGET_DIR", pin_target_dir())
        .output()
        .expect("cargo check must run");
    assert!(
        out.status.success(),
        "the repository plane must compile in isolation:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

/// Mandate (issue #551): the SeaORM repository impl compiles in isolation
/// over the JSON-schema fixture — structured fields (child tables),
/// config-declared children, and include paths included.
#[tokio::test]
async fn seaorm_repository_impl_compiles_in_isolation() {
    let (app_dir, domain_types_dir) = generate_tree("base", None, true, None, None).await;
    let ws = tree_root("base").join("ws");
    let impls = assemble_workspace(&app_dir, &domain_types_dir, &ws);
    assert!(
        impls >= 2,
        "the fixtures must emit at least two repository impls, got {impls}"
    );
    cargo_check(&ws);
}

/// Junction variant: a refers-array (junction table) exercises the
/// junction branches of the emitter.
#[tokio::test]
async fn seaorm_repository_impl_with_junction_compiles() {
    // The mox fixture lives OUTSIDE the materialization root —
    // `generate_tree` wipes that root at the start of every run.
    let mox_root = std::env::temp_dir().join("repository-pin-trio");
    write_file(&mox_root.join("model.mox"), TRIO_MOX);
    let (app_dir, domain_types_dir) = generate_tree(
        "junction",
        None,
        true,
        Some(&[mox_root.join("model.mox")]),
        None,
    )
    .await;

    let impl_path = app_dir.join("src/domain/recruiting/review/repository_impl.rs");
    assert!(
        impl_path.exists(),
        "the junction fixture must emit the review repository impl:\n{:?}",
        app_dir.join("src/domain")
    );
    let junction = fs::read_to_string(&impl_path).unwrap();
    assert!(
        junction.contains("shelves"),
        "the junction branch must appear in the emitted impl:\n{junction}"
    );

    let ws = tree_root("junction").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    cargo_check(&ws);
}

/// Collection-set fixture (issue #664): every distinct collection shape the
/// repository writes — a primitive set (`BTreeSet` DTO ↔ `Vec` column), a
/// unique list (ordered dedupe on write), a codelist set (a `BTreeSet` of
/// ordered child rows) and a refers set (junction, `ON CONFLICT DO NOTHING`)
/// — beside plain lists of each. `Unit` puts a vocabulary through the same
/// plane: required, optional and many-valued (issue #1047).
const SETS_MOX: &str = r#"
package catalog

enum Color {
    Red as "red" = 0
    Green as "green" = 1
}

class CategoryType {
    String label
}

class ProductType {
    String name
    String[] tags { set }
    String[] aliases { unique }
    String[] notes
    int[1..*] ratings { set }
    Color[] palette { set }
    refers CategoryType[] categories { set }
    refers CategoryType[] related
    Unit unit
    Unit[0..1] packUnit
    Unit[] soldIn
}

vocabulary Unit from "ucum:units" {
    version "2024-01-01"
    key code
}
"#;

/// The `Unit` vocabulary's vendored snapshot (issue #1047).
const UNITS_SNAPSHOT: &str = r#"{
  "vocabulary": "ucum:units",
  "version": "2024-01-01",
  "entries": [ { "code": "kg" }, { "code": "m/s" }, { "code": "1" } ]
}"#;

const SETS_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.catalog]
label = "Catalog"
schema_dir = "catalog"
postgres_schema = "catalog"
"#;

/// Collection-set variant (issue #664): the set-aware create/update/read
/// emission — collect into and out of `BTreeSet`, the ordered dedupe, the
/// `ON CONFLICT` links — `cargo check`s against the emitted DTOs.
#[tokio::test]
async fn collection_set_repository_plane_compiles() {
    let mox_root = std::env::temp_dir().join(format!("repository-pin-sets-{}", std::process::id()));
    write_file(&mox_root.join("model.mox"), SETS_MOX);
    write_file(
        &mox_root.join("vocab/ucum-units@2024-01-01.json"),
        UNITS_SNAPSHOT,
    );
    let (app_dir, domain_types_dir) = generate_tree(
        "sets",
        Some(SETS_DOMAINS_TOML),
        false,
        Some(&[mox_root.join("model.mox")]),
        None,
    )
    .await;
    let impl_src =
        fs::read_to_string(app_dir.join("src/domain/catalog/product/repository_impl.rs")).unwrap();
    assert!(
        impl_src.contains("ON CONFLICT (product_id, category_id) DO NOTHING")
            && impl_src.contains("v.into_iter().collect()"),
        "the set-aware branches must appear in the emitted impl:\n{impl_src}"
    );
    let ws = tree_root("sets").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    cargo_check(&ws);
}

/// Mixed-shape variant (issue #459): the TRIO's recruiting plane AND the
/// unformatted-datatype `staff` plane (TEXT datatype field beside a scalar
/// refers FK and a refers[] junction) materialize together and the
/// assembled workspace `cargo check`s green — no E0308 in the mixed shape.
#[tokio::test]
async fn mixed_datatype_repository_plane_compiles() {
    let trio_root = std::env::temp_dir().join("repository-pin-mixed-trio");
    write_file(&trio_root.join("model.mox"), TRIO_MOX);
    let mixed_root = std::env::temp_dir().join("repository-pin-mixed");
    write_file(&mixed_root.join("model.mox"), MIXED_MOX);
    let (app_dir, domain_types_dir) = generate_tree(
        "mixed",
        Some(MIXED_DOMAINS_TOML),
        false,
        Some(&[trio_root.join("model.mox"), mixed_root.join("model.mox")]),
        None,
    )
    .await;

    let impl_path = app_dir.join("src/domain/staff/crew/repository_impl.rs");
    assert!(
        impl_path.exists(),
        "the mixed fixture must emit the crew repository impl:\n{:?}",
        app_dir.join("src/domain")
    );
    let impl_src = fs::read_to_string(&impl_path).unwrap();
    // The scalar refers FK hydrates as a uuid column …
    assert!(
        impl_src.contains("duty_id: row.duty_id,"),
        "the scalar refers FK must keep the plain uuid assignment:\n{impl_src}"
    );
    // … while the junction branch stays present beside it.
    assert!(
        impl_src.contains("duties"),
        "the junction branch must appear in the emitted impl:\n{impl_src}"
    );

    let ws = tree_root("mixed").join("ws");
    let impls = assemble_workspace(&app_dir, &domain_types_dir, &ws);
    assert!(
        impls >= 4,
        "both fixtures must emit their repository impls, got {impls}"
    );
    cargo_check(&ws);
}

/// Append-only lineage fixture (issue #284 slice B part 2): a snapshot
/// entity whose effective operations exclude update/delete (append-only
/// inferred), a scalar `refers` root scope, and a contained value-object
/// child — so `create_successor` shares the create body (child inserts
/// included), and `successors_of` / `latest_for_root` / `as_of` read
/// through the shared row tail.
const LINEAGE_MOX: &str = r#"
package ledger

/// The account a ledger snapshot belongs to.
class AccountType {
    String name
}

/// One note on a snapshot (a contained value object).
class NoteType {
    String text
}

/// An append-only ledger snapshot.
class SnapshotType {
    String label
    Int [0..1] amount
    refers AccountType [1..1] account
    contains NoteType[] notes
}
"#;

const LINEAGE_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.ledger]
label = "Ledger"
schema_dir = "ledger"
postgres_schema = "ledger"

[domains.ledger.entity_config.SnapshotType]
operations = ["create", "read", "list"]
"#;

/// Append-only lineage variant (issue #284): the trait, the SeaORM impl
/// (`create_successor` + the lineage reads) and the entity model's
/// `predecessor_id` column compile together.
#[tokio::test]
async fn append_only_lineage_plane_compiles() {
    let root = std::env::temp_dir().join("repository-pin-lineage");
    write_file(&root.join("model.mox"), LINEAGE_MOX);
    let (app_dir, domain_types_dir) = generate_tree(
        "lineage",
        Some(LINEAGE_DOMAINS_TOML),
        false,
        Some(&[root.join("model.mox")]),
        None,
    )
    .await;

    let impl_src =
        fs::read_to_string(app_dir.join("src/domain/ledger/snapshot/repository_impl.rs"))
            .expect("snapshot repository impl");
    for needle in [
        "async fn create_successor(",
        "predecessor_id: Set(Some(predecessor_id)),",
        "async fn successors_of(",
        "Column::AccountId.eq(account_id)",
        "async fn as_of(",
    ] {
        assert!(
            impl_src.contains(needle),
            "impl lacks {needle}:\n{impl_src}"
        );
    }
    let trait_src = fs::read_to_string(app_dir.join("src/domain/ledger/snapshot/repository.rs"))
        .expect("snapshot repository trait");
    assert!(
        trait_src.contains("async fn latest_for_root("),
        "{trait_src}"
    );
    // The mutable account carries no lineage surface.
    let account = fs::read_to_string(app_dir.join("src/domain/ledger/account/repository.rs"))
        .expect("account repository trait");
    assert!(!account.contains("create_successor"), "{account}");

    let ws = tree_root("lineage").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    cargo_check(&ws);
}

/// Design-finders variant (issue #449): the `.ddd` design's finders emit
/// trait methods + SeaORM impl blocks (EXISTS subqueries, `eq_arg`
/// binding) — compile them too. Since DD9 (issue #659) the same fixture
/// carries `query`-carrying operations, so the parameterized query plane
/// (Condition builder, ORDER BY, page window) is under the same pin.
#[tokio::test]
async fn design_finder_emission_compiles() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd");
    let (app_dir, domain_types_dir) = generate_tree(
        "finders",
        Some(LIBRARY_DOMAINS_TOML),
        false,
        Some(&[fixture_dir.join("library.mox")]),
        Some("library.ddd"),
    )
    .await;

    // Select the finder-bearing impl BY NAME. The pin used to take the first
    // `read_dir` entry, whose order is filesystem-dependent (ext4 htree order
    // is seeded per filesystem): wherever `chapter/` came first it read the
    // impl of a design with NO repository — by the #449 contract an EMPTY
    // op set, so an impl with no methods — and failed on a healthy emitter.
    let movie_impl =
        fs::read_to_string(app_dir.join("src/domain/library/movie/repository_impl.rs"))
            .expect("movie's repository impl");
    // `Movie findByTitle(String title)` is a declared (equality) design
    // finder — not the `findById` builtin, which every repository carries.
    assert!(
        movie_impl.contains("async fn find_by_title("),
        "the design finders must lower into the SeaORM impl:\n{movie_impl}"
    );
    // The repository-less designs emit the documented empty impl (the #449
    // EMPTY op set) — the shape the old order-dependent pick tripped on.
    let chapter_impl =
        fs::read_to_string(app_dir.join("src/domain/library/chapter/repository_impl.rs"))
            .expect("chapter's repository impl");
    assert!(
        !chapter_impl.contains("async fn "),
        "a design without a repository maps to an EMPTY op set:\n{chapter_impl}"
    );

    // DD9: the library design's query operations emit onto the same impl —
    // a parameterized Condition, the sort keys, and the bounded page.
    assert!(
        movie_impl.contains("async fn recent_by_genre("),
        "the declared query lowers onto the impl:\n{movie_impl}"
    );
    assert!(
        movie_impl.contains("let page_size = limit.or(Some(20u64))"),
        "the declared page becomes the bounded window:\n{movie_impl}"
    );
    assert!(
        movie_impl.contains("order_by_asc(crate::entity::library_movie::Column::Id)"),
        "the identity tiebreaker is emitted:\n{movie_impl}"
    );
    assert!(
        movie_impl.contains("async fn find_by_title("),
        "the equality finder path is retained for query-less ops:\n{movie_impl}"
    );

    let ws = tree_root("finders").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    cargo_check(&ws);
}

/// Media-plane variant (issue #719, the #707 shape): a `[media]` through-app
/// domain whose entity carries a contained media reference. The repository
/// plane must compile WITH the #707 exclusions in place — the media child
/// struct never exists on the request DTO pair (the through-app upload
/// handler is the reference's only writer), the response DTO keeps the
/// member, and the repository's child insert/replace loops skip the media
/// child table (`assets.asset_photo`) while the read path still hydrates it.
///
/// Native only, deliberately: the repository plane is SeaORM and does not
/// link wasm32 (the cornucopia/wasm coverage rides
/// `worker_wasm_compile_tests`), and the route module the upload handler
/// writes through is `media_compile_tests`' pin — this pin covers the
/// planes #707 actually rewrote: the DTO pair and the repository impl.
#[tokio::test]
async fn media_repository_plane_compiles() {
    // The mox fixture lives OUTSIDE the materialization root —
    // `generate_tree` wipes that root at the start of every run. The root is
    // pid-suffixed (unlike the pre-existing legs' shared roots): two
    // checkouts building this pin concurrently must not cross-contaminate
    // the fixture input, which `write_file` overwrites in place.
    let mox_root =
        std::env::temp_dir().join(format!("repository-pin-media-{}", std::process::id()));
    write_file(&mox_root.join("model.mox"), MEDIA_MOX);
    let (app_dir, domain_types_dir) = generate_tree(
        "media",
        Some(MEDIA_DOMAINS_TOML),
        false,
        Some(&[mox_root.join("model.mox")]),
        None,
    )
    .await;

    // ── Presence guards (fail BEFORE cargo check — template drift must be
    //    named, not buried in a compile error). ──
    let impl_path = app_dir.join("src/domain/assets/asset/repository_impl.rs");
    assert!(
        impl_path.exists(),
        "the media fixture must emit the asset repository impl:\n{:?}",
        app_dir.join("src/domain")
    );
    let impl_src = fs::read_to_string(&impl_path).unwrap();
    // Issue #707: the media child is WRITE-excluded — no child INSERT and
    // no delete-and-replace may reference the media child table.
    assert!(
        !impl_src.contains("INSERT INTO assets.asset_photo"),
        "the repository must never write the media child (the upload route \
         owns the row):\n{impl_src}"
    );
    assert!(
        !impl_src.contains("DELETE FROM assets.asset_photo"),
        "the update path must not delete-and-replace the media child:\n{impl_src}"
    );
    // … but READ-included: the fetch still hydrates the reference.
    assert!(
        impl_src.contains("asset_photo"),
        "the read path must keep hydrating the media child:\n{impl_src}"
    );

    // The DTO pair lives in the domain-types crate (single source of truth;
    // the app-side files are re-export shims). Request DTOs omit the
    // reference entirely; the response DTO keeps the member + struct.
    let dt_root = domain_types_dir.join("src").join("assets").join("asset");
    let create =
        fs::read_to_string(dt_root.join("dto_create.rs")).expect("domain-types dto_create");
    let update =
        fs::read_to_string(dt_root.join("dto_update.rs")).expect("domain-types dto_update");
    let response =
        fs::read_to_string(dt_root.join("dto_response.rs")).expect("domain-types dto_response");
    for (name, src) in [("create", &create), ("update", &update)] {
        assert!(
            !src.contains("AssetMediaReference"),
            "the {name} request DTO must omit the media reference (neither the \
             member nor the child struct may exist):\n{src}"
        );
    }
    assert!(
        response.contains("pub photo: Option<AssetMediaReferenceResponse>"),
        "the response DTO must keep the media reference member:\n{response}"
    );

    let ws = tree_root("media").join("ws");
    let impls = assemble_workspace(&app_dir, &domain_types_dir, &ws);
    assert!(
        impls >= 1,
        "the media fixture must emit at least one repository impl, got {impls}"
    );
    cargo_check(&ws);
}

/// Projection-finder variant (issue #768): a declared finder whose return
/// slot is a projection boundary emits trait + impl methods returning the
/// read model, constructed through the boundary's `from_row`. The scratch
/// workspace carries the whole domain-types crate (the boundary module
/// lives there) and the app response module re-exports the type — the pin
/// proves the whole chain compiles on BOTH the single and `Vec` shapes.
#[tokio::test]
async fn projection_finder_emission_compiles() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/dto_boundaries");
    let (app_dir, _domain_types) = generate_tree(
        "projection-finders",
        Some(LIBRARY_DOMAINS_TOML),
        false,
        Some(&[fixture.join("dto_boundaries.mox")]),
        Some("dto_boundaries/dto_boundaries.ddd"),
    )
    .await;

    let book_impl = fs::read_to_string(app_dir.join("src/domain/library/book/repository_impl.rs"))
        .expect("book's repository impl");
    assert!(
        book_impl.contains("-> Result<Option<BookSummary>,"),
        "the single projection finder must return the read model:\n{book_impl}"
    );
    assert!(
        book_impl.contains("-> Result<Vec<BookSummary>,"),
        "the many projection finder must return the read model:\n{book_impl}"
    );
    assert!(
        book_impl.contains("BookSummary::from_row"),
        "the impl must construct through the boundary's from_row:\n{book_impl}"
    );
    let book_response = fs::read_to_string(app_dir.join("src/domain/library/book/dto_response.rs"))
        .expect("book's app response module");
    assert!(
        book_response.contains("pub use domain_types::dto::catalog::BookSummary;"),
        "the response module must re-export the projection type:\n{book_response}"
    );

    let ws = tree_root("projection-finders").join("ws");
    assemble_workspace(&app_dir, &_domain_types, &ws);
    cargo_check(&ws);
}

/// Dot-include variant (issue #789): the worker→deployment→position shape
/// emits the combined intermediate+leaf fetch, whose INTERMEDIATE must be
/// addressed through the SOURCE's FK (load the source row by PK, read its
/// FK, load the intermediate by that value) — never by the source's PK,
/// which answered empty on every dot include. The presence guards name the
/// addressing shape BEFORE cargo check (template drift must be named, not
/// buried in a compile error); the scratch crate then proves the whole
/// plane — trait, impl, DTO shims, combined response — compiles.
///
/// Native only, like every leg here: the repository plane is SeaORM.
#[tokio::test]
async fn dot_include_fetch_compiles() {
    // The mox fixture lives OUTSIDE the materialization root —
    // `generate_tree` wipes that root at the start of every run — and is
    // pid-suffixed so concurrent checkouts building the pin cannot
    // cross-contaminate the fixture input (the media leg's precedent).
    let mox_root = std::env::temp_dir().join(format!("repository-pin-dot-{}", std::process::id()));
    write_file(&mox_root.join("model.mox"), DOT_MOX);
    let (app_dir, domain_types_dir) = generate_tree(
        "dot-include",
        Some(DOT_DOMAINS_TOML),
        false,
        Some(&[mox_root.join("model.mox")]),
        None,
    )
    .await;

    // ── Presence guards (fail BEFORE cargo check) ──
    let impl_path = app_dir.join("src/domain/staff/worker/repository_impl.rs");
    assert!(
        impl_path.exists(),
        "the dot fixture must emit the worker repository impl:\n{:?}",
        app_dir.join("src/domain")
    );
    let impl_src = fs::read_to_string(&impl_path).unwrap();
    assert!(
        impl_src.contains("async fn fetch_deployment_position_for_worker("),
        "the dot fetch method must be emitted for the allowed path:\n{impl_src}"
    );
    // The #789 fix: the SOURCE row loads by its own PK first.
    assert!(
        impl_src.contains("let source = crate::entity::staff_worker::Entity::find()"),
        "the dot fetch must load the source row by its own PK:\n{impl_src}"
    );
    // …read the source's FK to the intermediate…
    assert!(
        impl_src.contains("source.deployment_id"),
        "the source's FK to the intermediate must be read:\n{impl_src}"
    );
    // …and address the intermediate by that FK value.
    assert!(
        impl_src.contains("crate::entity::staff_deployment::Column::Id.eq(fk_value)"),
        "the intermediate must load by the source's FK value:\n{impl_src}"
    );
    assert!(
        !impl_src.contains("staff_deployment::Column::Id.eq(source_id)"),
        "the intermediate must not be addressed by the source's PK (the \
         #789 defect — every dot include answered empty):\n{impl_src}"
    );

    let ws = tree_root("dot-include").join("ws");
    let impls = assemble_workspace(&app_dir, &domain_types_dir, &ws);
    assert!(
        impls >= 1,
        "the dot fixture must emit at least one repository impl, got {impls}"
    );
    cargo_check(&ws);
}

/// Single-valued child fixture (issue #852): a `contains VO[0..1]` child
/// that itself contains a single grandchild, beside a collection child — the
/// update's parent-row lock, the DELETE + INSERT replace and the nested
/// grandchild insert must compile together.
const SINGLE_CHILD_MOX: &str = r#"
package crm

/// A postal code (the grandchild value object).
class PostcodeType {
    String code
}

/// One address (a single-valued contained value object).
class AddressType {
    String street
    contains PostcodeType [0..1] postcode
}

/// One note (a contained collection).
class MemoType {
    String text
}

/// A customer.
class CustomerType {
    String name
    contains AddressType [0..1] address
    contains MemoType[] memos
}
"#;

const SINGLE_CHILD_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.crm]
label = "CRM"
schema_dir = "crm"
postgres_schema = "crm"
"#;

/// Issue #852: the SeaORM update serializes the single-valued child replace
/// on the parent row (`FOR UPDATE` before the child DELETE) — compile it.
#[tokio::test]
async fn single_child_replace_lock_compiles() {
    let root = std::env::temp_dir().join("repository-pin-single-child");
    write_file(&root.join("model.mox"), SINGLE_CHILD_MOX);
    let (app_dir, domain_types_dir) = generate_tree(
        "single-child",
        Some(SINGLE_CHILD_DOMAINS_TOML),
        false,
        Some(&[root.join("model.mox")]),
        None,
    )
    .await;

    let impl_src = fs::read_to_string(app_dir.join("src/domain/crm/customer/repository_impl.rs"))
        .expect("customer repository impl");
    let lock = impl_src
        .find("SELECT id FROM crm.customer WHERE id = $1 FOR UPDATE")
        .unwrap_or_else(|| panic!("update lacks the parent-row lock:\n{impl_src}"));
    let replace = impl_src
        .find("DELETE FROM crm.customer_address WHERE")
        .unwrap_or_else(|| panic!("update lacks the address replace:\n{impl_src}"));
    assert!(
        lock < replace,
        "the lock must precede the replace:\n{impl_src}"
    );
    assert!(impl_src.contains("cmd.address.is_some()"), "{impl_src}");
    assert!(!impl_src.contains("cmd.memos.is_some()"), "{impl_src}");

    let ws = tree_root("single-child").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    cargo_check(&ws);
}

/// Composite ranges (issues #1051–#1053): `classifier.toml` collapses
/// `validFrom`/`validTo` into one `DATERANGE` column, the DTOs keep the two
/// modeled fields, and the repository converts between them through the
/// generated `pg_range` codec — create (the codec literal), update (the
/// partial rebuild), every read (the split), and an include of the ranged
/// target. All of it must compile.
#[tokio::test]
async fn composite_range_repository_plane_compiles() {
    const RANGE_MOX: &str = r#"
package staff

class EmploymentType {
    String title
    date validFrom
    date[0..1] validTo
    contains AssignmentType[] assignments
}

class AssignmentType {
    String role
    date startsOn
    date[0..1] endsOn
}

class WorkerType {
    String name
    refers EmploymentType[0..1] employment
}
"#;
    const RANGE_DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.staff]
label = "Staff"
schema_dir = "staff"
postgres_schema = "staff"

[domains.staff.entity_config.WorkerType]
allow_include = ["employment"]
"#;
    const RANGE_CLASSIFIER: &str = r#"
[[composite_ranges]]
schema = "EmploymentType"
start = "validFrom"
end = "validTo"
column = "effective_period"
postgres = "DATERANGE"
rust = "DateRange"

[[composite_ranges]]
schema = "AssignmentType"
start = "startsOn"
end = "endsOn"
column = "assignment_period"
postgres = "DATERANGE"
rust = "DateRange"
"#;
    let mox_root =
        std::env::temp_dir().join(format!("repository-pin-range-{}", std::process::id()));
    write_file(&mox_root.join("model.mox"), RANGE_MOX);
    let (app_dir, domain_types_dir) = generate_tree_with_ranges(
        "range",
        Some(RANGE_DOMAINS),
        false,
        Some(&[mox_root.join("model.mox")]),
        None,
        Some(RANGE_CLASSIFIER),
    )
    .await;

    let employment = app_dir.join("src/domain/staff/employment/repository_impl.rs");
    let impl_src = fs::read_to_string(&employment).unwrap();
    for needle in [
        "pg_range::write::<chrono::NaiveDate>(Some(cmd.valid_from), cmd.valid_to)?",
        "$2::daterange",
        "valid_from: pg_range::start::<chrono::NaiveDate>(row.effective_period.as_deref())?.unwrap_or_default(),",
        "valid_to: pg_range::end::<chrono::NaiveDate>(row.effective_period.as_deref())?,",
        // Issue #1056: the optional end is clearable — `null` opens the range.
        "daterange(COALESCE(${}::date, lower(effective_period)), CASE WHEN ${}::boolean THEN ${}::date ELSE upper(effective_period) END, '[)')",
        "if let (Some(s), Some(Some(e))) = (&cmd.valid_from, &cmd.valid_to) {",
        "values.push(sea_orm::Value::from(cmd.valid_to.is_some()));",
        "values.push(sea_orm::Value::from(cmd.valid_to.clone().flatten()));",
        "use domain_types::pg_range;",
    ] {
        assert!(impl_src.contains(needle), "missing `{needle}`:\n{impl_src}");
    }
    // A contained value object's range (child table): typed bounds too.
    for needle in [
        "sea_orm::Value::String(Some(pg_range::write::<chrono::NaiveDate>(Some(item.starts_on), item.ends_on)?))",
        "assignment_period::text AS assignment_period",
        "starts_on: pg_range::start::<chrono::NaiveDate>(Option::<String>::try_get_by(child_row, \"assignment_period\")",
    ] {
        assert!(impl_src.contains(needle), "missing `{needle}`:\n{impl_src}");
    }
    let create_dto =
        fs::read_to_string(domain_types_dir.join("src/staff/employment/dto_create.rs")).unwrap();
    assert!(
        create_dto.contains("pub starts_on: chrono::NaiveDate,")
            && create_dto.contains("pub ends_on: Option<chrono::NaiveDate>,")
            && !create_dto.contains("assignment_period"),
        "the child row DTO keeps the modeled bounds:\n{create_dto}"
    );
    assert!(
        create_dto.contains("pub valid_from: chrono::NaiveDate,")
            && create_dto.contains("pub valid_to: Option<chrono::NaiveDate>,"),
        "the create DTO keeps the modeled bounds:\n{create_dto}"
    );
    let worker =
        fs::read_to_string(app_dir.join("src/domain/staff/worker/repository_impl.rs")).unwrap();
    assert!(
        worker.contains("pg_range::start::<chrono::NaiveDate>")
            && worker.contains("use domain_types::pg_range;"),
        "the include of the ranged target splits its range too:\n{worker}"
    );

    let ws = tree_root("range").join("ws");
    let impls = assemble_workspace(&app_dir, &domain_types_dir, &ws);
    assert!(
        impls >= 2,
        "both entities carry a repository impl, got {impls}"
    );
    cargo_check(&ws);
    let _ = fs::remove_dir_all(&mox_root);
}

/// Issue #1049 (the #551 pin): the `.ddd` persistence lifecycle's marker
/// kinds lower into a SeaORM repository plane that COMPILES — a timestamp
/// marker on a modeled `date` feature (`date_naive()` write), a boolean
/// marker, a status marker over a codelist column, and a hard-deleting
/// entity (`delete_by_id`). The DTO pair omits the timestamp/boolean
/// markers (only the delete writes them).
#[tokio::test]
async fn ddd_lifecycle_repository_plane_compiles() {
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ddd_lifecycle");
    let config = fs::read_to_string(fixture_dir.join("domains.toml")).unwrap();
    let (app_dir, domain_types_dir) = generate_tree(
        "ddd-lifecycle",
        Some(&config),
        false,
        Some(&[fixture_dir.join("shop.mox")]),
        Some("ddd_lifecycle/shop.ddd"),
    )
    .await;

    let impl_of = |module: &str| {
        fs::read_to_string(app_dir.join(format!("src/domain/shop/{module}/repository_impl.rs")))
            .unwrap_or_else(|e| panic!("{module} repository impl: {e}"))
    };
    let order = impl_of("order");
    assert!(
        order.contains(
            "active.deleted_at = sea_orm::ActiveValue::Set(Some(chrono::Utc::now().date_naive()));"
        ),
        "a modeled `date` marker is set to today:\n{order}"
    );
    let note = impl_of("note");
    assert!(
        note.contains("active.is_archived = sea_orm::ActiveValue::Set(true);"),
        "{note}"
    );
    assert!(note.contains("Column::IsArchived.eq(false)"), "{note}");
    let invoice = impl_of("invoice");
    assert!(
        invoice.contains("active.status = sea_orm::ActiveValue::Set(\"Archived\".to_string());"),
        "{invoice}"
    );
    assert!(
        invoice.contains("Column::Status.ne(\"Archived\")"),
        "{invoice}"
    );
    let session = impl_of("session");
    assert!(
        session.contains("Entity::delete_by_id(id)"),
        "a hard lifecycle deletes:\n{session}"
    );
    assert!(!session.contains("include_deleted"), "{session}");

    let create = fs::read_to_string(domain_types_dir.join("src/shop/note/dto_create.rs")).unwrap();
    assert!(
        !create.contains("is_archived"),
        "the boolean marker leaves the create DTO:\n{create}"
    );

    // Slice B: restore/purge exist where a scoped capability names the
    // class (`RestoreOrder` / `PurgeOrder` / `RestoreInvoice` in the inline
    // policy) — trait and impl together, so the scratch crate proves the
    // impl satisfies the trait.
    assert!(order.contains("async fn restore("), "{order}");
    assert!(order.contains("async fn purge("), "{order}");
    assert!(
        order.contains("active.deleted_at = sea_orm::ActiveValue::Set(None);"),
        "{order}"
    );
    assert!(invoice.contains("        state: String,"), "{invoice}");
    assert!(
        invoice.contains("active.status = sea_orm::ActiveValue::Set(state);"),
        "{invoice}"
    );
    assert!(!invoice.contains("async fn purge("), "{invoice}");
    assert!(!note.contains("async fn restore("), "{note}");

    let ws = tree_root("ddd-lifecycle").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    cargo_check(&ws);
}

/// The SeaORM one-statement reads (issue #1091 slice 4): with
/// `db_statement_functions` the SeaORM repository calls the generated
/// statement functions through `crate::uow::FnConn` and decodes their JSON
/// with the cornucopia hydration. The model carries a nested child level, a
/// junction, a full-text search entity and a child-role entity, so every
/// one-statement read (GET, scoped GET, list, search) is emitted; the plane
/// compiles with the lazy unit of work beside it.
#[tokio::test]
async fn statement_function_repository_plane_compiles() {
    // The model lives outside the tree root, which generation clears.
    let model_dir = tree_root("statement_fns_model");
    fs::create_dir_all(&model_dir).unwrap();
    let mox = model_dir.join("time.mox");
    write_file(&mox, STATEMENT_FNS_MOX);
    let (app_dir, domain_types_dir) = generate_tree_full(
        "statement_fns",
        Some(STATEMENT_FNS_DOMAINS_TOML),
        false,
        Some(&[mox]),
        None,
        None,
        true,
    )
    .await;
    let timecard =
        fs::read_to_string(app_dir.join("src/domain/time/timecard/repository_impl.rs")).unwrap();
    for method in [
        "find_aggregate_by_id(",
        "list_aggregate(",
        "search_aggregate(",
        "update_aggregate(",
        "update_aggregate_with_previous(",
        "fn timecard_update_patch(",
    ] {
        assert!(
            timecard.contains(method),
            "the timecard impl must carry `{method}`"
        );
    }
    let note = fs::read_to_string(app_dir.join("src/domain/time/timecard_note/repository_impl.rs"))
        .unwrap();
    assert!(note.contains("find_aggregate_by_id_scoped("));
    let ws = tree_root("statement_fns").join("ws");
    assemble_workspace(&app_dir, &domain_types_dir, &ws);
    copy_file(&app_dir.join("src/uow.rs"), &ws.join("app/src/uow.rs"));
    let lib = fs::read_to_string(ws.join("app/src/lib.rs")).unwrap();
    write_file(&ws.join("app/src/lib.rs"), &format!("pub mod uow;\n{lib}"));
    let manifest = fs::read_to_string(ws.join("app/Cargo.toml")).unwrap();
    write_file(
        &ws.join("app/Cargo.toml"),
        &format!("{manifest}tokio = {{ version = \"1\", features = [\"sync\"] }}\n"),
    );
    cargo_check(&ws);
}

/// The statement-count gate's model (`statement_count_runtime_tests`).
const STATEMENT_FNS_MOX: &str = r#"
package time

class ProjectType {
    String name
}

class TimecardType {
    String label
    String[0..1] memo
    refers ProjectType[0..*] projects
    contains TimecardItemType[0..*] items
}

class TimecardItemType {
    String note
    contains TimecardAllowanceType[0..*] allowances
}

class TimecardAllowanceType {
    String code
}

class TimecardNoteType {
    refers TimecardType timecard
    String body
}
"#;

const STATEMENT_FNS_DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.time]
label = "Time"
schema_dir = "time"
postgres_schema = "time"

[domains.time.entity_config.TimecardType]
role = "root"
filter_fields = ["label"]

[domains.time.entity_config.TimecardType.search]
fts_columns = ["label"]

[domains.time.entity_config.TimecardNoteType]
role = "child"
parent = "TimecardType"
parent_ref = "timecard_id"
path_segment = "notes"

[domains.time.entity_config.ProjectType]
role = "root"
"#;
