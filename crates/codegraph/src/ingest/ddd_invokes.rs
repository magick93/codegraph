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
//! A composite service operation (pherolang#525: an ordered list of steps
//! run in one unit of work) is refused here too, for the same reason.
//!
//! (An entity design's persistence `lifecycle { … }` block, pherolang#371,
//! used to be refused here too; issue #1049 lowers it.)

use phero_ir::ddd::{DddModel, DecisionRef, ServiceOperation};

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

/// The refusals of one operation's `invokes` entries, plus a composite
/// delegation (pherolang#525, `onboard => [WorkerService.register, …]`):
/// the service-op plane has no lowering for the ordered steps yet, so the
/// route would answer a misleading 501 — refused by name instead.
fn operation_refusals(owner: &str, op: &ServiceOperation) -> Vec<String> {
    let mut refusals: Vec<String> = op
        .decision_refs
        .iter()
        .flat_map(|decision| decision_refusals(owner, decision))
        .collect();
    if !op.steps.is_empty() {
        let steps: Vec<String> = op
            .steps
            .iter()
            .map(|step| format!("{}.{}", step.service, step.operation))
            .collect();
        refusals.push(format!(
            "{owner}: delegates to the composite steps `[{}]` (pherolang#525), which \
             codegraph does not lower yet; declare the steps as separate operations \
             until composite operations are supported",
            steps.join(", ")
        ));
    }
    refusals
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

    #[test]
    fn composite_operations_are_refused_by_name() {
        let mut op = ServiceOperation::new("onboard");
        op.steps
            .push(phero_ir::ddd::StepRef::new("WorkerService", "register"));
        op.steps
            .push(phero_ir::ddd::StepRef::new("EmploymentService", "start"));
        let refusals = unlowered_invokes_clauses(&model_with(op));
        assert_eq!(refusals.len(), 1, "{refusals:?}");
        assert!(
            refusals[0].contains("`[WorkerService.register, EmploymentService.start]`")
                && refusals[0].starts_with("service operation `Payroll.onboard`"),
            "{}",
            refusals[0]
        );
    }
}
