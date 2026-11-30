//! The generated `src/cases/repository.rs`: `PgCaseRepository`, the
//! Postgres store over the engine's SYNCHRONOUS `cmmn_engine::CaseRepository`
//! port. Rendered from `templates/cases/repository.tera`.

use crate::error::Error;

/// The repository module's template.
pub const REPOSITORY_TEMPLATE: &str = "cases/repository.tera";

/// Render the generated `src/cases/repository.rs`.
pub fn case_repository_module(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, REPOSITORY_TEMPLATE, &serde_json::json!({}))
}
