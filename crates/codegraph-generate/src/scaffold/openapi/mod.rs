//! The Workers topology's OpenAPI document (issue #1130).
//!
//! Each domain worker carries its own document module
//! (`workers/{domain}/src/openapi.rs`, native builds only), built from the
//! same [`RouterContext`](crate::api::router::RouterContext) its router
//! renders from. The `{app}-openapi` crate compiles against every worker
//! behind the gateway and writes their merged document to
//! `workers/gateway/openapi.json`, which the gateway embeds.
//!
//! Why at build time: the workers' documents would grow every wasm bundle,
//! and merging them per request makes the document slow, and partial while a
//! worker is down.

use std::path::Path;

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use super::worker::{WorkerDomain, WorkerScaffoldContext};
use crate::error::Result;
use crate::traits::GeneratedFile;
use crate::{GenerationEntry, ProjectConfig, render_template_with_project};

#[cfg(test)]
mod merge;
#[cfg(test)]
mod select;
#[cfg(test)]
mod tests;

/// Compiled into the dump crate.
const MERGE_RS: &str = include_str!("merge.rs");
/// Compiled into the gateway.
const SELECT_RS: &str = include_str!("select.rs");

/// What `openapi.json` holds until the dump crate has run. It has no `paths`,
/// which the gateway answers with a 503 naming the command.
const PLACEHOLDER: &str =
    "{\"x-codegraph\":\"written by the openapi-dump crate, see its main.rs\"}\n";

/// The package that writes the document.
pub fn crate_name(app_name: &str) -> String {
    format!("{app_name}-openapi")
}

/// The routes of this run that no document describes, each with its reason.
pub fn omissions(config: &DomainConfig, domains: &[WorkerDomain]) -> Vec<String> {
    let mut out = Vec::new();
    for domain in domains.iter().filter(|domain| domain.in_gateway) {
        let entry = config.domains.get(&domain.name);
        if entry.is_some_and(|entry| entry.custom_routes) {
            out.push(format!(
                "the hand-written routes of /{} (custom_routes)",
                domain.name
            ));
        }
    }
    out
}

/// One `src/openapi.rs` per worker behind the gateway, the dump crate, and
/// the gateway's side.
pub async fn files(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
    tera: &tera::Tera,
    project: &ProjectConfig,
    ctx: &WorkerScaffoldContext,
    workers_dir: &Path,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    for domain in &ctx.domains {
        let webhooks = ctx.webhook_host_binding.as_deref() == Some(domain.binding.as_str());
        let document = crate::api::openapi::worker_document(
            db,
            config,
            generation_order,
            tera,
            project,
            &domain.name,
            webhooks,
        )
        .await?;
        files.push(GeneratedFile {
            path: workers_dir.join(&domain.name).join("src/openapi.rs"),
            content: document,
        });
    }

    // The cases worker is TypeScript, so its document is generated whole.
    let cases = match ctx.cases_worker {
        Some(_) => {
            let mut names: Vec<String> = crate::cases::collect_case_specs(db)
                .await?
                .into_iter()
                .map(|spec| spec.name)
                .collect();
            names.sort();
            Some(crate::cases::openapi::document(
                &project.identity.api_version,
                &names,
                crate::cases::workflows_core::is_compiled(project),
            ))
        }
        None => None,
    };

    let mut push = |path: &str, content: String| {
        files.push(GeneratedFile {
            path: workers_dir.join(path),
            content,
        });
    };
    let render = |template: &str| render_template_with_project(tera, template, ctx, project);
    push(
        "openapi-dump/Cargo.toml",
        render("scaffold/openapi_dump/cargo_toml.tera")?,
    );
    push(
        "openapi-dump/src/main.rs",
        render("scaffold/openapi_dump/main.tera")?,
    );
    push("openapi-dump/src/merge.rs", MERGE_RS.to_string());
    if let Some(document) = &cases {
        push("openapi-dump/cases.json", format!("{document:#}\n"));
    }
    push(
        "gateway/src/openapi.rs",
        render("scaffold/gateway_openapi_document.tera")?,
    );
    push("gateway/src/openapi_select.rs", SELECT_RS.to_string());
    push("gateway/openapi.json", PLACEHOLDER.to_string());
    Ok(files)
}
