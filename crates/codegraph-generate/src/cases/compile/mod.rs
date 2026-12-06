//! Compile a CMMN plan model to native Cloudflare Workflow code (issue
//! #971, decision in `docs/tdd/971-compiled-case-workflows.tdd.md`).
//!
//! On `cloudflareWorkers` the runtime is Cloudflare Workflows *or* cmmn-rs,
//! never both: cmmn-rs validates and lowers the `.cmmn` at ingest (the one
//! reference lowering) and stays the conformance oracle; this module turns
//! the lowered engine `CaseDefinition` JSON into a TypeScript plan function
//! whose structure follows the plan model:
//!
//! | CMMN | emitted |
//! |---|---|
//! | stage | an async function; children run concurrently |
//! | human task | `rt.human("<Stage>/<Task>", …)` — a named `waitForEvent` |
//! | milestone | `rt.milestone("<Stage>/<Milestone>")` — a named step |
//! | timer listener | `rt.timer("<Stage>/<Timer>", ms)` — a named sleep |
//! | sentry, several on-parts (AND) | `Promise.all` over the sources' signals |
//! | several criteria (OR) / an exit criterion | `rt.settle(…)`: a race pinned by a step |
//! | case-file on-part + if-part | `rt.caseFile(…)` with the if-part compiled to TS |
//! | planning table | `rt.plan(…)`: a loop over typed planning waits |
//! | required / autoComplete | the stage resolves on its required items |
//!
//! A construct outside the supported subset is a named [`Refusal`]: with no
//! interpreter fallback on the edge, doctor reports it per case and the case
//! stays on the in-host runtime until the compiler covers it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use serde_json::Value;

/// Why a case cannot compile (one per offending construct).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The plan item, sentry or construct the refusal names.
    pub at: String,
    /// What the compiler cannot express yet.
    pub reason: String,
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "`{}`: {}", self.at, self.reason)
    }
}

/// A compiled case plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledPlan {
    /// The TypeScript module (`export async function plan(rt)`).
    pub module: String,
    /// The case-file `(item, transition)` keys the plan listens to: the
    /// event types the host must deliver (`casefile-<item>-<transition>`).
    pub case_file_keys: Vec<(String, String)>,
    /// Every named wait/step the plan can reach, in emission order (the
    /// readable Workflows introspection surface).
    pub steps: Vec<String>,
    /// What the host (the case API, the task index) needs to address the
    /// plan's typed events.
    pub manifest: PlanManifest,
}

/// The addressable surface of a compiled plan (issue #971): the case API
/// routes commands to these paths and event types.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct PlanManifest {
    /// Every human task (discretionary ones included), by plan item.
    pub tasks: Vec<ManifestTask>,
    /// Planning stage → the discretionary items it offers.
    pub planning: Vec<ManifestPlanning>,
    /// Every milestone, by plan item.
    pub milestones: Vec<ManifestItem>,
    /// Every automated (service / decision) task, by plan item.
    pub automated: Vec<ManifestItem>,
    /// `(item, transition)` case-file keys the plan listens to.
    pub case_file: Vec<ManifestCaseFile>,
}

/// One human task.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ManifestTask {
    pub item: String,
    /// The step/wait path (`<Stage>/<Task>`; a discretionary task's runtime
    /// path appends `#<n>`).
    pub path: String,
    pub role: Option<String>,
    pub discretionary: bool,
}

/// A planning table.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ManifestPlanning {
    pub stage: String,
    pub options: Vec<String>,
}

/// A plan item and its path.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ManifestItem {
    pub item: String,
    pub path: String,
}

/// A case-file event key.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ManifestCaseFile {
    pub item: String,
    pub transition: String,
}

impl CompiledPlan {
    /// The manifest as a TypeScript export appended to the plan module.
    pub fn manifest_ts(&self) -> String {
        format!(
            "\n/** The plan's addressable surface: the case API routes commands to these\n \
             * paths and typed events (codegraph #971). */\nexport const MANIFEST = {} as const;\n",
            serde_json::to_string_pretty(&self.manifest).expect("a manifest serializes")
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Kind {
    Stage {
        children: Vec<String>,
        auto_complete: bool,
    },
    Human {
        role: Option<String>,
    },
    Automated,
    Milestone,
    Timer {
        millis: u64,
    },
}

#[derive(Debug, Clone)]
struct Item {
    id: String,
    kind: Kind,
    entry: Vec<String>,
    exit: Vec<String>,
    required: bool,
}

#[derive(Debug, Clone)]
enum OnPart {
    PlanItem { source: String, event: String },
    CaseFile { item: String, transition: String },
}

#[derive(Debug, Clone)]
struct Sentry {
    on_parts: Vec<OnPart>,
    if_part: Option<String>,
}

struct Plan {
    case: String,
    root: String,
    items: BTreeMap<String, Item>,
    sentries: BTreeMap<String, Sentry>,
    case_file: BTreeSet<String>,
    /// Planning context stage → the discretionary definitions it offers.
    planning: BTreeMap<String, Vec<String>>,
    /// Discretionary definitions (never instantiated at stage entry).
    discretionary: BTreeSet<String>,
}

/// Compile one case's engine definition. `Err` carries every refusal.
pub fn compile_case(case: &str, definition_json: &str) -> Result<CompiledPlan, Vec<Refusal>> {
    let plan = parse(case, definition_json).map_err(|reason| {
        vec![Refusal {
            at: case.to_string(),
            reason,
        }]
    })?;
    let refusals = plan.refusals();
    if !refusals.is_empty() {
        return Err(refusals);
    }
    let mut emitter = Emitter {
        plan: &plan,
        out: String::new(),
        steps: Vec::new(),
        keys: BTreeSet::new(),
    };
    emitter.emit();
    // Import only the if-part helpers the plan uses (no unused imports in
    // the generated tree).
    let helpers: Vec<&str> = ["absent", "count", "field"]
        .into_iter()
        .filter(|helper| emitter.out.contains(&format!("{helper}(file, ")))
        .collect();
    let mut names: Vec<String> = helpers.iter().map(|h| h.to_string()).collect();
    names.extend(["type CaseFile", "type CaseRun", "type Signals"].map(String::from));
    let module = emitter.out.replacen(
        "import { absent, count, field, type CaseFile, type CaseRun, type Signals }",
        &format!("import {{ {} }}", names.join(", ")),
        1,
    );
    let manifest = emitter.manifest();
    Ok(CompiledPlan {
        module,
        case_file_keys: emitter.keys.into_iter().collect(),
        steps: emitter.steps,
        manifest,
    })
}

// ── Parsing ────────────────────────────────────────────────────────────────

// The refusals recorded while parsing items (surfaced by `refusals`).
thread_local! {
    static PARSE_REFUSALS: std::cell::RefCell<Vec<Refusal>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn parse(case: &str, json: &str) -> Result<Plan, String> {
    PARSE_REFUSALS.with(|r| r.borrow_mut().clear());
    let value: Value =
        serde_json::from_str(json).map_err(|e| format!("the definition is not JSON: {e}"))?;
    let model = value
        .get("plan_model")
        .ok_or("the definition carries no `plan_model`")?;
    let root = model
        .get("id")
        .and_then(Value::as_str)
        .ok_or("the plan model carries no `id`")?
        .to_string();
    let mut items = BTreeMap::new();
    for (id, item) in model
        .get("plan_items")
        .and_then(Value::as_object)
        .ok_or("the plan model carries no `plan_items`")?
    {
        items.insert(id.clone(), parse_item(id, item));
    }
    let mut sentries = BTreeMap::new();
    for (id, sentry) in model
        .get("sentries")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        sentries.insert(id.clone(), parse_sentry(id, sentry));
    }
    let case_file = value
        .pointer("/case_file_model/items")
        .and_then(Value::as_object)
        .map(|items| items.keys().cloned().collect())
        .unwrap_or_default();
    let mut planning: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut discretionary = BTreeSet::new();
    let disc_items = model.get("discretionary_items").and_then(Value::as_object);
    for table in model
        .get("planning_tables")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|tables| tables.values())
    {
        let Some(context) = table
            .get("context")
            .and_then(|c| c.get("Stage"))
            .and_then(Value::as_str)
        else {
            refuse(
                table
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("planning"),
                "a planning table whose context is not a stage",
            );
            continue;
        };
        if non_empty(table, "applicability_rules") {
            refuse(context, "a planning table with applicability rules");
        }
        for id in table
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let Some(item) = disc_items.and_then(|items| items.get(id)) else {
                refuse(id, "a planning table names an unknown discretionary item");
                continue;
            };
            if non_empty(item, "applicability_rules") {
                refuse(id, "a discretionary item with applicability rules");
            }
            if let Some(definition) = item.get("definition_ref").and_then(Value::as_str) {
                planning
                    .entry(context.to_string())
                    .or_default()
                    .push(definition.to_string());
                discretionary.insert(definition.to_string());
            }
        }
    }
    Ok(Plan {
        case: case.to_string(),
        root,
        items,
        sentries,
        case_file,
        planning,
        discretionary,
    })
}

fn refuse(at: &str, reason: &str) {
    PARSE_REFUSALS.with(|r| {
        r.borrow_mut().push(Refusal {
            at: at.to_string(),
            reason: reason.to_string(),
        })
    });
}

fn non_empty(value: &Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(Value::as_array)
        .is_some_and(|rules| !rules.is_empty())
}

fn criteria(item: &Value, key: &str) -> Vec<String> {
    item.get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("sentry_ref").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

fn parse_item(id: &str, item: &Value) -> Item {
    let kind_value = item.get("kind").unwrap_or(&Value::Null);
    let kind = if let Some(stage) = kind_value.get("Stage") {
        Kind::Stage {
            children: stage
                .get("children")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            auto_complete: stage
                .get("auto_complete")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    } else if let Some(task) = kind_value.get("Task") {
        match task.get("task_type").and_then(Value::as_str) {
            Some("User") => Kind::Human {
                role: task
                    .get("required_role")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            },
            Some("Process" | "Decision" | "Case") => Kind::Automated,
            other => {
                refuse(id, &format!("a task of type {other:?}"));
                Kind::Automated
            }
        }
    } else if kind_value.get("Milestone").is_some() {
        Kind::Milestone
    } else if let Some(listener) = kind_value.get("EventListener") {
        match listener
            .get("Timer")
            .and_then(|t| t.get("duration_iso"))
            .and_then(Value::as_str)
            .map(iso_millis)
        {
            Some(Ok(millis)) => Kind::Timer { millis },
            Some(Err(reason)) => {
                refuse(id, &reason);
                Kind::Milestone
            }
            None => {
                refuse(
                    id,
                    "a non-timer event listener (host-raised listeners land with the event \
                     wiring)",
                );
                Kind::Milestone
            }
        }
    } else {
        refuse(id, "an unknown plan item kind");
        Kind::Milestone
    };
    let control = item.get("control").unwrap_or(&Value::Null);
    let required = match control.get("required_rule") {
        None | Some(Value::Null) => false,
        Some(rule) => {
            if rule.get("condition").is_some_and(|c| !c.is_null()) {
                refuse(id, "a conditional required rule");
            }
            true
        }
    };
    if control
        .get("repetition_rule")
        .is_some_and(|rule| !rule.is_null())
    {
        refuse(id, "a repetition rule");
    }
    if control
        .get("manual_activation_rule")
        .is_some_and(|rule| !rule.is_null())
    {
        refuse(id, "a manual activation rule");
    }
    Item {
        id: id.to_string(),
        kind,
        entry: criteria(item, "entry_criteria"),
        exit: criteria(item, "exit_criteria"),
        required,
    }
}

fn parse_sentry(id: &str, sentry: &Value) -> Sentry {
    let mut on_parts = Vec::new();
    for part in sentry
        .get("on_parts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(plan) = part.get("PlanItem") {
            on_parts.push(OnPart::PlanItem {
                source: str_at(plan, "source"),
                event: str_at(plan, "event"),
            });
        } else if let Some(file) = part.get("CaseFileItem") {
            on_parts.push(OnPart::CaseFile {
                item: str_at(file, "source"),
                transition: str_at(file, "transition"),
            });
        } else {
            refuse(id, &format!("an on-part of shape {part}"));
        }
    }
    Sentry {
        on_parts,
        if_part: sentry
            .get("if_part")
            .and_then(|p| p.get("source"))
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

fn str_at(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// An ISO-8601 duration (`P14D`, `PT2H30M`, `P1DT12H`) in milliseconds.
/// Year and month designators are calendar-dependent and refused (the
/// lowering already refuses them for the engine).
pub fn iso_millis(iso: &str) -> Result<u64, String> {
    let bad = || format!("the timer duration `{iso}` is not a fixed ISO-8601 duration");
    let rest = iso.strip_prefix('P').ok_or_else(bad)?;
    let (date, time) = rest.split_once('T').unwrap_or((rest, ""));
    let mut total: u64 = 0;
    let mut take = |part: &str, units: &[(char, u64)]| -> Result<(), String> {
        let mut number = String::new();
        for c in part.chars() {
            if c.is_ascii_digit() {
                number.push(c);
                continue;
            }
            let unit = units.iter().find(|(u, _)| *u == c).ok_or_else(bad)?;
            let n: u64 = number.parse().map_err(|_| bad())?;
            total += n * unit.1;
            number.clear();
        }
        if number.is_empty() {
            Ok(())
        } else {
            Err(bad())
        }
    };
    take(date, &[('W', 604_800_000), ('D', 86_400_000)])?;
    take(time, &[('H', 3_600_000), ('M', 60_000), ('S', 1_000)])?;
    if total == 0 {
        return Err(bad());
    }
    Ok(total)
}

// ── Supported subset ───────────────────────────────────────────────────────

impl Plan {
    fn refusals(&self) -> Vec<Refusal> {
        let mut out: Vec<Refusal> = PARSE_REFUSALS.with(|r| r.borrow().clone());
        let mut seen_sentries = BTreeSet::new();
        for item in self.items.values() {
            for sentry_id in item.entry.iter().chain(&item.exit) {
                if !seen_sentries.insert(sentry_id.clone()) {
                    continue;
                }
                let Some(sentry) = self.sentries.get(sentry_id) else {
                    out.push(refusal(sentry_id, "an unknown sentry"));
                    continue;
                };
                let files = sentry
                    .on_parts
                    .iter()
                    .filter(|p| matches!(p, OnPart::CaseFile { .. }))
                    .count();
                let plans = sentry.on_parts.len() - files;
                if files > 1 {
                    out.push(refusal(
                        sentry_id,
                        "several case-file on-parts in one sentry",
                    ));
                }
                if files == 1 && plans > 0 {
                    out.push(refusal(
                        sentry_id,
                        "a sentry combining plan-item and case-file on-parts",
                    ));
                }
                if sentry.on_parts.is_empty() {
                    out.push(refusal(sentry_id, "a sentry with no on-part"));
                }
                if let Some(if_part) = &sentry.if_part {
                    if files == 0 {
                        out.push(refusal(
                            sentry_id,
                            "an if-part without a case-file on-part (it would be evaluated \
                             once, never re-armed)",
                        ));
                    }
                    if let Err(reason) = compile_condition(if_part, &self.case_file) {
                        out.push(refusal(sentry_id, &reason));
                    }
                }
                for part in &sentry.on_parts {
                    match part {
                        OnPart::PlanItem { source, event } => {
                            match (self.items.get(source).map(|i| &i.kind), event.as_str()) {
                                (None, _) => out.push(refusal(
                                    sentry_id,
                                    &format!("an on-part naming unknown plan item `{source}`"),
                                )),
                                (Some(Kind::Milestone | Kind::Timer { .. }), "Occur")
                                | (
                                    Some(Kind::Stage { .. } | Kind::Human { .. } | Kind::Automated),
                                    "Complete",
                                ) => {}
                                (Some(_), event) => out.push(refusal(
                                    sentry_id,
                                    &format!("the `{source}.{event}` on-part"),
                                )),
                            }
                        }
                        OnPart::CaseFile { item, transition } => {
                            if !self.case_file.contains(item) {
                                out.push(refusal(
                                    sentry_id,
                                    &format!("an on-part naming unknown case-file item `{item}`"),
                                ));
                            }
                            if !matches!(transition.as_str(), "Create" | "Update" | "Delete") {
                                out.push(refusal(
                                    sentry_id,
                                    &format!("the `{item}.{transition}` case-file transition"),
                                ));
                            }
                        }
                    }
                }
            }
            match &item.kind {
                Kind::Milestone | Kind::Timer { .. } if !item.exit.is_empty() => {
                    out.push(refusal(
                        &item.id,
                        "an exit criterion on a milestone or timer",
                    ));
                }
                Kind::Timer { .. } if !item.entry.is_empty() => {
                    out.push(refusal(&item.id, "a timer with a start trigger"));
                }
                Kind::Stage {
                    children,
                    auto_complete,
                } => {
                    let required = children
                        .iter()
                        .filter(|c| self.items.get(*c).is_some_and(|i| i.required))
                        .count();
                    if required == 0 && !auto_complete {
                        out.push(refusal(
                            &item.id,
                            "a stage with neither required items nor autoComplete (it completes \
                             only by a manual `complete`)",
                        ));
                    }
                    for child in children {
                        if !self.items.contains_key(child) {
                            out.push(refusal(&item.id, &format!("an unknown child `{child}`")));
                        }
                    }
                }
                _ => {}
            }
        }
        for (stage, options) in &self.planning {
            for option in options {
                match self.items.get(option).map(|i| &i.kind) {
                    Some(Kind::Human { .. }) => {}
                    _ => out.push(refusal(
                        option,
                        &format!("a discretionary item in `{stage}` that is not a human task"),
                    )),
                }
            }
        }
        out.sort_by(|a, b| (&a.at, &a.reason).cmp(&(&b.at, &b.reason)));
        out.dedup();
        out
    }
}

fn refusal(at: &str, reason: &str) -> Refusal {
    Refusal {
        at: at.to_string(),
        reason: reason.to_string(),
    }
}

// ── If-part → TypeScript ───────────────────────────────────────────────────

/// Compile a lowered FEEL if-part (the forms the reference lowering emits
/// over case-file items, after #970 §1's enum resolution) to a TypeScript
/// expression over `file` (the case file, item name → value). FEEL leaves
/// the runtime: the expression is reviewed against the `.cmmn` in the
/// generated module.
pub fn compile_condition(source: &str, case_file: &BTreeSet<String>) -> Result<String, String> {
    let refuse = |why: &str| format!("the if-part `{source}` {why}");
    let expr = strip_parens(source.trim());
    for (op, ts) in [(" or ", " || "), (" and ", " && ")] {
        let parts = split_top(expr, op);
        if parts.len() > 1 {
            let compiled: Result<Vec<String>, String> = parts
                .iter()
                .map(|p| compile_condition(p, case_file).map(|c| format!("({c})")))
                .collect();
            return compiled.map(|c| c.join(ts));
        }
    }
    if let Some(inner) = expr
        .strip_prefix("not (")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        return compile_condition(inner, case_file).map(|c| format!("!({c})"));
    }
    let item_of = |text: &str| -> Result<String, String> {
        let text = text.trim();
        if case_file.contains(text) {
            Ok(text.to_string())
        } else {
            Err(refuse(&format!(
                "reads `{text}`, which is not a case-file item"
            )))
        }
    };
    if let Some(item) = expr.strip_suffix(" = {}") {
        return Ok(format!("absent(file, {})", js_string(&item_of(item)?)));
    }
    if let Some(item) = expr.strip_suffix(" != {}") {
        return Ok(format!("!absent(file, {})", js_string(&item_of(item)?)));
    }
    if let Some(rest) = expr.strip_prefix("count(")
        && let Some((item, tail)) = rest.split_once(')')
    {
        let tail = tail.trim();
        let item = item_of(item)?;
        for (feel, ts) in [("> 0", "> 0"), (">= 1", ">= 1"), ("= 0", "=== 0")] {
            if tail == feel {
                return Ok(format!("count(file, {}) {ts}", js_string(&item)));
            }
        }
        return Err(refuse("compares a count other than against 0 / 1"));
    }
    for (feel, ts) in [(" != ", "!=="), (" = ", "===")] {
        if let Some((left, right)) = expr.split_once(feel) {
            let (item, path) = left
                .trim()
                .split_once('.')
                .ok_or_else(|| refuse("compares something other than an item's field"))?;
            let item = item_of(item)?;
            let fields: Vec<&str> = path.split('.').collect();
            if fields
                .iter()
                .any(|f| f.is_empty() || !f.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            {
                return Err(refuse("navigates an unsupported path"));
            }
            let literal = literal(right.trim()).ok_or_else(|| {
                refuse("compares against something other than a string, number or boolean literal")
            })?;
            let path_ts = fields
                .iter()
                .map(|f| js_string(f))
                .collect::<Vec<_>>()
                .join(", ");
            return Ok(format!(
                "field(file, {}, [{path_ts}]) {ts} {literal}",
                js_string(&item)
            ));
        }
    }
    Err(refuse("is outside the forms the compiler recognises"))
}

fn strip_parens(text: &str) -> &str {
    let mut text = text.trim();
    while text.starts_with('(') && text.ends_with(')') && balanced(&text[1..text.len() - 1]) {
        text = text[1..text.len() - 1].trim();
    }
    text
}

fn balanced(text: &str) -> bool {
    let mut depth = 0i32;
    let mut in_string = false;
    for c in text.chars() {
        match c {
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// Split `text` on `op` at paren depth 0, outside string literals.
fn split_top<'a>(text: &'a str, op: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_string = !in_string,
            b'(' if !in_string => depth += 1,
            b')' if !in_string => depth -= 1,
            _ => {}
        }
        if depth == 0 && !in_string && text[i..].starts_with(op) {
            parts.push(&text[start..i]);
            i += op.len();
            start = i;
            continue;
        }
        i += 1;
    }
    parts.push(&text[start..]);
    parts
}

fn literal(text: &str) -> Option<String> {
    if let Some(inner) = text.strip_prefix('"').and_then(|t| t.strip_suffix('"')) {
        if inner.contains(['"', '\\']) {
            return None;
        }
        return Some(js_string(inner));
    }
    if text == "true" || text == "false" || text == "null" {
        return Some(text.to_string());
    }
    text.parse::<f64>().ok().map(|_| text.to_string())
}

fn js_string(text: &str) -> String {
    serde_json::to_string(text).expect("a string serializes")
}

// ── Emission ───────────────────────────────────────────────────────────────

struct Emitter<'a> {
    plan: &'a Plan,
    out: String,
    steps: Vec<String>,
    keys: BTreeSet<(String, String)>,
}

impl Emitter<'_> {
    fn emit(&mut self) {
        let plan = self.plan;
        let mut ids: Vec<&String> = plan.items.keys().collect();
        ids.sort();
        let _ = writeln!(
            self.out,
            "// Case {case}, compiled from its plan model (codegraph #971): every stage,\n\
             // task, milestone and timer below is a named Workflow step or wait, so the\n\
             // instance's history reads as the case. Generated — DO NOT EDIT.\n\
             import {{ absent, count, field, type CaseFile, type CaseRun, type Signals }} from \"../runtime/compiled\";\n\n\
             export const PLAN_ITEMS = [{items}] as const;\n\
             type Sig = Signals<(typeof PLAN_ITEMS)[number]>;\n\n\
             export async function plan(rt: CaseRun): Promise<void> {{\n  \
             const file = rt.file;\n  \
             const sig: Sig = rt.signals(PLAN_ITEMS);",
            case = plan.case,
            items = ids
                .iter()
                .map(|id| js_string(id))
                .collect::<Vec<_>>()
                .join(", "),
        );
        // Case-file listeners run from the start so the case file stays
        // current; sentries arm as their items become available.
        let mut keys = BTreeSet::new();
        for sentry in plan.sentries.values() {
            for part in &sentry.on_parts {
                if let OnPart::CaseFile { item, transition } = part {
                    keys.insert((item.clone(), transition.to_lowercase()));
                }
            }
        }
        for (item, transition) in &keys {
            let _ = writeln!(
                self.out,
                "  rt.listen({}, {});",
                js_string(item),
                js_string(transition)
            );
            self.steps.push(format!("casefile:{item}:{transition}#n"));
        }
        self.keys = keys;
        let root = plan.root.clone();
        let _ = writeln!(
            self.out,
            "  await rt.guard(stage_{}(rt, sig, file));",
            ident(&root)
        );
        let _ = writeln!(self.out, "}}");
        let mut stages: Vec<&Item> = plan
            .items
            .values()
            .filter(|i| matches!(i.kind, Kind::Stage { .. }))
            .collect();
        stages.sort_by_key(|i| (i.id != root, i.id.clone()));
        for stage in stages {
            self.emit_stage(stage);
        }
    }

    fn manifest(&self) -> PlanManifest {
        let plan = self.plan;
        let mut manifest = PlanManifest::default();
        for (id, item) in &plan.items {
            let path = self.path(id);
            match &item.kind {
                Kind::Human { role } => manifest.tasks.push(ManifestTask {
                    item: id.clone(),
                    path,
                    role: role.clone(),
                    discretionary: plan.discretionary.contains(id),
                }),
                Kind::Milestone => manifest.milestones.push(ManifestItem {
                    item: id.clone(),
                    path,
                }),
                Kind::Automated => manifest.automated.push(ManifestItem {
                    item: id.clone(),
                    path,
                }),
                Kind::Stage { .. } | Kind::Timer { .. } => {}
            }
        }
        for (stage, options) in &plan.planning {
            manifest.planning.push(ManifestPlanning {
                stage: stage.clone(),
                options: options.clone(),
            });
        }
        for (item, transition) in &self.keys {
            manifest.case_file.push(ManifestCaseFile {
                item: item.clone(),
                transition: transition.clone(),
            });
        }
        manifest
    }

    fn path(&self, item: &str) -> String {
        // `<Stage>/<Item>`, the readable step name; the root stage is the case.
        let parent = self.plan.items.iter().find_map(|(id, i)| match &i.kind {
            Kind::Stage { children, .. } if children.iter().any(|c| c == item) => Some(id.clone()),
            _ => None,
        });
        let parent = parent.or_else(|| {
            self.plan
                .planning
                .iter()
                .find(|(_, options)| options.iter().any(|o| o == item))
                .map(|(stage, _)| stage.clone())
        });
        match parent {
            Some(stage) if stage != self.plan.root => format!("{stage}/{item}"),
            _ => item.to_string(),
        }
    }

    fn emit_stage(&mut self, stage: &Item) {
        let Kind::Stage {
            children,
            auto_complete,
        } = &stage.kind
        else {
            return;
        };
        let _ = writeln!(
            self.out,
            "\n/** Stage {id}. */\nasync function stage_{fn_name}(rt: CaseRun, sig: Sig, file: CaseFile): Promise<\"completed\"> {{\n  void file;",
            id = stage.id,
            fn_name = ident(&stage.id),
        );
        for child in children {
            if self.plan.discretionary.contains(child) {
                continue;
            }
            if let Some(item) = self.plan.items.get(child).cloned() {
                self.emit_item(&item, "  ");
            }
        }
        if let Some(options) = self.plan.planning.get(&stage.id).cloned() {
            let _ = writeln!(
                self.out,
                "  // Planning table: discretionary items planned at runtime.\n  \
                 rt.plan({stage}, [{opts}], (planned, n) => {{",
                stage = js_string(&stage.id),
                opts = options
                    .iter()
                    .map(|o| js_string(o))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
            self.steps.push(format!("plan:{}#n", stage.id));
            let _ = writeln!(self.out, "    switch (planned) {{");
            for option in &options {
                let role = match self.plan.items.get(option).map(|i| &i.kind) {
                    Some(Kind::Human { role }) => role.clone(),
                    _ => None,
                };
                let path = self.path(option);
                let _ = writeln!(
                    self.out,
                    "      case {opt}:\n        return rt.human(`{path}#${{n}}`, {opt}, {role});",
                    opt = js_string(option),
                    role = role.as_deref().map_or("null".to_string(), js_string),
                );
                self.steps.push(format!("{path}#n"));
            }
            let _ = writeln!(
                self.out,
                "      default:\n        return Promise.resolve();\n    }}\n  }});"
            );
        }
        let required: Vec<&String> = children
            .iter()
            .filter(|c| self.plan.items.get(*c).is_some_and(|i| i.required))
            .collect();
        let gate: Vec<&String> = if required.is_empty() && *auto_complete {
            children
                .iter()
                .filter(|c| !self.plan.discretionary.contains(*c))
                .collect()
        } else {
            required
        };
        self.steps.push(format!("{}:closed", stage.id));
        let _ = writeln!(
            self.out,
            "  // Completes when its {rule} items have; its open tasks then close.\n  \
             await Promise.all([{list}]);\n  await rt.stageClosed({stage});\n  \
             return \"completed\";\n}}",
            stage = js_string(&stage.id),
            rule = if gate.iter().any(|c| self.plan.items[*c].required) {
                "required"
            } else {
                "autoComplete"
            },
            list = gate
                .iter()
                .map(|c| format!("sig[{}].ended", js_string(c)))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }

    fn emit_item(&mut self, item: &Item, indent: &str) {
        let path = self.path(&item.id);
        let name = ident(&item.id);
        let _ = writeln!(
            self.out,
            "{indent}rt.item(sig[{}], async () => {{",
            js_string(&item.id)
        );
        let inner = format!("{indent}  ");
        self.emit_entry(item, &path, &inner);
        let work = match &item.kind {
            Kind::Human { role } => {
                self.steps.push(path.clone());
                format!(
                    "rt.human({}, {}, {})",
                    js_string(&path),
                    js_string(&item.id),
                    role.as_deref().map_or("null".to_string(), js_string)
                )
            }
            Kind::Automated => {
                self.steps.push(format!("{path}:launcher"));
                self.steps.push(path.clone());
                format!(
                    "rt.automated({}, {})",
                    js_string(&path),
                    js_string(&item.id)
                )
            }
            Kind::Milestone => {
                self.steps.push(path.clone());
                let _ = writeln!(
                    self.out,
                    "{inner}await rt.milestone({});\n{inner}return \"occurred\";\n{indent}}});",
                    js_string(&path)
                );
                return;
            }
            Kind::Timer { millis } => {
                self.steps.push(path.clone());
                let _ = writeln!(
                    self.out,
                    "{inner}await rt.timer({}, {millis});\n{inner}return \"occurred\";\n{indent}}});",
                    js_string(&path)
                );
                return;
            }
            Kind::Stage { .. } => format!("stage_{name}(rt, sig, file)"),
        };
        if item.exit.is_empty() && matches!(item.kind, Kind::Automated) {
            // The task's own outcome: a fault never fires `Complete`.
            let _ = writeln!(self.out, "{inner}return {work};\n{indent}}});");
        } else if item.exit.is_empty() {
            let _ = writeln!(
                self.out,
                "{inner}await {work};\n{inner}return \"completed\";\n{indent}}});"
            );
        } else {
            let exits: Vec<String> = item.exit.iter().map(|s| self.sentry_expr(s)).collect();
            let exit = if exits.len() == 1 {
                exits[0].clone()
            } else {
                format!("Promise.race([{}])", exits.join(", "))
            };
            self.steps.push(format!("{path}:settled"));
            let _ = writeln!(
                self.out,
                "{inner}// Exit criterion: the work races the exit, pinned by a step.\n\
                 {inner}return rt.settle({}, {{ completed: {work}, exited: {exit} }});\n{indent}}});",
                js_string(&format!("{path}:settled"))
            );
        }
    }

    fn emit_entry(&mut self, item: &Item, path: &str, indent: &str) {
        match item.entry.len() {
            0 => {}
            1 => {
                let expr = self.sentry_expr(&item.entry[0]);
                let _ = writeln!(self.out, "{indent}await {expr};");
            }
            _ => {
                let contenders: Vec<String> = item
                    .entry
                    .iter()
                    .enumerate()
                    .map(|(n, s)| format!("c{n}: {}", self.sentry_expr(s)))
                    .collect();
                self.steps.push(format!("{path}:entered"));
                let _ = writeln!(
                    self.out,
                    "{indent}await rt.settle({}, {{ {} }});",
                    js_string(&format!("{path}:entered")),
                    contenders.join(", ")
                );
            }
        }
    }

    fn sentry_expr(&self, sentry_id: &str) -> String {
        let sentry = &self.plan.sentries[sentry_id];
        let mut plan_parts = Vec::new();
        for part in &sentry.on_parts {
            match part {
                OnPart::PlanItem { source, .. } => {
                    plan_parts.push(format!("sig[{}].done", js_string(source)));
                }
                OnPart::CaseFile { item, transition } => {
                    let cond = sentry
                        .if_part
                        .as_deref()
                        .map(|p| {
                            compile_condition(p, &self.plan.case_file).expect("checked by refusals")
                        })
                        .unwrap_or_else(|| "true".to_string());
                    return format!(
                        "rt.caseFile({}, {}, {}, (file) => {cond})",
                        js_string(sentry_id),
                        js_string(item),
                        js_string(&transition.to_lowercase()),
                    );
                }
            }
        }
        match plan_parts.len() {
            1 => plan_parts.remove(0),
            _ => format!("Promise.all([{}])", plan_parts.join(", ")),
        }
    }
}

/// A TS identifier for a plan item id.
fn ident(id: &str) -> String {
    let mut out: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

/// The hand-written runtime the compiled plans call
/// (`src/runtime/compiled.ts`).
pub const COMPILED_RUNTIME_TS: &str = include_str!("runtime.ts");

#[cfg(test)]
mod tests;
