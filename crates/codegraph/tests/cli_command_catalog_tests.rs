//! Issue #992: the modeled CLI's API catalog is gathered from the real
//! graph with the same helpers the API generators use, so a command binds
//! to exactly the route the server mounts.
//!
//! The fixture is the payroll service-ops model (`service_ops_fixture.rs`):
//! a root `PayRunType` with delegation, bodied and abstract operations, a
//! `protected` one, and `PayRunLineType` nested under it.

#[path = "service_ops_fixture.rs"]
mod fixture;

use codegraph_generate::cli::modeled::{
    ApiCatalog, InputSource, OpAddress, OpKind, OpMethod, resolve_plan,
};
use codegraph_generate::ddd::service_ops::BodyRenderContext;
use phero_ir::ifml::{CommandArgument, EventType, Expression};
use phero_ir::ifml_manifest::{
    IfmlManifest, ManifestAction, ManifestCommand, ManifestEdge, ManifestEdgeKind,
    ManifestEdgeSource, ResolvedName,
};

use fixture::{PAYROLL_DDD, ingest, write_fixture_in};

async fn catalog() -> (ApiCatalog, codegraph_config::DomainConfig) {
    let fixture = write_fixture_in("cli_catalog", PAYROLL_DDD);
    let engine = ingest(&fixture).await;
    let config = codegraph_config::config::parse_domain_config(&fixture.config).unwrap();
    let catalog = ApiCatalog::from_graph(&engine, &config, "v1", &BodyRenderContext::default())
        .await
        .expect("catalog");
    (catalog, config)
}

#[tokio::test]
async fn the_catalog_carries_the_routes_the_router_mounts() {
    let (catalog, _) = catalog().await;
    let pay_run = catalog
        .entity("PayRunType")
        .expect("PayRunType is routable");
    let base = &pay_run.base_path;
    assert!(base.starts_with("/api/v1/payroll/"), "{base}");

    let op = |name: &str| {
        pay_run
            .ops
            .iter()
            .find(|o| o.name == name)
            .unwrap_or_else(|| panic!("op {name} in {:?}", pay_run.ops))
    };
    // A bodied op: item-addressed POST, its parameters are body inputs.
    let apply = op("applyPayRun");
    assert_eq!(apply.address, OpAddress::Instance);
    assert_eq!(apply.method, OpMethod::Post);
    assert_eq!(apply.route, format!("{base}/{{id}}/actions/apply_pay_run"));
    let inputs: Vec<(&str, bool)> = apply
        .inputs
        .iter()
        .map(|i| (i.name.as_str(), i.required))
        .collect();
    assert_eq!(inputs, [("total", true), ("note", true)]);
    assert!(apply.seam.is_none());
    // An abstract op is still a route (a 501 seam), and says why.
    assert!(op("notify").seam.is_some());
    // A delegation read keeps its item route.
    assert_eq!(
        op("inspect").route,
        format!("{base}/{{id}}/actions/inspect")
    );
    // `protected` ops have no route but are named for the rejection.
    assert!(pay_run.ops.iter().all(|o| o.name != "internalAdjust"));
    assert!(pay_run.protected.iter().any(|p| p == "internalAdjust"));

    // The nested child's operations are mounted under the parent.
    let line = catalog.entity("PayRunLineType").expect("PayRunLineType");
    assert!(!line.ops.is_empty());
    assert!(
        line.ops.iter().all(|o| o.kind == OpKind::Child),
        "{:?}",
        line.ops
    );

    // The machine's codelist is a command-line enum.
    assert!(catalog.types.enums.contains_key("PayRunStatus"));
    assert!(catalog.types.entities.contains("PayRunType"));
}

fn run_command(
    path: &[&str],
    action: &str,
    arguments: &[(&str, &str)],
) -> (ManifestCommand, ManifestEdge) {
    let path: Vec<String> = path.iter().map(|s| (*s).to_string()).collect();
    (
        ManifestCommand {
            path: path.clone(),
            description: None,
            arguments: arguments
                .iter()
                .map(|(n, t)| CommandArgument {
                    name: (*n).into(),
                    type_ref: (*t).into(),
                    description: None,
                })
                .collect(),
            options: Vec::new(),
            prompts: Vec::new(),
            requires: Vec::new(),
            condition: None,
            output: None,
        },
        ManifestEdge {
            source: ManifestEdgeSource::Command { path },
            trigger: EventType::Custom("run".into()),
            requires: Vec::new(),
            condition: None,
            kind: ManifestEdgeKind::Action,
            target: action.into(),
            bindings: vec![("id".to_string(), Expression::Ident("run".into()))],
        },
    )
}

fn action(name: &str) -> ManifestAction {
    ManifestAction {
        name: name.into(),
        target: Some("PayRunType".into()),
        resolved_target: Some(ResolvedName {
            package: "payroll".into(),
            name: "PayRunType".into(),
        }),
    }
}

#[tokio::test]
async fn commands_resolve_against_the_graph_catalog() {
    let (catalog, config) = catalog().await;
    let (group, _) = run_command(&["payrun"], "unused", &[]);
    let (apply_cmd, apply_edge) = run_command(
        &["payrun", "apply"],
        "ApplyPayRun",
        &[("run", "Uuid"), ("total", "Int"), ("note", "String")],
    );
    let manifest = IfmlManifest {
        format_version: 3,
        views: Vec::new(),
        controls: Vec::new(),
        edges: vec![apply_edge],
        actions: vec![action("ApplyPayRun")],
        commands: vec![group, apply_cmd],
    };
    let domains: Vec<String> = config.domains.keys().cloned().collect();
    let (_, calls) = resolve_plan(&manifest, &catalog, &domains).unwrap_or_else(|e| {
        panic!(
            "{}",
            e.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        )
    });
    assert_eq!(calls.len(), 1);
    let call = &calls[0];
    assert_eq!(call.operation, "applyPayRun");
    assert_eq!(call.id_source, Some(InputSource::Argument("run".into())));
    let wires: Vec<&str> = call.body.iter().map(|b| b.wire.as_str()).collect();
    assert_eq!(wires, ["total", "note"]);
}
