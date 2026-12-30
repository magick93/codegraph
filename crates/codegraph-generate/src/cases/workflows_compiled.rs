//! The compiled Cloudflare Workflows case runtime (issue #971).
//!
//! Under `case_workflows_runtime = "compiled"` (the default) each case
//! version's plan model compiles to native Workflow code
//! ([`super::compile`]), and the cases worker runs it: the Workflow instance
//! IS the case, its step log is the history, and the read model shrinks to a
//! task index. cmmn-rs stays the ingest-time validator and the conformance
//! oracle — it is not the edge runtime (`docs/tdd/971-compiled-case-workflows.tdd.md`).
//!
//! The `"interpreted"` runtime keeps the #917 plane ([`super::workflows`]),
//! byte-identical.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use super::CaseEntry;
use super::compile::{COMPILED_RUNTIME_TS, compile_case};
use super::workflows::{
    D1_PROJECTION, SCENARIOS_SPEC_FILE, WorkflowCase, cases_worker_dir, file, scenarios_spec,
};
use crate::error::Error;
use crate::output::render_template_with_project;
use crate::project_config::ProjectConfig;
use crate::traits::GeneratedFile;

/// The Postgres task-index migration (static band, after the events band).
pub const TASK_INDEX_MIGRATION_FILE: &str = "024700_case_task_index.sql";

/// The D1 task-index migration, relative to the cases worker.
pub const D1_TASK_INDEX_MIGRATION_FILE: &str = "migrations/0001_case_task_index.sql";

/// One milestone's emitted events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MilestoneEmits {
    pub item: String,
    pub events: Vec<String>,
}

/// The events a case version emits: `(per milestone, on completion)`.
fn case_emits(entry: &CaseEntry) -> Result<(Vec<MilestoneEmits>, Vec<String>), Error> {
    if entry.node_json.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let node: codegraph_core::types::CaseNode = serde_json::from_str(&entry.node_json)
        .map_err(|error| Error::Config(format!("case `{}` node: {error}", entry.name)))?;
    let mut milestones: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for item in node
        .plan_items
        .iter()
        .filter(|item| item.kind == "milestone")
    {
        if !item.emits.is_empty() {
            milestones
                .entry(item.name.clone())
                .or_default()
                .extend(item.emits.iter().map(|event| event.name.clone()));
        }
    }
    Ok((
        milestones
            .into_iter()
            .map(|(item, events)| MilestoneEmits { item, events })
            .collect(),
        node.emits.iter().map(|event| event.name.clone()).collect(),
    ))
}

/// Render the compiled cases worker. `ctx` is the plane context
/// [`super::workflows::render_workflows_plane`] built (with `compiled`).
#[allow(clippy::too_many_arguments)]
pub fn render_compiled_plane(
    tera: &tera::Tera,
    project: &ProjectConfig,
    component: &str,
    entries: &[CaseEntry],
    store: &str,
    events: &super::events::CaseEventPlan,
    ctx: &serde_json::Value,
    root_dir: &Path,
    migrations_dir: &Path,
) -> Result<Vec<GeneratedFile>, Error> {
    let app_name = &project.identity.app_name;
    let cases = WorkflowCase::all(app_name, entries);
    let worker = root_dir.join(cases_worker_dir(component));
    let src = worker.join("src");
    let render = |template: &str| -> Result<String, Error> {
        render_template_with_project(
            tera,
            &format!("cases/workflows/{template}.tera"),
            ctx,
            project,
        )
    };
    let mut files = vec![
        file(worker.join("package.json"), render("package_json")?),
        file(worker.join(".npmrc"), render("npmrc")?),
        file(worker.join("vitest.config.ts"), render("vitest_config")?),
        file(worker.join("test/tsconfig.json"), render("test_tsconfig")?),
        file(worker.join("test/setup.ts"), render("test_setup")?),
        file(
            worker.join("test/scenario_runtime.ts"),
            render("scenario_runtime_compiled")?,
        ),
        file(worker.join(SCENARIOS_SPEC_FILE), {
            let (latest, latest_entries): (Vec<_>, Vec<_>) = cases
                .iter()
                .zip(entries)
                .filter(|(case, _)| case.latest)
                .map(|(case, entry)| (case.clone(), entry.clone()))
                .unzip();
            scenarios_spec(tera, project, &latest, &latest_entries)?
        }),
        file(worker.join("tsconfig.json"), render("tsconfig")?),
        file(worker.join("wrangler.jsonc"), render("wrangler")?),
        file(src.join("index.ts"), render("index_compiled")?),
        file(src.join("env.ts"), render("env")?),
        file(src.join("registry.ts"), render("registry")?),
        file(src.join("auth.ts"), render("auth")?),
        file(src.join("db.ts"), render("db")?),
        file(src.join("core/types.ts"), render("core_types")?),
        file(src.join("core/index.ts"), render("core_index")?),
        file(
            src.join("core/wasm/cases_core.d.ts"),
            render("core_wasm_dts")?,
        ),
        file(
            src.join("core/wasm-module.d.ts"),
            render("wasm_module_dts")?,
        ),
        file(
            src.join("runtime/compiled.ts"),
            COMPILED_RUNTIME_TS.to_string(),
        ),
        file(
            src.join("runtime/compiled_case.ts"),
            render("compiled_case")?,
        ),
        file(src.join("runtime/tasks.ts"), render("compiled_tasks")?),
        file(src.join("runtime/jwt.ts"), render("jwt")?),
        file(src.join("runtime/events.ts"), render("events")?),
        file(src.join("runtime/drain.ts"), render("drain")?),
        file(src.join("index/index.ts"), render("task_index")?),
        file(
            src.join(format!("index/{store}.ts")),
            render(&format!("task_index_{store}"))?,
        ),
    ];
    for (case, entry) in cases.iter().zip(entries) {
        let plan = compile_case(&entry.name, &entry.definition_json).map_err(|refusals| {
            Error::Config(format!(
                "case workflows: {}",
                super::compiled_refusal(&entry.name, &entry.definition_json).unwrap_or_else(|| {
                    refusals
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
            ))
        })?;
        files.push(file(
            src.join(format!("plans/{}.ts", case.file_stem)),
            format!("{}{}", plan.module, plan.manifest_ts()),
        ));
        let (milestone_emits, case_emits) = case_emits(entry)?;
        let case_ctx = serde_json::json!({
            "case": case,
            "milestone_emits": milestone_emits,
            "case_emits": case_emits,
        });
        files.push(file(
            src.join(format!("workflows/{}.ts", case.file_stem)),
            render_template_with_project(
                tera,
                "cases/workflows/workflow_class_compiled.tera",
                &case_ctx,
                project,
            )?,
        ));
        files.push(file(
            src.join(format!("definitions/{}.json", case.file_stem)),
            format!("{}\n", entry.definition_json),
        ));
    }
    if !events.triggers.is_empty() || !events.emissions.is_empty() {
        let mut queues: Vec<&str> = Vec::new();
        for emission in &events.emissions {
            for (_, queue) in &emission.queues {
                if !queues.contains(&queue.as_str()) {
                    queues.push(queue);
                }
            }
        }
        files.push(file(
            migrations_dir.join(super::workflows::CASE_WORKFLOWS_EVENTS_MIGRATION_FILE),
            crate::output::render_template(
                tera,
                "cases/workflows/events_migration.tera",
                &serde_json::json!({
                    "events_queue": super::events::CASE_EVENTS_QUEUE,
                    "dlq": super::events::CASE_EVENTS_DLQ,
                    "emission_queues": queues,
                }),
            )?,
        ));
    }
    if store == D1_PROJECTION {
        files.push(file(
            worker.join(D1_TASK_INDEX_MIGRATION_FILE),
            render("task_index_d1_migration")?,
        ));
    } else {
        files.push(file(
            migrations_dir.join(TASK_INDEX_MIGRATION_FILE),
            render("task_index_migration")?,
        ));
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::super::workflows::{POSTGRES_PROJECTION, render_workflows_plane};
    use super::*;

    const ONBOARDING: &str =
        include_str!("../../../codegraph/tests/fixtures/case_runtime/onboarding.case.json");
    const OFFBOARDING: &str =
        include_str!("../../../codegraph/tests/fixtures/case_runtime/offboarding.case.json");
    const SUPPORT: &str =
        include_str!("../../../codegraph/tests/fixtures/case_runtime/support.case.json");

    fn tera() -> tera::Tera {
        crate::template_engine::create_tera_with_overrides(&[]).unwrap()
    }

    fn entry(name: &str, json: &str, version: &str) -> CaseEntry {
        CaseEntry {
            domain: "core".into(),
            name: name.into(),
            definition_json: json.trim().into(),
            version: version.into(),
            release: None,
            label: None,
            case_def_json: String::new(),
            node_json: String::new(),
        }
    }

    fn entries() -> Vec<CaseEntry> {
        vec![
            entry("Onboarding", ONBOARDING, "1111aaaa2222bbbb"),
            entry("Offboarding", OFFBOARDING, "3333cccc4444dddd"),
        ]
    }

    fn project() -> ProjectConfig {
        let mut project = ProjectConfig::default();
        project.identity.app_name = "crew".into();
        project.identity.api_version = "v1".into();
        project
    }

    fn render(entries: &[CaseEntry], store: &str) -> Result<Vec<GeneratedFile>, Error> {
        render_workflows_plane(
            &tera(),
            &project(),
            "core",
            entries,
            store,
            &[],
            &super::super::events::CaseEventPlan::default(),
            Path::new("out"),
            Path::new("out/migrations"),
        )
    }

    fn content<'a>(files: &'a [GeneratedFile], path: &str) -> &'a str {
        files
            .iter()
            .find(|file| file.path == Path::new(path))
            .map(|file| file.content.as_str())
            .unwrap_or_else(|| panic!("{path} not emitted"))
    }

    fn has(files: &[GeneratedFile], path: &str) -> bool {
        files.iter().any(|file| file.path == Path::new(path))
    }

    #[test]
    fn compiled_is_the_default_edge_runtime() {
        assert!(super::super::workflows_core::is_compiled(
            &ProjectConfig::default()
        ));
        let mut interpreted = ProjectConfig::default();
        interpreted.codegen.case_workflows_runtime = "interpreted".into();
        assert!(!super::super::workflows_core::is_compiled(&interpreted));
    }

    #[test]
    fn each_version_runs_its_compiled_plan_with_no_engine_loop_or_projection() {
        let files = render(&entries(), POSTGRES_PROJECTION).unwrap();
        let worker = "out/workers/core-cases";
        let plan = content(
            &files,
            &format!("{worker}/src/plans/onboarding_1111aaaa.ts"),
        );
        // The plan reads as the case: named steps and waits, then its manifest.
        assert!(
            plan.contains("rt.human(\"PreStart/SignAgreement\", \"SignAgreement\", \"newHire\")")
        );
        assert!(plan.contains("await rt.milestone(\"PreStart/ReadyToStart\");"));
        assert!(plan.contains("export const MANIFEST = {"));
        assert!(plan.contains("\"path\": \"PreStart/SignAgreement\""));
        let class = content(
            &files,
            &format!("{worker}/src/workflows/onboarding_1111aaaa.ts"),
        );
        assert!(class.contains("import { plan } from \"../plans/onboarding_1111aaaa\";"));
        assert!(class.contains("return runCompiledCase(this.env, COMPILED, event, step);"));
        assert_eq!(
            content(&files, &format!("{worker}/src/runtime/compiled.ts")),
            COMPILED_RUNTIME_TS
        );
        let host = content(&files, &format!("{worker}/src/runtime/compiled_case.ts"));
        assert!(host.contains("await recordStart(env, definition, params);"));
        assert!(host.contains(
            "await index.closeInstance(organizationId, instanceId, \"Completed\", final);"
        ));
        // One semantics on the edge: no interpreter loop, no full projection.
        for gone in [
            "src/runtime/loop.ts",
            "src/projection/index.ts",
            "src/projection/postgres.ts",
        ] {
            assert!(!has(&files, &format!("{worker}/{gone}")), "{gone} emitted");
        }
        assert!(has(&files, "out/migrations/024700_case_task_index.sql"));
        assert!(!has(&files, "out/migrations/024000_case_runtime.sql"));
        assert!(!has(
            &files,
            &format!(
                "out/migrations/{}",
                super::super::workflows::CASE_WORKFLOWS_MIGRATION_FILE
            )
        ));
        let registry = content(&files, &format!("{worker}/src/registry.ts"));
        assert!(
            registry.contains("        manifest: ")
                && registry.contains("_MANIFEST } from \"./plans/onboarding_1111aaaa\";")
        );
        let env = content(&files, &format!("{worker}/src/env.ts"));
        assert!(env.contains("import type { CaseParams } from \"./runtime/compiled_case\";"));
    }

    #[test]
    fn commands_are_typed_events_answered_202_over_the_task_index() {
        let files = render(&entries(), POSTGRES_PROJECTION).unwrap();
        let index = content(&files, "out/workers/core-cases/src/index.ts");
        assert!(
            index.contains("type: completeEvent(task.path), payload: { actor: principal.actor }")
        );
        assert!(index.contains(
            "type: planEvent(planning.stage), payload: { item, actor: principal.actor }"
        ));
        assert!(
            index.contains("return accepted({ item, path: task.path }, casePath(caseName, id));")
        );
        assert!(!index.contains("case-command"));
        assert!(!index.contains("projection"));
        // The gate's view is synthesized from the index (separation of duties
        // keys on who closed each task).
        let task_index = content(&files, "out/workers/core-cases/src/index/index.ts");
        assert!(task_index.contains("detail: { PlanItemCompleted: { definition: task.item } }"));
        let migration = content(&files, "out/migrations/024700_case_task_index.sql");
        assert!(migration.contains("CREATE TABLE IF NOT EXISTS platform.case_task ("));
        assert!(migration.contains("USING (tenant_id = public.get_current_org_id())"));
    }

    #[test]
    fn the_d1_task_index_is_a_worker_migration() {
        let files = render(&entries(), D1_PROJECTION).unwrap();
        let migration = content(
            &files,
            "out/workers/core-cases/migrations/0001_case_task_index.sql",
        );
        assert!(migration.contains("CREATE TABLE IF NOT EXISTS case_task ("));
        assert!(!has(
            &files,
            "out/workers/core-cases/migrations/0001_case_projection.sql"
        ));
        assert!(!has(&files, "out/migrations/024700_case_task_index.sql"));
        let store = content(&files, "out/workers/core-cases/src/index/d1.ts");
        assert!(store.contains("export class D1TaskIndex implements TaskIndex"));
    }

    #[test]
    fn automated_tasks_plan_over_the_case_file_in_named_steps() {
        let files = render(&entries(), POSTGRES_PROJECTION).unwrap();
        let tasks = content(&files, "out/workers/core-cases/src/runtime/tasks.ts");
        assert!(tasks.contains("`${task.path}:plan`"));
        assert!(tasks.contains("`${task.path}:invoke:${attempt}`"));
        assert!(tasks.contains("core.compiledTask(definition, task.item, file, task.launcher, `${instanceId}:${task.path}`)"));
        let core_ts = content(&files, "out/workers/core-cases/src/core/index.ts");
        assert!(core_ts.contains("wasm.compiledTask("));
    }

    #[test]
    fn a_case_outside_the_compiler_subset_is_a_named_refusal() {
        let error = render(
            &[entry("RefundDesk", SUPPORT, "5555eeee6666ffff")],
            POSTGRES_PROJECTION,
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("case `RefundDesk` does not compile to a native Cloudflare Workflow"),
            "{error}"
        );
        assert!(
            error.contains("case_workflows_runtime = \"interpreted\""),
            "{error}"
        );
    }

    #[test]
    fn the_oracle_runtime_drives_both_engines() {
        let files = render(&entries(), POSTGRES_PROJECTION).unwrap();
        let oracle = content(&files, "out/workers/core-cases/test/scenario_runtime.ts");
        assert!(oracle.contains("core.apply("));
        assert!(oracle.contains("await this.reached(`${path}:closed`"));
        assert!(oracle.contains("type: caseFileEvent(action.item, transition)"));
    }
}
