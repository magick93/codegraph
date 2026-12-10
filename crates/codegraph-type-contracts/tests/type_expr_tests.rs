//! Lowering matrix for `TypeExpr` (issue #277): composable abstract type
//! expressions lower to per-target types as pure functions.
//!
//! Targets covered here: `PgType` (DDL column type), `RustType` (canonical
//! Rust type), and the proto scalar names via the canonical Rust string
//! (the proto lowering itself lives in the generate crate).

use codegraph_type_contracts::{
    PgType, RefClassificationKind, RustType, ScalarType, TypeExpr, TypeExprError,
};

fn r#ref(target: &str, kind: Option<RefClassificationKind>) -> TypeExpr {
    TypeExpr::Ref {
        target: target.to_string(),
        kind,
        args: vec![],
    }
}

fn primitive(name: &str) -> TypeExpr {
    TypeExpr::from_primitive_name(name).expect("known primitive name")
}

// ── Ref without args lowers to all targets ─────────────────────────────

#[test]
fn ref_without_args_lowers_to_all_targets() {
    let expr = r#ref("int64", None);
    assert_eq!(expr.lower_pg(), Ok(PgType::BigInt));
    assert_eq!(expr.lower_rust(), Ok(RustType::I64));
}

#[test]
fn ref_to_string_primitive_lowers_across_targets() {
    let expr = r#ref("string", None);
    assert_eq!(expr.lower_pg(), Ok(PgType::Text));
    assert_eq!(expr.lower_rust(), Ok(RustType::String));
}

// ── Nesting: List / Optional compose ───────────────────────────────────

#[test]
fn list_of_optional_nests_correctly() {
    let expr = TypeExpr::List(Box::new(TypeExpr::Optional(Box::new(r#ref(
        "string", None,
    )))));
    assert_eq!(expr.lower_pg(), Ok(PgType::TextArray));
    assert_eq!(expr.lower_rust(), Ok(RustType::VecString));
}

#[test]
fn optional_is_type_preserving_for_pg_and_rust() {
    let expr = TypeExpr::Optional(Box::new(primitive("int32")));
    assert_eq!(expr.lower_pg(), Ok(PgType::Integer));
    assert_eq!(expr.lower_rust(), Ok(RustType::I32));
}

#[test]
fn list_of_i64_lowers_to_bigint_array() {
    let expr = TypeExpr::List(Box::new(primitive("int64")));
    assert_eq!(expr.lower_pg(), Ok(PgType::BigIntArray));
    assert_eq!(expr.lower_rust(), Ok(RustType::VecI64));
}

// ── Codelist and entity refs lower with kind ───────────────────────────

#[test]
fn codelist_and_entity_ref_lower_with_kind() {
    let codelist = TypeExpr::Codelist {
        code_list: "GenderType".to_string(),
    };
    assert_eq!(codelist.lower_pg(), Ok(PgType::Text));
    assert_eq!(codelist.lower_rust(), Ok(RustType::String));

    let entity = r#ref("WorkerType", Some(RefClassificationKind::EntityReference));
    assert_eq!(entity.lower_pg(), Ok(PgType::Uuid));
    assert_eq!(entity.lower_rust(), Ok(RustType::Uuid));
}

#[test]
fn codelist_check_kind_lowers_like_codelist_reference() {
    let expr = r#ref("Priority", Some(RefClassificationKind::CodelistCheck));
    assert_eq!(expr.lower_pg(), Ok(PgType::Text));
    assert_eq!(expr.lower_rust(), Ok(RustType::String));
}

// ── Unsupported shapes are named errors, not silent fallbacks ──────────

#[test]
fn unsupported_expr_is_a_named_error() {
    let record_in_list = TypeExpr::List(Box::new(TypeExpr::Record { fields: vec![] }));
    let err = record_in_list.lower_pg().expect_err("must not lower");
    assert!(
        err.to_string().contains("Record"),
        "error must name the offending shape: {err}"
    );

    let untyped_unknown = r#ref("MysteryType", None);
    let err = untyped_unknown.lower_pg().expect_err("must not lower");
    assert!(
        err.to_string().contains("MysteryType"),
        "error must name the target: {err}"
    );

    let vo_has_no_scalar_column = r#ref("AddressType", Some(RefClassificationKind::ValueObject));
    assert!(vo_has_no_scalar_column.lower_pg().is_err());

    assert!(matches!(
        TypeExpr::from_primitive_name("wibble"),
        Err(TypeExprError::UnknownPrimitive { .. })
    ));
}

#[test]
fn primitive_scalar_lowers_to_pg_and_rust() {
    assert_eq!(primitive("uuid").lower_pg(), Ok(PgType::Uuid));
    assert_eq!(primitive("uuid").lower_rust(), Ok(RustType::Uuid));
    assert_eq!(primitive("datetime").lower_pg(), Ok(PgType::Timestamptz));
    assert_eq!(
        primitive("datetime").lower_rust(),
        Ok(RustType::DateTimeUtc)
    );
    assert_eq!(primitive("decimal").lower_rust(), Ok(RustType::Decimal));
}

// ── Serde round trip (externally tagged, nesting-safe) ─────────────────

#[test]
fn type_expr_round_trips_through_json_including_nesting() {
    let expr = TypeExpr::List(Box::new(TypeExpr::Ref {
        target: "WorkerType".to_string(),
        kind: Some(RefClassificationKind::EntityReference),
        args: vec![primitive("string")],
    }));
    let json = serde_json::to_string(&expr).unwrap();
    let back: TypeExpr = serde_json::from_str(&json).unwrap();
    assert_eq!(back, expr);

    let nested = TypeExpr::Optional(Box::new(TypeExpr::List(Box::new(TypeExpr::Record {
        fields: vec![("code".to_string(), primitive("string"))],
    }))));
    let json = serde_json::to_string(&nested).unwrap();
    let back: TypeExpr = serde_json::from_str(&json).unwrap();
    assert_eq!(back, nested);
}

// ── Derivation from frozen ingest data ─────────────────────────────────

#[test]
fn from_frozen_maps_primitive_wrappers_by_rust_string() {
    let expr = TypeExpr::from_frozen(&RefClassificationKind::PrimitiveWrapper, None, "String");
    assert_eq!(expr, Some(primitive("string")));

    let expr = TypeExpr::from_frozen(&RefClassificationKind::PrimitiveWrapper, None, "i32");
    assert_eq!(expr, Some(primitive("int32")));
}

#[test]
fn from_frozen_wraps_primitive_arrays_in_list() {
    let expr = TypeExpr::from_frozen(
        &RefClassificationKind::PrimitiveWrapper,
        None,
        "Vec<String>",
    );
    assert_eq!(expr, Some(TypeExpr::List(Box::new(primitive("string")))));

    let expr = TypeExpr::from_frozen(&RefClassificationKind::ArrayWrapper, None, "Vec<i64>");
    assert_eq!(expr, Some(TypeExpr::List(Box::new(primitive("int64")))));
}

#[test]
fn from_frozen_maps_refs_and_codelists_with_target() {
    let expr = TypeExpr::from_frozen(
        &RefClassificationKind::EntityReference,
        Some("WorkerType"),
        "WorkerType",
    );
    assert_eq!(
        expr,
        Some(r#ref(
            "WorkerType",
            Some(RefClassificationKind::EntityReference)
        ))
    );

    let expr = TypeExpr::from_frozen(
        &RefClassificationKind::CodelistReference,
        Some("Gender"),
        "",
    );
    assert_eq!(
        expr,
        Some(TypeExpr::Codelist {
            code_list: "Gender".to_string()
        })
    );

    let expr = TypeExpr::from_frozen(&RefClassificationKind::ValueObject, Some("AddressType"), "");
    assert_eq!(
        expr,
        Some(r#ref(
            "AddressType",
            Some(RefClassificationKind::ValueObject)
        ))
    );
}

#[test]
fn from_frozen_returns_none_when_unrepresentable() {
    // Non-invertible frozen rust string on a primitive wrapper.
    assert_eq!(
        TypeExpr::from_frozen(
            &RefClassificationKind::PrimitiveWrapper,
            None,
            "MonetaryAmount"
        ),
        None
    );
    // Ref-shaped kinds need a target.
    assert_eq!(
        TypeExpr::from_frozen(&RefClassificationKind::EntityReference, None, "WorkerType"),
        None
    );
}

// ── Derivation from projections (legacy graphs) ────────────────────────

fn projection_of(
    entity: codegraph_type_contracts::EntityProjection,
    dto_response: codegraph_type_contracts::DtoFieldType,
) -> codegraph_type_contracts::DddFieldProjection {
    use codegraph_type_contracts::{
        DddFieldProjection, DomainProjection, DtoProjections, RustType,
    };
    DddFieldProjection {
        entity,
        domain: DomainProjection {
            rust_type: RustType::String,
        },
        dto: DtoProjections {
            create: dto_response.clone(),
            update: dto_response.clone(),
            response: dto_response,
        },
    }
}

#[test]
fn from_projection_derives_codelist_and_entity_refs() {
    use codegraph_type_contracts::{ColumnType, DtoFieldType, EntityProjection, FkTarget, PgType};

    let codelist = projection_of(
        EntityProjection::SingleColumn {
            column_name: "gender_code".into(),
            column_type: ColumnType::from_pg(PgType::Text),
            is_fk: true,
            fk_target: Some(FkTarget {
                schema: "common".into(),
                table: "gender_code".into(),
                column: "code".into(),
            }),
        },
        DtoFieldType::Codelist {
            enum_name: "Gender".into(),
        },
    );
    assert_eq!(
        TypeExpr::from_projection(&codelist),
        Some(TypeExpr::Codelist {
            code_list: "Gender".to_string()
        })
    );

    let entity_ref = projection_of(
        EntityProjection::SingleColumn {
            column_name: "worker_id".into(),
            column_type: ColumnType::from_pg(PgType::Uuid),
            is_fk: true,
            fk_target: Some(FkTarget {
                schema: "hr".into(),
                table: "worker".into(),
                column: "id".into(),
            }),
        },
        DtoFieldType::EntityRef {
            entity_name: "WorkerType".into(),
        },
    );
    assert_eq!(
        TypeExpr::from_projection(&entity_ref),
        Some(r#ref(
            "WorkerType",
            Some(RefClassificationKind::EntityReference)
        ))
    );
}

#[test]
fn from_projection_derives_primitives_and_lists() {
    use codegraph_type_contracts::{ColumnType, DtoFieldType, EntityProjection, PgType, RustType};

    let text = projection_of(
        EntityProjection::SingleColumn {
            column_name: "name".into(),
            column_type: ColumnType::from_pg(PgType::Text),
            is_fk: false,
            fk_target: None,
        },
        DtoFieldType::Scalar(RustType::String),
    );
    assert_eq!(TypeExpr::from_projection(&text), Some(primitive("string")));

    let text_array = projection_of(
        EntityProjection::SingleColumn {
            column_name: "tags".into(),
            column_type: ColumnType::from_pg(PgType::TextArray),
            is_fk: false,
            fk_target: None,
        },
        DtoFieldType::Scalar(RustType::VecString),
    );
    assert_eq!(
        TypeExpr::from_projection(&text_array),
        Some(TypeExpr::List(Box::new(primitive("string"))))
    );
}

#[test]
fn from_projection_returns_none_for_ambiguous_shapes() {
    use codegraph_type_contracts::{
        ColumnType, CompositeColumn, DtoFieldType, EntityProjection, PgType, RustType,
    };

    // Composite (and media) wrappers are indistinguishable in a projection.
    let composite = projection_of(
        EntityProjection::CompositeColumns {
            primary: CompositeColumn {
                suffix: "value".into(),
                column_type: ColumnType::from_pg(PgType::Numeric {
                    precision: 19,
                    scale: 4,
                }),
                fk_target: None,
            },
            secondary: vec![],
        },
        DtoFieldType::Composite {
            name: "amount".into(),
        },
    );
    assert_eq!(TypeExpr::from_projection(&composite), None);

    // Range wrappers are indistinguishable from primitives in a projection.
    let range = projection_of(
        EntityProjection::SingleColumn {
            column_name: "salary".into(),
            column_type: ColumnType::from_pg(PgType::Int4Range),
            is_fk: false,
            fk_target: None,
        },
        DtoFieldType::Scalar(RustType::String),
    );
    assert_eq!(TypeExpr::from_projection(&range), None);
}

// ── Neutral scalars (issue #1010) ───────────────────────────────────────

/// The pre-#1010 primitive table, verbatim: every legacy name must lower to
/// exactly the Postgres type, Rust type and frozen Rust spelling it always
/// did, so moving from `Primitive{name}` to `Scalar(ScalarType)` changes no
/// output.
#[test]
fn every_legacy_primitive_name_lowers_exactly_as_before() {
    let decimal = PgType::Numeric {
        precision: 19,
        scale: 4,
    };
    let table: &[(&str, PgType, RustType, &str)] = &[
        ("string", PgType::Text, RustType::String, "String"),
        ("text", PgType::Text, RustType::String, "String"),
        ("uuid", PgType::Uuid, RustType::Uuid, "Uuid"),
        ("boolean", PgType::Boolean, RustType::Bool, "bool"),
        ("bool", PgType::Boolean, RustType::Bool, "bool"),
        ("int16", PgType::SmallInt, RustType::I16, "i16"),
        ("smallint", PgType::SmallInt, RustType::I16, "i16"),
        ("int32", PgType::Integer, RustType::I32, "i32"),
        ("integer", PgType::Integer, RustType::I32, "i32"),
        ("int", PgType::Integer, RustType::I32, "i32"),
        ("int64", PgType::BigInt, RustType::I64, "i64"),
        ("bigint", PgType::BigInt, RustType::I64, "i64"),
        ("long", PgType::BigInt, RustType::I64, "i64"),
        ("float32", PgType::Real, RustType::F32, "f32"),
        ("float", PgType::Real, RustType::F32, "f32"),
        ("float64", PgType::DoublePrecision, RustType::F64, "f64"),
        ("double", PgType::DoublePrecision, RustType::F64, "f64"),
        ("number", PgType::DoublePrecision, RustType::F64, "f64"),
        (
            "decimal",
            decimal.clone(),
            RustType::Decimal,
            "rust_decimal::Decimal",
        ),
        (
            "date",
            PgType::Date,
            RustType::NaiveDate,
            "chrono::NaiveDate",
        ),
        (
            "datetime",
            PgType::Timestamptz,
            RustType::DateTimeUtc,
            "chrono::DateTime<chrono::Utc>",
        ),
        (
            "date-time",
            PgType::Timestamptz,
            RustType::DateTimeUtc,
            "chrono::DateTime<chrono::Utc>",
        ),
        (
            "timestamp",
            PgType::Timestamptz,
            RustType::DateTimeUtc,
            "chrono::DateTime<chrono::Utc>",
        ),
        ("json", PgType::Jsonb, RustType::Json, "serde_json::Value"),
    ];
    for (name, pg, rust, rust_str) in table {
        let expr = primitive(name);
        assert_eq!(expr.lower_pg().as_ref(), Ok(pg), "{name} pg");
        assert_eq!(expr.lower_rust().as_ref(), Ok(rust), "{name} rust");
        assert_eq!(
            expr.canonical_rust_str().as_deref(),
            Ok(*rust_str),
            "{name} rust_str"
        );
        // The ref-to-primitive path agrees with the scalar path.
        assert_eq!(
            r#ref(name, None).lower_pg().as_ref(),
            Ok(pg),
            "{name} ref pg"
        );
    }
}

#[test]
fn decimal_precision_and_scale_are_explicit() {
    let money = TypeExpr::Scalar(ScalarType::Decimal {
        precision: 10,
        scale: 2,
    });
    assert_eq!(
        money.lower_pg(),
        Ok(PgType::Numeric {
            precision: 10,
            scale: 2
        })
    );
    assert_eq!(money.lower_rust(), Ok(RustType::Decimal));
    assert_eq!(
        ScalarType::from_name("decimal"),
        Some(ScalarType::DEFAULT_DECIMAL)
    );
    assert_eq!(
        ScalarType::Decimal {
            precision: 10,
            scale: 2
        }
        .canonical_name(),
        None,
        "a non-default decimal has no legacy name"
    );
}

#[test]
fn canonical_names_are_the_first_listed_alias() {
    assert_eq!(ScalarType::Int { bits: 64 }.canonical_name(), Some("int64"));
    assert_eq!(
        ScalarType::Float { bits: 64 }.canonical_name(),
        Some("float64")
    );
    assert_eq!(
        ScalarType::Timestamp {
            with_time_zone: true
        }
        .canonical_name(),
        Some("datetime")
    );
    assert_eq!(ScalarType::Document.canonical_name(), Some("json"));
}

#[test]
fn bounded_strings_store_as_text() {
    let code = TypeExpr::Scalar(ScalarType::String {
        max_length: Some(3),
    });
    assert_eq!(code.lower_pg(), Ok(PgType::Text));
    assert_eq!(code.lower_rust(), Ok(RustType::String));
}

#[test]
fn bytes_lower_to_bytea_and_vec_u8() {
    let blob = TypeExpr::Scalar(ScalarType::Bytes);
    assert_eq!(blob.lower_pg(), Ok(PgType::Bytea));
    assert_eq!(blob.lower_rust(), Ok(RustType::Bytes));
    assert_eq!(blob.canonical_rust_str().as_deref(), Ok("Vec<u8>"));
}

#[test]
fn zoneless_timestamps_and_odd_widths_are_named_errors() {
    for scalar in [
        ScalarType::Timestamp {
            with_time_zone: false,
        },
        ScalarType::Int { bits: 8 },
        ScalarType::Float { bits: 16 },
    ] {
        let expr = TypeExpr::Scalar(scalar);
        assert!(
            matches!(
                expr.lower_pg(),
                Err(TypeExprError::Unsupported { target: "pg", .. })
            ),
            "{scalar:?}"
        );
        assert!(
            matches!(
                expr.lower_rust(),
                Err(TypeExprError::Unsupported { target: "rust", .. })
            ),
            "{scalar:?}"
        );
    }
}

#[test]
fn ranges_lower_to_the_closed_range_variants() {
    let cases = [
        ("int32", PgType::Int4Range, RustType::RangeI32),
        ("int64", PgType::Int8Range, RustType::RangeI64),
        ("date", PgType::DateRange, RustType::RangeNaiveDate),
        ("datetime", PgType::TstzRange, RustType::RangeDateTimeUtc),
    ];
    for (name, pg, rust) in cases {
        let range = TypeExpr::Range(Box::new(primitive(name)));
        assert_eq!(range.lower_pg(), Ok(pg), "{name}");
        assert_eq!(range.lower_rust(), Ok(rust), "{name}");
    }
    let text_range = TypeExpr::Range(Box::new(primitive("string")));
    assert!(text_range.lower_pg().is_err());
    assert!(text_range.lower_rust().is_err());
}

#[test]
fn scalar_serialises_with_a_kind_tag() {
    let expr = TypeExpr::List(Box::new(TypeExpr::Scalar(ScalarType::Decimal {
        precision: 12,
        scale: 2,
    })));
    let json = serde_json::to_string(&expr).unwrap();
    assert_eq!(
        json,
        r#"{"List":{"Scalar":{"kind":"decimal","precision":12,"scale":2}}}"#
    );
    assert_eq!(serde_json::from_str::<TypeExpr>(&json).unwrap(), expr);
}

#[test]
fn from_frozen_yields_scalars() {
    let expr = TypeExpr::from_frozen(&RefClassificationKind::PrimitiveWrapper, None, "Uuid");
    assert_eq!(expr, Some(TypeExpr::Scalar(ScalarType::Uuid)));
    let list = TypeExpr::from_frozen(&RefClassificationKind::ArrayWrapper, None, "Vec<i64>");
    assert_eq!(
        list,
        Some(TypeExpr::List(Box::new(TypeExpr::Scalar(
            ScalarType::Int { bits: 64 }
        ))))
    );
}

#[test]
fn configured_pg_types_round_trip_through_the_neutral_reading() {
    use codegraph_type_contracts::PgType::*;
    for pg in [
        Text,
        Uuid,
        Boolean,
        SmallInt,
        Integer,
        BigInt,
        Numeric {
            precision: 12,
            scale: 3,
        },
        Real,
        DoublePrecision,
        Date,
        Timestamptz,
        Jsonb,
        TextArray,
        BigIntArray,
        IntegerArray,
        DoubleArray,
        BoolArray,
        Int4Range,
        Int8Range,
        TstzRange,
        DateRange,
        Bytea,
    ] {
        let neutral = TypeExpr::from_configured_pg(&pg).unwrap_or_else(|| panic!("{pg:?}"));
        assert_eq!(neutral.lower_pg(), Ok(pg.clone()), "{pg:?}");
    }
}

#[test]
fn json_scalar_kinds_keep_their_historical_widths() {
    use codegraph_type_contracts::ScalarKind;
    assert_eq!(
        ScalarType::from(ScalarKind::Integer),
        ScalarType::Int { bits: 64 }
    );
    assert_eq!(
        ScalarType::from(ScalarKind::Number),
        ScalarType::Float { bits: 64 }
    );
    assert_eq!(
        TypeExpr::Scalar(ScalarKind::DateTime.into()).lower_pg(),
        Ok(PgType::Timestamptz)
    );
}

#[test]
fn set_ref_kind_reaches_through_lists_and_optionals() {
    use codegraph_type_contracts::RefClassificationKind;

    let mut nested = TypeExpr::List(Box::new(TypeExpr::Optional(Box::new(TypeExpr::Ref {
        target: "Order".into(),
        kind: Some(RefClassificationKind::ValueObject),
        args: vec![],
    }))));
    assert!(nested.set_ref_kind(RefClassificationKind::EntityReference));
    let TypeExpr::List(inner) = &nested else {
        panic!()
    };
    let TypeExpr::Optional(inner) = inner.as_ref() else {
        panic!()
    };
    assert!(matches!(
        inner.as_ref(),
        TypeExpr::Ref {
            kind: Some(RefClassificationKind::EntityReference),
            ..
        }
    ));

    let mut scalar = TypeExpr::from_primitive_name("string").unwrap();
    assert!(!scalar.set_ref_kind(RefClassificationKind::EntityReference));
}
