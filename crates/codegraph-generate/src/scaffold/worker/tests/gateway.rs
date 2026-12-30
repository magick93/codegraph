use super::*;

/// Issue #1080: the gateway answers CORS preflights for every header the
/// generated UI client sends. A header missing here makes every browser
/// write die in the preflight ("Failed to fetch"), while reads work.
#[test]
fn gateway_cors_allows_every_header_the_ui_client_sends() {
    let client = include_str!("../../../../templates/ui/scaffold/api_client.tera");
    let cors = include_str!("../../../../templates/scaffold/gateway_cors.tera");
    let allow_line = cors
        .lines()
        .find(|l| l.contains("authorization, content-type"))
        .expect("gateway_cors.tera declares the allow-header list");
    let allowed: Vec<String> = allow_line
        .trim()
        .trim_matches(|c| c == '"' || c == ';')
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    // CORS-safelisted request headers need no allow-list entry.
    const SAFELISTED: [&str; 3] = ["accept", "accept-language", "content-language"];
    let mut sent = Vec::new();
    for line in client.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix('\'') else {
            continue;
        };
        let Some((name, tail)) = rest.split_once('\'') else {
            continue;
        };
        if !tail.trim_start().starts_with(':') || name.is_empty() {
            continue;
        }
        if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        {
            sent.push(name.to_ascii_lowercase());
        }
    }
    assert!(
        sent.contains(&"x-correlation-id".to_string()),
        "scan found {sent:?}"
    );
    for header in sent {
        if SAFELISTED.contains(&header.as_str()) {
            continue;
        }
        assert!(
            allowed.contains(&header),
            "the UI client sends `{header}` but the gateway CORS allow list is {allowed:?}"
        );
    }
}

/// Issue #917: with cases on Cloudflare Workflows the gateway binds the
/// cases worker as `CASES`, so `/api/v1/cases/*` forwards there; without
/// them neither template mentions it.
/// Issue #1076: the UI addresses `/api/v1/webhooks/*`; the gateway
/// forwards it to the first gateway-bound domain with webhooks enabled.
/// Without one the gateway renders byte-identically.
#[test]
fn gateway_forwards_the_webhooks_path_to_a_webhook_domain() {
    let config = parse_domain_config_str(
        r#"
[defaults]
operations = ["create", "read"]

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
webhooks = true
"#,
    )
    .unwrap();
    let build = || {
        build_worker_domains(
            "hr",
            &config,
            vec![scaffold_domain("payroll"), scaffold_domain("timecard")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        )
    };
    let domains = build();
    assert_eq!(webhook_host_binding(&domains).as_deref(), Some("TIMECARD"));
    assert_eq!(
        webhook_host_binding(&domains[..1]),
        None,
        "no webhook domain"
    );
    let mut named = build();
    named[0].name = "webhooks".to_string();
    assert_eq!(
        webhook_host_binding(&named),
        None,
        "a `webhooks` domain owns the path"
    );

    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();
    let render = |binding: Option<String>, template: &str| {
        let ctx = WorkerScaffoldContext {
            compatibility_date: codegraph_config::DEFAULT_COMPATIBILITY_DATE.to_string(),
            head_sampling_rate: 1.0,
            gateway_env_sections: String::new(),
            app_name: "hr".to_string(),
            gateway_name: "hr-gateway".to_string(),
            gateway_lib_name: "hr_gateway".to_string(),
            domains: build(),
            codegraph_workflow_path: String::new(),
            type_contracts_path: String::new(),
            gateway_observability: false,
            gateway_observability_destinations: Vec::new(),
            cases_worker: None,
            webhook_host_binding: binding,
            gateway_platform: false,
            gateway_auth_routes: false,
            openapi_crate: None,
            openapi_omissions: Vec::new(),
            separation_of_duties: false,
        };
        render_template_with_project(&tera, template, &ctx, &project).unwrap()
    };
    for template in ["scaffold/gateway.tera", "scaffold/gateway_main.tera"] {
        let routed = render(Some("TIMECARD".to_string()), template);
        assert!(
            routed.contains(
                "let binding = if domain == \"webhooks\" {\n            \"TIMECARD\".to_string()"
            ),
            "{template}: {routed}"
        );
        let plain = render(None, template);
        // Issue #1155: what `/version` was built from.
        assert!(
            plain.contains("option_env!(\"BUILD_GIT_COMMIT\")")
                && plain.contains("env!(\"BUILD_TIME\")"),
            "{template}: {plain}"
        );
        assert!(!plain.contains("domain == \"webhooks\""), "{template}");
        assert!(
            plain.contains(
                "        let binding = domain.replace('-', \"_\").to_ascii_uppercase();\n"
            ),
            "{template}"
        );
    }
}

#[test]
fn gateway_binds_the_cases_worker_only_when_cases_run_on_workflows() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();
    for cases_worker in [None, Some("hr-cases".to_string())] {
        let domains = build_worker_domains(
            "hr",
            &test_config(),
            vec![scaffold_domain("payroll")],
            None,
            None,
            &HashSet::new(),
            Default::default(),
            false,
        );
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
            cases_worker: cases_worker.clone(),
            webhook_host_binding: None,
            gateway_platform: false,
            gateway_auth_routes: false,
            openapi_crate: None,
            openapi_omissions: Vec::new(),
            separation_of_duties: false,
        };
        let wrangler =
            render_template_with_project(&tera, "scaffold/gateway_wrangler.tera", &ctx, &project)
                .unwrap();
        let parsed: toml::Value = toml::from_str(&wrangler).expect("wrangler.toml must parse");
        let services = parsed["services"].as_array().unwrap();
        let bound = services
            .iter()
            .any(|service| service["binding"].as_str() == Some("CASES"));
        assert_eq!(bound, cases_worker.is_some(), "{wrangler}");
        let gateway =
            render_template_with_project(&tera, "scaffold/gateway.tera", &ctx, &project).unwrap();
        assert_eq!(
            gateway.contains("(\"CASES\", \"hr-cases\"),"),
            cases_worker.is_some(),
            "{gateway}"
        );
    }
}

/// Render the gateway wrangler + workspace manifest templates.
#[test]
fn gateway_wrangler_and_workspace_manifest_render() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig::default();

    let config = test_config();
    let mut domains = build_worker_domains(
        "hr",
        &config,
        vec![scaffold_domain("common"), scaffold_domain("payroll")],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    for domain in &mut domains {
        domain.domain_types_path = "../../crates/hr-domain-types".to_string();
    }
    // No deploy shape: every domain is gateway-bound (bind-all, the
    // pre-deploy behavior) and the rendered wrangler is unchanged.
    assert!(domains.iter().all(|d| d.in_gateway));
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
    assert_eq!(parsed["name"].as_str(), Some("hr-gateway"));
    let services = parsed["services"].as_array().expect("services array");
    assert_eq!(services.len(), 2, "one service binding per domain");
    let bindings: Vec<&str> = services
        .iter()
        .map(|s| s["binding"].as_str().unwrap())
        .collect();
    assert!(bindings.contains(&"COMMON"));
    assert!(bindings.contains(&"PAYROLL"));

    let manifest = render_template_with_project(
        &tera,
        "scaffold/workers_workspace_cargo_toml.tera",
        &ctx,
        &project,
    )
    .unwrap();
    let parsed: toml::Value = toml::from_str(&manifest).expect("workspace manifest must parse");
    let members = parsed["workspace"]["members"].as_array().unwrap();
    let member_names: Vec<&str> = members.iter().map(|m| m.as_str().unwrap()).collect();
    assert!(member_names.contains(&"gateway"));
    assert!(member_names.contains(&"common"));
    assert!(member_names.contains(&"payroll"));
    assert_eq!(member_names.len(), 3);
    assert!(parsed["workspace"]["dependencies"].get("worker").is_some());
}
