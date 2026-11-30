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

/// The case-authorization migration (issue #877): its own numbered file,
/// because `024000_case_runtime.sql` must stay byte-stable once applied
/// (the boot runner hard-errors on a changed checksum). After the case
/// events band (`024100`).
pub const CASE_AUTHZ_MIGRATION_FILE: &str = "024200_case_authz.sql";

/// The case-authorization migration's template.
pub const AUTHZ_MIGRATION_TEMPLATE: &str = "cases/authz_migration.tera";

/// Render the case-authorization migration SQL (the API-key owner lookup
/// per-instance separation of duties resolves keys through).
pub fn case_authz_migration(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, AUTHZ_MIGRATION_TEMPLATE, &serde_json::json!({}))
}

/// Render the generated store migration SQL.
pub fn case_runtime_migration(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, MIGRATION_TEMPLATE, &serde_json::json!({}))
}
