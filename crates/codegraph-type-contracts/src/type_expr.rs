use serde::{Deserialize, Serialize};

use crate::projection::DddFieldProjection;
use crate::resolved::RefClassificationKind;
use crate::{PgType, RustType};

/// A target-neutral scalar type (issue #1010, ADR 0001 D5).
///
/// Parameters that used to hide inside Postgres defaults are explicit: a
/// `decimal` carries its precision and scale, an integer its width, a
/// timestamp whether it is zoned. Mapping a scalar to a concrete target
/// (Postgres, Rust, SeaORM, a WASM generator module) is the job of that
/// target's realisation, never of the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ScalarType {
    Bool,
    /// Signed integer of `bits` width (16, 32 or 64).
    Int {
        bits: u8,
    },
    /// IEEE float of `bits` width (32 or 64).
    Float {
        bits: u8,
    },
    /// Exact decimal. `DEFAULT_DECIMAL` is the historical implicit choice.
    Decimal {
        precision: u8,
        scale: u8,
    },
    /// Text. `max_length` is a validation bound, not a storage choice.
    String {
        max_length: Option<u32>,
    },
    Uuid,
    Date,
    Timestamp {
        with_time_zone: bool,
    },
    Bytes,
    /// An opaque structured value stored whole (formerly "JSONB").
    Document,
}

impl ScalarType {
    /// The implicit decimal every source without explicit precision gets;
    /// it reproduces the historical `NUMERIC(19,4)`.
    pub const DEFAULT_DECIMAL: ScalarType = ScalarType::Decimal {
        precision: 19,
        scale: 4,
    };

    /// Parse a legacy primitive name (`"int64"`, `"date-time"`, `"json"`, …),
    /// the vocabulary the frozen ingest paths and fixtures use.
    pub fn from_name(name: &str) -> Option<ScalarType> {
        PRIMITIVE_NAMES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, scalar)| *scalar)
    }

    /// The canonical legacy name of this scalar, if it has one. Scalars that
    /// only exist in the neutral vocabulary (zone-less timestamps, bytes,
    /// non-default decimals, bounded strings) have none.
    pub fn canonical_name(&self) -> Option<&'static str> {
        PRIMITIVE_NAMES
            .iter()
            .find(|(_, scalar)| scalar == self)
            .map(|(name, _)| *name)
    }
}

/// JSON Schema's scalar vocabulary, as the classifier reads it. JSON
/// `integer` is a 64-bit integer and `number` a 64-bit float: the widths the
/// JSON path has always stored.
impl From<crate::ScalarKind> for ScalarType {
    fn from(kind: crate::ScalarKind) -> Self {
        match kind {
            crate::ScalarKind::String => ScalarType::String { max_length: None },
            crate::ScalarKind::Uuid => ScalarType::Uuid,
            crate::ScalarKind::Integer => ScalarType::Int { bits: 64 },
            crate::ScalarKind::Number => ScalarType::Float { bits: 64 },
            crate::ScalarKind::Boolean => ScalarType::Bool,
            crate::ScalarKind::Date => ScalarType::Date,
            crate::ScalarKind::DateTime => ScalarType::Timestamp {
                with_time_zone: true,
            },
            crate::ScalarKind::Json => ScalarType::Document,
        }
    }
}

/// A composable abstract type expression (Morphir-inspired): property types
/// are expressions over references, scalars, and containers rather than
/// frozen per-target strings.
///
/// Lowerings to per-target types ([`PgType`], [`RustType`], proto) are pure
/// functions that return a named [`TypeExprError`] for shapes a target
/// cannot represent — never a silent fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TypeExpr {
    /// Reference to another schema type. `kind` carries the ingest-time
    /// classification; when absent, `target` may still resolve if it names a
    /// known primitive. `args` are Morphir-style reference parameters.
    Ref {
        target: String,
        kind: Option<RefClassificationKind>,
        args: Vec<TypeExpr>,
    },
    /// A target-neutral scalar.
    Scalar(ScalarType),
    List(Box<TypeExpr>),
    Optional(Box<TypeExpr>),
    /// A range (interval) over an ordered scalar.
    Range(Box<TypeExpr>),
    /// Reference to a codelist (lookup table / enum).
    Codelist {
        code_list: String,
    },
    /// Free-form record — lowers to JSONB / serde_json::Value / Struct.
    Record {
        fields: Vec<(String, TypeExpr)>,
    },
}

/// Errors from lowering a [`TypeExpr`] to a per-target type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TypeExprError {
    #[error("cannot lower {expr} to a {target} type: {reason}")]
    Unsupported {
        target: &'static str,
        expr: String,
        reason: String,
    },
    #[error("unknown primitive name '{name}'")]
    UnknownPrimitive { name: String },
}

/// Legacy primitive names → neutral scalars. The first name listed for a
/// scalar is its canonical name.
const PRIMITIVE_NAMES: &[(&str, ScalarType)] = &[
    ("string", ScalarType::String { max_length: None }),
    ("text", ScalarType::String { max_length: None }),
    ("uuid", ScalarType::Uuid),
    ("boolean", ScalarType::Bool),
    ("bool", ScalarType::Bool),
    ("int16", ScalarType::Int { bits: 16 }),
    ("smallint", ScalarType::Int { bits: 16 }),
    ("int32", ScalarType::Int { bits: 32 }),
    ("integer", ScalarType::Int { bits: 32 }),
    ("int", ScalarType::Int { bits: 32 }),
    ("int64", ScalarType::Int { bits: 64 }),
    ("bigint", ScalarType::Int { bits: 64 }),
    ("long", ScalarType::Int { bits: 64 }),
    ("float32", ScalarType::Float { bits: 32 }),
    ("float", ScalarType::Float { bits: 32 }),
    ("float64", ScalarType::Float { bits: 64 }),
    ("double", ScalarType::Float { bits: 64 }),
    ("number", ScalarType::Float { bits: 64 }),
    ("decimal", ScalarType::DEFAULT_DECIMAL),
    ("date", ScalarType::Date),
    (
        "datetime",
        ScalarType::Timestamp {
            with_time_zone: true,
        },
    ),
    (
        "date-time",
        ScalarType::Timestamp {
            with_time_zone: true,
        },
    ),
    (
        "timestamp",
        ScalarType::Timestamp {
            with_time_zone: true,
        },
    ),
    ("json", ScalarType::Document),
];

fn scalar_from_name(name: &str) -> Result<ScalarType, TypeExprError> {
    ScalarType::from_name(name).ok_or_else(|| TypeExprError::UnknownPrimitive {
        name: name.to_string(),
    })
}

/// Postgres lowering of a scalar (moves to `PostgresRealization` in M2).
fn scalar_pg(scalar: &ScalarType) -> Result<PgType, TypeExprError> {
    Ok(match scalar {
        ScalarType::Bool => PgType::Boolean,
        ScalarType::Int { bits: 16 } => PgType::SmallInt,
        ScalarType::Int { bits: 32 } => PgType::Integer,
        ScalarType::Int { bits: 64 } => PgType::BigInt,
        ScalarType::Float { bits: 32 } => PgType::Real,
        ScalarType::Float { bits: 64 } => PgType::DoublePrecision,
        ScalarType::Decimal { precision, scale } => PgType::Numeric {
            precision: *precision,
            scale: *scale,
        },
        // Length is a validation bound; Postgres stores every string as TEXT.
        ScalarType::String { .. } => PgType::Text,
        ScalarType::Uuid => PgType::Uuid,
        ScalarType::Date => PgType::Date,
        ScalarType::Timestamp {
            with_time_zone: true,
        } => PgType::Timestamptz,
        ScalarType::Bytes => PgType::Bytea,
        ScalarType::Document => PgType::Jsonb,
        other => return Err(scalar_unsupported("pg", other)),
    })
}

/// Rust lowering of a scalar (moves to `RustRealization` in M2).
fn scalar_rust(scalar: &ScalarType) -> Result<RustType, TypeExprError> {
    Ok(match scalar {
        ScalarType::Bool => RustType::Bool,
        ScalarType::Int { bits: 16 } => RustType::I16,
        ScalarType::Int { bits: 32 } => RustType::I32,
        ScalarType::Int { bits: 64 } => RustType::I64,
        ScalarType::Float { bits: 32 } => RustType::F32,
        ScalarType::Float { bits: 64 } => RustType::F64,
        ScalarType::Decimal { .. } => RustType::Decimal,
        ScalarType::String { .. } => RustType::String,
        ScalarType::Uuid => RustType::Uuid,
        ScalarType::Date => RustType::NaiveDate,
        ScalarType::Timestamp {
            with_time_zone: true,
        } => RustType::DateTimeUtc,
        ScalarType::Bytes => RustType::Bytes,
        ScalarType::Document => RustType::Json,
        other => return Err(scalar_unsupported("rust", other)),
    })
}

/// The exact frozen `rust_field_type` spelling ingest has always written
/// (note `Uuid`, not `uuid::Uuid`), so string-routed lowerings stay
/// byte-identical.
fn scalar_rust_str(scalar: &ScalarType) -> Result<&'static str, TypeExprError> {
    Ok(match scalar {
        ScalarType::Bool => "bool",
        ScalarType::Int { bits: 16 } => "i16",
        ScalarType::Int { bits: 32 } => "i32",
        ScalarType::Int { bits: 64 } => "i64",
        ScalarType::Float { bits: 32 } => "f32",
        ScalarType::Float { bits: 64 } => "f64",
        ScalarType::Decimal { .. } => "rust_decimal::Decimal",
        ScalarType::String { .. } => "String",
        ScalarType::Uuid => "Uuid",
        ScalarType::Date => "chrono::NaiveDate",
        ScalarType::Timestamp {
            with_time_zone: true,
        } => "chrono::DateTime<chrono::Utc>",
        ScalarType::Bytes => "Vec<u8>",
        ScalarType::Document => "serde_json::Value",
        other => return Err(scalar_unsupported("rust", other)),
    })
}

fn scalar_unsupported(target: &'static str, scalar: &ScalarType) -> TypeExprError {
    TypeExprError::Unsupported {
        target,
        expr: format!("Scalar({scalar:?})"),
        reason: "no closed type for this scalar on the target".to_string(),
    }
}

/// Inverse of the frozen Rust spelling, for [`TypeExpr::from_frozen`].
fn scalar_from_rust_str(rust: &str) -> Option<ScalarType> {
    PRIMITIVE_NAMES
        .iter()
        .map(|(_, scalar)| *scalar)
        .find(|scalar| scalar_rust_str(scalar).ok() == Some(rust))
}

fn pg_inverse(pg: &PgType) -> Option<ScalarType> {
    match pg {
        PgType::Text => Some(ScalarType::String { max_length: None }),
        PgType::Uuid => Some(ScalarType::Uuid),
        PgType::Boolean => Some(ScalarType::Bool),
        PgType::SmallInt => Some(ScalarType::Int { bits: 16 }),
        PgType::Integer => Some(ScalarType::Int { bits: 32 }),
        PgType::BigInt => Some(ScalarType::Int { bits: 64 }),
        PgType::Numeric { precision, scale } => Some(ScalarType::Decimal {
            precision: *precision,
            scale: *scale,
        }),
        PgType::Real => Some(ScalarType::Float { bits: 32 }),
        PgType::DoublePrecision => Some(ScalarType::Float { bits: 64 }),
        PgType::Date => Some(ScalarType::Date),
        PgType::Timestamptz => Some(ScalarType::Timestamp {
            with_time_zone: true,
        }),
        PgType::Jsonb => Some(ScalarType::Document),
        _ => None,
    }
}

fn unsupported(target: &'static str, expr: &TypeExpr, reason: &str) -> TypeExprError {
    TypeExprError::Unsupported {
        target,
        expr: format!("{expr:?}"),
        reason: reason.to_string(),
    }
}

fn array_pg(inner: &PgType) -> Result<PgType, TypeExprError> {
    match inner {
        PgType::Text => Ok(PgType::TextArray),
        PgType::BigInt => Ok(PgType::BigIntArray),
        PgType::Integer => Ok(PgType::IntegerArray),
        PgType::DoublePrecision => Ok(PgType::DoubleArray),
        PgType::Boolean => Ok(PgType::BoolArray),
        other => Err(TypeExprError::Unsupported {
            target: "pg",
            expr: format!("List({other:?})"),
            reason: "no closed Postgres array variant for the element type".to_string(),
        }),
    }
}

fn vec_rust(inner: RustType) -> RustType {
    match inner {
        RustType::String => RustType::VecString,
        RustType::I64 => RustType::VecI64,
        RustType::I32 => RustType::VecI32,
        RustType::F64 => RustType::VecF64,
        RustType::Bool => RustType::VecBool,
        other => RustType::DomainType(format!("Vec<{}>", other.as_rust_str())),
    }
}

fn range_pg(expr: &TypeExpr, inner: &TypeExpr) -> Result<PgType, TypeExprError> {
    match inner {
        TypeExpr::Scalar(ScalarType::Int { bits: 32 }) => Ok(PgType::Int4Range),
        TypeExpr::Scalar(ScalarType::Int { bits: 64 }) => Ok(PgType::Int8Range),
        TypeExpr::Scalar(ScalarType::Date) => Ok(PgType::DateRange),
        TypeExpr::Scalar(ScalarType::Timestamp {
            with_time_zone: true,
        }) => Ok(PgType::TstzRange),
        _ => Err(unsupported(
            "pg",
            expr,
            "no closed Postgres range variant for the element type",
        )),
    }
}

fn range_rust(expr: &TypeExpr, inner: &TypeExpr) -> Result<RustType, TypeExprError> {
    match inner {
        TypeExpr::Scalar(ScalarType::Int { bits: 32 }) => Ok(RustType::RangeI32),
        TypeExpr::Scalar(ScalarType::Int { bits: 64 }) => Ok(RustType::RangeI64),
        TypeExpr::Scalar(ScalarType::Date) => Ok(RustType::RangeNaiveDate),
        TypeExpr::Scalar(ScalarType::Timestamp {
            with_time_zone: true,
        }) => Ok(RustType::RangeDateTimeUtc),
        _ => Err(unsupported(
            "rust",
            expr,
            "no closed Rust range variant for the element type",
        )),
    }
}

impl TypeExpr {
    /// Re-point the reference kind of a `Ref` (directly, or as the element
    /// of a `List` / `Optional`). Reclassification after ingest decides
    /// whether a reference targets an entity or a value object; the neutral
    /// type must follow it. Returns whether a reference was updated.
    pub fn set_ref_kind(&mut self, new_kind: RefClassificationKind) -> bool {
        match self {
            TypeExpr::Ref { kind, .. } => {
                *kind = Some(new_kind);
                true
            }
            TypeExpr::List(inner) | TypeExpr::Optional(inner) => inner.set_ref_kind(new_kind),
            _ => false,
        }
    }

    /// A scalar from a legacy primitive name (`"int64"`, `"datetime"`, …).
    pub fn from_primitive_name(name: &str) -> Result<TypeExpr, TypeExprError> {
        scalar_from_name(name).map(TypeExpr::Scalar)
    }

    /// The neutral type of a column whose type was *configured* as a
    /// Postgres spelling (`classifier.toml` wrapper entries).
    ///
    /// Transitional (issue #1010): configuration still names Postgres types
    /// until wrapper entries gain a neutral `type =` key (M3c). Every other
    /// source builds its `TypeExpr` from neutral inputs. Returns `None` for
    /// a type with no neutral reading.
    pub fn from_configured_pg(pg: &PgType) -> Option<TypeExpr> {
        let scalar = |s: ScalarType| Some(TypeExpr::Scalar(s));
        let list = |s: ScalarType| Some(TypeExpr::List(Box::new(TypeExpr::Scalar(s))));
        let range = |s: ScalarType| Some(TypeExpr::Range(Box::new(TypeExpr::Scalar(s))));
        match pg {
            PgType::TextArray => list(ScalarType::String { max_length: None }),
            PgType::BigIntArray => list(ScalarType::Int { bits: 64 }),
            PgType::IntegerArray => list(ScalarType::Int { bits: 32 }),
            PgType::DoubleArray => list(ScalarType::Float { bits: 64 }),
            PgType::BoolArray => list(ScalarType::Bool),
            PgType::Int4Range => range(ScalarType::Int { bits: 32 }),
            PgType::Int8Range => range(ScalarType::Int { bits: 64 }),
            PgType::DateRange => range(ScalarType::Date),
            PgType::TstzRange => range(ScalarType::Timestamp {
                with_time_zone: true,
            }),
            PgType::Bytea => scalar(ScalarType::Bytes),
            other => pg_inverse(other).map(TypeExpr::Scalar),
        }
    }

    /// Read a neutral type back from a legacy (Postgres column type, Rust
    /// field type) spelling — the inverse of the realisations.
    ///
    /// For hand-built and synthetic properties only (fixtures, generator
    /// scaffolding) that historically spelled a property by its Postgres and
    /// Rust strings (issue #1010, M3a). Ingest never uses it: every ingest
    /// path builds its `TypeExpr` from neutral inputs. An empty column type
    /// reads as a reference to the Rust type (the stored spelling of a
    /// reference without an owning column); a JSONB column of a named Rust
    /// type reads as a structured wrapper of that record type.
    pub fn from_legacy_spelling(pg: &str, rust: &str) -> Option<TypeExpr> {
        let target = rust
            .strip_prefix("Vec<")
            .and_then(|r| r.strip_suffix('>'))
            .unwrap_or(rust);
        if pg.trim().is_empty() {
            // A bare Rust scalar spelling (test literals often give only
            // the Rust type) names a scalar, not a reference.
            if let Some(scalar_pg) = rust_scalar_pg(target) {
                let pg = if target.len() == rust.len() {
                    scalar_pg.to_string()
                } else {
                    format!("{scalar_pg}[]")
                };
                return Self::from_legacy_spelling(&pg, rust);
            }
            return (!target.is_empty()).then(|| TypeExpr::Ref {
                target: target.to_string(),
                kind: None,
                args: vec![],
            });
        }
        // A bare `NUMERIC` is the default decimal.
        let pg = if pg.trim().eq_ignore_ascii_case("NUMERIC") {
            "NUMERIC(19,4)"
        } else {
            pg
        };
        let pg_type = PgType::from_pg_str(pg)?;
        if pg_type == PgType::Jsonb && rust != "serde_json::Value" && !rust.is_empty() {
            return Some(TypeExpr::Ref {
                target: target.to_string(),
                kind: Some(RefClassificationKind::StructuredWrapper),
                args: vec![],
            });
        }
        TypeExpr::from_configured_pg(&pg_type)
    }

    /// Lower to the Postgres column type. Nullability is column-level
    /// metadata (never part of the column type), so `Optional` is
    /// type-preserving here.
    pub fn lower_pg(&self) -> Result<PgType, TypeExprError> {
        match self {
            TypeExpr::Scalar(scalar) => scalar_pg(scalar),
            TypeExpr::Range(inner) => range_pg(self, inner),
            TypeExpr::Ref { target, kind, args } => self.lower_ref_pg(target, kind.as_ref(), args),
            TypeExpr::Codelist { .. } => Ok(PgType::Text),
            TypeExpr::List(inner) => {
                if matches!(inner.as_ref(), TypeExpr::Record { .. }) {
                    return Err(unsupported(
                        "pg",
                        self,
                        "Postgres has no array-of-record column type",
                    ));
                }
                if matches!(inner.as_ref(), TypeExpr::List(_)) {
                    return Err(unsupported(
                        "pg",
                        self,
                        "nested lists are not representable",
                    ));
                }
                array_pg(&inner.lower_pg()?)
            }
            TypeExpr::Optional(inner) => inner.lower_pg(),
            TypeExpr::Record { .. } => Ok(PgType::Jsonb),
        }
    }

    fn lower_ref_pg(
        &self,
        target: &str,
        kind: Option<&RefClassificationKind>,
        args: &[TypeExpr],
    ) -> Result<PgType, TypeExprError> {
        if !args.is_empty() {
            return Err(unsupported(
                "pg",
                self,
                "parameterized references carry no column-level semantics yet",
            ));
        }
        match kind {
            Some(RefClassificationKind::EntityReference) => Ok(PgType::Uuid),
            Some(
                RefClassificationKind::CodelistReference | RefClassificationKind::CodelistCheck,
            ) => Ok(PgType::Text),
            Some(RefClassificationKind::PrimitiveWrapper) => scalar_from_name(target)
                .map_err(|_| {
                    unsupported(
                        "pg",
                        self,
                        "wrapper references have no scalar column without the resolved primitive",
                    )
                })
                .and_then(|scalar| scalar_pg(&scalar)),
            Some(other) => Err(unsupported(
                "pg",
                self,
                &format!("{other:?} has no single-column representation"),
            )),
            None => scalar_from_name(target)
                .map_err(|_| unsupported("pg", self, "untyped reference to a non-primitive target"))
                .and_then(|scalar| scalar_pg(&scalar)),
        }
    }

    /// Lower to the canonical Rust type. Optionality is applied by callers
    /// (from `is_required`), mirroring `DddFieldProjection::format_rust_type`.
    pub fn lower_rust(&self) -> Result<RustType, TypeExprError> {
        match self {
            TypeExpr::Scalar(scalar) => scalar_rust(scalar),
            TypeExpr::Range(inner) => range_rust(self, inner),
            TypeExpr::Ref { target, kind, args } => {
                self.lower_ref_rust(target, kind.as_ref(), args)
            }
            TypeExpr::Codelist { .. } => Ok(RustType::String),
            TypeExpr::List(inner) => Ok(vec_rust(inner.lower_rust()?)),
            TypeExpr::Optional(inner) => inner.lower_rust(),
            TypeExpr::Record { .. } => Ok(RustType::Json),
        }
    }

    fn lower_ref_rust(
        &self,
        target: &str,
        kind: Option<&RefClassificationKind>,
        args: &[TypeExpr],
    ) -> Result<RustType, TypeExprError> {
        if !args.is_empty() {
            return Err(unsupported(
                "rust",
                self,
                "parameterized references carry no domain-level semantics yet",
            ));
        }
        match kind {
            Some(RefClassificationKind::EntityReference) => Ok(RustType::Uuid),
            Some(
                RefClassificationKind::CodelistReference | RefClassificationKind::CodelistCheck,
            ) => Ok(RustType::String),
            Some(RefClassificationKind::PrimitiveWrapper) => {
                Ok(RustType::DomainType(target.to_string()))
            }
            Some(other) => Err(unsupported(
                "rust",
                self,
                &format!("{other:?} has no scalar domain type"),
            )),
            None => scalar_from_name(target)
                .map_err(|_| {
                    unsupported("rust", self, "untyped reference to a non-primitive target")
                })
                .and_then(|scalar| scalar_rust(&scalar)),
        }
    }

    /// The canonical frozen Rust string for a scalar, for consumers that
    /// route through existing string-based mappings (keeps output identical).
    pub fn canonical_rust_str(&self) -> Result<String, TypeExprError> {
        match self {
            TypeExpr::Scalar(scalar) => scalar_rust_str(scalar).map(str::to_string),
            _ => Err(unsupported(
                "rust",
                self,
                "only scalars carry a canonical Rust string",
            )),
        }
    }

    /// Derive a `TypeExpr` from the data an ingest site has already frozen:
    /// the classification kind, the ref target, and the frozen Rust field
    /// type. Returns `None` when the frozen data cannot be expressed
    /// structurally without changing semantics — callers keep the legacy
    /// strings populated either way.
    pub fn from_frozen(
        kind: &RefClassificationKind,
        ref_target: Option<&str>,
        rust_field_type: &str,
    ) -> Option<TypeExpr> {
        match kind {
            RefClassificationKind::PrimitiveWrapper | RefClassificationKind::ArrayWrapper => {
                let inner = rust_field_type
                    .strip_prefix("Vec<")
                    .and_then(|s| s.strip_suffix('>'))
                    .unwrap_or(rust_field_type);
                scalar_from_rust_str(inner).map(|scalar| {
                    if inner == rust_field_type {
                        TypeExpr::Scalar(scalar)
                    } else {
                        TypeExpr::List(Box::new(TypeExpr::Scalar(scalar)))
                    }
                })
            }
            RefClassificationKind::CodelistReference
            | RefClassificationKind::CodelistCheck
            | RefClassificationKind::InlineEnum => ref_target.map(|target| TypeExpr::Codelist {
                code_list: target.to_string(),
            }),
            RefClassificationKind::EntityReference
            | RefClassificationKind::ValueObject
            | RefClassificationKind::CompositeWrapper
            | RefClassificationKind::MediaWrapper
            | RefClassificationKind::StructuredWrapper
            | RefClassificationKind::RangeWrapper => ref_target.map(|target| TypeExpr::Ref {
                target: target.to_string(),
                kind: Some(kind.clone()),
                args: vec![],
            }),
        }
    }

    /// Derive a `TypeExpr` from a [`DddFieldProjection`] — the precedence-2
    /// source for graphs whose properties predate `type_expr`. Ambiguous
    /// shapes (composite/media and range wrappers are indistinguishable in a
    /// projection) yield `None` so consumers keep the legacy string path.
    pub fn from_projection(projection: &DddFieldProjection) -> Option<TypeExpr> {
        let entity = match &projection.entity {
            crate::projection::EntityProjection::CompositeColumns { .. } => return None,
            crate::projection::EntityProjection::SingleColumn {
                column_type,
                is_fk,
                fk_target,
                ..
            } => (column_type.pg(), *is_fk, fk_target.as_ref()),
        };
        let (pg, is_fk, fk_target) = entity;

        if matches!(
            pg,
            PgType::Int4Range
                | PgType::Int8Range
                | PgType::TstzRange
                | PgType::DateRange
                | PgType::Bytea
        ) {
            return None;
        }

        if is_fk {
            return match (&projection.dto.response, fk_target) {
                (crate::projection::DtoFieldType::Codelist { enum_name }, _)
                    if !enum_name.is_empty() =>
                {
                    Some(TypeExpr::Codelist {
                        code_list: enum_name.clone(),
                    })
                }
                (crate::projection::DtoFieldType::EntityRef { entity_name }, _)
                    if !entity_name.is_empty() =>
                {
                    Some(TypeExpr::Ref {
                        target: entity_name.clone(),
                        kind: Some(RefClassificationKind::EntityReference),
                        args: vec![],
                    })
                }
                _ => None,
            };
        }

        match pg {
            PgType::Jsonb => match &projection.dto.response {
                crate::projection::DtoFieldType::Scalar(RustType::DomainType(name)) => {
                    Some(TypeExpr::Ref {
                        target: name.clone(),
                        kind: Some(RefClassificationKind::StructuredWrapper),
                        args: vec![],
                    })
                }
                crate::projection::DtoFieldType::NestedDto => Some(TypeExpr::Ref {
                    target: String::new(),
                    kind: Some(RefClassificationKind::ValueObject),
                    args: vec![],
                }),
                _ => None,
            },
            PgType::TextArray => Some(TypeExpr::List(Box::new(TypeExpr::Scalar(
                ScalarType::String { max_length: None },
            )))),
            PgType::BigIntArray => Some(TypeExpr::List(Box::new(TypeExpr::Scalar(
                ScalarType::Int { bits: 64 },
            )))),
            PgType::IntegerArray => Some(TypeExpr::List(Box::new(TypeExpr::Scalar(
                ScalarType::Int { bits: 32 },
            )))),
            PgType::DoubleArray => Some(TypeExpr::List(Box::new(TypeExpr::Scalar(
                ScalarType::Float { bits: 64 },
            )))),
            PgType::BoolArray => Some(TypeExpr::List(Box::new(TypeExpr::Scalar(ScalarType::Bool)))),
            other => pg_inverse(other).map(TypeExpr::Scalar),
        }
    }
}

/// The Postgres spelling of a bare Rust scalar type, for
/// [`TypeExpr::from_legacy_spelling`].
fn rust_scalar_pg(rust: &str) -> Option<&'static str> {
    Some(match rust {
        "String" => "TEXT",
        "i16" => "SMALLINT",
        "i32" => "INTEGER",
        "i64" => "BIGINT",
        "f32" => "REAL",
        "f64" => "DOUBLE PRECISION",
        "bool" => "BOOLEAN",
        "Uuid" | "uuid::Uuid" => "UUID",
        "NaiveDate" | "chrono::NaiveDate" => "DATE",
        "DateTime<Utc>" | "chrono::DateTime<chrono::Utc>" => "TIMESTAMPTZ",
        "Decimal" | "rust_decimal::Decimal" => "NUMERIC(19,4)",
        "serde_json::Value" => "JSONB",
        _ => return None,
    })
}
