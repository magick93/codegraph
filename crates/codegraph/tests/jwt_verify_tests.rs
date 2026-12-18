//! Issue #1097 (slice S2): the shared bearer-token verifier, executed.
//!
//! `scaffold/middleware/jwt_verify.tera` is rendered twice — once for the
//! default Supabase provider and once for an OIDC (Zitadel-shaped) provider —
//! into a scratch crate together with `kat.rs`
//! (`tests/fixtures/jwt_verify/kat.rs`), which signs real tokens with the
//! committed test keys and serves a JWKS over a local socket. The KATs cover
//! RSA `kid` selection, the JWKS cache, the refetch on an unknown `kid`,
//! audience / issuer / expiry refusals, opaque tokens, the algorithm
//! allow-list, and the Supabase HS256 + ES256 paths.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::generate::{OidcSettings, ProjectConfig, render_template_with_project};
use codegraph::profile::{IdentityProvider, TenancyProvider};

const FRAGMENT: &str = "scaffold/middleware/jwt_verify.tera";

/// The module prologue the including middleware provides.
const PROLOGUE: &str = "#![allow(dead_code)]\n\
use axum::{http::StatusCode, Json};\n\
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};\n\n\
fn reject_unauthorized(msg: &str) -> (StatusCode, Json<serde_json::Value>) {\n\
    (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ \"error\": { \"message\": msg } })))\n\
}\n\n";

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/jwt_verify")
}

fn render(project: &ProjectConfig) -> String {
    let tera = codegraph::generate::template_engine::create_tera_with_overrides(&[])
        .expect("embedded templates");
    let body = render_template_with_project(
        &tera,
        FRAGMENT,
        &serde_json::json!({ "jwt_verify_wasm": false }),
        project,
    )
    .expect("render the verifier fragment");
    format!("{PROLOGUE}{body}")
}

fn oidc_project() -> ProjectConfig {
    let mut project = ProjectConfig::default();
    project.codegen.identity_provider = IdentityProvider::Oidc;
    project.codegen.tenancy_provider = TenancyProvider::Directory;
    let table: codegraph_config::IdentityConfig = toml::from_str(
        "preset = \"zitadel\"\nissuer = \"https://auth.example.test\"\n\
         audience = [\"404445741147226115\", \"second-audience\"]\njwks_ttl_secs = 600",
    )
    .expect("identity table");
    project.codegen.oidc = Some(OidcSettings::from_config(&table).expect("oidc settings"));
    project
}

#[test]
fn rendered_settings_follow_the_provider() {
    let supabase = render(&ProjectConfig::default());
    assert!(supabase.contains("issuer_key: \"supabase\".to_string()"));
    assert!(supabase.contains("audiences: vec![\"authenticated\".to_string()]"));
    assert!(supabase.contains("Algorithm::HS256, Algorithm::ES256, Algorithm::RS256"));
    assert!(!supabase.contains("OIDC_ISSUER"));

    let oidc = render(&oidc_project());
    assert!(oidc.contains(
        "lookup(\"OIDC_ISSUER\").unwrap_or_else(|| \"https://auth.example.test\".to_string())"
    ));
    assert!(
        oidc.contains("vec![\"404445741147226115\".to_string(), \"second-audience\".to_string()]")
    );
    assert!(oidc.contains("\"https://auth.example.test/oauth/v2/keys\""));
    assert!(oidc.contains("algorithms: vec![Algorithm::RS256]"));
    assert!(oidc.contains("jwks_ttl_ms: 600 * 1000"));
    assert!(!oidc.contains("fn fetch_jwks_http(\n    jwks_url: &str,\n) -> Result<String, (StatusCode, Json<serde_json::Value>)> {\n    let url = worker::Url"));
}

#[test]
fn identity_values_that_would_break_the_rendered_literal_are_refused() {
    let table: codegraph_config::IdentityConfig =
        toml::from_str("preset = \"zitadel\"\nissuer = \"https://a\\\"b\"\naudience = [\"x\"]")
            .expect("identity table");
    let err = OidcSettings::from_config(&table).expect_err("a quote must be refused");
    assert!(err.to_string().contains("quote"), "{err}");
}

/// The KATs: the rendered verifier, compiled and run against real tokens.
#[test]
fn rendered_verifier_passes_the_token_kats() {
    let scratch = tempfile::tempdir().expect("scratch crate");
    let root = scratch.path();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::create_dir_all(root.join("tests")).unwrap();
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"jwt-verify-kat\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
         [dependencies]\n\
         axum = \"0.8\"\n\
         jsonwebtoken = { version = \"12\", features = [\"rust_crypto\"] }\n\
         reqwest = { version = \"0.13\", default-features = false }\n\
         serde_json = \"1\"\n\
         tokio = { version = \"1\", features = [\"full\"] }\n\n[workspace]\n",
    )
    .unwrap();
    fs::write(
        root.join("src/lib.rs"),
        "pub mod supabase;\npub mod oidc;\n",
    )
    .unwrap();
    fs::write(
        root.join("src/supabase.rs"),
        render(&ProjectConfig::default()),
    )
    .unwrap();
    fs::write(root.join("src/oidc.rs"), render(&oidc_project())).unwrap();
    fs::write(
        root.join("tests/kat.rs"),
        fs::read_to_string(fixtures().join("kat.rs")).unwrap(),
    )
    .unwrap();

    let target = std::env::temp_dir().join("codegraph-jwt-verify-target");
    let out = Command::new("cargo")
        .current_dir(root)
        .args(["test", "--quiet"])
        .env("CARGO_TARGET_DIR", &target)
        .env("JWT_VERIFY_FIXTURES", fixtures())
        .output()
        .expect("cargo must run");
    assert!(
        out.status.success(),
        "the verifier KATs failed:\n--- stdout\n{}\n--- stderr\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
