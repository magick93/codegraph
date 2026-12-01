//! The generated `src/cases/mod.rs`: the embedded definition registry plus
//! `CaseRuntime` (fail-fast startup validation, the engine service over the
//! Postgres store). Rendered from `templates/cases/mod.tera`.

use serde::Serialize;

use super::versions::{VersionPlan, VersionedCase};
use super::{CaseEntry, case_file_stem};
use crate::error::Error;

/// The runtime module's template.
pub const RUNTIME_TEMPLATE: &str = "cases/mod.tera";

#[derive(Serialize)]
struct RuntimeEntry<'a> {
    name: &'a str,
    version: &'a str,
    release: Option<&'a str>,
    latest: bool,
    /// The static-surface key (issue #881 review H2).
    surface: String,
    /// The embedded definition's file stem under `definitions/`.
    file: String,
}

#[derive(Serialize)]
struct RuntimeContext<'a> {
    /// Every case name, quoted and escaped for the emitted Rust string
    /// literal (`\"A\", \"B\"`).
    known: String,
    entries: Vec<RuntimeEntry<'a>>,
    /// Whether an embedded `.dmn` decision model exists (issue #875).
    has_decisions: bool,
    /// Whether `domains.toml` declares a case migration (issue #881).
    has_migrations: bool,
}

/// The `definitions/` file stem of one deployed version: the latest keeps
/// `{case}` (the pre-versioning name), an older one is `{case}_{hash}`.
pub fn definition_file(case: &str, hash: &str, latest: bool) -> String {
    if latest {
        case_file_stem(case)
    } else {
        format!("{}_{hash}", case_file_stem(case))
    }
}

/// Render the generated `src/cases/mod.rs` for one version per case.
pub fn case_runtime_module(
    tera: &tera::Tera,
    entries: &[CaseEntry],
    has_decisions: bool,
) -> Result<String, Error> {
    case_runtime_module_versioned(tera, &VersionPlan::single(entries), has_decisions)
}

/// Render the generated `src/cases/mod.rs` embedding every deployed version
/// of every case (issue #881).
pub fn case_runtime_module_versioned(
    tera: &tera::Tera,
    plan: &VersionPlan,
    has_decisions: bool,
) -> Result<String, Error> {
    let known = plan
        .cases
        .iter()
        .map(|case| format!("\\\"{}\\\"", case.name))
        .collect::<Vec<_>>()
        .join(", ");
    let entries = plan
        .cases
        .iter()
        .flat_map(|case: &VersionedCase| {
            let last = case.versions.len().saturating_sub(1);
            case.versions
                .iter()
                .enumerate()
                .map(move |(index, version)| RuntimeEntry {
                    name: &case.name,
                    version: &version.hash,
                    release: version.release.as_deref(),
                    latest: index == last,
                    surface: if index == last {
                        case.name.clone()
                    } else {
                        super::versions::surface_key(&case.name, &version.hash)
                    },
                    file: definition_file(&case.name, &version.hash, index == last),
                })
        })
        .collect();
    let context = RuntimeContext {
        known,
        entries,
        has_decisions,
        has_migrations: !plan.migrations.is_empty(),
    };
    crate::output::render_template(tera, RUNTIME_TEMPLATE, &context)
}

/// The migrations registry's template (issue #881).
pub const MIGRATIONS_TEMPLATE: &str = "cases/migrations_mod.tera";

/// The write-once migration hook's template (issue #881).
pub const MIGRATION_HOOK_TEMPLATE: &str = "cases/migration_hook.tera";

/// Render the generated `src/cases/migrations/mod.rs`.
pub fn case_migrations_module(tera: &tera::Tera, plan: &VersionPlan) -> Result<String, Error> {
    crate::output::render_template(
        tera,
        MIGRATIONS_TEMPLATE,
        &serde_json::json!({ "migrations": plan.migrations }),
    )
}

/// Render one write-once migration hook scaffold.
pub fn case_migration_hook(
    tera: &tera::Tera,
    migration: &super::versions::PlannedMigration,
) -> Result<String, Error> {
    crate::output::render_template(
        tera,
        MIGRATION_HOOK_TEMPLATE,
        &serde_json::json!({ "migration": migration }),
    )
}
