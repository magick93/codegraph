use super::*;

/// Render worker_app_state.tera: command handlers are only emitted for
/// entities with commands, and the query-handler hooks argument is only
/// passed when the entity has query hooks (matches the generated
/// command.rs/query.rs `new` signatures).
#[test]
fn worker_app_state_guards_commands_and_query_hooks() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig {
        deployment: DeploymentConfig {
            deployment_topology: DeploymentTopology::Workers,
        },
        identity: IdentityConfig {
            hooks_api_crate: "hr_hooks_api".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let config = test_config();

    let full = scaffold_domain("common");
    let query_only = ScaffoldDomain {
        name: "compliance".to_string(),
        label: "compliance label".to_string(),
        postgres_schema: "compliance".to_string(),
        entities: vec![ScaffoldEntity {
            name: "ComplianceCheckResult".to_string(),
            module_name: "compliance_check_result".to_string(),
            domain: "compliance".to_string(),
            table_name: "compliance_check_result".to_string(),
            has_commands: false,
            append_only: false,
            has_query_hooks: false,
        }],
        has_custom_routes: false,
        has_manual_functions: false,
        has_external_functions: false,
        media: None,
    };
    let mut domains = build_worker_domains(
        "hr",
        &config,
        vec![full, query_only],
        None,
        None,
        &HashSet::new(),
        Default::default(),
        false,
    );
    for d in &mut domains {
        d.domain_types_path = "crates/hr-domain-types".to_string();
        d.hooks_api_path = "crates/hr-hooks-api".to_string();
    }
    let full_domain = domains.iter().find(|d| d.name == "common").unwrap();
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_app_state.tera",
        full_domain,
        &project,
    )
    .unwrap();
    assert!(
        rendered.contains("common_pay_run_commands"),
        "entity with commands must get a command handler field:\n{rendered}"
    );
    assert!(
        rendered.contains("common_pay_run_queries"),
        "entity with query hooks must get a query handler field:\n{rendered}"
    );

    let query_only_domain = domains.iter().find(|d| d.name == "compliance").unwrap();
    let rendered = render_template_with_project(
        &tera,
        "scaffold/worker_app_state.tera",
        query_only_domain,
        &project,
    )
    .unwrap();
    assert!(
        !rendered.contains("compliance_compliance_check_result_commands"),
        "query-only entity must NOT get a command handler field:\n{rendered}"
    );
    assert!(
        rendered.contains("compliance_compliance_check_result_queries"),
        "query-only entity must still get a query handler field:\n{rendered}"
    );
}

/// Render worker_lib.tera: cornucopia workers keep `pub mod entity;` (the
/// routed media handlers reference `crate::entity::...` even though CRUD
/// persistence runs through cornucopia) in addition to the cornucopia
/// client modules.
#[test]
fn worker_lib_declares_entity_in_cornucopia_workers() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = crate::template_engine::create_tera(&template_dir).unwrap();
    let project = ProjectConfig {
        deployment: DeploymentConfig {
            deployment_topology: DeploymentTopology::Workers,
        },
        database: DatabaseConfig {
            persistence_provider: PersistenceProvider::Cornucopia,
            ..Default::default()
        },
        identity: IdentityConfig {
            hooks_api_crate: "hr_hooks_api".to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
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
    let rendered =
        render_template_with_project(&tera, "scaffold/worker_lib.tera", &domains[0], &project)
            .unwrap();
    for needle in [
        "pub mod entity;",
        "pub mod db_client;",
        "pub mod workflow_client;",
    ] {
        assert!(
            rendered.contains(needle),
            "worker lib.rs must declare `{needle}`, got:\n{rendered}"
        );
    }
}

/// Regression: `hooks_api_crate` is a Rust identifier (underscores).
/// Code contexts must reference it verbatim — `hr_hooks_api::HookRegistry`
/// — never the hyphenated package name (invalid as a Rust path). Hyphens
/// belong only in Cargo.toml dependency tables, where cargo normalizes.
#[test]
fn hook_registry_references_use_the_identifier_not_the_package_name() {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    // These monolith templates need a full run context to render here, so
    // assert on their sources: the HookRegistry references must use the
    // identifier verbatim, never the `replace("_" -> "-")` package-name
    // form (invalid as a Rust path).
    for template in ["scaffold/server.tera", "scaffold/app_state.tera"] {
        let src = std::fs::read_to_string(template_dir.join(template)).unwrap();
        assert!(
            src.contains("{{ project.hooks_api_crate }}::HookRegistry"),
            "{template} must reference the crate identifier verbatim in code position"
        );
        assert!(
            !src.contains("replace(from=\"_\", to=\"-\") }}::HookRegistry"),
            "{template} must not hyphenate the crate identifier in code position"
        );
    }
}
