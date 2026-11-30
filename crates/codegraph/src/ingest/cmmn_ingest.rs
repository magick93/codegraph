//! Owned-case ingest (issue #873 C1, rebased onto pherolang CM1 by epic
//! #872 batch B1): the cases a compiled `.ddd` design application OWNS
//! (`case "<path>";` members, ADR 0014 — `DddModel.modules[].cases`) are
//! lowered to the cmmn-rs engine's `CaseDefinition` JSON through the ONE
//! reference lowering (`phero_backend_cmmn::generate_owned`) and land as one
//! [`CaseModelGraph`] per owning design through
//! [`GraphIngestor::ingest_case_model`].
//!
//! There is no standalone `.cmmn` input any more: the design artifact is the
//! contract (D1), so a case reaches codegraph only inside its owning `.ddd`.
//! The owned `.cmmn` sources and their own import buckets (designs minus the
//! owner, actors, contracts, decision models + tables) are gathered by
//! [`crate::ingest::ddd_ingest::read_and_compile_ddd`] through the upstream
//! `gather_ddd_app_imports` / `with_owned_cases` pair; an unprovided member
//! is the driver's E0417 (a hard design compile error).
//!
//! Lowering rejections (`phero_backend_cmmn::GenerateError`, the Cedar
//! convention: a construct the engine cannot express) are hard
//! [`Error::CmmnModel`]s naming the owning design.

use std::collections::HashMap;
use std::path::Path;

use codegraph_core::traits::GraphIngestor;
use codegraph_core::types::{
    CASE_PLAN_ITEM_MILESTONE, CASE_PLAN_ITEM_SERVICE, CASE_PLAN_ITEM_STAGE, CASE_PLAN_ITEM_TASK,
    CaseActorRefNode, CaseCapabilityRefNode, CaseCriterionNode, CaseDecisionRefNode,
    CaseDesignImportNode, CaseEventRefNode, CaseFileDesignNode, CaseFileItemNode, CaseModelGraph,
    CaseNode, CaseOnPartNode, CaseOperationRefNode, CasePlanItemNode, CaseRoleNode,
    CaseSubscriptionNode, fnv1a64_hex,
};
use phero_ir::cmmn::{CaseDef, Criterion, OnPart, PlanItemKind};
use phero_ir::ddd::DddModel;

use crate::error::{Error, Result};
use crate::ingest::ddd_ingest::DddCompiled;

// ── Import scan ─────────────────────────────────────────────────────────────

/// One `import "<path>"` declaration of a `.cmmn` file, with the `as <alias>`
/// name when carried (`import "support.ddd" as support`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseImport {
    /// The import path exactly as written.
    pub path: String,
    /// The `as <alias>` name, when the import carried one.
    pub alias: Option<String>,
}

/// Scan a `.cmmn` file for its import declarations (the line-scan contract
/// the other pherolang surfaces use; the `as <alias>` suffix is why the
/// generic domain scanner cannot serve — it requires the line to end at the
/// closing quote).
pub fn scan_case_imports(source: &str) -> Vec<CaseImport> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("import ")?.trim();
            let rest = rest.trim_end_matches(';').trim();
            let rest = rest.strip_prefix('"')?;
            let (path, tail) = rest.split_once('"')?;
            if path.is_empty() {
                return None;
            }
            let alias = tail
                .trim()
                .strip_prefix("as ")
                .map(|alias| alias.trim().to_string());
            Some(CaseImport {
                path: path.to_string(),
                alias: alias.filter(|alias| !alias.is_empty()),
            })
        })
        .collect()
}

/// Scan a `.ddd` source for its owned-case members (`case "<path>";`, CM1),
/// in source order — the line-scan the graph-cache inputs use (the compile
/// itself resolves members through the upstream gather).
pub fn scan_owned_case_members(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("case ")?.trim();
            let rest = rest.trim_end_matches(';').trim();
            let path = rest.strip_prefix('"')?.strip_suffix('"')?;
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

// ── Lowering ────────────────────────────────────────────────────────────────

/// Whether the design artifact owns any case.
pub fn design_owns_cases(model: &DddModel) -> bool {
    model.modules.iter().any(|module| !module.cases.is_empty())
}

/// Lower every case a compiled design owns and convert the result to the
/// graph-native [`CaseModelGraph`]. `Ok(None)` when the design owns no case
/// (presence gating: a case-less design ingests no case node).
pub fn owned_case_graph(compiled: &DddCompiled) -> Result<Option<CaseModelGraph>> {
    let Some(model) = compiled.compilation.model.as_ref() else {
        return Ok(None);
    };
    if !design_owns_cases(model) {
        return Ok(None);
    }
    let domains = compiled
        .compilation
        .domains_model
        .as_ref()
        .ok_or_else(|| Error::CmmnModel {
            file: compiled.path.clone(),
            reason: "the design owns cases but its domains produced no model to lower the \
                     case-file types against"
                .to_string(),
        })?;
    let definitions =
        phero_backend_cmmn::generate_owned(model, domains).map_err(|e| Error::CmmnModel {
            file: compiled.path.clone(),
            reason: e.to_string(),
        })?;
    case_model_to_graph(compiled, model, &definitions).map(Some)
}

/// Convert a design's owned cases (plus their lowered definitions) into the
/// graph-native [`CaseModelGraph`]: every authored fact crosses verbatim,
/// and each case carries the engine-ready `CaseDefinition` JSON and its
/// content hash (the definition version an instance records).
pub fn case_model_to_graph(
    compiled: &DddCompiled,
    model: &DddModel,
    definitions: &[phero_backend_cmmn::CaseDefinitionJson],
) -> Result<CaseModelGraph> {
    let by_name: HashMap<&str, &str> = definitions
        .iter()
        .map(|definition| (definition.case.as_str(), definition.json.as_str()))
        .collect();
    let design_dir = Path::new(&compiled.path)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut cases = Vec::new();
    for module in &model.modules {
        for owned in &module.cases {
            let case = &owned.case;
            let definition_json = by_name
                .get(case.name.as_str())
                .map(|json| (*json).to_string())
                .ok_or_else(|| Error::CmmnModel {
                    file: compiled.path.clone(),
                    reason: format!(
                        "case '{}' has no lowered engine definition — the reference lowering \
                         produced no entry for it",
                        case.name
                    ),
                })?;
            let resolved = design_dir.join(&owned.source);
            let design_imports = compiled
                .case_sources
                .iter()
                .find(|(key, _)| {
                    crate::ingest::ddd_ingest::same_file(Path::new(key), resolved.as_path())
                })
                .map(|(_, source)| {
                    scan_case_imports(source)
                        .into_iter()
                        .filter(|import| import.path.ends_with(".ddd"))
                        .map(|import| CaseDesignImportNode {
                            source: import.path,
                            alias: import.alias,
                        })
                        .collect()
                })
                .unwrap_or_default();
            cases.push(case_node(
                case,
                &module.name,
                &owned.source,
                design_imports,
                definition_json,
                cases.len(),
            )?);
        }
    }
    Ok(CaseModelGraph {
        source_path: compiled.path.clone(),
        cases,
    })
}

fn case_node(
    case: &CaseDef,
    module: &str,
    source: &str,
    design_imports: Vec<CaseDesignImportNode>,
    definition_json: String,
    ordinal: usize,
) -> Result<CaseNode> {
    let definition_hash = fnv1a64_hex(definition_json.as_bytes());
    let roles = case
        .roles
        .iter()
        .map(|role| CaseRoleNode {
            name: role.name.clone(),
            actor: role.actor.clone(),
            actor_ref: role.actor_ref.as_ref().map(|actor| CaseActorRefNode {
                name: actor.name.clone(),
                declared_in: actor.declared_in.clone(),
            }),
        })
        .collect();
    let case_file = case
        .case_file
        .iter()
        .map(|item| -> Result<CaseFileItemNode> {
            Ok(CaseFileItemNode {
                name: item.name.clone(),
                type_name: type_name(&item.ty),
                lower: item.multiplicity.lower,
                upper: match item.multiplicity.upper {
                    phero_ir::Upper::Finite(upper) => Some(upper),
                    phero_ir::Upper::Unbounded => None,
                },
                design: item
                    .design
                    .as_ref()
                    .map(|design| -> Result<CaseFileDesignNode> {
                        Ok(CaseFileDesignNode {
                            module: design.module.clone(),
                            stereotype: wire_keyword(&design.stereotype)?,
                            aggregate_root: design.aggregate_root,
                            by_identity: design.by_identity,
                        })
                    })
                    .transpose()?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let plan_items = case
        .plan_items
        .iter()
        .map(|item| -> Result<CasePlanItemNode> {
            let (kind, performer, execute, execute_ref, children) = match &item.kind {
                PlanItemKind::Task(task) => (
                    CASE_PLAN_ITEM_TASK,
                    task.performer.clone(),
                    None,
                    None,
                    Vec::new(),
                ),
                PlanItemKind::Service(service) => (
                    CASE_PLAN_ITEM_SERVICE,
                    None,
                    Some(service.execute.clone()),
                    service
                        .execute_ref
                        .as_ref()
                        .map(|operation| CaseOperationRefNode {
                            service: operation.service.clone(),
                            module: operation.module.clone(),
                            operation: operation.operation.clone(),
                        }),
                    Vec::new(),
                ),
                PlanItemKind::Milestone => (CASE_PLAN_ITEM_MILESTONE, None, None, None, Vec::new()),
                PlanItemKind::Stage(stage) => (
                    CASE_PLAN_ITEM_STAGE,
                    None,
                    None,
                    None,
                    stage.children.clone(),
                ),
            };
            Ok(CasePlanItemNode {
                name: item.name.clone(),
                kind: kind.to_string(),
                performer,
                execute,
                execute_ref,
                invokes: item
                    .decision_task
                    .as_ref()
                    .map(|binding| binding.invokes.clone()),
                invokes_ref: item
                    .decision_task
                    .as_ref()
                    .and_then(|binding| binding.invokes_ref.as_ref())
                    .map(|decision| CaseDecisionRefNode {
                        service: decision.service.clone(),
                        contract: decision.contract.clone(),
                        version: decision.version.clone(),
                    }),
                requires: item.requires.clone(),
                requires_ref: item.requires_ref.as_ref().map(capability_ref),
                emits: event_refs(&item.emits)?,
                entry: criteria(&item.entry)?,
                exit: criteria(&item.exit)?,
                children,
                required: item
                    .control
                    .as_ref()
                    .map(|control| control.required)
                    .unwrap_or(false),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let subscriptions = case
        .subscriptions
        .iter()
        .map(|subscription| -> Result<CaseSubscriptionNode> {
            Ok(CaseSubscriptionNode {
                event: event_ref(&subscription.event)?,
                items: subscription.items.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(CaseNode {
        name: case.name.clone(),
        module: module.to_string(),
        source: source.to_string(),
        design_imports,
        description: case.description.clone(),
        version: case.version.clone(),
        requires: case.requires.clone(),
        requires_ref: case.requires_ref.as_ref().map(capability_ref),
        emits: event_refs(&case.emits)?,
        emission_json: case.emission.as_ref().map(to_json).transpose()?,
        subscriptions,
        definition_json,
        definition_hash,
        roles,
        case_file,
        plan_items,
        ordinal,
    })
}

fn capability_ref(capability: &phero_ir::ddd::CapabilityRef) -> CaseCapabilityRefNode {
    CaseCapabilityRefNode {
        name: capability.name.clone(),
        declared_in: capability.declared_in.clone(),
    }
}

fn event_ref(event: &phero_ir::ddd::EventRef) -> Result<CaseEventRefNode> {
    Ok(CaseEventRefNode {
        name: event.name.clone(),
        contract: event.contract.clone(),
        ref_json: to_json(event)?,
    })
}

fn event_refs(events: &[phero_ir::ddd::EventRef]) -> Result<Vec<CaseEventRefNode>> {
    events.iter().map(event_ref).collect()
}

fn criteria(criteria: &[Criterion]) -> Result<Vec<CaseCriterionNode>> {
    criteria
        .iter()
        .map(|criterion| -> Result<CaseCriterionNode> {
            Ok(CaseCriterionNode {
                on_parts: criterion
                    .on_parts
                    .iter()
                    .map(on_part)
                    .collect::<Result<Vec<_>>>()?,
                when: criterion.when.clone(),
            })
        })
        .collect()
}

fn on_part(part: &OnPart) -> Result<CaseOnPartNode> {
    Ok(match part {
        OnPart::Item { item, event } => CaseOnPartNode::Item {
            item: item.clone(),
            event: event.as_str().to_string(),
        },
        OnPart::CaseFile { item, transition } => CaseOnPartNode::CaseFile {
            item: item.clone(),
            transition: transition.as_str().to_string(),
        },
        OnPart::Event(name) => CaseOnPartNode::Event(name.clone()),
        OnPart::Transition {
            item,
            trigger,
            machine,
            from,
            to,
            sole_entry,
        } => CaseOnPartNode::Transition {
            item: item.clone(),
            trigger: trigger.clone(),
            machine: machine.clone(),
            from: from.clone(),
            to: to.clone(),
            sole_entry: *sole_entry,
        },
        OnPart::DomainEvent {
            item,
            event,
            operations,
        } => CaseOnPartNode::DomainEvent {
            item: item.clone(),
            event: event_ref(event)?,
            operations: operations.clone(),
        },
    })
}

/// Serialize an upstream IR value verbatim (the `*_json` mirror rule).
fn to_json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|e| Error::CmmnModel {
        file: String::new(),
        reason: format!("a case IR value does not serialize: {e}"),
    })
}

/// A bare-string IR enum's wire keyword (e.g. a stereotype's `"entity"`).
fn wire_keyword<T: serde::Serialize>(value: &T) -> Result<String> {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(keyword)) => Ok(keyword),
        Ok(other) => Err(Error::CmmnModel {
            file: String::new(),
            reason: format!("a case IR keyword serialized as a non-string value: {other}"),
        }),
        Err(e) => Err(Error::CmmnModel {
            file: String::new(),
            reason: format!("a case IR keyword does not serialize: {e}"),
        }),
    }
}

/// A case-file item's resolved type name: the primitive spelling or the
/// class name (the last segment of the qualified reference).
fn type_name(ty: &phero_ir::TypeRef) -> String {
    match ty {
        phero_ir::TypeRef::Primitive(primitive) => match primitive {
            phero_ir::PrimitiveType::String => "string",
            phero_ir::PrimitiveType::Int => "int",
            phero_ir::PrimitiveType::Long => "long",
            phero_ir::PrimitiveType::Short => "short",
            phero_ir::PrimitiveType::Float => "float",
            phero_ir::PrimitiveType::Double => "double",
            phero_ir::PrimitiveType::Boolean => "boolean",
            phero_ir::PrimitiveType::Byte => "byte",
            phero_ir::PrimitiveType::Char => "char",
            phero_ir::PrimitiveType::Date => "date",
        }
        .to_string(),
        phero_ir::TypeRef::Class { name, .. }
        | phero_ir::TypeRef::Enum { name, .. }
        | phero_ir::TypeRef::Datatype { name, .. }
        | phero_ir::TypeRef::Interface { name, .. }
        | phero_ir::TypeRef::Vocabulary { name, .. } => name.clone(),
    }
}

// ── Ingest ──────────────────────────────────────────────────────────────────

/// Lower and ingest the cases one compiled design owns. Returns the number
/// of cases ingested (zero — and no graph write — for a case-less design).
pub async fn ingest_owned_cases(
    ingestor: &dyn GraphIngestor,
    compiled: &DddCompiled,
) -> Result<usize> {
    let Some(graph) = owned_case_graph(compiled)? else {
        return Ok(0);
    };
    let count = graph.cases.len();
    ingestor
        .ingest_case_model(&graph)
        .await
        .map_err(Error::Graph)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_case_imports_reads_paths_and_aliases() {
        let source = r#"
import "support.mox"
import "support.evt";
import "support.ddd" as support
// import "commented.ddd" as ignored
"#;
        let imports = scan_case_imports(source);
        assert_eq!(
            imports,
            vec![
                CaseImport {
                    path: "support.mox".into(),
                    alias: None
                },
                CaseImport {
                    path: "support.evt".into(),
                    alias: None
                },
                CaseImport {
                    path: "support.ddd".into(),
                    alias: Some("support".into())
                },
            ]
        );
    }
}
