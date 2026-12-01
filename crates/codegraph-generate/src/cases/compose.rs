//! The `dockerCompose` projection (issue #878, epic #872 C6):
//! `docker-compose.yml` + the `Dockerfile` it builds, emitted ONLY when the
//! case-hosting component's selected deployment targets `dockerCompose`
//! ([`super::deploy`]). Rendered from `templates/cases/{docker_compose,
//! dockerfile}.tera`.
//!
//! Services: the hosting component (the app, running the case engine
//! in-host) and its database component (the Supabase Postgres image, which
//! ships `pgmq`). The service names, the app port (`port` setting) and the
//! app's `env { … }` block come from the `.deploy` model.

use serde::Serialize;

use super::deploy::CaseDeployment;
use crate::error::Error;
use codegraph_core::types::DeployValueNode;

/// The compose file name (at the app root).
pub const COMPOSE_FILE: &str = "docker-compose.yml";

/// The Dockerfile the app service builds.
pub const DOCKERFILE: &str = "Dockerfile";

/// The port the app listens on when the `.deploy` declares none.
pub const DEFAULT_APP_PORT: i64 = 3000;

/// The Rust image tag the Dockerfile builds with — the workspace toolchain
/// pin (`rust-toolchain.toml`), kept in step by a test.
pub const RUST_IMAGE_VERSION: &str = "1.100.0";

#[derive(Serialize)]
struct ComposeContext<'a> {
    project_name: String,
    app_name: &'a str,
    deployment: &'a str,
    profile: &'a str,
    app_service: String,
    db_service: String,
    case_store: &'a str,
    port: i64,
    env: Vec<EnvPair>,
    rust_version: &'a str,
}

#[derive(Serialize)]
struct EnvPair {
    name: String,
    value: String,
}

/// A compose service name: lower-case `[a-z0-9_-]`.
fn service_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}

/// A YAML double-quoted scalar body.
fn yaml_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn context<'a>(deployment: &'a CaseDeployment, app_name: &'a str) -> ComposeContext<'a> {
    let port = match deployment.settings.get("port") {
        Some(DeployValueNode::Int(port)) if (1..=65_535).contains(port) => *port,
        _ => DEFAULT_APP_PORT,
    };
    ComposeContext {
        project_name: service_name(app_name),
        app_name,
        deployment: &deployment.deployment,
        profile: &deployment.profile,
        app_service: service_name(&deployment.component),
        db_service: deployment
            .database
            .as_ref()
            .map(|(name, _)| service_name(name))
            .unwrap_or_else(|| "db".to_string()),
        case_store: &deployment.case_store,
        port,
        env: deployment
            .env
            .iter()
            .filter(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            })
            .map(|(name, value)| EnvPair {
                name: name.clone(),
                value: yaml_escape(value),
            })
            .collect(),
        rust_version: RUST_IMAGE_VERSION,
    }
}

/// Render `docker-compose.yml` for the `dockerCompose` deployment.
pub fn compose_file(
    tera: &tera::Tera,
    deployment: &CaseDeployment,
    app_name: &str,
) -> Result<String, Error> {
    crate::output::render_template(
        tera,
        "cases/docker_compose.tera",
        &context(deployment, app_name),
    )
}

/// Render the `Dockerfile` the app service builds.
pub fn dockerfile(
    tera: &tera::Tera,
    deployment: &CaseDeployment,
    app_name: &str,
) -> Result<String, Error> {
    crate::output::render_template(
        tera,
        "cases/dockerfile.tera",
        &context(deployment, app_name),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn deployment() -> CaseDeployment {
        CaseDeployment {
            deployment: "local".into(),
            profile: "compose".into(),
            target: "dockerCompose".into(),
            component: "api".into(),
            case_store: "postgres".into(),
            settings: BTreeMap::from([("port".to_string(), DeployValueNode::Int(18082))]),
            env: vec![
                ("LOG_LEVEL".into(), "info".into()),
                ("QUOTE".into(), "a\"b".into()),
                ("bad name".into(), "x".into()),
            ],
            database: Some(("db".into(), BTreeMap::new())),
        }
    }

    #[test]
    fn compose_carries_the_app_the_supabase_postgres_and_the_deploy_settings() {
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let text = compose_file(&tera, &deployment(), "support-desk").unwrap();
        assert!(text.contains("name: support-desk"));
        assert!(text.contains("  db:\n    image: public.ecr.aws/supabase/postgres:17.6.1.132"));
        assert!(text.contains("  api:\n    build:"));
        assert!(text.contains(
            "DATABASE_URL: postgres://postgres:${POSTGRES_PASSWORD:-postgres}@db:5432/postgres"
        ));
        assert!(text.contains("BIND_ADDR: 0.0.0.0:18082"));
        assert!(text.contains("\"${APP_PORT:-18082}:18082\""));
        assert!(text.contains("LOG_LEVEL: \"info\""));
        assert!(text.contains("QUOTE: \"a\\\"b\""));
        assert!(!text.contains("bad name"));
        assert!(text.contains("condition: service_healthy"));
        assert!(text.contains("pgmq"));
        let docker = dockerfile(&tera, &deployment(), "support-desk").unwrap();
        assert!(docker.contains("FROM rust:1.100.0-bookworm AS build"));
        assert!(docker.contains("cargo build --release --bin support-desk"));
        assert!(docker.contains("COPY migrations /app/migrations"));
    }

    #[test]
    fn the_rust_image_follows_the_toolchain_pin() {
        let toolchain = include_str!("../../../../rust-toolchain.toml");
        assert!(
            toolchain.contains(&format!("channel = \"{RUST_IMAGE_VERSION}\"")),
            "bump RUST_IMAGE_VERSION with rust-toolchain.toml"
        );
    }
}
