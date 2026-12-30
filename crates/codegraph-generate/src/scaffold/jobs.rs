//! `src/jobs.rs` of a generated crate: the rules its durable background jobs
//! (operations, case tasks, webhook deliveries) share.

use std::path::Path;

use crate::ProjectConfig;
use crate::error::Result;
use crate::output::render_template_with_project;
use crate::traits::GeneratedFile;

/// The module, for a crate that runs some background job.
pub fn module(
    tera: &tera::Tera,
    project: &ProjectConfig,
    crate_root: &Path,
) -> Result<GeneratedFile> {
    Ok(GeneratedFile {
        path: crate_root.join("src").join("jobs.rs"),
        content: render_template_with_project(
            tera,
            "scaffold/jobs.tera",
            &serde_json::json!({}),
            project,
        )?,
    })
}
