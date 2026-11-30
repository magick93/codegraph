//! The generated `src/cases/mod.rs`: the embedded definition registry plus
//! `CaseRuntime` (fail-fast startup validation, the engine service over the
//! Postgres store). Rendered from `templates/cases/mod.tera`.

use serde::Serialize;

use super::{CaseEntry, case_file_stem};
use crate::error::Error;

/// The runtime module's template.
pub const RUNTIME_TEMPLATE: &str = "cases/mod.tera";

#[derive(Serialize)]
struct RuntimeEntry<'a> {
    name: &'a str,
    version: &'a str,
    stem: String,
}

#[derive(Serialize)]
struct RuntimeContext<'a> {
    /// Every case name, quoted and escaped for the emitted Rust string
    /// literal (`\"A\", \"B\"`).
    known: String,
    entries: Vec<RuntimeEntry<'a>>,
}

/// Render the generated `src/cases/mod.rs` for the embedded definitions.
pub fn case_runtime_module(tera: &tera::Tera, entries: &[CaseEntry]) -> Result<String, Error> {
    let known = entries
        .iter()
        .map(|entry| format!("\\\"{}\\\"", entry.name))
        .collect::<Vec<_>>()
        .join(", ");
    let context = RuntimeContext {
        known,
        entries: entries
            .iter()
            .map(|entry| RuntimeEntry {
                name: &entry.name,
                version: &entry.version,
                stem: case_file_stem(&entry.name),
            })
            .collect(),
    };
    crate::output::render_template(tera, RUNTIME_TEMPLATE, &context)
}
