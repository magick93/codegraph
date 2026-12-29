//! Deploy environments (crewbase#111): the rendered `[env.*]` sections.

use std::collections::HashSet;
use std::path::Path;

use codegraph_config::DomainConfig;
use codegraph_config::config::parse_domain_config_str;

use super::generator::{ScaffoldDomain, ScaffoldEntity};
use super::worker::{WorkerDomain, build_worker_domains};
use super::worker_env::{GatewayEnvFacts, gateway_env_sections, validate, worker_env_sections};
use crate::project_config::ProjectConfig;
use crate::render_template_with_project;

const DOMAINS: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "core"
cron_triggers = ["0 0 * * *"]
webhooks = true

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
service_bindings = ["core"]
custom_domain = "payroll.example.com/*"

[domains.wellness]
label = "Wellness"
schema_dir = "wellness"
postgres_schema = "wellness"
"#;

const ENVIRONMENTS: &str = r#"
[workers]
compatibility_date = "2026-12-01"
head_sampling_rate = 0.5

[workers.environments.staging]
domains = ["core", "payroll"]
hyperdrive_id = "hd-staging"
hyperdrive_ids = { payroll = "hd-staging-payroll" }
hyperdrive_nocache_id = "hd-staging-nocache"
gateway_custom_domain = "staging-api.example.com"
custom_domains = { payroll = "staging-payroll.example.com" }
crons = false

[workers.environments.staging.vars]
SUPABASE_URL = "https://staging.supabase.example.com"

[workers.environments.staging.gateway_vars]
CORS_ALLOWED_ORIGINS = "https://staging.app.example.com"

[workers.environments.production]
name_suffix = ""
hyperdrive_id = "hd-prod"
hyperdrive_nocache_id = "hd-prod-nocache"
hyperdrive_nocache_ids = { core = "hd-prod-core-nocache" }
"#;

fn config(extra: &str) -> DomainConfig {
    parse_domain_config_str(&format!("{DOMAINS}\n{extra}")).expect("valid domains.toml")
}

fn scaffold_domain(name: &str) -> ScaffoldDomain {
    ScaffoldDomain {
        name: name.to_string(),
        label: name.to_string(),
        postgres_schema: name.to_string(),
        entities: vec![ScaffoldEntity {
            name: "Thing".to_string(),
            module_name: "thing".to_string(),
            domain: name.to_string(),
            table_name: "thing".to_string(),
            has_commands: true,
            append_only: false,
            has_query_hooks: true,
        }],
        has_custom_routes: false,
        has_manual_functions: false,
        has_external_functions: false,
        media: None,
    }
}

fn domains(config: &DomainConfig) -> Vec<WorkerDomain> {
    build_worker_domains(
        "hr",
        config,
        ["core", "payroll", "wellness"]
            .into_iter()
            .map(scaffold_domain)
            .collect(),
        None,
        None,
        &HashSet::new(),
        crate::events::DrainDelivery::default(),
        false,
    )
}

fn domain<'a>(domains: &'a [WorkerDomain], name: &str) -> &'a WorkerDomain {
    domains.iter().find(|d| d.name == name).expect("domain")
}

fn render_worker(config: &DomainConfig, name: &str) -> toml::Value {
    let mut all = domains(config);
    for d in &mut all {
        d.env_sections = worker_env_sections(config, d);
    }
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        domain(&all, name),
        &ProjectConfig::default(),
    )
    .unwrap();
    toml::from_str(&rendered)
        .unwrap_or_else(|e| panic!("wrangler.toml must parse: {e}\n{rendered}"))
}

fn env<'a>(wrangler: &'a toml::Value, name: &str) -> Option<&'a toml::Value> {
    wrangler.get("env").and_then(|e| e.get(name))
}

#[test]
fn top_level_carries_the_configured_date_and_no_empty_secret_vars() {
    let wrangler = render_worker(&config(ENVIRONMENTS), "core");
    assert_eq!(wrangler["compatibility_date"].as_str(), Some("2026-12-01"));
    assert!(
        wrangler.get("vars").is_none(),
        "empty secret placeholders shadow real secrets and defeat the JWT_SECRET fallback"
    );
}

#[test]
fn default_compatibility_date_without_workers_config() {
    let wrangler = render_worker(&config(""), "core");
    assert_eq!(
        wrangler["compatibility_date"].as_str(),
        Some(codegraph_config::DEFAULT_COMPATIBILITY_DATE)
    );
    assert!(
        wrangler.get("env").is_none(),
        "no environments, no [env] sections"
    );
}

#[test]
fn staging_section_repeats_bindings_under_suffixed_names() {
    let wrangler = render_worker(&config(ENVIRONMENTS), "payroll");
    let staging = env(&wrangler, "staging").expect("[env.staging]");
    assert_eq!(staging["name"].as_str(), Some("hr-payroll-staging"));
    assert_eq!(
        staging["hyperdrive"][0]["id"].as_str(),
        Some("hd-staging-payroll"),
        "the per-domain id overrides the shared one"
    );
    assert_eq!(
        staging["hyperdrive"][0]["binding"].as_str(),
        Some("HYPERDRIVE")
    );
    assert_eq!(staging["services"][0]["binding"].as_str(), Some("CORE"));
    assert_eq!(
        staging["services"][0]["service"].as_str(),
        Some("hr-core-staging")
    );
    assert_eq!(
        staging["vars"]["SUPABASE_URL"].as_str(),
        Some("https://staging.supabase.example.com")
    );
    let route = &staging["routes"][0];
    assert_eq!(
        route["pattern"].as_str(),
        Some("staging-payroll.example.com")
    );
    assert_eq!(route["custom_domain"].as_bool(), Some(true));
}

#[test]
fn queues_are_suffixed_and_crons_can_be_turned_off() {
    let wrangler = render_worker(&config(ENVIRONMENTS), "core");
    let staging = env(&wrangler, "staging").expect("[env.staging]");
    let queues = &staging["queues"];
    assert_eq!(
        queues["producers"][0]["queue"].as_str(),
        Some("hr-core-webhooks-staging")
    );
    assert_eq!(
        queues["consumers"][0]["queue"].as_str(),
        Some("hr-core-webhooks-staging")
    );
    assert_eq!(
        staging["triggers"]["crons"].as_array().map(Vec::len),
        Some(0)
    );
    assert_eq!(
        staging["routes"].as_array().map(Vec::len),
        Some(0),
        "an environment never inherits a top-level route"
    );
    // Production keeps the crons (inherited) and the top-level names.
    let production = env(&wrangler, "production").expect("[env.production]");
    assert!(production.get("triggers").is_none());
    assert_eq!(production["name"].as_str(), Some("hr-core"));
    assert_eq!(
        production["queues"]["producers"][0]["queue"].as_str(),
        Some("hr-core-webhooks")
    );
}

#[test]
fn a_domain_outside_the_footprint_gets_no_section() {
    let wrangler = render_worker(&config(ENVIRONMENTS), "wellness");
    assert!(env(&wrangler, "staging").is_none());
    assert!(env(&wrangler, "production").is_some());
}

#[test]
fn gateway_binds_only_the_deployed_domains() {
    let config = config(ENVIRONMENTS);
    let all = domains(&config);
    let sections = gateway_env_sections(
        &config,
        &all,
        &GatewayEnvFacts {
            gateway_name: "hr-gateway",
            platform_db: true,
            cases_worker: Some("hr-cases"),
        },
    );
    let parsed: toml::Value = toml::from_str(&sections).expect("sections parse");
    let staging = &parsed["env"]["staging"];
    assert_eq!(staging["name"].as_str(), Some("hr-gateway-staging"));
    let services: Vec<(&str, &str)> = staging["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["binding"].as_str().unwrap(),
                s["service"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        services,
        vec![
            ("CORE", "hr-core-staging"),
            ("PAYROLL", "hr-payroll-staging"),
            ("CASES", "hr-cases-staging"),
        ]
    );
    assert_eq!(
        staging["vars"]["CORS_ALLOWED_ORIGINS"].as_str(),
        Some("https://staging.app.example.com")
    );
    assert_eq!(
        staging["vars"]["SUPABASE_URL"].as_str(),
        Some("https://staging.supabase.example.com")
    );
    assert_eq!(
        staging["hyperdrive"][0]["binding"].as_str(),
        Some("PLATFORM_DB")
    );
    assert_eq!(staging["hyperdrive"][0]["id"].as_str(), Some("hd-staging"));
    assert_eq!(
        staging["routes"][0]["pattern"].as_str(),
        Some("staging-api.example.com")
    );
    let production = &parsed["env"]["production"];
    assert_eq!(production["services"].as_array().map(Vec::len), Some(4));
}

#[test]
fn validation_refuses_a_secret_as_a_var() {
    let config = config(
        "[workers.environments.staging]\nhyperdrive_id = \"x\"\n\
         [workers.environments.staging.vars]\nSUPABASE_JWT_SECRET = \"oops\"\n",
    );
    let err = validate(&config, &domains(&config)).unwrap_err();
    assert!(err.contains("`SUPABASE_JWT_SECRET` is a secret"), "{err}");
    assert!(
        err.contains("wrangler secret put SUPABASE_JWT_SECRET --env staging"),
        "{err}"
    );
}

#[test]
fn validation_refuses_a_missing_hyperdrive_id() {
    let config = config("[workers.environments.staging]\ndomains = [\"core\"]\n");
    let err = validate(&config, &domains(&config)).unwrap_err();
    assert!(
        err.contains("no Hyperdrive id for the `core` worker"),
        "{err}"
    );
}

/// A draining worker (core has webhooks) binds its cache-disabled config
/// beside the cached one in every environment (issue #1082), and so does a
/// worker with no drain, for its auth checks (issue #1106).
#[test]
fn every_worker_binds_the_cache_disabled_config() {
    let wrangler = render_worker(&config(ENVIRONMENTS), "core");
    let top: Vec<&str> = wrangler["hyperdrive"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["binding"].as_str().unwrap())
        .collect();
    assert_eq!(top, ["HYPERDRIVE", "HYPERDRIVE_NOCACHE"]);
    let staging = env(&wrangler, "staging").expect("[env.staging]");
    assert_eq!(
        staging["hyperdrive"][1]["binding"].as_str(),
        Some("HYPERDRIVE_NOCACHE")
    );
    assert_eq!(
        staging["hyperdrive"][1]["id"].as_str(),
        Some("hd-staging-nocache")
    );
    let production = env(&wrangler, "production").expect("[env.production]");
    assert_eq!(
        production["hyperdrive"][1]["id"].as_str(),
        Some("hd-prod-core-nocache"),
        "the per-domain id overrides the shared one"
    );

    // Issue #1106: a worker that drains nothing still binds it — its auth
    // middleware reads through it.
    let payroll = render_worker(&config(ENVIRONMENTS), "payroll");
    assert_eq!(payroll["hyperdrive"].as_array().map(Vec::len), Some(2));
    let staging = env(&payroll, "staging").expect("[env.staging]");
    assert_eq!(
        staging["hyperdrive"][1]["binding"].as_str(),
        Some("HYPERDRIVE_NOCACHE")
    );
}

#[test]
fn validation_refuses_a_draining_worker_without_a_cache_disabled_id() {
    let config =
        config("[workers.environments.staging]\ndomains = [\"core\"]\nhyperdrive_id = \"x\"\n");
    let err = validate(&config, &domains(&config)).unwrap_err();
    assert!(
        err.contains("no cache-disabled Hyperdrive id for the `core` worker"),
        "{err}"
    );
    assert!(err.contains("--caching-disabled"), "{err}");
}

#[test]
fn validation_refuses_a_binding_to_an_undeployed_worker() {
    let config = config(
        "[workers.environments.staging]\ndomains = [\"payroll\"]\nhyperdrive_id = \"x\"\nhyperdrive_nocache_id = \"y\"\n",
    );
    let err = validate(&config, &domains(&config)).unwrap_err();
    assert!(
        err.contains("the `payroll` worker binds `core`, which this environment does not deploy"),
        "{err}"
    );
}

#[test]
fn validation_refuses_unknown_domains() {
    let config =
        config("[workers.environments.staging]\ndomains = [\"nope\"]\nhyperdrive_id = \"x\"\n");
    let err = validate(&config, &domains(&config)).unwrap_err();
    assert!(err.contains("`domains` names `nope`"), "{err}");
}

#[test]
fn validation_accepts_the_reference_environments() {
    let config = config(ENVIRONMENTS);
    validate(&config, &domains(&config)).expect("valid environments");
}

/// The gateway installs the console subscriber and panic hook when any
/// domain turns observability on (issue #960 leftover).
#[test]
fn gateway_observability_installs_the_console_subscriber() {
    let config = config("");
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();
    for on in [false, true] {
        let ctx = super::worker::WorkerScaffoldContext {
            compatibility_date: config.workers.compatibility_date().to_string(),
            head_sampling_rate: 1.0,
            gateway_env_sections: String::new(),
            app_name: "hr".to_string(),
            gateway_name: "hr-gateway".to_string(),
            gateway_lib_name: "hr_gateway".to_string(),
            domains: domains(&config),
            codegraph_workflow_path: String::new(),
            type_contracts_path: String::new(),
            gateway_observability: on,
            gateway_observability_destinations: Vec::new(),
            cases_worker: None,
            webhook_host_binding: None,
            gateway_platform: false,
            gateway_auth_routes: false,
            openapi_crate: None,
            openapi_omissions: Vec::new(),
            separation_of_duties: false,
        };
        let gateway =
            render_template_with_project(&tera, "scaffold/gateway.tera", &ctx, &project).unwrap();
        assert_eq!(
            gateway.contains("super::console_observability::init();"),
            on
        );
        assert_eq!(gateway.contains("struct WasmConsoleSubscriber"), on);
        let cargo =
            render_template_with_project(&tera, "scaffold/gateway_cargo_toml.tera", &ctx, &project)
                .unwrap();
        assert_eq!(cargo.contains("console_error_panic_hook"), on);
        toml::from_str::<toml::Value>(&cargo).expect("Cargo.toml parses");
    }
}

/// A worker that calls generated write functions (issue #1091,
/// `db_statement_functions`) needs the cache-disabled config too: a write
/// the query cache answers never runs.
#[test]
fn a_write_function_worker_needs_a_cache_disabled_id() {
    let config = config(
        "[workers.environments.staging]\nhyperdrive_id = \"x\"\nhyperdrive_nocache_ids = { core = \"y\" }\n",
    );
    let mut workers = domains(&config);
    // Without the auth checks (issue #1106) only the write functions ask for it.
    for worker in &mut workers {
        worker.fresh_auth = false;
    }
    let baseline = validate(&config, &workers);
    assert!(baseline.is_ok(), "payroll drains nothing: {baseline:?}");
    for worker in &mut workers {
        worker.fresh_writes = true;
    }
    assert!(domain(&workers, "payroll").needs_fresh_reads());
    let err = validate(&config, &workers).unwrap_err();
    assert!(
        err.contains("no cache-disabled Hyperdrive id for the `payroll` worker"),
        "{err}"
    );
    assert!(err.contains("generated write function"), "{err}");
}

/// The gateway's platform plane renders the shared `db_client.rs`, which
/// uses `futures` under `db_statement_functions` (issue #1100): every crate
/// the rendered client names must be a dependency of the gateway.
#[test]
fn gateway_platform_declares_every_crate_its_db_client_uses() {
    let config = config("");
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let mut project = ProjectConfig::default();
    project.database.persistence_provider = crate::profile::PersistenceProvider::Cornucopia;
    let ctx = super::worker::WorkerScaffoldContext {
        compatibility_date: config.workers.compatibility_date().to_string(),
        head_sampling_rate: 1.0,
        gateway_env_sections: String::new(),
        app_name: "hr".to_string(),
        gateway_name: "hr-gateway".to_string(),
        gateway_lib_name: "hr_gateway".to_string(),
        domains: domains(&config),
        codegraph_workflow_path: String::new(),
        type_contracts_path: String::new(),
        gateway_observability: false,
        gateway_observability_destinations: Vec::new(),
        cases_worker: None,
        webhook_host_binding: None,
        gateway_platform: true,
        gateway_auth_routes: true,
        openapi_crate: None,
        openapi_omissions: Vec::new(),
        separation_of_duties: false,
    };
    // The shared client the gateway renders (worker.rs `gateway_platform_files`).
    let db_client = include_str!("../../templates/scaffold/db_client.tera");
    assert!(db_client.contains("futures::lock::Mutex"));
    // Declared exactly when the client uses it: an unused dependency is a
    // cargo warning, and the generated tree builds warning-free.
    for on in [false, true] {
        project.codegen.db_statement_functions = on;
        let cargo =
            render_template_with_project(&tera, "scaffold/gateway_cargo_toml.tera", &ctx, &project)
                .unwrap();
        let manifest: toml::Value = toml::from_str(&cargo).expect("Cargo.toml parses");
        let deps = manifest["dependencies"].as_table().unwrap();
        assert_eq!(deps.contains_key("futures"), on, "{cargo}");
    }
}

/// Issue #1106: every worker's auth middleware reads through the
/// cache-disabled config, so a deployed worker without its id is refused.
#[test]
fn every_deployed_worker_needs_a_cache_disabled_id_for_its_auth_checks() {
    let config = config(
        "[workers.environments.staging]\nhyperdrive_id = \"x\"\nhyperdrive_nocache_ids = { core = \"y\" }\n",
    );
    let workers = domains(&config);
    assert!(domain(&workers, "payroll").needs_fresh_reads());
    let err = validate(&config, &workers).unwrap_err();
    assert!(
        err.contains("no cache-disabled Hyperdrive id for the `payroll` worker"),
        "{err}"
    );
    assert!(err.contains("auth checks"), "{err}");
}

/// Issue #1115: a background operation's queue carries one job per
/// invocation, under a suffixed name per environment.
#[test]
fn an_operations_queue_is_suffixed_and_takes_one_job_per_batch() {
    let config = config(
        "[workers.environments.staging]\nhyperdrive_id = \"x\"\nhyperdrive_nocache_id = \"y\"\n",
    );
    let mut core = domains(&config).remove(0);
    core.operation_queue = Some("hr-core-operations".to_string());
    core.env_sections = worker_env_sections(&config, &core);
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &core,
        &ProjectConfig::default(),
    )
    .unwrap();
    let wrangler: toml::Value = toml::from_str(&rendered)
        .unwrap_or_else(|e| panic!("wrangler.toml must parse: {e}\n{rendered}"));
    let staging = env(&wrangler, "staging").expect("[env.staging]");
    for (section, queue) in [
        (&wrangler, "hr-core-operations"),
        (staging, "hr-core-operations-staging"),
    ] {
        let find = |side: &str| {
            section["queues"][side]
                .as_array()
                .into_iter()
                .flatten()
                .find(|q| q["queue"].as_str() == Some(queue))
                .unwrap_or_else(|| panic!("no {side} entry for {queue}:\n{rendered}"))
        };
        assert_eq!(
            find("producers")["binding"].as_str(),
            Some("OPERATION_QUEUE")
        );
        assert_eq!(find("consumers")["max_batch_size"].as_integer(), Some(1));
        assert_eq!(section["limits"]["cpu_ms"].as_integer(), Some(300_000));
    }
}

/// The cron re-sends lost and retried jobs, so turning it off is refused.
#[test]
fn validation_refuses_background_operations_without_crons() {
    let config = config(ENVIRONMENTS);
    let mut all = domains(&config);
    validate(&config, &all).expect("the reference environments");
    all[0].operation_queue = Some("hr-core-operations".to_string());
    let err = validate(&config, &all).unwrap_err();
    assert!(
        err.contains("`crons = false`, but the `core` worker runs background operations"),
        "{err}"
    );
}
