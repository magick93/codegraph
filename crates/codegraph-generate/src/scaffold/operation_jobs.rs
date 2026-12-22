//! The background-operation plane of a generated crate (issue #1115): the
//! `operation_jobs` module and the job table's migration, emitted only when
//! some operation is configured `run = "background"`.

use std::collections::BTreeSet;
use std::path::Path;

use crate::ProjectConfig;
use crate::ddd::service_ops::JobTarget;
use crate::error::Result;
use crate::output::{render_template, render_template_with_project};
use crate::traits::GeneratedFile;

/// The Cloudflare Queue binding a domain worker sends and consumes jobs on.
pub const QUEUE_BINDING: &str = "OPERATION_QUEUE";

/// The job table's migration: a static file after the case bands.
const MIGRATION_FILE: &str = "026000_operation_jobs.sql";

/// The job table and the runner's functions.
pub fn migration(tera: &tera::Tera, output_dir: &Path) -> Result<GeneratedFile> {
    Ok(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join(MIGRATION_FILE),
        content: render_template(
            tera,
            "db/operation_jobs_migration.tera",
            &serde_json::json!({}),
        )?,
    })
}

/// `src/operation_jobs.rs` of one crate. `queue_binding` is set for a domain
/// worker, whose Cloudflare slice is woken by its queue.
pub fn module(
    tera: &tera::Tera,
    project: &ProjectConfig,
    targets: &[JobTarget],
    crate_root: &Path,
    queue_binding: Option<&str>,
) -> Result<GeneratedFile> {
    let domains: BTreeSet<&str> = targets.iter().map(|t| t.domain.as_str()).collect();
    Ok(GeneratedFile {
        path: crate_root.join("src").join("operation_jobs.rs"),
        content: render_template_with_project(
            tera,
            "scaffold/operation_jobs.tera",
            &serde_json::json!({
                "targets": targets,
                "domains": domains,
                "worker_queue_binding": queue_binding,
            }),
            project,
        )?,
    })
}
