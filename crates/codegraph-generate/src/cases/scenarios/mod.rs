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
        match discretionary_test(&definition, &prefix, discretionary) {
            Ok(test) => scenarios.tests.push(test),
            Err(reason) => scenarios.skipped.push(format!(
                "discretionary `{}`: {reason}",
                discretionary.definition
            )),
        }
    }
    Ok(scenarios)
}

fn snake(name: &str) -> String {
    codegraph_naming::to_snake_case(name)
}

fn drive(witness: &Witness, exclude: Option<&str>) -> ScenarioStep {
    ScenarioStep::Drive {
        only: witness
            .only
            .iter()
            .filter(|item| Some(item.as_str()) != exclude)
            .cloned()
            .collect(),
        seeds: witness.seeds.clone(),
    }
}

/// The required-item scenario: the item blocks case completion while
/// unsettled, and its witness drive completes it.
fn required_test(
    definition: &Definition,
    prefix: &str,
    item: &str,
) -> Result<ScenarioTest, String> {
    let kind = definition.kind(item);
    if kind == ItemKind::Stage {
        return Err("a required stage completes through its children (not derived)".to_string());
    }
    let witness = witness_for(definition, item, None, None)?;
    let reached = if kind == ItemKind::Milestone {
        format!("its witness drive makes `{item}` occur")
    } else {
        format!("its witness drive completes `{item}`")
    };
    Ok(ScenarioTest {
        name: format!("{prefix}_required_{}", snake(item)),
        doc: vec![
            format!("Required item `{item}`: while it is unsettled `CompleteCase` refuses naming"),
            format!("it; {reached}, after which it no longer blocks."),
        ],
        steps: vec![
            drive(&witness, Some(item)),
            ScenarioStep::AssertBlocks {
                item: item.to_string(),
                blocks: true,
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
        if let Some(index) = index {
            match waiting_prefix(definition, item, index) {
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

/// The drive that instantiates `item` (its ancestor stages active) without
/// firing criterion `index` — or why that is not provable.
fn waiting_prefix(definition: &Definition, item: &str, index: usize) -> Result<Witness, String> {
    let ancestors = reach_ancestors(definition, item)?;
    let Some(sentry) = definition.criterion(item, index) else {
        return Err("the criterion's sentry is missing".to_string());
    };
    if let Some(fired) = already_fired(&ancestors, sentry) {
        return Err(format!(
            "instantiating `{item}` already fires its on-part `{fired}`"
        ));
    }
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
/// condition holds, waiting when the same on-parts fire with it false.
fn if_part_tests(definition: &Definition, prefix: &str, item: &str, scenarios: &mut CaseScenarios) {
    let kind = definition.kind(item);
    for (index, sentry) in definition.entry_criteria(item).iter().enumerate() {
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
                let mut steps = vec![drive(&violated, Some(item))];
                steps.extend(fired);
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
    if *context != definition.root {
        steps.push(ScenarioStep::AssertOffered {
            discretionary: discretionary.id.clone(),
            offered: false,
        });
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

/// Render the generated `tests/case_scenarios.rs`.
pub fn case_scenarios_module(
    tera: &tera::Tera,
    lib_name: &str,
    cases: &[CaseScenarios],
) -> Result<String, Error> {
    crate::output::render_template(
        tera,
        SCENARIOS_TEMPLATE,
        &ScenariosContext { lib_name, cases },
    )
}

#[cfg(test)]
mod tests;
