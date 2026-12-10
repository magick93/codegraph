//! The stored spelling of one property (issue #1010, M2.2).
//!
//! A property's legacy graph fields — Postgres column type and name, Rust
//! field type and name, SeaORM column type — realised together from its
//! neutral name and type. Since M2.2 every ingest path writes exactly this,
//! so it is the single definition of those fields.

use codegraph_type_contracts::{PgType, RefClassificationKind};

use crate::{NameTokens, Postgres, Rust, SeaOrm, TargetRealization, TypeExpr};

/// A property's realised Postgres / Rust / SeaORM spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertySpelling {
    pub pg_column_name: String,
    pub pg_column_type: String,
    pub rust_field_name: String,
    pub rust_field_type: String,
    pub sea_orm_type: String,
}

/// Realise a property's stored spelling.
///
/// Returns `None` for a type this layer does not realise (free-form
/// records, parameterised references, and reference kinds no ingest path
/// produces); the ingest path's own spelling stands for those.
///
/// A reference that stores a key column on its owner (`stores_key`) is a
/// `UUID` column under an `_id`-suffixed name. Any other reference — a
/// value object, a composite wrapper, a reference collection stored in a
/// child table, or an entity reference whose key column is left to
/// generation time — is stored with empty column types and the target's
/// name as its Rust type: the generators resolve its storage from the
/// reference itself.
pub fn realise(name: &NameTokens, ty: &TypeExpr, stores_key: bool) -> Option<PropertySpelling> {
    let (pg, rust, sea) = types(ty, stores_key)?;
    Some(PropertySpelling {
        pg_column_name: Postgres.column_name(name, stores_key),
        pg_column_type: pg,
        rust_field_name: Rust.field_name(name, ty, stores_key),
        rust_field_type: rust,
        sea_orm_type: sea,
    })
}

/// The Postgres column type, Rust field type and SeaORM column type a
/// property of this type is stored as (the type half of [`realise`]).
pub fn types(ty: &TypeExpr, stores_key: bool) -> Option<(String, String, String)> {
    let (element, _) = crate::element(ty);
    match element {
        TypeExpr::Scalar(_) | TypeExpr::Range(_) | TypeExpr::Codelist { .. } => {
            match (
                Postgres.column_ddl(ty),
                Rust.field_type(ty),
                SeaOrm.map_type(ty),
            ) {
                (Ok(pg), Ok(rust), Ok(sea)) => Some((pg, rust, sea)),
                // A list of a scalar Postgres has no array column type for
                // (e.g. `REAL[]`): the element's spelling with `[]` /
                // `Vec<..>`, and the element's SeaORM type, as every ingest
                // path spelled it.
                _ if matches!(ty, TypeExpr::List(_)) => Some((
                    format!("{}[]", Postgres.column_ddl(element).ok()?),
                    format!("Vec<{}>", Rust.field_type(element).ok()?),
                    SeaOrm.map_type(element).ok()?,
                )),
                _ => None,
            }
        }
        TypeExpr::Ref { target, kind, args } if args.is_empty() => {
            if stores_key {
                let uuid = PgType::Uuid;
                return Some((
                    uuid.pg_ddl(),
                    uuid.canonical_rust_type().as_rust_str(),
                    uuid.sea_orm_type().to_owned(),
                ));
            }
            match kind {
                // A structured wrapper is stored as a JSON document of the
                // named record type.
                Some(RefClassificationKind::StructuredWrapper) if !crate::element(ty).1 => {
                    let doc = PgType::Jsonb;
                    Some((doc.pg_ddl(), target.clone(), doc.sea_orm_type().to_owned()))
                }
                Some(
                    RefClassificationKind::EntityReference
                    | RefClassificationKind::ValueObject
                    | RefClassificationKind::CompositeWrapper,
                ) => Some((String::new(), target.clone(), String::new())),
                _ => None,
            }
        }
        _ => None,
    }
}
