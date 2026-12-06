//! Service ops over DD10 checked-SQL repository operations (issue #977).
//!
//! `grossEarnings => LeavePayCalculationRepository.grossEarnings` delegates
//! to a repository operation that carries a `sql "<path>"` clause. The
//! repository trait method and the cornucopia adapter already exist (the
//! DD10 finder plane); this module recognises the delegation and lowers it
//! to [`ExecutionKind::SqlRead`] — a collection-level route on the HTTP
//! `QUERY` method that runs the finder through the entity's query plane.

use codegraph_core::types::{DddModelGraph, DddRepositoryNode, DddRepositoryOperation};

use super::types::{EvaluatePlan, ExecutionKind, SqlReadParam, SqlReadPlan};

/// The checked-SQL repository operation an op delegates to, when it is one:
/// no statement body, a delegation to a repository of the route entity's
/// design class, and a target operation carrying a `sql` clause.
pub(super) fn sql_read_target<'m>(
    op: &codegraph_core::types::DddServiceOperation,
    model: &'m DddModelGraph,
    entity_title: &str,
) -> Option<(&'m DddRepositoryNode, &'m DddRepositoryOperation)> {
    if !op.bodies.is_empty() {
        return None;
    }
    let target = op.delegation_target.as_deref()?;
    let operation = op.delegation_operation.as_deref()?;
    let repo = model.repositories.iter().find(|r| r.name == target)?;
    let entity_class = model
        .designs
        .iter()
        .find(|d| d.resolved_title.as_deref() == Some(entity_title))
        .map(|d| d.class.as_str())?;
    if repo.design_class != entity_class {
        return None;
    }
    let repo_op = repo
        .operations
        .iter()
        .find(|o| o.name.eq_ignore_ascii_case(operation))?;
    repo_op.sql_json.as_ref()?;
    Some((repo, repo_op))
}

/// Lower a checked-SQL delegation into [`ExecutionKind::SqlRead`]. The
/// finder is the DD10 plane's own lowering, so the route's parameters and
/// return shape cannot drift from the repository method it calls.
pub(super) fn sql_read_execution(
    op: &codegraph_core::types::DddServiceOperation,
    repo: &DddRepositoryNode,
    repo_op: &DddRepositoryOperation,
    design_surface: Option<&crate::ddd::design::DddDesignSurface>,
) -> Result<ExecutionKind, String> {
    let surface = design_surface.ok_or_else(|| {
        format!(
            "service op `{}` delegates to the checked-SQL operation `{}.{}`, but the design \
             surface could not be read",
            op.name, repo.name, repo_op.name
        )
    })?;
    if op.condition.is_some() {
        return Err(format!(
            "service op `{}` delegates to the checked-SQL read `{}.{}` and declares a `when` \
             guard — the read is collection-level, so there is no record to evaluate the guard \
             over (issue #977)",
            op.name, repo.name, repo_op.name
        ));
    }
    let finder = surface
        .lower_sql(repo, repo_op)
        .map_err(|e| format!("service op `{}`: {e}", op.name))?;
    let projection = finder.projection.as_ref().ok_or_else(|| {
        format!(
            "service op `{}`: the checked-SQL operation `{}.{}` returns no DTO boundary",
            op.name, repo.name, repo_op.name
        )
    })?;
    let params = repo_op
        .params
        .iter()
        .zip(&finder.params)
        .map(|(authored, lowered)| SqlReadParam {
            wire: authored.name.clone(),
            local: codegraph_naming::escape_rust_keyword(&lowered.name),
            rust_type: lowered.rust_type.clone(),
        })
        .collect();
    Ok(ExecutionKind::SqlRead {
        plan: SqlReadPlan {
            repository: repo.name.clone(),
            operation: repo_op.name.clone(),
            finder: finder.method_name.clone(),
            params,
            returns_many: finder.returns_many,
            module: projection.module.clone(),
            dto: projection.name.clone(),
        },
    })
}

/// A decision EVALUATION op (issue #980): an abstract op (no statement body,
/// no delegation) that `invokes` decision services and returns a modeled DTO
/// boundary. It evaluates over the loaded record and writes nothing. The
/// boundary's derived direction does not matter: upstream marks a standalone
/// boundary `input` unless it has a derived member, and the return slot is
/// what makes this one a result.
pub(super) fn evaluate_plan(
    op: &codegraph_core::types::DddServiceOperation,
    model: &DddModelGraph,
    casing: crate::project_config::DtoKeyCasing,
) -> Option<EvaluatePlan> {
    if op.decision_refs.is_empty() || !op.bodies.is_empty() || op.delegation_target.is_some() {
        return None;
    }
    let slot = crate::ddd::signature::signature_type(op.return_type.as_ref()?);
    let dto = slot.dto_name()?;
    let shape = model.dto_shapes.iter().find(|shape| shape.name == dto)?;
    Some(EvaluatePlan {
        module: codegraph_naming::to_snake_case(&shape.module),
        dto: shape.name.clone(),
        members: shape.members.iter().map(|m| m.name.clone()).collect(),
        wire_keys: shape
            .members
            .iter()
            .map(|m| {
                super::transitions::dto_wire_key(&codegraph_naming::to_snake_case(&m.name), casing)
            })
            .collect(),
    })
}
