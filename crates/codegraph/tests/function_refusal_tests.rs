//! Hand-written HTTP functions: refusals and Workers support (issue #1131).
//!
//! - `manual_endpoints_answer_refusals_over_http`: the emitted handler,
//!   context and trait run in a scratch crate against a hand-written
//!   `manual.rs`. A typed refusal answers its own status and code, any other
//!   error answers 500 without its text, and both use the error body every
//!   other route uses. The `manual.rs` still returns `Result<T, String>`.
//! - `openapi_documents_the_refusal_and_the_failure`: the annotation.
//! - `dsl_only_http_functions_generate_the_same_bytes`: a project with no
//!   hand-written function keeps its output.
//! - `workers_refuse_sql_and_external_functions_by_name`: run path.
//!
//! ```text
//! cargo test -p codegraph --test function_refusal_tests
//! ```

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const MODEL: &str = r#"namespace gen.store

type WidgetType:
	label string (1..1)

func SurchargeFor: <"price surcharge">
	inputs:
		amount number (1..1)
	output:
		result number (1..1)

	set result:
		amount + 1.0

func HandSet: <"hand-owned amount">
	inputs:
		amount number (1..1)
	output:
		result number (1..1)

	set result:
		amount
"#;

const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.store]
label = "Store"
schema_dir = "store"
postgres_schema = "store"
entities = ["WidgetType"]
"#;

const MANUAL_HTTP: &str = r#"
[functions."HandSet"]
implementation = "manual"
exposure = "http"
"#;

const MONOLITH_PROFILE: &str = r#"
[profiles.default.meta]
name = "function-refusal"
version = "1.0.0"
description = "hand-written function refusals"

[profiles.default.features]
rosetta_backend = true

[profiles.default.api]
generators = ["dto", "sea_orm_entity", "ddl", "functions", "router", "openapi", "errors"]
"#;

const WORKERS_PROFILE: &str = r#"
[profiles.default.meta]
name = "function-refusal"
version = "1.0.0"
description = "hand-written function refusals"

[profiles.default.features]
rosetta_backend = true
persistence_provider = "cornucopia"
deployment_topology = "workers"

[profiles.default.api]
generators = ["dto", "ddl", "functions", "router", "errors"]
"#;

async fn generate(functions: &str, profile: &str) -> (tempfile::TempDir, Result<PathBuf, String>) {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        fs::write(&path, text).unwrap();
        path
    };
    let model = write("gen.rosetta", MODEL);
    let config = write("domains.toml", &format!("{DOMAINS}{functions}"));
    let profiles = write("profiles.toml", profile);
    let output = dir.path().join("generated");
    let result = codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            rosetta_files: &[model],
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .map(|_| output)
    .map_err(|e| e.to_string());
    (dir, result)
}

fn read(output: &Path, rel: &str) -> String {
    let path = output.join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// A consumer's `manual.rs`: the signature every existing file has.
const HAND_WRITTEN: &str = r#"
use super::{FunctionContext, ManualImpls};
use axum::http::StatusCode;

pub struct DefaultManualImpls;

#[async_trait::async_trait]
impl ManualImpls for DefaultManualImpls {
    async fn hand_set(&self, ctx: &FunctionContext, amount: f64) -> Result<f64, String> {
        match amount as i64 {
            1 => Err(ctx.refuse(StatusCode::NOT_FOUND, "RATE_NOT_FOUND", "no rate for 1")),
            2 => Err("password=hunter2 refused by db.internal".to_string()),
            // A refusal recorded and then dropped must not colour a later,
            // different failure.
            3 => {
                let _ = ctx.refuse(StatusCode::CONFLICT, "IGNORED", "handled");
                Err("a later failure".to_string())
            }
            // Only a 4xx is a refusal.
            4 => Err(ctx.refuse(StatusCode::OK, "NOT_AN_ERROR", "odd status")),
            _ => Ok(amount),
        }
    }
}
"#;

const SCRATCH_LIB: &str = r#"
pub mod error;
pub mod app_state {
    #[derive(Clone)]
    pub struct AppState {
        pub db: sea_orm::DatabaseConnection,
        pub store_manual_impls:
            Option<std::sync::Arc<dyn crate::domain::store::functions::ManualImpls>>,
    }
}
pub mod middleware {
    #[derive(Clone)]
    pub struct ApiKeyInfo {
        pub api_key_id: uuid::Uuid,
        pub organization_id: uuid::Uuid,
        pub user_id: uuid::Uuid,
        pub role: String,
    }
}
pub mod domain {
    pub mod store {
        pub mod functions;
    }
}
pub mod api {
    pub mod store {
        pub mod functions_api;
    }
}
"#;

const SCRATCH_TEST: &str = r#"
use axum::body::Body;
use axum::http::{Request, StatusCode};
use scratch::{app_state::AppState, middleware::ApiKeyInfo};
use tower::ServiceExt;

async fn call(amount: f64, registered: bool) -> (StatusCode, serde_json::Value) {
    let state = AppState {
        db: Default::default(),
        store_manual_impls: registered
            .then(scratch::domain::store::functions::provide::manual_impls),
    };
    let info = ApiKeyInfo {
        api_key_id: uuid::Uuid::nil(),
        organization_id: uuid::Uuid::nil(),
        user_id: uuid::Uuid::nil(),
        role: "owner".into(),
    };
    let app = scratch::api::store::functions_api::functions_routes()
        .layer(axum::Extension(info))
        .with_state(state);
    let response = app
        .oneshot(
            Request::post("/hand_set")
                .header("content-type", "application/json")
                .body(Body::from(format!("{{\"amount\": {amount}}}")))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65_536).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn answers() {
    let (status, body) = call(9.0, true).await;
    assert_eq!((status, &body["result"]), (StatusCode::OK, &serde_json::json!(9.0)));

    let (status, body) = call(1.0, true).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(
        body,
        serde_json::json!({ "error": { "code": "RATE_NOT_FOUND", "message": "no rate for 1" } })
    );

    for amount in [2.0, 3.0, 4.0] {
        let (status, body) = call(amount, true).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{amount}: {body}");
        assert_eq!(body["error"]["code"], "INTERNAL_ERROR", "{amount}: {body}");
        let text = body.to_string();
        for leaked in ["hunter2", "db.internal", "later failure", "odd status"] {
            assert!(!text.contains(leaked), "{amount} leaked `{leaked}`: {text}");
        }
    }

    let (status, body) = call(9.0, false).await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{body}");
    assert_eq!(body["error"]["code"], "NOT_IMPLEMENTED", "{body}");
}
"#;

const SCRATCH_CARGO: &str = r#"
[package]
name = "scratch"
version = "0.0.0"
edition = "2021"

[dependencies]
async-trait = "0.1"
axum = "0.8"
sea-orm = { version = "2", features = ["sqlx-postgres", "runtime-tokio-rustls"] }
thiserror = "2"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt"] }
tower = { version = "0.5", features = ["util"] }
tracing = "0.1"
utoipa = { version = "6", features = ["uuid"] }
uuid = { version = "1", features = ["serde", "v4"] }

[workspace]
"#;

#[tokio::test]
async fn manual_endpoints_answer_refusals_over_http() {
    let (_dir, output) = generate(MANUAL_HTTP, MONOLITH_PROFILE).await;
    let output = output.expect("the run succeeds");

    let scratch = tempfile::tempdir().unwrap();
    let write = |rel: &str, text: &str| {
        let path = scratch.path().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    };
    let functions = "src/domain/store/functions";
    for rel in [
        format!("{functions}/mod.rs"),
        format!("{functions}/provide.rs"),
        "src/api/store/functions_api.rs".to_string(),
    ] {
        write(&rel, &read(&output, &rel));
    }
    // `SurchargeFor` is a plain modeled function: its module rides along.
    write(
        &format!("{functions}/generated.rs"),
        &read(&output, &format!("{functions}/generated.rs")),
    );
    write(&format!("{functions}/manual.rs"), HAND_WRITTEN);
    let tera = codegraph_generate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let error = codegraph_generate::render_template_with_project(
        &tera,
        "scaffold/error.tera",
        &serde_json::Map::new(),
        &codegraph_generate::ProjectConfig::default(),
    )
    .unwrap();
    write("src/error.rs", &error);
    write("src/lib.rs", SCRATCH_LIB);
    write("tests/answers.rs", SCRATCH_TEST);
    write("Cargo.toml", SCRATCH_CARGO);

    let out = Command::new("cargo")
        .current_dir(scratch.path())
        .args(["test", "--quiet"])
        .env(
            "CARGO_TARGET_DIR",
            std::env::temp_dir().join("codegraph-function-refusal-target"),
        )
        .output()
        .expect("cargo must run");
    assert!(
        out.status.success(),
        "the emitted function endpoint must answer refusals:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[tokio::test]
async fn openapi_documents_the_refusal_and_the_failure() {
    let (_dir, output) = generate(MANUAL_HTTP, MONOLITH_PROFILE).await;
    let api = read(
        &output.expect("the run succeeds"),
        "src/api/store/functions_api.rs",
    );
    for expected in [
        "(status = \"4XX\", description = \"Refused by the function\", body = crate::error::ErrorResponse)",
        "(status = 500, description = \"The function failed\", body = crate::error::ErrorResponse)",
    ] {
        assert!(api.contains(expected), "missing {expected}:\n{api}");
    }
}

#[tokio::test]
async fn dsl_only_http_functions_generate_the_same_bytes() {
    let functions = "\n[functions.\"SurchargeFor\"]\nexposure = \"http\"\n";
    let (_dir, output) = generate(functions, MONOLITH_PROFILE).await;
    let api = read(
        &output.expect("the run succeeds"),
        "src/api/store/functions_api.rs",
    );
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/functions_api_dsl_only.rs.txt");
    if std::env::var_os("FUNCTIONS_API_BLESS").is_some() {
        fs::write(&fixture, &api).unwrap();
    }
    assert_eq!(api, fs::read_to_string(&fixture).unwrap());
}

#[tokio::test]
async fn workers_refuse_sql_and_external_functions_by_name() {
    for implementation in ["sql", "external"] {
        for exposure in ["internal", "http"] {
            let functions = format!(
                "\n[functions.\"HandSet\"]\nimplementation = \"{implementation}\"\n\
                 exposure = \"{exposure}\"\n"
            );
            let (dir, result) = generate(&functions, WORKERS_PROFILE).await;
            let error = result.expect_err("a Workers project cannot build this function");
            for part in ["HandSet", implementation, "workers", "manual"] {
                assert!(error.contains(part), "`{part}` missing: {error}");
            }
            assert!(
                !dir.path().join("generated/workers").exists(),
                "nothing is written"
            );
            // The monolith keeps both.
            generate(&functions, MONOLITH_PROFILE)
                .await
                .1
                .expect("the monolith supports it");
        }
    }
    generate(MANUAL_HTTP, WORKERS_PROFILE)
        .await
        .1
        .expect("manual functions work on Workers");
}
