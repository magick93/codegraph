//! The SeaORM realisation.

use crate::postgres::Postgres;
use crate::{IdentifierPolicy, NameKind, NameTokens, TargetRealization, TypeExpr, TypeExprError};

/// SeaORM: column types on top of the Postgres realisation. A scalar array
/// is spelled as the array column type (`Array(RcColumnType::Text)`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SeaOrm;

impl TargetRealization for SeaOrm {
    type Type = String;

    fn id(&self) -> &'static str {
        "sea_orm"
    }

    fn map_type(&self, ty: &TypeExpr) -> Result<String, TypeExprError> {
        Ok(Postgres.column_type(ty)?.sea_orm_type().to_owned())
    }

    fn name(&self, name: &NameTokens, kind: NameKind) -> String {
        Postgres.name(name, kind)
    }

    fn identifier_policy(&self) -> IdentifierPolicy {
        Postgres.identifier_policy()
    }
}
