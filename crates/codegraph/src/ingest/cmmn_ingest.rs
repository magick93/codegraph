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
use std::path::{Path, PathBuf};

use codegraph_core::traits::GraphIngestor;
use codegraph_core::types::{
    CASE_PLAN_ITEM_MILESTONE, CASE_PLAN_ITEM_SERVICE, CASE_PLAN_ITEM_STAGE, CASE_PLAN_ITEM_TASK,
    CASE_PLAN_ITEM_TIMER, CaseActorRefNode, CaseCapabilityRefNode, CaseCedarPolicyNode,
    CaseCriterionNode, CaseDecisionModelNode, CaseDecisionRefNode, CaseDecisionTableNode,
    CaseDesignImportNode, CaseEventRefNode, CaseFileDesignNode, CaseFileItemNode, CaseListenerNode,
    CaseListenerTriggerNode, CaseModelGraph, CaseNode, CaseOnPartNode, CaseOperationRefNode,
    CasePlanItemNode, CaseRoleNode, CaseSubscriptionNode, fnv1a64_hex,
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

/// A `.ddd` source's owned-case members (`case "<path>";`, CM1), in source
/// order — read from the PARSED design (root application modules, then
/// top-level fragment modules: the upstream gather's own rule), so a member
/// sharing a line with other tokens (`module m { case "x.cmmn"; }`) is
/// found. An unparseable source owns nothing here (the compile reports it).
pub fn scan_owned_case_members(source: &str) -> Vec<String> {
    let Some(ast) = phero_syntax::parse_ddd(source).ast else {
        return Vec::new();
    };
    ast.application
        .iter()
        .flat_map(|application| &application.modules)
        .chain(&ast.fragments)
        .flat_map(|module| module.cases.iter().map(|case| case.path.clone()))
        .collect()
}

/// The files an owning `.ddd` pulls into the graph-cache inputs through its
/// owned cases: every owned `.cmmn` (resolved relative to the design), each
/// case's DIRECT imports (`.mox`/`.ddd`/`.actor`/`.evt`/`.dmn`, resolved
/// relative to the case), and every `.dmn` import's `logic table "<path>"`
/// markdown (resolved relative to the `.dmn`). Files that do not exist are
/// skipped — an unreadable member or import is the compile's diagnostic,
/// not a hash error.
///
/// Recorded limits: only the root `.ddd`'s members are scanned (owned
/// cases declared in `.ddd` FRAGMENTS are not — fragments are not hashed
/// at all, a pre-existing gap), and imports are followed ONE level (a
/// case's `.actor`'s own `.mox` imports, or another design's imports, are
/// not re-walked; the `.mox` files usually ride `--mox-files` anyway).
pub fn owned_case_input_files(ddd: &Path, source: &str) -> Vec<PathBuf> {
    let dir = parent_dir(ddd);
    let mut files: Vec<PathBuf> = Vec::new();
    let push = |files: &mut Vec<PathBuf>, path: PathBuf| {
        if path.is_file() && !files.contains(&path) && path != ddd {
            files.push(path);
        }
    };
    for member in scan_owned_case_members(source) {
        let case_path = dir.join(&member);
        let Ok(case_source) = std::fs::read_to_string(&case_path) else {
            continue;
        };
        push(&mut files, case_path.clone());
        let case_dir = parent_dir(&case_path).to_path_buf();
        for import in scan_case_imports(&case_source) {
            let resolved = case_dir.join(&import.path);
            if import.path.ends_with(".dmn")
                && let Ok(dmn_source) = std::fs::read_to_string(&resolved)
            {
                let dmn_dir = parent_dir(&resolved).to_path_buf();
                for table in scan_dmn_tables(&dmn_source) {
                    push(&mut files, dmn_dir.join(table));
                }
            }
            push(&mut files, resolved);
        }
    }
    files
}

/// The `.dmn` decision models a `.ddd` design imports for its ops'
/// `invokes` (issue #671), and each model's decision tables (resolved
/// against the `.dmn` file's directory): graph-cache inputs, since an edited
/// rule or table must invalidate a warm cache. One import level, the same
/// limit as [`owned_case_input_files`]. A file that does not exist is
/// skipped here; the ingest reports it.
pub fn design_decision_input_files(ddd: &Path, source: &str) -> Vec<PathBuf> {
    let dir = parent_dir(ddd);
    let mut files: Vec<PathBuf> = Vec::new();
    for import in crate::ingest::phero_imports::scan_imports(source) {
        if !import.ends_with(".dmn") {
            continue;
        }
        let resolved = dir.join(&import);
        let Ok(dmn_source) = std::fs::read_to_string(&resolved) else {
            continue;
        };
        let dmn_dir = parent_dir(&resolved).to_path_buf();
        if !files.contains(&resolved) {
            files.push(resolved);
        }
        for table in scan_dmn_tables(&dmn_source) {
            let path = dmn_dir.join(table);
            if path.is_file() && !files.contains(&path) {
                files.push(path);
            }
        }
    }
    files
}

/// Every file a `.ddd` design application pulls in beyond its own text:
/// its `.ddd` FRAGMENTS (transitively), and for the root and each fragment
/// (each resolved against its own declaring file) the companion files —
/// the checked-SQL query files of `sql "<path>"` repository operations
/// (DD10, issue #975), the `machine … from "<path>"` TypeScript references
/// (pherolang#388) — plus the owned-case and design-decision inputs of
/// [`owned_case_input_files`] and [`design_decision_input_files`]. These are
/// graph-cache inputs: editing any of them must invalidate a warm cache,
/// or the next run silently generates from the old text.
///
/// The walk is compile-free (a parse of each design file); a file that does
/// not exist is skipped — the compile reports it.
pub fn design_application_input_files(ddd: &Path, source: &str) -> Vec<PathBuf> {
    let root_key = ddd.display().to_string();
    let fragments = crate::ingest::compiler_stack::with_compiler_stack(|| {
        phero_driver::project::gather_ddd_fragments(&root_key, source, &mut |resolved| {
            std::fs::read_to_string(resolved).ok()
        })
        .fragments
    });
    let mut files: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if path.is_file() && path != ddd && !files.contains(&path) {
            files.push(path);
        }
    };
    let designs: Vec<(PathBuf, String)> = std::iter::once((ddd.to_path_buf(), source.to_string()))
        .chain(
            fragments
                .into_iter()
                .map(|(key, text)| (PathBuf::from(key), text)),
        )
        .collect();
    for (file, text) in &designs {
        push(file.clone());
        let dir = parent_dir(file).to_path_buf();
        let companions = crate::ingest::compiler_stack::with_compiler_stack(|| {
            phero_driver::project::ddd_machine_ref_paths(text)
        });
        for written in companions {
            push(dir.join(written));
        }
        for owned in owned_case_input_files(file, text) {
            push(owned);
        }
        for decision in design_decision_input_files(file, text) {
            push(decision);
        }
    }
    files
}

/// The directory a file's relative imports resolve against.
fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// The `logic table "<path>"` references of a `.dmn` source, in source
/// order (a token scan: `table` followed by a string literal).
fn scan_dmn_tables(source: &str) -> Vec<String> {
    let mut tables = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("table") {
        let before_ok = rest[..at]
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
        let after = &rest[at + "table".len()..];
        rest = after;
        if !before_ok || !after.starts_with(char::is_whitespace) {
            continue;
        }
        let Some(literal) = after.trim_start().strip_prefix('"') else {
            continue;
        };
        if let Some((path, _)) = literal.split_once('"')
            && !path.is_empty()
        {
            tables.push(path.to_string());
        }
    }
    tables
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
    let mut definitions =
        phero_backend_cmmn::generate_owned(model, domains).map_err(|e| Error::CmmnModel {
            file: compiled.path.clone(),
            reason: e.to_string(),
        })?;
    // Issue #970 §1: a qualified enum literal lowers to an unbound FEEL path
    // (always null); rewrite it to the literal's stored name, or refuse.
    let enums = crate::ingest::case_enum_literals::EnumIndex::of(domains);
    for definition in &mut definitions {
        definition.json =
            crate::ingest::case_enum_literals::resolve_enum_literals(&definition.json, &enums)
                .map_err(|refusal| Error::CmmnModel {
                    file: compiled.path.clone(),
                    reason: format!(
                        "case '{}': the condition `{}` cannot be lowered: {}",
                        definition.case, refusal.source, refusal.reason
                    ),
                })?;
    }
    let mut graph = case_model_to_graph(compiled, model, &definitions)?;
    attach_listeners(
        &mut graph,
        phero_backend_cmmn::external_listeners_owned(model),
    );
    let (policies, refusal) = owned_case_cedar(compiled, domains);
    graph.cedar_policies = policies;
    graph.cedar_refusal = refusal;
    Ok(Some(graph))
}

/// The Cedar policy sets of every `.actor` policy the design's owned cases
/// import (issue #877, epic #872 C5), through the ONE upstream lowering
/// (`phero_backend_cedar::generate`) over the compiled actor model and the
/// design's domain model. One set per `actors` block (the first import of a
/// repeated block wins). An upstream refusal (a session-kind grant, a
/// `when` outside Cedar's decidable subset) is returned NAMED — the
/// generator refuses the case plane rather than emitting a policy-less
/// gate. An unreadable `.actor` already warned through the policy import
/// contract (`ifml_actor_import`).
pub fn owned_case_cedar(
    compiled: &DddCompiled,
    domains: &phero_ir::Model,
) -> (Vec<CaseCedarPolicyNode>, Option<String>) {
    let mut policies: Vec<CaseCedarPolicyNode> = Vec::new();
    for (case_path, case_source) in &compiled.case_sources {
        let case_dir = parent_dir(Path::new(case_path)).to_path_buf();
        let imports: Vec<String> = scan_case_imports(case_source)
            .into_iter()
            .filter(|import| import.path.ends_with(".actor"))
            .map(|import| import.path)
            .collect();
        if imports.is_empty() {
            continue;
        }
        for actors in crate::ifml_actor_import::resolve_actor_models(&imports, &case_dir) {
            let files = match phero_backend_cedar::generate(&actors, domains) {
                Ok(files) => files,
                Err(error) => {
                    return (
                        policies,
                        Some(format!(
                            "the Cedar lowering of `{case_path}`'s actor policy refused it: \
                             {error:#}"
                        )),
                    );
                }
            };
            for block in &actors.blocks {
                let Some(text) = files.get(&format!("{}.cedar", block.name)) else {
                    continue;
                };
                if let Some(known) = policies.iter().find(|known| known.block == block.name) {
                    // FAIL SAFE: a block two files declare differently would
                    // lose one file's grants and forbids — refuse, named.
                    if &known.policies != text {
                        return (
                            policies,
                            Some(format!(
                                "the actors block `{}` is declared by two policy files with \
                                 different content",
                                block.name
                            )),
                        );
                    }
                    continue;
                }
                policies.push(CaseCedarPolicyNode {
                    block: block.name.clone(),
                    policies: text.clone(),
                });
            }
        }
    }
    (policies, None)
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
            let mut node = case_node(
                case,
                &module.name,
                &owned.source,
                design_imports,
                definition_json,
                cases.len(),
            )
            .map_err(|error| in_file(error, &compiled.path))?;
            link_decision_models(&mut node, parent_dir(&resolved), &compiled.case_decisions);
            cases.push(node);
        }
    }
    let decision_models = decision_model_nodes(&compiled.path, &compiled.case_decisions)?;
    Ok(CaseModelGraph {
        source_path: compiled.path.clone(),
        cases,
        decision_models,
        cedar_policies: Vec::new(),
        cedar_refusal: None,
    })
}

/// Point every decision task at the gathered `.dmn` model its
/// `invokesRef.contract` names (issue #875): the contract is the case
/// file's import AS WRITTEN, so it resolves against the case file's own
/// directory and matches the gather's resolved key by location.
fn link_decision_models(
    case: &mut CaseNode,
    case_dir: &Path,
    decisions: &[(String, phero_ir::dmn::DmnModel)],
) {
    for item in &mut case.plan_items {
        let Some(contract) = item
            .invokes_ref
            .as_ref()
            .and_then(|decision| decision.contract.as_deref())
        else {
            continue;
        };
        let resolved = case_dir.join(contract);
        item.decision_model = decisions
            .iter()
            .find(|(key, _)| {
                crate::ingest::ddd_ingest::same_file(Path::new(key), resolved.as_path())
            })
            .map(|(key, _)| key.clone());
    }
}

/// The gathered decision models as graph nodes (issue #875): the compiled
/// `DmnModel` JSON plus every `logic table "<path>"` markdown, read
/// relative to the `.dmn` file and keyed by the path AS WRITTEN (the key
/// `DecisionEngine::new` resolves tables by). An unreadable model or table
/// is a hard error naming the file — an embedded decision model missing its table
/// would only fail at the generated app's boot.
fn decision_model_nodes(
    design: &str,
    decisions: &[(String, phero_ir::dmn::DmnModel)],
) -> Result<Vec<CaseDecisionModelNode>> {
    let mut nodes = Vec::new();
    for (key, model) in decisions {
        let model_json = model.to_json().map_err(|error| Error::CmmnModel {
            file: design.to_string(),
            reason: format!("decision model '{key}' cannot be serialized: {error}"),
        })?;
        let source = std::fs::read_to_string(key).map_err(|error| Error::CmmnModel {
            file: design.to_string(),
            reason: format!("decision model '{key}' cannot be re-read for its tables: {error}"),
        })?;
        let dmn_dir = parent_dir(Path::new(key)).to_path_buf();
        let mut tables = Vec::new();
        for path in scan_dmn_tables(&source) {
            let content =
                std::fs::read_to_string(dmn_dir.join(&path)).map_err(|error| Error::CmmnModel {
                    file: design.to_string(),
                    reason: format!(
                        "decision model '{key}' table '{path}' cannot be read: {error}"
                    ),
                })?;
            if !tables
                .iter()
                .any(|table: &CaseDecisionTableNode| table.path == path)
            {
                tables.push(CaseDecisionTableNode { path, content });
            }
        }
        nodes.push(CaseDecisionModelNode {
            key: key.clone(),
            model_json,
            tables,
        });
    }
    Ok(nodes)
}

/// Mirror the reference lowering's host wiring table (pherolang#452) onto
/// each case — the listener ids are upstream's, never recomputed here.
fn attach_listeners(
    graph: &mut CaseModelGraph,
    listeners: Vec<phero_backend_cmmn::ExternalListener>,
) {
    use phero_backend_cmmn::ExternalTrigger;
    for listener in listeners {
        let Some(case) = graph
            .cases
            .iter_mut()
            .find(|case| case.name == listener.case)
        else {
            continue;
        };
        let trigger = match listener.trigger {
            ExternalTrigger::Event { name } => CaseListenerTriggerNode::Event { name },
            ExternalTrigger::Transition {
                item,
                trigger,
                machine,
                to,
            } => CaseListenerTriggerNode::Transition {
                item,
                trigger,
                machine,
                to,
            },
            ExternalTrigger::DomainEvent {
                item,
                event,
                operations,
            } => CaseListenerTriggerNode::DomainEvent {
                item,
                event,
                operations,
            },
        };
        case.listeners.push(CaseListenerNode {
            listener: listener.listener,
            trigger,
        });
    }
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
                PlanItemKind::Timer(_) => (CASE_PLAN_ITEM_TIMER, None, None, None, Vec::new()),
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
                decision_inputs: item
                    .decision_task
                    .as_ref()
                    .map(|binding| binding.inputs.clone())
                    .unwrap_or_default(),
                decision_outputs: item
                    .decision_task
                    .as_ref()
                    .map(|binding| binding.outputs.clone())
                    .unwrap_or_default(),
                // Linked against the gathered models by the caller, which
                // knows the case file's directory.
                decision_model: None,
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
        case_def_json: to_json(case)?,
        roles,
        case_file,
        plan_items,
        listeners: Vec::new(),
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

/// Attach the owning design's path to a conversion error raised below the
/// file-aware boundary (`to_json` / `wire_keyword` know no file).
fn in_file(error: Error, file: &str) -> Error {
    match error {
        Error::CmmnModel {
            file: blank,
            reason,
        } if blank.is_empty() => Error::CmmnModel {
            file: file.to_string(),
            reason,
        },
        other => other,
    }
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
    querier: &dyn codegraph_core::traits::GraphQuerier,
    compiled: &DddCompiled,
    names: &mut OwnedCaseNames,
) -> Result<usize> {
    let Some(graph) = owned_case_graph(compiled)? else {
        return Ok(0);
    };
    names.claim(&graph)?;
    let count = graph.cases.len();
    ingestor
        .ingest_case_model(&graph)
        .await
        .map_err(Error::Graph)?;
    // The cases' `.actor` imports become the graph's actor policy (issue
    // #874, epic #872 C2): the case API gates resolve `requires` and the
    // performer roles through the SAME policy plane the service-op gates
    // read (`PolicySurface::from_graph`). Each actor file lands once per run.
    // MERGED with the graph's stored policy (the IFML pass's, an earlier
    // design's): the policy node is a singleton, and replacing it would drop
    // their `never_both` groups.
    if let Some(policy) = owned_case_actor_policy(compiled, names)? {
        crate::ifml_actor_import::ingest_actor_policy_merged(ingestor, querier, policy).await?;
    }
    Ok(count)
}

/// The merged actor policy of every `.actor` file the design's owned cases
/// import that this run has not ingested yet. `None` when there is none.
/// An unreadable or uncompilable `.actor` warns and is skipped (the policy
/// import contract, `ifml_actor_import`) — the case compile itself already
/// hard-failed on a broken import.
fn owned_case_actor_policy(
    compiled: &DddCompiled,
    names: &mut OwnedCaseNames,
) -> Result<Option<codegraph_core::types::ActorPolicyModel>> {
    let mut sources = Vec::new();
    for (case_path, case_source) in &compiled.case_sources {
        let case_dir = parent_dir(Path::new(case_path)).to_path_buf();
        let fresh: Vec<String> = scan_case_imports(case_source)
            .into_iter()
            .filter(|import| import.path.ends_with(".actor"))
            .filter_map(|import| {
                let resolved = case_dir.join(&import.path);
                let key = resolved.canonicalize().unwrap_or(resolved);
                names.actor_files.insert(key).then_some(import.path)
            })
            .collect();
        if !fresh.is_empty() {
            // Issue #238: each policy keeps its file as its source label, so
            // a divergent redeclaration names both files.
            sources.extend(
                crate::ifml_actor_import::resolve_actor_imports(&fresh, &case_dir)
                    .into_iter()
                    .map(|imported| crate::policy_sources::PolicySource {
                        label: imported.resolved.display().to_string(),
                        model: imported.model,
                    }),
            );
        }
    }
    if sources.is_empty() {
        return Ok(None);
    }
    crate::policy_sources::merge_policy_sources(&sources).map(Some)
}

/// The case names one run has ingested, across every owning design. The
/// generated plane keys a case by its name (`definitions/{case_snake}.json`,
/// the hosting map, the runtime registry), so two cases whose names — or
/// snake_case file stems — collide are a named hard error at ingest, before
/// any tree is written. Re-ingesting the SAME design (an upsert) is not a
/// collision.
#[derive(Debug, Default)]
pub struct OwnedCaseNames {
    /// `(snake stem, case name, owning design path)` in claim order.
    seen: Vec<(String, String, String)>,
    /// The canonical `.actor` files whose policy this run already ingested
    /// through an owned case (issue #874) — each lands once.
    actor_files: std::collections::HashSet<PathBuf>,
}

impl OwnedCaseNames {
    /// An empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Claim every case of one design's case graph.
    pub fn claim(&mut self, graph: &CaseModelGraph) -> Result<()> {
        // A design's re-ingest replaces its own claims.
        self.seen
            .retain(|(_, _, design)| design != &graph.source_path);
        let mut claimed: Vec<(String, String, String)> = Vec::new();
        for case in &graph.cases {
            let stem = codegraph_naming::to_snake_case(&case.name);
            if let Some((_, other, design)) = self
                .seen
                .iter()
                .chain(&claimed)
                .find(|(seen_stem, _, _)| seen_stem == &stem)
            {
                return Err(Error::CmmnModel {
                    file: graph.source_path.clone(),
                    reason: format!(
                        "case '{}' collides with case '{other}' owned by '{design}': both \
                         generate `src/cases/definitions/{stem}.json` and share one runtime \
                         registry key — rename one of the cases",
                        case.name
                    ),
                });
            }
            claimed.push((stem, case.name.clone(), graph.source_path.clone()));
        }
        self.seen.extend(claimed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owned_case_members_are_found_when_sharing_a_line() {
        let source = r#"
application A {
    module m { case "x.cmmn"; }
    module n {
        case "y.cmmn";
    }
}
"#;
        assert_eq!(scan_owned_case_members(source), vec!["x.cmmn", "y.cmmn"]);
    }

    #[test]
    fn dmn_table_references_are_scanned() {
        let source = "decision d {\n    logic table \"./tables/a.md\"\n}\n// a_table \"no.md\"\nlogic table\"b.md\"\n";
        assert_eq!(scan_dmn_tables(source), vec!["./tables/a.md"]);
    }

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
