//! Unit tests for the modeled CLI plane (issue #992). The fixture is
//! pherolang's own `examples/artifacts/cli.manifest.json` (format v3) at
//! the pinned rev; the catalog is built by hand so each precedence branch
//! is exercised without a graph.

use std::collections::{BTreeMap, BTreeSet};

use phero_ir::ifml::{
    CommandArgument, CommandOption, CommandOutput, CommandPrompt, EventType, Expression, PromptKind,
};
use phero_ir::ifml_manifest::{
    IfmlManifest, ManifestAction, ManifestCommand, ManifestEdge, ManifestEdgeKind,
    ManifestEdgeSource, ResolvedName,
};

use super::*;
use crate::ddd::service_ops::{EvaluatePlan, ExecutionKind, ProjectionReadPlan, SqlReadPlan};

const BASE: &str = "/api/v1/support/ticket";

fn upstream() -> IfmlManifest {
    serde_json::from_str(include_str!("testdata/cli.manifest.json"))
        .expect("the pinned upstream cli manifest parses")
}

fn path(segments: &[&str]) -> Vec<String> {
    segments.iter().map(|s| (*s).to_string()).collect()
}

fn command(segments: &[&str]) -> ManifestCommand {
    ManifestCommand {
        path: path(segments),
        description: None,
        arguments: Vec::new(),
        options: Vec::new(),
        prompts: Vec::new(),
        requires: Vec::new(),
        condition: None,
        output: None,
    }
}

fn arg(name: &str, type_ref: &str) -> CommandArgument {
    CommandArgument {
        name: name.into(),
        type_ref: type_ref.into(),
        description: None,
    }
}

fn opt(name: &str, type_ref: &str) -> CommandOption {
    CommandOption {
        name: name.into(),
        type_ref: type_ref.into(),
        default: None,
        description: None,
    }
}

fn prompt(name: &str, kind: PromptKind) -> CommandPrompt {
    CommandPrompt {
        name: name.into(),
        kind,
        default: None,
        description: None,
    }
}

fn run_edge(segments: &[&str], target: &str, bindings: Vec<(&str, Expression)>) -> ManifestEdge {
    ManifestEdge {
        source: ManifestEdgeSource::Command {
            path: path(segments),
        },
        trigger: EventType::Custom("run".into()),
        requires: Vec::new(),
        condition: None,
        kind: ManifestEdgeKind::Action,
        target: target.into(),
        bindings: bindings
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
    }
}

fn action(name: &str, entity: Option<&str>) -> ManifestAction {
    ManifestAction {
        name: name.into(),
        target: entity.map(str::to_string),
        resolved_target: entity.map(|e| ResolvedName {
            package: "nz.example.support".into(),
            name: e.into(),
        }),
    }
}

fn manifest(
    commands: Vec<ManifestCommand>,
    edges: Vec<ManifestEdge>,
    actions: Vec<ManifestAction>,
) -> IfmlManifest {
    let mut m = upstream();
    m.commands = commands;
    m.edges = edges;
    m.actions = actions;
    m
}

fn input(name: &str, type_ref: &str, required: bool) -> OpInput {
    OpInput {
        name: name.into(),
        type_ref: type_ref.into(),
        required,
        record: false,
    }
}

fn service_op(name: &str, address: OpAddress, inputs: Vec<OpInput>) -> OpFacts {
    let snake = codegraph_naming::to_snake_case(name);
    OpFacts {
        kind: OpKind::Service {
            service: "TicketService".into(),
        },
        name: name.into(),
        address,
        method: OpMethod::Post,
        route: match address {
            OpAddress::Collection => format!("{BASE}/actions/{snake}"),
            OpAddress::Instance => format!("{BASE}/{{id}}/actions/{snake}"),
        },
        inputs,
        seam: None,
    }
}

fn catalog(ops: Vec<OpFacts>) -> ApiCatalog {
    let mut enums = BTreeMap::new();
    enums.insert(
        "TicketState".to_string(),
        vec!["open".into(), "closed".into()],
    );
    ApiCatalog {
        entities: BTreeMap::from([(
            "Ticket".to_string(),
            EntityFacts {
                class: "Ticket".into(),
                title: "TicketType".into(),
                domain: "support".into(),
                base_path: BASE.into(),
                ops,
                protected: vec!["close".into()],
            },
        )]),
        functions: Vec::new(),
        types: TypeUniverse {
            enums,
            entities: BTreeSet::from(["Ticket".to_string(), "User".to_string()]),
            type_suffix: "Type".into(),
        },
    }
}

/// Resolve the one command at `segments` and return the rejection text.
fn rejected(m: &IfmlManifest, cat: &ApiCatalog, segments: &[&str]) -> Vec<String> {
    let (plan, _) = CliCommandPlan::from_manifest(m);
    let node = plan
        .iter()
        .find(|n| n.path == path(segments))
        .expect("command in plan");
    resolve_command_endpoint(node, m, cat)
        .expect_err("rejected")
        .iter()
        .map(ToString::to_string)
        .collect()
}

fn resolved(m: &IfmlManifest, cat: &ApiCatalog, segments: &[&str]) -> ResolvedCall {
    let (plan, rejections) = CliCommandPlan::from_manifest(m);
    assert!(rejections.is_empty(), "{rejections:?}");
    let node = plan
        .iter()
        .find(|n| n.path == path(segments))
        .expect("command in plan");
    resolve_command_endpoint(node, m, cat)
        .unwrap_or_else(|e| panic!("{e:?}"))
        .expect("runnable command")
}

// ── plan ────────────────────────────────────────────────────────────────

#[test]
fn plan_rebuilds_the_tree_from_the_upstream_manifest() {
    let (plan, rejections) = CliCommandPlan::from_manifest(&upstream());
    assert!(rejections.is_empty(), "{rejections:?}");
    assert_eq!(plan.roots.len(), 1);
    let tickets = &plan.roots[0];
    assert_eq!(tickets.path, path(&["tickets"]));
    assert_eq!(tickets.run.as_ref().unwrap().action, "ListTickets");
    assert_eq!(tickets.output, Some(CommandOutput::Table));
    assert_eq!(tickets.requires, vec!["Agent".to_string()]);
    let names: Vec<&str> = tickets.children.iter().map(CliCommandNode::name).collect();
    assert_eq!(names, ["show", "claim", "refund"]);
    let show = &tickets.children[0];
    assert_eq!(show.output, Some(CommandOutput::Details));
    assert_eq!(show.run.as_ref().unwrap().action, "GetTicket");
    let claim = &tickets.children[1];
    assert_eq!(
        claim.run.as_ref().unwrap().condition.as_deref(),
        Some("agent.active")
    );
    let refund = &tickets.children[2];
    assert_eq!(refund.prompts.len(), 2);
    assert_eq!(
        refund.run.as_ref().unwrap().condition.as_deref(),
        Some("amount > 0")
    );
    let order: Vec<Vec<String>> = plan.iter().map(|n| n.path.clone()).collect();
    assert_eq!(
        order,
        vec![
            path(&["tickets"]),
            path(&["tickets", "show"]),
            path(&["tickets", "claim"]),
            path(&["tickets", "refund"]),
        ]
    );
}

#[test]
fn plan_is_deterministic() {
    let a = CliCommandPlan::from_manifest(&upstream());
    let b = CliCommandPlan::from_manifest(&upstream());
    assert_eq!(a, b);
}

#[test]
fn a_leaf_without_a_run_handler_is_rejected() {
    let m = manifest(vec![command(&["noop"])], vec![], vec![]);
    let (_, rejections) = CliCommandPlan::from_manifest(&m);
    let text: Vec<String> = rejections.iter().map(ToString::to_string).collect();
    assert_eq!(
        text,
        ["command `noop`: the command has no subcommands and no `on run -> action(...)` handler"]
    );
}

#[test]
fn a_group_without_a_run_handler_renders_help_only() {
    let m = manifest(
        vec![command(&["admin"]), command(&["admin", "list"])],
        vec![run_edge(&["admin", "list"], "ListTickets", vec![])],
        vec![action("ListTickets", Some("Ticket"))],
    );
    let cat = catalog(vec![service_op(
        "listTickets",
        OpAddress::Collection,
        vec![],
    )]);
    let (plan, rejections) = CliCommandPlan::from_manifest(&m);
    assert!(rejections.is_empty());
    assert!(plan.roots[0].is_group());
    assert_eq!(
        resolve_command_endpoint(&plan.roots[0], &m, &cat).unwrap(),
        None
    );
}

#[test]
fn two_run_handlers_are_rejected() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "A", vec![]), run_edge(&["x"], "B", vec![])],
        vec![],
    );
    let (_, rejections) = CliCommandPlan::from_manifest(&m);
    assert_eq!(
        rejections[0].to_string(),
        "command `x`: the command has 2 `on run` handlers (`A`, `B`); declare exactly one"
    );
}

#[test]
fn a_navigate_run_handler_is_rejected() {
    let mut edge = run_edge(&["x"], "SomeView", vec![]);
    edge.kind = ManifestEdgeKind::Navigate;
    let m = manifest(vec![command(&["x"])], vec![edge], vec![]);
    let (_, rejections) = CliCommandPlan::from_manifest(&m);
    assert_eq!(
        rejections[0].to_string(),
        "command `x`: `on run` must invoke `action(...)`, not `navigate(...)`"
    );
}

#[test]
fn a_custom_output_is_rejected() {
    let mut cmd = command(&["x"]);
    cmd.output = Some(CommandOutput::Custom("chart".into()));
    let m = manifest(vec![cmd], vec![run_edge(&["x"], "A", vec![])], vec![]);
    let (_, rejections) = CliCommandPlan::from_manifest(&m);
    assert_eq!(
        rejections[0].to_string(),
        "command `x`: `output: chart` is not a supported output kind (table, details, json, none)"
    );
}

// ── operation choice ────────────────────────────────────────────────────

#[test]
fn an_undeclared_action_is_rejected() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Ghost", vec![])],
        vec![],
    );
    assert_eq!(
        rejected(&m, &catalog(vec![]), &["x"]),
        ["command `x` (action `Ghost`): the action is not declared in the IFML model"]
    );
}

#[test]
fn an_action_without_a_target_is_rejected() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Free", vec![])],
        vec![action("Free", None)],
    );
    assert_eq!(
        rejected(&m, &catalog(vec![]), &["x"]),
        [
            "command `x` (action `Free`): the action declares no resolvable `target:` entity and no HTTP-exposed function is named like it, so no API route can be chosen"
        ]
    );
}

#[test]
fn an_entity_without_an_api_is_rejected() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Ping", vec![])],
        vec![action("Ping", Some("Widget"))],
    );
    assert_eq!(
        rejected(&m, &catalog(vec![]), &["x"]),
        [
            "command `x` (action `Ping`, entity `Widget`): the target entity has no generated API surface"
        ]
    );
}

#[test]
fn no_matching_operation_names_what_was_tried() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Reopen", vec![])],
        vec![action("Reopen", Some("Ticket"))],
    );
    let cat = catalog(vec![
        service_op("listTickets", OpAddress::Collection, vec![]),
        service_op("getTicket", OpAddress::Instance, vec![]),
    ]);
    assert_eq!(
        rejected(&m, &cat, &["x"]),
        [
            "command `x` (action `Reopen`, entity `Ticket`): no service operation, mox operation or HTTP function of the entity is named like the action; tried `TicketService.listTickets`, `TicketService.getTicket`"
        ]
    );
}

#[test]
fn an_ambiguous_operation_is_rejected() {
    let mut mox = service_op("listTickets", OpAddress::Instance, vec![]);
    mox.kind = OpKind::Mox;
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "ListTickets", vec![])],
        vec![action("ListTickets", Some("Ticket"))],
    );
    let cat = catalog(vec![
        service_op("listTickets", OpAddress::Collection, vec![]),
        mox,
    ]);
    assert_eq!(
        rejected(&m, &cat, &["x"]),
        [
            "command `x` (action `ListTickets`, entity `Ticket`): the action name matches several operations (`TicketService.listTickets`, `mox op listTickets`); rename one; tried `TicketService.listTickets`, `mox op listTickets`"
        ]
    );
}

#[test]
fn a_protected_operation_is_rejected() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Close", vec![])],
        vec![action("Close", Some("Ticket"))],
    );
    assert_eq!(
        rejected(&m, &catalog(vec![]), &["x"]),
        [
            "command `x` (action `Close`, entity `Ticket`): operation `close` is `protected` and has no public route"
        ]
    );
}

#[test]
fn a_child_operation_is_rejected() {
    let mut child = service_op("addLine", OpAddress::Collection, vec![]);
    child.kind = OpKind::Child;
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "AddLine", vec![])],
        vec![action("AddLine", Some("Ticket"))],
    );
    assert_eq!(
        rejected(&m, &catalog(vec![child]), &["x"]),
        [
            "command `x` (action `AddLine`, entity `Ticket`): operation `addLine` is mounted under its parent's record (an aggregate child operation or an operation of a nested entity); bind the command to an operation of the root instead; tried `child op addLine`"
        ]
    );
}

// ── routes ──────────────────────────────────────────────────────────────

#[test]
fn a_collection_operation_posts_to_the_collection_route() {
    let mut cmd = command(&["tickets"]);
    cmd.options = vec![opt("state", "TicketState"), opt("limit", "Int")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["tickets"], "ListTickets", vec![])],
        vec![action("ListTickets", Some("Ticket"))],
    );
    let cat = catalog(vec![service_op(
        "listTickets",
        OpAddress::Collection,
        vec![
            input("state", "TicketState", false),
            input("limit", "int", false),
        ],
    )]);
    let call = resolved(&m, &cat, &["tickets"]);
    assert_eq!(call.method, OpMethod::Post);
    assert_eq!(call.route, format!("{BASE}/actions/list_tickets"));
    assert_eq!(call.id_source, None);
    assert_eq!(
        call.body,
        vec![
            BodyField {
                wire: "state".into(),
                source: InputSource::Option("state".into())
            },
            BodyField {
                wire: "limit".into(),
                source: InputSource::Option("limit".into())
            },
        ]
    );
    assert_eq!(
        call.inputs,
        vec![
            (
                "state".to_string(),
                CliValueType::Enum {
                    name: "TicketState".into(),
                    values: vec!["open".into(), "closed".into()]
                }
            ),
            ("limit".to_string(), CliValueType::Integer),
        ]
    );
}

#[test]
fn an_instance_operation_takes_the_id_from_the_entity_typed_argument() {
    let mut cmd = command(&["show"]);
    cmd.arguments = vec![arg("ticket", "Ticket")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["show"], "GetTicket", vec![])],
        vec![action("GetTicket", Some("Ticket"))],
    );
    let mut record = input("ticket", "Ticket", true);
    record.record = true;
    let cat = catalog(vec![service_op(
        "getTicket",
        OpAddress::Instance,
        vec![record],
    )]);
    let call = resolved(&m, &cat, &["show"]);
    assert_eq!(call.route, format!("{BASE}/{{id}}/actions/get_ticket"));
    assert_eq!(call.id_source, Some(InputSource::Argument("ticket".into())));
    assert!(call.body.is_empty());
    assert_eq!(
        call.inputs,
        vec![(
            "ticket".to_string(),
            CliValueType::EntityId {
                entity: "Ticket".into()
            }
        )]
    );
}

#[test]
fn an_explicit_id_binding_wins() {
    let mut cmd = command(&["show"]);
    cmd.arguments = vec![arg("key", "Uuid")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(
            &["show"],
            "GetTicket",
            vec![("id", Expression::Ident("key".into()))],
        )],
        vec![action("GetTicket", Some("Ticket"))],
    );
    let cat = catalog(vec![service_op("getTicket", OpAddress::Instance, vec![])]);
    let call = resolved(&m, &cat, &["show"]);
    assert_eq!(call.id_source, Some(InputSource::Argument("key".into())));
}

#[test]
fn a_mox_operation_posts_to_its_op_route() {
    let mut cmd = command(&["bump"]);
    cmd.arguments = vec![arg("ticket", "Ticket"), arg("by", "Int")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["bump"], "Bump", vec![])],
        vec![action("Bump", Some("Ticket"))],
    );
    let cat = catalog(vec![OpFacts {
        kind: OpKind::Mox,
        name: "bump".into(),
        address: OpAddress::Instance,
        method: OpMethod::Post,
        route: format!("{BASE}/{{id}}/op/bump"),
        inputs: vec![input("by", "int", true)],
        seam: None,
    }]);
    let call = resolved(&m, &cat, &["bump"]);
    assert_eq!(call.kind, OpKind::Mox);
    assert_eq!(call.route, format!("{BASE}/{{id}}/op/bump"));
    assert_eq!(call.id_source, Some(InputSource::Argument("ticket".into())));
    assert_eq!(call.body[0].source, InputSource::Argument("by".into()));
}

#[test]
fn an_http_function_posts_to_the_domain_function_route() {
    let mut cmd = command(&["score"]);
    cmd.arguments = vec![arg("amount", "Float")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["score"], "RiskScore", vec![])],
        vec![action("RiskScore", Some("Ticket"))],
    );
    let cat = catalog(vec![OpFacts {
        kind: OpKind::Function,
        name: "riskScore".into(),
        address: OpAddress::Collection,
        method: OpMethod::Post,
        route: "/api/v1/support/risk_score".into(),
        inputs: vec![input("amount", "number", true)],
        seam: None,
    }]);
    let call = resolved(&m, &cat, &["score"]);
    assert_eq!(call.kind, OpKind::Function);
    assert_eq!(call.route, "/api/v1/support/risk_score");
    assert_eq!(call.id_source, None);
}

fn function_op(name: &str, route: &str) -> OpFacts {
    OpFacts {
        kind: OpKind::Function,
        name: name.into(),
        address: OpAddress::Collection,
        method: OpMethod::Post,
        route: route.into(),
        inputs: vec![input("baseline", "string", true)],
        seam: None,
    }
}

/// Issue #1030: functions are domain-level, so an action with no
/// `target:` binds to the HTTP-exposed function of the same name.
#[test]
fn a_targetless_action_binds_to_the_named_function() {
    let mut cmd = command(&["compare"]);
    cmd.options = vec![opt("baseline", "String")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["compare"], "Compare", vec![])],
        vec![action("Compare", None)],
    );
    let mut cat = catalog(vec![]);
    cat.functions = vec![function_op("compare", "/api/v1/payroll/compare")];
    let call = resolved(&m, &cat, &["compare"]);
    assert_eq!(call.kind, OpKind::Function);
    assert_eq!(call.route, "/api/v1/payroll/compare");
    assert_eq!(call.entity, "");
    assert_eq!(call.body[0].source, InputSource::Option("baseline".into()));
}

#[test]
fn a_targetless_action_with_no_function_is_refused_by_name() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Nothing", vec![])],
        vec![action("Nothing", None)],
    );
    let errs = rejected(&m, &catalog(vec![]), &["x"]);
    assert!(
        errs.iter().any(|e| e.contains("no HTTP-exposed function")),
        "{errs:?}"
    );
}

#[test]
fn a_targetless_action_matching_two_functions_is_ambiguous() {
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "Compare", vec![])],
        vec![action("Compare", None)],
    );
    let mut cat = catalog(vec![]);
    cat.functions = vec![
        function_op("compare", "/api/v1/a/compare"),
        function_op("Compare", "/api/v1/b/compare"),
    ];
    let errs = rejected(&m, &cat, &["x"]);
    assert!(
        errs.iter().any(|e| e.contains("/api/v1/b/compare")),
        "{errs:?}"
    );
}

#[test]
fn a_seam_route_resolves_and_carries_its_reason() {
    let mut op = service_op("listTickets", OpAddress::Collection, vec![]);
    op.seam = Some("abstract operation".into());
    let m = manifest(
        vec![command(&["x"])],
        vec![run_edge(&["x"], "ListTickets", vec![])],
        vec![action("ListTickets", Some("Ticket"))],
    );
    let call = resolved(&m, &catalog(vec![op]), &["x"]);
    assert_eq!(call.seam.as_deref(), Some("abstract operation"));
}

#[test]
fn service_route_shapes_match_the_router() {
    use super::facts::service_route_shape;
    let item = (
        OpAddress::Instance,
        OpMethod::Post,
        format!("{BASE}/{{id}}/actions/op"),
    );
    for kind in [
        ExecutionKind::Read,
        ExecutionKind::Delete,
        ExecutionKind::Update { state: None },
        ExecutionKind::Seam { reason: "x".into() },
    ] {
        assert_eq!(service_route_shape(BASE, &kind, "op"), item, "{kind:?}");
    }
    let projection = |collection| ExecutionKind::ProjectionRead {
        plan: ProjectionReadPlan {
            module: "m".into(),
            projection: "P".into(),
            collection,
            derived: vec![],
        },
    };
    assert_eq!(service_route_shape(BASE, &projection(false), "op"), item);
    assert_eq!(
        service_route_shape(BASE, &projection(true), "op"),
        (
            OpAddress::Collection,
            OpMethod::Post,
            format!("{BASE}/actions/op")
        )
    );
    let sql = ExecutionKind::SqlRead {
        plan: SqlReadPlan {
            repository: "R".into(),
            operation: "o".into(),
            finder: "f".into(),
            params: vec![],
            returns_many: true,
            module: "m".into(),
            dto: "D".into(),
        },
    };
    assert_eq!(
        service_route_shape(BASE, &sql, "op"),
        (
            OpAddress::Collection,
            OpMethod::Query,
            format!("{BASE}/actions/op")
        )
    );
    let evaluate = ExecutionKind::Evaluate {
        plan: EvaluatePlan {
            module: "m".into(),
            dto: "D".into(),
            members: vec![],
            wire_keys: vec![],
        },
    };
    assert_eq!(
        service_route_shape(BASE, &evaluate, "op"),
        (
            OpAddress::Instance,
            OpMethod::Query,
            format!("{BASE}/{{id}}/actions/op")
        )
    );
}

// ── parameter binding ───────────────────────────────────────────────────

fn claim_manifest(
    bindings: Vec<(&str, Expression)>,
    arguments: Vec<CommandArgument>,
) -> IfmlManifest {
    let mut cmd = command(&["claim"]);
    cmd.arguments = arguments;
    manifest(
        vec![cmd],
        vec![run_edge(&["claim"], "ClaimTicket", bindings)],
        vec![action("ClaimTicket", Some("Ticket"))],
    )
}

fn claim_catalog() -> ApiCatalog {
    let mut record = input("ticket", "Ticket", true);
    record.record = true;
    catalog(vec![service_op(
        "claimTicket",
        OpAddress::Instance,
        vec![
            record,
            input("helper", "User", true),
            input("note", "String", false),
        ],
    )])
}

#[test]
fn explicit_bindings_feed_body_fields_before_names() {
    let m = claim_manifest(
        vec![
            ("helper", Expression::Ident("agent".into())),
            ("note", Expression::StringLit("cli".into())),
        ],
        vec![arg("ticket", "Ticket"), arg("agent", "User")],
    );
    let call = resolved(&m, &claim_catalog(), &["claim"]);
    assert_eq!(
        call.body,
        vec![
            BodyField {
                wire: "helper".into(),
                source: InputSource::Argument("agent".into())
            },
            BodyField {
                wire: "note".into(),
                source: InputSource::Literal("\"cli\"".into())
            },
        ]
    );
}

#[test]
fn a_missing_id_is_rejected() {
    let m = claim_manifest(
        vec![],
        vec![arg("ticketNo", "String"), arg("helper", "User")],
    );
    assert_eq!(
        rejected(&m, &claim_catalog(), &["claim"]),
        [
            "command `claim` (action `ClaimTicket`, entity `Ticket`): route `/api/v1/support/ticket/{id}/actions/claim_ticket` addresses one record, but no argument is typed as the entity and no binding supplies `id`; tried `TicketService.claimTicket`",
            "command `claim` (action `ClaimTicket`, entity `Ticket`): command input `ticketNo` feeds no operation input; remove it or bind it; tried `TicketService.claimTicket`",
        ]
    );
}

#[test]
fn an_ambiguous_id_is_rejected() {
    let m = claim_manifest(
        vec![("helper", Expression::Ident("agent".into()))],
        vec![arg("a", "Ticket"), arg("b", "Ticket"), arg("agent", "User")],
    );
    let text = rejected(&m, &claim_catalog(), &["claim"]);
    assert_eq!(
        text[0],
        "command `claim` (action `ClaimTicket`, entity `Ticket`): several arguments are typed as the entity (`a`, `b`); bind one explicitly as `id`; tried `TicketService.claimTicket`"
    );
}

#[test]
fn a_required_input_without_a_source_is_rejected() {
    let m = claim_manifest(vec![], vec![arg("ticket", "Ticket")]);
    assert_eq!(
        rejected(&m, &claim_catalog(), &["claim"]),
        [
            "command `claim` (action `ClaimTicket`, entity `Ticket`): required operation input `helper` has no same-named command input and no binding; tried `TicketService.claimTicket`"
        ]
    );
}

#[test]
fn binding_errors_are_named() {
    let m = claim_manifest(
        vec![
            ("helper", Expression::Ident("nobody".into())),
            ("color", Expression::StringLit("red".into())),
            (
                "note",
                Expression::FieldExpr {
                    object: Box::new(Expression::Ident("ticket".into())),
                    field: "title".into(),
                },
            ),
        ],
        vec![arg("ticket", "Ticket")],
    );
    assert_eq!(
        rejected(&m, &claim_catalog(), &["claim"]),
        [
            "command `claim` (action `ClaimTicket`, entity `Ticket`): binding `helper: nobody` names no argument, option or prompt of the command; tried `TicketService.claimTicket`",
            "command `claim` (action `ClaimTicket`, entity `Ticket`): binding `color` names no input of the operation; tried `TicketService.claimTicket`",
            "command `claim` (action `ClaimTicket`, entity `Ticket`): binding `note: ticket.title` must be a command input or a literal; tried `TicketService.claimTicket`",
            "command `claim` (action `ClaimTicket`, entity `Ticket`): required operation input `helper` has no same-named command input and no binding; tried `TicketService.claimTicket`",
        ]
    );
}

#[test]
fn a_confirm_prompt_may_feed_nothing() {
    let mut cmd = command(&["claim"]);
    cmd.arguments = vec![arg("ticket", "Ticket"), arg("helper", "User")];
    cmd.prompts = vec![prompt("sure", PromptKind::Confirm)];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["claim"], "ClaimTicket", vec![])],
        vec![action("ClaimTicket", Some("Ticket"))],
    );
    let call = resolved(&m, &claim_catalog(), &["claim"]);
    assert_eq!(call.body.len(), 1);
}

#[test]
fn an_input_without_a_value_type_is_rejected() {
    let mut cmd = command(&["claim"]);
    cmd.arguments = vec![arg("ticket", "Ticket"), arg("helper", "Mystery")];
    let m = manifest(
        vec![cmd],
        vec![run_edge(&["claim"], "ClaimTicket", vec![])],
        vec![action("ClaimTicket", Some("Ticket"))],
    );
    assert_eq!(
        rejected(&m, &claim_catalog(), &["claim"])[0],
        "command `claim` (action `ClaimTicket`): input `helper` has type `Mystery`, which has no command-line value type (use a builtin, a domain enum or an entity)"
    );
}

/// The upstream example, bound to its own design: every `TicketService`
/// operation is abstract (501 seams, item-addressed), and the commands
/// name record keys (`ticketNo: String`) rather than records. The whole
/// list is pinned so a change to any message is visible.
#[test]
fn the_upstream_example_is_refused_with_every_reason() {
    let ops = vec![
        service_op("listTickets", OpAddress::Instance, vec![]),
        service_op(
            "getTicket",
            OpAddress::Instance,
            vec![input("ticketNo", "String", true)],
        ),
        service_op(
            "claimTicket",
            OpAddress::Instance,
            vec![
                input("ticketNo", "String", true),
                input("helper", "User", true),
            ],
        ),
        service_op(
            "refundTicket",
            OpAddress::Instance,
            vec![
                input("ticketNo", "String", true),
                input("cents", "int", true),
            ],
        ),
    ];
    let err = resolve_plan(&upstream(), &catalog(ops), &["support".to_string()])
        .expect_err("the example cannot bind");
    let text: Vec<String> = err.iter().map(ToString::to_string).collect();
    let id = |cmd: &str, act: &str, snake: &str, op: &str| {
        format!(
            "command `{cmd}` (action `{act}`, entity `Ticket`): route `/api/v1/support/ticket/{{id}}/actions/{snake}` addresses one record, but no argument is typed as the entity and no binding supplies `id`; tried `TicketService.{op}`"
        )
    };
    let unbound = |cmd: &str, act: &str, op: &str, input: &str| {
        format!(
            "command `{cmd}` (action `{act}`, entity `Ticket`): command input `{input}` feeds no operation input; remove it or bind it; tried `TicketService.{op}`"
        )
    };
    assert_eq!(
        text,
        vec![
            id("tickets", "ListTickets", "list_tickets", "listTickets"),
            unbound("tickets", "ListTickets", "listTickets", "state"),
            unbound("tickets", "ListTickets", "listTickets", "limit"),
            id("tickets show", "GetTicket", "get_ticket", "getTicket"),
            id("tickets claim", "ClaimTicket", "claim_ticket", "claimTicket"),
            "command `tickets claim` (action `ClaimTicket`, entity `Ticket`): required operation input `helper` has no same-named command input and no binding; tried `TicketService.claimTicket`".to_string(),
            unbound("tickets claim", "ClaimTicket", "claimTicket", "agent"),
            id("tickets refund", "RefundTicket", "refund_ticket", "refundTicket"),
            "command `tickets refund` (action `RefundTicket`, entity `Ticket`): required operation input `cents` has no same-named command input and no binding; tried `TicketService.refundTicket`".to_string(),
            unbound("tickets refund", "RefundTicket", "refundTicket", "amount"),
        ]
    );
}

// ── types and collisions ────────────────────────────────────────────────

#[test]
fn type_refs_map_to_clap_value_types() {
    let types = catalog(vec![]).types;
    assert_eq!(types.value_type("String"), Some(CliValueType::String));
    assert_eq!(types.value_type("Int"), Some(CliValueType::Integer));
    assert_eq!(types.value_type("Float"), Some(CliValueType::Float));
    assert_eq!(types.value_type("Bool"), Some(CliValueType::Bool));
    assert_eq!(types.value_type("Date"), Some(CliValueType::Date));
    assert_eq!(types.value_type("Uuid"), Some(CliValueType::Uuid));
    assert!(matches!(
        types.value_type("TicketState"),
        Some(CliValueType::Enum { .. })
    ));
    assert_eq!(
        types.value_type("User"),
        Some(CliValueType::EntityId {
            entity: "User".into()
        })
    );
    assert_eq!(types.value_type("Mystery"), None);
    assert_eq!(CliValueType::Uuid.rust_type(), "uuid::Uuid");
    assert_eq!(
        TypeUniverse::prompt_type(&PromptKind::Confirm),
        Some(CliValueType::Bool)
    );
    assert_eq!(
        TypeUniverse::prompt_type(&PromptKind::Custom("map".into())),
        None
    );
}

#[test]
fn an_enum_resolves_through_the_type_suffix() {
    let mut types = catalog(vec![]).types;
    types
        .enums
        .insert("PriorityType".into(), vec!["low".into()]);
    assert_eq!(
        types.value_type("Priority"),
        Some(CliValueType::Enum {
            name: "PriorityType".into(),
            values: vec!["low".into()]
        })
    );
}

#[test]
fn root_names_colliding_with_built_ins_or_domains_are_rejected() {
    let m = manifest(
        vec![
            command(&["config"]),
            command(&["hr-core"]),
            command(&["tickets"]),
        ],
        vec![],
        vec![],
    );
    let (plan, _) = CliCommandPlan::from_manifest(&m);
    let text: Vec<String> = check_collisions(&plan, &["hr_core".to_string()])
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(
        text,
        [
            "command `config`: root command `config` collides with the built-in `config` subcommand of the same name",
            "command `hr-core`: root command `hr-core` collides with the domain `hr_core` subcommand of the same name",
        ]
    );
}
