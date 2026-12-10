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
        vec!["entity:sales/OrderType: column `unrealisable` has no realisable type; left out"]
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
        serde_json::json!({"kind": "foreignKey", "references": "entity:sales/CustomerType"})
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
