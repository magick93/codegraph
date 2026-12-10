//! The `codegraph.ui/1` view: the resolved IFML interaction model, with
//! the graph's opaque `*_json` strings parsed into typed fields.

use std::collections::{HashMap, HashSet};

use codegraph_type_contracts::{ScalarType, TypeExpr};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ViewName, ViewType, view_id};
use crate::error::GraphError;
use crate::traits::GraphQuerier;
use crate::types::{
    DataBindingResolution, EventNode, ModuleDefinitionNode, ParameterDefinitionNode,
    ViewComponentNode, ViewContainerNode,
};

/// The `codegraph.ui/1` view document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiView {
    pub view: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<UiModule>,
    pub containers: Vec<UiContainer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<UiAction>,
    pub flows: Vec<UiFlow>,
}

impl UiView {
    pub const VIEW: &'static str = "codegraph.ui/1";
}

/// A typed parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiParameter {
    pub id: String,
    pub name: ViewName,
    #[serde(rename = "type")]
    pub ty: ViewType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
}

/// A guard or binding expression: its source text and, when ingest
/// serialised one, its phero-expr AST.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiExpression {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ast: Option<Value>,
}

/// A reusable interaction module (`module "Name" { ... }`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiModule {
    pub id: String,
    pub name: ViewName,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<UiParameter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<UiParameter>,
}

/// A view container (page, XOR group or modal).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiContainer {
    pub id: String,
    pub name: ViewName,
    pub kind: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_landmark: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<UiParameter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<UiExpression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
    pub components: Vec<UiComponent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<UiEvent>,
}

/// A view component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiComponent {
    pub id: String,
    pub name: ViewName,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<UiDataBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<UiExpression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<UiEvent>,
}

/// A component's resolved binding to domain data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiDataBinding {
    pub entity: String,
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
}

/// An event on a container or component.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiEvent {
    pub id: String,
    pub name: ViewName,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard: Option<UiExpression>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<String>,
}

/// A declared action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAction {
    pub id: String,
    pub name: ViewName,
}

/// A flow from an event to a container (navigation), a component (data)
/// or an action.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiFlow {
    pub id: String,
    pub kind: String,
    pub event: String,
    pub target: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameter_bindings: Vec<UiParameterBinding>,
}

/// One target parameter of a flow and the expression that fills it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiParameterBinding {
    pub to: String,
    pub value: UiExpression,
}

/// Build the UI view from the graph. Returns the view and a diagnostic for
/// each stored payload that did not parse.
pub async fn ui_view(db: &dyn GraphQuerier) -> Result<(UiView, Vec<String>), GraphError> {
    let mut diagnostics = Vec::new();
    let bindings = db.get_data_bindings().await?;

    let raw_containers = db.get_ifml_view_containers().await?;
    let mut parent_of: HashMap<String, String> = HashMap::new();
    for vc in &raw_containers {
        for child in db.get_ifml_container_children(&vc.name).await? {
            parent_of.insert(child.name, vc.name.clone());
        }
    }
    let mut containers = Vec::new();
    for vc in &raw_containers {
        containers.push(container_view(db, vc, parent_of.get(&vc.name), &bindings).await?);
    }

    let modules = db
        .get_ifml_modules()
        .await?
        .iter()
        .map(|module| module_view(module, &mut diagnostics))
        .collect();
    let actions = db
        .get_ifml_actions()
        .await?
        .into_iter()
        .map(|action| UiAction {
            id: view_id("action", &[&action.name]),
            name: ViewName::from_identifier(&action.name),
        })
        .collect();
    let flows = flows(db, &mut diagnostics).await?;

    Ok((
        UiView {
            view: UiView::VIEW.into(),
            modules,
            containers,
            actions,
            flows,
        },
        diagnostics,
    ))
}

async fn container_view(
    db: &dyn GraphQuerier,
    vc: &ViewContainerNode,
    parent: Option<&String>,
    bindings: &[DataBindingResolution],
) -> Result<UiContainer, GraphError> {
    let owner = view_id("container", &[&vc.name]);
    let parameters = db
        .get_parameters_for_view(&vc.name)
        .await?
        .iter()
        .map(|param| parameter_view(param, &owner))
        .collect();
    let mut components = Vec::new();
    for comp in db.get_ifml_view_components(&vc.name).await? {
        components.push(component_view(db, &comp, bindings).await?);
    }
    let events = events_view(db.get_ifml_events(&format!("vc:{}", vc.name)).await?);
    Ok(UiContainer {
        id: owner,
        name: name_with_label(&vc.name, vc.label.as_deref()),
        kind: if vc.is_modal {
            "modal"
        } else if vc.is_xor {
            "xor"
        } else {
            "page"
        }
        .into(),
        is_default: vc.is_default,
        is_landmark: vc.is_landmark,
        parent: parent.map(|p| view_id("container", &[p])),
        parameters,
        guard: expression(
            vc.conditional_expression.as_deref(),
            vc.expr_json.as_deref(),
        ),
        roles: vc.roles.clone().unwrap_or_default(),
        requires: vc.requires.clone().unwrap_or_default(),
        components,
        events,
    })
}

async fn component_view(
    db: &dyn GraphQuerier,
    comp: &ViewComponentNode,
    bindings: &[DataBindingResolution],
) -> Result<UiComponent, GraphError> {
    let binding = bindings
        .iter()
        .find(|b| b.component == comp.name)
        .map(|b| UiDataBinding {
            entity: view_id("entity", &[&b.entity_title]),
            fields: b
                .fields
                .iter()
                .map(|field| view_id("property", &[&b.entity_title, field]))
                .collect(),
            operation: b
                .api_operation
                .as_ref()
                .map(|op| view_id("operation", &[op])),
        });
    Ok(UiComponent {
        id: view_id("component", &[&comp.name]),
        name: ViewName::from_identifier(&comp.name),
        kind: comp.component_type.clone(),
        mode: comp.mode.clone(),
        binding,
        guard: expression(
            comp.conditional_expression.as_deref(),
            comp.expr_json.as_deref(),
        ),
        events: events_view(db.get_ifml_events(&format!("comp:{}", comp.name)).await?),
    })
}

fn events_view(events: Vec<EventNode>) -> Vec<UiEvent> {
    events
        .into_iter()
        .map(|event| UiEvent {
            id: view_id("event", &[&event.name]),
            name: ViewName::from_identifier(&event.name),
            kind: event.event_type,
            guard: expression(
                event.conditional_expression.as_deref(),
                event.expr_json.as_deref(),
            ),
            requires: event.requires,
        })
        .collect()
}

async fn flows(
    db: &dyn GraphQuerier,
    diagnostics: &mut Vec<String>,
) -> Result<Vec<UiFlow>, GraphError> {
    let mut flows = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |flow: UiFlow| {
        if seen.insert(flow.id.clone()) {
            flows.push(flow);
        }
    };
    for nav in db.get_ifml_navigation_flows().await? {
        let target = view_id("container", &[&nav.target]);
        let parameter_bindings = nav
            .target_param_binding
            .as_deref()
            .map(|json| parameter_bindings(json, &target, diagnostics))
            .unwrap_or_default();
        push(UiFlow {
            id: view_id("flow", &[&nav.event, &nav.target]),
            kind: "navigation".into(),
            event: view_id("event", &[&nav.event]),
            target,
            parameter_bindings,
        });
    }
    for (event, component, _, _) in db.get_ifml_data_flows().await? {
        push(UiFlow {
            id: view_id("flow", &[&event, &component]),
            kind: "data".into(),
            event: view_id("event", &[&event]),
            target: view_id("component", &[&component]),
            parameter_bindings: vec![],
        });
    }
    for (event, action) in db.get_ifml_action_triggers().await? {
        push(UiFlow {
            id: view_id("flow", &[&event, &action]),
            kind: "action".into(),
            event: view_id("event", &[&event]),
            target: view_id("action", &[&action]),
            parameter_bindings: vec![],
        });
    }
    Ok(flows)
}

/// A navigation's stored `{"param": "expression"}` binding.
fn parameter_bindings(
    json: &str,
    target: &str,
    diagnostics: &mut Vec<String>,
) -> Vec<UiParameterBinding> {
    let Ok(Value::Object(pairs)) = serde_json::from_str::<Value>(json) else {
        diagnostics.push(format!("{target}: unparsable parameter binding `{json}`"));
        return vec![];
    };
    let owner = &target["container:".len()..];
    pairs
        .into_iter()
        .map(|(param, value)| UiParameterBinding {
            to: view_id("parameter", &[owner, &param]),
            value: UiExpression {
                source: value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_string),
                ast: None,
            },
        })
        .collect()
}

fn module_view(module: &ModuleDefinitionNode, diagnostics: &mut Vec<String>) -> UiModule {
    let id = view_id("module", &[&module.name]);
    let mut decls = |json: Option<&String>, direction: &str| -> Vec<UiParameter> {
        let Some(json) = json else {
            return vec![];
        };
        match serde_json::from_str::<Vec<ParameterDecl>>(json) {
            Ok(decls) => decls
                .into_iter()
                .map(|decl| UiParameter {
                    id: view_id("parameter", &[&module.name, &decl.name]),
                    name: ViewName::from_identifier(&decl.name),
                    ty: (&type_ref(&decl.type_ref)).into(),
                    direction: Some(direction.into()),
                })
                .collect(),
            Err(err) => {
                diagnostics.push(format!("{id}: unparsable {direction} parameters: {err}"));
                vec![]
            }
        }
    };
    let inputs = decls(module.inputs_json.as_ref(), "in");
    let outputs = decls(module.outputs_json.as_ref(), "out");
    UiModule {
        id,
        name: ViewName::from_identifier(&module.name),
        inputs,
        outputs,
    }
}

/// The phero-ir `ParameterDecl` wire shape stored in `inputs_json` /
/// `outputs_json` (its `default` is not carried into the view).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParameterDecl {
    name: String,
    type_ref: String,
}

fn parameter_view(param: &ParameterDefinitionNode, owner: &str) -> UiParameter {
    UiParameter {
        id: view_id(
            "parameter",
            &[&owner[owner.find(':').map_or(0, |i| i + 1)..], &param.name],
        ),
        name: ViewName::from_identifier(&param.name),
        ty: (&type_ref(&param.type_ref)).into(),
        direction: match param.direction.to_ascii_lowercase().as_str() {
            "in" | "input" => Some("in".into()),
            "out" | "output" => Some("out".into()),
            _ => None,
        },
    }
}

/// An IFML type reference: a primitive name, else an entity reference.
fn type_ref(name: &str) -> TypeExpr {
    match ScalarType::from_name(name) {
        Some(scalar) => TypeExpr::Scalar(scalar),
        None => TypeExpr::Ref {
            target: name.to_string(),
            kind: None,
            args: vec![],
        },
    }
}

fn expression(source: Option<&str>, ast_json: Option<&str>) -> Option<UiExpression> {
    let ast = ast_json.and_then(|json| serde_json::from_str::<Value>(json).ok());
    if source.is_none() && ast.is_none() {
        return None;
    }
    Some(UiExpression {
        source: source.unwrap_or_default().to_string(),
        ast,
    })
}

fn name_with_label(name: &str, label: Option<&str>) -> ViewName {
    let view_name = ViewName::from_identifier(name);
    match label {
        Some(label) => view_name.with_display(label),
        None => view_name,
    }
}
