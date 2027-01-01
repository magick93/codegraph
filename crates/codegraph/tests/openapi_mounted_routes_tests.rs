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
#[path = "test_framework/openapi_rules.rs"]
mod openapi_rules;

use std::fs;
use std::path::{Path, PathBuf};

use codegraph::driver::{ExecutionArgs, GenerationArgs, RunArgs, SourceArgs, run};
use mounted_routes::{Operations, domain_routes, registered_operations, router_routes};

/// A second domain with what the payroll fixture lacks: a workflow with an
/// approval and one without, a hierarchy, dedicated and semantic search routes,
/// a mox operation and webhooks. `Subscription` shares its response type's name
/// with the webhook API.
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

class RosterType {
    String title
    ShiftStatus status
}

class TeamType {
    String name
    refers TeamType[0..1] parentTeam

    op boolean isUnnamed() {
        expr { name == "" }
    }
}

class Subscription {
    String plan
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

[domains.staffing.entity_config.RosterType.workflow]
status_field = "status"
states = ["Draft", "Published"]
initial_state = "Draft"
terminal_states = ["Published"]
generate_action_endpoints = true

[domains.staffing.entity_config.RosterType.workflow.transitions]
Draft = ["Published"]

[domains.staffing.entity_config.TeamType]
hierarchy_field = "parent_team_id"

[domains.staffing.entity_config.TeamType.search]
fts_columns = ["name"]
fts_rest_mode = "dedicated"
embedding_columns = ["name"]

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

/// What an app says about its API. The quotes and the line break have to
/// survive into a Rust string.
const API_INFO: &str = r#"
[profiles.default.meta.api_info]
description = "Staff and \"pay\".\nFor developers."
contact = { name = "Support", email = "help@example.com" }
license = { name = "Proprietary", url = "https://example.com/terms" }
servers = [{ url = "https://api.example.com", description = "Live" }, { url = "/" }]
"#;

fn assert_api_info(name: &str, document: &serde_json::Value) {
    let info = &document["info"];
    assert_eq!(
        info["description"], "Staff and \"pay\".\nFor developers.",
        "{name}"
    );
    assert_eq!(
        info["contact"],
        serde_json::json!({ "name": "Support", "email": "help@example.com" }),
        "{name}"
    );
    assert_eq!(
        info["license"],
        serde_json::json!({ "name": "Proprietary", "url": "https://example.com/terms" }),
        "{name}"
    );
    assert_eq!(
        document["servers"],
        serde_json::json!([
            { "url": "https://api.example.com", "description": "Live" },
            { "url": "/" }
        ]),
        "{name}"
    );
}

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
    let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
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
type_contracts_base = "{}"
[profiles.default.features]
rosetta_backend = true
dependency_strategy = "path"
{features}
[profiles.default.api]
generators = [
    "ddl", "codelist", "dto", "repository", "command", "query", "handler",
    "workflow_action", "router", "links", "functions", "errors", "openapi",
    "platform_schema", "domain_types_scaffold", "domain_types_dto",
    "domain_types_query_service",
    "mox_ops", {scaffold}
]
{API_INFO}"#,
            repo.join("crates/codegraph-type-contracts").display(),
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

const MONOLITH_GENERATORS: &str =
    "\"sea_orm_entity\", \"scaffold\", \"webhook_dispatch\", \"webhook_endpoint_api\",";

/// Every route the monolith mounts, and the ones each domain's router mounts.
fn monolith_routes(output: &Path) -> (Operations, Vec<(&'static str, Operations)>) {
    let domains: Vec<_> = ["payroll", "staffing"]
        .into_iter()
        .map(|domain| (domain, domain_routes(output, domain)))
        .collect();
    let mut all: Operations = domains
        .iter()
        .flat_map(|(_, routes)| routes.iter().cloned())
        .collect();
    all.extend(router_routes(
        &output.join("src/api/auth_routes.rs"),
        "auth_routes",
        "/api/v1",
    ));
    all.extend(router_routes(
        &output.join("src/webhook_router.rs"),
        "webhook_routes",
        "/api/v1/webhooks",
    ));
    // The routes the document left out before issue #1135: the fixture must
    // keep mounting them, or the comparison would not cover them.
    for (method, path) in [
        ("post", "/api/v1/staffing/shift/{}/actions/transition"),
        ("post", "/api/v1/staffing/shift/{}/actions/approve"),
        ("post", "/api/v1/staffing/shift/{}/actions/reject"),
        ("post", "/api/v1/staffing/shift/{}/actions/delegate"),
        ("get", "/api/v1/staffing/shift/{}/workflow"),
        ("get", "/api/v1/staffing/shift/{}/workflow/history"),
        ("get", "/api/v1/staffing/roster/{}/workflow"),
        ("get", "/api/v1/staffing/team/{}/tree"),
        ("get", "/api/v1/staffing/team/search"),
        ("post", "/api/v1/staffing/team/semantic-search"),
        ("post", "/api/v1/staffing/team/{}/op/is_unnamed"),
        ("post", "/api/v1/webhooks/webhook-endpoints"),
    ] {
        assert!(
            all.contains(&mounted_routes::operation(method, path)),
            "{method} {path} is not mounted: {all:#?}"
        );
    }
    (all, domains)
}

/// The monolith's combined document lists every route the app mounts, and each
/// domain's document every route that domain's router mounts (issue #1135).
/// The identity, API-key and webhook routes belong to no domain, so only the
/// combined document lists them.
#[tokio::test]
async fn monolith_documents_every_mounted_route() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), "", MONOLITH_GENERATORS, &output).await;
    let (all, domains) = monolith_routes(&output);

    let documented = |name: &str| {
        let path = output.join("src/api/openapi").join(format!("{name}.rs"));
        registered_operations(&read(path), &output.join("src"))
    };
    assert_same(&documented("all"), &all, "monolith");
    for (domain, mounted) in &domains {
        assert_same(&documented(domain), mounted, domain);
    }
}

/// An app without the webhook API does not document it.
#[tokio::test]
async fn monolith_without_webhooks_does_not_document_them() {
    let dir = tempfile::tempdir().unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), "", "\"sea_orm_entity\", \"scaffold\",", &output).await;
    let all = read(output.join("src/api/openapi/all.rs"));
    assert!(!all.contains("webhook"), "{all}");
}

/// Prints the documents the generated app serves.
const DUMP_EXAMPLE: &str = r#"
use utoipa::OpenApi;

fn main() {
    let documents = serde_json::json!({
        "all": app::api::openapi::all::AllApiDoc::openapi(),
        "payroll": app::api::openapi::payroll::PayrollApiDoc::openapi(),
        "staffing": app::api::openapi::staffing::StaffingApiDoc::openapi(),
    });
    println!("{documents}");
}
"#;

/// The documents the compiled app serves: the same routes, unique operation
/// ids, every referenced schema defined, and no schema lost to another of the
/// same name (utoipa keeps one of them, silently).
#[tokio::test]
#[ignore = "builds the generated app (minutes); ops-core lane"]
async fn monolith_serves_a_complete_document() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let output = dir.path().join("generated");
    generate(dir.path(), "", MONOLITH_GENERATORS, &output).await;
    let (all, domains) = monolith_routes(&output);

    // The tree sits under this repo's `target/`, so it names itself the
    // workspace root.
    let manifest = output.join("Cargo.toml");
    let mut text = read(manifest.clone());
    if !text.contains("[workspace]") {
        text.push_str("\n[workspace]\n");
        fs::write(&manifest, &text).unwrap();
    }
    let lib = text
        .split("[lib]")
        .nth(1)
        .and_then(|rest| rest.split("name = \"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .expect("the app names its library");
    fs::create_dir_all(output.join("examples")).unwrap();
    fs::write(
        output.join("examples/dump_openapi.rs"),
        DUMP_EXAMPLE.replace("app::", &format!("{lib}::")),
    )
    .unwrap();
    let run = std::process::Command::new("cargo")
        .args(["run", "--quiet", "--example", "dump_openapi"])
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .current_dir(&output)
        .output()
        .expect("cargo runs");
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let documents: serde_json::Value = serde_json::from_slice(&run.stdout).expect("JSON");

    let served = |name: &str| mounted_routes::document_operations(&documents[name]);
    assert_same(&served("all"), &all, "the served combined document");
    for (domain, mounted) in &domains {
        assert_same(&served(domain), mounted, domain);
    }
    for name in ["all", "payroll", "staffing"] {
        assert_well_formed(name, &documents[name]);
        assert_api_info(name, &documents[name]);
        let broken = openapi_rules::violations(&documents[name], &[]);
        assert!(broken.is_empty(), "{name}:\n{}", broken.join("\n"));
    }

    let fields = |schema: &str| -> Vec<String> {
        documents["all"]["components"]["schemas"][schema]["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("no schema {schema}"))
            .keys()
            .cloned()
            .collect()
    };
    let has = |schema: &str, field: &str| fields(schema).iter().any(|name| name == field);
    assert!(!has("WorkflowStateResponse", "approval_state"));
    assert!(has("WorkflowApprovalStateResponse", "approval_state"));
    assert!(has("SubscriptionResponse", "plan"));
    assert!(has("WebhookSubscriptionResponse", "event_domain"));
}

fn assert_well_formed(name: &str, document: &serde_json::Value) {
    let mut ids = std::collections::BTreeSet::new();
    for item in document["paths"].as_object().unwrap().values() {
        for operation in item.as_object().unwrap().values() {
            if let Some(id) = operation["operationId"].as_str() {
                assert!(ids.insert(id), "{name}: operation id `{id}` repeats");
            }
        }
    }
    let text = document.to_string();
    for reference in text.split("\"#/components/schemas/").skip(1) {
        let schema = reference.split('"').next().unwrap();
        assert!(
            document["components"]["schemas"][schema].is_object(),
            "{name}: `{schema}` is referenced and not defined"
        );
    }
}
