//! Doctor check: modeled DTO shapes without the `dto_boundaries` generator
//! (issue #979).
//!
//! A `.ddd` that declares `dto` shapes (a checked-SQL op's returned DTO, a
//! projection, a standalone boundary) makes `domain_types_scaffold` declare
//! `pub mod dto;`, while the module files come from `dto_boundaries`. A
//! profile written before that generator existed does not list it. The run
//! path now IMPLIES the generator (so the build no longer fails with E0583),
//! and doctor names the gap so the profile can be fixed.

use phero_driver::graph::GraphFile;
use phero_ir::ddd::DddModel;

use crate::profile::BuildPlan;

/// The number of modeled DTO shapes across the compiled designs when the plan
/// carries `domain_types_scaffold` but not `dto_boundaries`; `None` when the
/// plan is consistent or no design declares a shape.
pub fn implied_dto_boundaries(designs: &[GraphFile<DddModel>], plan: &BuildPlan) -> Option<usize> {
    if plan.has_global_gen("dto_boundaries") || !plan.has_global_gen("domain_types_scaffold") {
        return None;
    }
    let shapes = designs
        .iter()
        .flat_map(|file| file.model.modules.iter())
        .flat_map(|module| module.designs.iter())
        .filter(|design| design.dto_shape.is_some())
        .count();
    (shapes > 0).then_some(shapes)
}

/// Print one WARN (+ hint) when the gap exists; returns the soft-warning count.
/// Quiet (0) when no profile resolved.
pub fn report_implied_dto_boundaries(
    designs: &[GraphFile<DddModel>],
    plan: Option<&BuildPlan>,
) -> usize {
    let Some(shapes) = plan.and_then(|plan| implied_dto_boundaries(designs, plan)) else {
        return 0;
    };
    println!(
        "WARN dto boundaries — the designs declare {shapes} DTO shape(s) and the profile lists \
         `domain_types_scaffold` but not `dto_boundaries`; generation implies it (the scaffold \
         declares `pub mod dto;`, whose files only `dto_boundaries` writes)"
    );
    println!("     hint: add \"dto_boundaries\" to the profile's generators list");
    1
}
