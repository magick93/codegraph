//! The SeaORM realisation.

use crate::postgres::Postgres;
use crate::{IdentifierPolicy, NameKind, NameTokens, TargetRealization, TypeExpr, TypeExprError};

/// How a scalar-array column's SeaORM type is spelled.
///
/// The JSON Schema ingest path has always spelled the array
/// (`Array(RcColumnType::Text)`); the mox and rosetta paths keep the
/// element type (`Text`). Both spellings are reproduced until generated
/// output is allowed to change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ArraySpelling {
    /// `Array(RcColumnType::<element>)`.
    #[default]
    Array,
    /// The element's column type.
    Element,
}

/// SeaORM: column types on top of the Postgres realisation.
#[derive(Debug, Clone, Copy, Default)]
pub struct SeaOrm {
    /// The scalar-array spelling.
    pub arrays: ArraySpelling,
}

impl SeaOrm {
    /// A SeaORM realisation with the given scalar-array spelling.
    pub fn with_arrays(arrays: ArraySpelling) -> Self {
        Self { arrays }
    }
}

impl TargetRealization for SeaOrm {
    type Type = String;

    fn id(&self) -> &'static str {
        "sea_orm"
    }

    fn map_type(&self, ty: &TypeExpr) -> Result<String, TypeExprError> {
        let pg = match (crate::element(ty), self.arrays) {
            ((elem, true), ArraySpelling::Element) => Postgres.map_type(elem)?,
            _ => Postgres.column_type(ty)?,
        };
        Ok(pg.sea_orm_type().to_owned())
    }

    fn name(&self, name: &NameTokens, kind: NameKind) -> String {
        Postgres.name(name, kind)
    }

    fn identifier_policy(&self) -> IdentifierPolicy {
        Postgres.identifier_policy()
    }
}
