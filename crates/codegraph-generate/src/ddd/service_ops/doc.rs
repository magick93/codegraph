//! What the OpenAPI document says about a service operation: its summary,
//! request body and responses. The match over [`ExecutionKind`] is
//! exhaustive, so a new lowering cannot be left undocumented.
//!
//! The types rendered here are documentation only; no handler builds one.

use std::collections::{BTreeMap, BTreeSet};

use codegraph_naming::{to_pascal_case, to_snake_case};

use super::types::{ChildAction, ExecutionKind, ServiceOpRoute};
use crate::ddd::body_lower::BodyPlan;
use crate::ddd::decisions::InputType;
use crate::rust_literal;

/// The documentation facts the handler template renders for one operation.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct OperationDoc {
    /// The operation's name in words (`Change status`). The `.ddd` model
    /// carries no comment on an operation.
    pub summary: String,
    /// The rendered `request_body(…)` argument; empty when the handler reads
    /// no body.
    pub request_body: String,
    /// The rendered `(status = …)` entries, one per line.
    pub responses: String,
    /// The schema types the two above name, rendered as Rust items.
    pub types: String,
}

/// The responses under construction, one description per status.
#[derive(Default)]
struct Responses {
    success: Option<(u16, String, String)>,
    /// The success response's rendered `headers(…)` argument.
    success_headers: String,
    errors: BTreeMap<u16, Vec<String>>,
    /// Refusals of the body extractor, sent as plain text.
    text_errors: Vec<(u16, &'static str)>,
    /// The operation's body is hand-written: it may refuse with any 4xx.
    hand_written: bool,
}

impl Responses {
    fn success(&mut self, status: u16, description: &str, body: String) {
        self.success = Some((status, description.to_string(), body));
    }

    fn error(&mut self, status: u16, description: impl Into<String>) {
        self.errors
            .entry(status)
            .or_default()
            .push(description.into());
    }

    fn render(&self) -> String {
        let mut out = String::new();
        if let Some((status, description, body)) = &self.success {
            out.push_str(&format!(
                "        (status = {status}, description = {}, body = {body}{}),\n",
                rust_literal::string(description),
                self.success_headers
            ));
        }
        for (status, descriptions) in &self.errors {
            out.push_str(&format!(
                "        (status = {status}, description = {}),\n",
                rust_literal::string(&descriptions.join(". "))
            ));
        }
        for (status, description) in &self.text_errors {
            // utoipa takes one entry per status.
            if self.errors.contains_key(status) {
                continue;
            }
            out.push_str(&format!(
                "        (status = {status}, description = {}, body = String),\n",
                rust_literal::string(description)
            ));
        }
        if self.hand_written {
            out.push_str(
                "        (status = \"4XX\", description = \"Refused by the operation\"),\n        \
                 (status = 500, description = \"The operation failed\"),\n",
            );
        }
        out
    }
}

/// Document `op`, once its guard and invariant blocks are attached.
#[must_use]
pub fn operation_doc(op: &ServiceOpRoute) -> OperationDoc {
    let facts = &op.render_facts;
    let entity = &facts.entity_name;
    let record = format!("{entity}Envelope");
    let prefix = format!("{entity}{}", to_pascal_case(&op.op_name));
    let boundary =
        |module: &str, dto: &str| format!("{}::dto::{module}::{dto}", facts.domain_types_crate);
    let update_dto = format!(
        "crate::domain::{}::{}::dto_update::Update{entity}Request",
        facts.domain, facts.entity_table
    );

    let mut doc = OperationDoc {
        summary: summary(&op.op_name),
        ..OperationDoc::default()
    };
    let mut responses = Responses::default();
    responses.error(403, "Not permitted for the caller");
    if op.record_load {
        responses.error(404, format!("No such {entity}"));
    }

    match &op.execution {
        ExecutionKind::Delete => {
            responses.success(200, "Deleted", "crate::api::meta::DoneEnvelope".into());
        }
        ExecutionKind::Read => responses.success(200, "The record", record),
        ExecutionKind::Update { state } => {
            doc.request_body = request(
                &format!("Option<{update_dto}>"),
                if state.is_some() {
                    "The fields to change. The operation sets the state field itself, so leave \
                     it out unless the operation is meant to choose the state."
                } else {
                    "The fields to change"
                },
            );
            responses.success(200, "The record after the operation", record);
            responses.error(400, "The body does not fit the record's update fields");
            responses.error(422, "A field value was refused");
            if state.is_some() {
                responses.error(409, "Not allowed from the record's current state");
            }
            if op.invariant_block.is_some() {
                responses.error(409, "The change would break a rule of the record");
            }
        }
        ExecutionKind::Create { plan } => {
            doc.request_body = request(body_type(plan.request_body.as_deref()), "The new record");
            responses.success(201, "Created", record);
            responses.error(422, "The body is invalid, or a field value was refused");
            if !op.create_invariant_block.is_empty() {
                responses.error(409, "The record would break one of its rules");
            }
        }
        ExecutionKind::Body { plan } => {
            document_body(plan, &prefix, record, &mut doc, &mut responses);
        }
        ExecutionKind::ChildOp {
            action, payload, ..
        } => {
            responses.error(422, "The body is invalid, or a field value was refused");
            match action {
                ChildAction::Add => {
                    // The parent is loaded, not the element.
                    if !op.record_load {
                        responses.error(404, "No such parent record");
                    }
                    let ty = match payload {
                        Some(payload) => body_type(payload.request_body.as_deref()).to_string(),
                        None => format!("Create{entity}Body"),
                    };
                    doc.request_body = request(&ty, "The element to add");
                    responses.success(200, "The added element", record);
                }
                ChildAction::Save => {
                    let ty = match payload {
                        Some(payload) => body_type(payload.request_body.as_deref()).to_string(),
                        None => {
                            responses.error(400, "The body does not fit the element's fields");
                            format!("Option<{update_dto}>")
                        }
                    };
                    doc.request_body = request(&ty, "The fields to change");
                    responses.success(200, "The saved element", record);
                }
                ChildAction::Remove => {
                    responses.success(200, "Removed", "crate::api::meta::DoneEnvelope".into());
                }
            }
        }
        ExecutionKind::ContainedAdd { request_type, .. } => {
            doc.request_body = request(request_type, "The row to add");
            responses.success(201, "The record with the added row", record);
            if !op.record_load {
                responses.error(404, format!("No such {entity}"));
            }
            responses.error(422, "The row is invalid");
        }
        ExecutionKind::ProjectionRead { plan } => {
            let dto = boundary(&plan.module, &plan.projection);
            doc.types
                .push_str(&envelope(&prefix, &dto, plan.collection));
            responses.success(200, "The result", format!("{prefix}Envelope"));
        }
        ExecutionKind::SqlRead { plan } => {
            let dto = boundary(&plan.module, &plan.dto);
            doc.types
                .push_str(&envelope(&prefix, &dto, plan.returns_many));
            if !plan.params.is_empty() {
                let name = format!("{prefix}Body");
                let fields = plan
                    .params
                    .iter()
                    .map(|p| (p.wire.clone(), p.rust_type.clone()))
                    .collect::<Vec<_>>();
                doc.types
                    .push_str(&object(&name, "The query's parameters.", &fields));
                doc.request_body = request(&name, "The query's parameters, by name");
                responses.error(422, "A parameter is missing or invalid");
            }
            responses.success(200, "The result", format!("{prefix}Envelope"));
            if !plan.returns_many {
                responses.error(404, "The query found nothing");
            }
            responses.error(405, "Neither the QUERY nor the POST method");
        }
        ExecutionKind::Evaluate { plan } => {
            doc.types.push_str(&envelope(
                &prefix,
                &boundary(&plan.module, &plan.dto),
                false,
            ));
            let inputs = decision_inputs(op);
            if !inputs.is_empty() {
                let name = format!("{prefix}Body");
                doc.types.push_str(&members_object(
                    &name,
                    "Values to evaluate with in place of the stored ones.",
                    &inputs,
                ));
                doc.request_body = request(
                    &format!("Option<{name}>"),
                    "Values to evaluate with in place of the stored ones. Nothing is saved.",
                );
            }
            responses.success(200, "The decision's result", format!("{prefix}Envelope"));
            responses.error(405, "Neither the QUERY nor the POST method");
            responses.error(
                422,
                "A value has the wrong type, an input could not be read, or the decision has no \
                 result for these values",
            );
            responses.error(500, "The record could not be read");
            responses.text_errors = vec![
                (400, "The body is not valid JSON"),
                (413, "The body is too large"),
                (415, "The body is not sent as application/json"),
            ];
        }
        ExecutionKind::Composite { plan } => {
            doc.request_body = request(&plan.request_struct, "One input per step");
            let name = format!("{prefix}Result");
            let fields = plan
                .steps
                .iter()
                .map(|step| (step.key.clone(), step.response_type.clone()))
                .collect::<Vec<_>>();
            doc.types
                .push_str(&object(&name, "The record each step created.", &fields));
            doc.types.push_str(&envelope(&prefix, &name, false));
            responses.success(
                201,
                "Created: one record per step",
                format!("{prefix}Envelope"),
            );
            responses.error(
                409,
                "A step conflicts with a stored record; nothing was written",
            );
            responses.error(422, "A step's input is invalid; nothing was written");
        }
        ExecutionKind::Manual {
            state, background, ..
        } => {
            doc.request_body = request(
                "Option<serde_json::Value>",
                "Read by the operation's hand-written body, which defines its fields",
            );
            let (name, meta) = if background.is_some() {
                (format!("{prefix}JobEnvelope"), "JobMeta")
            } else {
                (format!("{prefix}Envelope"), "OperationMeta")
            };
            doc.types.push_str(&format!(
                concat!(
                    "/// The record the operation worked on.\n",
                    "#[derive(utoipa::ToSchema)]\n",
                    "pub struct {name} {{\n",
                    "    pub data: {record},\n",
                    "    pub meta: crate::api::meta::{meta},\n",
                    "}}\n",
                ),
                name = name,
                record = record_type(op),
                meta = meta,
            ));
            if background.is_some() {
                responses.success(
                    202,
                    "Accepted: the operation runs in the background and records its outcome on \
                     the record",
                    name,
                );
                responses.success_headers = ", headers((\"Location\" = String, description = \
                     \"Where to read the operation's status\"), (\"Retry-After\" = u32, description \
                     = \"Seconds to wait before reading it\"))"
                    .to_string();
            } else {
                responses.success(200, "The record after the operation", name);
                responses.hand_written = true;
            }
            if state.is_some() {
                responses.error(409, "Not allowed from the record's current state");
                if op.invariant_block.is_some() {
                    responses.error(409, "The change would break a rule of the record");
                }
            }
        }
        ExecutionKind::Seam { .. } => {
            responses.error(501, "The operation is not implemented");
        }
    }
    for raise in &op.raise_responses {
        responses.error(
            raise.status,
            format!("The operation raised {}", raise.errors),
        );
    }
    doc.responses = responses.render();
    doc
}

/// A `.ddd` statement body: its parameters, its result and what it raises.
fn document_body(
    plan: &BodyPlan,
    prefix: &str,
    record: String,
    doc: &mut OperationDoc,
    responses: &mut Responses,
) {
    match plan.params.as_slice() {
        [] => {}
        [only] if only.direct_body => {
            let ty = body_type(only.request_body.as_deref());
            let ty = if only.optional {
                format!("Option<{ty}>")
            } else {
                ty.to_string()
            };
            doc.request_body = request(&ty, "The operation's input");
        }
        params => {
            let name = format!("{prefix}Body");
            let fields = params
                .iter()
                .map(|p| (p.name.clone(), p.rust_type.clone()))
                .collect::<Vec<_>>();
            doc.types
                .push_str(&object(&name, "The operation's parameters.", &fields));
            doc.request_body = request(&name, "The operation's parameters, by name");
        }
    }
    if !plan.params.is_empty() {
        responses.error(400, "A parameter is missing or invalid");
    }
    if plan.returns_value {
        responses.success(
            200,
            "The value the operation returns",
            "crate::api::meta::ValueEnvelope".into(),
        );
    } else {
        responses.success(200, "The record after the operation", record);
    }
    if plan.saves || plan.state.is_some() {
        responses.error(422, "A field value was refused");
    }
    if plan.state.is_some() {
        responses.error(409, "Not allowed from the record's current state");
    }
    for raise in &plan.responses {
        responses.error(
            raise.status,
            format!("The operation raised {}", raise.errors),
        );
    }
}

/// `changeStatus` as `Change status`.
fn summary(name: &str) -> String {
    let words = to_snake_case(name).replace('_', " ");
    let mut chars = words.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect()
    })
}

fn request(ty: &str, description: &str) -> String {
    format!(
        "request_body(content = {ty}, description = {})",
        rust_literal::string(description)
    )
}

fn body_type(boundary: Option<&str>) -> &str {
    boundary.unwrap_or("serde_json::Value")
}

fn record_type(op: &ServiceOpRoute) -> String {
    let facts = &op.render_facts;
    format!(
        "crate::domain::{}::{}::dto_response::{}Response",
        facts.domain, facts.entity_table, facts.entity_name
    )
}

/// `{prefix}Envelope`: `data` holding one `ty`, or a list of them.
fn envelope(prefix: &str, ty: &str, many: bool) -> String {
    let data = if many {
        format!("Vec<{ty}>")
    } else {
        ty.to_string()
    };
    format!(
        concat!(
            "/// The operation's result.\n",
            "#[derive(utoipa::ToSchema)]\n",
            "pub struct {prefix}Envelope {{\n",
            "    pub data: {data},\n",
            "    pub meta: crate::api::meta::Meta,\n",
            "}}\n",
        ),
        prefix = prefix,
        data = data,
    )
}

/// One member of a documented object.
struct Member {
    key: String,
    /// The Rust type; an `Option` member is not required.
    ty: String,
    /// The member may be left out, but `null` is refused.
    refuses_null: bool,
}

/// An object schema with `(JSON key, Rust type)` members. An `Option` member
/// is not required.
fn object(name: &str, doc: &str, fields: &[(String, String)]) -> String {
    let members: Vec<Member> = fields
        .iter()
        .map(|(key, ty)| Member {
            key: key.clone(),
            ty: ty.clone(),
            refuses_null: false,
        })
        .collect();
    members_object(name, doc, &members)
}

fn members_object(name: &str, doc: &str, members: &[Member]) -> String {
    let mut out = format!("/// {doc}\n#[derive(utoipa::ToSchema)]\npub struct {name} {{\n");
    for (index, member) in members.iter().enumerate() {
        out.push_str(&format!(
            "    #[schema(rename = {}{})]\n    pub field_{index}: {},\n",
            rust_literal::string(&member.key),
            if member.refuses_null {
                ", nullable = false"
            } else {
                ""
            },
            member.ty,
        ));
    }
    out.push_str("}\n");
    out
}

/// The record fields the operation's decisions read, which a request may
/// override. A value an earlier decision, a read model or a manual function
/// supplies is not one of them.
///
/// A field that a read model or a manual function takes as a parameter has
/// the parameter's type, because the handler parses the value into it. Any
/// other field has the decision input's type.
fn decision_inputs(op: &ServiceOpRoute) -> Vec<Member> {
    let mut exported = BTreeSet::new();
    let mut inputs: BTreeMap<&str, Option<&InputType>> = BTreeMap::new();
    let mut parameters: BTreeMap<&str, &str> = BTreeMap::new();
    for call in &op.decision_calls {
        let supplied: BTreeSet<&str> = call
            .providers
            .iter()
            .flat_map(|provider| {
                std::iter::once(provider.input.as_str())
                    .chain(provider.sql_members.iter().map(|(_, input)| input.as_str()))
            })
            .collect();
        for (input, wire) in &call.inputs {
            if !supplied.contains(input.as_str()) && !exported.contains(wire.as_str()) {
                let ty = inputs.entry(wire).or_default();
                *ty = ty.or(call.input_types.get(wire));
            }
        }
        for (_, wire, ty) in call.providers.iter().flat_map(|provider| &provider.args) {
            if !exported.contains(wire.as_str()) {
                parameters.entry(wire).or_insert(ty);
            }
        }
        exported.extend(call.exports.iter().map(|(_, _, key)| key.as_str()));
    }
    let codelist = |name: &str| format!("{}::codelist::{name}", op.render_facts.domain_types_crate);
    let keys: BTreeSet<&str> = inputs.keys().chain(parameters.keys()).copied().collect();
    keys.into_iter()
        .map(|key| {
            let (ty, refuses_null) = match parameters.get(key) {
                Some(ty) if ty.starts_with("Option<") => ((*ty).to_string(), false),
                Some(ty) => (format!("Option<{ty}>"), true),
                None => {
                    let ty = match inputs.get(key).copied().flatten() {
                        Some(InputType::Rust(ty)) => ty.clone(),
                        Some(InputType::Codelist(name)) => codelist(name),
                        None => "serde_json::Value".to_string(),
                    };
                    (format!("Option<{ty}>"), false)
                }
            };
            Member {
                key: key.to_string(),
                ty,
                refuses_null,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ddd::service_ops::render::test_support::{matrix_facts, route};
    use crate::ddd::service_ops::types::{SqlReadParam, SqlReadPlan};

    fn doc(op_name: &str, execution: ExecutionKind, record_load: bool) -> OperationDoc {
        operation_doc(&route(
            "TaskService",
            op_name,
            matrix_facts(),
            execution,
            record_load,
        ))
    }

    fn sql(params: Vec<SqlReadParam>, returns_many: bool) -> ExecutionKind {
        ExecutionKind::SqlRead {
            plan: SqlReadPlan {
                repository: "TaskRepository".into(),
                operation: "historyFor".into(),
                finder: "history_for".into(),
                params,
                returns_many,
                module: "common".into(),
                dto: "TaskRow".into(),
            },
        }
    }

    #[test]
    fn a_save_takes_the_update_fields_and_returns_the_record() {
        let doc = doc("changeStatus", ExecutionKind::Update { state: None }, true);
        assert_eq!(doc.summary, "Change status");
        assert!(
            doc.request_body.contains(
                "content = Option<crate::domain::common::task::dto_update::UpdateTaskRequest>"
            ),
            "{}",
            doc.request_body
        );
        assert!(
            doc.responses.contains("(status = 200")
                && doc.responses.contains("body = TaskEnvelope")
        );
        for status in [400, 403, 404, 422] {
            assert!(
                doc.responses.contains(&format!("(status = {status},")),
                "{}",
                doc.responses
            );
        }
    }

    #[test]
    fn a_checked_sql_read_names_its_parameters() {
        let doc = doc(
            "history",
            sql(
                vec![SqlReadParam {
                    wire: "asOf".into(),
                    local: "as_of".into(),
                    rust_type: "chrono::NaiveDate".into(),
                }],
                true,
            ),
            false,
        );
        assert!(doc.request_body.contains("content = TaskHistoryBody"));
        assert!(
            doc.types
                .contains("#[schema(rename = \"asOf\")]\n    pub field_0: chrono::NaiveDate,"),
            "{}",
            doc.types
        );
        assert!(
            doc.types
                .contains("pub data: Vec<domain_types::dto::common::TaskRow>")
        );
        assert!(!doc.responses.contains("(status = 404"));
    }

    #[test]
    fn a_read_without_parameters_has_no_body() {
        let doc = doc("latest", sql(Vec::new(), false), false);
        assert_eq!(doc.request_body, "");
        assert!(doc.responses.contains("(status = 404"));
    }

    #[test]
    fn a_seam_promises_no_success() {
        let doc = doc(
            "forecast",
            ExecutionKind::Seam {
                reason: "search".into(),
            },
            true,
        );
        assert_eq!(doc.request_body, "");
        assert!(!doc.responses.contains("(status = 2"), "{}", doc.responses);
        assert!(doc.responses.contains("(status = 501"));
    }

    #[test]
    fn a_preview_lists_its_refusals_and_types_its_overrides() {
        use crate::ddd::decisions::{DecisionCall, InputProvider};
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        let mut op = route(
            "TaskService",
            "preview",
            matrix_facts(),
            ExecutionKind::Evaluate {
                plan: crate::ddd::service_ops::types::EvaluatePlan {
                    module: "common".into(),
                    dto: "Preview".into(),
                    members: vec![],
                    wire_keys: vec![],
                },
            },
            true,
        );
        op.decision_calls = vec![DecisionCall {
            inputs: vec![
                pair("points", "points"),
                pair("status", "status"),
                pair("shape", "shape"),
                pair("ownerId", "owner_id"),
                pair("peers", "peers"),
            ],
            input_types: BTreeMap::from([
                ("points".into(), InputType::Rust("i64".into())),
                ("status".into(), InputType::Codelist("TaskStatus".into())),
                ("owner_id".into(), InputType::Rust("String".into())),
            ]),
            providers: vec![InputProvider {
                input: "peers".into(),
                args: vec![
                    ("owner".into(), "owner_id".into(), "uuid::Uuid".into()),
                    ("note".into(), "note".into(), "Option<String>".into()),
                ],
                ..InputProvider::default()
            }],
            ..DecisionCall::default()
        }];
        let doc = operation_doc(&op);
        for status in [400, 403, 404, 405, 413, 415, 422, 500] {
            assert_eq!(
                doc.responses
                    .matches(&format!("(status = {status},"))
                    .count(),
                1,
                "{status}: {}",
                doc.responses
            );
        }
        for member in [
            "#[schema(rename = \"points\")]\n    pub field_2: Option<i64>,",
            "pub field_4: Option<domain_types::codelist::TaskStatus>,",
            // The input's declaration names no type the document can state.
            "#[schema(rename = \"shape\")]\n    pub field_3: Option<serde_json::Value>,",
            // The read model's parameter type wins: the handler parses into it.
            "#[schema(rename = \"owner_id\", nullable = false)]\n    pub field_1: Option<uuid::Uuid>,",
            "#[schema(rename = \"note\")]\n    pub field_0: Option<String>,",
        ] {
            assert!(doc.types.contains(member), "{member}\n{}", doc.types);
        }
        assert!(!doc.types.contains("\"peers\""), "{}", doc.types);
    }

    /// utoipa refuses a repeated status.
    #[test]
    fn a_raised_error_shares_the_status_it_has_in_common() {
        let mut op = route(
            "TaskService",
            "find",
            matrix_facts(),
            ExecutionKind::Read,
            true,
        );
        op.raise_responses = vec![crate::ddd::body_lower::BodyRaiseResponse {
            status: 404,
            errors: "NotFound".into(),
        }];
        let doc = operation_doc(&op);
        assert_eq!(doc.responses.matches("status = 404").count(), 1);
        assert!(doc.responses.contains("The operation raised NotFound"));
    }
}
