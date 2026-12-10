//! Codegraph Views: the target-neutral, versioned documents generator
//! modules consume (ADR 0001; issue #1010, M4).
//!
//! Each view is a plain serde DTO built from the neutral core model and
//! serialised as camelCase JSON. Their shapes are fixed by the draft
//! schemas in `docs/module-views/*.schema.json`; a test validates real
//! views against them. Nothing in a view carries a Rust, Postgres or
//! SeaORM spelling: a module realises its own target from the logical
//! types and name tokens.

use codegraph_type_contracts::{ScalarType, TypeExpr};
use serde::{Deserialize, Serialize};

pub mod persistence;
pub mod types;
pub mod ui;

pub use persistence::{
    ColumnRole, PersistenceView, ViewColumn, ViewRelation, ViewTable, persistence_view,
};
pub use types::{TypesView, ViewCodelist, ViewCodelistValue, types_view};
pub use ui::{UiView, ui_view};

/// A neutral name: lower-case word tokens, an optional human label, and an
/// optional physical identifier the model pinned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewName {
    pub tokens: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub physical_name: Option<String>,
}

impl ViewName {
    /// The name of an identifier, split into lower-case ASCII word tokens.
    /// An identifier with no word characters keeps a single `x` token, the
    /// identifier itself then pinned as its physical name.
    pub fn from_identifier(identifier: &str) -> Self {
        let tokens: Vec<String> = codegraph_naming::NameTokens::from_identifier(identifier)
            .tokens
            .iter()
            .map(|token| {
                token
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .collect::<String>()
                    .to_ascii_lowercase()
            })
            .filter(|token| !token.is_empty())
            .collect();
        if tokens.is_empty() {
            return Self {
                tokens: vec!["x".into()],
                display: None,
                physical_name: Some(identifier.to_string()),
            };
        }
        Self {
            tokens,
            display: None,
            physical_name: None,
        }
    }

    /// Pin a physical identifier.
    pub fn with_physical(mut self, physical: impl Into<String>) -> Self {
        self.physical_name = Some(physical.into());
        self
    }

    /// Add a human label.
    pub fn with_display(mut self, display: impl Into<String>) -> Self {
        self.display = Some(display.into());
        self
    }
}

/// A stable element id, `<kind>:<path>`. Entities, properties and
/// codelists are keyed by their model names (`entity:Order`,
/// `property:Order/total`), so every view refers to them alike; tables and
/// columns add the namespace (`table:sales/Order`).
pub fn view_id(kind: &str, path: &[&str]) -> String {
    let path: Vec<String> = path
        .iter()
        .map(|segment| segment.split_whitespace().collect::<Vec<_>>().join("_"))
        .collect();
    format!("{kind}:{}", path.join("/"))
}

/// A logical type as the views spell it (`codegraph.types/1` `TypeExpr`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ViewType {
    Bool,
    Int {
        bits: u8,
    },
    Float {
        bits: u8,
    },
    Decimal {
        precision: u8,
        scale: u8,
    },
    String {
        #[serde(rename = "maxLength", default, skip_serializing_if = "Option::is_none")]
        max_length: Option<u32>,
    },
    Uuid,
    Date,
    Timestamp {
        #[serde(rename = "withTimeZone")]
        with_time_zone: bool,
    },
    Bytes,
    Document,
    Codelist {
        codelist: String,
    },
    Ref {
        target: String,
    },
    List {
        of: Box<ViewType>,
    },
    Range {
        of: Box<ViewType>,
    },
    Optional {
        of: Box<ViewType>,
    },
    Record {
        fields: Vec<ViewField>,
    },
    /// A storage type the neutral model cannot express, taken verbatim
    /// from target-bound configuration (PostGIS geometry, vectors). A
    /// module for another dialect reports it unsupported.
    Native {
        dialect: String,
        spelling: String,
    },
}

/// One field of a [`ViewType::Record`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewField {
    pub name: ViewName,
    #[serde(rename = "type")]
    pub ty: ViewType,
}

impl From<&ScalarType> for ViewType {
    fn from(scalar: &ScalarType) -> Self {
        match *scalar {
            ScalarType::Bool => Self::Bool,
            ScalarType::Int { bits } => Self::Int { bits },
            ScalarType::Float { bits } => Self::Float { bits },
            ScalarType::Decimal { precision, scale } => Self::Decimal { precision, scale },
            ScalarType::String { max_length } => Self::String { max_length },
            ScalarType::Uuid => Self::Uuid,
            ScalarType::Date => Self::Date,
            ScalarType::Timestamp { with_time_zone } => Self::Timestamp { with_time_zone },
            ScalarType::Bytes => Self::Bytes,
            ScalarType::Document => Self::Document,
        }
    }
}

impl From<&TypeExpr> for ViewType {
    fn from(ty: &TypeExpr) -> Self {
        match ty {
            TypeExpr::Scalar(scalar) => scalar.into(),
            // A reference's arguments are a Morphir-style parameterisation
            // the views do not carry yet; the reference names its target.
            TypeExpr::Ref { target, .. } => Self::Ref {
                target: view_id("entity", &[target]),
            },
            TypeExpr::List(inner) => Self::List {
                of: Box::new(inner.as_ref().into()),
            },
            TypeExpr::Optional(inner) => Self::Optional {
                of: Box::new(inner.as_ref().into()),
            },
            TypeExpr::Range(inner) => Self::Range {
                of: Box::new(inner.as_ref().into()),
            },
            TypeExpr::Codelist { code_list } => Self::Codelist {
                codelist: view_id("codelist", &[code_list]),
            },
            TypeExpr::Record { fields } => Self::Record {
                fields: fields
                    .iter()
                    .map(|(name, ty)| ViewField {
                        name: ViewName::from_identifier(name),
                        ty: ty.into(),
                    })
                    .collect(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_into_lower_case_tokens() {
        assert_eq!(
            ViewName::from_identifier("OrderLine").tokens,
            vec!["order", "line"]
        );
        assert_eq!(
            ViewName::from_identifier("created_at").tokens,
            vec!["created", "at"]
        );
        let odd = ViewName::from_identifier("__");
        assert_eq!(odd.tokens, vec!["x"]);
        assert_eq!(odd.physical_name.as_deref(), Some("__"));
    }

    #[test]
    fn types_serialise_in_view_spelling() {
        let ty = TypeExpr::List(Box::new(TypeExpr::Scalar(ScalarType::Timestamp {
            with_time_zone: true,
        })));
        assert_eq!(
            serde_json::to_value(ViewType::from(&ty)).unwrap(),
            serde_json::json!({"kind": "list", "of": {"kind": "timestamp", "withTimeZone": true}})
        );
        let text = TypeExpr::Scalar(ScalarType::String { max_length: None });
        assert_eq!(
            serde_json::to_value(ViewType::from(&text)).unwrap(),
            serde_json::json!({"kind": "string"})
        );
    }
}
