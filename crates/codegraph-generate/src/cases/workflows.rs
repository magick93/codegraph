//! Cases on Cloudflare Workflows (issue #917, W3 #931).
//!
//! When the deployment projection ([`super::deploy`]) hosts the cases on
//! Cloudflare Workflows, the case plane is a TypeScript Worker under
//! `workers/{component}-cases/` instead of the in-host Rust runtime:
//!
//! - one `WorkflowEntrypoint` class per `(case, definition version)` — the
//!   instance IS the case (its persisted step results are the authoritative
//!   state; `waitForEvent` serializes the commands; its timeout is the timer);
//! - the case API (the C2 routes and status codes) in front of them, which
//!   authenticates like the generated worker middleware, fast-fails against
//!   the projection, and `sendEvent`s commands;
//! - the read model as a projection store, written inside the Workflow's
//!   steps: `postgres` over Hyperdrive (the C1/C2 projection tables + the
//!   command-outcome band, tenant RLS) or `d1` (#918: a SQLite schema the
//!   worker migrates itself, application-level tenancy). Since pherolang
//!   fe7aa85 (#479) `cloudflareWorkers` admits an external `postgres`
//!   database mapped `database -> cloudflare.hyperdrive`, so both stores
//!   are selectable (`docs/proposals/007-cmmn-cloudflare-workflows.md`,
//!   ask 2 — shipped).
//!
//! The CMMN semantics run in `cases-core` — cmmn-rs compiled to wasm (#930),
//! blocked on the dsntk wasm32 work (#936). Until it lands the worker embeds
//! a STUB engine that refuses every call by name (501 on the API, a
//! non-retryable failure in the Workflow), and the plane is generated only
//! under `case_workflows_preview = true` (else a named refusal,
//! [`super::deploy::workflows_pending_refusal`]).
//!
//! Every emitted body is a Tera template under `templates/cases/workflows/`.

use std::path::{Path, PathBuf};

use serde::Serialize;

pub use super::CaseEntry;
use crate::error::Error;
use crate::output::render_template_with_project;
use crate::project_config::ProjectConfig;
use crate::traits::GeneratedFile;

/// The cases worker directory under the output root for the component
/// hosting the cases (issue #970 §3): `workers/{component}-cases`.
pub fn cases_worker_dir(component: &str) -> String {
    format!("workers/{}-cases", component_slug(component))
}

/// The gateway's service binding for the cases worker: the gateway forwards
/// `/api/{v}/{domain}/*` to the binding named after the segment, so
/// `/api/{v}/cases/*` reaches this worker. The binding is local to the
/// gateway; the service it names is [`cases_worker_name`].
pub const CASES_BINDING: &str = "CASES";

/// The Workflows command-outcome band (after the case authz band).
pub const CASE_WORKFLOWS_MIGRATION_FILE: &str = "024500_case_workflows.sql";

/// The Postgres projection store (Hyperdrive).
pub const POSTGRES_PROJECTION: &str = "postgres";

/// The D1 projection store (issue #918).
pub const D1_PROJECTION: &str = "d1";

/// The edge events band (issue #934): the aggregate-change queue, its dead
/// letters and the emission queues the domain workers and the cases worker
/// share on the app's Postgres — whatever the projection store.
pub const CASE_WORKFLOWS_EVENTS_MIGRATION_FILE: &str = "024600_case_workflows_events.sql";

/// The D1 projection schema, inside the cases worker (applied with
/// `wrangler d1 migrations apply`).
pub const D1_MIGRATION_FILE: &str = "migrations/0001_case_projection.sql";

/// The deployed worker name of the cases worker: named after the app and
/// the hosting component (`crewbase-core-cases`), like every other worker
/// is named after its component (issue #970 §3).
pub fn cases_worker_name(app_name: &str, component: &str) -> String {
    format!(
        "{}-{}-cases",
        app_name.replace('_', "-"),
        component_slug(component)
    )
}

fn component_slug(component: &str) -> String {
    codegraph_naming::to_snake_case(component).replace('_', "-")
}

/// The one component hosting the Workflows cases of a run (the deployment
/// projection refuses several — see `deploy::project`).
pub fn edge_host_component(hostings: &[super::deploy::CaseWorkflowHosting]) -> Option<&str> {
    hostings.first().map(|hosting| hosting.component.as_str())
}

/// One case definition version as the TypeScript plane names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowCase {
    /// The case name (`RefundDesk`).
    pub name: String,
    /// The full definition version (16 hex, FNV-1a of the definition).
    pub version: String,
    /// `refund_desk_0123abcd`: the workflow module and definition file stem.
    pub file_stem: String,
    /// `RefundDeskWorkflow0123abcd`: the `WorkflowEntrypoint` class.
    pub class_name: String,
    /// `REFUND_DESK_0123ABCD`: the definition constant.
    pub const_name: String,
    /// `CASE_REFUND_DESK_0123ABCD`: the Workflow binding.
    pub binding: String,
    /// `{app}-refund-desk-0123abcd`: the deployed Workflow name.
    pub workflow_name: String,
    /// The version new instances start on (issue #934): the case's last
    /// deployed version.
    pub latest: bool,
    /// The version's static-surface key in `cases-core`: the case name for
    /// the latest version, `{case}:{hash}` for an older one.
    pub surface: String,
}

impl WorkflowCase {
    /// Names one case version. The version suffix keeps every definition
    /// version its own Workflow (a running instance stays on its class):
    /// the readable lock name (`v3`, issue #970 §3) when the version has
    /// one, else the first 8 hex of the definition hash (versions deployed
    /// before readable names keep the names their instances run under).
    pub fn new(app_name: &str, name: &str, version: &str, label: Option<&str>) -> Self {
        let short: String = match label {
            Some(label) => label.to_lowercase(),
            None => version.chars().take(8).collect::<String>().to_lowercase(),
        };
        let snake = codegraph_naming::to_snake_case(name);
        let kebab = snake.replace('_', "-");
        let screaming = snake.to_uppercase();
        let pascal = codegraph_naming::to_pascal_case(name);
        let class_suffix = match label {
            Some(_) => codegraph_naming::to_pascal_case(&short),
            None => short.clone(),
        };
        Self {
            name: name.to_string(),
            version: version.to_string(),
            file_stem: format!("{snake}_{short}"),
            class_name: format!("{pascal}Workflow{class_suffix}"),
            const_name: format!("{screaming}_{}", short.to_uppercase()),
            binding: format!("CASE_{screaming}_{}", short.to_uppercase()),
            workflow_name: format!("{}-{kebab}-{short}", app_name.replace('_', "-")),
            latest: true,
            surface: name.to_string(),
        }
    }

    /// Every deployed version of every case (`entries` oldest first per
    /// case — `versions::deployed_entries`): the LAST one per case is the
    /// latest.
    pub fn all(app_name: &str, entries: &[CaseEntry]) -> Vec<Self> {
        let latest = super::versions::latest_versions(entries);
        entries
            .iter()
            .map(|entry| {
                let mut case = Self::new(
                    app_name,
                    &entry.name,
                    &entry.version,
                    entry.label.as_deref(),
                );
                case.surface = super::versions::entry_surface(entry, &latest);
                case.latest = case.surface == entry.name;
                case
            })
            .collect()
    }
}

/// One case in the cases worker's registry: its deployed versions, the
/// latest last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegistryCase {
    /// The case name.
    pub name: String,
    /// The version new instances start on.
    pub latest: String,
    /// Every deployed version, oldest first.
    pub versions: Vec<WorkflowCase>,
}

/// Group `cases` by case name, in first-appearance order.
pub fn registry_cases(cases: &[WorkflowCase]) -> Vec<RegistryCase> {
    let mut registry: Vec<RegistryCase> = Vec::new();
    for case in cases {
        match registry.iter_mut().find(|entry| entry.name == case.name) {
            Some(entry) => entry.versions.push(case.clone()),
            None => registry.push(RegistryCase {
                name: case.name.clone(),
                latest: String::new(),
                versions: vec![case.clone()],
            }),
        }
        if case.latest
            && let Some(entry) = registry.iter_mut().find(|entry| entry.name == case.name)
        {
            entry.latest = case.version.clone();
        }
    }
    registry
}

/// A domain worker the cases worker calls bound operations on (issue #932):
/// one service binding per domain hosting a bound operation's route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperationWorker {
    /// The domain.
    pub domain: String,
    /// The service binding (`{DOMAIN}_WORKER`).
    pub binding: String,
    /// The deployed domain worker (the gateway's own resolution).
    pub service: String,
}

/// The domain workers hosting the bound operations' routes, in domain order.
pub fn operation_workers(
    project: &ProjectConfig,
    config: &codegraph_config::config::DomainConfig,
    executors: &super::executor::CaseExecutorPlan,
) -> Vec<OperationWorker> {
    let domains: std::collections::BTreeSet<&str> = executors
        .bindings
        .iter()
        .filter_map(|binding| match &binding.target {
            super::executor::TaskTarget::Operation(op) => Some(op.domain.as_str()),
            super::executor::TaskTarget::Decision(_) => None,
        })
        .collect();
    domains
        .into_iter()
        .map(|domain| OperationWorker {
            domain: domain.to_string(),
            binding: worker_binding(domain),
            service: crate::scaffold::worker::resolved_worker_name(
                &project.identity.app_name,
                config,
                domain,
            ),
        })
        .collect()
}

/// The cases worker's service binding to `domain`'s worker.
pub fn worker_binding(domain: &str) -> String {
    format!(
        "{}_WORKER",
        crate::scaffold::worker::worker_binding_name(domain)
    )
}

/// The emitted file set for the Workflows plane: the cases worker plus the
/// projection schema of its store — the Postgres bands (`024000` shared
/// projection tables + `024500` command outcomes) or the worker's own D1
/// migration.
#[allow(clippy::too_many_arguments)]
pub fn render_workflows_plane(
    tera: &tera::Tera,
    project: &ProjectConfig,
    component: &str,
    entries: &[CaseEntry],
    store: &str,
    workers: &[OperationWorker],
    events: &super::events::CaseEventPlan,
    root_dir: &Path,
    migrations_dir: &Path,
) -> Result<Vec<GeneratedFile>, Error> {
    if store != POSTGRES_PROJECTION && store != D1_PROJECTION {
        return Err(Error::Config(format!(
            "case deployment: the Cloudflare Workflows case backend projects into `{store}`, \
             which is not a projection store — set `caseStore: postgres` or `caseStore: d1` on \
             the hosting component"
        )));
    }
    let app_name = &project.identity.app_name;
    let cases = WorkflowCase::all(app_name, entries);
    let ctx = serde_json::json!({
        "cases": cases,
        "registry": registry_cases(&cases),
        "triggers": events.triggers,
        "starts": events.starts,
        "emissions": events.emissions,
        "has_triggers": !events.triggers.is_empty(),
        "events_queue": super::events::CASE_EVENTS_QUEUE,
        "dlq": super::events::CASE_EVENTS_DLQ,
        "emissions_queue": super::events::CASE_EMISSIONS_QUEUE,
        "cloudevents": project.codegen.event_envelope == "cloudevents",
        "store": store,
        "worker_name": cases_worker_name(app_name, component),
        "api_version": project.identity.api_version,
        "workers": workers,
        "compiled": super::workflows_core::is_compiled(project),
    });
    if super::workflows_core::is_compiled(project) {
        return super::workflows_compiled::render_compiled_plane(
            tera,
            project,
            component,
            entries,
            store,
            events,
            &ctx,
            root_dir,
            migrations_dir,
        );
    }
    let worker = root_dir.join(cases_worker_dir(component));
    let src = worker.join("src");
    let render = |template: &str| -> Result<String, Error> {
        render_template_with_project(
            tera,
            &format!("cases/workflows/{template}.tera"),
            &ctx,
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
            render("scenario_runtime")?,
        ),
        file(worker.join(SCENARIOS_SPEC_FILE), {
            // The C8 witnesses drive the version new instances start on.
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
        file(src.join("index.ts"), render("index")?),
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
        file(src.join("runtime/loop.ts"), render("loop")?),
        file(src.join("runtime/tasks.ts"), render("tasks")?),
        file(src.join("runtime/jwt.ts"), render("jwt")?),
        file(src.join("runtime/events.ts"), render("events")?),
        file(src.join("runtime/drain.ts"), render("drain")?),
        file(src.join("projection/index.ts"), render("projection_index")?),
        file(
            src.join(format!("projection/{store}.ts")),
            render(&format!("projection_{store}"))?,
        ),
    ];
    for (case, entry) in cases.iter().zip(entries) {
        let case_ctx = serde_json::json!({ "case": case });
        files.push(file(
            src.join(format!("workflows/{}.ts", case.file_stem)),
            render_template_with_project(
                tera,
                "cases/workflows/workflow_class.tera",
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
            migrations_dir.join(CASE_WORKFLOWS_EVENTS_MIGRATION_FILE),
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
            worker.join(D1_MIGRATION_FILE),
            render("d1_migration")?,
        ));
    } else {
        files.push(file(
            migrations_dir.join(super::CASE_RUNTIME_MIGRATION_FILE),
            super::case_runtime_migration(tera)?,
        ));
        files.push(file(
            migrations_dir.join(CASE_WORKFLOWS_MIGRATION_FILE),
            render("migration")?,
        ));
    }
    Ok(files)
}

/// The scenario specs, relative to the cases worker (issue #933).
pub const SCENARIOS_SPEC_FILE: &str = "test/scenarios.spec.ts";

/// Render the cases worker's scenario specs: the C8 witnesses
/// (`cases::scenarios`) of every case version, as data the generated
/// `test/scenario_runtime.ts` drives against the version's Workflow.
pub fn scenarios_spec(
    tera: &tera::Tera,
    project: &ProjectConfig,
    cases: &[WorkflowCase],
    entries: &[CaseEntry],
) -> Result<String, Error> {
    let mut derived = Vec::new();
    for entry in entries {
        let scenarios = super::scenarios::case_scenarios(&entry.name, &entry.definition_json)?;
        for reason in &scenarios.skipped {
            eprintln!(
                "Warning: case scenarios — `{}`: {reason}; the scenario is not emitted",
                entry.name
            );
        }
        derived.push(scenarios);
    }
    let derived = super::scenarios::finalize(&derived);
    // Serialized straight from the witness types: the step JSON keeps the
    // in-host field order.
    fn encode(value: &impl serde::Serialize) -> Result<String, Error> {
        serde_json::to_string(value)
            .map_err(|error| Error::Config(format!("case scenarios: {error}")))
    }
    let mut specs = Vec::new();
    for (case, scenarios) in cases.iter().zip(&derived) {
        let mut tests = Vec::new();
        for test in &scenarios.tests {
            tests.push(serde_json::json!({
                "name": test.name,
                "doc": test.doc,
                "steps_json": encode(&test.steps)?,
            }));
        }
        specs.push(serde_json::json!({
            "name": case.name,
            "binding": case.binding,
            "const_name": case.const_name,
            "file_stem": case.file_stem,
            "stages_const": scenarios.stages_const,
            "stages_json": encode(&scenarios.stages)?,
            "skipped": scenarios.skipped,
            "tests": tests,
        }));
    }
    render_template_with_project(
        tera,
        "cases/workflows/scenarios_spec.tera",
        &serde_json::json!({ "cases": specs }),
        project,
    )
}

pub(super) fn file(path: PathBuf, content: String) -> GeneratedFile {
    GeneratedFile { path, content }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tera() -> tera::Tera {
        crate::template_engine::create_tera_with_overrides(&[]).unwrap()
    }

    const SUPPORT_CASE: &str =
        include_str!("../../../codegraph/tests/fixtures/case_runtime/support.case.json");
    const LENDING_CASE: &str =
        include_str!("../../../codegraph/tests/fixtures/case_runtime/lending.case.json");

    fn entries() -> Vec<CaseEntry> {
        vec![
            CaseEntry {
                domain: "support".into(),
                name: "RefundDesk".into(),
                definition_json: SUPPORT_CASE.trim().into(),
                version: "0123abcd89ef4567".into(),
                release: None,
                label: None,
                case_def_json: String::new(),
                node_json: String::new(),
            },
            CaseEntry {
                domain: "lending".into(),
                name: "CommercialLoan".into(),
                definition_json: LENDING_CASE.trim().into(),
                version: "fedcba9876543210".into(),
                release: None,
                label: None,
                case_def_json: String::new(),
                node_json: String::new(),
            },
        ]
    }

    fn project() -> ProjectConfig {
        let mut project = ProjectConfig::default();
        project.identity.app_name = "desk".into();
        project.identity.api_version = "v1".into();
        // These tests pin the #917 interpreter plane; the compiled runtime
        // (issue #971) has its own tests in `workflows_compiled`.
        project.codegen.case_workflows_runtime = "interpreted".into();
        project
    }

    fn render_with(store: &str) -> Vec<GeneratedFile> {
        render_workflows_plane(
            &tera(),
            &project(),
            "support",
            &entries(),
            store,
            &[OperationWorker {
                domain: "desk".into(),
                binding: "DESK_WORKER".into(),
                service: "app-desk".into(),
            }],
            &super::super::events::CaseEventPlan::default(),
            Path::new("out"),
            Path::new("out/migrations"),
        )
        .unwrap()
    }

    fn render() -> Vec<GeneratedFile> {
        render_with(POSTGRES_PROJECTION)
    }

    fn content<'a>(files: &'a [GeneratedFile], path: &str) -> &'a str {
        files
            .iter()
            .find(|file| file.path == Path::new(path))
            .map(|file| file.content.as_str())
            .unwrap_or_else(|| panic!("{path} not emitted"))
    }

    #[test]
    fn every_deployed_version_is_its_own_workflow_and_new_instances_start_on_the_latest() {
        // A retired RefundDesk version (issue #934) beside the current one:
        // `versions::deployed_entries` orders them oldest first.
        let mut older = entries()[0].clone();
        older.version = "99aa88bb77cc66dd".into();
        let mut deployed = vec![older];
        deployed.extend(entries());
        let files = render_workflows_plane(
            &tera(),
            &project(),
            "support",
            &deployed,
            D1_PROJECTION,
            &[],
            &super::super::events::CaseEventPlan::default(),
            Path::new("out"),
            Path::new("out/migrations"),
        )
        .unwrap();
        let wrangler = content(&files, "out/workers/support-cases/wrangler.jsonc");
        for binding in ["CASE_REFUND_DESK_99AA88BB", "CASE_REFUND_DESK_0123ABCD"] {
            assert!(
                wrangler.contains(&format!("\"binding\": \"{binding}\"")),
                "{wrangler}"
            );
        }
        content(
            &files,
            "out/workers/support-cases/src/workflows/refund_desk_99aa88bb.ts",
        );
        let registry = content(&files, "out/workers/support-cases/src/registry.ts");
        let refund = &registry[registry.find("\"RefundDesk\": {").expect("RefundDesk")..];
        let refund = &refund[..refund.find("\"CommercialLoan\"").expect("next case")];
        assert!(refund.contains("latest: \"0123abcd89ef4567\""), "{refund}");
        assert!(refund.contains("\"99aa88bb77cc66dd\": {"), "{refund}");
        assert!(refund.contains("env.CASE_REFUND_DESK_99AA88BB"), "{refund}");
        assert!(refund.contains("env.CASE_REFUND_DESK_0123ABCD"), "{refund}");
        // The scenario specs drive the version new instances start on.
        let spec = content(&files, "out/workers/support-cases/test/scenarios.spec.ts");
        assert!(spec.contains("REFUND_DESK_0123ABCD"), "{spec}");
        assert!(!spec.contains("99AA88BB"), "{spec}");
        let cases = WorkflowCase::all("desk", &deployed);
        assert_eq!(
            cases
                .iter()
                .map(|case| (case.surface.as_str(), case.latest))
                .collect::<Vec<_>>(),
            [
                ("RefundDesk:99aa88bb77cc66dd", false),
                ("RefundDesk", true),
                ("CommercialLoan", true),
            ]
        );
    }

    #[test]
    fn names_carry_the_definition_version() {
        let case = WorkflowCase::new("desk_app", "RefundDesk", "0123ABCD89ef4567", None);
        assert_eq!(case.file_stem, "refund_desk_0123abcd");
        assert_eq!(case.class_name, "RefundDeskWorkflow0123abcd");
        assert_eq!(case.const_name, "REFUND_DESK_0123ABCD");
        assert_eq!(case.binding, "CASE_REFUND_DESK_0123ABCD");
        assert_eq!(case.workflow_name, "desk-app-refund-desk-0123abcd");
    }

    #[test]
    fn locked_versions_take_readable_names() {
        let case = WorkflowCase::new("desk_app", "RefundDesk", "0123ABCD89ef4567", Some("v3"));
        assert_eq!(case.file_stem, "refund_desk_v3");
        assert_eq!(case.class_name, "RefundDeskWorkflowV3");
        assert_eq!(case.const_name, "REFUND_DESK_V3");
        assert_eq!(case.binding, "CASE_REFUND_DESK_V3");
        assert_eq!(case.workflow_name, "desk-app-refund-desk-v3");
        assert_eq!(case.version, "0123ABCD89ef4567", "the hash stays the pin");
    }

    #[test]
    fn one_workflow_class_and_binding_per_case_version() {
        let files = render();
        let wrangler = content(&files, "out/workers/support-cases/wrangler.jsonc");
        for (name, binding, class) in [
            (
                "desk-refund-desk-0123abcd",
                "CASE_REFUND_DESK_0123ABCD",
                "RefundDeskWorkflow0123abcd",
            ),
            (
                "desk-commercial-loan-fedcba98",
                "CASE_COMMERCIAL_LOAN_FEDCBA98",
                "CommercialLoanWorkflowfedcba98",
            ),
        ] {
            assert!(
                wrangler.contains(&format!("\"name\": \"{name}\"")),
                "{wrangler}"
            );
            assert!(wrangler.contains(&format!("\"binding\": \"{binding}\"")));
            assert!(wrangler.contains(&format!("\"class_name\": \"{class}\"")));
            let index = content(&files, "out/workers/support-cases/src/index.ts");
            assert!(
                index.contains(&format!("export {{ {class} }} from")),
                "{index}"
            );
            let env = content(&files, "out/workers/support-cases/src/env.ts");
            assert!(
                env.contains(&format!("{binding}: Workflow<CaseParams>;")),
                "{env}"
            );
        }
        assert!(wrangler.contains("\"limits\": { \"steps\": 25000 }"));
        assert!(wrangler.contains("\"name\": \"desk-support-cases\""));
        assert!(wrangler.contains("\"binding\": \"HYPERDRIVE\""));
        let class = content(
            &files,
            "out/workers/support-cases/src/workflows/refund_desk_0123abcd.ts",
        );
        assert!(
            class.contains("export class RefundDeskWorkflow0123abcd extends WorkflowEntrypoint")
        );
        assert!(
            class.contains("import definition from \"../definitions/refund_desk_0123abcd.json\";")
        );
        assert!(class.contains("version: \"0123abcd89ef4567\""));
        assert_eq!(
            content(
                &files,
                "out/workers/support-cases/src/definitions/refund_desk_0123abcd.json"
            ),
            format!("{}\n", SUPPORT_CASE.trim())
        );
    }

    /// Issue #933 slice 2: the C8 witnesses re-emitted as vitest specs, one
    /// `describe` per case version, each test's steps verbatim.
    #[test]
    fn scenario_specs_carry_the_c8_witnesses_verbatim() {
        let files = render();
        let spec = content(&files, "out/workers/support-cases/test/scenarios.spec.ts");
        let derived = crate::cases::scenarios::finalize(&[
            crate::cases::scenarios::case_scenarios("RefundDesk", SUPPORT_CASE).unwrap(),
            crate::cases::scenarios::case_scenarios("CommercialLoan", LENDING_CASE).unwrap(),
        ]);
        let mut declared = 0;
        for (scenarios, binding) in derived
            .iter()
            .zip(["CASE_REFUND_DESK_0123ABCD", "CASE_COMMERCIAL_LOAN_FEDCBA98"])
        {
            assert!(spec.contains(&format!("describe(\"{}\"", scenarios.case)));
            for test in &scenarios.tests {
                declared += 1;
                let steps = serde_json::to_string(&test.steps).unwrap();
                assert!(
                    spec.contains(&format!("it(\"{}\"", test.name)),
                    "missing scenario {}",
                    test.name
                );
                assert!(spec.contains(&format!("await run(\"{binding}\", ")));
                assert!(spec.contains(&steps), "{} steps not verbatim", test.name);
            }
        }
        assert!(declared > 0);
        assert_eq!(spec.matches("\n  it(\"").count(), declared);
        assert!(spec.contains(
            "import { REFUND_DESK_0123ABCD } from \"../src/workflows/refund_desk_0123abcd\";"
        ));
        for reason in derived.iter().flat_map(|case| &case.skipped) {
            assert!(spec.contains(&format!("// - {reason}")));
        }
    }

    #[test]
    fn the_scenario_runner_is_the_pinned_vitest_plugin_over_the_worker() {
        let files = render_with(D1_PROJECTION);
        let package: serde_json::Value =
            serde_json::from_str(content(&files, "out/workers/support-cases/package.json"))
                .unwrap();
        let dev = &package["devDependencies"];
        assert_eq!(dev["@cloudflare/vitest-plugin"], "1.11.3");
        assert_eq!(dev["vitest"], "5.1.2");
        assert_eq!(dev["vite"], "8.4.3");
        assert_eq!(package["scripts"]["test"], "vitest run");
        assert!(
            content(&files, "out/workers/support-cases/.npmrc").contains("legacy-peer-deps=true")
        );
        let config = content(&files, "out/workers/support-cases/vitest.config.ts");
        assert!(config.contains("configPath: \"./wrangler.jsonc\""));
        assert!(
            config.contains("CASE_SCENARIO_MIGRATIONS: await readD1Migrations(\"./migrations\")")
        );
        assert!(config.contains("setupFiles: [\"./test/setup.ts\"]"));
        let setup = content(&files, "out/workers/support-cases/test/setup.ts");
        assert!(setup.contains("await applyD1Migrations(bindings.CASES_DB"));
        let runtime = content(&files, "out/workers/support-cases/test/scenario_runtime.ts");
        assert!(runtime.contains("waitForStepResult({ name: `apply:${sequence}:${commandId}` })"));
        assert!(runtime.contains("mockStepResult({ name: `decide:${item.id}` }"));
        assert!(runtime.contains("role: \"api_key\""));
        // The postgres store points the runner at the app's own band.
        let postgres = render_with(POSTGRES_PROJECTION);
        assert!(
            !content(&postgres, "out/workers/support-cases/vitest.config.ts")
                .contains("readD1Migrations(\"./migrations\")")
        );
        assert!(
            content(&postgres, "out/workers/support-cases/test/setup.ts").contains("export {};")
        );
    }

    /// Every automated task's stubbed domain worker is a binding the
    /// worker declares (issue #933): the runner stubs exactly them.
    #[test]
    fn the_runner_stubs_every_domain_worker_binding() {
        let files = render();
        let config = content(&files, "out/workers/support-cases/vitest.config.ts");
        assert!(config.contains("DESK_WORKER: () => new Response(null, { status: 503 }),"));
    }

    #[test]
    fn the_engine_is_the_wasm_cases_core_with_its_build_and_declarations() {
        let files = render();
        let core = content(&files, "out/workers/support-cases/src/core/index.ts");
        assert!(core.contains("import * as wasm from \"./wasm/cases_core.js\""));
        assert!(core.contains("wasm.initSync({ module: wasmModule })"));
        assert!(core.contains("class WasmCore implements CaseCore"));
        assert!(!core.contains("StubCore"));
        let declared = content(
            &files,
            "out/workers/support-cases/src/core/wasm/cases_core.d.ts",
        );
        for export in [
            "start(",
            "apply(",
            "settle(",
            "fireTimers(",
            "nextDue(",
            "authorize(",
        ] {
            assert!(
                declared.contains(export),
                "the wasm declarations miss {export}"
            );
        }
        content(
            &files,
            "out/workers/support-cases/src/core/wasm-module.d.ts",
        );
        let wrangler = content(&files, "out/workers/support-cases/wrangler.jsonc");
        assert!(wrangler.contains("--manifest-path ../cases-core/Cargo.toml"));
        assert!(wrangler.contains("wasm-bindgen --target web --out-dir src/core/wasm"));
        let index = content(&files, "out/workers/support-cases/src/index.ts");
        // An engine that cannot load still answers a named 501.
        assert!(index.contains("failure(501, \"NOT_IMPLEMENTED\""));
        // The start gate reads the seeded case file.
        let seed = index.find("const seed =").unwrap();
        let gate = index
            .find("\"start_case\", null, principal, null, seed")
            .unwrap();
        assert!(seed < gate);
        let run_loop = content(&files, "out/workers/support-cases/src/runtime/loop.ts");
        assert!(run_loop.contains("new NonRetryableError(error.message, \"CoreUnavailable\")"));
    }

    #[test]
    fn the_run_loop_keys_every_step_on_the_sequence_and_a_fresh_wait_counter() {
        let files = render();
        let run_loop = content(&files, "out/workers/support-cases/src/runtime/loop.ts");
        for name in [
            "step.do(\"start\"",
            "`deadline:${sequence}:${attempt}`",
            "`wait:${sequence}:${attempt}`",
            "`timers:${sequence}:${attempt}`",
            "`apply:${sequence}:${applied.commandId}`",
            "`project:${sequence}:${attempt}`",
            // Issue #934: an aggregate change re-reads the row in its own
            // step, and emissions publish inside a step.
            "`refresh:${sequence}:${issued.commandId}`",
            "`emit:${name}`",
        ] {
            assert!(run_loop.contains(name), "{name} missing");
        }
        // The counter advances BEFORE the wait: a rejected command keeps the
        // sequence, and a reused name would replay its cached event.
        let advance = run_loop.find("wait += 1;").unwrap();
        let wait = run_loop.find("step.waitForEvent").unwrap();
        assert!(advance < wait);
        // The authoritative gate runs inside the apply step.
        let apply = run_loop.find("`apply:").unwrap();
        let authorize = run_loop[apply..].find("core.authorize").unwrap();
        let applied = run_loop[apply..].find("core.apply").unwrap();
        assert!(authorize < applied);
        // The re-read precedes the apply it feeds.
        assert!(run_loop.find("`refresh:").unwrap() < apply);
        // Automated tasks run to their settlement (issue #932): after the
        // start, and after every command, before the next wait.
        assert!(!run_loop.contains("AutomatedTaskUnsupported"));
        assert_eq!(run_loop.matches("await runTasks(tasks, result)").count(), 2);
        let settled = run_loop.rfind("await runTasks(tasks, result)").unwrap();
        let projected = run_loop.rfind("`project:${sequence}:${attempt}`").unwrap();
        assert!(settled < projected);
    }

    /// Issue #932: a launched operation runs once as its launching user over
    /// the domain worker's service binding; an unknown outcome is never
    /// re-run; only a definite 5xx retries, with the in-host backoff.
    #[test]
    fn automated_tasks_call_the_domain_worker_once_as_the_launcher() {
        let files = render();
        let tasks = content(&files, "out/workers/support-cases/src/runtime/tasks.ts");
        for needle in [
            "`invoke:${pii}:${attempt}`",
            "retries: { limit: 0, delay: 1000 }",
            "\"OutcomeLost\"",
            "\"RetriesExhausted\"",
            "\"idempotency-key\": plan.idempotencyKey",
            "core.taskVerdict(",
            "core.evaluateDecision(",
            "`settle:${pii}`",
            "step.sleep(`backoff:${pii}:${attempt}`",
            "export const MAX_TASK_ATTEMPTS = 5;",
            "Math.min(300, 5 * 2 ** Math.max(0, attempt - 1))",
        ] {
            assert!(tasks.contains(needle), "{needle} missing");
        }
        // The session is minted inside the call step and never returned.
        let invoke = tasks.find("`invoke:${pii}:${attempt}`").unwrap();
        let mint = tasks[invoke..].find("mintSession(").unwrap();
        let returned = tasks[invoke..]
            .find("return JSON.stringify(await responseOf(response))")
            .unwrap();
        assert!(mint < returned);
        let jwt = content(&files, "out/workers/support-cases/src/runtime/jwt.ts");
        assert!(jwt.contains("aud: \"authenticated\""));
        assert!(jwt.contains("export const SESSION_TTL_SECONDS = 300;"));
        let wrangler = content(&files, "out/workers/support-cases/wrangler.jsonc");
        assert!(wrangler.contains(r#"{ "binding": "DESK_WORKER", "service": "app-desk" }"#));
        let env = content(&files, "out/workers/support-cases/src/env.ts");
        assert!(env.contains("DESK_WORKER: Fetcher;"));
    }

    #[test]
    fn the_projection_is_monotonic_and_tenant_scoped() {
        let files = render();
        let projection = content(
            &files,
            "out/workers/support-cases/src/projection/postgres.ts",
        );
        assert!(projection.contains("WHERE platform.case_instance.sequence <= EXCLUDED.sequence"));
        assert!(projection.contains("ON CONFLICT (command_id) DO NOTHING"));
        let db = content(&files, "out/workers/support-cases/src/db.ts");
        assert!(db.contains("set_config('role', 'app_user', true)"));
        assert!(db.contains("set_config('app.organization_id', $1, true)"));
        let migration = content(&files, "out/migrations/024500_case_workflows.sql");
        assert!(migration.contains("CREATE TABLE IF NOT EXISTS platform.case_command_outcome"));
        assert!(migration.contains("tenant_id = public.get_current_org_id()"));
    }

    #[test]
    fn the_d1_projection_is_cloudflare_native_and_org_scoped() {
        let files = render_with(D1_PROJECTION);
        let index = content(&files, "out/workers/support-cases/src/projection/index.ts");
        assert!(
            index.contains("import { D1Projection } from \"./d1\";"),
            "{index}"
        );
        assert!(index.contains("return new D1Projection(env);"));
        let d1 = content(&files, "out/workers/support-cases/src/projection/d1.ts");
        assert!(d1.contains("WHERE case_instance.sequence <= excluded.sequence"));
        assert!(d1.contains("await db.batch(statements);"));
        for query in ["load", "outcome", "openInstances"] {
            let body = &d1[d1.find(&format!("async {query}(")).unwrap()..];
            assert!(
                body.contains("organization_id = ?"),
                "{query} is not org-scoped"
            );
        }
        let wrangler = content(&files, "out/workers/support-cases/wrangler.jsonc");
        assert!(wrangler.contains("\"binding\": \"CASES_DB\""), "{wrangler}");
        let env = content(&files, "out/workers/support-cases/src/env.ts");
        assert!(env.contains("CASES_DB: D1Database;"));
        assert!(
            content(
                &files,
                "out/workers/support-cases/migrations/0001_case_projection.sql"
            )
            .contains("CREATE TABLE IF NOT EXISTS case_command_outcome")
        );
        // No Postgres bands for a D1 projection.
        assert!(
            !files
                .iter()
                .any(|file| file.path.starts_with("out/migrations"))
        );
        assert!(
            !files
                .iter()
                .any(|file| file.path.ends_with("projection/postgres.ts"))
        );
    }

    #[test]
    fn the_postgres_projection_emits_both_bands_and_no_d1_binding() {
        let files = render();
        content(&files, "out/migrations/024000_case_runtime.sql");
        content(&files, "out/migrations/024500_case_workflows.sql");
        assert!(!content(&files, "out/workers/support-cases/wrangler.jsonc").contains("CASES_DB"));
        assert!(
            !files
                .iter()
                .any(|file| file.path.ends_with("projection/d1.ts"))
        );
    }

    #[test]
    fn an_unknown_projection_store_is_refused_by_name() {
        let error = render_workflows_plane(
            &tera(),
            &project(),
            "support",
            &entries(),
            "durableObjects",
            &[],
            &super::super::events::CaseEventPlan::default(),
            Path::new("out"),
            Path::new("out/migrations"),
        )
        .unwrap_err();
        assert!(error.to_string().contains("`caseStore: d1`"), "{error}");
    }
}
