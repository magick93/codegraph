use super::*;

/// Issue #625 PR-C: the `[[r2_buckets]]` wrangler block renders ONLY for
/// a domain whose media provider is r2 (binding + bucket from the plan);
/// supabase / no-media domains keep the byte-identical wrangler.
#[test]
fn worker_wrangler_renders_r2_buckets_only_for_r2_media_domains() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();
    let config = test_config();

    // r2 media domain: the block renders and the toml parses.
    let mut domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    domains[0].media_r2 = Some(WorkerMediaR2 {
        binding: "MEDIA_BUCKET".to_string(),
        bucket: "person-media".to_string(),
    });
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
    assert_eq!(
        parsed["r2_buckets"][0]["binding"].as_str(),
        Some("MEDIA_BUCKET")
    );
    assert_eq!(
        parsed["r2_buckets"][0]["bucket_name"].as_str(),
        Some("person-media")
    );

    // No media ⇒ no block (byte-identity with the pre-#632 wrangler).
    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
    assert!(
        parsed.get("r2_buckets").is_none(),
        "no media ⇒ no r2_buckets block: {rendered}"
    );
}

/// Render the per-domain wrangler template and assert the TOML output.
#[test]
fn worker_wrangler_renders_hyperdrive_services_crons_and_routes() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();

    let config = test_config();
    let mut domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    domains[0].domain_types_path = "../../crates/hr-domain-types".to_string();

    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");

    assert_eq!(parsed["name"].as_str(), Some("hr-payroll-worker"));
    assert_eq!(parsed["main"].as_str(), Some("build/worker/shim.mjs"));
    assert!(
        parsed["build"]["command"]
            .as_str()
            .unwrap()
            .contains("--features cloudflare-worker"),
        "build command must enable the cloudflare-worker feature"
    );
    assert_eq!(
        parsed["hyperdrive"][0]["binding"].as_str(),
        Some("PAYROLL_DB")
    );
    assert_eq!(parsed["services"][0]["binding"].as_str(), Some("COMMON"));
    assert_eq!(parsed["services"][0]["service"].as_str(), Some("hr-common"));
    assert_eq!(parsed["triggers"]["crons"][0].as_str(), Some("0 0 * * *"));
    assert_eq!(
        parsed["routes"][0]["pattern"].as_str(),
        Some("payroll.example.com/*")
    );
}

/// Render the per-domain wrangler template for a webhook-bearing domain and
/// assert the Cloudflare Queues producer + consumer + drain cron.
#[test]
fn worker_wrangler_renders_queues_when_webhooks_enabled() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();

    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

[domains.timecard]
label = "Timecard"
schema_dir = "timecard"
postgres_schema = "timecard"
entities = ["TimeEntryType"]
webhooks = true
queue_name = "hr-timecard-webhooks"
queue_binding = "TIMECARD_WEBHOOKS"
queue_max_retries = 7
queue_max_concurrency = 10
"#,
    )
    .unwrap();

    let mut domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("timecard")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    domains[0].domain_types_path = "../../crates/hr-domain-types".to_string();

    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");

    let producers = parsed["queues"]["producers"].as_array().expect("producers");
    assert_eq!(producers.len(), 1);
    assert_eq!(producers[0]["binding"].as_str(), Some("TIMECARD_WEBHOOKS"));
    assert_eq!(producers[0]["queue"].as_str(), Some("hr-timecard-webhooks"));

    let consumers = parsed["queues"]["consumers"].as_array().expect("consumers");
    assert_eq!(consumers.len(), 1);
    assert_eq!(consumers[0]["queue"].as_str(), Some("hr-timecard-webhooks"));
    assert_eq!(consumers[0]["max_retries"].as_integer(), Some(7));
    assert_eq!(consumers[0]["max_concurrency"].as_integer(), Some(10));

    // Webhook-bearing domains get the drain cron even without workflow timers.
    assert_eq!(parsed["triggers"]["crons"][0].as_str(), Some("*/1 * * * *"));
}

/// The `observability` config key resolves into `WorkerDomain.observability`
/// (default off) and emits an `[observability]` block in the wrangler only
/// when enabled.
#[test]
fn worker_wrangler_renders_observability_block_only_when_enabled() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();

    let enabled = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
observability = true
"#,
    )
    .unwrap();

    let domains = build_worker_domains(
        "hr",
        &enabled,
        vec![scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert!(domains[0].observability);
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
    assert_eq!(parsed["observability"]["enabled"].as_bool(), Some(true));
    assert_eq!(
        parsed["observability"]["head_sampling_rate"].as_float(),
        Some(1.0)
    );
    // Issue #960: traces on; no destinations unless configured.
    assert_eq!(
        parsed["observability"]["traces"]["enabled"].as_bool(),
        Some(true)
    );
    assert!(
        parsed["observability"]["traces"]
            .get("destinations")
            .is_none()
    );
    assert!(parsed["observability"].get("logs").is_none());

    // `observability_destinations` exports logs and traces over OTel.
    let exporting = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
observability = true
observability_destinations = ["honeycomb-traces", "grafana"]
"#,
    )
    .unwrap();
    let domains = build_worker_domains(
        "hr",
        &exporting,
        vec![scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
    let expected = toml::Value::Array(vec!["honeycomb-traces".into(), "grafana".into()]);
    assert_eq!(parsed["observability"]["traces"]["destinations"], expected);
    assert_eq!(parsed["observability"]["logs"]["destinations"], expected);
    assert_eq!(
        parsed["observability"]["logs"]["enabled"].as_bool(),
        Some(true)
    );

    // A domain without the key does not get the block (byte-identical to
    // the pre-observability output).
    let disabled = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
"#,
    )
    .unwrap();
    let domains = build_worker_domains(
        "hr",
        &disabled,
        vec![scaffold_domain("common")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert!(!domains[0].observability);
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_wrangler.tera",
        &domains[0],
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&rendered).expect("wrangler.toml must parse");
    assert!(parsed.get("observability").is_none());
}
