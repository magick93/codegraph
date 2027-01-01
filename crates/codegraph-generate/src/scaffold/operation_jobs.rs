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

/// Cancelling and the finished event, which came after [`MIGRATION_FILE`] had
/// been applied.
const EVENTS_MIGRATION_FILE: &str = "028000_operation_events.sql";

/// Cleaning up finished jobs (issue #1145).
const RETENTION_MIGRATION_FILE: &str = "029000_operation_retention.sql";

/// The job table with the runner's functions, and what later joined it.
pub fn migrations(
    tera: &tera::Tera,
    project: &ProjectConfig,
    output_dir: &Path,
) -> Result<Vec<GeneratedFile>> {
    let root = crate::db::migrations_root(output_dir);
    let ctx = serde_json::json!({});
    Ok(vec![
        GeneratedFile {
            path: root.join(MIGRATION_FILE),
            content: render_template(tera, "db/operation_jobs_migration.tera", &ctx)?,
        },
        GeneratedFile {
            path: root.join(EVENTS_MIGRATION_FILE),
            content: render_template_with_project(
                tera,
                "db/operation_events_migration.tera",
                &ctx,
                project,
            )?,
        },
        GeneratedFile {
            path: root.join(RETENTION_MIGRATION_FILE),
            content: render_template_with_project(
                tera,
                "db/operation_retention_migration.tera",
                &ctx,
                project,
            )?,
        },
    ])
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
