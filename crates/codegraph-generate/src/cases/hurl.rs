//! The case API hurl contract (issue #874, epic #872 C2):
//! `hurl/{nn}_cases_{case}.hurl`, one per embedded case. Rendered from
//! `templates/hurl/cases.tera`.
//!
//! Never a guessed status (the #663 three-verdict posture): the legs follow
//! the case's LOWERED definition from its declared start. The planner walks
//! the case plan model from the root stage (`Active` at start) through
//! children with no entry criterion; a stage or task whose manual-activation
//! rule is absent (or unconditionally true) waits `Enabled` and gets an
//! `activate` / `start` leg, an `auto;` one starts by itself, and a rule
//! with a condition — or a child with an entry criterion — is undecidable,
//! so the walk does not enter it. The first human task the walk reaches is
//! claimed, completed, and completed AGAIN (the illegal transition, 409).
//! A case whose walk reaches no human task keeps the start/read/worklist/
//! 404/history legs and names why the task legs are omitted.

use serde::Serialize;
use serde_json::Value;

use super::authz::CaseAuthzPlan;
use super::spec::{CaseSpec, EntryActivation, entry_activation};
use crate::error::Error;

/// The hurl contract's template.
pub const CASE_HURL_TEMPLATE: &str = "hurl/cases.tera";

/// The first contract number of the case band (`70_cases_*.hurl`).
pub const CASE_HURL_BAND: usize = 70;

/// The unknown instance id the 404 leg addresses.
pub const CASE_CONTRACT_MISSING_ID: &str = "00000000-0000-0000-0000-000000000000";

/// The deterministic path from the case start to its first human task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskPath {
    /// The manual stages to `activate`, outermost first.
    pub activate: Vec<String>,
    /// The human task.
    pub task: String,
    /// The task waits `Enabled` (it needs a `start`).
    pub task_manual: bool,
}

fn children(definition: &Value, item: &str) -> Vec<String> {
    definition
        .pointer(&format!(
            "/plan_model/plan_items/{item}/kind/Stage/children"
        ))
        .and_then(Value::as_array)
        .map(|children| {
            children
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn has_entry_criteria(definition: &Value, item: &str) -> bool {
    definition
        .pointer(&format!("/plan_model/plan_items/{item}/entry_criteria"))
        .and_then(Value::as_array)
        .is_some_and(|criteria| !criteria.is_empty())
}

fn walk(definition: &Value, stage: &str, activate: &mut Vec<String>) -> Option<TaskPath> {
    for child in children(definition, stage) {
        if has_entry_criteria(definition, &child) {
            continue;
        }
        let kind = definition.pointer(&format!("/plan_model/plan_items/{child}/kind"));
        let activation = entry_activation(definition, &child);
        if activation == EntryActivation::Undecided {
            continue;
        }
        let manual = activation == EntryActivation::Manual;
        if kind.and_then(|kind| kind.get("Stage")).is_some() {
            if manual {
                activate.push(child.clone());
            }
            if let Some(found) = walk(definition, &child, activate) {
                return Some(found);
            }
            if manual {
                activate.pop();
            }
        } else if kind
            .and_then(|kind| kind.pointer("/Task/task_type"))
            .and_then(Value::as_str)
            == Some("User")
        {
            return Some(TaskPath {
                activate: activate.clone(),
                task: child,
                task_manual: manual,
            });
        }
    }
    None
}

/// The first human task reachable from the case start without an entry
/// criterion or an undecidable rule, with the stages to activate on the way.
pub fn first_human_task(definition: &Value) -> Option<TaskPath> {
    let root = definition.pointer("/plan_model/id")?.as_str()?.to_string();
    walk(definition, &root, &mut Vec::new())
}

#[derive(Debug, Serialize)]
struct Leg {
    comment: String,
    method: &'static str,
    url: String,
    body: Option<String>,
    expect: u16,
    capture: Option<String>,
    asserts: Vec<String>,
}

#[derive(Serialize)]
struct HurlContext<'a> {
    case: &'a str,
    notes: Vec<String>,
    legs: Vec<Leg>,
}

/// The contract file name of the `index`-th embedded case.
pub fn case_hurl_file_name(index: usize, case: &str) -> String {
    format!(
        "{:02}_cases_{}.hurl",
        CASE_HURL_BAND + index,
        super::case_file_stem(case)
    )
}

/// Render one case's hurl contract.
pub fn case_hurl_contract(
    tera: &tera::Tera,
    api_version: &str,
    spec: &CaseSpec,
    definition_json: &str,
    authz: &CaseAuthzPlan,
) -> Result<String, Error> {
    let definition: Value = serde_json::from_str(definition_json).unwrap_or(Value::Null);
    let base = format!("{{{{base_url}}}}/api/{api_version}/cases");
    let case = &spec.name;
    let instance = format!("{base}/{case}/{{{{case_id}}}}");
    let mut notes = Vec::new();
    let mut legs = Vec::new();
    let leg = |comment: String, method: &'static str, url: String, expect: u16| Leg {
        comment,
        method,
        url,
        body: None,
        expect,
        capture: None,
        asserts: Vec::new(),
    };

    if !authz.api_key_admits(spec.requires.as_deref()) {
        notes.push(format!(
            "API-key sessions do not hold `{}` (api_key_mode = \"agent\"): the contract pins \
             the start denial only.",
            spec.requires.as_deref().unwrap_or_default()
        ));
        legs.push(leg(
            "START — denied to agent sessions".to_string(),
            "POST",
            format!("{base}/{case}"),
            403,
        ));
        return render(tera, case, notes, legs);
    }

    let mut start = leg(
        "START — a fresh instance".to_string(),
        "POST",
        format!("{base}/{case}"),
        201,
    );
    start.capture = Some("case_id".to_string());
    start.asserts = vec![
        format!("jsonpath \"$.data.case\" == \"{case}\""),
        "jsonpath \"$.data.state\" == \"Active\"".to_string(),
    ];
    legs.push(start);
    let mut read = leg(
        "READ — state, plan, milestones".to_string(),
        "GET",
        instance.clone(),
        200,
    );
    read.asserts = vec![
        "jsonpath \"$.data.id\" == \"{{case_id}}\"".to_string(),
        "jsonpath \"$.data.items\" isCollection".to_string(),
    ];
    legs.push(read);

    let path = first_human_task(&definition);
    let admitted = path.as_ref().is_some_and(|path| {
        path.activate
            .iter()
            .chain(std::iter::once(&path.task))
            .all(|item| {
                let requires = spec.items.iter().find(|spec_item| &spec_item.item == item);
                let performed = requires
                    .and_then(|spec_item| spec_item.performer.as_deref())
                    .is_none_or(|role| authz.api_key_performs(&spec.name, role));
                performed
                    && authz.api_key_admits(
                        requires.and_then(|spec_item| spec_item.requires.as_deref()),
                    )
            })
    });
    match (&path, admitted) {
        (Some(path), true) => {
            for stage in &path.activate {
                legs.push(leg(
                    format!("ACTIVATE stage `{stage}` — it waits Enabled (manual activation)"),
                    "POST",
                    format!("{instance}/items/{stage}/activate"),
                    200,
                ));
            }
            let mut worklist = leg(
                "WORKLIST — the caller's enabled human tasks".to_string(),
                "GET",
                format!("{base}/worklist"),
                200,
            );
            worklist.asserts = vec!["jsonpath \"$.data\" isCollection".to_string()];
            legs.push(worklist);
            let task = &path.task;
            legs.push(leg(
                format!("CLAIM human task `{task}`"),
                "POST",
                format!("{instance}/items/{task}/claim"),
                200,
            ));
            if path.task_manual {
                legs.push(leg(
                    format!("START `{task}` — Enabled → Active"),
                    "POST",
                    format!("{instance}/items/{task}/start"),
                    200,
                ));
            }
            legs.push(leg(
                format!("COMPLETE `{task}`"),
                "POST",
                format!("{instance}/items/{task}/complete"),
                200,
            ));
            legs.push(leg(
                format!("COMPLETE `{task}` AGAIN — the lifecycle refuses it (409)"),
                "POST",
                format!("{instance}/items/{task}/complete"),
                409,
            ));
        }
        (Some(path), false) => {
            notes.push(format!(
                "Task legs omitted: API-key sessions do not hold the capability `{}` (or a \
                 stage on its way) requires (api_key_mode = \"agent\").",
                path.task
            ));
            legs.push(leg(
                "WORKLIST — the caller's enabled human tasks".to_string(),
                "GET",
                format!("{base}/worklist"),
                200,
            ));
        }
        (None, _) => {
            notes.push(
                "Task legs omitted: no human task is reachable from the case start without an \
                 entry criterion or a conditional activation rule — no deterministic claim \
                 exists for a fresh instance."
                    .to_string(),
            );
            legs.push(leg(
                "WORKLIST — the caller's enabled human tasks".to_string(),
                "GET",
                format!("{base}/worklist"),
                200,
            ));
        }
    }
    // The Cedar gate's deterministic denial (issue #877): an item whose
    // capability API-key sessions provably cannot hold (no grant at all, or
    // a `never_both` conflict) answers 403 before the instance is touched.
    if let Some((item, capability)) = spec.items.iter().find_map(|item| {
        item.requires
            .as_deref()
            .filter(|capability| authz.api_key_denied(capability))
            .map(|capability| (&item.item, capability))
    }) {
        legs.push(leg(
            format!(
                "COMPLETE `{item}` — agent sessions cannot hold `{capability}` (Cedar gate, 403)"
            ),
            "POST",
            format!("{instance}/items/{item}/complete"),
            403,
        ));
    }
    legs.push(leg(
        "UNKNOWN instance — 404".to_string(),
        "GET",
        format!("{base}/{case}/{CASE_CONTRACT_MISSING_ID}"),
        404,
    ));
    let mut history = leg(
        "HISTORY — every engine event, stamped with the acting session".to_string(),
        "GET",
        format!("{instance}/history"),
        200,
    );
    history.asserts = vec![
        "jsonpath \"$.data\" count > 0".to_string(),
        "jsonpath \"$.audit\" isCollection".to_string(),
    ];
    legs.push(history);
    admin_legs(&base, &instance, &definition, authz, &mut notes, &mut legs);
    render(tera, case, notes, legs)
}

/// The admin endpoints' legs (issue #879): the `CaseAdmin` capability is
/// decided by the Cedar gate — admitted (bypass, or an actor-policy grant to
/// agent sessions) pins 200, a DETERMINISTIC denial pins 403, anything else
/// omits the legs with a note (never a guessed status).
fn admin_legs(
    base: &str,
    instance: &str,
    definition: &Value,
    authz: &CaseAuthzPlan,
    notes: &mut Vec<String>,
    legs: &mut Vec<Leg>,
) {
    let capability = super::cedar::ADMIN_CAPABILITY;
    let leg = |comment: String, url: String, expect: u16| Leg {
        comment,
        method: "GET",
        url,
        body: None,
        expect,
        capture: None,
        asserts: Vec::new(),
    };
    let sentry = definition
        .pointer("/plan_model/sentries")
        .and_then(Value::as_object)
        .and_then(|sentries| sentries.keys().next().cloned());
    if authz.api_key_admits(Some(capability)) {
        let mut stuck = leg(
            format!("ADMIN — stuck cases (the `{capability}` capability)"),
            format!("{base}/admin/stuck"),
            200,
        );
        stuck.asserts = vec!["jsonpath \"$.data\" isCollection".to_string()];
        legs.push(stuck);
        if let Some(sentry) = sentry {
            let admin_instance = instance.replacen(base, &format!("{base}/admin"), 1);
            let mut inspect = leg(
                format!("ADMIN — inspect sentry `{sentry}` of the pinned definition"),
                format!("{admin_instance}/sentries/{sentry}"),
                200,
            );
            inspect.asserts = vec![format!("jsonpath \"$.data.sentry\" == \"{sentry}\"")];
            legs.push(inspect);
            legs.push(leg(
                "ADMIN — an unknown sentry is a 404".to_string(),
                format!("{admin_instance}/sentries/no_such_sentry"),
                404,
            ));
        }
    } else if authz.api_key_denied(capability) {
        legs.push(leg(
            format!("ADMIN — agent sessions do not hold `{capability}` (Cedar gate, 403)"),
            format!("{base}/admin/stuck"),
            403,
        ));
    } else {
        notes.push(format!(
            "Admin legs omitted: API-key sessions hold `{capability}` only through a conditional \
             grant — no deterministic status."
        ));
    }
}

fn render(
    tera: &tera::Tera,
    case: &str,
    notes: Vec<String>,
    legs: Vec<Leg>,
) -> Result<String, Error> {
    crate::output::render_template(tera, CASE_HURL_TEMPLATE, &HurlContext { case, notes, legs })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(kind: &str, entry: bool) -> Value {
        json!({
            "kind": {"Task": {"task_type": kind}},
            "entry_criteria": if entry { json!([{"id": "c"}]) } else { json!([]) },
            "control": null,
        })
    }

    #[test]
    fn the_walk_activates_manual_stages_and_skips_entry_guarded_items() {
        let definition = json!({"plan_model": {"id": "Root", "plan_items": {
            "Root": {"kind": {"Stage": {"children": ["Guarded", "Intake"]}}, "entry_criteria": []},
            "Guarded": {"kind": {"Stage": {"children": ["Hidden"]}}, "entry_criteria": [{"id": "x"}]},
            "Hidden": task("User", false),
            "Intake": {"kind": {"Stage": {"children": ["Auto", "Verify"]}}, "entry_criteria": [], "control": null},
            "Auto": task("Process", false),
            "Verify": task("User", false),
        }}});
        assert_eq!(
            first_human_task(&definition),
            Some(TaskPath {
                activate: vec!["Intake".to_string()],
                task: "Verify".to_string(),
                task_manual: true,
            })
        );
    }

    #[test]
    fn no_reachable_human_task_is_none() {
        let definition = json!({"plan_model": {"id": "Root", "plan_items": {
            "Root": {"kind": {"Stage": {"children": ["Review"]}}},
            "Review": task("User", true),
        }}});
        assert_eq!(first_human_task(&definition), None);
    }

    #[test]
    fn an_item_agent_keys_cannot_hold_pins_a_cedar_403() {
        use crate::cases::spec::{CaseItemSpec, CaseSpec};
        let spec = CaseSpec {
            name: "Desk".into(),
            module: "desk".into(),
            requires: None,
            roles: vec![],
            case_file: vec![],
            items: vec![CaseItemSpec {
                item: "Approve".into(),
                kind: "task".into(),
                human: true,
                performer: None,
                requires: Some("Approve".into()),
                discretionary: false,
            }],
            start_roles: Vec::new(),
        };
        let definition = json!({"plan_model": {"id": "Root", "plan_items": {
            "Root": {"kind": {"Stage": {"children": []}}},
        }}})
        .to_string();
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        // Agent mode, the key holds no grant of `Approve`: deterministic 403.
        let agent = CaseAuthzPlan::default();
        let contract = case_hurl_contract(&tera, "v1", &spec, &definition, &agent).unwrap();
        assert!(contract.contains("items/Approve/complete"), "{contract}");
        assert!(contract.contains("HTTP 403"), "{contract}");
        // A conditional grant might hold: no leg (never a guessed status).
        let conditional = CaseAuthzPlan {
            conditional: vec![("api_key".into(), "Approve".into())],
            ..Default::default()
        };
        let contract = case_hurl_contract(&tera, "v1", &spec, &definition, &conditional).unwrap();
        assert!(!contract.contains("items/Approve/complete"), "{contract}");
        // Bypass: keys pass every gate.
        let bypass = CaseAuthzPlan {
            bypass: true,
            ..Default::default()
        };
        let contract = case_hurl_contract(&tera, "v1", &spec, &definition, &bypass).unwrap();
        assert!(!contract.contains("HTTP 403"), "{contract}");
    }

    #[test]
    fn the_admin_legs_follow_the_case_admin_capability() {
        use crate::cases::spec::CaseSpec;
        let spec = CaseSpec {
            name: "Desk".into(),
            module: "desk".into(),
            requires: None,
            roles: vec![],
            case_file: vec![],
            items: vec![],
            start_roles: Vec::new(),
        };
        let definition = json!({"plan_model": {"id": "Root", "plan_items": {
            "Root": {"kind": {"Stage": {"children": []}}},
        }, "sentries": {"sentry_X_entry_0": {"on_parts": [], "if_part": null}}}})
        .to_string();
        let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
        let bypass = CaseAuthzPlan {
            bypass: true,
            ..Default::default()
        };
        let contract = case_hurl_contract(&tera, "v1", &spec, &definition, &bypass).unwrap();
        assert!(contract.contains("cases/admin/stuck"), "{contract}");
        assert!(
            contract.contains("cases/admin/Desk/{{case_id}}/sentries/sentry_X_entry_0"),
            "{contract}"
        );
        assert!(contract.contains("sentries/no_such_sentry"), "{contract}");
        // Agent mode with no `CaseAdmin` grant: the deterministic 403.
        let agent = CaseAuthzPlan::default();
        let contract = case_hurl_contract(&tera, "v1", &spec, &definition, &agent).unwrap();
        assert!(contract.contains("cases/admin/stuck"), "{contract}");
        assert!(!contract.contains("/sentries/"), "{contract}");
    }
}
