//! Command-line value types for command inputs.
//!
//! An argument's or option's `type_ref` is a builtin, a domain enum or an
//! entity. A builtin maps to its Rust type, a domain enum to a clap
//! `ValueEnum` over the enum's values, and an entity to its id (`Uuid`):
//! on the command line, a record is named by its id. A prompt's kind maps
//! the same way. Anything else has no value type.

use std::collections::{BTreeMap, BTreeSet};

use phero_ir::ifml::PromptKind;

/// The value type a generated clap argument parses into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliValueType {
    String,
    /// A string read without echo (`prompt x: secret`).
    Secret,
    Integer,
    Float,
    Bool,
    Date,
    Uuid,
    /// One or more strings (`prompt x: multiSelect`).
    StringList,
    /// A domain enum: a clap `ValueEnum` over its wire values.
    Enum {
        name: String,
        values: Vec<String>,
    },
    /// A record of `entity`, named by its id.
    EntityId {
        entity: String,
    },
}

impl CliValueType {
    /// The Rust type the generated argument field carries.
    #[must_use]
    pub fn rust_type(&self) -> String {
        match self {
            Self::String | Self::Secret => "String".into(),
            Self::Integer => "i64".into(),
            Self::Float => "f64".into(),
            Self::Bool => "bool".into(),
            Self::Date => "chrono::NaiveDate".into(),
            Self::Uuid | Self::EntityId { .. } => "uuid::Uuid".into(),
            Self::StringList => "Vec<String>".into(),
            Self::Enum { name, .. } => codegraph_naming::to_pascal_case(name),
        }
    }
}

/// The domain types a command input may name: enums (with their values)
/// and entities. Keys are the names a model writes (`TicketState`,
/// `Ticket`); the generator fills it from the graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeUniverse {
    /// Enum name → its values, in declaration order.
    pub enums: BTreeMap<String, Vec<String>>,
    /// Entity class names.
    pub entities: BTreeSet<String>,
    /// The configured type suffix (`Type`), stripped when matching a
    /// schema title against a model name.
    pub type_suffix: String,
}

impl TypeUniverse {
    fn lookup<T>(&self, map: impl Fn(&str) -> Option<T>, name: &str) -> Option<T> {
        map(name).or_else(|| {
            if self.type_suffix.is_empty() {
                None
            } else {
                map(&format!("{name}{}", self.type_suffix))
            }
        })
    }

    /// The entity a type name denotes, as the universe spells it.
    #[must_use]
    pub fn entity(&self, name: &str) -> Option<String> {
        self.lookup(|n| self.entities.get(n).cloned(), name)
    }

    /// Map a `type_ref` to its value type.
    #[must_use]
    pub fn value_type(&self, type_ref: &str) -> Option<CliValueType> {
        let builtin = match type_ref {
            "String" | "string" | "Text" | "text" => Some(CliValueType::String),
            "Int" | "int" | "Integer" | "integer" | "Long" | "long" | "Short" | "short" => {
                Some(CliValueType::Integer)
            }
            "Float" | "float" | "Double" | "double" | "Number" | "number" | "Decimal"
            | "decimal" => Some(CliValueType::Float),
            "Bool" | "bool" | "Boolean" | "boolean" => Some(CliValueType::Bool),
            "Date" | "date" => Some(CliValueType::Date),
            "Uuid" | "UUID" | "uuid" => Some(CliValueType::Uuid),
            _ => None,
        };
        if builtin.is_some() {
            return builtin;
        }
        if let Some((name, values)) = self.lookup(
            |n| {
                self.enums
                    .get_key_value(n)
                    .map(|(k, v)| (k.clone(), v.clone()))
            },
            type_ref,
        ) {
            return Some(CliValueType::Enum { name, values });
        }
        self.entity(type_ref)
            .map(|entity| CliValueType::EntityId { entity })
    }

    /// Map a prompt's kind to its value type. `Select` without a typed set
    /// of choices reads a string.
    #[must_use]
    pub fn prompt_type(kind: &PromptKind) -> Option<CliValueType> {
        match kind {
            PromptKind::Text | PromptKind::Select => Some(CliValueType::String),
            PromptKind::Secret => Some(CliValueType::Secret),
            PromptKind::Number => Some(CliValueType::Float),
            PromptKind::Confirm => Some(CliValueType::Bool),
            PromptKind::MultiSelect => Some(CliValueType::StringList),
            PromptKind::Date => Some(CliValueType::Date),
            PromptKind::Custom(_) => None,
        }
    }
}
