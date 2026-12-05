//! The case timer worker (issue #878, epic #872 C6): `src/cases/timers.rs`
//! and, when an embedded case declares a timer event listener, the
//! `024300_case_timers.sql` migration carrying the worker's one cross-tenant
//! read. Rendered from `templates/cases/timers{,_migration}.tera`.
//!
//! The timers are read from the LOWERED definitions — the engine's
//! `EventListener.Timer` plan items, which `.cmmn` `timer X { after "…"; }`
//! lowers to (pherolang#464); a definition that carries one gets a worker, a
//! definition that carries none gets the inert module (`TIMERS` empty,
//! nothing spawned). A timer-bearing run also emits
//! `024310_case_timer_backfill.sql` (issue #920): the worker's startup sweep
//! indexes instances that predate their definition's timers.

use serde::Serialize;

#[cfg(test)]
use super::CaseEntry;
use crate::error::Error;

/// The worker module's template.
pub const TIMERS_TEMPLATE: &str = "cases/timers.tera";

/// The timer migration's template.
pub const TIMERS_MIGRATION_TEMPLATE: &str = "cases/timers_migration.tera";

/// The timer migration file (after `024200_case_authz.sql`).
pub const CASE_TIMERS_MIGRATION_FILE: &str = "024300_case_timers.sql";

/// The backfill migration's template (issue #920).
pub const TIMER_BACKFILL_MIGRATION_TEMPLATE: &str = "cases/timer_backfill_migration.tera";

/// The backfill migration file (after `024300_case_timers.sql`; its own
/// file so an applied 024300 never changes checksum).
pub const CASE_TIMER_BACKFILL_MIGRATION_FILE: &str = "024310_case_timer_backfill.sql";

/// One embedded timer event listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseTimer {
    /// The case.
    pub case: String,
    /// The listener's plan-item definition id.
    pub item: String,
}

/// The timer event listeners of one lowered `CaseDefinition` JSON, in
/// definition order (`plan_model.plan_items.<id>.kind.EventListener.Timer`).
pub fn timer_listeners(definition_json: &str) -> Result<Vec<String>, String> {
    let value: serde_json::Value = serde_json::from_str(definition_json)
        .map_err(|error| format!("the case definition is not JSON: {error}"))?;
    let Some(items) = value
        .pointer("/plan_model/plan_items")
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(Vec::new());
    };
    Ok(items
        .iter()
        .filter(|(_, item)| item.pointer("/kind/EventListener/Timer").is_some())
        .map(|(id, _)| id.clone())
        .collect())
}

/// Every embedded timer of the LATEST definitions, case declaration order
/// (test-only: generation collects every deployed version through
/// [`collect_versioned_timers`]). A listener id outside the
/// identifier alphabet (it is rendered into a Rust string literal and a
/// Cedar entity id) is a named error.
#[cfg(test)]
pub fn collect_timers(entries: &[CaseEntry]) -> Result<Vec<CaseTimer>, Error> {
    let mut timers = Vec::new();
    for entry in entries {
        push_timers(
            &entry.name,
            &entry.name,
            &entry.definition_json,
            &mut timers,
        )?;
    }
    Ok(timers)
}

/// Every timer of EVERY deployed definition version (issue #881): the
/// latest version's under the case name, an older version's under its
/// static-surface key (`{case}:{hash}`) — so an instance pinned to an older
/// definition keeps its timers indexed, its `timer_fired` permits and its
/// engine. `CaseTimer.case` is that surface key.
pub fn collect_versioned_timers(
    versions: &super::versions::VersionPlan,
) -> Result<Vec<CaseTimer>, Error> {
    let mut timers = Vec::new();
    for case in &versions.cases {
        let last = case.versions.len().saturating_sub(1);
        for (index, version) in case.versions.iter().enumerate() {
            let surface = if index == last {
                case.name.clone()
            } else {
                super::versions::surface_key(&case.name, &version.hash)
            };
            push_timers(&case.name, &surface, &version.definition_json, &mut timers)?;
        }
    }
    Ok(timers)
}

fn push_timers(
    name: &str,
    surface: &str,
    definition_json: &str,
    timers: &mut Vec<CaseTimer>,
) -> Result<(), Error> {
    {
        let items = timer_listeners(definition_json)
            .map_err(|reason| Error::Config(format!("case `{name}`: {reason}")))?;
        for item in items {
            if item.is_empty()
                || !item
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(Error::Config(format!(
                    "case `{name}`: the timer event listener id `{item}` is outside the \
                     identifier alphabet the timer worker renders"
                )));
            }
            timers.push(CaseTimer {
                case: surface.to_string(),
                item,
            });
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct TimersContext<'a> {
    timers: &'a [CaseTimer],
}

/// Render the generated `src/cases/timers.rs`.
pub fn case_timers_module(tera: &tera::Tera, timers: &[CaseTimer]) -> Result<String, Error> {
    crate::output::render_template(tera, TIMERS_TEMPLATE, &TimersContext { timers })
}

/// Render the timer migration (`None` when no case carries a timer).
pub fn case_timers_migration(
    tera: &tera::Tera,
    timers: &[CaseTimer],
) -> Result<Option<String>, Error> {
    if timers.is_empty() {
        return Ok(None);
    }
    crate::output::render_template(tera, TIMERS_MIGRATION_TEMPLATE, &serde_json::json!({}))
        .map(Some)
}

/// Render the timer backfill migration (`None` when no case carries a
/// timer) — issue #920.
pub fn case_timer_backfill_migration(
    tera: &tera::Tera,
    timers: &[CaseTimer],
) -> Result<Option<String>, Error> {
    if timers.is_empty() {
        return Ok(None);
    }
    crate::output::render_template(
        tera,
        TIMER_BACKFILL_MIGRATION_TEMPLATE,
        &serde_json::json!({}),
    )
    .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: &str) -> CaseEntry {
        CaseEntry {
            domain: "app".into(),
            name: "Desk".into(),
            definition_json: json.into(),
            version: "0".into(),
            release: None,
            label: None,
            case_def_json: String::new(),
            node_json: String::new(),
        }
    }

    #[test]
    fn timers_are_read_from_the_lowered_definition() {
        let json = r#"{"plan_model":{"plan_items":{
            "Review":{"kind":{"Task":{"task_type":"User"}}},
            "Reminder":{"kind":{"EventListener":{"Timer":{"duration_iso":"PT1H"}}}},
            "Poke":{"kind":{"EventListener":"User"}}
        }}}"#;
        let timers = collect_timers(&[entry(json)]).unwrap();
        assert_eq!(
            timers,
            vec![CaseTimer {
                case: "Desk".into(),
                item: "Reminder".into()
            }]
        );
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let module = case_timers_module(&tera, &timers).unwrap();
        assert!(module.contains("(\"Desk\", \"Reminder\"),"));
        assert!(module.contains("SystemAction::TimerFired"));
        let migration = case_timers_migration(&tera, &timers).unwrap().unwrap();
        assert!(migration.contains("platform.claim_case_timers"));
        assert!(migration.contains("FOR UPDATE SKIP LOCKED"));
        assert!(migration.contains("ix_case_timer_due_next"));
        assert!(migration.contains("SECURITY DEFINER"));
        assert!(migration.contains("FROM PUBLIC"));
        assert!(case_timers_migration(&tera, &[]).unwrap().is_none());
        // Issue #920: the backfill function rides its own file.
        let backfill = case_timer_backfill_migration(&tera, &timers)
            .unwrap()
            .unwrap();
        assert!(backfill.contains("platform.case_timer_backfill_candidates"));
        assert!(backfill.contains("SECURITY DEFINER"));
        assert!(backfill.contains("NOT EXISTS"));
        assert!(backfill.contains("FROM PUBLIC"));
        assert!(case_timer_backfill_migration(&tera, &[]).unwrap().is_none());
    }

    /// Issue #881: an OLDER deployed version's timer is collected under its
    /// surface key, so its `timer_fired` permit and its index entry follow
    /// the instances pinned to it; the latest keeps the case name.
    #[test]
    fn an_older_versions_timer_is_keyed_by_its_surface() {
        use crate::cases::versions::{DeployedVersion, VersionPlan, VersionedCase};
        let timed = r#"{"plan_model":{"plan_items":{
            "Reminder":{"kind":{"EventListener":{"Timer":{"duration_iso":"PT1H"}}}}
        }}}"#;
        let version = |hash: &str, json: &str| DeployedVersion {
            release: None,
            label: None,
            hash: hash.into(),
            definition_json: json.into(),
            node: serde_json::Value::Null,
        };
        let plan = VersionPlan {
            cases: vec![VersionedCase {
                name: "Desk".into(),
                versions: vec![version("aaaa", timed), version("bbbb", "{}")],
            }],
            ..VersionPlan::default()
        };
        assert_eq!(
            collect_versioned_timers(&plan).unwrap(),
            vec![CaseTimer {
                case: "Desk:aaaa".into(),
                item: "Reminder".into()
            }],
            "only v1 carries the timer, under its surface key"
        );
    }

    #[test]
    fn a_listener_id_outside_the_alphabet_is_refused_by_name() {
        let json = r#"{"plan_model":{"plan_items":{
            "bad\"id":{"kind":{"EventListener":{"Timer":{"duration_iso":"PT1H"}}}}
        }}}"#;
        let error = collect_timers(&[entry(json)]).unwrap_err().to_string();
        assert!(error.contains("outside the identifier alphabet"), "{error}");
    }
}
