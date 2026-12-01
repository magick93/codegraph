//! The case timer worker (issue #878, epic #872 C6): `src/cases/timers.rs`
//! and, when an embedded case declares a timer event listener, the
//! `024300_case_timers.sql` migration carrying the worker's one cross-tenant
//! read. Rendered from `templates/cases/timers{,_migration}.tera`.
//!
//! The timers are read from the LOWERED definitions — the engine's
//! `EventListener.Timer` plan items — because the `.cmmn` surface has no
//! timer syntax upstream yet; a definition that carries one (a hand-built or
//! future lowering) gets a worker, a definition that carries none gets the
//! inert module (`TIMERS` empty, nothing spawned).

use serde::Serialize;

use super::CaseEntry;
use crate::error::Error;

/// The worker module's template.
pub const TIMERS_TEMPLATE: &str = "cases/timers.tera";

/// The timer migration's template.
pub const TIMERS_MIGRATION_TEMPLATE: &str = "cases/timers_migration.tera";

/// The timer migration file (after `024200_case_authz.sql`).
pub const CASE_TIMERS_MIGRATION_FILE: &str = "024300_case_timers.sql";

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

/// Every embedded timer, case declaration order. A listener id outside the
/// identifier alphabet (it is rendered into a Rust string literal and a
/// Cedar entity id) is a named error.
pub fn collect_timers(entries: &[CaseEntry]) -> Result<Vec<CaseTimer>, Error> {
    let mut timers = Vec::new();
    for entry in entries {
        let items = timer_listeners(&entry.definition_json)
            .map_err(|reason| Error::Config(format!("case `{}`: {reason}", entry.name)))?;
        for item in items {
            if item.is_empty()
                || !item
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
            {
                return Err(Error::Config(format!(
                    "case `{}`: the timer event listener id `{item}` is outside the \
                     identifier alphabet the timer worker renders",
                    entry.name
                )));
            }
            timers.push(CaseTimer {
                case: entry.name.clone(),
                item,
            });
        }
    }
    Ok(timers)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: &str) -> CaseEntry {
        CaseEntry {
            domain: "app".into(),
            name: "Desk".into(),
            definition_json: json.into(),
            version: "0".into(),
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
