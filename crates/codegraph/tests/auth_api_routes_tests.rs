//! Identity + API-key administration routes (issue #993, epic #578).
//!
//! The generated monolith carries `GET /api/{v}/auth/whoami` and
//! `/api/{v}/api-keys` (list / mint / revoke), their SQL
//! (`0002_api_keys_admin.sql`), their OpenAPI registration and a hurl
//! contract — on by default, off with `auth_api_routes = false`.
//!
//! - `auth_api_routes_ship_with_the_default_profile` / `…_opt_out_…`: the
//!   driver emits the route module, the migration, the server merge and the
//!   OpenAPI registration, and a profile can switch all of it off.
//! - `emitted_auth_routes_compile_in_isolation`: the #551 pin — the emitted
//!   module compiles against the REAL `scaffold/error.tera` beside an OpenAPI
//!   probe carrying the registration the templates emit.
//!
//! The SQL half is live-gated by `codegraph-ops`'s
//! `authz_contract :: api_key_admin_functions_in_db`.
//!
//! ```text
//! cargo test -p codegraph --test auth_api_routes_tests
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph_generate::ProjectConfig;

const MOX: &str = r#"package inventory

/// A part.
class WidgetPartType {
    /// Part label.
    String label
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]
api_version = "v1"

[domains.inventory]
label = "Inventory"
schema_dir = "inventory"
postgres_schema = "inventory"
"#;

/// Generate the fixture with the workspace profiles, optionally with
/// `auth_api_routes = false` added to the default profile's features.
async fn generate(opt_out: bool) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    let mox = root.path().join("model/inventory.mox");
    fs::write(&mox, MOX).unwrap();
    let mut profiles = fs::read_to_string("../../profiles.toml").unwrap();
    if opt_out {
        let table = "[profiles.default.features]\n";
        assert!(profiles.contains(table));
        profiles = profiles.replacen(table, &format!("{table}auth_api_routes = false\n"), 1);
    }
    let profiles_path = root.path().join("profiles.toml");
    fs::write(&profiles_path, profiles).unwrap();
    let config = root.path().join("domains.toml");
    let output = root.path().join("generated");
    codegraph::driver::run(codegraph::driver::RunArgs {
        schemas: None,
        classifier: None,
        config_path: &config,
        output: &output,
        extension_points_path: None,
        integration_manifests: &[],
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(profiles_path),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: std::slice::from_ref(&mox),
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
    })
    .await
    .expect("pipeline run must succeed");
    (root, output)
}

fn read(output: &Path, rel: &str) -> String {
    fs::read_to_string(output.join(rel)).unwrap_or_else(|e| panic!("read {rel}: {e}"))
}

#[tokio::test]
async fn auth_api_routes_ship_with_the_default_profile() {
    let (_root, output) = generate(false).await;

    let routes = read(&output, "src/api/auth_routes.rs");
    for needle in [
        r#".route("/auth/whoami", axum::routing::get(whoami))"#,
        "axum::routing::get(list_api_keys).post(create_api_key)",
        r#".route("/api-keys/{id}", axum::routing::delete(revoke_api_key))"#,
        "public.mint_api_key($1, $2::jsonb, $3::text::timestamptz)",
        // The default `[rbac]` hierarchy declares no `admin`: the top role.
        r#"const ADMIN_ROLES: &[&str] = &["owner"];"#,
    ] {
        assert!(
            routes.contains(needle),
            "auth_routes.rs lacks {needle}:\n{routes}"
        );
    }

    let migration = read(&output, "migrations/0002_api_keys_admin.sql");
    assert!(migration.contains("FUNCTION public.mint_api_key("));

    let server = read(&output, "src/server.rs");
    assert!(
        server.contains(".merge(crate::api::auth_routes::auth_routes())"),
        "the routes ride the authenticated /api stack"
    );
    let merge = server
        .find(".merge(crate::api::auth_routes::auth_routes())")
        .unwrap();
    let auth_layer = server
        .find("crate::middleware::auth_middleware")
        .expect("the auth middleware layer");
    assert!(
        merge < auth_layer,
        "merged before the auth layer wraps the stack"
    );

    let openapi = read(&output, "src/api/openapi/all.rs");
    for item in [
        "crate::api::auth_routes::whoami,",
        "crate::api::auth_routes::list_api_keys,",
        "crate::api::auth_routes::create_api_key,",
        "crate::api::auth_routes::revoke_api_key,",
        "crate::api::auth_routes::CreateApiKeyRequest,",
    ] {
        assert!(openapi.contains(item), "openapi all.rs lacks {item}");
    }

    let api_mod = read(&output, "src/api/mod.rs");
    assert!(api_mod.contains("pub mod auth_routes;"));
    assert!(output.join("hurl/05_api_keys.hurl").exists());
}

#[tokio::test]
async fn auth_api_routes_opt_out_removes_every_surface() {
    let (_root, output) = generate(true).await;
    assert!(!output.join("src/api/auth_routes.rs").exists());
    assert!(!output.join("migrations/0002_api_keys_admin.sql").exists());
    assert!(!output.join("hurl/05_api_keys.hurl").exists());
    assert!(!read(&output, "src/server.rs").contains("auth_routes"));
    assert!(!read(&output, "src/api/openapi/all.rs").contains("auth_routes"));
}

/// PIN STUB: the routes read only the DB pool from AppState.
const PIN_APP_STATE_RS: &str = r#"//! PIN STUB — see scaffold/app_state.tera for the real module.

#[derive(Clone)]
pub struct AppState {
    pub db: sea_orm::DatabaseConnection,
}
"#;

/// PIN STUB: `AuthInfo` / `AuthMode` exactly as `scaffold/middleware.tera`
/// declares them.
const PIN_MIDDLEWARE_RS: &str = r#"//! PIN STUB — see scaffold/middleware.tera for the real module.

#[derive(Clone, Debug)]
pub struct AuthInfo {
    pub organization_id: uuid::Uuid,
    pub api_key_id: uuid::Uuid,
    pub user_id: uuid::Uuid,
    pub auth_mode: AuthMode,
    pub role: String,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug)]
pub enum AuthMode {
    Jwt { user_id: uuid::Uuid },
    ApiKey { api_key_id: uuid::Uuid, raw_key: String },
}
"#;

/// The registration `api/openapi_all.tera` emits for the routes, compiled
/// beside them. The template text is held to it by
/// `auth_api_routes_ship_with_the_default_profile`.
const OPENAPI_PROBE_RS: &str = r#"#[derive(utoipa::OpenApi)]
#[openapi(
    paths(
        crate::api::auth_routes::whoami,
        crate::api::auth_routes::list_api_keys,
        crate::api::auth_routes::create_api_key,
        crate::api::auth_routes::revoke_api_key,
    ),
    components(schemas(
        crate::api::auth_routes::Whoami,
        crate::api::auth_routes::WhoamiApiKey,
        crate::api::auth_routes::WhoamiResponse,
        crate::api::auth_routes::ApiKeyView,
        crate::api::auth_routes::ApiKeyListResponse,
        crate::api::auth_routes::CreateApiKeyRequest,
        crate::api::auth_routes::CreatedApiKey,
        crate::api::auth_routes::CreatedApiKeyResponse,
        crate::error::ErrorResponse,
    ))
)]
pub struct Probe;
"#;

#[tokio::test]
async fn emitted_auth_routes_compile_in_isolation() {
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let project = ProjectConfig::default();
    let routes = codegraph_generate::render_template_with_project(
        &tera,
        "api/auth_routes.tera",
        &serde_json::json!({ "admin_roles": ["owner", "manager"] }),
        &project,
    )
    .unwrap();
    let empty = serde_json::Map::new();
    let error_rs = codegraph_generate::render_template_with_project(
        &tera,
        "scaffold/error.tera",
        &empty,
        &project,
    )
    .unwrap();

    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let files = [
        (
            "src/lib.rs",
            "pub mod api {\n    pub mod auth_routes;\n}\npub mod app_state;\npub mod error;\n\
             pub mod middleware;\npub mod openapi_probe;\n"
                .to_string(),
        ),
        ("src/app_state.rs", PIN_APP_STATE_RS.to_string()),
        ("src/middleware.rs", PIN_MIDDLEWARE_RS.to_string()),
        ("src/error.rs", error_rs),
        ("src/api/auth_routes.rs", routes),
        ("src/openapi_probe.rs", OPENAPI_PROBE_RS.to_string()),
        (
            "Cargo.toml",
            "[package]\nname = \"auth_routes_pin\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n\
             [dependencies]\n\
             axum = { version = \"0.8\", features = [\"macros\"] }\n\
             chrono = { version = \"0.4\", features = [\"serde\"] }\n\
             sea-orm = { version = \"2\", features = [\"sqlx-postgres\", \"runtime-tokio-rustls\"] }\n\
             serde = { version = \"1\", features = [\"derive\"] }\n\
             serde_json = \"1\"\n\
             thiserror = \"2\"\n\
             tokio = { version = \"1\", features = [\"full\"] }\n\
             tracing = \"0.1\"\n\
             utoipa = { version = \"6\", features = [\"axum_extras\", \"uuid\"] }\n\
             uuid = { version = \"1\", features = [\"v4\", \"serde\"] }\n\n\
             [workspace]\n"
                .to_string(),
        ),
    ];
    for (path, content) in &files {
        let full = root.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }
    let out = Command::new("cargo")
        .current_dir(root)
        .args(["check", "--quiet"])
        .env(
            "CARGO_TARGET_DIR",
            std::env::temp_dir().join("codegraph-media-pin-target"),
        )
        .output()
        .expect("cargo must run");
    assert!(
        out.status.success(),
        "the emitted auth routes must compile:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
