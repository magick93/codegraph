//! The case store migration (`migrations/024000_case_runtime.sql`): the
//! instance snapshot plus the queryable projections, with tenant RLS.
//! Rendered from `templates/cases/migration.tera`.

use crate::error::Error;

/// The static migration band (after `023000_media_storage.sql`).
pub const CASE_RUNTIME_MIGRATION_BAND: u32 = 24_000;

/// The migration file name.
pub const CASE_RUNTIME_MIGRATION_FILE: &str = "024000_case_runtime.sql";

/// The migration's template.
pub const MIGRATION_TEMPLATE: &str = "cases/migration.tera";

/// Render the generated store migration SQL.
pub fn case_runtime_migration(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, MIGRATION_TEMPLATE, &serde_json::json!({}))
}
