//! `src/jobs.rs` of a generated crate: the rules its durable background jobs
//! (operations, case tasks, webhook deliveries) share, and how long finished
//! ones are kept.

use std::path::Path;

use codegraph_config::DomainConfig;

use crate::ProjectConfig;
use crate::error::Result;
use crate::output::render_template_with_project;
use crate::traits::GeneratedFile;

/// The module, for a crate that runs some background job. `domain` is set for a
/// domain worker, which cleans up after its own domain only.
pub fn module(
    tera: &tera::Tera,
    project: &ProjectConfig,
    config: &DomainConfig,
    domain: Option<&str>,
    crate_root: &Path,
) -> Result<GeneratedFile> {
    let mut retention: Vec<_> = config
        .domains
        .iter()
        .filter(|(name, _)| domain.is_none_or(|domain| domain == name.as_str()))
        .map(|(name, entry)| {
            // `Some(30)` and `None` read the same in Rust as `Debug` prints them.
            let literal = |days: Option<i32>| format!("{days:?}");
            serde_json::json!({
                "domain": name,
                "clear_input_days": literal(entry.retention.clear_input_after_days),
                "delete_days": literal(entry.retention.delete_after_days),
                "delete_failed_days": literal(entry.retention.delete_failed_after_days),
            })
        })
        .collect();
    retention.sort_by_key(|kept| kept["domain"].to_string());
    Ok(GeneratedFile {
        path: crate_root.join("src").join("jobs.rs"),
        content: render_template_with_project(
            tera,
            "scaffold/jobs.tera",
            &serde_json::json!({ "retention": retention }),
            project,
        )?,
    })
}
