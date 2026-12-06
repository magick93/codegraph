//! The `cases-core` crate (issue #930, epic #917 W2): the CMMN engine and
//! the Cedar case gate the Cloudflare Workflows cases worker runs, compiled
//! to wasm32 with wasm-bindgen.
//!
//! The crate reuses the in-host case gate verbatim: `src/cases/authz.rs` is
//! the SAME `cases/authz.tera` render (with `edge`, which leaves out the
//! dispatcher-only launcher check), over the SAME Cedar policy files, so the
//! edge and the in-host app cannot disagree on a decision. The engine module
//! (`templates/cases/workflows/core/engine.tera`) mirrors the in-host case
//! routes over a serialized snapshot.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::CaseEntry;
use super::workflows::WorkflowCase;
use crate::error::Error;
use crate::output::render_template_with_project;
use crate::project_config::ProjectConfig;
use crate::traits::GeneratedFile;

/// The crate's directory under the output root.
pub const CASES_CORE_DIR: &str = "workers/cases-core";

/// The cmmn-rs revision the crate pins — the one the in-host app pins
/// (`templates/scaffold/cargo_toml.tera`; a unit test holds the two equal).
pub const CMMN_REV: &str = "30245e085bfbf21959272fe696d2f7fe7e445846";

/// The `wasm-bindgen` version the crate pins exactly. The build command's
/// `wasm-bindgen-cli` must be this version (the CI install pins the same
/// literal — `case_workflows_tests` holds the two equal).
pub const WASM_BINDGEN_VERSION: &str = "0.2.130";

/// The pherolang revision the crate's decision evaluator pins — the one the
/// in-host app pins (a unit test holds the two equal).
pub const PHERO_REV: &str = "b0a84e280dab42b0917b7857899ee1462205ed6e";

/// The rendered case gate the crate embeds.
#[derive(Debug, Clone)]
pub struct EdgeGate {
    /// `src/cases/authz.rs`, rendered with `edge`.
    pub authz: String,
    /// The upstream actor-policy set.
    pub actor_policies: String,
    /// The case-action policy set.
    pub case_policies: String,
    /// The task bindings (issue #932): the in-host binding table.
    pub executors: super::executor::CaseExecutorPlan,
}

/// One bound operation's HTTP route on its domain worker (issue #932).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperationRoute {
    /// The case.
    pub case: String,
    /// The task's `processRef`.
    pub reference: String,
    /// The cases worker's service binding to the domain worker.
    pub binding: String,
    /// The route under the domain worker, without the record id:
    /// `/{segment}` (the gateway strips `/api/{v}/{domain}`).
    pub base: String,
    /// The operation's route segment.
    pub snake: String,
    /// Whether the route is item-addressed (`/{id}/actions/…`).
    pub item: bool,
}

/// The HTTP routes of the bound operations.
pub fn operation_routes(plan: &super::executor::CaseExecutorPlan) -> Vec<OperationRoute> {
    use super::executor::{OperationAddressing, TaskTarget};
    plan.bindings
        .iter()
        .filter_map(|binding| match &binding.target {
            TaskTarget::Operation(op) => Some(OperationRoute {
                case: binding.case.clone(),
                reference: binding.reference.clone(),
                binding: super::workflows::worker_binding(&op.domain),
                base: format!("/{}", op.path_segment),
                snake: op.snake.clone(),
                item: matches!(op.addressing, OperationAddressing::Item { .. }),
            }),
            TaskTarget::Decision(_) => None,
        })
        .collect()
}

/// One event a case or a milestone emits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Emission {
    /// The case.
    pub case: String,
    /// The emitting milestone; `None` for the case's own completion.
    pub milestone: Option<String>,
    /// The event.
    pub event: String,
}

/// The emissions of the cases: a case's own `emits` publish when it
/// completes, a milestone's when it occurs.
pub fn emissions(entries: &[CaseEntry]) -> Result<Vec<Emission>, Error> {
    let latest = super::versions::latest_versions(entries);
    let mut emissions = Vec::new();
    for entry in entries {
        // Keyed by the version's static surface (issue #934).
        let surface = super::versions::entry_surface(entry, &latest);
        if entry.node_json.is_empty() {
            continue;
        }
        let node: codegraph_core::types::CaseNode = serde_json::from_str(&entry.node_json)
            .map_err(|error| Error::Config(format!("case `{}` node: {error}", entry.name)))?;
        for event in &node.emits {
            emissions.push(Emission {
                case: surface.clone(),
                milestone: None,
                event: event.name.clone(),
            });
        }
        for item in node
            .plan_items
            .iter()
            .filter(|item| item.kind == "milestone")
        {
            for event in &item.emits {
                emissions.push(Emission {
                    case: surface.clone(),
                    milestone: Some(item.name.clone()),
                    event: event.name.clone(),
                });
            }
        }
    }
    Ok(emissions)
}

/// Render the crate.
/// Whether the edge runs compiled Workflows (issue #971) rather than the
/// #917 interpreter loop.
pub fn is_compiled(project: &ProjectConfig) -> bool {
    project.codegen.case_workflows_runtime != "interpreted"
}

pub fn render_cases_core(
    tera: &tera::Tera,
    project: &ProjectConfig,
    entries: &[CaseEntry],
    gate: &EdgeGate,
    root_dir: &Path,
) -> Result<Vec<GeneratedFile>, Error> {
    let app_name = &project.identity.app_name;
    let cases = WorkflowCase::all(app_name, entries);
    let ctx = serde_json::json!({
        "cases": cases,
        "emissions": emissions(entries)?,
        "cmmn_rev": CMMN_REV,
        "phero_rev": PHERO_REV,
        "wasm_bindgen_version": WASM_BINDGEN_VERSION,
        "routes": operation_routes(&gate.executors),
        "has_decisions": gate.executors.has_decisions(),
        "compiled": is_compiled(project),
    });
    let root = root_dir.join(CASES_CORE_DIR);
    let src = root.join("src");
    let render = |template: &str| -> Result<String, Error> {
        render_template_with_project(
            tera,
            &format!("cases/workflows/core/{template}.tera"),
            &ctx,
            project,
        )
    };
    let mut files = vec![
        file(root.join("Cargo.toml"), render("cargo_toml")?),
        file(src.join("lib.rs"), render("lib")?),
        file(src.join("engine.rs"), render("engine")?),
        file(src.join("error.rs"), render("error")?),
        file(src.join("middleware.rs"), render("middleware")?),
        file(src.join("cases/store.rs"), render("store")?),
        file(src.join("cases/authz.rs"), gate.authz.clone()),
        file(
            src.join("cases/actor_policies.cedar"),
            gate.actor_policies.clone(),
        ),
        file(
            src.join("cases/case_policies.cedar"),
            gate.case_policies.clone(),
        ),
    ];
    files.push(file(
        src.join("cases/executor.rs"),
        crate::output::render_template(
            tera,
            super::executor::EXECUTOR_TEMPLATE,
            &serde_json::json!({ "bindings": gate.executors.bindings }),
        )?,
    ));
    if gate.executors.has_decisions() {
        for decision in super::executor::render_decision_files(tera, &gate.executors, true)? {
            files.push(file(
                src.join("cases").join(decision.relative),
                decision.content,
            ));
        }
    }
    for (case, entry) in cases.iter().zip(entries) {
        files.push(file(
            src.join(format!("definitions/{}.json", case.file_stem)),
            format!("{}\n", entry.definition_json),
        ));
    }
    Ok(files)
}

fn file(path: PathBuf, content: String) -> GeneratedFile {
    GeneratedFile { path, content }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_crate_pins_the_in_host_engine_revision() {
        let in_host = include_str!("../../templates/scaffold/cargo_toml.tera");
        for name in ["cmmn-core", "cmmn-json", "cmmn-engine"] {
            let line = in_host
                .lines()
                .find(|line| line.starts_with(&format!("{name} = ")))
                .unwrap_or_else(|| panic!("the in-host Cargo.toml no longer pins {name}"));
            assert!(
                line.contains(&format!("rev = \"{CMMN_REV}\"")),
                "{name}: the edge core pins {CMMN_REV}, the in-host app `{line}`"
            );
        }
        // Every `phero-*` pin of the in-host app (the case block AND the
        // design-decisions block, issue #671) and of the per-domain worker
        // crate rides the one evaluator revision.
        let worker = include_str!("../../templates/scaffold/worker_cargo_toml.tera");
        for (template, text) in [("cargo_toml", in_host), ("worker_cargo_toml", worker)] {
            for name in ["phero-ir", "phero-backend-dmn"] {
                let lines: Vec<&str> = text
                    .lines()
                    .filter(|line| line.starts_with(&format!("{name} = ")))
                    .collect();
                assert!(!lines.is_empty(), "{template} no longer pins {name}");
                for line in lines {
                    assert!(
                        line.contains(&format!("rev = \"{PHERO_REV}\"")),
                        "{template} {name}: the edge core pins {PHERO_REV}, the template `{line}`"
                    );
                }
            }
        }
        let edge = include_str!("../../templates/cases/workflows/core/cargo_toml.tera");
        assert!(edge.contains("cedar-policy = \"~4.15\""));
        assert!(in_host.contains("cedar-policy = \"~4.15\""));
    }
}
