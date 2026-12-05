//! The static case surface the case API plane reads (issue #874, epic #872
//! C2): per case, its gate (`requires`), its roles with their `.actor`
//! bindings, its case-file item names, and per plan item the kind, the
//! performer, the item capability, and whether it is a human task or a
//! discretionary item.
//!
//! Two sources, never a second lowering: the graph mirror
//! ([`codegraph_core::types::CaseNode`]) carries the authored bindings, and
//! the engine-ready definition JSON (the ONE reference lowering) carries the
//! engine's own facts — the task type (`User` = a human task), the
//! discretionary items, the containment tree and the manual-activation
//! rules the hurl planner reads.

use serde::Serialize;
use serde_json::Value;

use codegraph_core::types::CaseNode;

/// One case's static surface.
#[derive(Debug, Clone, Serialize)]
pub struct CaseSpec {
    /// The case name (the route segment and the runtime registry key).
    pub name: String,
    /// The owning `.ddd` module (the OpenAPI domain document it joins).
    pub module: String,
    /// The capability starting the case requires (CM3).
    pub requires: Option<String>,
    /// `(role, bound actor)` in declaration order.
    pub roles: Vec<CaseRoleSpec>,
    /// Case-file item names, in declaration order.
    pub case_file: Vec<String>,
    /// Plan items (declared ones plus discretionary targets), in
    /// declaration order.
    pub items: Vec<CaseItemSpec>,
    /// The roles performing the human tasks of the case's first stage (the
    /// work a started case opens with), declaration order, deduplicated:
    /// absent an explicit start capability, who may start the case
    /// (issue #970 §4).
    pub start_roles: Vec<String>,
}

/// A case role and the `.actor` actor it binds, when it binds one.
#[derive(Debug, Clone, Serialize)]
pub struct CaseRoleSpec {
    /// The role name.
    pub name: String,
    /// The bound actor (the resolved `actorRef`, else the authored name).
    pub actor: Option<String>,
}

/// One plan item's static surface.
#[derive(Debug, Clone, Serialize)]
pub struct CaseItemSpec {
    /// The plan item name (= its engine definition id, the route segment).
    pub item: String,
    /// The authored kind keyword (`task`/`service`/`milestone`/`stage`/…).
    pub kind: String,
    /// A `User` task — the worklist and the claim surface.
    pub human: bool,
    /// The performing case role.
    pub performer: Option<String>,
    /// The capability acting on the item requires (CM3).
    pub requires: Option<String>,
    /// The item is the target of a discretionary item (planned, never
    /// instantiated at start).
    pub discretionary: bool,
}

/// Build the static surface of one case.
pub fn case_spec(case: &CaseNode) -> CaseSpec {
    let definition: Value = serde_json::from_str(&case.definition_json).unwrap_or(Value::Null);
    let plan_items = definition
        .pointer("/plan_model/plan_items")
        .and_then(Value::as_object);
    let discretionary_targets: Vec<String> = definition
        .pointer("/plan_model/discretionary_items")
        .and_then(Value::as_object)
        .map(|items| {
            items
                .values()
                .filter_map(|item| item.get("definition_ref").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let task_type = |name: &str| -> Option<String> {
        plan_items?
            .get(name)?
            .pointer("/kind/Task/task_type")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let items = case
        .plan_items
        .iter()
        .map(|item| {
            let task = task_type(&item.name);
            // A decision task crosses as a `task` whose binding is `invokes`.
            let kind = if item.invokes.is_some() || item.invokes_ref.is_some() {
                "decision".to_string()
            } else {
                item.kind.clone()
            };
            CaseItemSpec {
                item: item.name.clone(),
                kind,
                human: task.as_deref() == Some("User"),
                performer: item.performer.clone(),
                requires: item
                    .requires_ref
                    .as_ref()
                    .map(|capability| capability.name.clone())
                    .or_else(|| item.requires.clone()),
                discretionary: discretionary_targets.contains(&item.name),
            }
        })
        .collect();
    CaseSpec {
        name: case.name.clone(),
        module: case.module.clone(),
        requires: case
            .requires_ref
            .as_ref()
            .map(|capability| capability.name.clone())
            .or_else(|| case.requires.clone()),
        roles: case
            .roles
            .iter()
            .map(|role| CaseRoleSpec {
                name: role.name.clone(),
                actor: role
                    .actor_ref
                    .as_ref()
                    .map(|actor| actor.name.clone())
                    .or_else(|| role.actor.clone()),
            })
            .collect(),
        case_file: case
            .case_file
            .iter()
            .map(|item| item.name.clone())
            .collect(),
        items,
        start_roles: first_stage_roles(&definition),
    }
}

/// The `required_role`s of the human tasks under the case's first stage
/// (its plan model's first `Stage` child), or under the plan model itself
/// when it has no stage.
fn first_stage_roles(definition: &Value) -> Vec<String> {
    let Some(items) = definition
        .pointer("/plan_model/plan_items")
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    let children = |name: &str| -> Vec<String> {
        items
            .get(name)
            .and_then(|item| item.pointer("/kind/Stage/children"))
            .and_then(Value::as_array)
            .map(|children| {
                children
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    let is_stage = |name: &str| {
        items
            .get(name)
            .is_some_and(|item| item.pointer("/kind/Stage").is_some())
    };
    let Some(root) = definition.pointer("/plan_model/id").and_then(Value::as_str) else {
        return Vec::new();
    };
    let first = children(root)
        .into_iter()
        .find(|child| is_stage(child))
        .unwrap_or_else(|| root.to_string());
    let mut roles = Vec::new();
    let mut queue = vec![first];
    while let Some(name) = queue.pop() {
        for child in children(&name) {
            if is_stage(&child) {
                queue.push(child);
                continue;
            }
            let role = items
                .get(&child)
                .and_then(|item| item.pointer("/kind/Task"))
                .filter(|task| task.get("task_type").and_then(Value::as_str) == Some("User"))
                .and_then(|task| task.get("required_role"))
                .and_then(Value::as_str);
            if let Some(role) = role
                && !roles.iter().any(|known| known == role)
            {
                roles.push(role.to_string());
            }
        }
    }
    roles
}

/// How a plan item enters at the engine's entry decision, read from the
/// lowered definition (CMMN 1.1 §8.6.2): an absent `ManualActivationRule`
/// (or one with no condition) is TRUE — the item waits `Enabled` for a
/// human (`activate`); a rule with a condition is undecidable statically.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryActivation {
    /// The item waits `Enabled` (the CMMN manual-activation default).
    Manual,
    /// The item starts `Active` on its own.
    Automatic,
    /// The rule carries a condition — no static verdict.
    Undecided,
}

/// The entry activation of a plan item definition.
pub fn entry_activation(definition: &Value, item: &str) -> EntryActivation {
    let rule = definition
        .pointer(&format!(
            "/plan_model/plan_items/{item}/control/manual_activation_rule"
        ))
        .filter(|rule| !rule.is_null());
    match rule {
        None => EntryActivation::Manual,
        Some(rule) => match rule
            .get("condition")
            .filter(|condition| !condition.is_null())
            .map(|condition| condition.get("source").and_then(Value::as_str))
        {
            None => EntryActivation::Manual,
            Some(Some(source)) if source.trim() == "true" => EntryActivation::Manual,
            Some(Some(source)) if source.trim() == "false" => EntryActivation::Automatic,
            Some(_) => EntryActivation::Undecided,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn absent_rule_is_manual_and_a_condition_is_undecided() {
        let definition = json!({"plan_model": {"plan_items": {
            "A": {"control": null},
            "B": {"control": {"manual_activation_rule": {"condition": null}}},
            "C": {"control": {"manual_activation_rule": {"condition": {"language": "Feel", "source": "false"}}}},
            "D": {"control": {"manual_activation_rule": {"condition": {"language": "Feel", "source": "x > 1"}}}},
        }}});
        assert_eq!(entry_activation(&definition, "A"), EntryActivation::Manual);
        assert_eq!(entry_activation(&definition, "B"), EntryActivation::Manual);
        assert_eq!(
            entry_activation(&definition, "C"),
            EntryActivation::Automatic
        );
        assert_eq!(
            entry_activation(&definition, "D"),
            EntryActivation::Undecided
        );
    }
}
