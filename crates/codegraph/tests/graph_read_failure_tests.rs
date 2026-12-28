//! A graph read that fails stops the run, even where the caller treats the
//! error as "nothing there".

use codegraph::validate::{Severity, ValidationPass};
use codegraph_core::mock::MockEngine;
use codegraph_core::types::{PropertyNode, SchemaNode};

const CONFIG: &str = r#"
[domains.shop]
label = "Shop"
schema_dir = "shop"
postgres_schema = "shop"
entities = ["Order"]
"#;

fn shop() -> (MockEngine, codegraph_config::DomainConfig) {
    let order = SchemaNode {
        namespace: None,
        schema_id: "shop/json/Order.json".to_string(),
        title: "Order".to_string(),
        description: None,
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some("shop".to_string()),
        rel_path: "shop/json/Order.json".to_string(),
        name: "Order".to_string(),
        table_name: None,
        api_path_segment: "order".to_string(),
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

    let total = PropertyNode {
        is_id: false,
        name: "total".to_string(),
        prop_type: "object".to_string(),
        description: None,
        format: None,
        is_required: true,
        is_nullable: false,
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        render_strategy: "composite_columns".to_string(),
        ref_target: None,
        classification: Some("composite_wrapper".to_string()),
        projection: None,
        classification_kind: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling("TEXT", "String"),
        stores_key: false,
        open_end: false,
    };
    let engine = MockEngine::builder()
        .with_schema(order)
        .with_properties("Order", vec![total])
        .build();
    let config = codegraph_config::config::parse_domain_config_str(CONFIG).unwrap();
    (engine, config)
}

#[tokio::test]
async fn validation_reports_a_failed_read_as_an_error() {
    let (engine, config) = shop();
    let failures = |issues: Vec<codegraph::validate::ValidationIssue>| -> Vec<String> {
        issues
            .into_iter()
            .filter(|i| i.check == "graph_read" && matches!(i.severity, Severity::Error))
            .map(|i| i.message)
            .collect()
    };
    assert!(failures(ValidationPass::run(&engine, &config).await).is_empty());

    engine.fail_reads_of("get_actors");
    let failed = failures(ValidationPass::run(&engine, &config).await);
    assert!(
        failed.len() == 1 && failed[0].contains("get_actors: Query failed: store unavailable"),
        "{failed:?}"
    );
}

#[tokio::test]
async fn generation_stops_before_writing_an_incomplete_tree() {
    let (engine, config) = shop();
    engine.fail_reads_of("get_composite_columns");
    let out = tempfile::tempdir().unwrap();
    let tera = codegraph::generate::template_engine::create_tera(std::path::Path::new("templates"))
        .unwrap();
    let result =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            db: &engine,
            config: &config,
            output_dir: out.path(),
            tera: &tera,
            ui_overrides: &Default::default(),
            ui_domains: &Default::default(),
            schema_base_dir: std::path::Path::new(""),
            seed_config: None,
            domain_types_base: None,
            hooks_base: None,
            ext_points: None,
            integration_manifests: None,
            build_plan: None,
            profile_name: "default",
            ifml_frameworks: Vec::new(),
            ifml_components: None,
            ux_rules: None,
            project_config: None,
            emdash_plugins: None,
            domain_config_dir: None,
        })
        .await;
    let Err(error) = result else {
        panic!("a failed read must stop the run");
    };
    let error = error.to_string();
    assert!(
        error.contains("get_composite_columns: Query failed: store unavailable"),
        "{error}"
    );
    assert!(!out.path().join("src/entity").exists());
}
