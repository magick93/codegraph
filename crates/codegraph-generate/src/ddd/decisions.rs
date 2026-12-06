//! Design decisions (issue #671): a `.ddd` service op that `invokes` a
//! `.dmn` decision service evaluates it in the generated handler.
//!
//! The ingest compiles every `.dmn` a design imports (rule 17 resolves each
//! op's `invokes` against it) and stores the compiled models on the
//! application node; each op carries its resolved `decision_refs`. This
//! module turns those into:
//!
//! - per domain, `src/domain/<domain>/decisions.rs` plus `decisions/` — the
//!   models that domain's ops invoke, embedded through the same template and
//!   `phero_backend_dmn::DecisionEngine` runtime the CMMN case plane uses
//!   (issue #875), keyed by the `.dmn` path;
//! - per op, the [`DecisionCall`]s its update arm splices in right after the
//!   patch accumulator: the service is evaluated over the loaded record with
//!   the request body laid over it, and its outputs merge into the patch, so
//!   they ride the DTO decode, the design invariants and the save.
//!
//! The DMN ↔ entity mapping is by name (the convention #875 uses for case
//! files): a DMN input or output matches the entity field of the same name,
//! compared in snake_case. Every service input must match a field (a
//! generation error otherwise); outputs with no field are dropped, but an
//! invoke whose outputs all miss is an error — its result would be
//! discarded. Only the update (`save`) arm lowers decisions; any other
//! execution kind is a named generation error, never a silent skip.
//!
//! History inputs: a DMN input that matches no field binds to the
//! hand-owned (`implementation = "manual"`) Rune function of the same name
//! in the op's domain, whose own parameters bind to entity fields by name.
//! The handler awaits it through the domain's `functions::provide`
//! registration before evaluating — the way a compliance rule reads an
//! aggregate such as 12-month gross earnings (`FunctionContext` gives the
//! function its data access). A `.dmn` cannot call a function itself: FEEL
//! is stored, not resolved.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DddModelGraph, DddServiceOperation};
use codegraph_naming::to_snake_case;

use crate::DtoKeyCasing;
use crate::ProjectConfig;
use crate::ddd::service_ops::{FieldInfo, dto_wire_key};
use crate::traits::GeneratedFile;

/// One `invokes` entry of an op, resolved for rendering.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DecisionCall {
    /// The `.dmn` path the design imports (the embedded model's key).
    pub key: String,
    /// The decision service name.
    pub service: String,
    /// `(DMN input name, wire key)` in service declaration order.
    pub inputs: Vec<(String, String)>,
    /// `(decision, output, wire key)` for every output with a field.
    pub outputs: Vec<(String, String, String)>,
    /// The service exposes exactly one decision (its value is returned
    /// unwrapped).
    pub sole_decision: bool,
    /// Inputs a manual function supplies, awaited before the evaluation.
    pub providers: Vec<InputProvider>,
}

/// A DMN input supplied by a hand-owned Rune function (history inputs).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InputProvider {
    /// The DMN input name (also its decision-context key).
    pub input: String,
    /// The modeled function name.
    pub function: String,
    /// The generated Rust method name on `ManualImpls`.
    pub fn_name: String,
    /// `(parameter, wire key, Rust type)`, bound from the record by name.
    pub args: Vec<(String, String, String)>,
    /// `Some` when a DD10 checked-SQL read model supplies the input instead
    /// of a manual function (issue #980): `fn_name` is then the entity's
    /// query-plane method, and this names the returned DTO's one member.
    pub sql_member: Option<String>,
}

/// A manual-bound function of the op's domain a DMN input may bind to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ManualFn {
    pub name: String,
    pub fn_name: String,
    /// `(parameter, Rust type)` in declaration order.
    pub args: Vec<(String, String)>,
}

/// The domain's `implementation = "manual"` functions (graph order). The
/// graph is read only when some op of `models` invokes a decision service.
pub(crate) async fn manual_functions(
    db: &dyn GraphQuerier,
    config: &codegraph_config::DomainConfig,
    domain: &str,
    models: &[DddModelGraph],
) -> Result<Vec<ManualFn>, String> {
    let invokes = models
        .iter()
        .flat_map(|m| &m.services)
        .any(|s| s.operations.iter().any(|o| !o.decision_refs.is_empty()));
    if !invokes {
        return Ok(Vec::new());
    }
    let functions = db.list_functions().await.map_err(|e| e.to_string())?;
    Ok(functions
        .into_iter()
        .filter(|f| f.domain.as_deref() == Some(domain))
        .filter(|f| {
            config.functions.get(&f.name).is_some_and(|b| {
                b.implementation == codegraph_config::FunctionImplementation::Manual
            })
        })
        .map(|f| ManualFn {
            fn_name: codegraph_naming::escape_rust_keyword(&to_snake_case(&f.name)),
            args: f
                .inputs
                .iter()
                .map(|i| {
                    let ty = crate::ddd::functions::builtin_rust_type(&i.type_ref)
                        .map_or_else(|| i.type_ref.clone(), str::to_string);
                    (
                        codegraph_naming::escape_rust_keyword(&to_snake_case(&i.name)),
                        ty,
                    )
                })
                .collect(),
            name: f.name,
        })
        .collect())
}

/// Bind an unmatched DMN input to the same-named manual function: every
/// parameter must match an entity field.
fn provider_for(
    op: &str,
    service: &str,
    input: &str,
    entity: &str,
    fields: &HashMap<String, FieldInfo>,
    functions: &[ManualFn],
    casing: DtoKeyCasing,
) -> Result<Option<InputProvider>, String> {
    let Some(function) = functions
        .iter()
        .find(|f| to_snake_case(&f.name) == to_snake_case(input))
    else {
        return Ok(None);
    };
    let mut args = Vec::new();
    for (param, ty) in &function.args {
        let Some(field) = field_for(fields, param) else {
            return Err(format!(
                "op `{op}` invokes `{service}`: its input `{input}` binds to the manual function \
                 `{}`, whose parameter `{param}` matches no field of `{entity}` — function \
                 parameters bind to entity fields by name (#671)",
                function.name
            ));
        };
        args.push((
            param.clone(),
            dto_wire_key(&field.rust_name, casing),
            ty.clone(),
        ));
    }
    Ok(Some(InputProvider {
        input: input.to_string(),
        function: function.name.clone(),
        fn_name: function.fn_name.clone(),
        args,
        sql_member: None,
    }))
}

/// Bind an unmatched DMN input to the same-named DD10 checked-SQL read
/// model of the entity's repository (issue #980): one row of a DTO with one
/// scalar member, every parameter bound to an entity field by name. The
/// whole history path then stays model-only and schema-checked — no
/// hand-written function body.
fn sql_provider_for(
    op: &str,
    service: &str,
    input: &str,
    entity: &str,
    model: &DddModelGraph,
    fields: &HashMap<String, FieldInfo>,
    casing: DtoKeyCasing,
) -> Result<Option<InputProvider>, String> {
    let Some(class) = model
        .designs
        .iter()
        .find(|d| d.resolved_title.as_deref() == Some(entity))
        .map(|d| d.class.as_str())
    else {
        return Ok(None);
    };
    let Some((repo, repo_op)) = model
        .repositories
        .iter()
        .filter(|r| r.design_class == class)
        .flat_map(|r| r.operations.iter().map(move |o| (r, o)))
        .find(|(_, o)| o.sql_json.is_some() && to_snake_case(&o.name) == to_snake_case(input))
    else {
        return Ok(None);
    };
    let label = format!("{}.{}", repo.name, repo_op.name);
    let refuse = |why: String| {
        format!(
            "op `{op}` invokes `{service}`: its input `{input}` binds to the checked SQL read \
             model `{label}`, but {why} (#980)"
        )
    };
    let shapes: HashMap<String, codegraph_core::types::DddDtoShapeNode> = model
        .dto_shapes
        .iter()
        .map(|shape| (shape.name.clone(), shape.clone()))
        .collect();
    let finder = crate::ddd::repository_sql::lower_sql_op(repo_op, &repo.name, entity, &shapes)
        .map_err(|e| refuse(format!("it does not lower ({e})")))?;
    if finder.returns_many {
        return Err(refuse(
            "it returns many rows — a decision input takes one value, so declare a \
             single-row return"
                .to_string(),
        ));
    }
    let Some(plan) = finder.sql.as_ref() else {
        return Err(refuse("it carries no SQL plan".to_string()));
    };
    let [column] = plan.columns.as_slice() else {
        return Err(refuse(format!(
            "its DTO `{}` has {} members — a decision input takes one scalar member",
            plan.dto,
            plan.columns.len()
        )));
    };
    let mut args = Vec::new();
    for (authored, lowered) in repo_op.params.iter().zip(&finder.params) {
        let Some(field) = field_for(fields, &authored.name) else {
            return Err(refuse(format!(
                "its parameter `{}` matches no field of `{entity}` — read-model parameters \
                 bind to entity fields by name",
                authored.name
            )));
        };
        args.push((
            authored.name.clone(),
            dto_wire_key(&field.rust_name, casing),
            lowered.rust_type.clone(),
        ));
    }
    Ok(Some(InputProvider {
        input: input.to_string(),
        function: label,
        fn_name: finder.method_name.clone(),
        args,
        sql_member: Some(column.field.clone()),
    }))
}

fn field_for<'a>(fields: &'a HashMap<String, FieldInfo>, name: &str) -> Option<&'a FieldInfo> {
    fields
        .get(name)
        .or_else(|| fields.get(&to_snake_case(name)))
}

/// Resolve an op's `decision_refs` against the stored models and the bound
/// entity's fields. Empty when the op invokes nothing.
pub(crate) fn decision_calls_for(
    op: &DddServiceOperation,
    model: &DddModelGraph,
    entity: &str,
    fields: &HashMap<String, FieldInfo>,
    functions: &[ManualFn],
    casing: DtoKeyCasing,
    output_members: &[String],
) -> Result<Vec<DecisionCall>, String> {
    let mut calls = Vec::new();
    for reference in &op.decision_refs {
        let service_name = &reference.service;
        let Some(key) = reference.contract.as_deref() else {
            return Err(format!(
                "op `{}` invokes `{service_name}`, which resolved to no `.dmn` model — \
                 import the `.dmn` that declares it in the design",
                op.name
            ));
        };
        let Some(node) = model
            .application
            .decision_models
            .iter()
            .find(|node| node.key == key)
        else {
            return Err(format!(
                "op `{}` invokes `{service_name}`: the decision model `{key}` is not in the graph",
                op.name
            ));
        };
        let dmn = phero_ir::dmn::DmnModel::from_json(&node.model_json)
            .map_err(|e| format!("decision model `{key}` is not a valid artifact: {e}"))?;
        let Some(service) = dmn.services.iter().find(|s| &s.name == service_name) else {
            return Err(format!(
                "op `{}` invokes `{service_name}`, which `{key}` does not declare",
                op.name
            ));
        };
        let mut inputs = Vec::new();
        let mut providers = Vec::new();
        for input in &service.inputs {
            if let Some(field) = field_for(fields, input) {
                inputs.push((input.clone(), dto_wire_key(&field.rust_name, casing)));
                continue;
            }
            // A checked SQL read model of the same name (issue #980) wins
            // over a manual function: it is model-only and schema-checked.
            if let Some(provider) =
                sql_provider_for(&op.name, service_name, input, entity, model, fields, casing)?
            {
                inputs.push((input.clone(), input.clone()));
                providers.push(provider);
                continue;
            }
            match provider_for(
                &op.name,
                service_name,
                input,
                entity,
                fields,
                functions,
                casing,
            )? {
                Some(provider) => {
                    // The provider's result rides the context under the
                    // DMN input's own name.
                    inputs.push((input.clone(), input.clone()));
                    providers.push(provider);
                }
                None => {
                    return Err(format!(
                        "op `{}` invokes `{service_name}` (`{key}`): its input `{input}` matches \
                         no field of `{entity}`, no checked SQL read model of its repository \
                         and no manual function of its domain — DMN inputs bind to entity \
                         fields, to a single-row checked SQL read model (#980), or to a \
                         hand-owned Rune function, by name (#671)",
                        op.name
                    ));
                }
            }
        }
        let mut outputs = Vec::new();
        for decision_name in &service.outputs {
            let decision = dmn.decisions.iter().find(|d| &d.name == decision_name);
            let names: Vec<String> = match decision {
                Some(d) if d.outputs.len() > 1 => {
                    d.outputs.iter().map(|o| o.name.clone()).collect()
                }
                // An unnamed `output T;` compiles to an empty name: the
                // value is the decision's own.
                Some(d) => vec![
                    d.outputs
                        .first()
                        .map(|o| o.name.clone())
                        .filter(|name| !name.is_empty())
                        .unwrap_or_else(|| decision_name.clone()),
                ],
                None => vec![decision_name.clone()],
            };
            let single = names.len() == 1;
            for output in names {
                // A single output may bind the decision's own name; a
                // compound decision's members bind their own names only.
                let field = field_for(fields, &output)
                    .or_else(|| single.then(|| field_for(fields, decision_name)).flatten());
                if let Some(field) = field {
                    outputs.push((
                        decision_name.clone(),
                        output.clone(),
                        dto_wire_key(&field.rust_name, casing),
                    ));
                    continue;
                }
                // An evaluation (issue #980) also binds the returned DTO's
                // members by name.
                let member = |name: &str| {
                    output_members
                        .iter()
                        .find(|m| to_snake_case(m) == to_snake_case(name))
                };
                if let Some(member) =
                    member(&output).or_else(|| single.then(|| member(decision_name)).flatten())
                {
                    outputs.push((
                        decision_name.clone(),
                        output.clone(),
                        dto_wire_key(&to_snake_case(member), casing),
                    ));
                }
            }
        }
        if outputs.is_empty() {
            return Err(format!(
                "op `{}` invokes `{service_name}` (`{key}`): none of its outputs ({}) matches a \
                 field of `{entity}`, so its result would be discarded (#671)",
                op.name,
                service.outputs.join(", ")
            ));
        }
        calls.push(DecisionCall {
            key: key.to_string(),
            service: service_name.clone(),
            inputs,
            outputs,
            sole_decision: service.outputs.len() == 1,
            providers,
        });
    }
    Ok(calls)
}

/// An op's resolved decision calls, checked against its route shape
/// ([`decision_calls_for`] then [`check_route`]) — the routes plane's one
/// call.
#[allow(clippy::too_many_arguments)]
pub(crate) fn route_decision_calls(
    op: &DddServiceOperation,
    model: &DddModelGraph,
    service: &str,
    entity: &str,
    fields: &HashMap<String, FieldInfo>,
    functions: &[ManualFn],
    casing: DtoKeyCasing,
    execution: &crate::ddd::service_ops::ExecutionKind,
    record_load: bool,
) -> Result<Vec<DecisionCall>, String> {
    let output_members: &[String] = match execution {
        crate::ddd::service_ops::ExecutionKind::Evaluate { plan } => &plan.members,
        _ => &[],
    };
    let calls = decision_calls_for(op, model, entity, fields, functions, casing, output_members)?;
    check_route(service, &op.name, entity, &calls, execution, record_load)?;
    Ok(calls)
}

/// The route-level refusals (issue #671): only the update (`save`) arm
/// lowers decisions, and it needs the loaded record to evaluate over. Any
/// other shape is refused by name rather than drop a rule silently.
pub(crate) fn check_route(
    service: &str,
    op: &str,
    entity: &str,
    calls: &[DecisionCall],
    execution: &crate::ddd::service_ops::ExecutionKind,
    record_load: bool,
) -> Result<(), String> {
    use crate::ddd::service_ops::ExecutionKind;
    if calls.is_empty() {
        return Ok(());
    }
    let kind = match execution {
        ExecutionKind::Update { .. } | ExecutionKind::Evaluate { .. } => None,
        ExecutionKind::Delete => Some("delete"),
        ExecutionKind::Read => Some("read"),
        ExecutionKind::Create { .. } => Some("create"),
        ExecutionKind::Body { .. } => Some("statement-body"),
        ExecutionKind::ChildOp { .. } => Some("child-op"),
        #[allow(unreachable_patterns)]
        _ => Some("non-update"),
    };
    if let Some(kind) = kind {
        return Err(format!(
            "service op `{service}.{op}` invokes {} but lowers as a {kind} route; decision \
             invocation is supported on `save` (update) ops (#671) and on abstract ops \
             returning an output DTO, which evaluate without writing (#980)",
            calls
                .iter()
                .map(|call| format!("`{}`", call.service))
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    if !record_load {
        return Err(format!(
            "service op `{service}.{op}` invokes a decision service, but `{entity}` exposes no \
             `read`, so the route loads no record to evaluate it over (#671)"
        ));
    }
    Ok(())
}

/// The update arm's decision splice: one `apply` per call, glued after the
/// patch accumulator. Empty for an op that invokes nothing.
pub(crate) fn render_decision_block(domain: &str, table: &str, calls: &[DecisionCall]) -> String {
    if calls.is_empty() {
        return String::new();
    }
    let mut block = String::from(concat!(
        "    // Design decisions (issue #671): each invoked `.dmn` service is\n",
        "    // evaluated over the loaded record with the body laid over it; its\n",
        "    // outputs join the patch (DTO decode, invariants and save follow).\n",
        "    {\n",
        "        let mut decision_context = serde_json::to_value(&response).unwrap_or_default();\n",
        "        if let (Some(context), Some(patch)) = (decision_context.as_object_mut(), value.as_object()) {\n",
        "            for (key, item) in patch {\n",
        "                context.insert(key.clone(), item.clone());\n",
        "            }\n",
        "        }\n",
    ));
    for call in calls {
        for provider in &call.providers {
            block.push_str(&if provider.sql_member.is_some() {
                render_sql_provider(domain, table, provider)
            } else {
                render_provider(domain, provider)
            });
        }
        let inputs = call
            .inputs
            .iter()
            .map(|(name, wire)| format!("({name:?}, {wire:?})"))
            .collect::<Vec<_>>()
            .join(", ");
        let outputs = call
            .outputs
            .iter()
            .map(|(decision, output, wire)| format!("({decision:?}, {output:?}, {wire:?})"))
            .collect::<Vec<_>>()
            .join(", ");
        block.push_str(&format!(
            concat!(
                "        crate::domain::{domain}::decisions::apply(\n",
                "            &mut value,\n",
                "            &decision_context,\n",
                "            {key:?},\n",
                "            {service:?},\n",
                "            &[{inputs}],\n",
                "            &[{outputs}],\n",
                "            {sole},\n",
                "        )\n",
                "        .map_err(|message| AppError {{\n",
                "            status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,\n",
                "            code: \"DECISION_FAILED\",\n",
                "            message,\n",
                "            details: None,\n",
                "            correlation_id: Some(correlation_id),\n",
                "        }})?;\n",
            ),
            domain = domain,
            key = call.key,
            service = call.service,
            inputs = inputs,
            outputs = outputs,
            sole = call.sole_decision,
        ));
    }
    block.push_str("    }\n");
    block
}

/// One awaited manual-function call: its parameters decode from the
/// decision context, its result joins the context under the DMN input's
/// name. A failure is a 422 naming the function.
/// One awaited checked-SQL read (issue #980): its parameters decode from
/// the decision context, the entity's query plane runs the read model
/// inside the request's RLS session, and the returned row's one member
/// joins the context under the DMN input's name (`null` for no row). A
/// failure is a 422 naming the read model.
fn render_sql_provider(domain: &str, table: &str, provider: &InputProvider) -> String {
    let member = provider.sql_member.as_deref().unwrap_or_default();
    let fail = |what: &str| {
        format!(
            concat!(
                ".map_err(|e| AppError {{\n",
                "                status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,\n",
                "                code: \"DECISION_INPUT_FAILED\",\n",
                "                message: format!(\"{what}: {{e}}\"),\n",
                "                details: None,\n",
                "                correlation_id: Some(correlation_id),\n",
                "            }})?"
            ),
            what = what,
        )
    };
    let mut out = format!(
        concat!(
            "        // `{input}`: supplied by the checked SQL read model `{function}` (issue #980).\n",
            "        {{\n",
        ),
        input = provider.input,
        function = provider.function,
    );
    let mut args = Vec::new();
    for (index, (param, wire, ty)) in provider.args.iter().enumerate() {
        let local = format!("arg_{index}");
        out.push_str(&format!(
            "            let {local}: {ty} = serde_json::from_value(decision_context.get({wire:?}).cloned().unwrap_or_default()){};\n",
            fail(&format!("read model `{}` parameter `{param}`", provider.function)),
        ));
        args.push(local);
    }
    let call_args = args
        .into_iter()
        .chain(
            [
                "api_key_info.api_key_id",
                "api_key_info.organization_id",
                "api_key_info.user_id",
                "api_key_info.role.clone()",
            ]
            .map(str::to_string),
        )
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "            let row = state.{domain}_{table}_queries.{fn_name}({call_args}).await{};\n",
        fail(&format!("read model `{}`", provider.function)),
        fn_name = provider.fn_name,
    ));
    out.push_str(&format!(
        concat!(
            "            let supplied = row.map(|row| row.{member});\n",
            "            if let Some(context) = decision_context.as_object_mut() {{\n",
            "                context.insert({input:?}.to_string(), serde_json::to_value(supplied).unwrap_or_default());\n",
            "            }}\n",
            "        }}\n",
        ),
        member = member,
        input = provider.input,
    ));
    out
}

fn render_provider(domain: &str, provider: &InputProvider) -> String {
    let mut out = format!(
        concat!(
            "        // `{input}`: supplied by the hand-owned function `{function}`.\n",
            "        {{\n",
            "            let provider = crate::domain::{domain}::functions::provide::manual_impls();\n",
            "            let ctx = crate::domain::{domain}::functions::FunctionContext::from_request(&state, &api_key_info);\n",
        ),
        input = provider.input,
        function = provider.function,
        domain = domain,
    );
    let fail = |what: &str| {
        format!(
            concat!(
                ".map_err(|e| AppError {{\n",
                "                status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,\n",
                "                code: \"DECISION_INPUT_FAILED\",\n",
                "                message: format!(\"{what}: {{e}}\"),\n",
                "                details: None,\n",
                "                correlation_id: Some(correlation_id),\n",
                "            }})?"
            ),
            what = what,
        )
    };
    let mut args = Vec::new();
    for (index, (param, wire, ty)) in provider.args.iter().enumerate() {
        let local = format!("arg_{index}");
        out.push_str(&format!(
            "            let {local}: {ty} = serde_json::from_value(decision_context.get({wire:?}).cloned().unwrap_or_default()){};\n",
            fail(&format!("function `{}` parameter `{param}`", provider.function)),
        ));
        args.push(local);
    }
    let call_args = std::iter::once("&ctx".to_string())
        .chain(args)
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "            let supplied = provider.{fn_name}({call_args}).await{};\n",
        fail(&format!("function `{}`", provider.function)),
        fn_name = provider.fn_name,
    ));
    out.push_str(&format!(
        concat!(
            "            if let Some(context) = decision_context.as_object_mut() {{\n",
            "                context.insert({input:?}.to_string(), serde_json::to_value(supplied).unwrap_or_default());\n",
            "            }}\n",
            "        }}\n",
        ),
        input = provider.input,
    ));
    out
}

/// The `.dmn` keys the ops bound to `entity_titles` invoke, in graph order
/// (model, service, op, `invokes` entry), de-duplicated.
pub(crate) async fn domain_decision_keys(
    db: &dyn GraphQuerier,
    models: &[DddModelGraph],
    entity_titles: &[String],
    type_suffix: &str,
) -> Vec<(String, codegraph_core::types::CaseDecisionModelNode)> {
    let mut seen = BTreeSet::new();
    let mut keys = Vec::new();
    for model in models {
        for service in &model.services {
            for op in &service.operations {
                if op.is_protected || op.decision_refs.is_empty() {
                    continue;
                }
                let Some(bound) =
                    crate::ddd::service_ops::bind_entity(model, op, db, type_suffix).await
                else {
                    continue;
                };
                if !entity_titles.contains(&bound) {
                    continue;
                }
                for reference in &op.decision_refs {
                    let Some(key) = reference.contract.as_deref() else {
                        continue;
                    };
                    if !seen.insert(key.to_string()) {
                        continue;
                    }
                    if let Some(node) = model
                        .application
                        .decision_models
                        .iter()
                        .find(|node| node.key == key)
                    {
                        keys.push((key.to_string(), node.clone()));
                    }
                }
            }
        }
    }
    keys
}

/// The domain's decisions module (`decisions.rs` + `decisions/`) under
/// `module_dir` (`src/domain/<domain>/`). With no invoked model the stale
/// module, if any, is removed and nothing is emitted.
pub(crate) async fn domain_decision_files(
    db: &dyn GraphQuerier,
    entity_titles: &[String],
    type_suffix: &str,
    tera: &tera::Tera,
    _project: &ProjectConfig,
    module_dir: &Path,
) -> crate::error::Result<Vec<GeneratedFile>> {
    let models = db.get_ddd_models().await?;
    let keyed = if models
        .iter()
        .any(|m| !m.application.decision_models.is_empty())
    {
        domain_decision_keys(db, &models, entity_titles, type_suffix).await
    } else {
        Vec::new()
    };
    let stale_dir = module_dir.join("decisions");
    if stale_dir.is_dir() {
        let _ = std::fs::remove_dir_all(&stale_dir);
    }
    if keyed.is_empty() {
        let stale_file = module_dir.join("decisions.rs");
        if stale_file.is_file() {
            let _ = std::fs::remove_file(&stale_file);
        }
        return Ok(Vec::new());
    }
    let embedded: Vec<_> = keyed
        .iter()
        .enumerate()
        .map(|(n, (_, node))| crate::cases::executor::embed_decision_model(node, n))
        .collect();
    let keys: Vec<String> = keyed.iter().map(|(key, _)| key.clone()).collect();
    let files =
        crate::cases::executor::render_decision_models(tera, &embedded, false, Some(&keys))?;
    Ok(files
        .into_iter()
        .map(|file| GeneratedFile {
            path: module_dir.join(&file.relative),
            content: file.content,
        })
        .collect())
}

/// Whether any `.ddd` op of the graph invokes a decision service — the
/// scaffold's `phero-ir`/`phero-backend-dmn` dependency gate.
pub async fn graph_has_ddd_decisions(db: &dyn GraphQuerier) -> bool {
    db.get_ddd_models().await.is_ok_and(|models| {
        models.iter().any(|m| {
            m.services
                .iter()
                .any(|s| s.operations.iter().any(|op| !op.decision_refs.is_empty()))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{CaseDecisionModelNode, DddDecisionRef};

    /// `Tier` (compound: tier + discount) and `Flag` (single output) over
    /// one `cents` input, behind two services.
    fn model_json() -> String {
        let prim = |p: &str| serde_json::json!({ "type": "primitive", "value": p });
        serde_json::json!({
            "formatVersion": phero_ir::dmn::DMN_MODEL_FORMAT_VERSION,
            "name": "Pricing",
            "inputs": [{ "name": "cents", "typeRef": prim("int") }],
            "decisions": [
                {
                    "name": "Tier",
                    "outputs": [
                        { "name": "tier", "typeRef": prim("string") },
                        { "name": "discount", "typeRef": prim("int") }
                    ]
                },
                { "name": "Flag", "outputs": [{ "name": "Flag", "typeRef": prim("boolean") }] }
            ],
            "services": [
                { "name": "PriceTier", "inputs": ["cents"], "outputs": ["Tier"] },
                { "name": "Both", "inputs": ["cents"], "outputs": ["Tier", "Flag"] }
            ]
        })
        .to_string()
    }

    fn graph() -> DddModelGraph {
        DddModelGraph {
            source_path: "shop.ddd".to_string(),
            application: codegraph_core::types::DddApplicationNode {
                name: "Shop".to_string(),
                base: None,
                source_path: "shop.ddd".to_string(),
                errors: Vec::new(),
                decision_models: vec![CaseDecisionModelNode {
                    key: "rules/pricing.dmn".to_string(),
                    model_json: model_json(),
                    tables: Vec::new(),
                }],
            },
            modules: Vec::new(),
            designs: Vec::new(),
            repositories: Vec::new(),
            services: Vec::new(),
            searches: Vec::new(),
            dto_shapes: Vec::new(),
        }
    }

    fn bare_op(decision_refs: Vec<DddDecisionRef>) -> DddServiceOperation {
        DddServiceOperation {
            name: "reprice".to_string(),
            return_type: None,
            return_multiplicity: None,
            params: Vec::new(),
            delegation_target: Some("ProductRepository".to_string()),
            delegation_operation: Some("save".to_string()),
            capabilities: Vec::new(),
            is_protected: false,
            condition: None,
            emits: Vec::new(),
            invokes: Vec::new(),
            decision_refs,
            throws: Vec::new(),
            bodies: Default::default(),
            body_receiver: None,
            transition: None,
            child_scope: None,
            condition_paths: Vec::new(),
            ordinal: 0,
        }
    }

    fn op(service: &str, contract: Option<&str>) -> DddServiceOperation {
        bare_op(vec![DddDecisionRef {
            service: service.to_string(),
            contract: contract.map(str::to_string),
            version: None,
        }])
    }

    fn fields(names: &[&str]) -> HashMap<String, FieldInfo> {
        names
            .iter()
            .map(|name| {
                (
                    (*name).to_string(),
                    FieldInfo {
                        rust_name: to_snake_case(name),
                        kind: crate::ddd::service_ops::FieldKind::String,
                        optional: false,
                    },
                )
            })
            .collect()
    }

    #[test]
    fn a_compound_decision_maps_each_output_to_its_field() {
        let calls = decision_calls_for(
            &op("PriceTier", Some("rules/pricing.dmn")),
            &graph(),
            "Product",
            &fields(&["cents", "tier", "discount"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap();
        assert_eq!(
            calls,
            vec![DecisionCall {
                key: "rules/pricing.dmn".to_string(),
                service: "PriceTier".to_string(),
                inputs: vec![("cents".to_string(), "cents".to_string())],
                outputs: vec![
                    ("Tier".into(), "tier".into(), "tier".into()),
                    ("Tier".into(), "discount".into(), "discount".into()),
                ],
                sole_decision: true,
                providers: Vec::new(),
            }]
        );
    }

    #[test]
    fn camel_casing_and_unmatched_outputs() {
        let calls = decision_calls_for(
            &op("Both", Some("rules/pricing.dmn")),
            &graph(),
            "Product",
            &fields(&["cents", "flag", "tier"]),
            &[],
            DtoKeyCasing::Camel,
            &[],
        )
        .unwrap();
        // `discount` has no field and is dropped; the single-output `Flag`
        // binds its own name.
        assert_eq!(
            calls[0].outputs,
            vec![
                ("Tier".into(), "tier".into(), "tier".into()),
                ("Flag".into(), "Flag".into(), "flag".into()),
            ]
        );
        assert!(!calls[0].sole_decision);
    }

    #[test]
    fn an_unmatched_input_is_a_named_error() {
        let err = decision_calls_for(
            &op("PriceTier", Some("rules/pricing.dmn")),
            &graph(),
            "Product",
            &fields(&["tier"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap_err();
        assert!(
            err.contains("input `cents`") && err.contains("Product"),
            "{err}"
        );
    }

    #[test]
    fn all_outputs_unmatched_is_a_named_error() {
        let err = decision_calls_for(
            &op("PriceTier", Some("rules/pricing.dmn")),
            &graph(),
            "Product",
            &fields(&["cents"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("would be discarded"), "{err}");
    }

    #[test]
    fn an_unresolved_contract_or_service_is_a_named_error() {
        let err = decision_calls_for(
            &op("PriceTier", None),
            &graph(),
            "Product",
            &fields(&["cents", "tier"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("resolved to no `.dmn` model"), "{err}");
        let err = decision_calls_for(
            &op("Nope", Some("rules/pricing.dmn")),
            &graph(),
            "Product",
            &fields(&["cents", "tier"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("does not declare"), "{err}");
    }

    fn history_fn() -> ManualFn {
        ManualFn {
            name: "GrossEarnings12Months".into(),
            fn_name: "gross_earnings_12_months".into(),
            args: vec![("worker_id".into(), "String".into())],
        }
    }

    #[test]
    fn an_unmatched_input_binds_to_the_same_named_manual_function() {
        let mut dmn = graph();
        let calls = decision_calls_for(
            &op("PriceTier", Some("rules/pricing.dmn")),
            &dmn,
            "Product",
            &fields(&["worker_id", "tier"]),
            &[ManualFn {
                name: "cents".into(),
                fn_name: "cents".into(),
                args: history_fn().args,
            }],
            DtoKeyCasing::Camel,
            &[],
        )
        .unwrap();
        assert_eq!(
            calls[0].inputs,
            vec![("cents".to_string(), "cents".to_string())]
        );
        assert_eq!(
            calls[0].providers,
            vec![InputProvider {
                input: "cents".into(),
                function: "cents".into(),
                fn_name: "cents".into(),
                args: vec![("worker_id".into(), "workerId".into(), "String".into())],
                sql_member: None,
            }]
        );
        let block = render_decision_block("shop", "order", &calls);
        assert!(
            block.contains("crate::domain::shop::functions::provide::manual_impls()"),
            "{block}"
        );
        assert!(
            block.contains("provider.cents(&ctx, arg_0).await"),
            "{block}"
        );
        assert!(block.contains("DECISION_INPUT_FAILED"), "{block}");
        assert!(block.find("provider.cents").unwrap() < block.find("decisions::apply(").unwrap());
        // A parameter with no field is a named error.
        dmn = graph();
        let err = decision_calls_for(
            &op("PriceTier", Some("rules/pricing.dmn")),
            &dmn,
            "Product",
            &fields(&["tier"]),
            &[ManualFn {
                name: "cents".into(),
                fn_name: "cents".into(),
                args: history_fn().args,
            }],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap_err();
        assert!(err.contains("parameter `worker_id`"), "{err}");
    }

    #[test]
    fn no_invokes_renders_nothing() {
        assert_eq!(render_decision_block("shop", "order", &[]), "");
        let calls = decision_calls_for(
            &bare_op(Vec::new()),
            &graph(),
            "Product",
            &fields(&["cents"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap();
        assert!(calls.is_empty());
    }

    #[test]
    fn the_block_calls_the_domain_module_and_maps_failure_to_422() {
        let block = render_decision_block(
            "shop",
            "order",
            &[DecisionCall {
                key: "rules/pricing.dmn".into(),
                service: "PriceTier".into(),
                inputs: vec![("cents".into(), "cents".into())],
                outputs: vec![("Tier".into(), "tier".into(), "tier".into())],
                sole_decision: true,
                providers: Vec::new(),
            }],
        );
        assert!(block.contains("crate::domain::shop::decisions::apply("));
        assert!(block.contains("\"rules/pricing.dmn\","));
        assert!(block.contains("&[(\"cents\", \"cents\")],"));
        assert!(block.contains("&[(\"Tier\", \"tier\", \"tier\")],"));
        assert!(block.contains("StatusCode::UNPROCESSABLE_ENTITY"));
        assert!(block.contains("serde_json::to_value(&response)"));
    }
}
