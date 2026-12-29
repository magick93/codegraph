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
//!
//! Chains and read models (issue #987):
//! - The `invokes` entries of one op evaluate in declaration order, and a
//!   later entry reads an earlier entry's outputs through the decision
//!   context (`decisions::export`).
//! - A single-row checked-SQL read model feeds every input named like one
//!   of its DTO members, with one statement per evaluation.
//! - Binding precedence: field > earlier output > read model > manual
//!   function.

use std::collections::{BTreeMap, BTreeSet, HashMap};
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
    /// Inputs a manual function or read model supplies, awaited before the
    /// evaluation.
    pub providers: Vec<InputProvider>,
    /// `(decision, output, context key)` laid into the decision context after
    /// this call, for the op's later calls (issue #987). Empty for the last
    /// call.
    pub exports: Vec<(String, String, String)>,
    /// The service's output decisions, for messages.
    pub output_names: Vec<String>,
    /// What each entry of [`Self::inputs`] that reads a record field holds,
    /// by wire key. Documentation only: the engine reads the JSON as it is.
    pub input_types: BTreeMap<String, InputType>,
}

/// The type of a decision input, as the OpenAPI document states it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputType {
    /// A Rust type with a schema of its own.
    Rust(String),
    /// A generated codelist enum, by name.
    Codelist(String),
}

/// The type of service input `name`: its own declaration, or the type of the
/// record `field` it reads when the declaration names a type only the domain
/// model knows. `None` when neither says.
fn input_type(dmn: &phero_ir::dmn::DmnModel, name: &str, field: &FieldInfo) -> Option<InputType> {
    let declared = dmn
        .inputs
        .iter()
        .find(|input| input.name == name)
        .map(|input| &input.type_ref)
        .or_else(|| {
            let decision = dmn.decisions.iter().find(|d| d.name == name)?;
            match decision.outputs.as_slice() {
                [only] => Some(&only.type_ref),
                _ => None,
            }
        })?;
    if let phero_ir::TypeRef::Enum { name, .. } | phero_ir::TypeRef::Vocabulary { name, .. } =
        declared
    {
        return Some(InputType::Codelist(name.clone()));
    }
    let rust = match crate::ddd::design::phero_type_to_rust(declared).as_deref() {
        // FEEL reads a number, not the string a decimal is sent as elsewhere.
        Some("rust_decimal::Decimal") => "f64".to_string(),
        Some("NaiveDate") => "chrono::NaiveDate".to_string(),
        Some("Uuid") => "uuid::Uuid".to_string(),
        Some(other) => other.to_string(),
        None => field.scalar_type.clone()?,
    };
    Some(InputType::Rust(rust))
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
    /// Non-empty when a DD10 checked-SQL read model supplies inputs instead
    /// of a manual function (issues #980, #987): `fn_name` is then the
    /// entity's query-plane method, and each `(DTO member field, DMN input)`
    /// joins the decision context under the input's name.
    pub sql_members: Vec<(String, String)>,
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
        sql_members: Vec::new(),
    }))
}

/// A DD10 checked-SQL read model of the entity's repository a decision
/// input may bind to (issues #980, #987).
struct ReadModel {
    /// `Repository.op`, for messages and the emitted comment.
    label: String,
    /// The authored operation name (the #980 by-name rule).
    op_name: String,
    /// The lowered finder, or why it does not lower / cannot supply.
    lowered: Result<ReadModelPlan, String>,
}

struct ReadModelPlan {
    method_name: String,
    /// `(authored parameter, lowered Rust type)`.
    params: Vec<(String, String)>,
    /// `(authored member, Rust field)` of the returned DTO.
    members: Vec<(String, String)>,
}

/// The single-row checked-SQL read models of the entity's repository (empty
/// when the entity has no design or no `sql` operation).
fn read_models(model: &DddModelGraph, entity: &str) -> Vec<ReadModel> {
    let Some(class) = model
        .designs
        .iter()
        .find(|d| d.resolved_title.as_deref() == Some(entity))
        .map(|d| d.class.as_str())
    else {
        return Vec::new();
    };
    let shapes: HashMap<String, codegraph_core::types::DddDtoShapeNode> = model
        .dto_shapes
        .iter()
        .map(|shape| (shape.name.clone(), shape.clone()))
        .collect();
    model
        .repositories
        .iter()
        .filter(|r| r.design_class == class)
        .flat_map(|r| r.operations.iter().map(move |o| (r, o)))
        .filter(|(_, o)| o.sql_json.is_some())
        .map(|(repo, repo_op)| {
            let lowered =
                crate::ddd::repository_sql::lower_sql_op(repo_op, &repo.name, entity, &shapes)
                    .map_err(|e| format!("it does not lower ({e})"))
                    .and_then(|finder| {
                        if finder.returns_many {
                            return Err(
                                "it returns many rows — a decision input takes one value, so \
                                    declare a single-row return"
                                    .to_string(),
                            );
                        }
                        let plan = finder
                            .sql
                            .as_ref()
                            .ok_or_else(|| "it carries no SQL plan".to_string())?;
                        Ok(ReadModelPlan {
                            method_name: finder.method_name.clone(),
                            params: repo_op
                                .params
                                .iter()
                                .zip(&finder.params)
                                .map(|(authored, lowered)| {
                                    (authored.name.clone(), lowered.rust_type.clone())
                                })
                                .collect(),
                            members: plan
                                .columns
                                .iter()
                                .map(|c| (c.member.clone(), c.field.clone()))
                                .collect(),
                        })
                    });
            ReadModel {
                label: format!("{}.{}", repo.name, repo_op.name),
                op_name: repo_op.name.clone(),
                lowered,
            }
        })
        .collect()
}

/// The read model that supplies DMN input `input`, and the member it reads
/// (issue #987): a single-row read model whose DTO member is named after
/// the input, or — the #980 rule — the read model named after the input
/// when its DTO has exactly one member. Two read models supplying the same
/// input is an error naming both.
fn read_model_for<'a>(
    op: &str,
    service: &str,
    input: &str,
    read_models: &'a [ReadModel],
) -> Result<Option<(&'a ReadModel, String)>, String> {
    let refuse = |label: &str, why: &str| {
        format!(
            "op `{op}` invokes `{service}`: its input `{input}` binds to the checked SQL read \
             model `{label}`, but {why} (#980)"
        )
    };
    let wanted = to_snake_case(input);
    let mut found: Vec<(&ReadModel, String)> = Vec::new();
    for read_model in read_models {
        let by_name = to_snake_case(&read_model.op_name) == wanted;
        match &read_model.lowered {
            Ok(plan) => {
                if let Some((_, field)) = plan
                    .members
                    .iter()
                    .find(|(m, _)| to_snake_case(m) == wanted)
                {
                    found.push((read_model, field.clone()));
                } else if by_name {
                    let [(_, field)] = plan.members.as_slice() else {
                        return Err(refuse(
                            &read_model.label,
                            &format!(
                                "its DTO has {} members and none is named `{input}` — a decision \
                                 input takes one scalar member (#987: or name a member after \
                                 the input)",
                                plan.members.len()
                            ),
                        ));
                    };
                    found.push((read_model, field.clone()));
                }
            }
            // A read model that cannot supply is refused only when it is
            // named after the input (the #980 rule); a non-lowering one
            // fails the run in the checked-SQL validation pass anyway.
            Err(why) if by_name => return Err(refuse(&read_model.label, why)),
            Err(_) => {}
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(found.pop()),
        _ => Err(format!(
            "op `{op}` invokes `{service}`: its input `{input}` is supplied by several checked \
             SQL read models ({}) — keep one (#987)",
            found
                .iter()
                .map(|(r, _)| format!("`{}`", r.label))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Build the provider for a read model: every parameter binds to an entity
/// field by name.
fn read_model_provider(
    op: &str,
    service: &str,
    input: &str,
    entity: &str,
    read_model: &ReadModel,
    fields: &HashMap<String, FieldInfo>,
    casing: DtoKeyCasing,
) -> Result<InputProvider, String> {
    let Ok(plan) = &read_model.lowered else {
        unreachable!("read_model_for only returns lowered read models");
    };
    let mut args = Vec::new();
    for (param, ty) in &plan.params {
        let Some(field) = field_for(fields, param) else {
            return Err(format!(
                "op `{op}` invokes `{service}`: its input `{input}` binds to the checked SQL read \
                 model `{}`, but its parameter `{param}` matches no field of `{entity}` — \
                 read-model parameters bind to entity fields by name (#980)",
                read_model.label
            ));
        };
        args.push((
            param.clone(),
            dto_wire_key(&field.rust_name, casing),
            ty.clone(),
        ));
    }
    Ok(InputProvider {
        input: input.to_string(),
        function: read_model.label.clone(),
        fn_name: plan.method_name.clone(),
        args,
        sql_members: Vec::new(),
    })
}

fn field_for<'a>(fields: &'a HashMap<String, FieldInfo>, name: &str) -> Option<&'a FieldInfo> {
    fields
        .get(name)
        .or_else(|| fields.get(&to_snake_case(name)))
}

/// `(decision, output)` of every value a decision service produces: a
/// compound decision's members, else the decision's own value (named by its
/// output, or the decision when the output is anonymous).
fn service_output_names(
    dmn: &phero_ir::dmn::DmnModel,
    service: &phero_ir::dmn::DecisionService,
) -> Vec<(String, Vec<String>)> {
    service
        .outputs
        .iter()
        .map(|decision_name| {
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
            (decision_name.clone(), names)
        })
        .collect()
}

/// An output an earlier call of the same op produced (issue #987).
struct Produced {
    call: usize,
    decision: String,
    output: String,
    /// A single output also answers to its decision's name.
    single: bool,
}

impl Produced {
    fn answers(&self, input: &str) -> bool {
        let wanted = to_snake_case(input);
        to_snake_case(&self.output) == wanted
            || (self.single && to_snake_case(&self.decision) == wanted)
    }
}

/// Resolve an op's `decision_refs` against the stored models and the bound
/// entity's fields. Empty when the op invokes nothing.
///
/// The calls evaluate in declaration order, and a later call sees what the
/// earlier ones decided (issue #987): a DMN input binds, in order, to
/// - an entity field of the same name (a field an earlier call decided
///   carries the decided value);
/// - an output of an earlier call of the op;
/// - a single-row checked SQL read model of the entity's repository, by a
///   DTO member named after the input or (#980) by the read model's name;
/// - a hand-owned Rune function of the domain.
///
/// A read model runs once per evaluation, however many inputs and calls it
/// feeds.
pub(crate) fn decision_calls_for(
    op: &DddServiceOperation,
    model: &DddModelGraph,
    entity: &str,
    fields: &HashMap<String, FieldInfo>,
    functions: &[ManualFn],
    casing: DtoKeyCasing,
    output_members: &[String],
) -> Result<Vec<DecisionCall>, String> {
    let mut calls: Vec<DecisionCall> = Vec::new();
    let mut produced: Vec<Produced> = Vec::new();
    // `(call index, provider index)` of every planned read model, by label.
    let mut planned_reads: HashMap<String, (usize, usize)> = HashMap::new();
    let mut models_cache: Option<Vec<ReadModel>> = None;
    for reference in &op.decision_refs {
        let index = calls.len();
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
        let mut input_types = BTreeMap::new();
        let mut providers: Vec<InputProvider> = Vec::new();
        for input in &service.inputs {
            if let Some(field) = field_for(fields, input) {
                let wire = dto_wire_key(&field.rust_name, casing);
                if let Some(ty) = input_type(&dmn, input, field) {
                    input_types.insert(wire.clone(), ty);
                }
                inputs.push((input.clone(), wire));
                continue;
            }
            // An earlier call's output (issue #987): its value rides the
            // decision context under the output's own name.
            if let Some(source) = produced.iter().rev().find(|p| p.answers(input)) {
                let call: &mut DecisionCall = &mut calls[source.call];
                let export = (
                    source.decision.clone(),
                    source.output.clone(),
                    input.clone(),
                );
                if !call.exports.contains(&export) {
                    call.exports.push(export);
                }
                inputs.push((input.clone(), input.clone()));
                continue;
            }
            // A checked SQL read model (issues #980, #987) wins over a
            // manual function: it is model-only and schema-checked.
            let read_models = models_cache.get_or_insert_with(|| read_models(model, entity));
            if let Some((read_model, member)) =
                read_model_for(&op.name, service_name, input, read_models)?
            {
                inputs.push((input.clone(), input.clone()));
                let pair = (member, input.clone());
                match planned_reads.get(&read_model.label).copied() {
                    // Already read by an earlier call: add the member there,
                    // so the statement runs once.
                    Some((call, slot)) if call < index => {
                        let members = &mut calls[call].providers[slot].sql_members;
                        if !members.contains(&pair) {
                            members.push(pair);
                        }
                    }
                    Some((_, slot)) => {
                        let members: &mut Vec<(String, String)> = &mut providers[slot].sql_members;
                        if !members.contains(&pair) {
                            members.push(pair);
                        }
                    }
                    None => {
                        let mut provider = read_model_provider(
                            &op.name,
                            service_name,
                            input,
                            entity,
                            read_model,
                            fields,
                            casing,
                        )?;
                        provider.sql_members.push(pair);
                        planned_reads.insert(read_model.label.clone(), (index, providers.len()));
                        providers.push(provider);
                    }
                }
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
                         no field of `{entity}`, no output of an earlier `invokes` entry, no \
                         checked SQL read model of its repository and no manual function of its \
                         domain — DMN inputs bind to entity fields, to an earlier decision's \
                         output (#987), to a single-row checked SQL read model (#980, #987), or \
                         to a hand-owned Rune function, by name (#671)",
                        op.name
                    ));
                }
            }
        }
        let mut outputs = Vec::new();
        for (decision_name, names) in service_output_names(&dmn, service) {
            let single = names.len() == 1;
            for output in names {
                produced.push(Produced {
                    call: index,
                    decision: decision_name.clone(),
                    output: output.clone(),
                    single,
                });
                // A single output may bind the decision's own name; a
                // compound decision's members bind their own names only.
                let field = field_for(fields, &output)
                    .or_else(|| single.then(|| field_for(fields, &decision_name)).flatten());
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
                    member(&output).or_else(|| single.then(|| member(&decision_name)).flatten())
                {
                    outputs.push((
                        decision_name.clone(),
                        output.clone(),
                        dto_wire_key(&to_snake_case(member), casing),
                    ));
                }
            }
        }
        calls.push(DecisionCall {
            key: key.to_string(),
            service: service_name.clone(),
            inputs,
            outputs,
            sole_decision: service.outputs.len() == 1,
            providers,
            exports: Vec::new(),
            output_names: service.outputs.clone(),
            input_types,
        });
    }
    // A decided field must win for the later calls (issue #987): every call
    // but the last lays its field-bound outputs into the decision context.
    let last = calls.len().saturating_sub(1);
    for call in calls.iter_mut().take(last) {
        let mut exports: Vec<(String, String, String)> = call.outputs.clone();
        for export in call.exports.drain(..) {
            if !exports.contains(&export) {
                exports.push(export);
            }
        }
        call.exports = exports;
    }
    // A result nothing reads is a discarded result: an error.
    for call in &calls {
        if call.outputs.is_empty() && call.exports.is_empty() {
            return Err(format!(
                "op `{}` invokes `{}` (`{}`): none of its outputs ({}) matches a field of \
                 `{entity}` or an input of a later `invokes` entry, so its result would be \
                 discarded (#671)",
                op.name,
                call.service,
                call.key,
                call.output_names.join(", ")
            ));
        }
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
    // A hand-written body evaluates its services itself, through the typed
    // `decisions::services` functions (issue #1115): nothing is lowered.
    if matches!(
        execution,
        crate::ddd::service_ops::ExecutionKind::Manual { .. }
    ) {
        return Ok(Vec::new());
    }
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
pub(crate) fn render_decision_block(
    domain: &str,
    table: &str,
    calls: &[DecisionCall],
    pipelined: bool,
    gathered: bool,
) -> String {
    if calls.is_empty() {
        return String::new();
    }
    let mut block = String::from(concat!(
        "    // Design decisions (issue #671): each invoked `.dmn` service is\n",
        "    // evaluated over the loaded record with the body laid over it; its\n",
        "    // outputs join the patch (DTO decode, invariants and save follow).\n",
        "    {\n",
        "        let mut decision_context = serde_json::to_value(&response).unwrap_or_default();\n",
    ));
    // A gathered read model (issue #1091) holds the stored record's
    // arguments; the snapshot tells the handler whether they still apply.
    let compares = gathered
        && calls
            .iter()
            .flat_map(|c| &c.providers)
            .any(|p| !p.sql_members.is_empty() && !p.args.is_empty());
    if compares {
        block.push_str("        let stored = decision_context.clone();\n");
    }
    block.push_str(concat!(
        "        if let (Some(context), Some(patch)) = (decision_context.as_object_mut(), value.as_object()) {\n",
        "            for (key, item) in patch {\n",
        "                context.insert(key.clone(), item.clone());\n",
        "            }\n",
        "        }\n",
    ));
    for call in calls {
        let mut index = 0;
        while index < call.providers.len() {
            let provider = &call.providers[index];
            if provider.sql_members.is_empty() {
                block.push_str(&render_provider(domain, provider));
                index += 1;
                continue;
            }
            // A run of checked-SQL read models binds only record fields, never
            // each other's rows: pipelined, they load in one round trip
            // (issue #1086).
            let run = call.providers[index..]
                .iter()
                .take_while(|p| !p.sql_members.is_empty())
                .count();
            if gathered {
                block.push_str(&render_sql_provider_gathered(domain, table, provider));
                index += 1;
            } else if pipelined && run > 1 {
                block.push_str(&render_sql_providers_joined(
                    domain,
                    table,
                    &call.providers[index..index + run],
                ));
                index += run;
            } else {
                block.push_str(&render_sql_provider(domain, table, provider));
                index += 1;
            }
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
        // A call whose outputs later calls read binds the evaluation and lays
        // them into the context (issue #987); any other call keeps the
        // statement form.
        let bind = if call.exports.is_empty() {
            ""
        } else {
            "let evaluated = "
        };
        block.push_str(&format!(
            concat!(
                "        {bind}crate::domain::{domain}::decisions::apply(\n",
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
            bind = bind,
            domain = domain,
            key = call.key,
            service = call.service,
            inputs = inputs,
            outputs = outputs,
            sole = call.sole_decision,
        ));
        if !call.exports.is_empty() {
            let exports = call
                .exports
                .iter()
                .map(|(decision, output, key)| format!("({decision:?}, {output:?}, {key:?})"))
                .collect::<Vec<_>>()
                .join(", ");
            block.push_str(&format!(
                concat!(
                    "        // Later `invokes` entries see what `{service}` decided (issue #987).\n",
                    "        crate::domain::{domain}::decisions::export(&mut decision_context, &evaluated, &[{exports}], {sole});\n",
                ),
                service = call.service,
                domain = domain,
                exports = exports,
                sole = call.sole_decision,
            ));
        }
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
    let mut out = sql_provider_head(provider, "(issue #980)");
    out.push_str(&sql_provider_fetch(domain, table, provider, "            "));
    out.push_str(&sql_provider_members(provider));
    out
}

/// [`render_sql_provider`] for an op whose record load is a gather (issue
/// #1091): the gather already returned this read model's row over the
/// stored record, so it is used while every argument the decision context
/// holds still equals the stored record's value. A body override, or an
/// earlier `invokes` output that changed an argument, runs the read model
/// as before — the result is the expanded path's either way.
fn render_sql_provider_gathered(domain: &str, table: &str, provider: &InputProvider) -> String {
    let mut out = sql_provider_head(
        provider,
        "(issue #980), gathered with the record (issue #1091)",
    );
    if provider.args.is_empty() {
        out.push_str(&format!(
            "            let row = gathered.{}.take();\n",
            provider.fn_name
        ));
    } else {
        let keys = provider
            .args
            .iter()
            .map(|(_, wire, _)| format!("{wire:?}"))
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            concat!(
                "            let row = if [{keys}].iter().all(|key| decision_context.get(*key) == stored.get(*key)) {{\n",
                "                gathered.{field}.take()\n",
                "            }} else {{\n",
            ),
            keys = keys,
            field = provider.fn_name,
        ));
        let fetch = sql_provider_fetch(domain, table, provider, "                ");
        // The fetch ends `let row = <call>;`: the branch yields the call.
        let fetch = fetch
            .replacen("                let row = ", "                ", 1)
            .trim_end()
            .trim_end_matches(';')
            .to_string();
        out.push_str(&fetch);
        out.push_str("\n            };\n");
    }
    out.push_str(&sql_provider_members(provider));
    out
}

/// A checked-SQL provider's comment and opening brace.
fn sql_provider_head(provider: &InputProvider, why: &str) -> String {
    format!(
        concat!(
            "        // {inputs}: supplied by the checked SQL read model `{function}` {why}.\n",
            "        {{\n",
        ),
        inputs = provider
            .sql_members
            .iter()
            .map(|(_, input)| format!("`{input}`"))
            .collect::<Vec<_>>()
            .join(", "),
        function = provider.function,
        why = why,
    )
}

/// The `.map_err` turning a read-model failure into a 422 naming `what`.
fn provider_fail(what: &str) -> String {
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
}

/// Decode the read model's arguments from the decision context and run it
/// (`let row = …;`), each line indented by `pad`.
fn sql_provider_fetch(domain: &str, table: &str, provider: &InputProvider, pad: &str) -> String {
    let mut out = String::new();
    let mut args = vec!["&unit".to_string()];
    for (index, (param, wire, ty)) in provider.args.iter().enumerate() {
        let local = format!("arg_{index}");
        out.push_str(&format!(
            "{pad}let {local}: {ty} = serde_json::from_value(decision_context.get({wire:?}).cloned().unwrap_or_default()){};\n",
            provider_fail(&format!("read model `{}` parameter `{param}`", provider.function)),
        ));
        args.push(local);
    }
    let call_args = args.join(", ");
    out.push_str(&format!(
        "{pad}let row = state.{domain}_{table}_queries.{fn_name}_in({call_args}).await{};\n",
        provider_fail(&format!("read model `{}`", provider.function)),
        fn_name = provider.fn_name,
    ));
    out
}

/// Lay the read model's members into the decision context and close the
/// provider's block.
fn sql_provider_members(provider: &InputProvider) -> String {
    let mut out = String::new();
    if let [(member, input)] = provider.sql_members.as_slice() {
        out.push_str(&format!(
            concat!(
                "            let supplied = row.map(|row| row.{member});\n",
                "            if let Some(context) = decision_context.as_object_mut() {{\n",
                "                context.insert({input:?}.to_string(), serde_json::to_value(supplied).unwrap_or_default());\n",
                "            }}\n",
                "        }}\n",
            ),
            member = member,
            input = input,
        ));
        return out;
    }
    // One statement feeding several inputs (issue #987): no row leaves every
    // member null.
    out.push_str("            if let Some(context) = decision_context.as_object_mut() {\n");
    for (member, input) in &provider.sql_members {
        out.push_str(&format!(
            "                context.insert({input:?}.to_string(), serde_json::to_value(row.as_ref().map(|row| row.{member}.clone())).unwrap_or_default());\n",
        ));
    }
    out.push_str("            }\n        }\n");
    out
}

/// Several checked-SQL reads of one `invokes` entry, loaded together on the
/// request's unit of work (issue #1086): each decodes its parameters, the
/// reads go out in one `try_join!` (one round trip), then each row's members
/// join the decision context exactly as [`render_sql_provider`] lays them.
fn render_sql_providers_joined(domain: &str, table: &str, providers: &[InputProvider]) -> String {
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
    let names = providers
        .iter()
        .map(|p| format!("`{}`", p.function))
        .collect::<Vec<_>>()
        .join(", ");
    let mut out = format!(
        concat!(
            "        // The checked SQL read models {names} (issue #980), loaded together\n",
            "        // in one round trip (issue #1086).\n",
            "        {{\n",
        ),
        names = names,
    );
    let mut calls = Vec::new();
    for (read, provider) in providers.iter().enumerate() {
        let mut args = vec!["&unit".to_string()];
        for (index, (param, wire, ty)) in provider.args.iter().enumerate() {
            let local = format!("arg_{read}_{index}");
            out.push_str(&format!(
                "            let {local}: {ty} = serde_json::from_value(decision_context.get({wire:?}).cloned().unwrap_or_default()){};\n",
                fail(&format!("read model `{}` parameter `{param}`", provider.function)),
            ));
            args.push(local);
        }
        calls.push(format!(
            "                state.{domain}_{table}_queries.{}_in({}),\n",
            provider.fn_name,
            args.join(", ")
        ));
    }
    let rows = (0..providers.len())
        .map(|read| format!("row_{read}"))
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!("            let ({rows}) = futures::try_join!(\n"));
    for call in calls {
        out.push_str(&call);
    }
    out.push_str(&format!(
        "            ){};\n",
        fail(&format!("read models {names}"))
    ));
    out.push_str("            if let Some(context) = decision_context.as_object_mut() {\n");
    for (read, provider) in providers.iter().enumerate() {
        for (member, input) in &provider.sql_members {
            out.push_str(&format!(
                "                context.insert({input:?}.to_string(), serde_json::to_value(row_{read}.as_ref().map(|row| row.{member}.clone())).unwrap_or_default());\n",
            ));
        }
    }
    out.push_str("            }\n        }\n");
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
    config: &codegraph_config::DomainConfig,
    entity_titles: &[String],
    tera: &tera::Tera,
    _project: &ProjectConfig,
    module_dir: &Path,
) -> crate::error::Result<Vec<GeneratedFile>> {
    let type_suffix = config.defaults.type_suffix.as_str();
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
    let mut files =
        crate::cases::executor::render_decision_models(tera, &embedded, false, Some(&keys))?;
    // Issue #1115: the typed services a hand-written body calls in process.
    let wanted = manual_invoked_services(db, config, &models, entity_titles).await;
    let services = crate::ddd::decisions_typed::services_module(
        &keyed
            .iter()
            .map(|(key, node)| (key.clone(), node.model_json.clone()))
            .collect::<Vec<_>>(),
        &wanted,
    )
    .map_err(crate::error::Error::Config)?;
    if let Some(module) = files
        .iter_mut()
        .find(|file| file.relative == "decisions.rs")
    {
        module.content.push_str(&services);
    }
    Ok(files
        .into_iter()
        .map(|file| GeneratedFile {
            path: module_dir.join(&file.relative),
            content: file.content,
        })
        .collect())
}

/// The `(model, service)` pairs the domain's `implemented = "manual"` ops
/// `invokes` (issue #1115): the services the hand-written body evaluates
/// itself, through the typed `decisions::services` functions.
async fn manual_invoked_services(
    db: &dyn GraphQuerier,
    config: &codegraph_config::DomainConfig,
    models: &[DddModelGraph],
    entity_titles: &[String],
) -> Vec<crate::ddd::decisions_typed::WantedService> {
    let mut wanted = Vec::new();
    for model in models {
        for service in &model.services {
            for op in &service.operations {
                if op.is_protected
                    || op.decision_refs.is_empty()
                    || !crate::ddd::service_ops::manual_config(config, &service.name, &op.name)
                {
                    continue;
                }
                let Some(bound) = crate::ddd::service_ops::bind_entity(
                    model,
                    op,
                    db,
                    &config.defaults.type_suffix,
                )
                .await
                else {
                    continue;
                };
                if !entity_titles.contains(&bound) {
                    continue;
                }
                for reference in &op.decision_refs {
                    if let Some(key) = &reference.contract {
                        wanted.push(crate::ddd::decisions_typed::WantedService {
                            key: key.clone(),
                            service: reference.service.clone(),
                        });
                    }
                }
            }
        }
    }
    wanted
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
            "inputs": [
                { "name": "cents", "typeRef": prim("int") },
                { "name": "discount", "typeRef": prim("int") },
                { "name": "Flag", "typeRef": prim("boolean") }
            ],
            "decisions": [
                {
                    "name": "Tier",
                    "outputs": [
                        { "name": "tier", "typeRef": prim("string") },
                        { "name": "discount", "typeRef": prim("int") }
                    ]
                },
                { "name": "Flag", "outputs": [{ "name": "Flag", "typeRef": prim("boolean") }] },
                { "name": "Grade", "outputs": [{ "name": "grade", "typeRef": prim("string") }] }
            ],
            "services": [
                { "name": "PriceTier", "inputs": ["cents"], "outputs": ["Tier"] },
                { "name": "Both", "inputs": ["cents"], "outputs": ["Tier", "Flag"] },
                { "name": "GradeIt", "inputs": ["discount", "Flag"], "outputs": ["Grade"] }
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
            steps: Vec::new(),
            emitted_refs: Vec::new(),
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
                        scalar_type: None,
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
                output_names: vec!["Tier".to_string()],
                input_types: BTreeMap::from([(
                    "cents".to_string(),
                    InputType::Rust("i64".to_string())
                )]),
                ..Default::default()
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
                sql_members: Vec::new(),
            }]
        );
        let block = render_decision_block("shop", "order", &calls, false, false);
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
        assert_eq!(
            render_decision_block("shop", "order", &[], false, false),
            ""
        );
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
                ..Default::default()
            }],
            false,
            false,
        );
        assert!(block.contains("crate::domain::shop::decisions::apply("));
        assert!(block.contains("\"rules/pricing.dmn\","));
        assert!(block.contains("&[(\"cents\", \"cents\")],"));
        assert!(block.contains("&[(\"Tier\", \"tier\", \"tier\")],"));
        assert!(block.contains("StatusCode::UNPROCESSABLE_ENTITY"));
        assert!(block.contains("serde_json::to_value(&response)"));
    }

    fn chain(services: &[&str]) -> DddServiceOperation {
        bare_op(
            services
                .iter()
                .map(|service| DddDecisionRef {
                    service: (*service).to_string(),
                    contract: Some("rules/pricing.dmn".to_string()),
                    version: None,
                })
                .collect(),
        )
    }

    /// Issue #987: a later `invokes` entry reads an earlier entry's output
    /// that no field holds — through the decision context, under the
    /// output's own name — and a single output answers to its decision's
    /// name. The earlier entry exports its field-bound outputs too, so a
    /// decided field wins for the later entries.
    #[test]
    fn a_later_invokes_reads_an_earlier_output() {
        let calls = decision_calls_for(
            &chain(&["Both", "GradeIt"]),
            &graph(),
            "Product",
            &fields(&["cents", "tier", "grade"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap();
        assert_eq!(
            calls[1].inputs,
            vec![
                ("discount".to_string(), "discount".to_string()),
                ("Flag".to_string(), "Flag".to_string()),
            ]
        );
        assert_eq!(
            calls[0].exports,
            vec![
                ("Tier".into(), "tier".into(), "tier".into()),
                ("Tier".into(), "discount".into(), "discount".into()),
                ("Flag".into(), "Flag".into(), "Flag".into()),
            ]
        );
        assert!(calls[1].exports.is_empty(), "the last call exports nothing");
    }

    /// Issue #987: an input that matches a field reads the field — which
    /// carries an earlier entry's decided value, because the earlier entry
    /// exports its field-bound outputs.
    #[test]
    fn a_field_input_reads_the_decided_value() {
        let calls = decision_calls_for(
            &chain(&["Both", "GradeIt"]),
            &graph(),
            "Product",
            &fields(&["cents", "tier", "discount", "flag", "grade"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap();
        assert_eq!(
            calls[1].inputs,
            vec![
                ("discount".to_string(), "discount".to_string()),
                ("Flag".to_string(), "flag".to_string()),
            ]
        );
        assert!(
            calls[0]
                .exports
                .contains(&("Tier".into(), "discount".into(), "discount".into())),
            "{:?}",
            calls[0].exports
        );
    }

    /// Issue #987: an entry whose outputs no field holds is not discarded
    /// when a later entry reads them; with nothing reading them it still is.
    #[test]
    fn an_output_read_downstream_is_not_discarded() {
        decision_calls_for(
            &chain(&["PriceTier", "GradeIt"]),
            &graph(),
            "Product",
            &fields(&["cents", "flag", "grade"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .expect("PriceTier feeds GradeIt's discount");
        let err = decision_calls_for(
            &chain(&["PriceTier"]),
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

    /// Issue #987: an exporting call binds its evaluation and lays it into
    /// the context; the last call keeps the plain statement form.
    #[test]
    fn the_block_exports_between_calls() {
        let calls = decision_calls_for(
            &chain(&["Both", "GradeIt"]),
            &graph(),
            "Product",
            &fields(&["cents", "tier", "grade"]),
            &[],
            DtoKeyCasing::Snake,
            &[],
        )
        .unwrap();
        let block = render_decision_block("shop", "product", &calls, false, false);
        assert_eq!(block.matches("let evaluated = ").count(), 1, "{block}");
        assert!(
            block.contains(
                "crate::domain::shop::decisions::export(&mut decision_context, &evaluated, \
                 &[(\"Tier\", \"tier\", \"tier\"), (\"Tier\", \"discount\", \"discount\"), \
                 (\"Flag\", \"Flag\", \"Flag\")], false);"
            ),
            "{block}"
        );
        let first = block.find("\"Both\"").unwrap();
        let export = block.find("decisions::export(").unwrap();
        let second = block.find("\"GradeIt\"").unwrap();
        assert!(first < export && export < second, "{block}");
    }

    /// One call fed by a checked-SQL read model with `args`.
    fn read_model_call(args: Vec<(String, String, String)>) -> DecisionCall {
        DecisionCall {
            key: "rules/grade.dmn".into(),
            service: "grade_service".into(),
            inputs: vec![("peers".into(), "peers".into())],
            outputs: vec![("grade".into(), "grade".into(), "grade".into())],
            sole_decision: true,
            providers: vec![InputProvider {
                input: "peers".into(),
                function: "TaskRepository.facts".into(),
                fn_name: "facts".into(),
                args,
                sql_members: vec![("peers".into(), "peers".into())],
            }],
            ..Default::default()
        }
    }

    /// Issue #1091 Phase 3: a gathered read model is used while its
    /// arguments still equal the stored record; otherwise it runs as before.
    #[test]
    fn a_gathered_read_model_runs_again_only_when_an_argument_changed() {
        let call = read_model_call(vec![("title".into(), "title".into(), "String".into())]);
        let block = render_decision_block("time", "task", std::slice::from_ref(&call), true, true);
        let stored = block
            .find("let stored = decision_context.clone();")
            .unwrap();
        let overlay = block.find("for (key, item) in patch").unwrap();
        assert!(
            stored < overlay,
            "the snapshot precedes the body overlay:\n{block}"
        );
        assert!(
            block.contains(
                "let row = if [\"title\"].iter().all(|key| decision_context.get(*key) == stored.get(*key)) {\n\
                 \x20               gathered.facts.take()\n\
                 \x20           } else {\n"
            ),
            "{block}"
        );
        assert!(
            block.contains("state.time_task_queries.facts_in(&unit, arg_0)"),
            "the fallback runs the read model:\n{block}"
        );
        assert!(!block.contains("try_join!"), "{block}");
        // The expanded block is unchanged by the flag's absence.
        let expanded = render_decision_block("time", "task", &[call], false, false);
        assert!(!expanded.contains("gathered"), "{expanded}");
        assert!(!expanded.contains("let stored"), "{expanded}");
    }

    /// An argument-less read model always takes the gathered row, so no
    /// snapshot is taken.
    #[test]
    fn an_argument_less_gathered_read_model_takes_the_row() {
        let block =
            render_decision_block("time", "task", &[read_model_call(Vec::new())], false, true);
        assert!(
            block.contains("let row = gathered.facts.take();"),
            "{block}"
        );
        assert!(!block.contains("let stored"), "{block}");
    }
}
