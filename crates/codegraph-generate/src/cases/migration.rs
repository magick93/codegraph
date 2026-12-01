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

/// The case versioning + audit migration (issues #881 and #879): the
/// `(name, version, hash)` definition key and `platform.case_audit`. Its own
/// numbered file after the authz band (`024200`) and the B6 timers band
/// (`024300_case_timers.sql`), so every earlier case
/// band stays byte-stable.
pub const CASE_VERSIONING_MIGRATION_FILE: &str = "024400_case_versioning_audit.sql";

/// The versioning + audit migration's template.
pub const VERSIONING_MIGRATION_TEMPLATE: &str = "cases/versioning_migration.tera";

/// Render the case versioning + audit migration SQL.
pub fn case_versioning_migration(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, VERSIONING_MIGRATION_TEMPLATE, &serde_json::json!({}))
}
