//! The Codegraph Views validate against their draft schemas in
//! `docs/module-views/` (ADR 0001; issue #1010, M4).

use codegraph_core::types::{
    AuditTimestampKind, AuditUserKind, CodeList, EnumValue, PersistenceColumn,
    PersistenceColumnRole, PersistenceColumnType, PersistenceEntity, PersistenceEntityRelation,
};
use codegraph_core::views::{persistence_view, types_view};
use codegraph_type_contracts::{RefClassificationKind, ScalarType, TypeExpr};
use jsonschema::Registry;
use serde_json::Value;

const BASE: &str = "https://codegraph.yestech.group/";
const SCHEMAS: &[&str] = &[
    "types.v1.schema.json",
    "persistence.v1.schema.json",
    "ui.v1.schema.json",
];

fn schema(name: &str) -> Value {
    let path = format!(
        "{}/../../docs/module-views/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(&path).expect("schema file"))
        .expect("schema JSON")
}

/// Validate `instance` against the named view schema; returns the errors.
fn validate(schema_name: &str, instance: &Value) -> Vec<String> {
    let schemas: Vec<(String, Value)> =
        SCHEMAS.iter().map(|n| (n.to_string(), schema(n))).collect();
    let mut registry = Registry::new();
    for (name, contents) in &schemas {
        let id = contents["$id"].as_str().expect("$id").to_string();
        registry = registry.add(id, contents.clone()).expect("register schema");
        // Relative refs ("types.v1.schema.json#/...") resolve against the
        // referring schema's directory.
        for dir in ["views/types/", "views/persistence/", "views/ui/"] {
            registry = registry
                .add(format!("{BASE}{dir}{name}"), contents.clone())
                .expect("register schema alias");
        }
    }
    let registry = registry.prepare().expect("prepare registry");
    let root = &schemas
        .iter()
        .find(|(n, _)| n == schema_name)
        .expect("schema")
        .1;
    let validator = jsonschema::options()
        .with_registry(&registry)
        .build(root)
        .expect("build validator");
    validator
        .iter_errors(instance)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect()
}

fn column(
    name: &str,
    column_type: PersistenceColumnType,
    role: PersistenceColumnRole,
) -> PersistenceColumn {
    PersistenceColumn {
        field_name: name.into(),
        column_name: name.into(),
        is_primary_key: role == PersistenceColumnRole::PrimaryKey,
        is_nullable: false,
        is_range: false,
        column_type,
        role,
    }
}

fn scalar(scalar: ScalarType) -> PersistenceColumnType {
    PersistenceColumnType::logical(TypeExpr::Scalar(scalar))
}

/// An entity with one column of every type and role the builder emits.
fn order_entity() -> PersistenceEntity {
    use PersistenceColumnRole as Role;
    PersistenceEntity {
        title: "OrderType".into(),
        table_name: "order_types".into(),
        schema_name: "sales".into(),
        columns: vec![
            column("id", scalar(ScalarType::Uuid), Role::PrimaryKey),
            column(
                "platform_organization_id",
                scalar(ScalarType::Uuid),
                Role::TenantScope,
            ),
            column("total", scalar(ScalarType::DEFAULT_DECIMAL), Role::Data),
            column(
                "status_code",
                PersistenceColumnType::logical(TypeExpr::Codelist {
                    code_list: "OrderStatusCodeList".into(),
                }),
                Role::Data,
            ),
            column(
                "tags",
                PersistenceColumnType::logical(TypeExpr::List(Box::new(TypeExpr::Scalar(
                    ScalarType::String {
                        max_length: Some(40),
                    },
                )))),
                Role::Data,
            ),
            column(
                "delivery_window",
                PersistenceColumnType::logical(TypeExpr::Range(Box::new(TypeExpr::Scalar(
                    ScalarType::Timestamp {
                        with_time_zone: true,
                    },
                )))),
                Role::Data,
            ),
            column(
                "location_point",
                PersistenceColumnType::Configured {
                    pg_type: "GEOMETRY(Point,4326)".into(),
                },
                Role::Data,
            ),
            column(
                "customer_id",
                PersistenceColumnType::Logical {
                    ty: TypeExpr::Ref {
                        target: "CustomerType".into(),
                        kind: Some(RefClassificationKind::EntityReference),
                        args: vec![],
                    },
                    stores_key: true,
                },
                Role::ForeignKey {
                    ref_entity: "CustomerType".into(),
                },
            ),
            column(
                "warehouse_id",
                scalar(ScalarType::Uuid),
                Role::ForeignKey {
                    ref_entity: String::new(),
                },
            ),
            column("parent_id", scalar(ScalarType::Uuid), Role::HierarchyParent),
            column(
                "metadata",
                PersistenceColumnType::logical(TypeExpr::Record {
                    fields: vec![("note".into(), TypeExpr::Scalar(ScalarType::Document))],
                }),
                Role::Data,
            ),
            column(
                "unrealisable",
                PersistenceColumnType::Unresolved,
                Role::Data,
            ),
            column(
                "created_at",
                scalar(ScalarType::Timestamp {
                    with_time_zone: true,
                }),
                Role::AuditTimestamp {
                    kind: AuditTimestampKind::Created,
                },
            ),
            column(
                "deleted_by",
                scalar(ScalarType::Uuid),
                Role::AuditUser {
                    kind: AuditUserKind::DeletedBy,
                },
            ),
            column("is_demo_data", scalar(ScalarType::Bool), Role::AuditFlag),
        ],
        child_tables: vec![],
        relations: vec![PersistenceEntityRelation {
            name: "Parent".into(),
            relation_type: "belongs_to".into(),
            related_entity: "sales_order_types".into(),
            from_column: "ParentId".into(),
            to_column: "Id".into(),
            is_self_ref: true,
        }],
    }
}

#[test]
fn the_persistence_view_validates_against_its_schema() {
    let entity = order_entity();
    let (view, diagnostics) = persistence_view([&entity]);
    assert_eq!(
        diagnostics,
        vec!["entity:OrderType: column `unrealisable` has no realisable type; left out"]
    );
    let json = serde_json::to_value(&view).unwrap();
    let errors = validate("persistence.v1.schema.json", &json);
    assert!(errors.is_empty(), "{errors:#?}\n{json:#}");

    let table = &json["tables"][0];
    assert_eq!(
        table["name"]["tokens"],
        serde_json::json!(["order", "types"])
    );
    // The realisation derives `order_types` back from its words: no pin.
    assert!(table["name"].get("physicalName").is_none());
    assert_eq!(
        table["primaryKey"],
        serde_json::json!(["column:sales/OrderType/id"])
    );
    let customer = &table["columns"][7];
    assert_eq!(customer["type"], serde_json::json!({"kind": "uuid"}));
    assert_eq!(
        customer["role"],
        serde_json::json!({"kind": "foreignKey", "references": "entity:CustomerType"})
    );
    assert_eq!(
        table["relations"][0]["columns"],
        serde_json::json!(["column:sales/OrderType/parent_id"])
    );
}

#[test]
fn a_view_carries_no_target_spelling_but_configured_storage() {
    let entity = order_entity();
    let (view, _) = persistence_view([&entity]);
    let text = serde_json::to_string(&view).unwrap();
    for leak in [
        "NUMERIC",
        "TIMESTAMPTZ",
        "UUID",
        "Uuid",
        "rust_type",
        "pg_type",
        "Option<",
    ] {
        assert!(!text.contains(leak), "view leaks `{leak}`: {text}");
    }
    // The configured PostGIS column is the one dialect-tagged spelling.
    assert!(
        text.contains(r#""kind":"native","dialect":"postgres","spelling":"GEOMETRY(Point,4326)""#)
    );
}

#[test]
fn a_pinned_table_name_is_the_physical_name() {
    let mut entity = order_entity();
    entity.table_name = "Legacy-Orders".into();
    let (view, _) = persistence_view([&entity]);
    assert_eq!(
        view.tables[0].name.physical_name.as_deref(),
        Some("Legacy-Orders")
    );
    let errors = validate(
        "persistence.v1.schema.json",
        &serde_json::to_value(&view).unwrap(),
    );
    assert!(errors.is_empty(), "{errors:#?}");
}

#[test]
fn the_types_view_validates_against_its_schema() {
    let codelist = CodeList {
        name: "OrderStatusCodeList".into(),
        description: Some("Order lifecycle states".into()),
        table_name: None,
        render_as: "enum".into(),
    };
    let values = vec![
        EnumValue {
            value: "SHIPPED".into(),
            display_name: Some("Shipped".into()),
            sort_order: 2,
        },
        EnumValue {
            value: "OPEN".into(),
            display_name: None,
            sort_order: 1,
        },
    ];
    let view = types_view([(&codelist, values.as_slice())]);
    let json = serde_json::to_value(&view).unwrap();
    let errors = validate("types.v1.schema.json", &json);
    assert!(errors.is_empty(), "{errors:#?}\n{json:#}");
    assert_eq!(json["codelists"][0]["id"], "codelist:OrderStatusCodeList");
    assert_eq!(json["codelists"][0]["values"][0]["code"], "OPEN");
    assert_eq!(
        json["codelists"][0]["values"][1]["name"]["display"],
        "Shipped"
    );
}

#[test]
fn an_invalid_view_is_rejected() {
    let errors = validate(
        "persistence.v1.schema.json",
        &serde_json::json!({"view": "codegraph.persistence/1", "tables": [{"id": "no spaces allowed"}]}),
    );
    assert!(!errors.is_empty());
}

mod ui {
    use super::validate;
    use codegraph_core::mock::MockEngine;
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{
        ActionNode, DataBindingNode, EdgeProperties, EdgeType, EventNode, ModuleDefinitionNode,
        ParameterDefinitionNode, ViewComponentNode, ViewContainerNode,
    };
    use codegraph_core::views::ui_view;

    fn container(name: &str, is_default: bool, is_modal: bool) -> ViewContainerNode {
        ViewContainerNode {
            name: name.into(),
            label: Some(format!("{name} page")),
            is_xor: false,
            is_default,
            is_landmark: is_default,
            is_modal,
            conditional_expression: None,
            expr_json: None,
            domain: Some("sales".into()),
            module_uses: None,
            roles: Some(vec!["clerk".into()]),
            requires: None,
        }
    }

    fn event(name: &str, expr: Option<&str>) -> EventNode {
        EventNode {
            name: name.into(),
            event_type: "onSelect".into(),
            params: None,
            conditional_expression: expr.map(str::to_string),
            expr_json: expr.map(|_| r#"{"op":"isSet","arg":"selected"}"#.into()),
            requires: vec![],
            domain: None,
        }
    }

    /// A list page with a bound component whose select event opens an
    /// edit modal, a refresh data flow, an action and a module.
    async fn order_ui() -> MockEngine {
        let db = MockEngine::new();
        let home = db
            .ingest_view_container(&container("Orders", true, false))
            .await
            .unwrap();
        let edit = db
            .ingest_view_container(&container("EditOrder", false, true))
            .await
            .unwrap();
        db.ingest_edge(&home, &edit, EdgeType::ContainsViewContainer, None)
            .await
            .unwrap();

        let list = db
            .ingest_view_component(&ViewComponentNode {
                name: "order_list".into(),
                component_type: "list".into(),
                mode: None,
                entity: Some("OrderType".into()),
                fields: Some(vec!["total".into()]),
                filter: None,
                api_operation: Some("listOrders".into()),
                spec: None,
                conditional_expression: None,
                expr_json: None,
                domain: None,
            })
            .await
            .unwrap();
        db.ingest_edge(&home, &list, EdgeType::ContainsViewComponent, None)
            .await
            .unwrap();
        let binding = db
            .ingest_data_binding(&DataBindingNode {
                name: "order_list_binding".into(),
                conditional_expression: None,
                expr_json: None,
                expression_language: "phero-expr".into(),
                domain: None,
            })
            .await
            .unwrap();
        db.ingest_edge(&list, &binding, EdgeType::HasDataBinding, None)
            .await
            .unwrap();
        db.ingest_edge(&binding, "OrderType", EdgeType::BindsToEntity, None)
            .await
            .unwrap();
        db.ingest_edge(&list, "total::OrderType", EdgeType::BindsToProperty, None)
            .await
            .unwrap();

        let select = db
            .ingest_event(&event("select_order", Some("selected != null")))
            .await
            .unwrap();
        db.ingest_edge(&list, &select, EdgeType::HasEvent, None)
            .await
            .unwrap();
        db.ingest_edge(
            &select,
            &edit,
            EdgeType::NavigationFlow,
            Some(&EdgeProperties {
                target_param_binding: Some(r#"{"order_id": "selected.id"}"#.into()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
        let refresh = db.ingest_event(&event("refresh", None)).await.unwrap();
        db.ingest_edge(&home, &refresh, EdgeType::HasEvent, None)
            .await
            .unwrap();
        db.ingest_edge(&refresh, &list, EdgeType::DataFlow, None)
            .await
            .unwrap();

        let param = db
            .ingest_parameter_definition(&ParameterDefinitionNode {
                name: "order_id".into(),
                direction: "in".into(),
                type_ref: "uuid".into(),
                domain: None,
            })
            .await
            .unwrap();
        db.ingest_edge(&edit, &param, EdgeType::HasParameter, None)
            .await
            .unwrap();

        let save = db
            .ingest_action_node(&ActionNode {
                name: "SaveOrder".into(),
                domain: None,
            })
            .await
            .unwrap();
        db.ingest_edge(&select, &save, EdgeType::TriggersAction, None)
            .await
            .unwrap();

        db.ingest_module_definition(&ModuleDefinitionNode {
            name: "Picker".into(),
            domain: None,
            inputs_json: Some(r#"[{"name":"selection","typeRef":"OrderType"}]"#.into()),
            outputs_json: Some(r#"[{"name":"count","typeRef":"int32"}]"#.into()),
            properties_json: None,
            module_uses: None,
        })
        .await
        .unwrap();
        db
    }

    #[tokio::test]
    async fn the_ui_view_validates_against_its_schema() {
        let db = order_ui().await;
        let (view, diagnostics) = ui_view(&db).await.unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let json = serde_json::to_value(&view).unwrap();
        let errors = validate("ui.v1.schema.json", &json);
        assert!(errors.is_empty(), "{errors:#?}\n{json:#}");

        let orders = view
            .containers
            .iter()
            .find(|c| c.id == "container:Orders")
            .unwrap();
        assert_eq!(orders.kind, "page");
        assert_eq!(orders.name.display.as_deref(), Some("Orders page"));
        let list = &orders.components[0];
        let binding = list.binding.as_ref().unwrap();
        assert_eq!(binding.entity, "entity:OrderType");
        assert_eq!(binding.fields, vec!["property:OrderType/total"]);
        let guard = list.events[0].guard.as_ref().unwrap();
        assert_eq!(guard.source, "selected != null");
        assert_eq!(guard.ast.as_ref().unwrap()["op"], "isSet");

        let edit = view
            .containers
            .iter()
            .find(|c| c.id == "container:EditOrder")
            .unwrap();
        assert_eq!(edit.kind, "modal");
        assert_eq!(edit.parent.as_deref(), Some("container:Orders"));
        assert_eq!(
            serde_json::to_value(&edit.parameters[0]).unwrap(),
            serde_json::json!({
                "id": "parameter:EditOrder/order_id",
                "name": {"tokens": ["order", "id"]},
                "type": {"kind": "uuid"},
                "direction": "in"
            })
        );

        let kinds: Vec<(&str, &str)> = view
            .flows
            .iter()
            .map(|f| (f.kind.as_str(), f.target.as_str()))
            .collect();
        assert!(
            kinds.contains(&("navigation", "container:EditOrder")),
            "{kinds:?}"
        );
        assert!(
            kinds.contains(&("data", "component:order_list")),
            "{kinds:?}"
        );
        assert!(kinds.contains(&("action", "action:SaveOrder")), "{kinds:?}");
        let nav = view.flows.iter().find(|f| f.kind == "navigation").unwrap();
        assert_eq!(nav.parameter_bindings[0].to, "parameter:EditOrder/order_id");
        assert_eq!(nav.parameter_bindings[0].value.source, "selected.id");

        let picker = &view.modules[0];
        assert_eq!(
            serde_json::to_value(&picker.inputs[0].ty).unwrap(),
            serde_json::json!({"kind": "ref", "target": "entity:OrderType"})
        );
        assert_eq!(
            serde_json::to_value(&picker.outputs[0].ty).unwrap(),
            serde_json::json!({"kind": "int", "bits": 32})
        );
    }

    #[tokio::test]
    async fn an_unparsable_payload_is_a_diagnostic() {
        let db = MockEngine::new();
        db.ingest_module_definition(&ModuleDefinitionNode {
            name: "Broken".into(),
            domain: None,
            inputs_json: Some("not json".into()),
            outputs_json: None,
            properties_json: None,
            module_uses: None,
        })
        .await
        .unwrap();
        let (view, diagnostics) = ui_view(&db).await.unwrap();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(diagnostics[0].starts_with("module:Broken: unparsable in parameters"));
        let errors = validate("ui.v1.schema.json", &serde_json::to_value(&view).unwrap());
        assert!(errors.is_empty(), "{errors:#?}");
    }
}
