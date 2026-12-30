//! Identity + API-key administration routes (issue #993, epic #578).
//!
//! The generated monolith carries `GET /api/{v}/auth/whoami` and
//! `/api/{v}/api-keys` (list / mint / revoke), their SQL
//! (`0011_api_keys_admin.sql`), their OpenAPI registration and a hurl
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
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("pipeline run must succeed");
    (root, output)
}

/// Generate the fixture under the `workers-cornucopia` profile (issue
/// #1094), with the hurl contract added to its plan and its
/// `domain_types_base` pointed inside the temp root.
async fn generate_workers() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    let mox = root.path().join("model/inventory.mox");
    fs::write(&mox, MOX).unwrap();
    let profiles = fs::read_to_string("../../profiles.toml").unwrap();
    let base = "domain_types_base = \"crates/hr-domain-types\"";
    assert!(profiles.contains(base));
    let domain_types = root.path().join("domain-types");
    let profiles = profiles
        .replacen(
            base,
            &format!("domain_types_base = {:?}", domain_types.to_string_lossy()),
            1,
        )
        .replacen(
            "    \"report_views\", \"openapi\",\n]\noutput = \"review/generated-candidate/\"",
            "    \"report_views\", \"openapi\", \"hurl_contract\",\n]\noutput = \"review/generated-candidate/\"",
            1,
        );
    assert!(profiles.contains("\"hurl_contract\",\n]\noutput"));
    let profiles_path = root.path().join("profiles.toml");
    fs::write(&profiles_path, profiles).unwrap();
    let config = root.path().join("domains.toml");
    let output = root.path().join("generated");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: "workers-cornucopia",
            profiles_config_path: Some(profiles_path),
            no_post_gen: true,
            ..Default::default()
        },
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
        r#"info.may_administer("api_keys", "API keys", action)"#,
    ] {
        assert!(
            routes.contains(needle),
            "auth_routes.rs lacks {needle}:\n{routes}"
        );
    }

    let migration = read(&output, "migrations/0011_api_keys_admin.sql");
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

/// Issue #1092: a JWT session names the organization it acts for with
/// `X-Organization-Id`. The middleware resolves it in the same single round
/// trip, an API key refuses a header naming another org, the switcher can
/// list the memberships, and the hurl contract pins the 200/403/400 legs.
#[tokio::test]
async fn active_organization_selector_is_wired_end_to_end() {
    let (_root, output) = generate(false).await;

    let middleware = read(&output, "src/middleware/mod.rs");
    // The default `[rbac]` hierarchy declares no `admin`: the top role.
    assert!(middleware.contains(r#"const ADMIN_ROLES: &[&str] = &["owner"];"#));
    for needle in [
        r#"pub const ORGANIZATION_HEADER: &str = "x-organization-id";"#,
        "let requested_org = requested_organization(request.headers())?;",
        r#""SELECT public.resolve_jwt_context_for_org($1, $2) as ctx""#,
        "[user_id.into(), requested_org.into()]",
        r#"ctx_json.get("forbidden").and_then(|v| v.as_bool()) == Some(true)"#,
        "if org != info.organization_id {",
        "reject_bad_request(\"X-Organization-Id is not a valid UUID\")",
    ] {
        assert!(
            middleware.contains(needle),
            "middleware lacks {needle}:\n{middleware}"
        );
    }
    // Still exactly one identity round trip on the JWT path.
    assert!(!middleware.contains("resolve_user_org("));

    let migration = read(&output, "migrations/0016_active_org.sql");
    assert!(
        migration
            .contains("FUNCTION public.resolve_jwt_context_for_org(p_user_id uuid, p_org_id uuid)")
    );
    assert!(migration.contains("FUNCTION public.list_user_memberships()"));

    let routes = read(&output, "src/api/auth_routes.rs");
    assert!(routes.contains(r#".route("/auth/memberships", axum::routing::get(memberships))"#));
    assert!(routes.contains("SELECT public.list_user_memberships() AS row"));
    let openapi = read(&output, "src/api/openapi/all.rs");
    assert!(openapi.contains("crate::api::auth_routes::memberships,"));

    let hurl = read(&output, "hurl/05_api_keys.hurl");
    for needle in [
        "X-Organization-Id: {{own_organization_id}}",
        "X-Organization-Id: 00000000-0000-0000-0000-000000000000\n\nHTTP 403",
        "X-Organization-Id: not-a-uuid\n\nHTTP 400",
        "/auth/memberships",
    ] {
        assert!(
            hurl.contains(needle),
            "05_api_keys.hurl lacks {needle}:\n{hurl}"
        );
    }
}

#[tokio::test]
async fn auth_api_routes_opt_out_removes_every_surface() {
    let (_root, output) = generate(true).await;
    assert!(!output.join("src/api/auth_routes.rs").exists());
    assert!(!output.join("migrations/0011_api_keys_admin.sql").exists());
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
        crate::api::auth_routes::memberships,
        crate::api::auth_routes::list_api_keys,
        crate::api::auth_routes::create_api_key,
        crate::api::auth_routes::revoke_api_key,
    ),
    components(schemas(
        crate::api::auth_routes::Whoami,
        crate::api::auth_routes::WhoamiApiKey,
        crate::api::auth_routes::WhoamiResponse,
        crate::api::auth_routes::Membership,
        crate::api::auth_routes::MembershipListResponse,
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
    let admin = codegraph_generate::render_template_with_project(
        &tera,
        "scaffold/admin_access.tera",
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
        ("src/middleware.rs", format!("{PIN_MIDDLEWARE_RS}{admin}")),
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

/// Issue #1094: `/auth/*` and `/api-keys` name no domain, so under the
/// workers topology the GATEWAY serves them (before, the gateway forwarded
/// `/api/v1/auth/memberships` to a non-existent `AUTH` binding: 404). The
/// gateway carries the routes, their OpenAPI document and the platform
/// binding, the `0011` key-admin functions ship, and the hurl contract the
/// monolith runs (`05_api_keys.hurl`) runs through the gateway too.
#[tokio::test]
async fn workers_gateway_serves_the_auth_routes() {
    let (_root, output) = generate_workers().await;

    let routes = read(&output, "workers/gateway/src/auth_routes.rs");
    for needle in [
        r#""/api/v1/auth/whoami""#,
        r#""/api/v1/auth/memberships""#,
        r#""/api/v1/api-keys""#,
        r#""/api/v1/api-keys/{id}""#,
        "SELECT public.list_user_memberships() AS row",
        r#"info.may_administer("api_keys", "API keys", action)"#,
    ] {
        assert!(
            routes.contains(needle),
            "auth_routes.rs lacks {needle}:\n{routes}"
        );
    }
    let worker = read(&output, "workers/gateway/src/worker.rs");
    assert!(worker.contains("crate::auth_routes::auth_routes()"));
    assert!(worker.contains("crate::openapi::serve(None"));
    let wrangler = read(&output, "workers/gateway/wrangler.toml");
    assert!(wrangler.contains("binding = \"PLATFORM_DB\""), "{wrangler}");

    let migration = read(&output, "migrations/0011_api_keys_admin.sql");
    assert!(migration.contains("FUNCTION public.mint_api_key("));
    assert!(output.join("migrations/0016_active_org.sql").exists());

    let hurl = read(&output, "hurl/05_api_keys.hurl");
    for needle in [
        "/api/v1/auth/memberships",
        "/api/v1/auth/whoami",
        "/api/v1/api-keys",
    ] {
        assert!(hurl.contains(needle), "05_api_keys.hurl lacks {needle}");
    }
    // The monolith route module is never emitted under workers.
    assert!(!output.join("src/api/auth_routes.rs").exists());
}

/// Issue #1106: under the workers topology every auth check reads through a
/// cache-disabled Hyperdrive config, the usage log is written in
/// `ctx.wait_until` after the response, and the fast key check ships.
#[tokio::test]
async fn workers_auth_reads_the_cache_disabled_source() {
    let (_root, output) = generate_workers().await;
    let gateway = read(&output, "workers/gateway/src/worker.rs");
    for needle in [
        r#".hyperdrive("PLATFORM_DB_NOCACHE")"#,
        ".with_fresh_client_source(fresh)",
        ".remove::<crate::middleware::PendingUsageLog>()",
        "ctx.wait_until(log.write());",
    ] {
        assert!(
            gateway.contains(needle),
            "the gateway lacks {needle}:\n{gateway}"
        );
    }
    let wrangler = read(&output, "workers/gateway/wrangler.toml");
    assert!(
        wrangler.contains("binding = \"PLATFORM_DB_NOCACHE\""),
        "{wrangler}"
    );
    let middleware = read(&output, "workers/gateway/src/middleware.rs");
    // The default `[rbac]` hierarchy declares no `admin`: the top role.
    assert!(middleware.contains(r#"const ADMIN_ROLES: &[&str] = &["owner"];"#));
    assert!(
        !middleware.contains(".client_source\n") && middleware.contains(".fresh_client_source"),
        "{middleware}"
    );
    let workers = std::fs::read_dir(output.join("workers"))
        .unwrap()
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.join("src/middleware.rs").exists() && !p.ends_with("gateway"))
        .collect::<Vec<_>>();
    assert!(!workers.is_empty(), "no domain worker generated");
    for worker in workers {
        let entry = std::fs::read_to_string(worker.join("src/worker.rs")).unwrap();
        assert!(
            entry.contains("ctx.wait_until(log.write());"),
            "{}: the fetch handler writes the usage log after the response",
            worker.display()
        );
        let wrangler = std::fs::read_to_string(worker.join("wrangler.toml")).unwrap();
        assert!(
            wrangler.contains("_NOCACHE\""),
            "{}: every worker binds the cache-disabled config:\n{wrangler}",
            worker.display()
        );
    }
    let digest = read(&output, "migrations/0017_api_key_digest.sql");
    assert!(digest.contains("WHERE key_digest = v_digest AND is_active = TRUE"));
}
