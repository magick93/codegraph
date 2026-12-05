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

/// The lock file name. It lives beside `domains.toml` (the project root in
/// the init scaffold), NOT in the generated tree — a fresh clone, `testkit
/// clean` and the gates' tree wipes never lose it (issue #881 review H1).
pub const CASES_LOCK_FILE: &str = "cases.lock.json";

/// The directory beside the lock holding each declared migration hook's
/// source of truth (copied verbatim into `src/cases/migrations/` on every
/// run).
pub const CASE_MIGRATIONS_DIR: &str = "case_migrations";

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
    /// The readable deployed name of this version (`v3`, issue #970 §3):
    /// assigned once, when the version first enters the lock, as the case's
    /// next ordinal — the Workflow class, binding and deployed Workflow name
    /// derive from it. `None` on entries locked before readable names: they
    /// keep their hash-suffixed names, so a running instance is never
    /// orphaned by a rename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// FNV-1a 64-bit hex of [`Self::definition`] — the `definition_version`
    /// an instance records.
    pub hash: String,
    /// The phero-ir `CaseDef` (the classification input).
    pub case_def: serde_json::Value,
    /// The engine-ready `CaseDefinition` JSON, verbatim (the bytes the
    /// runtime embeds for instances pinned to this version).
    pub definition: String,
    /// The codegraph graph mirror (`CaseNode`) of the case at this version:
    /// the per-version static surfaces — authz specs, Cedar resources, task
    /// bindings, aggregate triggers — are planned from it.
    pub node: serde_json::Value,
    /// FNV-1a over `definition`, `case_def` and `node` ([`entry_checksum`])
    /// — a hand edit of any of them is refused.
    pub checksum: String,
}

/// The tamper checksum of one lock entry.
pub fn entry_checksum(
    definition: &str,
    case_def: &serde_json::Value,
    node: &serde_json::Value,
) -> String {
    codegraph_core::types::fnv1a64_hex(
        format!("{definition}\u{1f}{case_def}\u{1f}{node}").as_bytes(),
    )
}

/// One version the runtime embeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployedVersion {
    /// The declared release (`version "X.Y.Z"`), when the case declares one.
    pub release: Option<String>,
    /// The readable deployed name ([`LockedVersion::name`]).
    pub label: Option<String>,
    /// The definition hash (the pinned `definition_version`).
    pub hash: String,
    /// The engine definition JSON.
    pub definition_json: String,
    /// The version's `CaseNode` mirror (`Null` when unknown).
    pub node: serde_json::Value,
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
    /// Advisory findings (printed, never fatal).
    pub warnings: Vec<String>,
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
                        label: entry.label.clone(),
                        hash: entry.version.clone(),
                        definition_json: entry.definition_json.clone(),
                        node: serde_json::from_str(&entry.node_json)
                            .unwrap_or(serde_json::Value::Null),
                    }],
                })
                .collect(),
            ..Self::default()
        }
    }
}

/// The static-surface key of an OLDER deployed definition (issue #881
/// review H2): `{case}:{hash}`. Every per-version table the runtime selects
/// by an instance's pin — authz specs, Cedar resources, task bindings — is
/// generated under it; the latest definition keeps the bare case name.
pub fn surface_key(case: &str, hash: &str) -> String {
    format!("{case}:{hash}")
}

/// The graph's case models extended with every OLDER deployed definition of
/// each case (its locked `CaseNode` mirror), so the per-version static
/// surfaces are planned by the SAME planners as the latest:
///
/// - `keyed = true` names each older case by its [`surface_key`] (authz,
///   Cedar, task bindings — selected by the pin at runtime);
/// - `keyed = false` keeps the real name (the aggregate triggers and
///   emissions — the UNION over the versions, deduplicated by the planner).
///
/// An older version whose lock entry carries no mirror is skipped.
pub fn versioned_models(
    models: &[codegraph_core::types::CaseModelGraph],
    plan: &VersionPlan,
    keyed: bool,
) -> Vec<codegraph_core::types::CaseModelGraph> {
    let mut extended = models.to_vec();
    for model in &mut extended {
        let mut older = Vec::new();
        for case in &model.cases {
            let Some(versioned) = plan.cases.iter().find(|v| v.name == case.name) else {
                continue;
            };
            let last = versioned.versions.len().saturating_sub(1);
            for version in &versioned.versions[..last] {
                let Ok(mut node) =
                    serde_json::from_value::<codegraph_core::types::CaseNode>(version.node.clone())
                else {
                    continue;
                };
                if keyed {
                    node.name = surface_key(&case.name, &version.hash);
                }
                older.push(node);
            }
        }
        model.cases.extend(older);
    }
    extended
}

/// Every deployed definition as a [`CaseEntry`] (issue #934), oldest first
/// per case — the Cloudflare Workflows plane renders one Workflow class per
/// entry. An older version takes its hosting component from the case's
/// current entry; a case the graph no longer carries is skipped (the
/// versioning plan already refuses removing a case the lock pins).
pub fn deployed_entries(plan: &VersionPlan, current: &[CaseEntry]) -> Vec<CaseEntry> {
    if plan.cases.is_empty() {
        return current.to_vec();
    }
    let mut entries = Vec::new();
    for case in &plan.cases {
        let Some(latest) = current.iter().find(|entry| entry.name == case.name) else {
            continue;
        };
        for version in &case.versions {
            if version.hash == latest.version {
                let mut current = latest.clone();
                current.label = version.label.clone();
                entries.push(current);
                continue;
            }
            entries.push(CaseEntry {
                domain: latest.domain.clone(),
                name: case.name.clone(),
                definition_json: version.definition_json.clone(),
                version: version.hash.clone(),
                release: version.release.clone(),
                label: version.label.clone(),
                case_def_json: String::new(),
                node_json: if version.node.is_null() {
                    String::new()
                } else {
                    version.node.to_string()
                },
            });
        }
    }
    entries
}

/// The latest version of each case in `entries`: the LAST entry per case
/// ([`deployed_entries`] orders oldest first).
pub fn latest_versions(entries: &[CaseEntry]) -> std::collections::BTreeMap<String, String> {
    entries
        .iter()
        .map(|entry| (entry.name.clone(), entry.version.clone()))
        .collect()
}

/// The static-surface key of `entry`: the case name for its latest version,
/// [`surface_key`] for an older one.
pub fn entry_surface(
    entry: &CaseEntry,
    latest: &std::collections::BTreeMap<String, String>,
) -> String {
    if latest.get(&entry.name) == Some(&entry.version) {
        entry.name.clone()
    } else {
        surface_key(&entry.name, &entry.version)
    }
}

/// Read the committed lock in `lock_dir` (`None` when absent).
pub fn read_lock(lock_dir: &Path) -> Result<Option<CasesLock>, String> {
    let path = lock_dir.join(CASES_LOCK_FILE);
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
            let checksum = entry_checksum(&version.definition, &version.case_def, &version.node);
            if actual != version.hash || checksum != version.checksum {
                return Err(format!(
                    "{}: case '{}' version {} (hash {}) fails its integrity check — its \
                     definition, CaseDef or graph mirror was edited by hand",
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

fn entry_name(entry: &LockedVersion, hash: &str) -> String {
    entry
        .node
        .get("name")
        .and_then(serde_json::Value::as_str)
        .map_or_else(|| hash.to_string(), str::to_string)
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
        let node: serde_json::Value =
            serde_json::from_str(&entry.node_json).unwrap_or(serde_json::Value::Null);
        let mut current = LockedVersion {
            version: entry.release.clone(),
            name: None,
            hash: entry.version.clone(),
            checksum: entry_checksum(&entry.definition_json, &current_def, &node),
            case_def: current_def,
            definition: entry.definition_json.clone(),
            node,
        };
        let reverted = versions
            .iter()
            .position(|version| version.hash == current.hash);
        // A version entering the lock takes the case's next ordinal as its
        // readable name; the lock only ever grows per case, so the ordinal
        // is unique and stable (issue #970 §3).
        let next_name = format!("v{}", versions.len() + 1);
        match versions.last_mut() {
            None => {
                current.name = Some(next_name);
                versions.push(current);
            }
            // The engine definition is unchanged: running instances are
            // unaffected. The release label / IR refresh in place; the
            // deployed name never changes.
            Some(last) if last.hash == current.hash => {
                current.name = last.name.take();
                *last = current;
            }
            // A REVERT to a definition the lock already holds: no new entry
            // (the lock never churns per deployed hash); that entry becomes
            // the latest again — its own engine, its own pins.
            Some(_) if reverted.is_some() => {
                if let Some(index) = reverted {
                    let mut entry = versions.remove(index);
                    entry.version = current.version.clone();
                    entry.case_def = current.case_def.clone();
                    entry.node = current.node.clone();
                    entry.checksum = current.checksum.clone();
                    plan.warnings.push(format!(
                        "case '{}' reverts to its deployed definition {} — it is the latest \
                         again (no new lock entry)",
                        entry_name(&entry, &current.hash),
                        current.hash
                    ));
                    versions.push(entry);
                }
            }
            Some(last) => {
                let previous = last.clone();
                match classify_change(&entry.name, &previous, &current, declared) {
                    Ok(()) => {
                        current.name = Some(next_name);
                        versions.push(current);
                    }
                    Err(refusal) => {
                        plan.refusals.push(refusal);
                        continue;
                    }
                }
            }
        }
        let mut labels: Vec<&str> = versions
            .iter()
            .filter_map(|version| version.version.as_deref())
            .collect();
        labels.sort_unstable();
        for pair in labels.windows(2) {
            if pair[0] == pair[1] {
                plan.warnings.push(format!(
                    "case '{}' has several deployed definitions declaring `version \"{}\"` — \
                     a migration declared from or to it binds the LATEST of them",
                    entry.name, pair[0]
                ));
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
    let mut seen: Vec<&CaseMigrationDecl> = Vec::new();
    for declaration in declared {
        // Identical declarations collapse; two DIFFERENT declarations whose
        // hook stems collide are a named error (one file cannot hold both).
        if seen.contains(&declaration) {
            continue;
        }
        let stem = migration_module(&declaration.case, &declaration.from, &declaration.to);
        if let Some(other) = seen
            .iter()
            .find(|other| migration_module(&other.case, &other.from, &other.to) == stem)
        {
            plan.refusals.push(format!(
                "declared migrations `{}` {} -> {} and `{}` {} -> {} both scaffold \
                 src/cases/migrations/{stem}.rs — rename one version",
                other.case,
                other.from,
                other.to,
                declaration.case,
                declaration.from,
                declaration.to
            ));
            continue;
        }
        seen.push(declaration);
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
                    label: version.name.clone(),
                    hash: version.hash.clone(),
                    definition_json: version.definition.clone(),
                    node: version.node.clone(),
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
    lock_dir: &Path,
) -> Result<VersionPlan, GraphError> {
    let entries = super::collect_case_entries(db).await?;
    let lock = match read_lock(lock_dir) {
        Ok(lock) => lock,
        Err(refusal) => {
            return Ok(VersionPlan {
                refusals: vec![refusal],
                ..VersionPlan::default()
            });
        }
    };
    // No cases at all: nothing to plan — unless the lock still pins
    // deployed versions (every case removed is still CV1, M1).
    if entries.is_empty() && lock.as_ref().is_none_or(|lock| lock.cases.is_empty()) {
        return Ok(VersionPlan::default());
    }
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
    lock_dir: &Path,
) -> Result<Vec<String>, GraphError> {
    Ok(plan_case_versions(db, config, lock_dir).await?.refusals)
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
            label: None,
            case_def_json: def(version, items).to_string(),
            node_json: serde_json::json!({ "name": "Desk", "v": definition }).to_string(),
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
    fn deployed_entries_keep_every_version_oldest_first_with_its_surface() {
        // Issue #934: the Cloudflare Workflows plane renders one Workflow
        // class per deployed version.
        let first = entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}");
        let lock = locked(&first);
        let next = entry(Some("1.1.0"), &[("A", true), ("B", false)], "{\"v\":2}");
        let plan = plan_versions(Some(&lock), std::slice::from_ref(&next), &[]);
        let deployed = deployed_entries(&plan, std::slice::from_ref(&next));
        assert_eq!(
            deployed
                .iter()
                .map(|e| (e.version.as_str(), e.release.as_deref()))
                .collect::<Vec<_>>(),
            [
                (first.version.as_str(), Some("1.0.0")),
                (next.version.as_str(), Some("1.1.0")),
            ]
        );
        assert_eq!(deployed[0].definition_json, first.definition_json);
        assert_eq!(deployed[0].domain, next.domain);
        let latest = latest_versions(&deployed);
        assert_eq!(
            entry_surface(&deployed[0], &latest),
            surface_key("Desk", &first.version)
        );
        assert_eq!(entry_surface(&deployed[1], &latest), "Desk");
        // A lock-less plan is the current entries verbatim.
        assert_eq!(
            deployed_entries(&VersionPlan::default(), std::slice::from_ref(&next)),
            [next]
        );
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
        // The CaseDef (the classification input) is covered too.
        let mut lock = locked(&entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}"));
        lock.cases[0].versions[0].case_def = def(Some("1.0.0"), &[("A", false)]);
        std::fs::write(
            dir.path().join(CASES_LOCK_FILE),
            render_lock(&lock).unwrap(),
        )
        .unwrap();
        assert!(
            read_lock(dir.path())
                .unwrap_err()
                .contains("edited by hand")
        );
    }

    #[test]
    fn a_revert_reuses_the_locked_entry_instead_of_appending() {
        let v1 = entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}");
        let lock = locked(&v1);
        let v2 = entry(Some("1.1.0"), &[("A", true), ("B", false)], "{\"v\":2}");
        let lock = plan_versions(Some(&lock), &[v2], &[]).lock.unwrap();
        assert_eq!(lock.cases[0].versions.len(), 2);
        let plan = plan_versions(Some(&lock), std::slice::from_ref(&v1), &[]);
        assert!(plan.refusals.is_empty(), "{:?}", plan.refusals);
        let versions = &plan.cases[0].versions;
        assert_eq!(
            versions.len(),
            2,
            "no churn: the reverted hash is not appended"
        );
        assert_eq!(
            versions[1].hash, v1.version,
            "the reverted entry is the latest again"
        );
        assert!(
            plan.warnings.iter().any(|w| w.contains("reverts")),
            "{:?}",
            plan.warnings
        );
    }

    #[test]
    fn duplicate_declarations_collapse_and_colliding_stems_are_refused() {
        let lock = locked(&entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}"));
        let next = entry(Some("2.0.0"), &[("B", true)], "{\"v\":2}");
        let twice = plan_versions(
            Some(&lock),
            std::slice::from_ref(&next),
            &[decl("1.0.0", "2.0.0"), decl("1.0.0", "2.0.0")],
        );
        assert!(twice.refusals.is_empty(), "{:?}", twice.refusals);
        assert_eq!(twice.migrations.len(), 1);
        let colliding = plan_versions(
            Some(&lock),
            &[next],
            &[decl("1.0.0", "2.0.0"), decl("1.0.0", "2_0.0")],
        );
        assert!(
            colliding
                .refusals
                .iter()
                .any(|r| r.contains("both scaffold")),
            "{:?}",
            colliding.refusals
        );
    }

    #[test]
    fn two_hashes_under_one_release_label_warn() {
        let lock = locked(&entry(Some("1.0.0"), &[("A", true)], "{\"v\":1}"));
        let same_label = entry(Some("1.0.0"), &[("A", true), ("B", false)], "{\"v\":2}");
        let plan = plan_versions(Some(&lock), &[same_label], &[]);
        assert!(
            plan.warnings
                .iter()
                .any(|w| w.contains("several deployed definitions")),
            "{:?}",
            plan.warnings
        );
    }
}
