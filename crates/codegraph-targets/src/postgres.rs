//! The Postgres realisation.

use codegraph_type_contracts::PgType;

use crate::{IdentifierPolicy, NameKind, NameTokens, TargetRealization, TypeExpr, TypeExprError};

/// Postgres: column types and table / column identifiers.
#[derive(Debug, Clone, Copy, Default)]
pub struct Postgres;

/// Postgres truncates identifiers longer than this many bytes.
pub const MAX_IDENTIFIER_LENGTH: usize = 63;

impl Postgres {
    /// The column type a property of this neutral type is stored as.
    ///
    /// A collection of codelist values lives in a junction table, so the
    /// owning column keeps the element's scalar spelling; every other list
    /// is a Postgres array.
    pub fn column_type(&self, ty: &TypeExpr) -> Result<PgType, TypeExprError> {
        match crate::element(ty) {
            (elem @ TypeExpr::Codelist { .. }, true) => self.map_type(elem),
            _ => self.map_type(ty),
        }
    }

    /// The column a property is stored in. A pinned physical name wins;
    /// see [`crate::Conventions`] for the foreign-key suffix.
    pub fn column_name(
        &self,
        name: &NameTokens,
        ty: &TypeExpr,
        conventions: crate::Conventions,
    ) -> String {
        match &name.physical {
            Some(physical) => physical.clone(),
            None => crate::property_snake(name, ty, conventions),
        }
    }

    /// The DDL spelling of [`Postgres::column_type`].
    pub fn column_ddl(&self, ty: &TypeExpr) -> Result<String, TypeExprError> {
        Ok(self.column_type(ty)?.pg_ddl())
    }
}

impl TargetRealization for Postgres {
    type Type = PgType;

    fn id(&self) -> &'static str {
        "postgres"
    }

    fn map_type(&self, ty: &TypeExpr) -> Result<PgType, TypeExprError> {
        ty.lower_pg()
    }

    fn name(&self, name: &NameTokens, kind: NameKind) -> String {
        if let Some(physical) = &name.physical {
            return physical.clone();
        }
        match kind {
            NameKind::Route => name.kebab(),
            NameKind::Type => name.pascal(),
            _ => name.snake(),
        }
    }

    fn identifier_policy(&self) -> IdentifierPolicy {
        IdentifierPolicy {
            max_length: Some(MAX_IDENTIFIER_LENGTH),
            case_sensitive: false,
        }
    }
}
