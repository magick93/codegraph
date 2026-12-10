//! The Rust realisation.

use codegraph_naming::{
    escape_module_keyword, escape_rust_keyword, sanitize_rust_type_name, strip_code_suffix,
};
use codegraph_type_contracts::RustType;

use crate::{IdentifierPolicy, NameKind, NameTokens, TargetRealization, TypeExpr, TypeExprError};

/// Rust: field types and type / field / module identifiers.
#[derive(Debug, Clone, Copy, Default)]
pub struct Rust;

impl Rust {
    /// The Rust field type a property of this neutral type is declared as.
    ///
    /// Frozen conventions: a range surfaces as `String`, a codelist value
    /// as `String`, and a list as `Vec<element>`.
    pub fn field_type(&self, ty: &TypeExpr) -> Result<String, TypeExprError> {
        let (elem, list) = crate::element(ty);
        let spelled = match elem {
            TypeExpr::Range(_) | TypeExpr::Codelist { .. } => RustType::String.as_rust_str(),
            other => self.map_type(other)?.as_rust_str(),
        };
        // A codelist collection lives in a junction table: the owning field
        // keeps the element's spelling.
        Ok(if list && !matches!(elem, TypeExpr::Codelist { .. }) {
            format!("Vec<{spelled}>")
        } else {
            spelled
        })
    }

    /// The Rust field a property is declared as. A pinned physical name
    /// wins; a codelist field drops a trailing `_code` (its column keeps
    /// it); see [`crate::Conventions`] for the foreign-key suffix.
    pub fn field_name(
        &self,
        name: &NameTokens,
        ty: &TypeExpr,
        conventions: crate::Conventions,
    ) -> String {
        if let Some(physical) = &name.physical {
            return physical.clone();
        }
        let field = escape_rust_keyword(&crate::property_snake(name, ty, conventions));
        if matches!(crate::element(ty).0, TypeExpr::Codelist { .. }) {
            strip_code_suffix(&field)
        } else {
            field
        }
    }
}

impl TargetRealization for Rust {
    type Type = RustType;

    fn id(&self) -> &'static str {
        "rust"
    }

    fn map_type(&self, ty: &TypeExpr) -> Result<RustType, TypeExprError> {
        ty.lower_rust()
    }

    fn name(&self, name: &NameTokens, kind: NameKind) -> String {
        if let Some(physical) = &name.physical {
            return physical.clone();
        }
        match kind {
            NameKind::Type | NameKind::Variant => sanitize_rust_type_name(&name.pascal()),
            NameKind::Module => escape_module_keyword(&name.snake()),
            NameKind::Route => name.kebab(),
            NameKind::Field | NameKind::Column | NameKind::Table => {
                escape_rust_keyword(&name.snake())
            }
        }
    }

    fn identifier_policy(&self) -> IdentifierPolicy {
        IdentifierPolicy {
            max_length: None,
            case_sensitive: true,
        }
    }
}
