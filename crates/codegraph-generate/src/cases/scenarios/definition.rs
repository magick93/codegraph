//! The slice of the engine `CaseDefinition` JSON the scenario derivation
//! reads: plan items (kind, entry criteria, required rule), stage
//! containment, sentries (on-parts + if-part), case-file items, and the
//! discretionary items with their planning context.
//!
//! codegraph-generate takes no cmmn-rs dependency, so the wire shape is read
//! as JSON; every field read here is the reference lowering's (the
//! `phero_backend_cmmn` goldens pin it) and an unexpected shape is a named
//! error, never a silently empty scenario set.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

/// A plan item definition's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ItemKind {
    Stage,
    Task,
    Milestone,
    /// A timer event listener (issue #878): fires on the clock (the timer
    /// worker), never on a drive.
    Timer,
    /// A host-raised `User` event listener (pherolang#452): a drive raises
    /// it with `CaseAction::UserEvent` — the signal the host sends.
    UserListener,
    /// Other event listeners and anything else (never a drive target).
    Other,
}

/// The item's required rule (CMMN §8.6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Required {
    No,
    /// A required rule without a condition: always required.
    Always,
    /// A required rule with a condition (not derived).
    Conditional,
}

/// One plan item definition.
#[derive(Debug, Clone)]
pub(super) struct Item {
    pub kind: ItemKind,
    /// Entry criteria sentry ids, in order (several criteria = OR).
    pub entry: Vec<String>,
    /// Exit criteria sentry ids.
    pub exit: Vec<String>,
    pub required: Required,
    /// Stage children, in declaration order.
    pub children: Vec<String>,
    /// The case-file items a task's `Input` parameter mappings read. The
    /// engine refuses to start the task while one is unavailable, so a drive
    /// seeds them (the lowering emits mappings since pherolang 04dad98).
    pub inputs: Vec<String>,
    /// `(case-file item, field)`: the fields an `Input` mapping's FEEL
    /// transformation reads off its item (`value.ticketNo` →
    /// `("ticket", "ticketNo")`). A seed of that item must carry them, or the
    /// engine fails the task start evaluating the mapping.
    pub input_fields: Vec<(String, String)>,
}

/// One on-part of a sentry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OnPart {
    /// A plan item standard event (`Complete`, `Occur`, …).
    PlanItem { source: String, event: String },
    /// A case-file item transition (`Create`, `Update`, …).
    CaseFile { item: String, transition: String },
    /// Any other on-part shape, verbatim.
    Other(String),
}

/// One sentry: its on-parts (all must fire) and optional FEEL if-part.
#[derive(Debug, Clone)]
pub(super) struct Sentry {
    pub on_parts: Vec<OnPart>,
    pub if_part: Option<String>,
}

/// One discretionary item with its planning context.
#[derive(Debug, Clone)]
pub(super) struct Discretionary {
    /// The discretionary item id (what `CaseAction::Plan` names).
    pub id: String,
    /// The plan item definition it instantiates.
    pub definition: String,
    /// The planning table's context plan item.
    pub context: String,
    /// No applicability rule on the item or its table.
    pub applicable: bool,
}

/// The parsed definition.
#[derive(Debug, Clone)]
pub(super) struct Definition {
    /// The root plan stage id (the case plan model).
    pub root: String,
    pub items: BTreeMap<String, Item>,
    /// Child plan item → containing stage (discretionary items → their
    /// planning context).
    pub parent: BTreeMap<String, String>,
    pub sentries: BTreeMap<String, Sentry>,
    /// Case-file item ids.
    pub case_file: BTreeSet<String>,
    pub discretionary: Vec<Discretionary>,
}

fn object<'a>(value: &'a Value, what: &str) -> Result<&'a serde_json::Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("the definition's `{what}` is not an object"))
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_string)
}

fn criteria(item: &Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(Value::as_array)
        .map(|criteria| {
            criteria
                .iter()
                .filter_map(|criterion| criterion.get("sentry_ref").and_then(string))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_item(value: &Value) -> Item {
    let kind_value = value.get("kind");
    let (kind, children) = match kind_value.and_then(Value::as_object) {
        Some(kind) if kind.contains_key("Stage") => (
            ItemKind::Stage,
            kind.get("Stage")
                .and_then(|stage| stage.get("children"))
                .and_then(Value::as_array)
                .map(|children| children.iter().filter_map(string).collect())
                .unwrap_or_default(),
        ),
        Some(kind) if kind.contains_key("Task") => (ItemKind::Task, Vec::new()),
        Some(kind) if kind.contains_key("Milestone") => (ItemKind::Milestone, Vec::new()),
        Some(kind)
            if kind
                .get("EventListener")
                .and_then(|listener| listener.get("Timer"))
                .is_some() =>
        {
            (ItemKind::Timer, Vec::new())
        }
        Some(kind)
            if kind
                .get("EventListener")
                .is_some_and(|listener| listener.as_str() == Some("User")) =>
        {
            (ItemKind::UserListener, Vec::new())
        }
        _ => (ItemKind::Other, Vec::new()),
    };
    let required = match value
        .get("control")
        .and_then(|control| control.get("required_rule"))
    {
        None | Some(Value::Null) => Required::No,
        Some(rule) => match rule.get("condition") {
            None | Some(Value::Null) => Required::Always,
            Some(_) => Required::Conditional,
        },
    };
    Item {
        kind,
        entry: criteria(value, "entry_criteria"),
        exit: criteria(value, "exit_criteria"),
        required,
        children,
        inputs: input_items(kind_value),
        input_fields: input_fields(kind_value),
    }
}

/// The case-file items a task composition's `Input` mappings read, in
/// declaration order, deduplicated.
fn input_items(kind: Option<&Value>) -> Vec<String> {
    let mut items: Vec<String> = Vec::new();
    let Some(compositions) = kind
        .and_then(|kind| kind.get("Task"))
        .and_then(|task| task.get("composition"))
        .and_then(Value::as_object)
    else {
        return items;
    };
    for composition in compositions.values() {
        let mappings = composition.get("mappings").and_then(Value::as_array);
        for mapping in mappings.into_iter().flatten() {
            if mapping.get("direction").and_then(Value::as_str) != Some("Input") {
                continue;
            }
            if let Some(item) = mapping.get("case_file_item").and_then(string)
                && !items.contains(&item)
            {
                items.push(item);
            }
        }
    }
    items
}

/// The `(item, field)` pairs the `Input` mappings' `value.<field>` FEEL
/// transformations read, in declaration order, deduplicated.
fn input_fields(kind: Option<&Value>) -> Vec<(String, String)> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let Some(compositions) = kind
        .and_then(|kind| kind.get("Task"))
        .and_then(|task| task.get("composition"))
        .and_then(Value::as_object)
    else {
        return fields;
    };
    for composition in compositions.values() {
        let mappings = composition.get("mappings").and_then(Value::as_array);
        for mapping in mappings.into_iter().flatten() {
            if mapping.get("direction").and_then(Value::as_str) != Some("Input") {
                continue;
            }
            let (Some(item), Some(source)) = (
                mapping.get("case_file_item").and_then(string),
                mapping
                    .get("transformation")
                    .and_then(|t| t.get("source"))
                    .and_then(Value::as_str),
            ) else {
                continue;
            };
            let Some(field) = source.trim().strip_prefix("value.") else {
                continue;
            };
            if !field.is_empty()
                && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !fields.iter().any(|(i, f)| *i == item && f == field)
            {
                fields.push((item, field.to_string()));
            }
        }
    }
    fields
}

fn parse_on_part(value: &Value) -> OnPart {
    if let Some(plan_item) = value.get("PlanItem")
        && let (Some(source), Some(event)) = (
            plan_item.get("source").and_then(string),
            plan_item.get("event").and_then(string),
        )
    {
        return OnPart::PlanItem { source, event };
    }
    if let Some(case_file) = value.get("CaseFileItem")
        && let (Some(item), Some(transition)) = (
            case_file.get("source").and_then(string),
            case_file.get("transition").and_then(string),
        )
    {
        return OnPart::CaseFile { item, transition };
    }
    OnPart::Other(value.to_string())
}

fn parse_sentry(value: &Value) -> Sentry {
    Sentry {
        on_parts: value
            .get("on_parts")
            .and_then(Value::as_array)
            .map(|parts| parts.iter().map(parse_on_part).collect())
            .unwrap_or_default(),
        if_part: value
            .get("if_part")
            .and_then(|if_part| if_part.get("source"))
            .and_then(string),
    }
}

fn has_rules(value: &Value) -> bool {
    value
        .get("applicability_rules")
        .and_then(Value::as_array)
        .is_some_and(|rules| !rules.is_empty())
}

impl Definition {
    /// Parse the engine `CaseDefinition` JSON.
    pub fn parse(json: &str) -> Result<Self, String> {
        let value: Value = serde_json::from_str(json)
            .map_err(|error| format!("the definition is not JSON: {error}"))?;
        let plan_model = value
            .get("plan_model")
            .ok_or_else(|| "the definition carries no `plan_model`".to_string())?;
        let root = plan_model
            .get("id")
            .and_then(string)
            .ok_or_else(|| "the plan model carries no `id`".to_string())?;
        let mut items = BTreeMap::new();
        let plan_items = plan_model.get("plan_items").unwrap_or(&Value::Null);
        for (name, item) in object(plan_items, "plan_model.plan_items")? {
            items.insert(name.clone(), parse_item(item));
        }
        let mut parent = BTreeMap::new();
        for (name, item) in &items {
            for child in &item.children {
                parent.insert(child.clone(), name.clone());
            }
        }
        let mut sentries = BTreeMap::new();
        if let Some(map) = plan_model.get("sentries").and_then(Value::as_object) {
            for (id, sentry) in map {
                sentries.insert(id.clone(), parse_sentry(sentry));
            }
        }
        let case_file = value
            .get("case_file_model")
            .and_then(|model| model.get("items"))
            .and_then(Value::as_object)
            .map(|items| items.keys().cloned().collect())
            .unwrap_or_default();
        let mut discretionary = Vec::new();
        let tables = plan_model.get("planning_tables").and_then(Value::as_object);
        let discretionary_items = plan_model
            .get("discretionary_items")
            .and_then(Value::as_object);
        for table in tables.into_iter().flat_map(|tables| tables.values()) {
            let context = table
                .get("context")
                .and_then(Value::as_object)
                .and_then(|context| context.values().next())
                .and_then(string)
                .ok_or_else(|| "a planning table names no context".to_string())?;
            let table_rules = has_rules(table);
            for id in table
                .get("items")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(string)
            {
                let item = discretionary_items
                    .and_then(|items| items.get(&id))
                    .ok_or_else(|| format!("the planning table names an unknown item `{id}`"))?;
                let definition = item
                    .get("definition_ref")
                    .and_then(string)
                    .ok_or_else(|| format!("discretionary item `{id}` has no definition"))?;
                parent.insert(definition.clone(), context.clone());
                discretionary.push(Discretionary {
                    id,
                    definition,
                    context: context.clone(),
                    applicable: !table_rules && !has_rules(item),
                });
            }
        }
        Ok(Self {
            root,
            items,
            parent,
            sentries,
            case_file,
            discretionary,
        })
    }

    /// The item's kind (`Other` for an unknown name).
    pub fn kind(&self, item: &str) -> ItemKind {
        self.items
            .get(item)
            .map_or(ItemKind::Other, |item| item.kind)
    }

    /// Whether the item is instantiated only by planning.
    pub fn is_discretionary(&self, item: &str) -> bool {
        self.discretionary.iter().any(|d| d.definition == item)
    }

    /// The item's entry criteria sentries, in order.
    pub fn entry_criteria(&self, item: &str) -> Vec<&Sentry> {
        self.items
            .get(item)
            .map(|item| {
                item.entry
                    .iter()
                    .filter_map(|id| self.sentries.get(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The item's exit criteria sentries, in order.
    pub fn exit_criteria(&self, item: &str) -> Vec<&Sentry> {
        self.items
            .get(item)
            .map(|item| {
                item.exit
                    .iter()
                    .filter_map(|id| self.sentries.get(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The item's containing stages, nearest first, the root excluded.
    pub fn ancestors(&self, item: &str) -> Vec<String> {
        let mut chain = Vec::new();
        let mut current = item;
        while let Some(parent) = self.parent.get(current) {
            if *parent == self.root || chain.contains(parent) {
                break;
            }
            chain.push(parent.clone());
            current = parent;
        }
        chain
    }

    /// The host-raised `User` event listeners, in definition order.
    pub fn user_listeners(&self) -> Vec<String> {
        self.order()
            .into_iter()
            .filter(|item| self.kind(item) == ItemKind::UserListener)
            .collect()
    }

    /// Entry criterion `index` of the item.
    pub fn criterion(&self, item: &str, index: usize) -> Option<&Sentry> {
        self.entry_criteria(item).get(index).copied()
    }

    /// Every stage plan item (the root included), sorted.
    pub fn stages(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|(_, item)| item.kind == ItemKind::Stage)
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Plan items in declaration order: a depth-first walk of the stage
    /// containment from the root, then anything unreached (sorted).
    pub fn order(&self) -> Vec<String> {
        let mut order = Vec::new();
        let mut seen = BTreeSet::new();
        let mut stack = vec![self.root.clone()];
        while let Some(name) = stack.pop() {
            if !seen.insert(name.clone()) {
                continue;
            }
            if name != self.root {
                order.push(name.clone());
            }
            if let Some(item) = self.items.get(&name) {
                stack.extend(item.children.iter().rev().cloned());
            }
        }
        for name in self.items.keys() {
            if !seen.contains(name) {
                order.push(name.clone());
            }
        }
        order
    }
}

/// A recognised if-part: the closed set the derivation can satisfy and
/// falsify from the case file alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Condition {
    /// `x = {}` — the item has not been created (an uncreated item surfaces
    /// as an empty context; the lowering of `x == null`).
    Absent(String),
    /// `count(x) > 0` — the item holds a non-empty list.
    NonEmpty(String),
    /// `x.field = "literal"`.
    FieldEquals {
        item: String,
        field: String,
        literal: String,
    },
}

fn identifier(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !text.starts_with(|c: char| c.is_ascii_digit()))
    .then_some(text)
}

impl Condition {
    /// Recognise `source` over the case-file items; `None` outside the set.
    pub fn parse(source: &str, case_file: &BTreeSet<String>) -> Option<Self> {
        let source = source.trim();
        let known = |item: &str| case_file.contains(item).then(|| item.to_string());
        if let Some(item) = source.strip_suffix("= {}") {
            return known(identifier(item)?).map(Condition::Absent);
        }
        if let Some(rest) = source.strip_prefix("count(")
            && let Some((item, tail)) = rest.split_once(')')
            && tail.trim() == "> 0"
        {
            return known(identifier(item)?).map(Condition::NonEmpty);
        }
        let (left, right) = source.split_once('=')?;
        let (item, field) = left.trim().split_once('.')?;
        let literal = right.trim().strip_prefix('"')?.strip_suffix('"')?;
        if literal.contains(['"', '\\', '#']) {
            return None;
        }
        Some(Condition::FieldEquals {
            item: known(identifier(item)?)?,
            field: identifier(field)?.to_string(),
            literal: literal.to_string(),
        })
    }

    /// The case-file item the condition reads.
    pub fn item(&self) -> &str {
        match self {
            Condition::Absent(item) | Condition::NonEmpty(item) => item,
            Condition::FieldEquals { item, .. } => item,
        }
    }
}
