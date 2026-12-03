//! Generated case scenario tests (issue #880, epic #872 C8).
//!
//! Every embedded case's definition graph — the engine-ready
//! `CaseDefinition` JSON the runtime embeds (the ONE reference lowering) —
//! is read here and turned into executable scenarios, emitted as the
//! generated app's `tests/case_scenarios.rs` and run by the app's own
//! `cargo test` over an in-memory `CaseRepository`, through the generated
//! `CaseRuntime` (its validated engines, its task executors):
//!
//! - **required items** (`control.required_rule` without a condition): while
//!   the item is unsettled, `CompleteCase` refuses naming it; once its
//!   witness drive completes it, it no longer blocks;
//! - **milestone entry criteria** (one test per criterion): the milestone
//!   waits while its on-parts have not fired, and occurs once they have;
//! - **if-parts** (one pair per criterion carrying a recognised `when`): the
//!   item is entered when the on-parts fire and the condition holds, and
//!   stays `Available` when the same on-parts fire with the condition false
//!   (the issue's "completing `ReviewTicket` enables `AssessRefund` only
//!   while `decision == null`");
//! - **discretionary items**: not offered before their planning context is
//!   active, offered once it is, planned, and then entered/completed.
//!
//! A scenario is DERIVED, never guessed: [`witness`] computes, from the
//! criteria graph alone, the plan items a drive must activate/complete and
//! the case-file writes (with payloads satisfying every recognised if-part)
//! it must seed. Anything outside that closed subset — an on-part event
//! other than `complete`/`occur`/`create`/`update`, an if-part outside the
//! recognised forms, a conditional required rule, contradictory writes —
//! omits that scenario and is listed (with the reason) in the emitted
//! file's header and as a generation WARN.

mod definition;
mod witness;

use serde::Serialize;

use crate::error::Error;

use definition::{Condition, Definition, ItemKind, OnPart, Required};
use witness::{Witness, reach_ancestors, witness_for};

/// The scenario test file's template.
pub const SCENARIOS_TEMPLATE: &str = "cases/scenarios.tera";

/// The emitted file, relative to the generated app root.
pub const SCENARIOS_FILE: &str = "tests/case_scenarios.rs";

/// One case-file write a drive seeds once its watchers are armed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScenarioSeed {
    /// The plan items whose sentries watch the write (the seed applies once
    /// they are `Available`).
    pub watchers: Vec<String>,
    /// The case-file item written.
    pub item: String,
    /// `Create` or `Update` (an update of an uncreated item creates it
    /// first, with the same payload).
    pub transition: String,
    /// The JSON payload, satisfying every recognised if-part over the item.
    pub value: String,
}

/// One scenario step (the emitted test interprets them in order).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ScenarioStep {
    /// Drive the case to quiescence, activating/completing only `only`.
    Drive {
        /// The plan items the drive may start (and complete, for tasks).
        only: Vec<String>,
        /// The case-file writes it seeds.
        seeds: Vec<ScenarioSeed>,
    },
    /// The item exists and waits on its entry criterion (`Available`).
    AssertWaiting {
        /// The plan item.
        item: String,
    },
    /// The item has been entered (`Enabled`, `Active` or `Completed`).
    AssertEntered {
        /// The plan item.
        item: String,
    },
    /// The item completed (a milestone: occurred).
    AssertCompleted {
        /// The plan item.
        item: String,
    },
    /// The case-file item has been created.
    AssertCreated {
        /// The case-file item.
        item: String,
    },
    /// The case-file item holds exactly this JSON value.
    AssertValue {
        /// The case-file item.
        item: String,
        /// The expected JSON payload.
        value: String,
    },
    /// The case-file item has not been created.
    AssertUncreated {
        /// The case-file item.
        item: String,
    },
    /// `CompleteCase` does (`blocks = true`) or does not name the item.
    AssertBlocks {
        /// The plan item.
        item: String,
        /// Whether it is expected among the blockers.
        blocks: bool,
    },
    /// The discretionary item is (or is not) among the planning options.
    AssertOffered {
        /// The discretionary item id.
        discretionary: String,
        /// Whether it is offered.
        offered: bool,
    },
    /// Plan the discretionary item into its (active) context.
    Plan {
        /// The discretionary item id.
        discretionary: String,
        /// The planning context plan item.
        context: String,
    },
}

/// One emitted scenario test.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ScenarioTest {
    /// The test function name.
    pub name: String,
    /// The doc comment lines.
    pub doc: Vec<String>,
    /// The steps, in order.
    pub steps: Vec<ScenarioStep>,
}

/// The scenarios of one case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CaseScenarios {
    /// The case name.
    pub case: String,
    /// The case's stage plan items (the drive never completes a stage).
    pub stages: Vec<String>,
    /// The emitted `&[&str]` constant naming them (unique per file).
    pub stages_const: String,
    /// The case's host-raised `User` listeners (pherolang#452).
    pub listeners: Vec<String>,
    /// The emitted constant naming them (unique per file).
    pub listeners_const: String,
    /// The derived tests.
    pub tests: Vec<ScenarioTest>,
    /// Scenarios the derivation could not build, with the reason.
    pub skipped: Vec<String>,
}

impl CaseScenarios {
    /// The snake_case prefix of every test of this case.
    fn prefix(&self) -> String {
        codegraph_naming::to_snake_case(&self.case)
    }
}

/// Derive the scenarios of one case from its engine `CaseDefinition` JSON.
pub fn case_scenarios(case: &str, definition_json: &str) -> Result<CaseScenarios, Error> {
    let definition = Definition::parse(definition_json)
        .map_err(|reason| Error::Config(format!("case scenarios: case `{case}`: {reason}")))?;
    let mut scenarios = CaseScenarios {
        case: case.to_string(),
        stages: definition.stages(),
        stages_const: format!("{}_STAGES", snake(case).to_uppercase()),
        listeners: definition.user_listeners(),
        listeners_const: format!("{}_LISTENERS", snake(case).to_uppercase()),
        tests: Vec::new(),
        skipped: Vec::new(),
    };
    let prefix = scenarios.prefix();
    for item in definition.order() {
        let Some(node) = definition.items.get(&item) else {
            continue;
        };
        if definition.is_discretionary(&item) {
            continue;
        }
        match node.required {
            Required::Always => match required_test(&definition, &prefix, &item) {
                Ok(test) => scenarios.tests.push(test),
                Err(reason) => scenarios
                    .skipped
                    .push(format!("required `{item}`: {reason}")),
            },
            Required::Conditional => scenarios.skipped.push(format!(
                "required `{item}`: the required rule carries a condition"
            )),
            Required::No => {}
        }
        if node.kind == ItemKind::Milestone {
            milestone_tests(&definition, &prefix, &item, &mut scenarios);
        }
        if_part_tests(&definition, &prefix, &item, &mut scenarios);
    }
    for discretionary in &definition.discretionary {
        match discretionary_test(&definition, &prefix, discretionary, &mut scenarios.skipped) {
            Ok(test) => scenarios.tests.push(test),
            Err(reason) => scenarios.skipped.push(format!(
                "discretionary `{}`: {reason}",
                discretionary.definition
            )),
        }
    }
    // Every drive made evaluable (see `with_collateral`); a drive that cannot
    // be omits its whole scenario, by name.
    let mut tests = Vec::new();
    for mut test in std::mem::take(&mut scenarios.tests) {
        let refused = test
            .steps
            .iter_mut()
            .find_map(|step| with_collateral(&definition, step).err());
        match refused {
            Some(reason) => scenarios.skipped.push(format!("`{}`: {reason}", test.name)),
            None => tests.push(test),
        }
    }
    scenarios.tests = tests;
    Ok(scenarios)
}

fn snake(name: &str) -> String {
    codegraph_naming::to_snake_case(name)
}

fn drive(witness: &Witness, exclude: Option<&str>) -> ScenarioStep {
    // A seed only the excluded (observed, not driven) task's input mappings
    // required is left out with it.
    let input_only = |seed: &ScenarioSeed| {
        exclude.is_some_and(|excluded| {
            seed.watchers == [excluded]
                && witness
                    .input_seeds
                    .iter()
                    .any(|(task, item)| task == excluded && *item == seed.item)
        })
    };
    ScenarioStep::Drive {
        only: witness
            .only
            .iter()
            .filter(|item| Some(item.as_str()) != exclude)
            .cloned()
            .collect(),
        seeds: witness
            .seeds
            .iter()
            .filter(|seed| !input_only(seed))
            .cloned()
            .collect(),
    }
}

/// Whether `item` is still `Available` once `drive` has run — or why that
/// cannot be shown from the criteria graph alone.
///
/// The engine instantiates the whole containment tree at case start, so an
/// item waits while one of its containing stages has not been entered, or —
/// with every stage entered — while none of its entry criteria has fired.
/// An item with no entry criterion enters with its stage. Exit criteria are
/// conservative: one with any on-part fired by the drive refuses.
fn stays_available(definition: &Definition, item: &str, drive: &Witness) -> Result<(), String> {
    if !matches!(definition.kind(item), ItemKind::Task | ItemKind::Milestone) {
        return Err(format!("`{item}` is not a task or milestone"));
    }
    if drive.only.iter().any(|driven| driven == item) {
        return Err(format!("the drive itself acts on `{item}`"));
    }
    if let Some(fired) = definition
        .exit_criteria(item)
        .iter()
        .find_map(|sentry| already_fired(drive, sentry))
    {
        return Err(format!("the drive fires `{item}`'s exit on-part `{fired}`"));
    }
    let stage_entered = |stage: &String| drive.only.contains(stage);
    if !definition.ancestors(item).iter().all(stage_entered) {
        return Ok(());
    }
    let criteria = definition.entry_criteria(item);
    if criteria.is_empty() {
        return Err(format!(
            "`{item}` has no entry criterion and enters with its stage"
        ));
    }
    if criteria.iter().any(|sentry| criterion_fires(drive, sentry)) {
        return Err(format!(
            "an entry criterion of `{item}` fires under the drive"
        ));
    }
    Ok(())
}

/// Every on-part of `sentry` fires under `drive` (its if-part aside).
fn criterion_fires(drive: &Witness, sentry: &definition::Sentry) -> bool {
    sentry.on_parts.iter().all(|on_part| match on_part {
        OnPart::PlanItem { source, .. } => drive.only.contains(source),
        OnPart::CaseFile { item, transition } => drive
            .seeds
            .iter()
            .any(|seed| seed.item == *item && seed.transition == *transition),
        OnPart::Other(_) => false,
    })
}

/// Whether `sentry` may fire outside any drive's control: a criterion with
/// no on-part (an if-part alone). Every other on-part needs a write or an
/// action, the whole containment tree is instantiated at case start, and a
/// drive applies its armed writes BEFORE any action — so a write watched by
/// the target always precedes the on-parts it guards. The witness refuses an
/// on-part-less criterion outright; this predicate keeps the discretionary
/// not-yet-offered leg honest for a context carrying one.
fn fires_outside_drive(sentry: &definition::Sentry) -> bool {
    sentry.on_parts.is_empty()
}

/// The JSON value that makes a recognised if-part evaluable and FALSE.
fn falsifying_value(condition: &Condition) -> Option<String> {
    match condition {
        Condition::Absent(_) => None,
        Condition::NonEmpty(_) => Some("[]".to_string()),
        Condition::FieldEquals { field, literal, .. } => {
            let mut object = serde_json::Map::new();
            object.insert(
                field.clone(),
                serde_json::Value::String(format!("{literal}-violated")),
            );
            Some(serde_json::Value::Object(object).to_string())
        }
    }
}

/// Make every sentry a drive fires evaluable. The engine evaluates an
/// if-part the moment its on-parts fire and an evaluation ERROR (a path into
/// an uncreated case-file item: `flags.mode` with no `flags`) fails the whole
/// apply — so a drive firing ANOTHER item's sentry whose if-part reads an
/// item the drive never writes seeds that item first (watched by the
/// sentry's owner) with a value making the condition evaluable and false,
/// leaving the other item waiting. An unrecognised if-part a drive fires is
/// a named omission (its evaluability cannot be shown).
fn with_collateral(definition: &Definition, step: &mut ScenarioStep) -> Result<(), String> {
    let ScenarioStep::Drive { only, seeds } = step else {
        return Ok(());
    };
    loop {
        let drive = Witness {
            only: only.clone(),
            seeds: seeds.clone(),
            input_seeds: Vec::new(),
        };
        let mut added = false;
        for (owner, node) in &definition.items {
            if definition.is_discretionary(owner) {
                continue;
            }
            for sentry_id in node.entry.iter().chain(&node.exit) {
                let Some(sentry) = definition.sentries.get(sentry_id) else {
                    continue;
                };
                let Some(source) = &sentry.if_part else {
                    continue;
                };
                if !criterion_fires(&drive, sentry) {
                    continue;
                }
                let Some(condition) = Condition::parse(source, &definition.case_file) else {
                    return Err(format!(
                        "the drive fires `{owner}`'s if-part `{source}`, whose evaluability \
                         cannot be shown"
                    ));
                };
                let item = condition.item();
                if seeds.iter().any(|seed| seed.item == item) {
                    continue;
                }
                let Some(value) = falsifying_value(&condition) else {
                    continue;
                };
                seeds.insert(
                    0,
                    ScenarioSeed {
                        watchers: vec![owner.clone()],
                        item: item.to_string(),
                        transition: "Create".to_string(),
                        value,
                    },
                );
                added = true;
            }
        }
        if !added {
            return Ok(());
        }
    }
}

/// The required-item scenario (tasks and milestones alike): while the item
/// is `Available` it blocks `CompleteCase` and a non-required item in the
/// SAME state does not — required-ness, not the open-item rule, is what is
/// observed; its witness drive then settles it and it no longer blocks.
fn required_test(
    definition: &Definition,
    prefix: &str,
    item: &str,
) -> Result<ScenarioTest, String> {
    if definition.kind(item) == ItemKind::Stage {
        return Err("a required stage completes through its children (not derived)".to_string());
    }
    // The drive keeping the item waiting: its stages entered (criterion not
    // yet fired), else nothing driven at all (a stage not yet entered).
    let candidates = [reach_ancestors(definition, item)?, Witness::default()];
    let mut reasons = Vec::new();
    let mut waiting = None;
    for candidate in candidates {
        match stays_available(definition, item, &candidate) {
            Ok(()) => {
                waiting = Some(candidate);
                break;
            }
            Err(reason) => reasons.push(reason),
        }
    }
    reasons.dedup();
    let Some(waiting) = waiting else {
        return Err(format!(
            "`{item}` cannot be observed waiting ({})",
            reasons.join("; ")
        ));
    };
    let parent = definition.parent.get(item);
    let mut contrasts: Vec<String> = definition
        .order()
        .into_iter()
        .filter(|other| {
            other != item
                && !definition.is_discretionary(other)
                && definition
                    .items
                    .get(other)
                    .is_some_and(|node| node.required == Required::No)
                && stays_available(definition, other, &waiting).is_ok()
        })
        .collect();
    // Prefer a sibling in the same stage (a stable sort keeps declaration
    // order within each group).
    contrasts.sort_by_key(|other| definition.parent.get(other) != parent);
    let Some(contrast) = contrasts.into_iter().next() else {
        return Err(format!(
            "no non-required item waits beside `{item}` under the same drive to contrast"
        ));
    };
    let witness = witness_for(definition, item, None, None)?;
    let settled = if definition.kind(item) == ItemKind::Milestone {
        format!("its witness drive makes `{item}` occur")
    } else {
        format!("its witness drive completes `{item}`")
    };
    Ok(ScenarioTest {
        name: format!("{prefix}_required_{}", snake(item)),
        doc: vec![
            format!(
                "Required item `{item}`: while it waits (`Available`) `CompleteCase` names it,"
            ),
            format!("and not the waiting non-required `{contrast}`; {settled},"),
            "after which it no longer blocks.".to_string(),
        ],
        steps: vec![
            drive(&waiting, None),
            ScenarioStep::AssertWaiting {
                item: item.to_string(),
            },
            ScenarioStep::AssertWaiting {
                item: contrast.clone(),
            },
            ScenarioStep::AssertBlocks {
                item: item.to_string(),
                blocks: true,
            },
            ScenarioStep::AssertBlocks {
                item: contrast,
                blocks: false,
            },
            drive(&witness, None),
            ScenarioStep::AssertCompleted {
                item: item.to_string(),
            },
            ScenarioStep::AssertBlocks {
                item: item.to_string(),
                blocks: false,
            },
        ],
    })
}

/// One test per milestone entry criterion: the milestone waits while the
/// criterion's on-parts have not fired, and occurs once they have.
fn milestone_tests(
    definition: &Definition,
    prefix: &str,
    item: &str,
    scenarios: &mut CaseScenarios,
) {
    let criteria = definition.entry_criteria(item);
    let indices: Vec<Option<usize>> = if criteria.is_empty() {
        vec![None]
    } else {
        (0..criteria.len()).map(Some).collect()
    };
    for index in indices {
        let label = match index {
            Some(index) => format!("entry criterion {index} of milestone `{item}`"),
            None => format!("milestone `{item}` (no entry criterion)"),
        };
        let witness = match witness_for(definition, item, index, None) {
            Ok(witness) => witness,
            Err(reason) => {
                scenarios.skipped.push(format!("{label}: {reason}"));
                continue;
            }
        };
        let mut steps = Vec::new();
        let mut doc = vec![format!(
            "Milestone `{item}`, {}:",
            match index {
                Some(index) => format!("entry criterion {index}"),
                None => "no entry criterion".to_string(),
            }
        )];
        if index.is_some() {
            match waiting_prefix(definition, item) {
                Ok(ancestors) => {
                    doc.push(
                        "it waits while the criterion's on-parts have not fired, and".to_string(),
                    );
                    steps.push(drive(&ancestors, None));
                    steps.push(ScenarioStep::AssertWaiting {
                        item: item.to_string(),
                    });
                }
                Err(reason) => scenarios
                    .skipped
                    .push(format!("{label} (the waiting leg): {reason}")),
            }
        }
        doc.push("occurs once its witness drive fires them.".to_string());
        steps.push(drive(&witness, None));
        steps.push(ScenarioStep::AssertCompleted {
            item: item.to_string(),
        });
        let suffix = index.map(|index| format!("_{index}")).unwrap_or_default();
        scenarios.tests.push(ScenarioTest {
            name: format!("{prefix}_milestone_{}_entry{suffix}", snake(item)),
            doc,
            steps,
        });
    }
}

/// The drive entering `item`'s containing stages while it still waits on
/// its entry criteria — or why that is not provable.
fn waiting_prefix(definition: &Definition, item: &str) -> Result<Witness, String> {
    let ancestors = reach_ancestors(definition, item)?;
    if let Some(fired) = definition
        .entry_criteria(item)
        .iter()
        .find_map(|sentry| already_fired(&ancestors, sentry))
    {
        return Err(format!(
            "entering `{item}`'s stages already fires its on-part `{fired}`"
        ));
    }
    stays_available(definition, item, &ancestors)?;
    Ok(ancestors)
}

/// An on-part of `sentry` the `prior` drive already fires (the engine
/// replays the whole history into the sentry, so an item entered under
/// such a drive can never be observed waiting).
fn already_fired(prior: &Witness, sentry: &definition::Sentry) -> Option<String> {
    sentry.on_parts.iter().find_map(|on_part| match on_part {
        OnPart::PlanItem { source, event } if prior.only.contains(source) => {
            Some(format!("{source}.{}", event.to_lowercase()))
        }
        OnPart::CaseFile { item, transition }
            if prior
                .seeds
                .iter()
                .any(|seed| seed.item == *item && seed.transition == *transition) =>
        {
            Some(format!("{item}.{}", transition.to_lowercase()))
        }
        _ => None,
    })
}

/// One pair per entry criterion carrying an if-part: entered while the
/// condition holds, waiting when the same on-parts fire with it false. Both
/// legs prove the value the condition read; the failing leg proves the
/// PRESENT, violating value (or, for `x = {}`, a written `x`).
fn if_part_tests(definition: &Definition, prefix: &str, item: &str, scenarios: &mut CaseScenarios) {
    let kind = definition.kind(item);
    let criteria = definition.entry_criteria(item);
    for (index, sentry) in criteria.iter().enumerate() {
        let Some(source) = &sentry.if_part else {
            continue;
        };
        let label = format!("if-part `{source}` of `{item}` (entry criterion {index})");
        let Some(condition) = Condition::parse(source, &definition.case_file) else {
            scenarios.skipped.push(format!(
                "{label}: the condition is outside the recognised forms"
            ));
            continue;
        };
        let holds = match witness_for(definition, item, Some(index), None) {
            Ok(witness) => witness,
            Err(reason) => {
                scenarios.skipped.push(format!("{label}: {reason}"));
                continue;
            }
        };
        // Another criterion of the item firing under the drive would enter
        // it regardless of this if-part (criteria are OR-ed).
        if let Some(other) = criteria
            .iter()
            .enumerate()
            .find(|(other, sentry)| *other != index && criterion_fires(&holds, sentry))
            .map(|(other, _)| other)
        {
            scenarios.skipped.push(format!(
                "{label}: entry criterion {other} of `{item}` also fires under the drive"
            ));
            continue;
        }
        let fired = fired_assertions(definition, sentry);
        let entered = if kind == ItemKind::Milestone {
            ScenarioStep::AssertCompleted {
                item: item.to_string(),
            }
        } else {
            ScenarioStep::AssertEntered {
                item: item.to_string(),
            }
        };
        let base = format!(
            "{prefix}_entry_{}{}",
            snake(item),
            index_suffix(definition, item, index)
        );
        let mut steps = vec![drive(&holds, Some(item))];
        steps.extend(fired.clone());
        steps.push(read_value(&holds, &condition));
        steps.push(entered);
        scenarios.tests.push(ScenarioTest {
            name: format!("{base}_when_holds"),
            doc: vec![format!(
                "`{item}` is entered once its on-parts fire while `{source}` holds."
            )],
            steps,
        });
        match witness_for(definition, item, Some(index), Some(&condition)) {
            Ok(violated) => {
                if let Some(other) = criteria
                    .iter()
                    .enumerate()
                    .find(|(other, sentry)| *other != index && criterion_fires(&violated, sentry))
                    .map(|(other, _)| other)
                {
                    scenarios.skipped.push(format!(
                        "{label} (the failing leg): entry criterion {other} of `{item}` fires \
                         under the falsifying drive"
                    ));
                    continue;
                }
                let mut steps = vec![drive(&violated, Some(item))];
                steps.extend(fired);
                steps.push(read_value(&violated, &condition));
                steps.push(ScenarioStep::AssertWaiting {
                    item: item.to_string(),
                });
                scenarios.tests.push(ScenarioTest {
                    name: format!("{base}_when_fails"),
                    doc: vec![format!(
                        "`{item}` stays `Available` when the same on-parts fire while `{source}` is false."
                    )],
                    steps,
                });
            }
            Err(reason) => scenarios
                .skipped
                .push(format!("{label} (the failing leg): {reason}")),
        }
    }
}

/// The case-file value the condition reads under `drive`: the written
/// payload, or — for `x = {}` with nothing written — an uncreated `x`.
fn read_value(drive: &Witness, condition: &Condition) -> ScenarioStep {
    let item = condition.item().to_string();
    match drive.seeds.iter().find(|seed| seed.item == item) {
        Some(seed) => ScenarioStep::AssertValue {
            item,
            value: seed.value.clone(),
        },
        None => ScenarioStep::AssertUncreated { item },
    }
}

fn index_suffix(definition: &Definition, item: &str, index: usize) -> String {
    if definition.entry_criteria(item).len() > 1 {
        format!("_{index}")
    } else {
        String::new()
    }
}

/// Non-vacuity: every on-part of the criterion has fired.
fn fired_assertions(definition: &Definition, sentry: &definition::Sentry) -> Vec<ScenarioStep> {
    let mut steps: Vec<ScenarioStep> = Vec::new();
    for on_part in &sentry.on_parts {
        let step = match on_part {
            OnPart::PlanItem { source, .. } if definition.items.contains_key(source) => {
                ScenarioStep::AssertCompleted {
                    item: source.clone(),
                }
            }
            OnPart::CaseFile { item, .. } => ScenarioStep::AssertCreated { item: item.clone() },
            _ => continue,
        };
        if !steps.contains(&step) {
            steps.push(step);
        }
    }
    steps
}

/// The discretionary-item scenario: not offered before the planning
/// context is active, offered once it is, planned, then entered/completed.
fn discretionary_test(
    definition: &Definition,
    prefix: &str,
    discretionary: &definition::Discretionary,
    notes: &mut Vec<String>,
) -> Result<ScenarioTest, String> {
    let item = &discretionary.definition;
    if !discretionary.applicable {
        return Err("the item or its planning table carries applicability rules".to_string());
    }
    let context = &discretionary.context;
    if definition.kind(context) != ItemKind::Stage {
        return Err(format!("the planning context `{context}` is not a stage"));
    }
    let mut steps = Vec::new();
    // The not-yet-offered leg holds only while the context waits on an entry
    // criterion that has not fired; a criterion-less context may activate
    // on its own (a manual-activation rule evaluating false starts it).
    let context_criteria = definition.entry_criteria(context);
    if *context == definition.root || context_criteria.is_empty() {
        notes.push(format!(
            "discretionary `{item}` (the not-yet-offered leg): the planning context `{context}` \
             has no entry criterion and may be active from the start"
        ));
    } else if context_criteria
        .iter()
        .any(|sentry| fires_outside_drive(sentry))
    {
        notes.push(format!(
            "discretionary `{item}` (the not-yet-offered leg): an entry criterion of `{context}` \
             may fire outside the drive"
        ));
    } else {
        steps.push(ScenarioStep::AssertOffered {
            discretionary: discretionary.id.clone(),
            offered: false,
        });
    }
    if *context != definition.root {
        let context_witness = witness_for(definition, context, None, None)?;
        steps.push(drive(&context_witness, None));
    }
    steps.push(ScenarioStep::AssertOffered {
        discretionary: discretionary.id.clone(),
        offered: true,
    });
    steps.push(ScenarioStep::Plan {
        discretionary: discretionary.id.clone(),
        context: context.clone(),
    });
    let witness = witness_for(definition, item, None, None)?;
    let context_witness = if *context == definition.root {
        Witness::default()
    } else {
        witness_for(definition, context, None, None)?
    };
    let waits = definition
        .criterion(item, 0)
        .is_some_and(|sentry| already_fired(&context_witness, sentry).is_none());
    if waits {
        steps.push(ScenarioStep::AssertWaiting { item: item.clone() });
    } else {
        steps.push(ScenarioStep::AssertEntered { item: item.clone() });
    }
    steps.push(drive(&witness, None));
    steps.push(ScenarioStep::AssertCompleted { item: item.clone() });
    Ok(ScenarioTest {
        name: format!("{prefix}_discretionary_{}", snake(item)),
        doc: vec![
            format!("Discretionary `{item}`: offered only while `{context}` is active; once"),
            "planned it follows its entry criterion and completes.".to_string(),
        ],
        steps,
    })
}

#[derive(Serialize)]
struct ScenariosContext<'a> {
    lib_name: &'a str,
    cases: &'a [CaseScenarios],
}

/// Fold any line break into a space: skip reasons and doc lines render
/// into `//!` / `///` comments, where a newline would end the comment.
fn one_line(text: &str) -> String {
    text.replace(['\r', '\n'], " ")
}

/// The first of `name`, `name_2`, `name_3`, … not yet in `taken`.
fn unique(name: &str, taken: &mut std::collections::BTreeSet<String>) -> String {
    let mut candidate = name.to_string();
    let mut suffix = 2;
    while taken.contains(&candidate) {
        candidate = format!("{name}_{suffix}");
        suffix += 1;
    }
    taken.insert(candidate.clone());
    candidate
}

/// Make every emitted Rust identifier unique across the file (two cases
/// snaking to one prefix, a criterion suffix meeting an item name) with a
/// deterministic `_N` suffix in emission order, and keep every comment line
/// one line.
pub(crate) fn finalize(cases: &[CaseScenarios]) -> Vec<CaseScenarios> {
    let mut tests = std::collections::BTreeSet::new();
    let mut consts = std::collections::BTreeSet::new();
    cases
        .iter()
        .map(|case| {
            let mut case = case.clone();
            case.stages_const = unique(&case.stages_const, &mut consts);
            case.listeners_const = unique(&case.listeners_const, &mut consts);
            case.skipped = case.skipped.iter().map(|reason| one_line(reason)).collect();
            for test in &mut case.tests {
                test.name = unique(&test.name, &mut tests);
                test.doc = test.doc.iter().map(|line| one_line(line)).collect();
            }
            case
        })
        .collect()
}

/// Render the generated `tests/case_scenarios.rs`.
pub fn case_scenarios_module(
    tera: &tera::Tera,
    lib_name: &str,
    cases: &[CaseScenarios],
) -> Result<String, Error> {
    let cases = finalize(cases);
    crate::output::render_template(
        tera,
        SCENARIOS_TEMPLATE,
        &ScenariosContext {
            lib_name,
            cases: &cases,
        },
    )
}

/// Remove a `tests/case_scenarios.rs` a previous run emitted when this run
/// did not (a now case-free model, the workers topology). The case runtime
/// generator runs on EVERY plan (it is presence-gated inside), so the sweep
/// is unconditional — the StaleSurfaceGates contract: gated exactly as the
/// emitting generator. Only a file carrying the generated header is
/// removed; a consumer file of the same name is left alone.
pub fn sweep_unemitted_case_scenarios(
    output_dir: &std::path::Path,
    emitted: &std::collections::HashSet<std::path::PathBuf>,
) {
    let path = output_dir.join(SCENARIOS_FILE);
    if emitted.contains(&path) {
        return;
    }
    let generated =
        std::fs::read_to_string(&path).is_ok_and(|content| content.starts_with(SCENARIOS_HEADER));
    if generated {
        tracing::debug!(path = %path.display(), "removing case scenarios this run did not emit (issue #880)");
        let _ = std::fs::remove_file(&path);
    }
}

/// The first line every emitted scenario file starts with (the sweep's
/// ownership check).
pub const SCENARIOS_HEADER: &str = "//! Case scenario tests (issue #880, epic #872 C8).";

#[cfg(test)]
mod tests;
