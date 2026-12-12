//! Named refusals for the `invokes` clauses codegraph does not lower yet
//! (pherolang#512, consumed by issue #987).
//!
//! pherolang#512 gives an operation's `invokes` entry three new clauses,
//! carried on `phero_ir::ddd::DecisionRef`:
//!
//! - a per-call mapping block (`{ <output> as <feature>, <input> <- <feature> }`);
//! - `refuse when (<expr>)`, which refuses the operation over the decided
//!   outputs;
//! - `effective <field>`, which picks the decision model version by date.
//!
//! The graph mirror (`DddDecisionRef`) does not carry them, so the generated
//! decision call would silently bind by name, never refuse and always use
//! one model version. Each use is therefore a hard error naming the
//! operation, the decision service and the clause, raised by both the run
//! path (`ingest_ddd_files`) and `codegraph doctor --ddd-files`, before any
//! tree is written.
//!
//! The same holds for an entity design's persistence `lifecycle { … }` block
//! (pherolang#371, DDD artifact format 5): the graph does not mirror it, so a
//! soft-deleting entity would generate hard deletes. [`unlowered_lifecycles`]
//! refuses each one by name.

use phero_ir::ddd::{DddModel, DecisionRef, DeletionStrategy, ServiceOperation};

/// Every entity design that declares a persistence `lifecycle { … }` block,
/// one message per design, in module → design order. Empty when none does.
pub fn unlowered_lifecycles(model: &DddModel) -> Vec<String> {
    model
        .modules
        .iter()
        .flat_map(|module| &module.designs)
        .filter_map(|design| {
            let lifecycle = design.lifecycle.as_ref()?;
            let deletion = match lifecycle.deletion {
                DeletionStrategy::Soft => "soft",
                DeletionStrategy::Hard => "hard",
            };
            Some(format!(
                "design `{}`: declares a persistence `lifecycle {{ deletion {deletion} … }}` \
                 block, which codegraph does not lower yet; remove the block until it is \
                 supported",
                design.class.as_deref().unwrap_or("<unnamed>")
            ))
        })
        .collect()
}

/// Every unlowered `invokes` clause in `model`, one message per clause, in
/// module → service → operation → decision order (child operations follow
/// each module's services). Empty when the model uses none.
pub fn unlowered_invokes_clauses(model: &DddModel) -> Vec<String> {
    let mut refusals = Vec::new();
    for module in &model.modules {
        for service in &module.services {
            for op in &service.operations {
                let owner = format!("service operation `{}.{}`", service.name, op.name);
                refusals.extend(operation_refusals(&owner, op));
            }
        }
        for design in &module.designs {
            for op in &design.child_operations {
                let owner = format!("child operation `{}`", op.name);
                refusals.extend(operation_refusals(&owner, op));
            }
        }
    }
    refusals
}

/// The refusals of one operation's `invokes` entries.
fn operation_refusals(owner: &str, op: &ServiceOperation) -> Vec<String> {
    op.decision_refs
        .iter()
        .flat_map(|decision| decision_refusals(owner, decision))
        .collect()
}

/// The refusals of one `invokes` entry: one per declared clause.
fn decision_refusals(owner: &str, decision: &DecisionRef) -> Vec<String> {
    let mut clauses = Vec::new();
    if !decision.mappings.is_empty() {
        clauses.push("a per-call mapping block (`{ … as …, … <- … }`)".to_string());
    }
    if let Some(condition) = &decision.refuse_when {
        clauses.push(format!("`refuse when ({condition})`"));
    }
    if let Some(effective) = &decision.effective {
        clauses.push(format!("`effective {}`", effective.field));
    }
    clauses
        .into_iter()
        .map(|clause| {
            format!(
                "{owner}: `invokes {}` declares {clause}, which codegraph does not lower \
                 yet (issue #987); remove the clause until it is supported",
                decision.service
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use phero_ir::ddd::{
        DecisionMapping, Design, EffectiveSelection, MappingDirection, Module, Service, Stereotype,
    };

    use super::*;

    #[test]
    fn a_design_lifecycle_is_refused_by_name() {
        let mut soft = Design::new("Member", Stereotype::Entity);
        soft.lifecycle = Some(phero_ir::ddd::Lifecycle {
            deletion: DeletionStrategy::Soft,
            marker: None,
            visibility: None,
            propagation: phero_ir::ddd::DeletionPropagation::Restrict,
        });
        let plain = Design::new("Loan", Stereotype::Entity);
        let mut module = Module::new("library");
        module.designs.push(plain);
        module.designs.push(soft);
        let mut model = DddModel::new();
        model.modules.push(module);
        assert_eq!(
            unlowered_lifecycles(&model),
            vec![
                "design `Member`: declares a persistence `lifecycle { deletion soft … }` block, \
                 which codegraph does not lower yet; remove the block until it is supported"
                    .to_string()
            ]
        );
    }

    fn model_with(op: ServiceOperation) -> DddModel {
        let mut service = Service::new("Payroll");
        service.operations.push(op);
        let mut module = Module::new("payroll");
        module.services.push(service);
        let mut model = DddModel::new();
        model.modules.push(module);
        model
    }

    fn op_with(decision: DecisionRef) -> ServiceOperation {
        let mut op = ServiceOperation::new("approve");
        op.invokes.push(decision.service.clone());
        op.decision_refs.push(decision);
        op
    }

    #[test]
    fn a_plain_invokes_entry_is_not_refused() {
        let model = model_with(op_with(DecisionRef::new("RiskScore")));
        assert!(unlowered_invokes_clauses(&model).is_empty());
    }

    #[test]
    fn each_new_clause_is_refused_by_name() {
        let mut decision = DecisionRef::new("RiskScore");
        decision.mappings.push(DecisionMapping::new(
            MappingDirection::Output,
            "score",
            "riskScore",
        ));
        decision.refuse_when = Some("score > 80".to_string());
        decision.effective = Some(EffectiveSelection {
            field: "payDate".to_string(),
            candidates: Vec::new(),
        });
        let refusals = unlowered_invokes_clauses(&model_with(op_with(decision)));
        assert_eq!(
            refusals,
            vec![
                "service operation `Payroll.approve`: `invokes RiskScore` declares a per-call \
                 mapping block (`{ … as …, … <- … }`), which codegraph does not lower yet \
                 (issue #987); remove the clause until it is supported"
                    .to_string(),
                "service operation `Payroll.approve`: `invokes RiskScore` declares \
                 `refuse when (score > 80)`, which codegraph does not lower yet (issue #987); \
                 remove the clause until it is supported"
                    .to_string(),
                "service operation `Payroll.approve`: `invokes RiskScore` declares \
                 `effective payDate`, which codegraph does not lower yet (issue #987); remove \
                 the clause until it is supported"
                    .to_string(),
            ]
        );
    }

    #[test]
    fn child_operations_are_checked_too() {
        let mut decision = DecisionRef::new("LineCheck");
        decision.refuse_when = Some("blocked".to_string());
        let mut design = Design::new("PayRun", Stereotype::Entity);
        design.child_operations.push(op_with(decision));
        let mut module = Module::new("payroll");
        module.designs.push(design);
        let mut model = DddModel::new();
        model.modules.push(module);
        let refusals = unlowered_invokes_clauses(&model);
        assert_eq!(refusals.len(), 1);
        assert!(
            refusals[0].starts_with("child operation `approve`: `invokes LineCheck`"),
            "{}",
            refusals[0]
        );
    }
}
