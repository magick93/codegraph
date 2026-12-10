//! Compile pin for the media plane (issue #625 PR-B/PR-C — the #551 policy:
//! every generator that emits Rust ships a test that COMPILES its output).
//!
//! The emitted `src/media/{mod,noop,http,session,supabase|r2}.rs` must
//! compile in a scratch crate carrying ONLY the plane's dependency set.
//! Provider purity is enforced here structurally:
//!
//! - **native leg**: the plane (trait + noop + native transport + session +
//!   adapter) compiles with `async-trait` + `thiserror` + `serde_json`
//!   (supabase response parsing) + `hmac`/`sha2`/`hex` (SigV4) +
//!   `sea-orm`/`uuid` (issue #690: `session.rs` is declared natively by
//!   `mod.rs` and carries the #169 bundle + parent lookup) — and `reqwest`
//!   is needed ONLY by the cfg-gated `http.rs` native module.
//! - **wasm32 leg** (issue #632): the SAME plane compiles for
//!   `wasm32-unknown-unknown` with NO reqwest at all — the `http` module
//!   cfg-folds to empty and adapters speak the `MediaHttp` seam. The
//!   `session` module is `#[cfg(not(target_arch = "wasm32"))]`, so this leg
//!   deliberately carries NO sea-orm: that is the claim being pinned.
//! - **SigV4 known-answer vector**: the R2 adapter's signing core is
//!   extracted VERBATIM into a scratch binary and EXECUTED against the
//!   AWS-published S3 GET example (the #518 event-signature precedent) —
//!   string pins cannot prove a signature algorithm.
//! - **route-handler leg** (issue #683 part b): `templates/api/
//!   media_route.tera` — the plane where #686's three defects lived
//!   (missing `sea_orm::ConnectionTrait`, the wrong sea-orm 2 statement
//!   API, the bin-crate module declaration) — compiles in isolation
//!   against the REAL storage trait + `scaffold/error.tera`. Only the two
//!   trivial AppState/middleware slots are hand-stubbed.
//!   Issue #704 rides the same scratch tree: `src/openapi_probe.rs` carries
//!   the `#[derive(utoipa::OpenApi)]` registration the openapi templates
//!   emit for the module (paths + the presigned `PresignRequest` schema),
//!   so the registration is COMPILED, not merely text-pinned. The full
//!   per-domain document still needs the app crate (every handler + DTO).
//!
//! Teeth are validated per repo discipline (à la #550): break the trait
//! signature in `templates/media/mod.tera`, this pin must fail; revert.
//! The route-handler pin's teeth were validated the same way (delete the
//! `ConnectionTrait` import from the emitted module in the scratch tree →
//! `cargo check` fails with the #686 class error; revert).

use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

use codegraph_config::DomainConfig;
use codegraph_config::config::parse_domain_config_str;
use codegraph_core::traits::{GraphIngestor, GraphQuerier};
use codegraph_core::types::{EdgeType, PropertyNode, SchemaNode};
use codegraph_generate::ProjectConfig;
use codegraph_generate::media::MediaStorageGenerator;
use codegraph_generate::traits::{EntityGenerator, GlobalGenerator};
use codegraph_grafeo::GrafeoEngine;
use codegraph_type_contracts::RefClassificationKind;

const BASE_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
type_suffix = "Type"

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"

[domains.core.media]
provider = "supabase"
upload_mode = "client-direct"
bucket = "person-media"
max_bytes = 5242880
accept = ["image/png"]
"#;

fn r2_toml() -> String {
    format!("{BASE_TOML}\n[domains.core.media.r2]\nbinding = \"MEDIA_BUCKET\"\n").replace(
        "provider = \"supabase\"\nupload_mode = \"client-direct\"",
        "provider = \"r2\"\nupload_mode = \"through-app\"",
    )
}

/// Issue #690 round 2: the presigned branch of `api/media_route.tera` was
/// never compiled by any pin. Same provider/plane, different upload mode.
fn r2_presigned_toml() -> String {
    r2_toml().replace(
        "upload_mode = \"through-app\"",
        "upload_mode = \"presigned\"",
    )
}

/// Issue #795: the generic S3-compatible adapter (`provider = "s3"`), store
/// endpoint + region baked from `[media.s3]`.
fn s3_toml() -> String {
    format!(
        "{BASE_TOML}\n[domains.core.media.s3]\nendpoint = \"https://s3.us-east-1.amazonaws.com\"\nregion = \"us-east-1\"\n"
    )
    .replace(
        "provider = \"supabase\"\nupload_mode = \"client-direct\"",
        "provider = \"s3\"\nupload_mode = \"through-app\"",
    )
}

/// Issue #884 gap 5: through-app with every metadata key declared — the
/// emitted INSERT/response then carry size/etag/original_name, and the leg
/// proves the Value types and the Option handling compile. The keys belong
/// in the `[media]` table, so they are spliced in BEFORE the strict
/// `[media.r2]` subsection.
fn r2_metadata_toml() -> String {
    r2_toml().replace(
        "\n[domains.core.media.r2]",
        "\nsize_field = \"size\"\netag_field = \"etag\"\noriginal_name_field = \"original_name\"\n\n[domains.core.media.r2]",
    )
}

/// Issue #884 gap 5: the metadata-declaring fixture — the media class
/// carries size/etag/originalName (plain scalars, the mox `String` feature
/// shape) so the config keys resolve.
async fn ingest_metadata_columns(db: &(impl GraphIngestor + GraphQuerier)) {
    for name in ["size", "etag", "originalName"] {
        let mut p = prop(name, RefClassificationKind::EntityReference, None);
        p.classification_kind = None;
        db.ingest_property("MediaReferenceType", "MediaReferenceType", &p)
            .await
            .expect("media reference metadata property");
    }
}

/// The PATH-STYLE vector (issue #795): the AWS example credentials, date and
/// region over a path-style request (`host: s3.amazonaws.com`, canonical URI
/// `/examplebucket/org/a%20b/x.png` — the bucket in the path and a
/// multi-segment key through `encode_key`), the shape both S3-backed
/// adapters actually send. AWS publishes no path-style signature, so the
/// expected value was computed with an INDEPENDENT implementation (Python's
/// `hmac`/`hashlib` over the SigV4 algorithm) that reproduces
/// [`SIGV4_KAT_EXPECTED`] exactly before computing this one.
const SIGV4_PATH_STYLE_KAT_EXPECTED: &str =
    "b4fa8ae47a7a52e6047749005129a0acef63e386624e1807dbd15002180567f6";

/// The AWS-published S3 SigV4 GET example (AWS docs "Authenticating
/// Requests: Using the Authorization Header"). The canonical request below
/// was verified against the published signature before being pinned.
const SIGV4_KAT_EXPECTED: &str = "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41";

fn schema(id: &str, title: &str, classification: &str, table: &str, is_entity: bool) -> SchemaNode {
    SchemaNode {
        schema_id: id.into(),
        title: title.into(),
        description: None,
        schema_type: "object".into(),
        classification: classification.into(),
        domain: Some("core".into()),
        namespace: None,
        rel_path: format!("core/{id}.json"),
        pg_type: "text".into(),
        rust_type: "String".into(),
        sea_orm_type: "String".into(),
        rust_type_name: title.into(),
        pg_table_name: table.into(),
        api_path_segment: table.into(),
        parent_schema: None,
        is_entity,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: false,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    }
}

fn prop(name: &str, kind: RefClassificationKind, ref_target: Option<&str>) -> PropertyNode {
    PropertyNode {
        name: name.into(),
        prop_type: if ref_target.is_some() {
            "object".into()
        } else {
            "string".into()
        },
        description: None,
        format: None,
        is_required: false,
        is_nullable: true,
        is_id: name == "id",
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        pg_column_name: codegraph_naming::to_snake_case(name),
        pg_column_type: "TEXT".into(),
        rust_field_name: codegraph_naming::to_snake_case(name),
        rust_field_type: "String".into(),
        sea_orm_type: "String".into(),
        render_strategy: "flat".into(),
        ref_target: ref_target.map(|t| t.to_string()),
        classification: None,
        classification_kind: Some(kind),
        projection: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: None,
        stores_key: false,
    }
}

async fn ingest_model(db: &(impl GraphIngestor + GraphQuerier)) {
    db.ingest_schema(&schema(
        "PersonType",
        "PersonType",
        "entity",
        "person",
        true,
    ))
    .await
    .expect("person schema");
    db.ingest_schema(&schema(
        "MediaReferenceType",
        "MediaReferenceType",
        "value_object",
        "media_reference",
        false,
    ))
    .await
    .expect("media reference schema");
    for p in [
        prop("id", RefClassificationKind::EntityReference, None),
        prop(
            "avatar",
            RefClassificationKind::ValueObject,
            Some("MediaReferenceType"),
        ),
    ] {
        db.ingest_property("PersonType", "PersonType", &p)
            .await
            .expect("person property");
    }
    for p in [
        prop("url", RefClassificationKind::EntityReference, None),
        prop("mimeType", RefClassificationKind::EntityReference, None),
    ] {
        db.ingest_property("MediaReferenceType", "MediaReferenceType", &p)
            .await
            .expect("media reference property");
    }
    db.ingest_edge(
        "avatar::PersonType",
        "MediaReferenceType",
        EdgeType::ReferencesSchema,
        None,
    )
    .await
    .expect("references edge");
}

/// Issue #722: a ROOT (`PersonType`) + a CHILD (`ContactType`) whose media
/// field is mounted nested — the shape whose handler must extract the
/// ancestor tuple.
async fn ingest_parent_and_child(db: &(impl GraphIngestor + GraphQuerier)) {
    ingest_model(db).await;
    db.ingest_schema(&schema(
        "ContactType",
        "ContactType",
        "entity",
        "contact",
        true,
    ))
    .await
    .expect("contact schema");
    for p in [
        prop("id", RefClassificationKind::EntityReference, None),
        prop(
            "avatar",
            RefClassificationKind::ValueObject,
            Some("MediaReferenceType"),
        ),
    ] {
        db.ingest_property("ContactType", "ContactType", &p)
            .await
            .expect("contact property");
    }
    db.ingest_edge(
        "avatar::ContactType",
        "MediaReferenceType",
        EdgeType::ReferencesSchema,
        None,
    )
    .await
    .expect("contact references edge");
}

/// Issue #722 review: a GRANDCHILD media entity under `ContactType` — the
/// depth-2 fixture the extractor and the nested session module need in the
/// graph.
async fn ingest_grandchild(db: &(impl GraphIngestor + GraphQuerier)) {
    ingest_parent_and_child(db).await;
    db.ingest_schema(&schema(
        "AddressType",
        "AddressType",
        "entity",
        "address",
        true,
    ))
    .await
    .expect("address schema");
    for p in [
        prop("id", RefClassificationKind::EntityReference, None),
        prop(
            "avatar",
            RefClassificationKind::ValueObject,
            Some("MediaReferenceType"),
        ),
    ] {
        db.ingest_property("AddressType", "AddressType", &p)
            .await
            .expect("address property");
    }
    db.ingest_edge(
        "avatar::AddressType",
        "MediaReferenceType",
        EdgeType::ReferencesSchema,
        None,
    )
    .await
    .expect("address references edge");
}

/// The nested counterpart of [`r2_toml`] (issue #722): a child entity mounted
/// under its configured parent, through-app so the multipart handler compiles.
fn r2_nested_toml() -> String {
    format!(
        "{}\n[domains.core.entity_config.ContactType]\n\
         role = \"child\"\nparent = \"PersonType\"\nparent_ref = \"person_id\"\n\
         path_segment = \"contacts\"\n",
        r2_toml()
    )
}

/// The depth-2 counterpart (issue #722 review): `AddressType` nests under
/// `ContactType`, which nests under `PersonType`.
fn r2_grandchild_toml() -> String {
    format!(
        "{}\n[domains.core.entity_config.AddressType]\n\
         role = \"child\"\nparent = \"ContactType\"\nparent_ref = \"contact_id\"\n\
         path_segment = \"addresses\"\n",
        r2_nested_toml()
    )
}

/// Emit the plane for `config` into a temp dir and return (name, content)
/// keyed by file stem — `mod`, `noop`, `http`, and the adapter.
async fn emit_media_plane(config: &DomainConfig) -> BTreeMap<String, String> {
    emit_media_plane_for(config, 0).await
}

/// Issue #722: the nested fixtures need the parent chain in the graph so the
/// session module renders its `parent_exists_linked` branch. `depth` is the
/// number of ancestors above the media-bearing entity (0 = root).
async fn emit_media_plane_for(config: &DomainConfig, depth: usize) -> BTreeMap<String, String> {
    let out = tempfile::tempdir().expect("emission dir");
    let engine = GrafeoEngine::in_memory().expect("engine");
    match depth {
        0 => ingest_model(&engine).await,
        1 => ingest_parent_and_child(&engine).await,
        _ => ingest_grandchild(&engine).await,
    }
    // Issue #884 gap 5: a metadata-declaring config needs the metadata
    // columns on the media class — the plan builder resolves every declared
    // key against the class's own properties, so the plane emission fails
    // without them.
    let media = config.domains.get("core").and_then(|d| d.media.as_ref());
    if media.is_some_and(|m| {
        m.size_field.is_some() || m.etag_field.is_some() || m.original_name_field.is_some()
    }) {
        ingest_metadata_columns(&engine).await;
    }
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[])
        .expect("template engine");
    let generator = MediaStorageGenerator::new(out.path());
    let files = generator
        .generate(&engine, config, &[], &tera, &ProjectConfig::default())
        .await
        .expect("generation");
    assert!(
        files.len() == 5 || files.len() == 6,
        "the plane is trait + noop + native transport + session + one adapter \
         (+ the supabase storage bootstrap migration when the provider carries \
         SQL)"
    );
    let mut map = BTreeMap::new();
    for f in &files {
        let stem = f
            .path
            .file_stem()
            .expect("file stem")
            .to_string_lossy()
            .to_string();
        map.insert(stem, f.content.clone());
    }
    map
}

/// A stable shared target dir for the scratch crates: the pins run several
/// cargo checks and the dependency set compiles once instead of per-crate.
/// Cargo's own lock serializes concurrent invocations.
fn scratch_target_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("codegraph-media-pin-target")
}

/// Write a scratch crate from an arbitrary (relative path, content) tree and
/// run `cargo` in it. The media-plane pins use `run_cargo` below; the
/// route-handler pin needs the app-side module layout instead.
fn run_cargo_tree(
    name: &str,
    deps: &str,
    files: &[(String, String)],
    args: &[&str],
) -> (bool, String, String) {
    let scratch = tempfile::tempdir().expect("scratch crate dir");
    let root = scratch.path();
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n{deps}\n\n[workspace]\n"
        ),
    )
    .expect("scratch Cargo.toml");
    for (path, content) in files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("src dir");
        fs::write(&full, content).expect("scratch source");
    }
    let out = Command::new("cargo")
        .current_dir(root)
        .args(args)
        .env("CARGO_TARGET_DIR", scratch_target_dir())
        .output()
        .expect("cargo must run");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Write a scratch crate and run `cargo` in it.
fn run_cargo(
    name: &str,
    deps: &str,
    media_files: &BTreeMap<String, String>,
    extra_src: Option<(&str, &str)>,
    args: &[&str],
) -> (bool, String, String) {
    let mut files = vec![("src/lib.rs".to_string(), "pub mod media;\n".to_string())];
    for (stem, content) in media_files {
        files.push((format!("src/media/{stem}.rs"), content.clone()));
    }
    if let Some((path, content)) = extra_src {
        files.push((path.to_string(), content.to_string()));
    }
    run_cargo_tree(name, deps, &files, args)
}

const CORE_DEPS: &str = "async-trait = \"0.1\"\nthiserror = \"2\"";
const SIG_DEPS: &str = "hmac = \"0.13\"\nsha2 = \"0.11.3\"\nhex = \"0.4\"";
const SUPABASE_DEPS: &str = "serde_json = \"1\"";
/// Issue #690: `session.rs` (native-only, `#[cfg(not(target_arch = "wasm32"))]`)
/// carries the #169 bundle + the bound parent lookup. Native plane legs need
/// sea-orm; the wasm32 leg must NOT (that is its claim).
const SEA_ORM_DEPS: &str = "sea-orm = { version = \"2\", features = [\"sqlx-postgres\", \"runtime-tokio-rustls\"] }\nuuid = { version = \"1\", features = [\"v4\"] }";

/// #551 pin (native): the supabase plane compiles standalone — adapter is
/// provider-pure (no reqwest); the cfg-gated native transport carries it.
#[tokio::test]
async fn supabase_plane_compiles_native() {
    let config: DomainConfig = parse_domain_config_str(BASE_TOML).expect("domains.toml");
    let files = emit_media_plane(&config).await;
    let deps = format!(
        "{CORE_DEPS}\n{SUPABASE_DEPS}\n{SEA_ORM_DEPS}\nreqwest = {{ version = \"0.13\", default-features = false, features = [\"rustls\"] }}\n"
    );
    let (ok, stdout, stderr) = run_cargo(
        "media_supabase_pin",
        &deps,
        &files,
        None,
        &["check", "--all-targets"],
    );
    assert!(
        ok,
        "the emitted supabase plane must compile standalone:\n{stdout}\n{stderr}"
    );
}

/// #551 pin (native): the r2 plane compiles standalone — pure SigV4, no
/// serde_json needed.
#[tokio::test]
async fn r2_plane_compiles_native() {
    let config: DomainConfig = parse_domain_config_str(&r2_toml()).expect("domains.toml");
    let files = emit_media_plane(&config).await;
    let deps = format!(
        "{CORE_DEPS}\n{SIG_DEPS}\n{SEA_ORM_DEPS}\nreqwest = {{ version = \"0.13\", default-features = false, features = [\"rustls\"] }}\n"
    );
    let (ok, stdout, stderr) = run_cargo(
        "media_r2_pin",
        &deps,
        &files,
        None,
        &["check", "--all-targets"],
    );
    assert!(
        ok,
        "the emitted r2 plane must compile standalone:\n{stdout}\n{stderr}"
    );
}

/// #551 pin (native, issue #795): the generic s3 plane compiles standalone —
/// the shared SigV4 core under `S3Storage`.
#[tokio::test]
async fn s3_plane_compiles_native() {
    let config: DomainConfig = parse_domain_config_str(&s3_toml()).expect("domains.toml");
    let files = emit_media_plane(&config).await;
    assert!(files.contains_key("s3"), "the s3 adapter must emit");
    assert!(!files.contains_key("r2"), "an s3 app carries no r2 module");
    let deps = format!(
        "{CORE_DEPS}\n{SIG_DEPS}\n{SEA_ORM_DEPS}\nreqwest = {{ version = \"0.13\", default-features = false, features = [\"rustls\"] }}\n"
    );
    let (ok, stdout, stderr) = run_cargo(
        "media_s3_pin",
        &deps,
        &files,
        None,
        &["check", "--all-targets"],
    );
    assert!(
        ok,
        "the emitted s3 plane must compile standalone:\n{stdout}\n{stderr}"
    );
}

/// Issue #632 wasm32 leg: the plane compiles for wasm32-unknown-unknown
/// with NO reqwest — `http.rs` cfg-folds to empty and the adapter speaks
/// the `MediaHttp` seam. (Run for BOTH adapters; the claim belongs to the
/// adapter that claims wasm per the #551 documentation rule.)
#[tokio::test]
async fn media_plane_compiles_on_wasm32_without_an_http_dependency() {
    for (label, config_str) in [
        ("supabase", BASE_TOML.to_string()),
        ("r2", r2_toml()),
        ("s3", s3_toml()),
    ] {
        let config: DomainConfig = parse_domain_config_str(&config_str).expect("domains.toml");
        let files = emit_media_plane(&config).await;
        // Deliberately NO `SEA_ORM_DEPS` here: `mod.rs` declares the session
        // module only on non-wasm targets, so this leg proves the plane is
        // still SeaORM-free for `wasm32-unknown-unknown`.
        let deps = match label {
            "supabase" => format!("{CORE_DEPS}\n{SUPABASE_DEPS}\n{SIG_DEPS}\n"),
            _ => format!("{CORE_DEPS}\n{SIG_DEPS}\n"),
        };
        let (ok, stdout, stderr) = run_cargo(
            &format!("media_{label}_wasm_pin"),
            &deps,
            &files,
            None,
            &["check", "--target", "wasm32-unknown-unknown"],
        );
        assert!(
            ok,
            "the {label} media plane must compile on wasm32 with no HTTP dependency:\n{stdout}\n{stderr}"
        );
    }
}

/// The SigV4 known-answer vector (issue #632): the R2 adapter's signing
/// core is extracted VERBATIM into a scratch binary and executed against
/// the AWS-published S3 GET example. A string pin cannot prove a
/// signature algorithm; running the emitted code can.
#[tokio::test]
async fn sigv4_core_matches_the_published_and_path_style_vectors() {
    // Issue #795: the signing core is SHARED by the r2 and s3 adapters
    // (`media/_s3_core.tera`); the KAT runs over each emitted module so a
    // provider-specific drift cannot hide behind the other.
    for (adapter, config_str) in [("r2", r2_toml()), ("s3", s3_toml())] {
        let config: DomainConfig = parse_domain_config_str(&config_str).expect("domains.toml");
        let files = emit_media_plane(&config).await;
        let (virtual_hosted, path_style) = run_sigv4_kat(adapter, &files);
        assert_eq!(
            virtual_hosted, SIGV4_KAT_EXPECTED,
            "{adapter}: the emitted SigV4 core must reproduce the AWS-published signature"
        );
        assert_eq!(
            path_style, SIGV4_PATH_STYLE_KAT_EXPECTED,
            "{adapter}: the emitted SigV4 core must reproduce the independently computed \
             path-style signature (bucket in the path, multi-segment key)"
        );
    }
}

/// Extract the adapter's signing core VERBATIM into a scratch binary and run
/// both vectors. Returns `(virtual_hosted_signature, path_style_signature)`.
fn run_sigv4_kat(adapter: &str, files: &BTreeMap<String, String>) -> (String, String) {
    let mod_rs = files.get("mod").expect("mod.rs");
    let adapter_rs = files
        .get(adapter)
        .unwrap_or_else(|| panic!("{adapter} adapter emitted"));
    // The KAT crate mirrors the compile-pin layout (lib + module tree) so
    // the adapter's `crate::media::…` paths resolve naturally. The `http`
    // module is dropped (the KAT exercises the signing core, not the
    // transport) — its declaration goes with it. So does the native-only
    // `session` module (issue #690): the KAT crate carries no sea-orm, and
    // its cfg + doc lines would otherwise demand the file.
    let kat_mod_rs: String = mod_rs
        .lines()
        .filter(|l| {
            let t = l.trim_start();
            !(t.starts_with("pub mod http;")
                || t.starts_with("pub mod session;")
                || t.starts_with("#[cfg(not(target_arch = \"wasm32\"))]")
                || t.starts_with("///")
                || t.starts_with("//!"))
        })
        .collect::<Vec<_>>()
        .join("\n");
    let main_rs = r#"use media_sigv4_kat::media::ADAPTER::{sha256_hex, SigV4Request};

const SECRET: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";

fn signature_of(authorization: &str) -> String {
    authorization
        .rsplit(',')
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches("Signature=")
        .to_string()
}

fn main() {
    let empty_hash = sha256_hex(b"");
    // 1. The AWS-published virtual-hosted GET example.
    let req = SigV4Request {
        method: "GET",
        canonical_uri: "/test.txt".to_string(),
        canonical_query: String::new(),
        headers: vec![
            ("host".to_string(), "examplebucket.s3.amazonaws.com".to_string()),
            ("range".to_string(), "bytes=0-9".to_string()),
            ("x-amz-content-sha256".to_string(), empty_hash.clone()),
            ("x-amz-date".to_string(), "20130524T000000Z".to_string()),
        ],
        payload_hash: empty_hash.clone(),
        date_stamp: "20130524".to_string(),
        amz_date: "20130524T000000Z".to_string(),
        region: "us-east-1".to_string(),
        service: "s3".to_string(),
    };
    let authorization = req.authorization("AKIAIOSFODNN7EXAMPLE", SECRET);
    assert!(
        authorization.contains("AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,Signature="),
        "authorization header shape: {authorization}"
    );
    println!("{}", signature_of(&authorization));
    // 2. The path-style shape the adapters send: the bucket rides the path
    //    and the key's separators stay literal (`encode_key`).
    let path_style = SigV4Request {
        method: "GET",
        canonical_uri: format!(
            "/{}/{}",
            "examplebucket",
            media_sigv4_kat::media::encode_key("org/a b/x.png")
        ),
        canonical_query: String::new(),
        headers: vec![
            ("host".to_string(), "s3.amazonaws.com".to_string()),
            ("x-amz-content-sha256".to_string(), empty_hash.clone()),
            ("x-amz-date".to_string(), "20130524T000000Z".to_string()),
        ],
        payload_hash: empty_hash,
        date_stamp: "20130524".to_string(),
        amz_date: "20130524T000000Z".to_string(),
        region: "us-east-1".to_string(),
        service: "s3".to_string(),
    };
    assert_eq!(path_style.canonical_uri, "/examplebucket/org/a%20b/x.png");
    println!(
        "{}",
        signature_of(&path_style.authorization("AKIAIOSFODNN7EXAMPLE", SECRET))
    );
}
"#
    .replace("ADAPTER", adapter);
    let scratch = tempfile::tempdir().expect("scratch crate dir");
    let root = scratch.path();
    fs::create_dir_all(root.join("src").join("media")).expect("src/media");
    fs::write(
        root.join("Cargo.toml"),
        format!(
            "[package]\nname = \"media_sigv4_kat\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[[bin]]\nname = \"kat\"\npath = \"src/main.rs\"\n\n[dependencies]\n{CORE_DEPS}\n{SIG_DEPS}\n\n[workspace]\n"
        ),
    )
    .expect("Cargo.toml");
    fs::write(root.join("src").join("lib.rs"), "pub mod media;\n").expect("lib.rs");
    fs::write(root.join("src").join("media").join("mod.rs"), kat_mod_rs).expect("media/mod.rs");
    fs::write(
        root.join("src").join("media").join("noop.rs"),
        files.get("noop").expect("noop.rs"),
    )
    .expect("media/noop.rs");
    fs::write(
        root.join("src").join("media").join(format!("{adapter}.rs")),
        adapter_rs,
    )
    .expect("media adapter");
    fs::write(root.join("src").join("main.rs"), main_rs).expect("main.rs");
    let out = Command::new("cargo")
        .current_dir(root)
        .args(["run", "-q", "--bin", "kat"])
        .env("CARGO_TARGET_DIR", scratch_target_dir())
        .output()
        .expect("cargo run must work");
    assert!(
        out.status.success(),
        "{adapter} KAT binary must run:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let mut lines = stdout.lines().map(str::to_string);
    (
        lines.next().unwrap_or_default(),
        lines.next().unwrap_or_default(),
    )
}

/// Issue #695 Stage 1's first finding, pinned node-free: the SigV4 canonical
/// URI must keep OBJECT-KEY SLASHES LITERAL. The adapter encoded them
/// (`uri_encode(key, true)` → `%2F`), which R2 tolerates and a server that
/// actually verifies the credential scope (RustFS, real S3) rejects with
/// `403 SignatureDoesNotMatch` — every put/get/presign failed against RustFS
/// until the runtime gate (`media_runtime_tests`) caught it. The KAT above
/// cannot see this (its path is one segment); this pin is the string tripwire
/// and the runtime gate owns the behaviour.
#[tokio::test]
async fn s3_backed_adapters_keep_object_key_separators_in_the_canonical_uri() {
    // Issue #795: both S3-backed adapters share the core — pin each.
    for (adapter, config_str) in [("r2", r2_toml()), ("s3", s3_toml())] {
        let config: DomainConfig = parse_domain_config_str(&config_str).expect("domains.toml");
        let files = emit_media_plane(&config).await;
        let r2_rs = files.get(adapter).expect("adapter emitted");
        let separator_safe =
            "canonical_uri: format!(\"/{}/{}\", self.bucket, crate::media::encode_key(key))";
        assert_eq!(
            r2_rs.matches(separator_safe).count(),
            2,
            "BOTH the header-signed path (`s3_request`) and the presigned path must build a \
         path-style canonical URI with literal key separators:\n{r2_rs}"
        );
        assert!(
            !r2_rs.contains("canonical_uri: format!(\"/{}/{}\", self.bucket, uri_encode"),
            "the canonical URI must not percent-encode `/` in the object key (403 \
         SignatureDoesNotMatch on any store that verifies the scope):\n{r2_rs}"
        );
    }
}

/// Teeth (à la #550): the pin must reject a broken trait signature — a
/// renamed method makes the noop impl fail to compile.
#[tokio::test]
async fn the_pin_rejects_a_drifted_trait_signature() {
    let config: DomainConfig = parse_domain_config_str(BASE_TOML).expect("domains.toml");
    let mut files = emit_media_plane(&config).await;
    let mod_rs = files.get_mut("mod").expect("mod.rs");
    assert!(
        mod_rs.contains("async fn presign_put"),
        "fixture sanity: the trait carries presign_put"
    );
    *mod_rs = mod_rs.replace("async fn presign_put", "async fn presigned_put");
    let deps = format!("{CORE_DEPS}\n{SUPABASE_DEPS}\n{SIG_DEPS}\n{SEA_ORM_DEPS}\n");
    let (ok, _stdout, stderr) = run_cargo(
        "media_teeth",
        &deps,
        &files,
        None,
        &["check", "--all-targets"],
    );
    assert!(
        !ok,
        "a drifted trait signature must fail the compile — the pin has no teeth otherwise:\n{stderr}"
    );
}

/// Template-drift tripwire on the PIN itself: if the emitted mod.rs ever
/// drops one of the four operations (or renames the trait), this string
/// pin fails fast before the scratch-crate run even starts.
#[tokio::test]
async fn emitted_plane_carries_the_full_trait_contract() {
    let config: DomainConfig = parse_domain_config_str(BASE_TOML).expect("domains.toml");
    let files = emit_media_plane(&config).await;
    let mod_rs = files.get("mod").expect("mod.rs");
    for needle in [
        "pub trait MediaStorage: Send + Sync",
        "pub trait MediaHttp: Send + Sync",
        "async fn put",
        "async fn delete",
        "async fn display_urls",
        "async fn presign_put",
        "pub mod noop;",
        "pub mod http;",
        "pub mod session;",
        "pub mod supabase;",
    ] {
        assert!(mod_rs.contains(needle), "emitted mod.rs missing {needle}");
    }
    let http_rs = files.get("http").expect("http.rs");
    assert!(
        http_rs.contains("target_arch = \"wasm32\""),
        "native transport stays cfg-gated — the wasm leg links the plane bare"
    );
}

// ── Route-handler pin (issue #683 part b) ──────────────────────────────

/// PIN STUB (issue #683): the emitted route handler reaches exactly two
/// AppState slots — the DB pool and the domain media slot. The real module
/// is `scaffold/app_state.tera`; the rest of that struct is not this
/// plane's business, so the pin carries only what the handler type-checks
/// against.
const PIN_APP_STATE_RS: &str = r#"//! PIN STUB (issue #683) — see scaffold/app_state.tera for the real module.

#[derive(Clone)]
pub struct AppState {
    pub db: sea_orm::DatabaseConnection,
    pub core_media_storage: Option<std::sync::Arc<dyn crate::media::MediaStorage>>,
}
"#;

/// PIN STUB (issue #683, extended for #690): the auth extension object the
/// handler reads the session bundle from — the real module is
/// `scaffold/middleware.tera` and `ApiKeyInfo = AuthInfo` carries these four
/// values. The media plane now installs all of them on its transaction
/// (`api_key_id`, `organization_id`, `user_id`, `role`).
const PIN_MIDDLEWARE_RS: &str = r#"//! PIN STUB (issue #683/#690) — see scaffold/middleware.tera for the real module.

#[derive(Clone, Debug)]
pub struct ApiKeyInfo {
    pub api_key_id: uuid::Uuid,
    pub organization_id: uuid::Uuid,
    pub user_id: uuid::Uuid,
    pub role: String,
}
"#;

/// The app-side module tree the emitted files expect: the media plane, the
/// error envelope, the two pin stubs, the route module under
/// `api::{domain}::…`, and the #704 OpenAPI registration probe.
fn pin_lib_rs(route_module: &str) -> String {
    format!(
        "pub mod api {{\n    pub mod core {{\n        pub mod {route_module};\n    }}\n}}\n\
         pub mod app_state;\npub mod error;\npub mod media;\npub mod middleware;\n\
         pub mod openapi_probe;\n"
    )
}

/// The `#[derive(utoipa::OpenApi)]` probe for issue #704: the registration
/// `api/openapi_domain.tera` / `api/openapi_all.tera` now emit for a media
/// module — the media paths plus (presigned only) the `PresignRequest`
/// schema entry.
///
/// The module path comes from the emitted FILE STEM and the handler names from
/// the emitted MODULE's own handler surface (`pub async fn …`) — the same data
/// used to place the module in the scratch tree — so the probe can only ever
/// address the module compiled beside it, and only the fns that module
/// defines. The multi-template document as a whole still needs the app crate
/// (every entity's handlers and DTOs); this probe isolates the part #704 adds.
fn openapi_probe_rs(route_stem: &str, route_rs: &str) -> String {
    let mut probe = String::from(
        "//! Issue #704 pin: the OpenAPI registration the openapi templates emit\n\
         //! for one media module. `cargo check` proves every registered path and\n\
         //! schema resolves against the REAL emitted module.\n\n\
         #[derive(utoipa::OpenApi)]\n#[openapi(\n    paths(\n",
    );
    for handler in ["presign", "upload", "display", "remove"] {
        if route_rs.contains(&format!("pub async fn {handler}")) {
            probe.push_str(&format!(
                "        crate::api::core::{route_stem}::{handler},\n"
            ));
        }
    }
    probe.push_str("    ),\n");
    if route_rs.contains("pub struct PresignRequest") {
        probe.push_str(&format!(
            "    components(schemas(\n        crate::api::core::{route_stem}::PresignRequest,\n    )),\n"
        ));
    }
    probe.push_str(")]\npub struct OpenApiProbe;\n");
    probe
}

/// #551 pin for the media ROUTE handler (issue #683 part b): the #686
/// defects (missing `sea_orm::ConnectionTrait`, the pre-2.0 statement API)
/// lived in `templates/api/media_route.tera`, which no PR-CI pin compiled —
/// only the nightly gate booted the app. This pin renders the route module,
/// the REAL storage plane (never a stub trait), and the REAL error envelope,
/// then `cargo check`s them together.
///
/// Scope note: the third #686 defect (the bin crate re-declaring `mod
/// media;`) lives in `scaffold/main.tera`, not this plane — it stays with
/// the nightly gate's T0 boot. This pin adds a `lib` root only.
///
/// Both branches are compiled (issue #690 round 2): the through-app module
/// and the presigned module — the latter was never rendered by any pin.
///
/// Teeth (validated manually, the #550 discipline): deleting the
/// `ConnectionTrait` import from the emitted module fails the presence guard;
/// replacing `tx.execute_raw(delete)` with the pre-2.0 `tx.execute(…)` reaches
/// the compiler and fails with `error[E0308]` on `StatementBuilder` — the
/// exact #686 class. Reverted; see the test file header.
///
/// Issue #704 adds `src/openapi_probe.rs` to the same tree: the
/// `#[derive(utoipa::OpenApi)]` registration the openapi templates emit for
/// this module. Teeth: registering a handler the module does not define
/// (`::bogus`, or `::presign` in through-app mode) fails with E0433/E0425
/// (`__path_*` not found); a schema entry naming a type the module lacks fails
/// E0425. Dropping `PresignRequest` from `components(schemas(...))` compiles
/// fine (utoipa resolves `request_body` from the annotation), so that half is
/// held by the derived-shape assertion below.
async fn check_media_route_handler(
    config: &DomainConfig,
    title: &str,
    depth: usize,
    label: &str,
    metadata_columns: bool,
    required: &[&str],
    forbidden: &[&str],
) {
    let engine = GrafeoEngine::in_memory().expect("engine");
    match depth {
        0 => ingest_model(&engine).await,
        1 => ingest_parent_and_child(&engine).await,
        _ => ingest_grandchild(&engine).await,
    }
    if metadata_columns {
        ingest_metadata_columns(&engine).await;
    }
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[])
        .expect("template engine");
    let project = ProjectConfig::default();
    let out = tempfile::tempdir().expect("emission dir");
    let generator = codegraph_generate::api::media::MediaRouteGenerator::new(out.path());
    let routes = generator
        .generate(&engine, title, "core", config, &tera, &project)
        .await
        .expect("media route generation");
    assert_eq!(
        routes.len(),
        1,
        "one route module per media field ({label})"
    );
    let route_path = routes[0].path.to_string_lossy().to_string();
    let route_stem = routes[0]
        .path
        .file_stem()
        .expect("route module stem")
        .to_string_lossy()
        .to_string();
    assert!(
        route_path.ends_with(&format!("src/api/core/{route_stem}.rs")),
        "route module path: {route_path}"
    );
    let route_rs = routes[0].content.clone();

    // Fail-fast presence guard (the same pattern as
    // `emitted_plane_carries_the_full_trait_contract`): template drift must
    // fail BEFORE the cargo run.
    for needle in required {
        assert!(
            route_rs.contains(needle),
            "{label}: emitted media route module missing `{needle}`:\n{route_rs}"
        );
    }
    for needle in forbidden {
        assert!(
            !route_rs.contains(needle),
            "{label}: emitted media route module must not carry `{needle}`:\n{route_rs}"
        );
    }

    // The real storage plane (trait + noop + native transport + session +
    // r2 adapter) and the real error envelope — only AppState/middleware are
    // stubbed.
    let media_files = emit_media_plane_for(config, depth).await;
    let empty: BTreeMap<String, String> = BTreeMap::new();
    let error_rs = codegraph_generate::render_template_with_project(
        &tera,
        "scaffold/error.tera",
        &empty,
        &project,
    )
    .expect("scaffold/error.tera");

    // Issue #704: the registration the openapi templates emit for this module,
    // compiled beside it (the probe's paths/schema resolve against the REAL
    // emitted handler fns).
    let openapi_probe = openapi_probe_rs(&route_stem, &route_rs);
    // Non-vacuous: every media module exposes display + remove plus exactly one
    // upload-mode handler, so a probe that registered fewer resolved nothing
    // and the `cargo check` below would be a false green.
    let registered = openapi_probe.matches("crate::api::core::").count();
    assert!(
        registered >= 3,
        "{label}: the #704 OpenAPI probe registered {registered} media items — \
         a media module always exposes display/remove plus one upload handler:\n{openapi_probe}"
    );
    // The schema half follows the module's own branch: `PresignRequest` is the
    // only media type the templates register in `components(schemas(...))`.
    assert_eq!(
        openapi_probe.contains("PresignRequest"),
        route_rs.contains("pub struct PresignRequest"),
        "{label}: the probe's schema registration must follow the emitted mode:\n{openapi_probe}"
    );

    let mut files: Vec<(String, String)> = vec![
        ("src/lib.rs".to_string(), pin_lib_rs(&route_stem)),
        ("src/app_state.rs".to_string(), PIN_APP_STATE_RS.to_string()),
        (
            "src/middleware.rs".to_string(),
            PIN_MIDDLEWARE_RS.to_string(),
        ),
        ("src/error.rs".to_string(), error_rs),
        (format!("src/api/core/{route_stem}.rs"), route_rs),
        ("src/openapi_probe.rs".to_string(), openapi_probe),
    ];
    for (stem, content) in &media_files {
        files.push((format!("src/media/{stem}.rs"), content.clone()));
    }

    let deps = format!(
        "{CORE_DEPS}\n{SIG_DEPS}\n\
         serde_json = \"1\"\n\
         serde = {{ version = \"1\", features = [\"derive\"] }}\n\
         axum = {{ version = \"0.8\", features = [\"multipart\", \"macros\"] }}\n\
         sea-orm = {{ version = \"2\", features = [\"sqlx-postgres\", \"runtime-tokio-rustls\"] }}\n\
         uuid = {{ version = \"1\", features = [\"v4\", \"serde\"] }}\n\
         tokio = {{ version = \"1\", features = [\"full\"] }}\n\
         tracing = \"0.1\"\n\
         utoipa = {{ version = \"6\", features = [\"axum_extras\", \"uuid\"] }}\n\
         reqwest = {{ version = \"0.13\", default-features = false, features = [\"rustls\"] }}\n"
    );
    let (ok, stdout, stderr) = run_cargo_tree(
        &format!("media_route_pin_{label}"),
        &deps,
        &files,
        &["check"],
    );
    assert!(
        ok,
        "{label}: the emitted media route handler must compile standalone:\n{stdout}\n{stderr}"
    );
}

#[tokio::test]
async fn emitted_media_route_handler_compiles_in_isolation() {
    let config: DomainConfig = parse_domain_config_str(&r2_toml()).expect("domains.toml");
    check_media_route_handler(
        &config,
        "PersonType",
        0,
        "through_app",
        false,
        &[
            "pub async fn upload",
            "pub async fn display",
            "pub async fn remove",
            "crate::app_state::AppState",
            "crate::error::AppError",
            "crate::middleware::ApiKeyInfo",
            // The #686 class itself: the sea-orm 2 trait method pair needs
            // the trait in scope, and the pre-2.0 `execute`/`query_one`
            // shapes do not accept a bound Statement. The raw pair now runs
            // on the scoped transaction (issue #690).
            "use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseTransaction, Statement, Value};",
            "execute_raw",
            "query_one_raw",
            // Issue #690: the route is coupled to the session rewrite — the
            // bundle + tenant-scoped parent gate, not a bare WHERE.
            "crate::media::session::begin_scoped(",
            "crate::media::session::parent_exists(",
            // Issue #690 round 2 / #700: the DB-error classifier is part of
            // the emitted contract; the zeros tolerance is retired.
            "fn db_err(",
        ],
        &["pub async fn presign"],
    )
    .await;
}

/// Issue #690 round 2: the PRESIGNED branch (`presign` + display/remove) was
/// never compiled by any pin — `r2_toml()` is through-app only. Same scratch
/// dep set and stubs; only the rendered branch differs.
#[tokio::test]
async fn presigned_media_route_handler_compiles_in_isolation() {
    let config: DomainConfig = parse_domain_config_str(&r2_presigned_toml()).expect("domains.toml");
    check_media_route_handler(
        &config,
        "PersonType",
        0,
        "presigned",
        false,
        &[
            "pub async fn presign",
            "pub async fn display",
            "pub async fn remove",
            "crate::app_state::AppState",
            "crate::error::AppError",
            "crate::middleware::ApiKeyInfo",
            "use sea_orm::{ConnectionTrait, DatabaseBackend, DatabaseTransaction, Statement, Value};",
            "crate::media::session::begin_scoped(",
            "crate::media::session::parent_exists(",
            "fn db_err(",
        ],
        &["pub async fn upload"],
    )
    .await;
}

/// Issue #722 review: the depth-2 tuple (`_grandparent_id`) was string-pinned
/// but never COMPILED — the #551 policy's spirit. Same scratch crate; only the
/// rendered branch differs.
#[tokio::test]
async fn depth_two_media_route_handler_compiles_in_isolation() {
    let config: DomainConfig =
        parse_domain_config_str(&r2_grandchild_toml()).expect("domains.toml");
    check_media_route_handler(
        &config,
        "AddressType",
        2,
        "depth_two_through_app",
        false,
        &[
            "pub async fn upload",
            "Path((_grandparent_id, parent_id, id)): Path<(Uuid, Uuid, Uuid)>,",
            r#"const PARENT_LINK_COLUMN: &str = "contact_id";"#,
            "crate::media::session::parent_exists_linked(",
            "crate::media::session::begin_scoped(",
            "fn db_err(",
        ],
        &[
            "pub async fn presign",
            "Path(id): Path<Uuid>,",
            "crate::media::session::parent_exists(",
        ],
    )
    .await;
}

/// Issue #722: the NESTED branch of `api/media_route.tera` — the ancestor
/// tuple extractor, `PARENT_LINK_COLUMN`, and the `parent_exists_linked`
/// ownership gate — was never compiled by any pin (every existing leg is a
/// root entity). This leg renders the child module AND the nested session
/// module and `cargo check`s them together, so the #551 policy covers the
/// branch the #722 fix adds.
#[tokio::test]
async fn nested_media_route_handler_compiles_in_isolation() {
    let config: DomainConfig = parse_domain_config_str(&r2_nested_toml()).expect("domains.toml");
    check_media_route_handler(
        &config,
        "ContactType",
        1,
        "nested_through_app",
        false,
        &[
            "pub async fn upload",
            "pub async fn display",
            "pub async fn remove",
            // The depth-1 extractor (the #722 400 defect was a flat
            // `Path<Uuid>` on a two-param route).
            "Path((parent_id, id)): Path<(Uuid, Uuid)>,",
            // The ownership predicate's column, from config `parent_ref`.
            r#"const PARENT_LINK_COLUMN: &str = "person_id";"#,
            // The nested gate, not the existence-only one.
            "crate::media::session::parent_exists_linked(",
            "crate::media::session::begin_scoped(",
            "fn db_err(",
        ],
        &[
            "pub async fn presign",
            "Path(id): Path<Uuid>,",
            "crate::media::session::parent_exists(",
        ],
    )
    .await;
}

/// Issue #884 gap 5: the metadata-declared THROUGH-APP branch — the INSERT
/// carrying the three bound metadata values (the `i64` size, the `Option`
/// etag from `StoredRef`, the `Option` original name captured from the
/// multipart part) and the response echoing them — compiled, not just
/// string-pinned. `Value: From<Option<String>>` binding NULL on `None` is
/// exactly the shape this leg arbitrates.
#[tokio::test]
async fn metadata_through_app_media_route_handler_compiles_in_isolation() {
    let config: DomainConfig = parse_domain_config_str(&r2_metadata_toml()).expect("domains.toml");
    check_media_route_handler(
        &config,
        "PersonType",
        0,
        "metadata_through_app",
        true,
        &[
            "pub async fn upload",
            "pub async fn display",
            "pub async fn remove",
            // Gap 5: the filename is captured from the part before the bytes.
            "let original_name = field.file_name().map(|s| s.to_string());",
            // The metadata columns ride the INSERT as bound values — the
            // placeholder numbering continues from the base arity.
            "INSERT INTO {CHILD_TABLE} (person_id, platform_organization_id, url, mime_type, size, etag, original_name) VALUES ($1, $2, $3, $4, $5, $6, $7)",
            "Value::from(data.len() as i64),",
            "Value::from(stored.etag.clone()),",
            "Value::from(original_name.clone()),",
            // The response echoes the populated values.
            "\"size\": data.len() as i64,",
            "\"etag\": stored.etag,",
            "\"originalName\": original_name,",
            // Gap 1: the remove arm logs a failed provider delete.
            "\"media object delete failed (gc sweep will retry)\"",
        ],
        &[],
    )
    .await;
}
