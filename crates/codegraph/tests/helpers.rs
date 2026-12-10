#![allow(dead_code)]

//! Shared test helpers for gRPC tests.
//! Included via `mod helpers;` in other test files.

use std::collections::HashMap;
use std::path::Path;

use codegraph_config::config::{DefaultsConfig, DomainConfig, DomainEntry};
use codegraph_core::mock::MockEngine;
use codegraph_core::types::*;
use codegraph_type_contracts::RefClassificationKind;

/// Create a MockEngine pre-loaded with a CandidateType schema and properties.
pub fn mock_engine_with_candidate() -> MockEngine {
    MockEngine::builder()
        .with_schema(SchemaNode {
            namespace: None,
            schema_id: "candidate".into(),
            title: "CandidateType".into(),
            description: Some("A job candidate".into()),
            schema_type: "object".into(),
            classification: "entity".into(),
            domain: Some("recruiting".into()),
            rel_path: "recruiting/json/CandidateType.json".into(),
            pg_type: "entity".into(),
            rust_type: "CandidateType".into(),
            sea_orm_type: "Entity".into(),
            rust_type_name: "Candidate".into(),
            pg_table_name: "candidate".into(),
            api_path_segment: "candidates".into(),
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
        })
        .with_properties(
            "CandidateType",
            vec![
                PropertyNode {
                    is_id: false,
                    name: "given_name".into(),
                    prop_type: "string".into(),
                    description: Some("Given name".into()),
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
                    render_strategy: "flat".into(),
                    ref_target: None,
                    classification: None,
                    projection: None,
                    classification_kind: Some(RefClassificationKind::PrimitiveWrapper),
                    ui_override_detail: None,
                    ui_override_list_cell: None,
                    ui_override_form: None,
                    ui_override_inline: None,
                    collection: Default::default(),
                    type_expr: None,
                    logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                        "TEXT", "String",
                    ),
                    stores_key: false,
                },
                PropertyNode {
                    is_id: false,
                    name: "family_name".into(),
                    prop_type: "string".into(),
                    description: Some("Family name".into()),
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
                    render_strategy: "flat".into(),
                    ref_target: None,
                    classification: None,
                    projection: None,
                    classification_kind: Some(RefClassificationKind::PrimitiveWrapper),
                    ui_override_detail: None,
                    ui_override_list_cell: None,
                    ui_override_form: None,
                    ui_override_inline: None,
                    collection: Default::default(),
                    type_expr: None,
                    logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                        "TEXT", "String",
                    ),
                    stores_key: false,
                },
                PropertyNode {
                    is_id: false,
                    name: "email".into(),
                    prop_type: "string".into(),
                    description: Some("Email address".into()),
                    format: Some("email".into()),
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
                    render_strategy: "flat".into(),
                    ref_target: None,
                    classification: None,
                    projection: None,
                    classification_kind: Some(RefClassificationKind::PrimitiveWrapper),
                    ui_override_detail: None,
                    ui_override_list_cell: None,
                    ui_override_form: None,
                    ui_override_inline: None,
                    collection: Default::default(),
                    type_expr: None,
                    logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                        "TEXT", "String",
                    ),
                    stores_key: false,
                },
                PropertyNode {
                    is_id: false,
                    name: "status".into(),
                    prop_type: "string".into(),
                    description: Some("Application status".into()),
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
                    render_strategy: "inline_enum".into(),
                    ref_target: None,
                    classification: None,
                    projection: None,
                    classification_kind: Some(RefClassificationKind::InlineEnum),
                    ui_override_detail: None,
                    ui_override_list_cell: None,
                    ui_override_form: None,
                    ui_override_inline: None,
                    collection: Default::default(),
                    type_expr: None,
                    logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                        "TEXT", "String",
                    ),
                    stores_key: false,
                },
            ],
        )
        .build()
}

/// Create a DomainConfig with a recruiting domain.
pub fn domain_config() -> DomainConfig {
    let mut domains = HashMap::new();
    domains.insert(
        "recruiting".to_string(),
        DomainEntry {
            label: "Recruiting".into(),
            schema_dir: "schemas/recruiting".into(),
            postgres_schema: "recruiting".into(),
            depends_on: vec!["common".into()],
            dependencies: Vec::new(),
            errors: HashMap::new(),
            entities: vec!["CandidateType".into()],
            entity_config: HashMap::new(),
            auto_discover: None,
            exclude_entities: vec![],
            force_entities: vec![],
            force_value_objects: vec![],
            exclude: vec![],
            auditable: None,
            media: None,
            tier: "extended".into(),
            worker_name: None,
            custom_domain: None,
            service_bindings: None,
            hyperdrive_binding: None,
            cron_triggers: None,
            remote_include_mode: None,
            webhooks: None,
            queue_name: None,
            queue_binding: None,
            queue_max_retries: None,
            queue_max_concurrency: None,
            observability: None,
            observability_destinations: None,
            custom_routes: false,
        },
    );

    DomainConfig {
        events: Default::default(),
        cases: Default::default(),
        workers: Default::default(),
        namespaces: HashMap::new(),
        defaults: DefaultsConfig {
            operations: vec![
                "create".into(),
                "read".into(),
                "update".into(),
                "delete".into(),
                "list".into(),
            ],
            auto_discover: false,
            split_openapi_by_domain: false,
            app_name: "test-app".into(),
            max_bulk_size: 100,
            type_suffix: "Type".into(),
            types_import_prefix: "codegraph_type_contracts".into(),
            generation_mode: "full".into(),
            api_version: "v1".into(),
        },
        functions: Default::default(),
        charts: Default::default(),
        rbac: None,
        domains,
    }
}

/// Create a Tera engine with the project's templates.
pub fn create_test_tera() -> tera::Tera {
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    codegraph::generate::template_engine::create_tera(&template_dir).unwrap()
}
