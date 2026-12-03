//! Witness drives: from the criteria graph alone, the plan items a drive
//! must activate/complete and the case-file writes it must seed (with
//! payloads satisfying every recognised if-part) for a target plan item to
//! be reached.
//!
//! The closure walks backwards: a target needs its containing stages active
//! and ONE entry criterion fired (the first unless the caller names one);
//! a `Complete` on-part needs its task completed, an `Occur` its milestone
//! reached, a case-file `Create`/`Update` a seed watched by the criterion's
//! owner. Anything else is a named [`Err`] — the scenario is omitted, never
//! guessed.
//!
//! The engine replays a case's whole history into its sentry state on every
//! apply, so an on-part that fired before its owner was instantiated still
//! counts — the witness needs no ordering beyond "dependencies first".

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};

use super::ScenarioSeed;
use super::definition::{Condition, Definition, ItemKind, OnPart};

/// The drive reaching a target.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Witness {
    /// Plan items the drive may start/complete, dependencies first.
    pub only: Vec<String>,
    /// Case-file writes, merged per `(item, transition)`.
    pub seeds: Vec<ScenarioSeed>,
    /// `(task, item)`: the seeds a driven task's `Input` mappings alone
    /// require — dropped by a step that drives everything but that task.
    pub input_seeds: Vec<(String, String)>,
}

#[derive(Default)]
struct Builder {
    only: Vec<String>,
    /// `(watcher, item, transition)`.
    seeds: Vec<(String, String, String)>,
    /// `(condition, owner)`.
    constraints: Vec<(Condition, String)>,
    visiting: BTreeSet<String>,
    /// `(task, case-file item)`: the `Input` mappings of a reached task.
    inputs: Vec<(String, String)>,
    /// `(case-file item, field)`: fields ANY task's `Input` mapping
    /// transformation reads — every seed of the item carries them (an item is
    /// created once, so a seed written before the reading task is reached
    /// must already carry the field).
    input_fields: Vec<(String, String)>,
}

/// The drive activating `item`'s containing stages (not `item` itself).
pub(super) fn reach_ancestors(definition: &Definition, item: &str) -> Result<Witness, String> {
    let mut builder = Builder::default();
    if let Some(parent) = definition.parent.get(item) {
        builder.reach(definition, parent, None)?;
    }
    builder.finish(None, item)
}

/// The drive reaching `target` through entry criterion `criterion` (the
/// first when `None`). With `violate`, the target's own if-part is made
/// FALSE while every other write stays as the holding drive's.
pub(super) fn witness_for(
    definition: &Definition,
    target: &str,
    criterion: Option<usize>,
    violate: Option<&Condition>,
) -> Result<Witness, String> {
    let mut builder = Builder::default();
    builder.reach(definition, target, criterion)?;
    builder.finish(violate, target)
}

fn lower(name: &str) -> String {
    name.to_lowercase()
}

impl Builder {
    fn reach(
        &mut self,
        definition: &Definition,
        item: &str,
        criterion: Option<usize>,
    ) -> Result<(), String> {
        if self.input_fields.is_empty() {
            for definition_item in definition.items.values() {
                for pair in &definition_item.input_fields {
                    if !self.input_fields.contains(pair) {
                        self.input_fields.push(pair.clone());
                    }
                }
            }
        }
        if item == definition.root || self.only.iter().any(|done| done == item) {
            return Ok(());
        }
        if !self.visiting.insert(item.to_string()) {
            return Err(format!("the criteria reaching `{item}` are cyclic"));
        }
        if !matches!(
            definition.kind(item),
            ItemKind::Stage | ItemKind::Task | ItemKind::Milestone
        ) {
            return Err(format!("`{item}` is not a stage, task or milestone"));
        }
        let parent = definition
            .parent
            .get(item)
            .ok_or_else(|| format!("`{item}` is contained in no stage"))?
            .clone();
        self.reach(definition, &parent, None)?;
        let criteria = definition.entry_criteria(item);
        if criteria.is_empty() && definition.kind(item) == ItemKind::Milestone {
            // Observed on the engine (the synthetic scenario run): a
            // milestone with no entry criterion stays `Available` — neither
            // the case start nor its stage's activation makes it occur.
            return Err(format!(
                "milestone `{item}` has no entry criterion and never occurs in the engine"
            ));
        }
        if !criteria.is_empty() {
            let index = criterion.unwrap_or(0);
            let sentry = criteria
                .get(index)
                .copied()
                .ok_or_else(|| format!("`{item}` has no entry criterion {index}"))?
                .clone();
            if sentry.on_parts.is_empty() {
                // Observed on the engine (the synthetic scenario run): an
                // if-part-only criterion fires neither at case start nor on
                // a later drive — its firing point is engine-internal.
                return Err(format!(
                    "entry criterion {index} of `{item}` has no on-part; when the engine \
                     evaluates it is not derived"
                ));
            }
            for on_part in &sentry.on_parts {
                match on_part {
                    OnPart::PlanItem { source, event } => {
                        if definition.kind(source) == ItemKind::Timer {
                            return Err(format!(
                                "the on-part `{source}.{}` is a timer event listener — it \
                                 fires on the clock (the generated timer worker, \
                                 `cases::timers`), never on a scenario drive",
                                lower(event)
                            ));
                        }
                        if definition.kind(source) == ItemKind::UserListener && event == "Occur" {
                            // A host-raised listener (pherolang#452): the
                            // drive raises it once it waits — the signal the
                            // host sends. It needs no criterion of its own.
                            if !self.only.iter().any(|done| done == source) {
                                self.only.push(source.clone());
                            }
                            continue;
                        }
                        let derived = matches!(
                            (definition.kind(source), event.as_str()),
                            (ItemKind::Task, "Complete") | (ItemKind::Milestone, "Occur")
                        );
                        if !derived || definition.is_discretionary(source) {
                            return Err(format!(
                                "the on-part `{source}.{}` is not derived (only a contained \
                                 task's `complete` and a milestone's `occur` are)",
                                lower(event)
                            ));
                        }
                        self.reach(definition, source, None)?;
                    }
                    OnPart::CaseFile {
                        item: file,
                        transition,
                    } => {
                        if transition != "Create" && transition != "Update" {
                            return Err(format!(
                                "the on-part `{file}.{}` is not derived (only `create` and \
                                 `update` are)",
                                lower(transition)
                            ));
                        }
                        self.seeds
                            .push((item.to_string(), file.clone(), transition.clone()));
                    }
                    OnPart::Other(raw) => {
                        return Err(format!("the on-part {raw} is not derived"));
                    }
                }
            }
            if let Some(source) = &sentry.if_part {
                let condition =
                    Condition::parse(source, &definition.case_file).ok_or_else(|| {
                        format!(
                            "the if-part `{source}` of `{item}` is outside the recognised forms"
                        )
                    })?;
                self.constraints.push((condition, item.to_string()));
            }
        }
        if let Some(definition_item) = definition.items.get(item) {
            for input in &definition_item.inputs {
                self.inputs.push((item.to_string(), input.clone()));
            }
        }
        self.visiting.remove(item);
        self.only.push(item.to_string());
        Ok(())
    }

    fn finish(mut self, violate: Option<&Condition>, target: &str) -> Result<Witness, String> {
        if let Some(violated) = violate {
            let item = violated.item();
            let own = self
                .constraints
                .iter()
                .position(|(condition, owner)| condition == violated && owner == target)
                .ok_or_else(|| format!("`{target}`'s criterion carries no such if-part"))?;
            if self
                .constraints
                .iter()
                .enumerate()
                .any(|(index, (condition, _))| index != own && condition.item() == item)
            {
                return Err(format!(
                    "`{item}` is constrained by another criterion of the drive too"
                ));
            }
            self.constraints.remove(own);
            if matches!(violated, Condition::Absent(_)) {
                // Write the item before the on-parts fire: the seed watches
                // the target itself, so it lands once the target is armed.
                self.seeds.insert(
                    0,
                    (target.to_string(), item.to_string(), "Create".to_string()),
                );
            }
        }
        // An if-part over an item no on-part writes: the drive seeds it (its
        // owner watches the write, so it lands before the on-parts fire —
        // and the engine re-evaluates a false if-part on later passes).
        let mut unwritten: Vec<(String, String)> = Vec::new();
        let constrained = self
            .constraints
            .iter()
            .map(|(condition, owner)| (condition, owner.as_str()))
            .chain(violate.map(|condition| (condition, target)));
        for (condition, owner) in constrained {
            let item = condition.item();
            if matches!(condition, Condition::Absent(_))
                || self.seeds.iter().any(|(_, written, _)| written == item)
                || unwritten.iter().any(|(_, written)| written == item)
            {
                continue;
            }
            unwritten.push((owner.to_string(), item.to_string()));
        }
        for (watcher, item) in unwritten.into_iter().rev() {
            self.seeds.insert(0, (watcher, item, "Create".to_string()));
        }
        // A DRIVEN task (one the drive activates/completes, i.e. in `only`)
        // whose composition maps case-file inputs starts only once they exist
        // (the engine refuses the start otherwise): seed each one no drive
        // write covers, watched by the task itself so it lands before the
        // task is driven. A task the drive only observes is left alone.
        let inputs = std::mem::take(&mut self.inputs);
        let mut input_seeds: Vec<(String, String)> = Vec::new();
        for (task, input) in inputs {
            if self.only.contains(&task)
                && !self.seeds.iter().any(|(_, written, _)| *written == input)
            {
                self.seeds
                    .push((task.clone(), input.clone(), "Create".to_string()));
                input_seeds.push((task, input));
            }
        }
        let mut seeds: Vec<ScenarioSeed> = Vec::new();
        for (watcher, item, transition) in &self.seeds {
            let value = self.payload(item, violate)?;
            match seeds
                .iter_mut()
                .find(|seed| seed.item == *item && seed.transition == *transition)
            {
                Some(seed) => {
                    if !seed.watchers.contains(watcher) {
                        seed.watchers.push(watcher.clone());
                    }
                }
                None => seeds.push(ScenarioSeed {
                    watchers: vec![watcher.clone()],
                    item: item.clone(),
                    transition: transition.clone(),
                    value,
                }),
            }
        }
        Ok(Witness {
            only: self.only,
            seeds,
            input_seeds,
        })
    }

    /// The payload every write of `item` carries: the default object, or
    /// the value every recognised if-part over the item needs.
    fn payload(&self, item: &str, violate: Option<&Condition>) -> Result<String, String> {
        let mut list: Option<bool> = None;
        let mut fields = Map::new();
        for (condition, owner) in &self.constraints {
            match condition {
                Condition::Absent(absent) if absent == item => {
                    return Err(format!(
                        "`{item}` must stay uncreated for `{owner}` while the drive writes it"
                    ));
                }
                Condition::NonEmpty(listed) if listed == item => list = Some(true),
                Condition::FieldEquals {
                    item: object,
                    field,
                    literal,
                } if object == item => {
                    if let Some(Value::String(other)) = fields.get(field)
                        && other != literal
                    {
                        return Err(format!(
                            "`{item}.{field}` must equal both `{other}` and `{literal}`"
                        ));
                    }
                    fields.insert(field.clone(), Value::String(literal.clone()));
                }
                _ => {}
            }
        }
        match violate {
            Some(Condition::NonEmpty(listed)) if listed == item => list = Some(false),
            Some(Condition::FieldEquals {
                item: object,
                field,
                literal,
            }) if object == item => {
                fields.insert(field.clone(), Value::String(format!("{literal}-violated")));
            }
            _ => {}
        }
        // A field an input mapping reads must be present on an object seed
        // (the engine evaluates `value.<field>` when the task starts).
        if list.is_none() {
            for (object, field) in &self.input_fields {
                if object == item && !fields.contains_key(field) {
                    fields.insert(field.clone(), Value::String("scenario".to_string()));
                }
            }
        }
        let value = match list {
            Some(_) if !fields.is_empty() => {
                return Err(format!("`{item}` must be both a list and an object"));
            }
            Some(true) => json!([{ "scenario": true }]),
            Some(false) => json!([]),
            None if fields.is_empty() => json!({ "scenario": true }),
            None => Value::Object(fields),
        };
        Ok(value.to_string())
    }
}
