//! Case definition versioning (issue #881, epic #872 C9).
//!
//! Cases are long-running: an instance started under one definition may
//! still be open when the definition changes. The generator therefore keeps
//! EVERY deployed definition: a committed `cases.lock.json` beside the
//! generated output records each case's deployed versions (oldest first,
//! the last one current), and the runtime embeds one engine per version —
//! a running instance stays pinned to the `definition_version` it started
//! on, a new instance starts on the latest.
//!
//! A changed definition is classified by the ONE upstream classification,
//! `phero_backend_cmmn::compat::{classify, check_versions}` (CM7,
//! pherolang#431), against the lock's latest version:
//!
//! - a version-rule violation (CV6: a breaking change under an unchanged
//!   major; CV7: a breaking change between unversioned definitions) is
//!   refused, named;
//! - a BREAKING change (by the CV1–CV5 classification) is refused unless
//!   `domains.toml` declares the migration
//!   (`[[cases.migrations]] case/from/to`) — the declaration is what makes
//!   the generator scaffold its write-once migration hook
//!   (`src/cases/migrations/{case}_{from}_{to}.rs`, mapping the old plan
//!   items onto the new definition);
//! - a case gone from the model while the lock still pins it is refused
//!   (running instances would have no definition — CV1).
//!
//! The refusal surface is [`case_version_refusals`], run by the driver
//! BEFORE any tree is written; the generator re-plans and refuses too.
//!
//! The report glue mirrors the upstream CLI's `artifact check --against`
//! (`crates/phero-cli/src/commands/artifact.rs::report_compatibility` at
//! pherolang 4168a7a), which is private to that binary — copied here
//! adapted to a refusal list rather than stdout/stderr lines. Upstream gap:
//! make that glue a public `phero_backend_cmmn::compat` function.

use std::collections::BTreeSet;
use std::path::Path;

use codegraph_config::CaseMigrationDecl;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use phero_backend_cmmn::compat::{Impact, check_versions, classify};
use phero_ir::cmmn::CaseDef;
use serde::{Deserialize, Serialize};

use super::{CaseEntry, case_file_stem};

/// The lock file name, beside the generated output root.
pub const CASES_LOCK_FILE: &str = "cases.lock.json";

/// The lock document's format version.
pub const CASES_LOCK_FORMAT: u32 = 1;

/// The committed record of every deployed case definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CasesLock {
    /// [`CASES_LOCK_FORMAT`].
    pub format: u32,
    /// One entry per case, in model order.
    pub cases: Vec<LockedCase>,
}

/// One case's deployed versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedCase {
    /// The case name.
    pub name: String,
    /// Every deployed version, oldest first; the last is current.
    pub versions: Vec<LockedVersion>,
}

/// One deployed definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedVersion {
    /// The `version "X.Y.Z"` the case declared, as written.
    #[serde(default)]
    pub version: Option<String>,
    /// FNV-1a 64-bit hex of [`Self::definition`] — the `definition_version`
    /// an instance records.
    pub hash: String,
    /// The phero-ir `CaseDef` (the classification input).
    pub case_def: serde_json::Value,
    /// The engine-ready `CaseDefinition` JSON, verbatim (the bytes the
    /// runtime embeds for instances pinned to this version).
    pub definition: String,
}

/// One version the runtime embeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployedVersion {
    /// The declared release (`version "X.Y.Z"`), when the case declares one.
    pub release: Option<String>,
    /// The definition hash (the pinned `definition_version`).
    pub hash: String,
    /// The engine definition JSON.
    pub definition_json: String,
}

/// One case and every version the runtime embeds (oldest first).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionedCase {
    /// The case name.
    pub name: String,
    /// Oldest first; the last is the latest (new instances start on it).
    pub versions: Vec<DeployedVersion>,
}

/// A declared migration, resolved against the deployed versions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlannedMigration {
    /// The case.
    pub case: String,
    /// The declared source release.
    pub from: String,
    /// The declared target release.
    pub to: String,
    /// The source definition hash.
    pub from_hash: String,
    /// The target definition hash.
    pub to_hash: String,
    /// The scaffold's module stem: `{case}_{from}_{to}`.
    pub module: String,
    /// The plan items both definitions declare (mapped onto themselves).
    pub kept: Vec<String>,
    /// The plan items only the source declares (dropped by default).
    pub removed: Vec<String>,
    /// The classified differences, `RULE impact: detail`.
    pub changes: Vec<String>,
}

/// The versioning plan of one generation.
#[derive(Debug, Clone, Default)]
pub struct VersionPlan {
    /// Every case with its embedded versions, in model order.
    pub cases: Vec<VersionedCase>,
    /// The lock document this generation writes.
    pub lock: Option<CasesLock>,
    /// The declared migrations, resolved.
    pub migrations: Vec<PlannedMigration>,
    /// Named refusals: a non-empty list refuses the generation.
    pub refusals: Vec<String>,
}

impl VersionPlan {
    /// The plan of a lock-less generation: one version per case.
    pub fn single(entries: &[CaseEntry]) -> Self {
        Self {
            cases: entries
                .iter()
                .map(|entry| VersionedCase {
                    name: entry.name.clone(),
                    versions: vec![DeployedVersion {
                        release: entry.release.clone(),
                        hash: entry.version.clone(),
                        definition_json: entry.definition_json.clone(),
                    }],
                })
                .collect(),
            ..Self::default()
        }
    }
}

/// Read the committed lock beside `app_dir` (`None` when absent).
pub fn read_lock(app_dir: &Path) -> Result<Option<CasesLock>, String> {
    let path = app_dir.join(CASES_LOCK_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("{}: {error}", path.display())),
    };
    let lock: CasesLock = serde_json::from_str(&text)
        .map_err(|error| format!("{} is not a cases lock: {error}", path.display()))?;
    if lock.format != CASES_LOCK_FORMAT {
        return Err(format!(
            "{}: lock format {} is not the supported {CASES_LOCK_FORMAT}",
            path.display(),
            lock.format
        ));
    }
    for case in &lock.cases {
        for version in &case.versions {
            let actual = codegraph_core::types::fnv1a64_hex(version.definition.as_bytes());
            if actual != version.hash {
                return Err(format!(
                    "{}: case '{}' version {} records hash {} but its definition hashes to \
                     {actual} — the lock was edited by hand",
                    path.display(),
                    case.name,
                    version.version.as_deref().unwrap_or("-"),
                    version.hash
                ));
            }
        }
    }
    Ok(Some(lock))
}

/// The lock document's bytes (pretty, newline-terminated, deterministic).
pub fn render_lock(lock: &CasesLock) -> Result<String, String> {
    serde_json::to_string_pretty(lock)
        .map(|text| format!("{text}\n"))
        .map_err(|error| format!("cases lock: {error}"))
}

fn case_def(json: &str, what: &str) -> Result<CaseDef, String> {
    if json.is_empty() {
        return Err(format!(
            "{what} carries no compiled CaseDef (a graph cached before issue #881 or a \
             hand-built graph) — re-ingest the model"
        ));
    }
    serde_json::from_str(json).map_err(|error| format!("{what} is not a CaseDef: {error}"))
}

fn release_label(version: &Option<String>) -> String {
    version.clone().unwrap_or_else(|| "-".to_string())
}

/// The scaffold's module stem for `case` moving `from` → `to`.
pub fn migration_module(case: &str, from: &str, to: &str) -> String {
    let sanitize = |text: &str| {
        text.chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect::<String>()
    };
    format!(
        "{}_{}_{}",
        case_file_stem(case),
        sanitize(from),
        sanitize(to)
    )
}

/// Classify every current case against the lock and resolve the declared
/// migrations. Pure: the caller reads the lock and the graph.
pub fn plan_versions(
    lock: Option<&CasesLock>,
    entries: &[CaseEntry],
    declared: &[CaseMigrationDecl],
) -> VersionPlan {
    let mut plan = VersionPlan::default();
    let mut locked_cases: Vec<LockedCase> = Vec::new();
    for entry in entries {
        let mut versions: Vec<LockedVersion> = lock
            .and_then(|lock| lock.cases.iter().find(|case| case.name == entry.name))
            .map(|case| case.versions.clone())
            .unwrap_or_default();
        let current_def: serde_json::Value = match serde_json::from_str(&entry.case_def_json) {
            Ok(value) => value,
            Err(_) if entry.case_def_json.is_empty() => serde_json::Value::Null,
            Err(error) => {
                plan.refusals.push(format!(
                    "case '{}': its compiled CaseDef does not parse: {error}",
                    entry.name
                ));
                continue;
            }
        };
        let current = LockedVersion {
            version: entry.release.clone(),
            hash: entry.version.clone(),
            case_def: current_def,
            definition: entry.definition_json.clone(),
        };
        match versions.last_mut() {
            None => versions.push(current),
            // The engine definition is unchanged: running instances are
            // unaffected. The release label / IR refresh in place.
            Some(last) if last.hash == current.hash => *last = current,
            Some(last) => {
                let previous = last.clone();
                match classify_change(&entry.name, &previous, &current, declared) {
                    Ok(()) => versions.push(current),
                    Err(refusal) => {
                        plan.refusals.push(refusal);
                        continue;
                    }
                }
            }
        }
        locked_cases.push(LockedCase {
            name: entry.name.clone(),
            versions,
        });
    }
    if let Some(lock) = lock {
        for case in &lock.cases {
            if !entries.iter().any(|entry| entry.name == case.name) {
                plan.refusals.push(format!(
                    "case '{}' was removed from the model but {CASES_LOCK_FILE} pins {} deployed \
                     version(s) of it: running instances would have no definition (CV1) — keep \
                     the case, or delete its lock entry once no instance runs on it",
                    case.name,
                    case.versions.len()
                ));
            }
        }
    }
    for declaration in declared {
        match resolve_migration(declaration, &locked_cases) {
            Ok(migration) => plan.migrations.push(migration),
            Err(refusal) => plan.refusals.push(refusal),
        }
    }
    plan.cases = locked_cases
        .iter()
        .map(|case| VersionedCase {
            name: case.name.clone(),
            versions: case
                .versions
                .iter()
                .map(|version| DeployedVersion {
                    release: version.version.clone(),
                    hash: version.hash.clone(),
                    definition_json: version.definition.clone(),
                })
                .collect(),
        })
        .collect();
    plan.lock = Some(CasesLock {
        format: CASES_LOCK_FORMAT,
        cases: locked_cases,
    });
    plan
}

/// The upstream classification of one change, with the version rule and
/// the declared-migration rule applied (the `report_compatibility` glue).
fn classify_change(
    case: &str,
    previous: &LockedVersion,
    current: &LockedVersion,
    declared: &[CaseMigrationDecl],
) -> Result<(), String> {
    let old = serde_json::to_string(&previous.case_def)
        .map_err(|error| format!("case '{case}': {error}"))
        .and_then(|json| case_def(&json, &format!("{CASES_LOCK_FILE} case '{case}'")))?;
    let new = serde_json::to_string(&current.case_def)
        .map_err(|error| format!("case '{case}': {error}"))
        .and_then(|json| {
            if current.case_def.is_null() {
                case_def("", &format!("the graph's case '{case}'"))
            } else {
                case_def(&json, &format!("the graph's case '{case}'"))
            }
        })?;
    let classification = classify(&old, &new);
    let changes = || {
        classification
            .changes
            .iter()
            .map(|change| {
                format!(
                    "{} {}: {}",
                    change.rule,
                    change.impact.label(),
                    change.detail
                )
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    if let Some(violation) = check_versions(&classification) {
        return Err(format!(
            "case '{}' {} -> {}: {} ({}) — changes: {}",
            violation.case,
            release_label(&previous.version),
            release_label(&current.version),
            violation.message,
            violation.rule,
            changes()
        ));
    }
    if classification.impact() == Some(Impact::Breaking) {
        let (Some(from), Some(to)) = (&previous.version, &current.version) else {
            // check_versions refuses a breaking change between unversioned
            // definitions (CV7); unreachable, kept fail-closed.
            return Err(format!(
                "case '{case}': a breaking change between unversioned definitions (CV7)"
            ));
        };
        let declared_here = declared
            .iter()
            .any(|decl| decl.case == case && &decl.from == from && &decl.to == to);
        if !declared_here {
            return Err(format!(
                "case '{case}' {from} -> {to} is a BREAKING change ({}) and no migration is \
                 declared — running instances stay pinned to {from}, but the change needs a \
                 declared migration: add `[[cases.migrations]] case = \"{case}\" from = \
                 \"{from}\" to = \"{to}\"` to domains.toml (it scaffolds \
                 src/cases/migrations/{}.rs)",
                changes(),
                migration_module(case, from, to)
            ));
        }
    }
    Ok(())
}

fn plan_item_names(case_def: &serde_json::Value) -> Vec<String> {
    case_def
        .get("planItems")
        .or_else(|| case_def.get("plan_items"))
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(serde_json::Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn resolve_migration(
    declaration: &CaseMigrationDecl,
    cases: &[LockedCase],
) -> Result<PlannedMigration, String> {
    let named = format!(
        "declared migration `{}` {} -> {}",
        declaration.case, declaration.from, declaration.to
    );
    let case = cases
        .iter()
        .find(|case| case.name == declaration.case)
        .ok_or_else(|| format!("{named}: no embedded case is named `{}`", declaration.case))?;
    let find = |release: &str| {
        case.versions
            .iter()
            .rev()
            .find(|version| version.version.as_deref() == Some(release))
    };
    let from = find(&declaration.from).ok_or_else(|| {
        format!(
            "{named}: no deployed version of the case declares `version \"{}\"`",
            declaration.from
        )
    })?;
    let to = find(&declaration.to).ok_or_else(|| {
        format!(
            "{named}: no deployed version of the case declares `version \"{}\"`",
            declaration.to
        )
    })?;
    let old_items = plan_item_names(&from.case_def);
    let new_items: BTreeSet<String> = plan_item_names(&to.case_def).into_iter().collect();
    let (kept, removed): (Vec<String>, Vec<String>) = old_items
        .into_iter()
        .partition(|item| new_items.contains(item));
    let changes = match (
        serde_json::from_value::<CaseDef>(from.case_def.clone()),
        serde_json::from_value::<CaseDef>(to.case_def.clone()),
    ) {
        (Ok(old), Ok(new)) => classify(&old, &new)
            .changes
            .iter()
            .map(|change| {
                format!(
                    "{} {}: {}",
                    change.rule,
                    change.impact.label(),
                    change.detail
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(PlannedMigration {
        case: declaration.case.clone(),
        from: declaration.from.clone(),
        to: declaration.to.clone(),
        from_hash: from.hash.clone(),
        to_hash: to.hash.clone(),
        module: migration_module(&declaration.case, &declaration.from, &declaration.to),
        kept,
        removed,
        changes,
    })
}

/// Plan the versions of the graph's cases against the lock beside
/// `app_dir`. A lock that cannot be read is a refusal.
pub async fn plan_case_versions(
    db: &dyn GraphQuerier,
    config: &codegraph_config::DomainConfig,
    app_dir: &Path,
) -> Result<VersionPlan, GraphError> {
    let entries = super::collect_case_entries(db).await?;
    if entries.is_empty() {
        return Ok(VersionPlan::default());
    }
    let lock = match read_lock(app_dir) {
        Ok(lock) => lock,
        Err(refusal) => {
            return Ok(VersionPlan {
                refusals: vec![refusal],
                ..VersionPlan::default()
            });
        }
    };
    Ok(plan_versions(
        lock.as_ref(),
        &entries,
        &config.cases.migrations,
    ))
}

/// The pre-generation refusals of the case versioning plane (the driver
/// runs this before any tree is written).
pub async fn case_version_refusals(
    db: &dyn GraphQuerier,
    config: &codegraph_config::DomainConfig,
    app_dir: &Path,
) -> Result<Vec<String>, GraphError> {
    Ok(plan_case_versions(db, config, app_dir).await?.refusals)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(version: Option<&str>, items: &[(&str, bool)]) -> serde_json::Value {
        let plan_items: Vec<serde_json::Value> = items
            .iter()
            .map(|(name, required)| {
                let mut item = serde_json::json!({
                    "name": name,
                    "kind": { "type": "milestone" },
                });
                if *required {
                    item["control"] = serde_json::json!({ "required": true });
                }
                item
            })
            .collect();
        let mut case = serde_json::json!({ "name": "Desk", "planItems": plan_items });
        if let Some(version) = version {
            case["version"] = serde_json::json!(version);
        }
        case
    }

    fn entry(version: Option<&str>, items: &[(&str, bool)], definition: &str) -> CaseEntry {
        CaseEntry {
            domain: "app".to_string(),
            name: "Desk".to_string(),
            definition_json: definition.to_string(),
            version: codegraph_core::types::fnv1a64_hex(definition.as_bytes()),
            release: version.map(str::to_string),
            case_def_json: def(version, items).to_string(),
        }
    }

    fn decl(from: &str, to: &str) -> CaseMigrationDecl {
        CaseMigrationDecl {
            case: "Desk".to_string(),
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    #[test]
    fn the_fixture_case_def_shape_classifies() {
        // The test's hand-built IR must deserialize as a real CaseDef, or
        // every classification below would be vacuous.
        let parsed: CaseDef =
            serde_json::from_value(def(Some("1.0.0"), &[("A", true)])).expect("a CaseDef");
        assert_eq!(parsed.plan_items.len(), 1);
    }

    fn locked(first: &CaseEntry) -> CasesLock {
        plan_versions(None, std::slice::from_ref(first), &[])
            .lock
            .expect("a lock")
    }

    #[test]
    fn a_first_generation_locks_one_version() {
        let first = entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}");
        let plan = plan_versions(None, std::slice::from_ref(&first), &[]);
        assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
        assert_eq!(plan.cases[0].versions.len(), 1);
        let lock = plan.lock.expect("lock");
        assert_eq!(lock.cases[0].versions[0].hash, first.version);
    }

    #[test]
    fn an_additive_change_appends_a_version_and_keeps_the_old_one() {
        let first = entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}");
        let lock = locked(&first);
        let next = entry(Some("1.1.0"), &[("A", true), ("B", false)], "{\"v\":2}");
        let plan = plan_versions(Some(&lock), std::slice::from_ref(&next), &[]);
        assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
        let versions = &plan.cases[0].versions;
        assert_eq!(versions.len(), 2, "both versions embedded");
        assert_eq!(
            versions[0].hash, first.version,
            "the old version stays first"
        );
        assert_eq!(versions[1].hash, next.version, "the latest is last");
    }

    #[test]
    fn an_unchanged_definition_adds_no_version() {
        let first = entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}");
        let lock = locked(&first);
        let plan = plan_versions(Some(&lock), std::slice::from_ref(&first), &[]);
        assert_eq!(plan.cases[0].versions.len(), 1);
        assert_eq!(
            plan.lock.as_ref(),
            Some(&lock),
            "an unchanged model rewrites the same lock"
        );
    }

    #[test]
    fn a_breaking_change_under_the_same_major_is_refused_cv6() {
        let lock = locked(&entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}"));
        let next = entry(Some("1.1.0"), &[("B", true)], "{\"v\":2}");
        let plan = plan_versions(Some(&lock), &[next], &[]);
        assert_eq!(plan.refusals.len(), 1, "{:?}", plan.refusals);
        assert!(plan.refusals[0].contains("(CV6)"), "{}", plan.refusals[0]);
        assert!(
            plan.refusals[0].contains("plan item 'A' was removed"),
            "{}",
            plan.refusals[0]
        );
    }

    #[test]
    fn a_breaking_change_between_unversioned_definitions_is_refused_cv7() {
        let lock = locked(&entry(None, &[("A", true)], "{\"v\":1}"));
        let plan = plan_versions(
            Some(&lock),
            &[entry(None, &[("B", true)], "{\"v\":2}")],
            &[],
        );
        assert!(plan.refusals[0].contains("(CV7)"), "{:?}", plan.refusals);
    }

    #[test]
    fn a_breaking_major_bump_needs_a_declared_migration() {
        let lock = locked(&entry(
            Some("1.0.0"),
            &[("A", true), ("K", false)],
            "{\"v\":1}",
        ));
        let next = entry(Some("2.0.0"), &[("B", true), ("K", false)], "{\"v\":2}");
        let refused = plan_versions(Some(&lock), std::slice::from_ref(&next), &[]);
        assert_eq!(refused.refusals.len(), 1, "{:?}", refused.refusals);
        assert!(
            refused.refusals[0].contains("BREAKING"),
            "{}",
            refused.refusals[0]
        );
        assert!(
            refused.refusals[0].contains("[[cases.migrations]] case = \"Desk\" from = \"1.0.0\""),
            "{}",
            refused.refusals[0]
        );
        let declared = plan_versions(Some(&lock), &[next], &[decl("1.0.0", "2.0.0")]);
        assert!(declared.refusals.is_empty(), "{:?}", declared.refusals);
        assert_eq!(declared.cases[0].versions.len(), 2);
        let migration = &declared.migrations[0];
        assert_eq!(migration.module, "desk_1_0_0_2_0_0");
        assert_eq!(migration.kept, vec!["K".to_string()]);
        assert_eq!(migration.removed, vec!["A".to_string()]);
        assert!(!migration.changes.is_empty());
    }

    #[test]
    fn a_removed_case_and_an_unresolvable_declaration_are_refused() {
        let lock = locked(&entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}"));
        let plan = plan_versions(Some(&lock), &[], &[decl("1.0.0", "9.0.0")]);
        assert!(
            plan.refusals
                .iter()
                .any(|r| r.contains("was removed from the model")),
            "{:?}",
            plan.refusals
        );
        let other = entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}");
        let plan = plan_versions(Some(&lock), &[other], &[decl("1.0.0", "9.0.0")]);
        assert!(
            plan.refusals[0]
                .contains("no deployed version of the case declares `version \"9.0.0\"`"),
            "{:?}",
            plan.refusals
        );
    }

    #[test]
    fn a_hand_edited_lock_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let mut lock = locked(&entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}"));
        lock.cases[0].versions[0].definition = "{\"v\":9}".to_string();
        std::fs::write(
            dir.path().join(CASES_LOCK_FILE),
            render_lock(&lock).unwrap(),
        )
        .unwrap();
        let error = read_lock(dir.path()).unwrap_err();
        assert!(error.contains("edited by hand"), "{error}");
        assert_eq!(read_lock(&dir.path().join("absent")).unwrap(), None);
    }
}
