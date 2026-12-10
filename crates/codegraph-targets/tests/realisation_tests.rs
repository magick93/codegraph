//! Realisation unit tests (issue #1010, M2.0). The corpus-wide parity gate
//! is `codegraph/tests/neutral_parity_tests.rs`.

use codegraph_targets::{NameKind, NameTokens, Postgres, Rust, SeaOrm, TargetRealization};
use codegraph_type_contracts::{RefClassificationKind, ScalarType, TypeExpr};

fn list(inner: TypeExpr) -> TypeExpr {
    TypeExpr::List(Box::new(inner))
}

fn codelist(name: &str) -> TypeExpr {
    TypeExpr::Codelist {
        code_list: name.into(),
    }
}

fn entity_ref(target: &str) -> TypeExpr {
    TypeExpr::Ref {
        target: target.into(),
        kind: Some(RefClassificationKind::EntityReference),
        args: vec![],
    }
}

const TEXT: TypeExpr = TypeExpr::Scalar(ScalarType::String { max_length: None });

#[test]
fn scalars_realise_per_target() {
    let int = TypeExpr::Scalar(ScalarType::Int { bits: 32 });
    assert_eq!(Postgres.column_ddl(&int).unwrap(), "INTEGER");
    assert_eq!(Rust.field_type(&int).unwrap(), "i32");
    assert_eq!(SeaOrm.map_type(&int).unwrap(), "Integer");
    assert_eq!(Postgres.id(), "postgres");
    assert_eq!(Rust.id(), "rust");
    assert_eq!(SeaOrm.id(), "sea_orm");
}

#[test]
fn scalar_arrays_realise_as_array_columns() {
    let texts = list(TEXT);
    assert_eq!(Postgres.column_ddl(&texts).unwrap(), "TEXT[]");
    assert_eq!(Rust.field_type(&texts).unwrap(), "Vec<String>");
    assert_eq!(
        SeaOrm.map_type(&texts).unwrap(),
        "Array(RcColumnType::Text)"
    );
}

#[test]
fn codelists_and_their_collections_keep_the_element_spelling() {
    for ty in [codelist("Color"), list(codelist("Color"))] {
        assert_eq!(Postgres.column_ddl(&ty).unwrap(), "TEXT");
        assert_eq!(Rust.field_type(&ty).unwrap(), "String");
        assert_eq!(SeaOrm.map_type(&ty).unwrap(), "Text");
    }
}

#[test]
fn ranges_surface_as_strings_in_rust() {
    let range = TypeExpr::Range(Box::new(TypeExpr::Scalar(ScalarType::Date)));
    assert_eq!(Rust.field_type(&range).unwrap(), "String");
    assert_eq!(Postgres.column_ddl(&range).unwrap(), "DATERANGE");
}

#[test]
fn a_stored_key_column_carries_the_id_suffix() {
    let owner = NameTokens::from_identifier("primaryOwner");
    let ty = entity_ref("User");
    assert_eq!(Postgres.column_name(&owner, true), "primary_owner_id");
    assert_eq!(Rust.field_name(&owner, &ty, true), "primary_owner_id");
    assert_eq!(Postgres.column_name(&owner, false), "primary_owner");
    assert_eq!(Rust.field_name(&owner, &ty, false), "primary_owner");
}

#[test]
fn codelist_fields_drop_the_code_suffix_but_columns_keep_it() {
    let name = NameTokens::from_identifier("statusCode");
    let ty = codelist("Status");
    assert_eq!(Postgres.column_name(&name, false), "status_code");
    assert_eq!(Rust.field_name(&name, &ty, false), "status");
}

#[test]
fn names_realise_per_kind_and_escape_keywords() {
    let name = NameTokens::from_identifier("OrderLine");
    assert_eq!(Postgres.name(&name, NameKind::Table), "order_line");
    assert_eq!(Rust.name(&name, NameKind::Type), "OrderLine");
    assert_eq!(Rust.name(&name, NameKind::Route), "order-line");
    let kw = NameTokens::from_identifier("type");
    assert_eq!(Rust.name(&kw, NameKind::Field), "r#type");
    assert_eq!(Rust.name(&kw, NameKind::Module), "type_mod");
    assert_eq!(Rust.field_name(&kw, &TEXT, false), "r#type");
}

#[test]
fn a_pinned_physical_name_always_wins() {
    let name = NameTokens::from_identifier("OrderLine").with_physical("ol_v2");
    assert_eq!(Postgres.name(&name, NameKind::Table), "ol_v2");
    assert_eq!(Rust.name(&name, NameKind::Type), "ol_v2");
    assert_eq!(Postgres.column_name(&name, true), "ol_v2");
}

#[test]
fn identifier_policies() {
    assert_eq!(Postgres.identifier_policy().max_length, Some(63));
    assert!(!Postgres.identifier_policy().case_sensitive);
    assert!(Rust.identifier_policy().case_sensitive);
}

#[test]
fn references_without_an_owning_column_store_empty_types_and_the_target() {
    use codegraph_targets::property::realise;

    let name = NameTokens::from_identifier("customer");
    let vo = TypeExpr::Ref {
        target: "Address".into(),
        kind: Some(RefClassificationKind::ValueObject),
        args: vec![],
    };
    for (ty, conventions) in [
        (vo.clone(), false),
        (list(vo), false),
        (entity_ref("Customer"), false),
        (list(entity_ref("Customer")), false),
    ] {
        let s = realise(&name, &ty, conventions).unwrap();
        assert_eq!(s.pg_column_type, "");
        assert_eq!(s.sea_orm_type, "");
        assert!(["Address", "Customer"].contains(&s.rust_field_type.as_str()));
        assert_eq!(s.pg_column_name, "customer");
    }
}

#[test]
fn stored_key_columns_are_uuid_columns() {
    use codegraph_targets::property::realise;

    let s = realise(
        &NameTokens::from_identifier("customer"),
        &entity_ref("Customer"),
        true,
    )
    .unwrap();
    assert_eq!(
        (
            s.pg_column_name.as_str(),
            s.pg_column_type.as_str(),
            s.rust_field_name.as_str(),
            s.rust_field_type.as_str(),
            s.sea_orm_type.as_str()
        ),
        ("customer_id", "UUID", "customer_id", "uuid::Uuid", "Uuid")
    );
}

#[test]
fn structured_wrappers_are_json_documents_and_records_are_not_realised() {
    use codegraph_targets::property::realise;

    let structured = TypeExpr::Ref {
        target: "IdentifierType".into(),
        kind: Some(RefClassificationKind::StructuredWrapper),
        args: vec![],
    };
    let name = NameTokens::from_identifier("id");
    let s = realise(&name, &structured, false).unwrap();
    assert_eq!(
        (
            s.pg_column_type.as_str(),
            s.rust_field_type.as_str(),
            s.sea_orm_type.as_str()
        ),
        ("JSONB", "IdentifierType", "JsonBinary")
    );
    assert!(realise(&name, &TypeExpr::Record { fields: vec![] }, false).is_none());
}

#[test]
fn a_list_without_an_array_column_type_keeps_the_element_spelling() {
    use codegraph_targets::property::realise;

    let readings = list(TypeExpr::Scalar(ScalarType::Float { bits: 32 }));
    let s = realise(&NameTokens::from_identifier("readings"), &readings, false).unwrap();
    assert_eq!(
        (
            s.pg_column_type.as_str(),
            s.rust_field_type.as_str(),
            s.sea_orm_type.as_str()
        ),
        ("REAL[]", "Vec<f32>", "Float")
    );
}
