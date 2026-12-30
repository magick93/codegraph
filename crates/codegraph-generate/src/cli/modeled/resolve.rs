//! Binding one command to one API route.
//!
//! [`resolve_command_endpoint`] applies the precedence of issue #992:
//!
//! 1. no `run` handler: a group renders help only; a leaf is refused;
//! 2. the action's `resolved_target` names the entity, and the operation is
//!    the entity's one service operation, mox operation or HTTP function
//!    whose name equals the action's, ignoring case (pherolang's
//!    `Symbols::service_operations_named` rule);
//! 3. the route is the one the API generators mount for that operation;
//! 4. parameters bind: the record id from an argument typed as the entity
//!    (or an explicit `id:` binding), body fields from explicit bindings
//!    first, then same-named arguments, options and prompts. A command
//!    input that feeds nothing, or a required operation input with no
//!    source, is refused;
//! 5. anything else is a [`CommandRejection`].
//!
//! A `confirm` prompt is the one input allowed to feed nothing: it gates
//! the call instead of supplying data.

use phero_ir::ifml::{CommandOutput, Expression, PromptKind, render_expression};
use phero_ir::ifml_manifest::IfmlManifest;

use super::facts::{ApiCatalog, EntityFacts, OpAddress, OpFacts, OpKind, OpMethod};
use super::plan::{CliCommandNode, CliCommandPlan};
use super::rejection::{CommandRejection, RejectionReason};
use super::types::{CliValueType, TypeUniverse};

/// Where a request value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputSource {
    Argument(String),
    Option(String),
    Prompt(String),
    /// A literal from a binding, rendered as IFML source (`"open"`, `20`).
    Literal(String),
}

impl InputSource {
    /// The command input it reads, unless it is a literal.
    #[must_use]
    pub fn input_name(&self) -> Option<&str> {
        match self {
            Self::Argument(name) | Self::Option(name) | Self::Prompt(name) => Some(name),
            Self::Literal(_) => None,
        }
    }
}

/// One request body field and its source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyField {
    /// The operation input's wire name.
    pub wire: String,
    pub source: InputSource,
}

/// A command bound to its route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCall {
    pub path: Vec<String>,
    pub action: String,
    /// The target entity's class name; empty for a target-less action bound
    /// to a domain-level function (issue #1030).
    pub entity: String,
    /// The operation's authored name.
    pub operation: String,
    pub kind: OpKind,
    pub method: OpMethod,
    /// The route, with `{id}` for an item-addressed route.
    pub route: String,
    /// What supplies `{id}`, for an item-addressed route.
    pub id_source: Option<InputSource>,
    pub body: Vec<BodyField>,
    /// The route answers 501 for this reason (an unlowered operation).
    pub seam: Option<String>,
    pub output: Option<CommandOutput>,
    /// Every command input with its value type, in declaration order
    /// (arguments, options, prompts).
    pub inputs: Vec<(String, CliValueType)>,
}

/// One command input, as the binder sees it.
struct CommandInput<'a> {
    name: &'a str,
    source: InputSource,
    value_type: Option<CliValueType>,
    type_label: String,
    /// A `confirm` prompt: allowed to feed nothing.
    gate: bool,
}

fn command_inputs<'a>(node: &'a CliCommandNode, types: &TypeUniverse) -> Vec<CommandInput<'a>> {
    let mut out = Vec::new();
    for a in &node.arguments {
        out.push(CommandInput {
            name: &a.name,
            source: InputSource::Argument(a.name.clone()),
            value_type: types.value_type(&a.type_ref),
            type_label: a.type_ref.clone(),
            gate: false,
        });
    }
    for o in &node.options {
        out.push(CommandInput {
            name: &o.name,
            source: InputSource::Option(o.name.clone()),
            value_type: types.value_type(&o.type_ref),
            type_label: o.type_ref.clone(),
            gate: false,
        });
    }
    for p in &node.prompts {
        out.push(CommandInput {
            name: &p.name,
            source: InputSource::Prompt(p.name.clone()),
            value_type: TypeUniverse::prompt_type(&p.kind),
            type_label: match &p.kind {
                PromptKind::Custom(kind) => kind.clone(),
                other => format!("{other:?}").to_lowercase(),
            },
            gate: p.kind == PromptKind::Confirm,
        });
    }
    out
}

fn op_label(op: &OpFacts) -> String {
    match &op.kind {
        OpKind::Service { service } => format!("{service}.{}", op.name),
        OpKind::Mox => format!("mox op {}", op.name),
        OpKind::Function => format!("function {}", op.name),
        OpKind::Child => format!("child op {}", op.name),
    }
}

/// Pick the operation the action names, or explain why none fits.
fn choose_operation<'e>(
    entity: &'e EntityFacts,
    action: &str,
) -> Result<&'e OpFacts, RejectionReason> {
    let matches: Vec<&OpFacts> = entity
        .ops
        .iter()
        .filter(|op| op.name.eq_ignore_ascii_case(action))
        .collect();
    match matches.as_slice() {
        [op] if op.kind == OpKind::Child => Err(RejectionReason::NestedOperation {
            operation: op.name.clone(),
        }),
        [op] => Ok(op),
        [] => match entity
            .protected
            .iter()
            .find(|p| p.eq_ignore_ascii_case(action))
        {
            Some(operation) => Err(RejectionReason::ProtectedOperation {
                operation: operation.clone(),
            }),
            None => Err(RejectionReason::NoOperation),
        },
        many => Err(RejectionReason::AmbiguousOperation {
            candidates: many.iter().map(|op| op_label(op)).collect(),
        }),
    }
}

/// Pick the HTTP-exposed function a target-less action names.
fn choose_function<'c>(
    functions: &'c [OpFacts],
    action: &str,
) -> Result<&'c OpFacts, RejectionReason> {
    let matches: Vec<&OpFacts> = functions
        .iter()
        .filter(|op| op.name.eq_ignore_ascii_case(action))
        .collect();
    match matches.as_slice() {
        [op] => Ok(op),
        [] => Err(RejectionReason::ActionWithoutTarget),
        many => Err(RejectionReason::AmbiguousOperation {
            candidates: many
                .iter()
                .map(|op| format!("{} ({})", op_label(op), op.route))
                .collect(),
        }),
    }
}

/// Bind one command to its route. `Ok(None)` for a group with nothing to
/// run.
///
/// # Errors
/// Every reason the command cannot be generated, all at once.
pub fn resolve_command_endpoint(
    node: &CliCommandNode,
    manifest: &IfmlManifest,
    catalog: &ApiCatalog,
) -> Result<Option<ResolvedCall>, Vec<CommandRejection>> {
    let path = &node.path;
    let Some(run) = &node.run else {
        if node.children.is_empty() {
            return Err(vec![CommandRejection::new(
                path,
                RejectionReason::LeafWithoutRun,
            )]);
        }
        return Ok(None);
    };
    let action = run.action.as_str();
    let reject = |reason| CommandRejection::new(path, reason).with_action(action);

    let inputs = command_inputs(node, &catalog.types);
    let mut rejections: Vec<CommandRejection> = inputs
        .iter()
        .filter(|i| i.value_type.is_none())
        .map(|i| {
            reject(RejectionReason::UnsupportedType {
                input: i.name.to_string(),
                type_ref: i.type_label.clone(),
            })
        })
        .collect();

    let Some(declared) = manifest.actions.iter().find(|a| a.name == action) else {
        rejections.push(reject(RejectionReason::UnknownAction));
        return Err(rejections);
    };
    let target = declared.resolved_target.as_ref().map(|t| t.name.as_str());
    let reject = |reason| match target {
        Some(entity) => reject(reason).with_entity(entity),
        None => reject(reason),
    };
    let (op, entity) = if let Some(target) = target {
        let Some(entity) = catalog.entity(target) else {
            rejections.push(reject(RejectionReason::EntityNotGenerated));
            return Err(rejections);
        };
        let tried: Vec<String> = entity.ops.iter().map(op_label).collect();
        match choose_operation(entity, action) {
            Ok(op) => (op, Some(entity)),
            Err(reason) => {
                rejections.push(reject(reason).with_tried(tried));
                return Err(rejections);
            }
        }
    } else {
        // Issue #1030: functions are domain-level, so a target-less action
        // binds to the HTTP-exposed function of the same name.
        match choose_function(&catalog.functions, action) {
            Ok(op) => (op, None),
            Err(reason) => {
                rejections.push(reject(reason));
                return Err(rejections);
            }
        }
    };
    let reject = |reason| reject(reason).with_tried(vec![op_label(op)]);

    // Which command inputs feed something.
    let mut used: Vec<&str> = Vec::new();
    let find_input = |name: &str| inputs.iter().find(|i| i.name == name);

    // Explicit bindings.
    let mut id_source: Option<InputSource> = None;
    let mut bound: Vec<BodyField> = Vec::new();
    for (key, expr) in &run.bindings {
        let source = match expr {
            Expression::Ident(name) => match find_input(name) {
                Some(input) => {
                    used.push(input.name);
                    input.source.clone()
                }
                None => {
                    rejections.push(reject(RejectionReason::UnknownBindingSource {
                        name: key.clone(),
                        source: name.clone(),
                    }));
                    continue;
                }
            },
            Expression::StringLit(_) | Expression::NumLit(_) | Expression::BoolLit(_) => {
                InputSource::Literal(render_expression(expr))
            }
            other => {
                rejections.push(reject(RejectionReason::UnsupportedBinding {
                    name: key.clone(),
                    expression: render_expression(other),
                }));
                continue;
            }
        };
        if key == "id" && op.address == OpAddress::Instance {
            id_source = Some(source);
        } else if op.inputs.iter().any(|i| !i.record && &i.name == key) {
            bound.push(BodyField {
                wire: key.clone(),
                source,
            });
        } else {
            rejections.push(reject(RejectionReason::UnknownBindingTarget {
                name: key.clone(),
            }));
        }
    }

    // The record id.
    if op.address == OpAddress::Instance && id_source.is_none() {
        let typed: Vec<&CommandInput> = inputs
            .iter()
            .filter(|i| matches!(i.source, InputSource::Argument(_)))
            .filter(|i| {
                matches!((&i.value_type, entity), (Some(CliValueType::EntityId { entity: e }), Some(entity))
                    if *e == entity.class || *e == entity.title)
            })
            .collect();
        match typed.as_slice() {
            [one] => {
                used.push(one.name);
                id_source = Some(one.source.clone());
            }
            [] => rejections.push(reject(RejectionReason::MissingId {
                route: op.route.clone(),
            })),
            many => rejections.push(reject(RejectionReason::AmbiguousId {
                arguments: many.iter().map(|i| i.name.to_string()).collect(),
            })),
        }
    }

    // Body fields: explicit bindings first, then same-named inputs.
    let mut body = Vec::new();
    for input in op.inputs.iter().filter(|i| !i.record) {
        if let Some(field) = bound.iter().find(|b| b.wire == input.name) {
            body.push(field.clone());
        } else if let Some(source) = find_input(&input.name) {
            used.push(source.name);
            body.push(BodyField {
                wire: input.name.clone(),
                source: source.source.clone(),
            });
        } else if input.required {
            rejections.push(reject(RejectionReason::MissingInput {
                input: input.name.clone(),
            }));
        }
    }

    for input in &inputs {
        if !input.gate && !used.contains(&input.name) {
            rejections.push(reject(RejectionReason::UnboundInput {
                input: input.name.to_string(),
            }));
        }
    }

    if !rejections.is_empty() {
        return Err(rejections);
    }
    Ok(Some(ResolvedCall {
        path: path.clone(),
        action: action.to_string(),
        entity: entity.map(|e| e.class.clone()).unwrap_or_default(),
        operation: op.name.clone(),
        kind: op.kind.clone(),
        method: op.method,
        route: op.route.clone(),
        id_source,
        body,
        seam: op.seam.clone(),
        output: node.output.clone(),
        inputs: inputs
            .into_iter()
            .filter_map(|i| i.value_type.map(|t| (i.name.to_string(), t)))
            .collect(),
    }))
}

/// The built-in subcommands of the generated CLI; a modeled root command
/// may not reuse their names.
pub const RESERVED_ROOT_NAMES: &[&str] = &[
    "login",
    "logout",
    "whoami",
    "profile",
    "keys",
    "config",
    "version",
    "completions",
];

/// Refuse every root command whose name a built-in or domain subcommand
/// already takes. Names compare as clap spells subcommands (kebab case).
#[must_use]
pub fn check_collisions(plan: &CliCommandPlan, domains: &[String]) -> Vec<CommandRejection> {
    let mut out = Vec::new();
    for root in &plan.roots {
        let name = codegraph_naming::to_kebab_case(root.name());
        let with = if RESERVED_ROOT_NAMES.contains(&name.as_str()) {
            Some(format!("built-in `{name}`"))
        } else {
            domains
                .iter()
                .find(|d| {
                    codegraph_naming::to_kebab_case(&codegraph_naming::to_pascal_case(d)) == name
                })
                .map(|d| format!("domain `{d}`"))
        };
        if let Some(with) = with {
            out.push(CommandRejection::new(
                &root.path,
                RejectionReason::Collision {
                    name: root.name().to_string(),
                    with,
                },
            ));
        }
    }
    out
}

/// Build and resolve the whole command surface: every command bound to its
/// route, or every rejection at once.
///
/// # Errors
/// All rejections from the tree, the collision check and every command.
pub fn resolve_plan(
    manifest: &IfmlManifest,
    catalog: &ApiCatalog,
    domains: &[String],
) -> Result<(CliCommandPlan, Vec<ResolvedCall>), Vec<CommandRejection>> {
    let (plan, mut rejections) = CliCommandPlan::from_manifest(manifest);
    rejections.extend(check_collisions(&plan, domains));
    let mut calls = Vec::new();
    for node in plan.iter() {
        if rejections.iter().any(|r| r.path == node.path) {
            continue;
        }
        match resolve_command_endpoint(node, manifest, catalog) {
            Ok(Some(call)) => calls.push(call),
            Ok(None) => {}
            Err(mut errs) => rejections.append(&mut errs),
        }
    }
    if rejections.is_empty() {
        Ok((plan, calls))
    } else {
        Err(rejections)
    }
}
