//! The OpenAPI document lists the routes the app mounts (issue #1130).
//!
//! On the Workers topology the generated document used to land in
//! `src/api/openapi/`, which no crate compiles, and the gateway served only
//! its own handful of operations. These tests compare each document with the
//! routes read out of the emitted routers, on both topologies. A route the
//! router mounts and the document omits fails here, and so does the reverse.
//!
//! The compiled half (the merged JSON the gateway serves) is checked by
//! `worker_wasm_compile_tests` and, over HTTP, by the workers ops suite.
//!
//! ```text
//! cargo test -p codegraph --test openapi_mounted_routes_tests
//! ```

#[path = "service_ops_fixture.rs"]
mod fixture;
#[path = "test_framework/mounted_routes.rs"]
mod mounted_routes;

use std::fs;
use std::path::{Path, PathBuf};

use codegraph::driver::{ExecutionArgs, GenerationArgs, RunArgs, SourceArgs, run};
use mounted_routes::{Operations, domain_routes, registered_operations, router_routes};

/// A second domain with what the payroll fixture lacks: a workflow with an
/// approval, a hierarchy, a dedicated search route and webhooks.
const STAFFING_MOX: &str = r#"
package staffing

enum ShiftStatus {
    Draft = 0
    Published = 1
}

enum ApprovalStatus {
    Pending = 0
    Approved = 1
}

class ShiftType {
    String title
    ShiftStatus status
    ApprovalStatus approvalStatus
}

class TeamType {
    String name
    refers TeamType[0..1] parentTeam
}
"#;

const STAFFING_DOMAIN: &str = r#"
[domains.staffing]
label = "Staffing"
schema_dir = "staffing"
postgres_schema = "staffing"
webhooks = true

[domains.staffing.entity_config.ShiftType.workflow]
status_field = "status"
approval_status_field = "approvalStatus"
states = ["Draft", "Published"]
initial_state = "Draft"
terminal_states = ["Published"]
generate_action_endpoints = true

[domains.staffing.entity_config.ShiftType.workflow.transitions]
Draft = ["Published"]

[domains.staffing.entity_config.TeamType]
hierarchy_field = "parent_team_id"

[domains.staffing.entity_config.TeamType.search]
fts_columns = ["name"]
fts_rest_mode = "dedicated"

[functions."FeeQuote"]
exposure = "http"
"#;

const FUNCS_ROSETTA: &str = r#"
namespace test.payroll

func FeeQuote: <"quote a fee for a run">
	inputs:
		note string (1..1)
		total number (1..1)
	output:
		result number (1..1)

	set result:
		total
"#;

/// Runs the driver over both domains. `features` names the topology.
async fn generate(root: &Path, features: &str, scaffold: &str, output: &Path) {
    fs::create_dir_all(root.join("model-schemas")).unwrap();
    let write = |name: &str, content: &str| -> PathBuf {
        let path = root.join(name);
        fs::write(&path, content).unwrap();
        path
    };
    let config = write(
        "domains.toml",
        &format!("{}{STAFFING_DOMAIN}", fixture::DOMAINS_TOML_MOX_FIRST),
    );
    let mox = [
        write("pay_run.mox", fixture::PAY_RUN_MOX),
        write("staffing.mox", STAFFING_MOX),
    ];
    let ddd = write("payroll.ddd", fixture::PAYROLL_DDD);
    let rosetta = write("payroll_funcs.rosetta", FUNCS_ROSETTA);
    let profiles = write(
        "profiles.toml",
        &format!(
            r#"
[profiles.default.meta]
name = "openapi-mounted-routes"
version = "1.0.0"
description = "issue #1130"
app_name = "demo"
domain_types_base = "domain-types"
[profiles.default.features]
rosetta_backend = true
{features}
[profiles.default.api]
generators = [
    "ddl", "codelist", "dto", "repository", "command", "query", "handler",
    "workflow_action", "router", "functions", "errors", "openapi",
    "platform_schema", "domain_types_scaffold", "domain_types_dto",
    {scaffold}
]
"#
        ),
    );
    run(RunArgs {
        config_path: &config,
        output,
        sources: SourceArgs {
            mox_files: &mox,
            rosetta_files: &[rosetta],
            ddd_files: &[ddd],
            ..Default::default()
        },
        generation: GenerationArgs::default(),
        execution: ExecutionArgs {
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("the fixture generates");
}

const WORKERS: &str = "persistence_provider = \"cornucopia\"\ndeployment_topology = \"workers\"";
const WORKERS_GENERATORS: &str =
    "\"cornucopia_queries\", \"cornucopia_repo\", \"cornucopia_config\", \"worker_scaffold\",";

fn read(path: PathBuf) -> String {
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn assert_same(documented: &Operations, mounted: &Operations, what: &str) {
    let missing: Vec<_> = mounted.difference(documented).collect();
    let extra: Vec<_> = documented.difference(mounted).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "{what}\n  mounted but not documented: {missing:#?}\n  documented but not mounted: {extra:#?}"
    );
}

/// Each worker crate documents exactly the routes its router mounts, and the
/// gateway documents its own.
#[tokio::test]
async fn workers_document_every_mounted_route() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), WORKERS, WORKERS_GENERATORS, &output).await;

    for domain in ["payroll", "staffing"] {
        let worker = output.join("workers").join(domain);
        let mut mounted = domain_routes(&worker, domain);
        assert!(mounted.len() > 10, "{domain}: {mounted:?}");
        if domain == "staffing" {
            // The gateway forwards `/api/v1/webhooks/*` to this worker.
            mounted.extend(router_routes(
                &worker.join("src/webhook_router.rs"),
                "webhook_routes",
                "/api/v1/webhooks",
            ));
            // The test pump is internal, not part of the API.
            assert!(mounted.remove(&mounted_routes::operation(
                "post",
                "/api/v1/webhooks/_dispatch"
            )));
        }
        let documented =
            registered_operations(&read(worker.join("src/openapi.rs")), &worker.join("src"));
        assert_same(&documented, &mounted, domain);
    }

    let gateway = output.join("workers/gateway");
    let mounted = router_routes(&gateway.join("src/auth_routes.rs"), "auth_routes", "");
    let documented =
        registered_operations(&read(gateway.join("src/openapi.rs")), &gateway.join("src"));
    assert_same(&documented, &mounted, "gateway");
}

/// Everything the workers output holds is compiled by some crate: the root
/// document is not emitted, and the one an older revision left is removed.
#[tokio::test]
async fn workers_output_holds_no_uncompiled_document() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    let stale = output.join("src/api/openapi");
    fs::create_dir_all(&stale).unwrap();
    for name in ["all.rs", "payroll.rs", "mod.rs"] {
        fs::write(
            stale.join(name),
            "//! Combined OpenAPI documentation.\n//! Generated by codegraph. DO NOT EDIT.\n",
        )
        .unwrap();
    }
    generate(dir.path(), WORKERS, WORKERS_GENERATORS, &output).await;
    assert!(
        !stale.exists(),
        "no crate compiles {}: {:?}",
        stale.display(),
        fs::read_dir(&stale).unwrap().flatten().collect::<Vec<_>>()
    );
}

/// The monolith's combined document against the monolith's routers. The
/// document never listed the workflow, tree, dedicated search and webhook
/// routes; issue #1130 leaves the monolith's output alone, so that gap is
/// pinned here route by route and anything else missing fails.
#[tokio::test]
async fn monolith_documents_its_mounted_routes() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), "", "\"sea_orm_entity\", \"scaffold\",", &output).await;
    let mut mounted = domain_routes(&output, "payroll");
    mounted.extend(domain_routes(&output, "staffing"));
    mounted.extend(router_routes(
        &output.join("src/api/auth_routes.rs"),
        "auth_routes",
        "/api/v1",
    ));

    let undocumented = [
        ("post", "/api/v1/staffing/shift/{}/actions/transition"),
        ("post", "/api/v1/staffing/shift/{}/actions/approve"),
        ("post", "/api/v1/staffing/shift/{}/actions/reject"),
        ("post", "/api/v1/staffing/shift/{}/actions/delegate"),
        ("get", "/api/v1/staffing/shift/{}/workflow"),
        ("get", "/api/v1/staffing/shift/{}/workflow/history"),
        ("get", "/api/v1/staffing/team/{}/tree"),
        ("get", "/api/v1/staffing/team/search"),
    ];
    for (method, path) in undocumented {
        assert!(
            mounted.remove(&mounted_routes::operation(method, path)),
            "{method} {path} is no longer mounted: {mounted:#?}"
        );
    }
    let documented = registered_operations(
        &read(output.join("src/api/openapi/all.rs")),
        &output.join("src"),
    );
    assert_same(&documented, &mounted, "monolith");
}
