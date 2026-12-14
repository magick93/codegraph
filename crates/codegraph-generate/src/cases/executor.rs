//! Case task executor wiring (issue #875, epic #872 C3): which generated
//! code a case's `service` / `decision` plan item runs.
//!
//! The engine's executor seam is keyed by the task's `processRef` — the
//! reference lowering writes the `execute` qualified name for a service task
//! and the authored `invokes` name for a decision task (both as a `Process`
//! composition, `mappings: []`). This module binds each reference to real
//! code at generation time:
//!
//! - **Service tasks** resolve `executeRef {service, module, operation}` to
//!   the operation's generated `.ddd` action route through the SAME
//!   [`routes_for_entity`] the handler/router planes render from, and call
//!   its extracted `service_op_{snake}_exec` callable in-process. The record
//!   an item-addressed route loads is the case-file item holding the bound
//!   aggregate by identity; the body carries the case-file items whose names
//!   match the operation's parameters.
//! - **Decision tasks** embed the gathered `.dmn` model (+ tables) and
//!   evaluate the `invokesRef` decision service through
//!   `phero_backend_dmn::DecisionEngine`, reading the binding's `inputs`
//!   case-file items and writing its `outputs`.
//!
//! **The async bridge (the recorded transaction-semantics decision).** The
//! engine's `TaskExecutor::execute` is synchronous and runs inside
//! `CaseEngine::apply` on a `spawn_blocking` thread, while the operation
//! handlers are async. So the generated `CaseTaskExecutor` never runs the
//! task inline: it answers `completed = false` ("launched") and records a
//! pending dispatch, which the case store writes as a
//! `platform.case_task_dispatch` OUTBOX row in the SAME compare-and-swap
//! save that activated the task. A tokio dispatcher claims the row, awaits
//! the operation (its own transaction, which commits), and only then applies
//! `Complete` (or `Fault`) to the case in a SEPARATE transaction — **the task
//! completes only after the operation commits**. Dispatch is idempotent on
//! `(instance, plan_item_instance)`: the outbox key is unique, and settling a
//! task that is no longer `Active` is a no-op. A crash between the op's
//! commit and the settle re-runs the op (at-least-once — the events-plane
//! posture). Decision tasks ride the same outbox: the reference lowering
//! emits no input/output mappings, so the executor cannot see the case file
//! inline; the dispatcher evaluates the decision against the loaded case and
//! writes outputs + completion in ONE save (recorded upstream gap).
//!
//! Every binding that cannot be generated is a NAMED refusal surfaced by
//! `ValidationPass::check_case_executors` before any tree is written.

use std::collections::BTreeSet;

use codegraph_config::DomainConfig;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{
    CASE_PLAN_ITEM_SERVICE, CaseFileItemNode, CaseModelGraph, CaseNode, CasePlanItemNode,
    DddModelGraph, DddServiceNode, DddServiceOperation,
};
use serde::Serialize;

use crate::ddd::service_ops::{
    BodyRenderContext, ExecutionKind, ServiceOpRoute, routes_for_entity,
};

/// How a bound operation's route is addressed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OperationAddressing {
    /// `POST …/{id}/actions/{op}`: the record id comes from the case-file
    /// item holding the bound aggregate.
    Item {
        /// The case-file item holding the record (by identity).
        record_item: String,
    },
    /// `POST …/actions/{op}` (create-shaped / collection projection read).
    Collection,
}

/// A service task bound to a generated operation route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperationBinding {
    /// The `.ddd` service name.
    pub service: String,
    /// The operation name as authored.
    pub operation: String,
    /// The bound entity's domain (the handler module's `api/{domain}`).
    pub domain: String,
    /// The bound entity's module (`{module}_handler`).
    pub module: String,
    /// The handler fn name (`service_op_{snake}`); the callable is
    /// `{fn_name}_exec`.
    pub fn_name: String,
    /// The bound entity's URL path segment (the router's own resolution) —
    /// the edge calls the route over HTTP (issue #932).
    pub path_segment: String,
    /// The operation's route segment (`…/actions/{snake}`).
    pub snake: String,
    /// How the route is addressed.
    pub addressing: OperationAddressing,
    /// `(body key, case-file item, field)`: where each operation parameter
    /// comes from — the task's lowered `Input` mappings first (a
    /// `value.<field>` transformation reads that field of the item,
    /// pherolang#467), else a case-file item of the parameter's name.
    pub params: Vec<(String, String, Option<String>)>,
    /// `(envelope code, declared error name)` for every `throws` entry —
    /// the codes a failed call maps back to the task's `fault` with the
    /// declared name recorded.
    pub declared_errors: Vec<(String, String)>,
    /// The capabilities the operation declares (`capability X`) — what
    /// completing the task EXERCISES for per-instance separation of duties,
    /// and what the case plane's System principal may never exercise
    /// (issue #877).
    pub capabilities: Vec<String>,
}

/// A decision task bound to an embedded `.dmn` decision service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DecisionBinding {
    /// The decision service the `invokesRef` resolves to.
    pub service: String,
    /// The index of the embedded model in [`CaseExecutorPlan::models`].
    pub model: usize,
    /// The case-file items feeding the service, by input name.
    pub inputs: Vec<String>,
    /// The case-file items receiving the service's outputs.
    pub outputs: Vec<String>,
}

/// The executor target of one task reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskTarget {
    /// A service task calling a generated operation.
    Operation(OperationBinding),
    /// A decision task evaluating an embedded decision service.
    Decision(DecisionBinding),
}

/// One `(case, processRef)` binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskBinding {
    /// The case name.
    pub case: String,
    /// The plan item name.
    pub item: String,
    /// The task's `processRef` (the engine's executor key).
    pub reference: String,
    /// What runs.
    pub target: TaskTarget,
}

/// One embedded decision model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmbeddedDecisionModel {
    /// The file stem under `src/cases/decisions/` (`model_{n}`).
    pub stem: String,
    /// The compiled `DmnModel` JSON.
    pub model_json: String,
    /// `(path as written, file name under decisions/, markdown)`.
    pub tables: Vec<(String, String, String)>,
}

/// Every executor binding of the graph's cases plus the refusals.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaseExecutorPlan {
    /// The bindings, in case then plan-item declaration order.
    pub bindings: Vec<TaskBinding>,
    /// The embedded decision models.
    pub models: Vec<EmbeddedDecisionModel>,
    /// Named refusals (a non-empty list fails the run before any tree).
    pub refusals: Vec<String>,
}

impl CaseExecutorPlan {
    /// Whether any decision task is bound (gates the `.dmn` dependencies).
    pub fn has_decisions(&self) -> bool {
        self.bindings
            .iter()
            .any(|binding| matches!(binding.target, TaskTarget::Decision(_)))
    }
}

/// Plan every case task executor (issue #875).
pub async fn plan_case_executors(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
) -> Result<CaseExecutorPlan, GraphError> {
    let case_models = db.get_case_models().await?;
    plan_case_executors_for(db, config, body, &case_models).await
}

/// [`plan_case_executors`] over explicit case models — the generator passes
/// the VERSIONED models (issue #881): every older deployed definition's
/// cases under their surface key (`{case}:{hash}`), so an instance pinned to
/// it keeps its own task bindings. An older version whose operation or
/// decision no longer binds is a named refusal (its instances would strand).
pub async fn plan_case_executors_for(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
    case_models: &[codegraph_core::types::CaseModelGraph],
) -> Result<CaseExecutorPlan, GraphError> {
    let mut plan = CaseExecutorPlan::default();
    if case_models.iter().all(|model| model.cases.is_empty()) {
        return Ok(plan);
    }
    let ddd_models = db.get_ddd_models().await?;
    let mut model_keys: Vec<String> = Vec::new();
    for model in case_models {
        for case in &model.cases {
            for item in &case.plan_items {
                if item.kind == CASE_PLAN_ITEM_SERVICE {
                    match plan_operation(db, config, body, &ddd_models, case, item).await? {
                        Ok(binding) => plan.bindings.push(TaskBinding {
                            case: case.name.clone(),
                            item: item.name.clone(),
                            reference: item.execute.clone().unwrap_or_default(),
                            target: TaskTarget::Operation(binding),
                        }),
                        Err(reason) => plan.refusals.push(format!(
                            "case `{}` service task `{}`: {reason}",
                            case.name, item.name
                        )),
                    }
                } else if item.invokes.is_some() {
                    match plan_decision(model, case, item, &mut plan.models, &mut model_keys) {
                        Ok(binding) => plan.bindings.push(TaskBinding {
                            case: case.name.clone(),
                            item: item.name.clone(),
                            reference: item.invokes.clone().unwrap_or_default(),
                            target: TaskTarget::Decision(binding),
                        }),
                        Err(reason) => plan.refusals.push(format!(
                            "case `{}` decision task `{}`: {reason}",
                            case.name, item.name
                        )),
                    }
                }
            }
        }
    }
    Ok(plan)
}

/// The named refusals of [`plan_case_executors`] (the
/// `ValidationPass::check_case_executors` source). `body` must be the
/// context generation plans with (topology and API-key modes included), so
/// validation and generation refuse exactly the same tasks.
pub async fn case_executor_refusals(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
) -> Result<Vec<String>, GraphError> {
    Ok(plan_case_executors(db, config, body).await?.refusals)
}

/// The decision-task refusals alone (issue #934, doctor parity): a decision
/// binds from the case models only — its gathered `.dmn` model and its
/// case-file inputs/outputs — so doctor, which holds no schema graph, runs
/// the SAME `plan_decision` and prints the run path's own text. Service
/// tasks bind to generated routes, which need the schema graph: they stay
/// run-path-only.
pub fn case_decision_refusals(case_models: &[CaseModelGraph]) -> Vec<String> {
    let mut models = Vec::new();
    let mut keys = Vec::new();
    let mut refusals = Vec::new();
    for model in case_models {
        for case in &model.cases {
            for item in case
                .plan_items
                .iter()
                .filter(|item| item.kind != CASE_PLAN_ITEM_SERVICE && item.invokes.is_some())
            {
                if let Err(reason) = plan_decision(model, case, item, &mut models, &mut keys) {
                    refusals.push(format!(
                        "case `{}` decision task `{}`: {reason}",
                        case.name, item.name
                    ));
                }
            }
        }
    }
    refusals
}

/// The service a resolved `executeRef` names: the last segment of the
/// qualified `<Application>.<module>.<Service>`, declared in `module`.
pub(crate) fn find_operation<'a>(
    models: &'a [DddModelGraph],
    service: &str,
    module: &str,
    operation: &str,
) -> Option<(
    &'a DddModelGraph,
    &'a DddServiceNode,
    &'a DddServiceOperation,
)> {
    let name = service.rsplit('.').next().unwrap_or(service);
    models.iter().find_map(|model| {
        model
            .services
            .iter()
            .filter(|svc| svc.name == name && (module.is_empty() || svc.module == module))
            .find_map(|svc| {
                svc.operations
                    .iter()
                    .find(|op| op.name == operation)
                    .map(|op| (model, svc, op))
            })
    })
}

async fn plan_operation(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    body: &BodyRenderContext,
    ddd_models: &[DddModelGraph],
    case: &CaseNode,
    item: &CasePlanItemNode,
) -> Result<Result<OperationBinding, String>, GraphError> {
    let Some(reference) = item.execute_ref.as_ref() else {
        return Ok(Err(format!(
            "`execute {}` carries no resolved operation (`executeRef`) — the compiler did not \
             join the case to a design operation",
            item.execute.as_deref().unwrap_or("?")
        )));
    };
    let Some((model, service, op)) = find_operation(
        ddd_models,
        &reference.service,
        &reference.module,
        &reference.operation,
    ) else {
        return Ok(Err(format!(
            "operation `{}.{}` is not in the ingested design graph",
            reference.service, reference.operation
        )));
    };
    if op.is_protected {
        return Ok(Err(format!(
            "operation `{}.{}` is `protected` — it emits no callable route",
            service.name, op.name
        )));
    }
    let type_suffix = config.defaults.type_suffix.clone();
    let Some(title) = crate::ddd::service_ops::bind_entity(model, op, db, &type_suffix).await
    else {
        return Ok(Err(format!(
            "operation `{}.{}` binds no entity, so it has no generated route to call",
            service.name, op.name
        )));
    };
    let Some(schema) = db.get_schema(&title).await? else {
        return Ok(Err(format!(
            "operation `{}.{}` binds `{title}`, which has no schema",
            service.name, op.name
        )));
    };
    let Some(domain) = schema.domain.clone() else {
        return Ok(Err(format!(
            "operation `{}.{}` binds `{title}`, which belongs to no domain",
            service.name, op.name
        )));
    };
    let routes = match routes_for_entity(db, config, &domain, &title, body).await {
        Ok(routes) => routes,
        Err(reason) => return Ok(Err(reason)),
    };
    let Some(route) = routes
        .iter()
        .find(|route| route.service == service.name && route.op_name == op.name)
    else {
        return Ok(Err(format!(
            "operation `{}.{}` emits no action route on `{title}`",
            service.name, op.name
        )));
    };
    let addressing = match route_addressing(route) {
        RouteAddressing::Item => {
            match record_item(db, &case.case_file, &title, &type_suffix).await {
                Ok(item) => OperationAddressing::Item { record_item: item },
                Err(reason) => {
                    return Ok(Err(format!(
                        "operation `{}.{}` is addressed by a `{title}` record id, but {reason}",
                        service.name, op.name
                    )));
                }
            }
        }
        RouteAddressing::Collection => OperationAddressing::Collection,
        RouteAddressing::Refused(reason) => {
            return Ok(Err(format!(
                "operation `{}.{}` {reason}",
                service.name, op.name
            )));
        }
    };
    let mapped = input_mappings(&case.definition_json, &item.name);
    let params = op
        .params
        .iter()
        .filter_map(|param| {
            if let Some((_, file, field)) = mapped.iter().find(|(name, _, _)| *name == param.name) {
                return Some((param.name.clone(), file.clone(), field.clone()));
            }
            let snake = codegraph_naming::to_snake_case(&param.name);
            case.case_file
                .iter()
                .find(|file| file.name == param.name || file.name == snake)
                .map(|file| (param.name.clone(), file.name.clone(), None))
        })
        .collect();
    let declared_errors = match declared_error_codes(db, &domain, &route.throws).await {
        Ok(errors) => errors,
        Err(reason) => {
            return Ok(Err(format!(
                "operation `{}.{}`: {reason}",
                service.name, op.name
            )));
        }
    };
    Ok(Ok(OperationBinding {
        service: service.name.clone(),
        operation: op.name.clone(),
        domain,
        module: schema.pg_table_name().clone(),
        fn_name: route.fn_name.clone(),
        path_segment: crate::api::api_model::resolve_path_segment_with_config(
            None, &schema, config,
        ),
        snake: route.snake.clone(),
        addressing,
        params,
        declared_errors,
        capabilities: op.capabilities.clone(),
    }))
}

/// `(parameter, case-file item, field)` of a task's lowered `Input`
/// mappings (pherolang#467 `inputs { … }`): a `value.<field>` FEEL
/// transformation reads one field of the item; any other transformation is
/// not representable here and the parameter falls back to name matching.
fn input_mappings(definition_json: &str, item: &str) -> Vec<(String, String, Option<String>)> {
    let Ok(definition) = serde_json::from_str::<serde_json::Value>(definition_json) else {
        return Vec::new();
    };
    let compositions = definition
        .pointer("/plan_model/plan_items")
        .and_then(|items| items.get(item))
        .and_then(|plan_item| plan_item.pointer("/kind/Task/composition"))
        .and_then(serde_json::Value::as_object);
    let mut out = Vec::new();
    for composition in compositions.into_iter().flat_map(|map| map.values()) {
        for mapping in composition
            .get("mappings")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
        {
            if mapping.get("direction").and_then(serde_json::Value::as_str) != Some("Input") {
                continue;
            }
            let (Some(parameter), Some(file)) = (
                mapping.get("parameter").and_then(serde_json::Value::as_str),
                mapping
                    .get("case_file_item")
                    .and_then(serde_json::Value::as_str),
            ) else {
                continue;
            };
            let field = match mapping
                .pointer("/transformation/source")
                .and_then(serde_json::Value::as_str)
            {
                None => None,
                Some(source) => match source.trim().strip_prefix("value.") {
                    Some(field)
                        if !field.is_empty()
                            && field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
                    {
                        Some(field.to_string())
                    }
                    _ => continue,
                },
            };
            out.push((parameter.to_string(), file.to_string(), field));
        }
    }
    out
}

pub(crate) enum RouteAddressing {
    Item,
    Collection,
    Refused(String),
}

/// The route shape the handler template picks (`service_op.tera`): create
/// and collection projection reads are collection-level; a child op, and
/// any op of an entity whose route nests under a parent, needs the parent
/// id(s) the case file does not carry (the `{op}_exec` callable takes
/// `parent_id` and, at depth 2, the grandparent id); a 501 seam would
/// fault on every run, so it is refused rather than wired.
pub(crate) fn route_addressing(route: &ServiceOpRoute) -> RouteAddressing {
    if route.render_facts.nested_child {
        return RouteAddressing::Refused(
            "acts on an entity whose route nests under a parent — its callable needs the \
             parent id(s), which no case-file item supplies (recorded follow-up)"
                .to_string(),
        );
    }
    match &route.execution {
        ExecutionKind::Seam { reason } => RouteAddressing::Refused(format!(
            "has no executable lowering (the route answers 501: {reason}) — a case task \
             bound to it would fault on every run"
        )),
        ExecutionKind::ChildOp { .. } => RouteAddressing::Refused(
            "is an aggregate child operation — its route needs the parent id, which no case-file \
             item supplies (recorded follow-up)"
                .to_string(),
        ),
        ExecutionKind::Create { .. } => RouteAddressing::Collection,
        ExecutionKind::ProjectionRead { plan } if plan.collection => RouteAddressing::Collection,
        ExecutionKind::SqlRead { .. } => RouteAddressing::Collection,
        _ => RouteAddressing::Item,
    }
}

/// The ONE case-file item holding the bound aggregate (its type resolves
/// to `title`).
async fn record_item(
    db: &dyn GraphQuerier,
    case_file: &[CaseFileItemNode],
    title: &str,
    type_suffix: &str,
) -> Result<String, String> {
    let mut matches = Vec::new();
    for file in case_file {
        let resolved =
            crate::ddd::service_ops::schema_title_for_class(db, &file.type_name, type_suffix).await;
        if resolved.as_deref() == Some(title) {
            matches.push(file);
        }
    }
    match matches.as_slice() {
        [only] if only.upper == Some(1) => Ok(only.name.clone()),
        [only] => Err(format!(
            "case-file item `{}` holding it is multi-valued — one task addresses one record",
            only.name
        )),
        [] => Err("no case-file item holds one".to_string()),
        many => Err(format!(
            "{} case-file items hold one ({}) — the record is ambiguous",
            many.len(),
            many.iter()
                .map(|file| file.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// `(envelope code, declared name)` for every `throws` entry: the prelude
/// `NotFound`/`Conflict` map to the generated `AppError` codes; a declared
/// variant maps to its `{Domain}Error::code()` through the ONE error
/// derivation the errors generator uses.
async fn declared_error_codes(
    db: &dyn GraphQuerier,
    domain: &str,
    throws: &[String],
) -> Result<Vec<(String, String)>, String> {
    if throws.is_empty() {
        return Ok(Vec::new());
    }
    let defs = crate::ddd::errors::declared_error_defs(db, domain)
        .await
        .map_err(|error| error.to_string())?;
    let mut codes = Vec::new();
    for name in throws {
        let code = match name.as_str() {
            "NotFound" => "NOT_FOUND".to_string(),
            "Conflict" => "CONFLICT".to_string(),
            other => defs
                .iter()
                .find(|def| def.variant_name == other)
                .map(|def| def.code.clone())
                .ok_or_else(|| {
                    format!("declared `throws {other}` resolves to no generated error variant")
                })?,
        };
        codes.push((code, name.clone()));
    }
    Ok(codes)
}

fn plan_decision(
    model: &CaseModelGraph,
    case: &CaseNode,
    item: &CasePlanItemNode,
    models: &mut Vec<EmbeddedDecisionModel>,
    keys: &mut Vec<String>,
) -> Result<DecisionBinding, String> {
    let invokes = item.invokes.as_deref().unwrap_or("?");
    let Some(reference) = item.invokes_ref.as_ref() else {
        return Err(format!(
            "`invokes {invokes}` carries no resolved decision service (`invokesRef`) — the \
             case was compiled without its `.dmn` model"
        ));
    };
    let Some(key) = item.decision_model.as_deref() else {
        return Err(format!(
            "`invokes {invokes}`: the `.dmn` model `{}` was not gathered with the design",
            reference.contract.as_deref().unwrap_or("?")
        ));
    };
    let Some(node) = model.decision_models.iter().find(|node| node.key == key) else {
        return Err(format!(
            "`invokes {invokes}`: the decision model `{key}` is not embedded"
        ));
    };
    for name in item.decision_inputs.iter().chain(&item.decision_outputs) {
        if !case.case_file.iter().any(|file| &file.name == name) {
            return Err(format!(
                "`invokes {invokes}` maps `{name}`, which is not a case-file item"
            ));
        }
    }
    let index = match keys.iter().position(|known| known == key) {
        Some(index) => index,
        None => {
            keys.push(key.to_string());
            models.push(embed_decision_model(node, models.len()));
            models.len() - 1
        }
    };
    Ok(DecisionBinding {
        service: reference.service.clone(),
        model: index,
        inputs: item.decision_inputs.clone(),
        outputs: item.decision_outputs.clone(),
    })
}

/// One graph decision model as the `n`th embedded model: stem `model_{n}`,
/// its tables de-duplicated by path and renamed `{stem}_table_{i}.md`.
pub fn embed_decision_model(
    node: &codegraph_core::types::CaseDecisionModelNode,
    n: usize,
) -> EmbeddedDecisionModel {
    let stem = format!("model_{n}");
    let mut seen = BTreeSet::new();
    let tables = node
        .tables
        .iter()
        .enumerate()
        .filter(|(_, table)| seen.insert(table.path.clone()))
        .map(|(i, table)| {
            (
                table.path.clone(),
                format!("{stem}_table_{i}.md"),
                table.content.clone(),
            )
        })
        .collect();
    EmbeddedDecisionModel {
        stem,
        model_json: node.model_json.clone(),
        tables,
    }
}

/// The executor module's template.
pub const EXECUTOR_TEMPLATE: &str = "cases/executor.tera";
/// The dispatcher module's template.
pub const DISPATCH_TEMPLATE: &str = "cases/dispatch.tera";
/// The operation-call module's template.
pub const OPERATIONS_TEMPLATE: &str = "cases/operations.tera";
/// The outbox module's template.
pub const OUTBOX_TEMPLATE: &str = "cases/outbox.tera";
/// The decision-model module's template.
pub const DECISIONS_TEMPLATE: &str = "cases/decisions.tera";

/// One rendered executor-plane file: the path under `src/cases/` and its
/// content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutorFile {
    /// The path relative to `src/cases/`.
    pub relative: String,
    /// The file content.
    pub content: String,
}

#[derive(Serialize)]
struct DecisionsContext<'a> {
    models: Vec<DecisionModelContext<'a>>,
    /// The Cloudflare Workflows engine (issue #932): the clock is the
    /// caller's `now` (no system clock on wasm32, and a replay must agree).
    edge: bool,
    /// The `.ddd` op plane (issue #671): the models are additionally keyed
    /// by their `.dmn` path and the module carries the op-facing `apply`.
    /// `None` renders the case module byte-identically.
    design_keys: Option<Vec<String>>,
}

#[derive(Serialize)]
struct DecisionModelContext<'a> {
    stem: &'a str,
    /// `(Rust string literal of the path as written, file name)`.
    tables: Vec<(String, &'a str)>,
}

/// Render the executor plane (`executor.rs`, `dispatch.rs`,
/// `operations.rs`, `outbox.rs`, and — when a decision task is bound —
/// `decisions.rs` plus the embedded models and tables).
pub fn render_executor_plane(
    tera: &tera::Tera,
    plan: &CaseExecutorPlan,
) -> Result<Vec<ExecutorFile>, crate::error::Error> {
    let has_decisions = plan.has_decisions();
    let mut operations: Vec<&OperationBinding> = Vec::new();
    for binding in &plan.bindings {
        if let TaskTarget::Operation(op) = &binding.target
            && !operations
                .iter()
                .any(|known| known.service == op.service && known.operation == op.operation)
        {
            operations.push(op);
        }
    }
    let render = |template: &str, context: &serde_json::Value| {
        crate::output::render_template(tera, template, context)
    };
    let mut files = vec![
        ExecutorFile {
            relative: "executor.rs".to_string(),
            content: render(
                EXECUTOR_TEMPLATE,
                &serde_json::json!({ "bindings": plan.bindings }),
            )?,
        },
        ExecutorFile {
            relative: "dispatch.rs".to_string(),
            content: render(
                DISPATCH_TEMPLATE,
                &serde_json::json!({ "has_decisions": has_decisions }),
            )?,
        },
        ExecutorFile {
            relative: "operations.rs".to_string(),
            content: render(
                OPERATIONS_TEMPLATE,
                &serde_json::json!({ "operations": operations }),
            )?,
        },
        ExecutorFile {
            relative: "outbox.rs".to_string(),
            content: render(OUTBOX_TEMPLATE, &serde_json::json!({}))?,
        },
    ];
    if has_decisions {
        for file in render_decision_files(tera, plan, false)? {
            files.push(file);
        }
    }
    Ok(files)
}

/// The embedded decision models (`decisions.rs` + `decisions/`), relative
/// to the module directory. `edge` renders the Cloudflare Workflows variant
/// (issue #932), whose `evaluate` takes the caller's clock.
pub fn render_decision_files(
    tera: &tera::Tera,
    plan: &CaseExecutorPlan,
    edge: bool,
) -> Result<Vec<ExecutorFile>, crate::error::Error> {
    render_decision_models(tera, &plan.models, edge, None)
}

/// The embedded-decision module over an explicit model slice: the case
/// plane passes its plan's models (`design_keys = None`); the `.ddd` op
/// plane (issue #671) passes one domain's invoked models with their `.dmn`
/// keys, index-aligned.
pub fn render_decision_models(
    tera: &tera::Tera,
    models: &[EmbeddedDecisionModel],
    edge: bool,
    design_keys: Option<&[String]>,
) -> Result<Vec<ExecutorFile>, crate::error::Error> {
    let context = DecisionsContext {
        models: models
            .iter()
            .map(|model| DecisionModelContext {
                stem: &model.stem,
                tables: model
                    .tables
                    .iter()
                    .map(|(path, file, _)| (format!("{path:?}"), file.as_str()))
                    .collect(),
            })
            .collect(),
        edge,
        design_keys: design_keys.map(|keys| keys.iter().map(|key| format!("{key:?}")).collect()),
    };
    let mut files = vec![ExecutorFile {
        relative: "decisions.rs".to_string(),
        content: crate::output::render_template(tera, DECISIONS_TEMPLATE, &context)?,
    }];
    for model in models {
        files.push(ExecutorFile {
            relative: format!("decisions/{}.dmn.json", model.stem),
            content: format!("{}\n", model.model_json),
        });
        for (_, file, content) in &model.tables {
            files.push(ExecutorFile {
                relative: format!("decisions/{file}"),
                content: content.clone(),
            });
        }
    }
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tera() -> tera::Tera {
        crate::template_engine::create_tera_with_overrides(&[]).unwrap()
    }

    fn file<'a>(files: &'a [ExecutorFile], name: &str) -> &'a str {
        files
            .iter()
            .find(|file| file.relative == name)
            .map(|file| file.content.as_str())
            .unwrap_or_else(|| panic!("no rendered {name}"))
    }

    /// A case with no bound task still renders a compilable plane: an empty
    /// binding table, an operation seam that refuses every call, and a
    /// dispatcher whose decision arm faults (no `decisions` module).
    #[test]
    fn an_empty_plan_renders_the_inert_plane() {
        let files = render_executor_plane(&tera(), &CaseExecutorPlan::default()).unwrap();
        let names: Vec<&str> = files.iter().map(|file| file.relative.as_str()).collect();
        assert_eq!(
            names,
            ["executor.rs", "dispatch.rs", "operations.rs", "outbox.rs"]
        );
        assert!(
            file(&files, "executor.rs")
                .contains("pub const TASK_BINDINGS: &[TaskBinding] = &[\n];")
        );
        let operations = file(&files, "operations.rs");
        // The inert plane emits nothing it would not use (no lint allow).
        assert!(!operations.contains("#![allow"));
        assert!(!operations.contains("fn session("));
        assert!(!operations.contains("match (target.service, target.operation)"));
        let dispatch = file(&files, "dispatch.rs");
        assert!(dispatch.contains("DecisionUnavailable"));
        assert!(!dispatch.contains("super::decisions::evaluate"));
    }

    /// A decision binding embeds its model and tables, with the table path
    /// as an escaped Rust string literal.
    #[test]
    fn a_decision_binding_embeds_its_model_and_tables() {
        let plan = CaseExecutorPlan {
            bindings: vec![TaskBinding {
                case: "Desk".to_string(),
                item: "Assess".to_string(),
                reference: "Decisions.Assess".to_string(),
                target: TaskTarget::Decision(DecisionBinding {
                    service: "Assess".to_string(),
                    model: 0,
                    inputs: vec!["amount".to_string()],
                    outputs: vec!["verdict".to_string()],
                }),
            }],
            models: vec![EmbeddedDecisionModel {
                stem: "model_0".to_string(),
                model_json: "{}".to_string(),
                tables: vec![(
                    r#"./tables/a "b".md"#.to_string(),
                    "model_0_table_0.md".to_string(),
                    "| U |".to_string(),
                )],
            }],
            refusals: Vec::new(),
        };
        let files = render_executor_plane(&tera(), &plan).unwrap();
        let decisions = file(&files, "decisions.rs");
        assert!(
            decisions.contains(
                r#"tables: &[("./tables/a \"b\".md", include_str!("decisions/model_0_table_0.md"))]"#
            ),
            "{decisions}"
        );
        assert_eq!(file(&files, "decisions/model_0.dmn.json"), "{}\n");
        assert_eq!(file(&files, "decisions/model_0_table_0.md"), "| U |");
        assert!(file(&files, "executor.rs").contains(r#"outputs: &["verdict"],"#));
    }

    /// Doctor parity (issue #934): the graph-free decision refusals are the
    /// run path's own, text included.
    #[tokio::test]
    async fn decision_refusals_match_the_run_path() {
        use codegraph_core::traits::GraphIngestor;
        let item = CasePlanItemNode {
            name: "AssessAuthority".to_string(),
            kind: "decision".to_string(),
            performer: None,
            execute: None,
            execute_ref: None,
            invokes: Some("RefundAuthority.Assess".to_string()),
            invokes_ref: None,
            decision_inputs: Vec::new(),
            decision_outputs: Vec::new(),
            decision_model: None,
            requires: None,
            requires_ref: None,
            emits: Vec::new(),
            entry: Vec::new(),
            exit: Vec::new(),
            children: Vec::new(),
            required: false,
        };
        let model = CaseModelGraph {
            source_path: "desk.ddd".to_string(),
            cases: vec![CaseNode {
                name: "Desk".to_string(),
                module: "desk".to_string(),
                source: "desk.cmmn".to_string(),
                design_imports: Vec::new(),
                description: None,
                version: None,
                requires: None,
                requires_ref: None,
                emits: Vec::new(),
                emission_json: None,
                subscriptions: Vec::new(),
                definition_json: "{}".to_string(),
                definition_hash: "0".to_string(),
                case_def_json: String::new(),
                roles: Vec::new(),
                case_file: Vec::new(),
                plan_items: vec![item],
                listeners: vec![],
                ordinal: 0,
            }],
            decision_models: Vec::new(),
            cedar_policies: Vec::new(),
            cedar_refusal: None,
        };
        let doctor = case_decision_refusals(std::slice::from_ref(&model));
        assert_eq!(doctor.len(), 1, "{doctor:?}");
        assert!(doctor[0].starts_with("case `Desk` decision task `AssessAuthority`: "));
        let engine = codegraph_core::mock::MockEngine::builder().build();
        engine.ingest_case_model(&model).await.unwrap();
        let config: DomainConfig = toml::from_str(
            "[domains.desk]\nlabel = \"Desk\"\nschema_dir = \"desk\"\npostgres_schema = \"desk\"\n",
        )
        .unwrap();
        let run = plan_case_executors(&engine, &config, &BodyRenderContext::default())
            .await
            .unwrap();
        assert_eq!(run.refusals, doctor);
    }
}
