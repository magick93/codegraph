use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DetectionSource {
    ScalarRef, // Required scalar $ref to entity
    /// Parent has an array property with an `ItemsOf` edge to the entity, and
    /// the relationship lives in a column on the child: `contains X[]`, or
    /// `refers X[]` whose target declares the back-reference column. A
    /// `refers X[]` stored as a junction table is no candidate (issue #1046).
    ArrayItems,
    Manual, // Configured in domains.toml
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParentCandidate {
    pub child_title: String,
    pub parent_title: String,
    pub field_name: String,
    pub source: DetectionSource,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Extension {
    pub name: String,
}
