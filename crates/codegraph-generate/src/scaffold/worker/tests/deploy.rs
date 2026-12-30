use codegraph_core::types::{
    DeployApplicationNode, DeployComponentNode, DeployConnectionNode, DeployDeploymentNode,
    DeployModelGraph, DeployProfileNode,
};

use super::*;

fn deploy_component(
    application: &str,
    name: &str,
    kind: &str,
    ordinal: usize,
) -> DeployComponentNode {
    DeployComponentNode {
        application: application.to_string(),
        name: name.to_string(),
        kind: kind.to_string(),
        requires: vec![],
        settings: vec![],
        env: vec![],
        designs: vec![],
        flows: vec![],
        ordinal,
    }
}

fn deploy_connection(application: &str, from: &str, to: &str) -> DeployConnectionNode {
    DeployConnectionNode {
        application: application.to_string(),
        from: from.to_string(),
        to: to.to_string(),
    }
}

fn deploy_shape(
    components: Vec<DeployComponentNode>,
    connections: Vec<DeployConnectionNode>,
) -> DeployShape {
    DeployShape {
        components,
        connections,
    }
}

/// Deploy-model `connects` edges drive the service bindings for domains
/// with a matching component: the edge set replaces the `depends_on`
/// fallback entirely (a component with no outgoing edges binds nothing).
#[test]
fn deploy_connections_replace_the_depends_on_fallback() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]
depends_on = ["audit"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
depends_on = ["core"]
"#,
    )
    .unwrap();
    let shape = deploy_shape(
        vec![
            deploy_component("hr", "core", "api", 0),
            deploy_component("hr", "payroll", "worker", 1),
        ],
        vec![deploy_connection("hr", "core", "payroll")],
    );

    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("core"), scaffold_domain("payroll")],
        Some(&shape),
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );

    let core = domains.iter().find(|d| d.name == "core").unwrap();
    assert_eq!(core.service_bindings.len(), 1);
    assert_eq!(core.service_bindings[0].domain, "payroll");
    assert_eq!(core.service_bindings[0].binding, "PAYROLL");
    assert_eq!(core.service_bindings[0].service_name, "hr-payroll");

    // payroll's component exists but has no outgoing edges: the deploy
    // model owns its bindings, so the `depends_on` fallback is not used.
    let payroll = domains.iter().find(|d| d.name == "payroll").unwrap();
    assert!(payroll.service_bindings.is_empty());
}

/// Explicit `domains.toml` `service_bindings` still win over the deploy
/// model's `connects` edges.
#[test]
fn explicit_config_service_bindings_win_over_deploy_connections() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]
service_bindings = ["timecard"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
"#,
    )
    .unwrap();
    let shape = deploy_shape(
        vec![
            deploy_component("hr", "core", "api", 0),
            deploy_component("hr", "payroll", "api", 1),
        ],
        vec![deploy_connection("hr", "core", "payroll")],
    );

    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("core"), scaffold_domain("payroll")],
        Some(&shape),
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );

    let core = domains.iter().find(|d| d.name == "core").unwrap();
    assert_eq!(core.service_bindings.len(), 1);
    assert_eq!(core.service_bindings[0].domain, "timecard");
    assert_eq!(core.service_bindings[0].binding, "TIMECARD");
    assert_eq!(core.service_bindings[0].service_name, "hr-timecard");
}

/// Edges pointing at non-domain components (the gateway, a database)
/// produce no service bindings; domains without a matching component
/// keep the config-derived fallback.
#[test]
fn non_domain_edges_produce_no_service_bindings() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]
depends_on = ["audit"]
"#,
    )
    .unwrap();
    let shape = deploy_shape(
        vec![
            deploy_component("hr", "core", "api", 0),
            deploy_component("hr", "gateway", "api", 1),
            deploy_component("hr", "pg", "database", 2),
        ],
        vec![
            deploy_connection("hr", "core", "gateway"),
            deploy_connection("hr", "core", "pg"),
            deploy_connection("hr", "gateway", "pg"),
        ],
    );

    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("core")],
        Some(&shape),
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );

    // Every outgoing edge of `core` targets a non-domain component, so
    // the deploy-derived binding list is empty (the `audit` fallback is
    // gone with the deploy model in play).
    assert!(domains[0].service_bindings.is_empty());
}

/// With an `api` `gateway` component in the deploy model, the gateway
/// wrangler binds exactly the domains receiving a
/// `connects gateway -> <component>` edge, in domain order — not all
/// domains. Edges to non-domain components don't bind anything.
#[test]
fn gateway_wrangler_binds_only_domains_receiving_a_deploy_connection() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();

    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
entities = ["EmployeeType"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]

[domains.timecard]
label = "Timecard"
schema_dir = "timecard"
postgres_schema = "timecard"
entities = ["TimeEntryType"]
"#,
    )
    .unwrap();
    let shape = deploy_shape(
        vec![
            deploy_component("hr", "gateway", "api", 0),
            deploy_component("hr", "core", "api", 1),
            deploy_component("hr", "payroll", "api", 2),
            deploy_component("hr", "timecard", "worker", 3),
            deploy_component("hr", "pg", "database", 4),
        ],
        vec![
            deploy_connection("hr", "gateway", "core"),
            deploy_connection("hr", "gateway", "pg"),
            deploy_connection("hr", "gateway", "payroll"),
            deploy_connection("hr", "core", "payroll"),
        ],
    );

    let mut domains = build_worker_domains(
        "hr",
        &config,
        vec![
            scaffold_domain("core"),
            scaffold_domain("payroll"),
            scaffold_domain("timecard"),
        ],
        Some(&shape),
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    for domain in &mut domains {
        domain.domain_types_path = "../../crates/hr-domain-types".to_string();
    }
    let in_gateway: Vec<bool> = domains.iter().map(|d| d.in_gateway).collect();
    assert_eq!(in_gateway, vec![true, true, false]);

    let ctx = WorkerScaffoldContext {
        compatibility_date: codegraph_config::DEFAULT_COMPATIBILITY_DATE.to_string(),
        head_sampling_rate: 1.0,
        gateway_env_sections: String::new(),
        app_name: "hr".to_string(),
        gateway_name: "hr-gateway".to_string(),
        gateway_lib_name: "hr_gateway".to_string(),
        domains,
        codegraph_workflow_path: String::new(),
        type_contracts_path: String::new(),
        gateway_observability: false,
        gateway_observability_destinations: Vec::new(),
        cases_worker: None,
        webhook_host_binding: None,
        gateway_platform: false,
        gateway_auth_routes: false,
        openapi_crate: None,
        openapi_omissions: Vec::new(),
        separation_of_duties: false,
    };
    let rendered =
        render_template_with_project(&tera, "scaffold/gateway_wrangler.tera", &ctx, &project)
            .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("gateway wrangler must parse");
    let services = parsed["services"].as_array().expect("services array");
    assert_eq!(
        services
            .iter()
            .map(|s| s["binding"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["CORE", "PAYROLL"],
        "only the deploy-connected domains get a [[services]] entry"
    );
    // `/version` and `/health/all` list only the gateway-bound domains
    // (crewbase#116): `timecard` is not in UPSTREAMS.
    let gateway =
        render_template_with_project(&tera, "scaffold/gateway.tera", &ctx, &project).unwrap();
    assert!(gateway.contains("(\"CORE\", \"hr-core\"),"), "{gateway}");
    assert!(!gateway.contains("TIMECARD"), "{gateway}");

    // Incoming edges bind nothing: `core` receives gateway->core but its
    // own bindings come only from its outgoing core->payroll edge.
    let core = ctx.domains.iter().find(|d| d.name == "core").unwrap();
    assert_eq!(
        core.service_bindings
            .iter()
            .map(|b| b.binding.as_str())
            .collect::<Vec<_>>(),
        vec!["PAYROLL"]
    );
}

/// The shape resolves intra-file: the first `cloudflareWorkers` profile,
/// that profile's first deployment, and that deployment's application —
/// even when a non-Workers profile/application pair is declared first.
#[test]
fn deploy_shape_resolves_first_cloudflareworkers_profile_chain() {
    fn profile(name: &str, target: &str) -> DeployProfileNode {
        DeployProfileNode {
            source_path: "svc.deploy".to_string(),
            name: name.to_string(),
            target: target.to_string(),
            defaults: vec![],
            policies: vec![],
            mappings: vec![],
            transports: vec![],
        }
    }
    fn application(name: &str, components: Vec<DeployComponentNode>) -> DeployApplicationNode {
        DeployApplicationNode {
            source_path: "svc.deploy".to_string(),
            name: name.to_string(),
            components,
            connections: vec![],
        }
    }
    fn deployment(name: &str, application: &str, profile: &str) -> DeployDeploymentNode {
        DeployDeploymentNode {
            source_path: "svc.deploy".to_string(),
            name: name.to_string(),
            application: application.to_string(),
            profile: profile.to_string(),
            configure: vec![],
        }
    }

    let model = DeployModelGraph {
        source_path: "svc.deploy".to_string(),
        applications: vec![
            application(
                "compose-app",
                vec![deploy_component("compose-app", "db", "database", 0)],
            ),
            application(
                "workers-app",
                vec![
                    deploy_component("workers-app", "gateway", "api", 0),
                    deploy_component("workers-app", "core", "api", 1),
                ],
            ),
        ],
        profiles: vec![
            profile("compose", "dockerCompose"),
            profile("cf", "cloudflareWorkers"),
        ],
        deployments: vec![
            deployment("local", "compose-app", "compose"),
            deployment("prod", "workers-app", "cf"),
        ],
    };
    let shape = DeployShape::from_models(std::slice::from_ref(&model))
        .expect("cloudflareWorkers chain must resolve");
    assert!(shape.has_gateway());
    let component_names: Vec<&str> = shape.components.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(component_names, vec!["gateway", "core"]);

    // No CloudflareWorkers profile anywhere → no shape (config-derived
    // behavior, exactly as when no deploy file exists).
    let compose_only = DeployModelGraph {
        source_path: "other.deploy".to_string(),
        applications: model.applications.clone(),
        profiles: vec![profile("compose", "dockerCompose")],
        deployments: vec![deployment("local", "compose-app", "compose")],
    };
    assert!(DeployShape::from_models(&[compose_only]).is_none());
}
