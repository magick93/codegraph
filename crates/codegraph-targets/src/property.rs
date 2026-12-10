//! The stored spelling of one property (issue #1010, M2.2).
//!
//! A property's legacy graph fields — Postgres column type and name, Rust
//! field type and name, SeaORM column type — realised together from its
//! neutral name and type. Since M2.2 every ingest path writes exactly this,
//! so it is the single definition of those fields.

use codegraph_type_contracts::{PgType, RefClassificationKind};

use crate::{Conventions, NameTokens, Postgres, Rust, SeaOrm, TargetRealization, TypeExpr};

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
/// Returns `None` for a type this layer does not realise yet (records, and
/// references of a kind with a configured projection such as a structured
/// wrapper); the ingest path's own spelling stands for those.
///
/// A reference without an owning column — a value object, a composite
/// wrapper, a reference collection stored in a child table, or an entity
/// reference outside the `.mox` stored-key convention — is stored with
/// empty column types and the target's name as its Rust type: the
/// generators resolve its storage from the reference itself.
pub fn realise(
    name: &NameTokens,
    ty: &TypeExpr,
    conventions: Conventions,
) -> Option<PropertySpelling> {
    let (pg, rust, sea) = types(ty, conventions)?;
    Some(PropertySpelling {
        pg_column_name: Postgres.column_name(name, ty, conventions),
        pg_column_type: pg,
        rust_field_name: Rust.field_name(name, ty, conventions),
        rust_field_type: rust,
        sea_orm_type: sea,
    })
}

fn types(ty: &TypeExpr, conventions: Conventions) -> Option<(String, String, String)> {
    let (element, _) = crate::element(ty);
    match element {
        TypeExpr::Scalar(_) | TypeExpr::Range(_) | TypeExpr::Codelist { .. } => Some((
            Postgres.column_ddl(ty).ok()?,
            Rust.field_type(ty).ok()?,
            SeaOrm.map_type(ty).ok()?,
        )),
        TypeExpr::Ref { target, kind, args } if args.is_empty() => {
            if conventions.foreign_key_id_suffix && crate::is_stored_foreign_key(ty) {
                let uuid = PgType::Uuid;
                return Some((
                    uuid.pg_ddl(),
                    uuid.canonical_rust_type().as_rust_str(),
                    uuid.sea_orm_type().to_owned(),
                ));
            }
            match kind {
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
