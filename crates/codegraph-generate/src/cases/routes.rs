//! The generated case API (issue #874, epic #872 C2): `src/cases/routes.rs`
//! (the axum routes nested at `/api/{v}/cases`, rendered from
//! `templates/cases/router.tera`) and `src/cases/store.rs` (the store seam
//! the routes run against, `templates/cases/store.tera`).

use crate::error::Error;

/// The routes module's template.
pub const ROUTER_TEMPLATE: &str = "cases/router.tera";

/// The store seam's template.
pub const STORE_TEMPLATE: &str = "cases/store.tera";

/// The store connection pool's template.
pub const POOL_TEMPLATE: &str = "cases/pool.tera";

/// Render the generated `src/cases/pool.rs`.
pub fn case_pool_module(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, POOL_TEMPLATE, &serde_json::json!({}))
}

/// Render the generated `src/cases/routes.rs`.
pub fn case_routes_module(tera: &tera::Tera, api_version: &str) -> Result<String, Error> {
    crate::output::render_template(
        tera,
        ROUTER_TEMPLATE,
        &serde_json::json!({ "api_version": api_version }),
    )
}

/// Render the generated `src/cases/store.rs`.
pub fn case_store_module(tera: &tera::Tera) -> Result<String, Error> {
    crate::output::render_template(tera, STORE_TEMPLATE, &serde_json::json!({}))
}
