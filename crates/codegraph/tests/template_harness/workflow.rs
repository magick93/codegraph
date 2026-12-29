use crate::harness::{
    setup_mock, test_domain_config, test_generation_order, test_project_config, test_tera,
};
use codegraph::generate;
#[allow(unused_imports)]
use codegraph::generate::traits::{DomainGenerator, EntityGenerator, GlobalGenerator};
use codegraph_core::mock::MockEngine;
use codegraph_core::types::SchemaNode;

// === Workflow Action Tests ===

#[tokio::test]
async fn workflow_action_calls_service() {
    let mock = setup_mock().await;
    let config = test_domain_config();
    let tera = test_tera();
    let output_dir = std::path::PathBuf::from("/tmp/hr-graph-test-harness-wf-action");

    let generator = generate::api::workflow_action::WorkflowActionGenerator::new(&output_dir);
    let files = generator
        .generate(
            &mock,
            "CandidateType",
            "recruiting",
            &config,
            &tera,
            &test_project_config(),
        )
        .await
        .unwrap();

    assert_eq!(files.len(), 1);
    let content = &files[0].content;
    assert!(
        content.contains("workflow_service"),
        "Should call workflow_service. Got:\n{}",
        content
    );
    assert!(
        content.contains("TransitionContext"),
        "Should build TransitionContext. Got:\n{}",
        content
    );
    // transition handler should not return NOT_IMPLEMENTED
    assert!(
        content.contains("pub async fn transition("),
        "Should have transition handler. Got:\n{}",
        content
    );
    assert!(
        content.contains("AppError"),
        "Should use AppError for workflow error handling. Got:\n{}",
        content
    );
}

/// Regression test: workflow_action template must render for child entities.
/// ScreeningReportType (child of OrderType with workflow) was silently dropped
/// because workflow_action.tera referenced parent_path_segment/parent_domain
/// which were missing from WorkflowActionContext.
#[tokio::test]
async fn workflow_action_child_entity_renders() {
    let parent_schema = SchemaNode {
        namespace: None,
        schema_id: "compensation/json/CompensationType.json".to_string(),
        title: "CompensationType".to_string(),
        description: Some("Compensation package".to_string()),
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some("compensation".to_string()),
        rel_path: "compensation/json/CompensationType.json".to_string(),
        name: "Compensation".to_string(),
        table_name: None,
        api_path_segment: "compensation".to_string(),
        parent_schema: None,
        is_entity: true,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: false,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    };
    let child_schema = SchemaNode {
        namespace: None,
        schema_id: "compensation/json/RewardType.json".to_string(),
        title: "RewardType".to_string(),
        description: Some("A reward within compensation".to_string()),
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some("compensation".to_string()),
        rel_path: "compensation/json/RewardType.json".to_string(),
        name: "Reward".to_string(),
        table_name: None,
        api_path_segment: "reward".to_string(),
        parent_schema: None,
        is_entity: true,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: false,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    };

    let mock = MockEngine::builder()
        .with_schema(parent_schema)
        .with_schema(child_schema)
        .build();

    let config = test_domain_config();
    let tera = test_tera();
    let output_dir = std::path::PathBuf::from("/tmp/hr-graph-test-wf-child");

    let parent_candidates = vec![codegraph_core::types::ParentCandidate {
        child_title: "RewardType".to_string(),
        parent_title: "CompensationType".to_string(),
        field_name: "compensation_type_id".to_string(),
        source: codegraph_core::types::DetectionSource::ScalarRef,
    }];

    let generator = generate::api::workflow_action::WorkflowActionGenerator::new(&output_dir)
        .with_parent_candidates(parent_candidates);
    let files = generator
        .generate(
            &mock,
            "RewardType",
            "compensation",
            &config,
            &tera,
            &test_project_config(),
        )
        .await
        .expect("workflow_action template should render for child entity with workflow");

    assert_eq!(files.len(), 1, "Should produce one workflow file");
    let content = &files[0].content;

    // Verify utoipa paths include parent path segment
    assert!(
        content.contains("/compensation/{compensation_id}/reward/{reward_id}/actions/transition"),
        "Child workflow utoipa path should include parent segment. Got:\n{content}"
    );
    // Verify parent param is in utoipa params
    assert!(
        content.contains("\"compensation_id\""),
        "Should reference parent param name in utoipa params. Got:\n{content}"
    );
}

/// Issue #1137: every route answers a failed operation through the one
/// mapping, and the document lists what it answers.
#[tokio::test]
async fn workflow_routes_share_one_error_mapping() {
    let mock = setup_mock().await;
    let mut config = test_domain_config();
    config
        .domains
        .get_mut("recruiting")
        .and_then(|domain| domain.entity_config.get_mut("CandidateType"))
        .and_then(|entity| entity.workflow.as_mut())
        .expect("the fixture workflow")
        .approval_status_field = Some("approval_status".to_string());
    let output_dir = std::path::PathBuf::from("/tmp/hr-graph-test-harness-wf-errors");
    let files = generate::api::workflow_action::WorkflowActionGenerator::new(&output_dir)
        .generate(
            &mock,
            "CandidateType",
            "recruiting",
            &config,
            &test_tera(),
            &test_project_config(),
        )
        .await
        .unwrap();
    let content = &files[0].content;

    for (route, statuses) in [
        ("transition", "200 202 404 409 501"),
        ("approve", "200 403 404 409"),
        ("reject", "200 403 404 409"),
        ("delegate", "200 403 404 409 422"),
    ] {
        let at = content
            .find(&format!("pub async fn {route}("))
            .unwrap_or_else(|| panic!("no `{route}` handler:\n{content}"));
        let body = content[at..].split("\n}\n").next().unwrap();
        assert!(
            body.contains(".map_err(|e| workflow_error(e, correlation_id))?"),
            "{route}:\n{body}"
        );
        assert!(
            !body.contains("AppError::internal(e.to_string())"),
            "{body}"
        );
        let docs = &content[content[..at].rfind("#[utoipa::path(").unwrap()..at];
        let documented: Vec<&str> = docs
            .split("(status = ")
            .skip(1)
            .map(|response| &response[..3])
            .collect();
        assert_eq!(documented.join(" "), statuses, "{route}");
    }
}

/// The approval rules reach the engine from the config, and only
/// `api_key_mode = "bypass"` lets an API key decide any step (issue #1137).
#[tokio::test]
async fn workflow_routes_carry_the_approval_policy() {
    use generate::profile::ApiKeyMode;

    let mock = setup_mock().await;
    let mut config = test_domain_config();
    let workflow = config
        .domains
        .get_mut("recruiting")
        .and_then(|domain| domain.entity_config.get_mut("CandidateType"))
        .and_then(|entity| entity.workflow.as_mut())
        .expect("the fixture workflow");
    for (name, from, own) in [("a", "Draft", false), ("b", "Submitted", true)] {
        let chain: codegraph_config::config::ApprovalChainDef = toml::from_str(&format!(
            "from = \"{from}\"\nto = \"Approved\"\n{}steps = [{{ role = \"manager\" }}]",
            if own {
                "allow_own_approval = true\n"
            } else {
                ""
            },
        ))
        .unwrap();
        workflow.approval_chains.insert(name.to_string(), chain);
    }

    for mode in [
        ApiKeyMode::Bypass,
        ApiKeyMode::Agent,
        ApiKeyMode::Delegated,
        ApiKeyMode::PerKey,
    ] {
        let mut project = test_project_config();
        project.codegen.api_key_mode = mode;
        let output_dir = std::path::PathBuf::from("/tmp/hr-graph-test-harness-wf-policy");
        let files = generate::api::workflow_action::WorkflowActionGenerator::new(&output_dir)
            .generate(
                &mock,
                "CandidateType",
                "recruiting",
                &config,
                &test_tera(),
                &project,
            )
            .await
            .unwrap();
        let content = &files[0].content;
        for expected in [
            r#"roles_hierarchy: &["owner", "manager", "member", "employee"],"#,
            r#"own_approval: &[("Submitted", "Approved")],"#,
            "actor_id: Some(actor_id(&api_key_info)),",
            "approver: approver(&api_key_info),",
        ] {
            assert!(content.contains(expected), "{mode}: {expected}\n{content}");
        }
        assert_eq!(
            content.contains("ApprovalAuthority::Any"),
            mode == ApiKeyMode::Bypass,
            "{mode}"
        );
    }
}

// === Workflow Seed Tests ===

#[tokio::test]
async fn workflow_seed_global() {
    let mock = setup_mock().await;
    let config = test_domain_config();
    let tera = test_tera();
    let output_dir = std::path::PathBuf::from("/tmp/hr-graph-test-harness-wf-seed");

    let generator = generate::db::workflow_seed::WorkflowSeedGenerator::new(&output_dir);
    let files = generator
        .generate(
            &mock,
            &config,
            &test_generation_order(),
            &tera,
            &test_project_config(),
        )
        .await
        .unwrap();

    assert_eq!(
        files.len(),
        2,
        "Should generate the legacy seed (0006) plus the machine-envelope upgrade (0007, issue #816)"
    );
    let content = &files[0].content;
    assert!(
        content.contains("INSERT INTO platform.workflow_definition"),
        "Should insert into workflow_definition. Got:\n{}",
        content
    );
    assert!(
        content.contains("ON CONFLICT"),
        "Should have upsert clause. Got:\n{}",
        content
    );
    // CandidateType has a workflow config in test fixture
    assert!(
        content.contains("recruiting.candidate"),
        "Should contain recruiting.candidate workflow entry. Got:\n{}",
        content
    );
    // Should contain transition data in state_machine JSON
    assert!(
        content.contains("transitions"),
        "Should contain transitions in state_machine JSON. Got:\n{}",
        content
    );
    // The machine-envelope upgrade (0007) follows (issue #816): the
    // canonical kernel envelope + the write-both reconciliation step.
    let machine_seed = &files[1].content;
    assert!(
        machine_seed.contains("state_machine"),
        "0007 must carry the machine kernel envelope. Got:\n{machine_seed}"
    );
}

// === Workflow Identity Tests ===

#[tokio::test]
async fn workflow_action_uses_real_identity() {
    let mock = setup_mock().await;
    let config = test_domain_config();
    let tera = test_tera();
    let output_dir = std::path::PathBuf::from("/tmp/hr-graph-test-harness-workflow-identity");

    let generator = generate::api::workflow_action::WorkflowActionGenerator::new(&output_dir);
    let files = generator
        .generate(
            &mock,
            "CandidateType",
            "recruiting",
            &config,
            &tera,
            &test_project_config(),
        )
        .await
        .unwrap();

    // Find the workflow action file
    let wf_file = files
        .iter()
        .find(|f| f.path.to_string_lossy().contains("workflow_action"));
    if let Some(wf_file) = wf_file {
        assert!(
            !wf_file.content.contains("Uuid::nil()"),
            "Workflow handlers must not use Uuid::nil() for identity. Got:\n{}",
            wf_file.content
        );
        assert!(
            !wf_file.content.contains("actor_id: None"),
            "Transition handler must not use actor_id: None"
        );
        assert!(
            wf_file.content.contains("api_key_info.api_key_id"),
            "Workflow handlers should use api_key_info.api_key_id for identity"
        );
    }
}

/// The CLI's `delegate` names the assignee as the route's request body does.
#[test]
fn cli_delegate_sends_the_field_the_route_requires() {
    let request =
        include_str!("../../../codegraph-generate/templates/api/workflow_action/support.tera");
    let cli = include_str!("../../../codegraph-generate/templates/cli/entity_command.tera");
    assert!(request.contains("pub to_actor_id: Uuid,"));
    assert!(cli.contains(r#"json!({ "to_actor_id": to })"#));
}
