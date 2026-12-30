use super::*;

#[test]
fn worker_name_defaults_to_app_domain() {
    let config = test_config();
    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("common")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert_eq!(domains.len(), 1);
    assert_eq!(domains[0].worker_name, "hr-common");
    assert_eq!(domains[0].worker_lib_name, "hr_common");
}

#[test]
fn explicit_worker_name_wins_over_convention() {
    let config = test_config();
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
    assert_eq!(domains[0].worker_name, "hr-payroll-worker");
    assert_eq!(domains[0].worker_lib_name, "hr_payroll_worker");
}

#[test]
fn service_bindings_fallback_to_depends_on() {
    let config = test_config();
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
    assert_eq!(domains.len(), 1);
    let bindings = &domains[0].service_bindings;
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[0].domain, "common");
    assert_eq!(bindings[0].binding, "COMMON");
    assert_eq!(bindings[0].service_name, "hr-common");
}

#[test]
fn explicit_service_bindings_override_depends_on() {
    // `common` declares both `depends_on = ["payroll"]` and an explicit
    // `service_bindings = ["timecard"]` — the explicit list must win.
    let config = test_config();
    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("common"), scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    let common = domains.iter().find(|d| d.name == "common").unwrap();
    assert_eq!(common.service_bindings.len(), 1);
    assert_eq!(common.service_bindings[0].domain, "timecard");
    assert_eq!(common.service_bindings[0].binding, "TIMECARD");
    assert_eq!(common.service_bindings[0].service_name, "hr-timecard");
}

#[test]
fn hyperdrive_binding_and_cron_passthrough() {
    let config = test_config();
    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("common"), scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    let payroll = domains.iter().find(|d| d.name == "payroll").unwrap();
    assert_eq!(payroll.hyperdrive_binding, "PAYROLL_DB");
    assert_eq!(payroll.cron_triggers, vec!["0 0 * * *"]);
    assert_eq!(
        payroll.custom_domain.as_deref(),
        Some("payroll.example.com/*")
    );
    assert_eq!(payroll.binding, "PAYROLL");

    let common = domains.iter().find(|d| d.name == "common").unwrap();
    assert_eq!(common.hyperdrive_binding, "HYPERDRIVE");
    assert!(common.cron_triggers.is_empty());
    assert!(common.custom_domain.is_none());
    assert_eq!(common.binding, "COMMON");
}

#[test]
fn binding_names_are_uppercase_with_underscores() {
    assert_eq!(worker_binding_name("common"), "COMMON");
    assert_eq!(worker_binding_name("pay-roll"), "PAY_ROLL");
    assert_eq!(default_worker_name("hr", "payroll"), "hr-payroll");
}

#[test]
fn workflow_timers_enable_scheduled_sweep_and_default_cron() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.recruiting]
label = "Recruiting"
schema_dir = "recruiting"
postgres_schema = "recruiting"
entities = ["CandidateType"]

[domains.recruiting.entity_config.CandidateType.workflow]
status_field = "candidate_status_code"
initial_state = "new"
terminal_states = ["hired", "rejected"]

[domains.recruiting.entity_config.CandidateType.workflow.timers.sla]
trigger_on_enter = "screening"
type = "deadline"
duration_hours = 48
target_state = "escalated"
"#,
    )
    .unwrap();

    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("recruiting")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert_eq!(domains.len(), 1);
    assert!(domains[0].has_workflow_timers);
    assert_eq!(domains[0].cron_triggers, vec!["*/1 * * * *"]);

    // A domain without workflow timers does not get the default cron.
    let no_timers = parse_domain_config_str(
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
    let common = build_worker_domains(
        "hr",
        &no_timers,
        vec![scaffold_domain("common")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert!(!common[0].has_workflow_timers);
    assert!(common[0].cron_triggers.is_empty());
}

#[test]
fn webhooks_resolve_queue_binding_name_and_drain_cron() {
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
queue_binding = "TIMECARD_WEBHOOKS"
queue_max_retries = 7
queue_max_concurrency = 10
"#,
    )
    .unwrap();

    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("timecard")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert_eq!(domains.len(), 1);
    let d = &domains[0];
    assert!(d.has_webhooks);
    assert_eq!(d.queue_binding, "TIMECARD_WEBHOOKS");
    assert_eq!(d.queue_name, "hr-timecard-webhooks");
    assert_eq!(d.queue_max_retries, 7);
    assert_eq!(d.queue_max_concurrency, Some(10));
    // Webhook-bearing domains get a periodic drain cron.
    assert_eq!(d.cron_triggers, vec!["*/1 * * * *"]);
}

#[test]
fn webhooks_use_defaults_when_config_keys_absent() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["PayRunType"]
webhooks = true
"#,
    )
    .unwrap();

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
    let d = &domains[0];
    assert!(d.has_webhooks);
    assert_eq!(d.queue_binding, "WEBHOOK_QUEUE");
    assert_eq!(d.queue_name, "hr-payroll-webhooks");
    assert_eq!(d.queue_max_retries, 5);
    assert_eq!(d.queue_max_concurrency, None);
    assert_eq!(d.cron_triggers, vec!["*/1 * * * *"]);

    // Webhooks default off for domains that don't opt in.
    let config = parse_domain_config_str(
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
    let common = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("common")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert!(!common[0].has_webhooks);
}

#[test]
fn integration_dispatch_flag_rides_push_covered_domains() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

[domains.compensation]
label = "Compensation"
schema_dir = "compensation"
postgres_schema = "compensation"
entities = ["PayRunType"]

[domains.common]
label = "Common"
schema_dir = "common"
postgres_schema = "common"
entities = ["CodeType"]
"#,
    )
    .unwrap();

    // Only compensation carries a push-covered entity (issue #553).
    let covered: HashSet<String> = ["compensation".to_string()].into_iter().collect();
    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("compensation"), scaffold_domain("common")],
        None,
        None,
        &covered,
        Default::default(),
        false,
    );
    let compensation = domains.iter().find(|d| d.name == "compensation").unwrap();
    let common = domains.iter().find(|d| d.name == "common").unwrap();
    assert!(compensation.has_integration_dispatch);
    assert!(!common.has_integration_dispatch);

    // Without extension points every worker is uncovered — flag-off
    // byte-identity.
    let domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("compensation"), scaffold_domain("common")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    assert!(domains.iter().all(|d| !d.has_integration_dispatch));
}

/// Issue #702: the workers grant list is a projection of
/// `ScaffoldDomain.postgres_schema`, so the worker scaffold inherits the
/// domain-key resolution from `build_scaffold_domains` — both the
/// per-worker context and the API-key grant schema list must use the
/// DOMAIN key even when `postgres_schema` names a different schema.
#[test]
fn worker_domains_inherit_the_domain_key_schema() {
    let config = parse_domain_config_str(
        r#"
[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll_legacy"
custom_routes = true
"#,
    )
    .expect("config");
    let scaffold = futures::executor::block_on(async {
        let engine = codegraph_core::mock::MockEngine::builder().build();
        let empty: Vec<crate::GenerationEntry> = vec![];
        crate::scaffold::generator::build_scaffold_domains(&engine, &config, &empty)
            .await
            .expect("scaffold domains")
    });

    let domains = build_worker_domains(
        "hr",
        &config,
        scaffold,
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    let payroll = domains
        .iter()
        .find(|d| d.name == "payroll")
        .expect("the custom-routes worker is emitted");
    assert_eq!(
        payroll.postgres_schema, "payroll",
        "the DOMAIN key wins (#702)"
    );
    assert_ne!(payroll.postgres_schema, "payroll_legacy");
}
