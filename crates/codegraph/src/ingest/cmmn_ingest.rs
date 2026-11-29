//! pherolang `.cmmn` case ingest (issue #873, epic #872 C1): compile each
//! case file against its imported domains and pre-compiled design / actor /
//! event / decision artifacts, lower every case to the cmmn-rs engine's
//! `CaseDefinition` JSON through the ONE reference lowering
//! (`phero_backend_cmmn::generate`), and land one [`CaseModelGraph`] per
//! file through [`GraphIngestor::ingest_case_model`].
//!
//! Import resolution mirrors the pherolang CLI's `.cmmn` buckets: raw `.mox`
//! domains (transitively, with their `import schema` / `import sigil`
//! content), pre-compiled `.ddd` designs (through the shared
//! [`crate::ingest::ddd_ingest::read_and_compile_ddd`]), `.evt` contracts,
//! `.actor` policies, and `.dmn` decisions (compiled in-memory only —
//! codegraph does not ingest the decision plane yet, the #671 deferral).
//!
//! Compilation failures are HARD errors ([`Error::CmmnModel`], the
//! [`Error::DeployModel`] precedent) — a broken case never half-ingests.
//! Lowering rejections (`phero_backend_cmmn::GenerateError`, the Cedar
//! convention: a construct the engine cannot express) are hard errors too,
//! naming the case.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use codegraph_core::traits::GraphIngestor;
use codegraph_core::types::{
    CASE_PLAN_ITEM_MILESTONE, CASE_PLAN_ITEM_SERVICE, CASE_PLAN_ITEM_STAGE, CASE_PLAN_ITEM_TASK,
    CaseDesignImportNode, CaseFileItemNode, CaseModelGraph, CaseNode, CasePlanItemNode,
    CaseRoleNode, fnv1a64_hex,
};
use phero_driver::{CompileInputs, Diagnostic};
use phero_ir::cmmn::{CmmnModel, PlanItemKind};

use crate::error::{Error, Result};
use crate::ingest::phero_imports::{collect_domains, insert_sigil_imports};

/// Counters for one [`ingest_cmmn_files`] run.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct CmmnIngestStats {
    /// The number of `.cmmn` files handed to the run.
    pub files: usize,
    /// Cases ingested across all case models.
    pub cases: usize,
    /// `import "<path>" as <alias>` design bindings ingested.
    pub design_imports: usize,
}

impl std::fmt::Display for CmmnIngestStats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} files, {} cases, {} design imports",
            self.files, self.cases, self.design_imports
        )
    }
}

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
/// generic [`scan_imports`] cannot serve — it requires the line to end at
/// the closing quote).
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

/// Scan a `.dmn` source for its external markdown decision tables
/// (`logic table "<path>"` declarations). The driver matches table content
/// by the authored path, so that is the key [`read_and_compile_cmmn`]
/// provides.
pub fn scan_decision_tables(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("logic table ")?;
            let rest = rest.trim_end_matches(';').trim();
            let path = rest.strip_prefix('"')?.strip_suffix('"')?;
            (!path.is_empty()).then(|| path.to_string())
        })
        .collect()
}

// ── Compile ─────────────────────────────────────────────────────────────────

/// One `.cmmn` file read, its imports pre-compiled, the case artifact
/// compiled, and every case lowered to engine-ready `CaseDefinition` JSON —
/// the shared result [`ingest_cmmn_files`] and the doctor `--cmmn-files`
/// check consume so their resolution cannot drift.
pub struct CmmnCompiled {
    /// The case file's driver path (as given on the command line).
    pub path: String,
    /// The case file's source text.
    pub source: String,
    /// Every file in the closure (the case file, its domains, designs,
    /// event contracts, actor policies, decisions) as `(path, source)` —
    /// the diagnostic renderer's material.
    pub sources: Vec<(String, String)>,
    /// The design imports, in declaration order (as written, with aliases).
    pub design_imports: Vec<CaseDesignImportNode>,
    /// The compile's diagnostics, verbatim from the pherolang driver.
    pub diagnostics: Vec<(String, Diagnostic)>,
    /// The compiled case artifact, present exactly when the compile produced
    /// a model (error-severity diagnostics drop it).
    pub model: Option<CmmnModel>,
    /// Every case lowered to the engine's `CaseDefinition` JSON, in
    /// declaration order (the ONE reference lowering).
    pub definitions: Vec<phero_backend_cmmn::CaseDefinitionJson>,
}

impl CmmnCompiled {
    fn source_of(&self, path: &str) -> Option<&str> {
        self.sources
            .iter()
            .find(|(name, _)| name == path)
            .map(|(_, source)| source.as_str())
    }
}

/// Read a `.cmmn` file, resolve and pre-compile its imports, compile the
/// case artifact, and lower every case to the engine's `CaseDefinition`
/// JSON. Unreadable files and failing imports are hard
/// [`Error::CmmnModel`]s; a lowering rejection names the case.
pub fn read_and_compile_cmmn(path: &Path) -> Result<CmmnCompiled> {
    let source = std::fs::read_to_string(path).map_err(|e| Error::CmmnModel {
        file: path.display().to_string(),
        reason: format!("could not be read: {e}"),
    })?;
    let cmmn_path = path.display().to_string();
    let dir = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();

    let mut sources: Vec<(String, String)> = vec![(cmmn_path.clone(), source.clone())];
    let mut design_imports: Vec<CaseDesignImportNode> = Vec::new();
    let mut domains: Vec<(String, String)> = Vec::new();
    let mut designs: Vec<(String, phero_ir::ddd::DddModel)> = Vec::new();
    let mut actors: Vec<(String, phero_ir::ActorModel)> = Vec::new();
    let mut events: Vec<(String, phero_ir::events::EventModel)> = Vec::new();
    let mut decisions: Vec<(String, phero_ir::dmn::DmnModel)> = Vec::new();

    let imports = scan_case_imports(&source);
    // `import "x.mox"` domains: gathered transitively ONCE (the shared
    // collector), keyed by the authored path the driver's matcher resolves.
    if imports.iter().any(|import| {
        Path::new(&import.path)
            .extension()
            .is_some_and(|ext| ext == "mox")
    }) {
        for domain in collect_domains(&dir, &source) {
            // `collect_domains` keys EVERY `import "..."` line; only `.mox`
            // files are raw domains — the design/actor/event/decision buckets
            // carry the rest pre-compiled (a non-mox file in the domain
            // bucket would be lowered as a domain and fail as "missing
            // `package`").
            if Path::new(&domain.path)
                .extension()
                .is_some_and(|extension| extension == "mox")
            {
                domains.push((domain.path, domain.source));
            }
        }
    }
    for import in imports {
        let resolved = dir.join(&import.path);
        let key = resolved.display().to_string();
        match resolved.extension().and_then(|e| e.to_str()) {
            // The decision bucket is compiled in a SECOND pass: a `.dmn`
            // file's imports resolve against the event contracts collected
            // here, so it must see the completed buckets.
            Some("mox") | Some("dmn") => {}
            Some("ddd") => {
                design_imports.push(CaseDesignImportNode {
                    source: import.path.clone(),
                    alias: import.alias.clone(),
                });
                let compiled = crate::ingest::ddd_ingest::read_and_compile_ddd(&resolved)?;
                let Some(model) = compiled.compilation.model else {
                    return Err(Error::CmmnModel {
                        file: cmmn_path.clone(),
                        reason: format!(
                            "imported design '{}' does not compile:\n{}",
                            import.path,
                            crate::ingest::ddd_ingest::render_ddd_diagnostics(&compiled),
                        ),
                    });
                };
                sources.push((key.clone(), compiled.source));
                designs.push((key, model));
            }
            Some("evt") => {
                let compiled = crate::ingest::evt_ingest::read_and_compile_evt(&resolved)?;
                if compiled
                    .compilation
                    .diagnostics
                    .iter()
                    .any(|(_, d)| d.is_error())
                {
                    return Err(Error::CmmnModel {
                        file: cmmn_path.clone(),
                        reason: format!(
                            "imported event contract '{}' does not compile:\n{}",
                            import.path,
                            crate::ingest::evt_ingest::render_evt_diagnostics(&compiled),
                        ),
                    });
                }
                if let Some(model) = compiled.compilation.model {
                    sources.push((key.clone(), compiled.source));
                    events.push((key, model));
                }
            }
            Some("actor") => {
                let models = crate::ifml_actor_import::resolve_actor_models(
                    std::slice::from_ref(&import.path),
                    &dir,
                );
                if let Ok(text) = std::fs::read_to_string(&resolved) {
                    sources.push((key.clone(), text));
                }
                actors.extend(models.into_iter().map(|model| (key.clone(), model)));
            }
            _ => {}
        }
    }

    // Second pass: decision models (the `.dmn` bucket). They compile with
    // the event contracts above (a decision model may `import "x.evt"`) and
    // their external markdown decision tables, keyed by the authored path
    // the driver's table matcher resolves.
    for import in scan_case_imports(&source) {
        if Path::new(&import.path)
            .extension()
            .is_none_or(|ext| ext != "dmn")
        {
            continue;
        }
        let resolved = dir.join(&import.path);
        let key = resolved.display().to_string();
        let text = std::fs::read_to_string(&resolved).map_err(|e| Error::CmmnModel {
            file: cmmn_path.clone(),
            reason: format!("imported decision '{}' could not be read: {e}", import.path),
        })?;
        let dmn_dir = resolved
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let dmn_domains: Vec<(String, String)> = collect_domains(dmn_dir, &text)
            .into_iter()
            .filter(|domain| {
                Path::new(&domain.path)
                    .extension()
                    .is_some_and(|extension| extension == "mox")
            })
            .map(|domain| (domain.path, domain.source))
            .collect();
        // The `.dmn` compile matches its `.evt` imports by the AUTHORED
        // path (`dmn.rs` compares the bucket key to the import string, not
        // the resolved path the `.cmmn` five-bucket matcher accepts), so
        // re-key every event contract the decision imports.
        let mut decision_events: Vec<(String, phero_ir::events::EventModel)> = Vec::new();
        for evt_import in scan_case_imports(&text).into_iter().filter(|import| {
            Path::new(&import.path)
                .extension()
                .is_some_and(|ext| ext == "evt")
        }) {
            let resolved_evt = dmn_dir.join(&evt_import.path);
            if let Some((_, model)) = events.iter().find(|(path, _)| {
                path == &evt_import.path || std::path::Path::new(path) == resolved_evt.as_path()
            }) {
                decision_events.push((evt_import.path.clone(), model.clone()));
            }
        }
        let mut tables: Vec<(String, String)> = Vec::new();
        for table in scan_decision_tables(&text) {
            match std::fs::read_to_string(dmn_dir.join(&table)) {
                Ok(content) => tables.push((table, content)),
                Err(e) => eprintln!(
                    "Warning: .cmmn case '{cmmn_path}' decision '{}' table '{table}' could not \
                     be read: {e}",
                    import.path
                ),
            }
        }
        let compilation = crate::ingest::compiler_stack::compile_dmn_str(
            &key,
            &text,
            &CompileInputs::from_domains(&dmn_domains)
                .with_events(decision_events)
                .with_tables(tables),
        );
        if compilation.diagnostics.iter().any(|(_, d)| d.is_error()) {
            let rendered: Vec<String> = compilation
                .diagnostics
                .iter()
                .map(|(path, diagnostic)| {
                    let severity = if diagnostic.is_error() {
                        "error"
                    } else {
                        "warning"
                    };
                    format!("{path}: {severity}: {}", diagnostic.message)
                })
                .collect();
            return Err(Error::CmmnModel {
                file: cmmn_path.clone(),
                reason: format!(
                    "imported decision '{}' does not compile:\n{}",
                    import.path,
                    rendered.join("\n"),
                ),
            });
        }
        if let Some(model) = compilation.model {
            sources.push((key.clone(), text));
            decisions.push((key, model));
        }
    }

    // `import "x.mox"` may appear only in the case file itself; the scan
    // above keys domains by their authored path relative to the case file
    // (the driver's import matcher contract).
    let mut schema_imports = phero_driver::SchemaImports::new();
    let mut sigil = phero_driver::SigilImports::new();
    for (domain_path, domain_source) in &domains {
        let domain_dir = dir.clone();
        for decl in crate::ingest::mox_ingest::scan_schema_imports(domain_source) {
            match std::fs::read_to_string(domain_dir.join(&decl.path)) {
                Ok(json) => {
                    if serde_json::from_str::<serde_json::Value>(&json).is_ok() {
                        schema_imports.insert(domain_path, &decl.path, json);
                    }
                }
                Err(e) => eprintln!(
                    "Warning: .cmmn case '{cmmn_path}' domain '{domain_path}' import schema \
                     '{}' could not be read: {e}",
                    decl.path
                ),
            }
        }
        let domain_resolved = domain_dir.join(domain_path);
        let domain_base = domain_resolved
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        insert_sigil_imports(&mut sigil, domain_path, domain_source, domain_base)?;
    }

    let inputs = CompileInputs::from_domains(&domains)
        .with_imports(phero_driver::DomainImports {
            schemas: schema_imports,
            sigil,
        })
        .with_designs(designs)
        .with_actors(actors)
        .with_events(events)
        .with_decisions(decisions);
    let compilation = crate::ingest::compiler_stack::compile_cmmn_str(&cmmn_path, &source, &inputs);

    // Lower every case through the ONE reference lowering. A generate-time
    // rejection is a hard error naming the case (never a partial ingest).
    let mut definitions = Vec::new();
    if let (Some(model), Some(domains_model)) = (&compilation.model, &compilation.domains_model) {
        definitions =
            phero_backend_cmmn::generate(model, domains_model).map_err(|e| Error::CmmnModel {
                file: cmmn_path.clone(),
                reason: e.to_string(),
            })?;
    }

    Ok(CmmnCompiled {
        path: cmmn_path,
        source,
        sources,
        design_imports,
        diagnostics: compilation.diagnostics.clone(),
        model: compilation.model,
        definitions,
    })
}

// ── Graph conversion ────────────────────────────────────────────────────────

/// Convert a compiled case artifact (plus its lowered definitions) into the
/// graph-native [`CaseModelGraph`]: every authored fact crosses verbatim,
/// and each case carries the engine-ready `CaseDefinition` JSON and its
/// content hash (the definition version an instance records).
pub fn case_model_to_graph(
    source_path: &str,
    model: &CmmnModel,
    definitions: &[phero_backend_cmmn::CaseDefinitionJson],
    design_imports: &[CaseDesignImportNode],
) -> Result<CaseModelGraph> {
    let definitions: HashMap<&str, &str> = definitions
        .iter()
        .map(|definition| (definition.case.as_str(), definition.json.as_str()))
        .collect();
    let cases = model
        .cases
        .iter()
        .enumerate()
        .map(|(ordinal, case)| -> Result<CaseNode> {
            let definition_json = definitions
                .get(case.name.as_str())
                .map(|json| (*json).to_string())
                .ok_or_else(|| Error::CmmnModel {
                    file: source_path.to_string(),
                    reason: format!(
                        "case '{}' has no lowered engine definition — the reference lowering \
                         produced no entry for it",
                        case.name
                    ),
                })?;
            let definition_hash = fnv1a64_hex(definition_json.as_bytes());
            let roles = case
                .roles
                .iter()
                .map(|role| CaseRoleNode {
                    name: role.name.clone(),
                    actor: role.actor.clone(),
                })
                .collect();
            let case_file = case
                .case_file
                .iter()
                .map(|item| CaseFileItemNode {
                    name: item.name.clone(),
                    type_name: type_name(&item.ty),
                    lower: item.multiplicity.lower,
                    upper: match item.multiplicity.upper {
                        phero_ir::Upper::Finite(upper) => Some(upper),
                        phero_ir::Upper::Unbounded => None,
                    },
                })
                .collect();
            let plan_items = case
                .plan_items
                .iter()
                .map(|item| {
                    let (kind, performer, execute, children) = match &item.kind {
                        PlanItemKind::Task(task) => (
                            CASE_PLAN_ITEM_TASK,
                            task.performer.clone(),
                            None,
                            Vec::new(),
                        ),
                        PlanItemKind::Service(service) => (
                            CASE_PLAN_ITEM_SERVICE,
                            None,
                            Some(service.execute.clone()),
                            Vec::new(),
                        ),
                        PlanItemKind::Milestone => {
                            (CASE_PLAN_ITEM_MILESTONE, None, None, Vec::new())
                        }
                        PlanItemKind::Stage(stage) => {
                            (CASE_PLAN_ITEM_STAGE, None, None, stage.children.clone())
                        }
                    };
                    CasePlanItemNode {
                        name: item.name.clone(),
                        kind: kind.to_string(),
                        performer,
                        execute,
                        invokes: item
                            .decision_task
                            .as_ref()
                            .map(|binding| binding.invokes.clone()),
                        children,
                        required: item
                            .control
                            .as_ref()
                            .map(|control| control.required)
                            .unwrap_or(false),
                    }
                })
                .collect();
            Ok(CaseNode {
                name: case.name.clone(),
                description: case.description.clone(),
                definition_json,
                definition_hash,
                roles,
                case_file,
                plan_items,
                ordinal,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(CaseModelGraph {
        source_path: source_path.to_string(),
        design_imports: design_imports.to_vec(),
        cases,
    })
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

// ── Diagnostics rendering ───────────────────────────────────────────────────

/// Render a case compilation's diagnostics per file with the pherolang
/// renderer: diagnostics are grouped by their file path (first-appearance
/// order) and each group is rendered against its own source text. Paths
/// with no retained source fall back to plain `path: severity: message`
/// lines.
pub fn render_cmmn_diagnostics(compiled: &CmmnCompiled) -> String {
    let mut groups: Vec<(String, Vec<&Diagnostic>)> = Vec::new();
    for (path, diagnostic) in &compiled.diagnostics {
        match groups.iter_mut().find(|(name, _)| name == path) {
            Some((_, group)) => group.push(diagnostic),
            None => groups.push((path.clone(), vec![diagnostic])),
        }
    }
    let mut blocks: Vec<String> = Vec::new();
    for (path, group) in groups {
        match compiled.source_of(&path) {
            Some(source) => {
                let owned: Vec<Diagnostic> = group.iter().map(|d| (*d).clone()).collect();
                blocks.push(phero_driver::render(&path, source, &owned));
            }
            None => {
                for diagnostic in group {
                    let severity = if diagnostic.is_error() {
                        "error"
                    } else {
                        "warning"
                    };
                    blocks.push(format!("{path}: {severity}: {}", diagnostic.message));
                }
            }
        }
    }
    blocks.join("\n")
}

// ── Ingest ──────────────────────────────────────────────────────────────────

/// Ingest pherolang `.cmmn` case files into the graph's case plane.
///
/// Per file: read the source (a missing file is a hard error), resolve and
/// pre-compile the imports, compile with `phero_driver::compile_cmmn_str`,
/// hard-error on any error-severity diagnostic, lower every case through
/// `phero_backend_cmmn::generate`, and ingest one [`CaseModelGraph`] per
/// file.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub async fn ingest_cmmn_files(
    ingestor: &dyn GraphIngestor,
    cmmn_paths: &[PathBuf],
) -> Result<CmmnIngestStats> {
    let mut stats = CmmnIngestStats {
        files: cmmn_paths.len(),
        ..Default::default()
    };
    for path in cmmn_paths {
        let compiled = read_and_compile_cmmn(path)?;
        let has_errors = compiled.diagnostics.iter().any(|(_, d)| d.is_error());
        let Some(model) = compiled.model.as_ref().filter(|_| !has_errors) else {
            let reason = render_cmmn_diagnostics(&compiled);
            return Err(Error::CmmnModel {
                file: compiled.path.clone(),
                reason: if reason.is_empty() {
                    "compilation produced no case artifact".to_string()
                } else {
                    reason
                },
            });
        };
        let graph = case_model_to_graph(
            &compiled.path,
            model,
            &compiled.definitions,
            &compiled.design_imports,
        )?;
        stats.cases += graph.cases.len();
        stats.design_imports += graph.design_imports.len();
        ingestor
            .ingest_case_model(&graph)
            .await
            .map_err(Error::Graph)?;
    }
    Ok(stats)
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
