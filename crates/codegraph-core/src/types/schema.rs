use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::annotation::Annotation;

/// Value stored under the `source` key of `SchemaNode::custom_annotations`
/// (and mirrored onto `SchemaClassificationData::source`) for schemas whose
/// entity/value-object nature is author-declared in a `.mox` domain source
/// rather than inferred by the auto-classifier (issue #229).
pub const MOX_SOURCE: &str = "mox";

/// `custom_annotations` key carrying a mox class's DECLARED kind when it is
/// not an ordinary class (issue #668). Today the one value is
/// [`MOX_CLASS_KIND_REGISTER`]: the class is a `register` declaration and
/// belongs to the reference-data (codelist/seed-table) plane, not the entity
/// plane — generation ordering skips it so no entity/CRUD surface is emitted.
pub const MOX_CLASS_KIND: &str = "mox_class_kind";

/// Value of [`MOX_CLASS_KIND`] for a `register` class (pherolang
/// `ClassKind::Register`, wire-contract rule 16).
pub const MOX_CLASS_KIND_REGISTER: &str = "register";

/// `custom_annotations` key of a schema's summary: the first sentence of its
/// description, stored only when [`SchemaNode::description`] (one source
/// line, also the SQL column comments of applied migrations) cuts it short.
pub const SCHEMA_SUMMARY: &str = "summary";

/// `custom_annotations` key of the fields' summaries: field name to first
/// sentence, for the descriptions [`crate::types::PropertyNode::description`]
/// (one source line, like the schema's) cuts short.
pub const FIELD_SUMMARIES: &str = "field_summaries";

/// Per-definition visibility (issue #279, the Morphir access flag).
/// `None` = undeclared (unchanged behavior — generation treats the
/// definition exactly as before).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemaNode {
    pub schema_id: String,
    pub title: String,
    pub description: Option<String>,
    pub schema_type: String,
    pub classification: String,
    pub domain: Option<String>,
    /// Namespace FQN this schema lives in (issue #267). `None` for
    /// namespace-less schemas (back-compat: the JSON-schema and mox
    /// producers do not set it yet — #268 connects them).
    #[serde(default)]
    pub namespace: Option<String>,
    pub rel_path: String,
    /// The type's own name, PascalCase, the configured type suffix
    /// stripped (issue #1010, M3c). Targets realise their names from it.
    /// Payloads written before M3c carry it as `rust_type_name`.
    #[serde(alias = "rust_type_name")]
    pub name: String,
    /// A table name the model declares explicitly (mox `table "…"`); the
    /// Postgres realisation otherwise derives it from [`SchemaNode::name`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table_name: Option<String>,
    /// URL path segment for REST API routing.
    /// DEPRECATED: prefer using ApiResourceNode.path_segment from the API model instead.
    /// This field remains for backward compatibility during the transition.
    pub api_path_segment: String,
    pub parent_schema: Option<String>,
    /// Whether this schema is a domain entity.
    /// NOTE: This is a domain concept (not an API concept). Whether an entity is
    /// exposed via REST/gRPC/CLI is determined by the API model layer (ApiResourceNode).
    pub is_entity: bool,
    pub is_codelist: bool,
    pub is_primitive_wrapper: bool,
    pub has_all_of: bool,
    pub has_one_of: bool,
    pub has_any_of: bool,
    pub has_definitions: bool,
    /// Custom top-level JSON Schema annotations (`x-*` keys) preserved from the
    /// raw schema file. Used by generators for per-schema opt-ins.
    #[serde(default)]
    pub custom_annotations: HashMap<String, serde_json::Value>,
    /// Per-definition access flag (issue #279): `Public` or `Private` when
    /// declared, `None` otherwise. Serde-defaulted; consumers are
    /// feature-gated so `None` keeps output byte-identical.
    #[serde(default)]
    pub access: Option<Access>,
    /// Structured annotations (issue #279) beside the legacy
    /// `custom_annotations` map. `None`/empty = unchanged behavior.
    #[serde(default)]
    pub annotations: Option<Vec<Annotation>>,
}

impl SchemaNode {
    fn name_tokens(&self) -> codegraph_targets::NameTokens {
        codegraph_targets::NameTokens::from_identifier(&self.name)
    }

    /// The Rust type name, realised from [`SchemaNode::name`].
    pub fn rust_type_name(&self) -> String {
        use codegraph_targets::TargetRealization;
        codegraph_targets::Rust.name(&self.name_tokens(), codegraph_targets::NameKind::Type)
    }

    /// The Postgres table name: the declared [`SchemaNode::table_name`], or
    /// realised from [`SchemaNode::name`].
    pub fn pg_table_name(&self) -> String {
        use codegraph_targets::TargetRealization;
        self.table_name.clone().unwrap_or_else(|| {
            codegraph_targets::Postgres
                .name(&self.name_tokens(), codegraph_targets::NameKind::Table)
        })
    }

    /// Restore the declared table name from a stored table name: kept only
    /// when it differs from the realised one.
    pub fn with_stored_table_name(mut self, stored: String) -> Self {
        self.table_name = None;
        if !stored.is_empty() && stored != self.pg_table_name() {
            self.table_name = Some(stored);
        }
        self
    }

    /// What the schema is, in one sentence: the text people read in help.
    /// `None` when the model does not describe it.
    pub fn summary(&self) -> Option<String> {
        match self.custom_annotations.get(SCHEMA_SUMMARY) {
            Some(serde_json::Value::String(summary)) => Some(summary.clone()),
            _ => codegraph_naming::first_sentence(self.description.as_deref()?),
        }
    }

    /// Record the summary of `authored`, the description as the model writes
    /// it (see [`SCHEMA_SUMMARY`]).
    pub fn with_summary_of(mut self, authored: Option<&str>) -> Self {
        let summary = authored.and_then(codegraph_naming::first_sentence);
        if let Some(summary) = summary.filter(|s| Some(s) != self.summary().as_ref()) {
            self.custom_annotations.insert(
                SCHEMA_SUMMARY.to_string(),
                serde_json::Value::String(summary),
            );
        }
        self
    }

    /// What a field of this schema is, in one sentence. `None` when the model
    /// does not describe it.
    pub fn field_summary(&self, field: &crate::types::PropertyNode) -> Option<String> {
        self.custom_annotations
            .get(FIELD_SUMMARIES)
            .and_then(|fields| fields.get(&field.name)?.as_str())
            .map(str::to_string)
            .or_else(|| codegraph_naming::first_sentence(field.description.as_deref()?))
    }

    /// Record the summaries of `fields`, each `(name, description as the
    /// model writes it)`, inherited ones included; the first of a name counts
    /// (see [`FIELD_SUMMARIES`]).
    pub fn with_field_summaries<'a>(
        mut self,
        fields: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    ) -> Self {
        let mut seen = std::collections::HashSet::new();
        let mut summaries = serde_json::Map::new();
        for (name, authored) in fields {
            let Some(authored) = authored.filter(|_| seen.insert(name)) else {
                continue;
            };
            let kept = codegraph_naming::first_sentence(authored.lines().next().unwrap_or(""));
            let summary = codegraph_naming::first_sentence(authored);
            if let Some(summary) = summary.filter(|s| Some(s) != kept.as_ref()) {
                summaries.insert(name.to_string(), serde_json::Value::String(summary));
            }
        }
        if !summaries.is_empty() {
            self.custom_annotations.insert(
                FIELD_SUMMARIES.to_string(),
                serde_json::Value::Object(summaries),
            );
        }
        self
    }

    /// `true` for a mox `register` class bridged onto the reference-data
    /// (codelist/seed-table) plane (issue #668). Register schemas carry the
    /// [`MOX_CLASS_KIND`] marker; generation ordering skips them so no
    /// entity module, table or CRUD surface is emitted for the register.
    pub fn is_register_class(&self) -> bool {
        self.custom_annotations
            .get(MOX_CLASS_KIND)
            .and_then(|value| value.as_str())
            == Some(MOX_CLASS_KIND_REGISTER)
    }

    /// The storage table this schema DERIVES from its title (the
    /// `type_suffix`-stripped, snake_cased title). A `pg_table_name` that
    /// differs from it was DECLARED (`class X table "…"`, issue #668).
    pub fn derived_table_name(&self, type_suffix: &str) -> String {
        codegraph_naming::to_snake_case(&codegraph_naming::strip_suffix(&self.title, type_suffix))
    }

    /// `true` when the model DECLARED this schema's table name, i.e.
    /// `pg_table_name` is not the title-derived default (issue #668).
    pub fn declares_table_name(&self, type_suffix: &str) -> bool {
        !self.pg_table_name().is_empty()
            && self.pg_table_name() != self.derived_table_name(type_suffix)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemaClassificationData {
    pub title: String,
    pub domain: Option<String>,
    /// Namespace FQN, mirroring [`SchemaNode::namespace`] (issue #267).
    #[serde(default)]
    pub namespace: Option<String>,
    pub rel_path: String,
    pub schema_type: String,
    pub is_codelist: bool,
    pub is_primitive_wrapper: bool,
    pub has_all_of: bool,
    pub composes_noun_type: bool,
    pub field_count: usize,
    pub required_field_count: usize,
    pub ref_count: usize,
    pub in_degree: usize,
    pub is_enum: bool,
    pub is_string_type: bool,
    /// Whether the source schema is already flagged as an entity. Populated
    /// from `SchemaNode::is_entity` by the graph queriers; defaults to false
    /// for hand-constructed test data.
    #[serde(default)]
    pub is_entity: bool,
    /// Ingestion provenance, e.g. [`MOX_SOURCE`] for schemas authored in a
    /// `.mox` domain source. `None` for JSON-Schema-ingested schemas.
    #[serde(default)]
    pub source: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_schema() -> SchemaNode {
        SchemaNode {
            schema_id: "recruiting/candidate_type.json".into(),
            title: "CandidateType".into(),
            description: None,
            schema_type: "object".into(),
            classification: "entity".into(),
            domain: Some("recruiting".into()),
            namespace: None,
            rel_path: "recruiting/candidate_type.json".into(),
            name: "CandidateType".into(),
            table_name: Some("candidate".into()),
            api_path_segment: "candidates".into(),
            parent_schema: None,
            is_entity: true,
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
            access: None,
            annotations: None,
        }
    }

    #[test]
    fn schema_node_defaults_for_non_entity() {
        let s = SchemaNode {
            schema_id: "common/some_type.json".into(),
            title: "SomeType".into(),
            description: None,
            schema_type: "object".into(),
            classification: String::new(),
            domain: None,
            namespace: None,
            rel_path: "common/some_type.json".into(),
            name: String::new(),
            table_name: Some(String::new()),
            api_path_segment: String::new(),
            parent_schema: None,
            is_entity: false,
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
            access: None,
            annotations: None,
        };
        assert!(!s.is_entity);
        assert!(!s.is_codelist);
        assert!(s.api_path_segment.is_empty());
        assert!(s.domain.is_none());
    }

    #[test]
    fn schema_node_api_path_segment_independent_of_title() {
        let s = SchemaNode {
            api_path_segment: "people".into(),
            title: "PersonType".into(),
            ..base_schema()
        };
        assert_eq!(s.api_path_segment, "people");
        assert_eq!(s.title, "PersonType");
    }

    #[test]
    fn schema_node_is_codelist_independent_of_is_entity() {
        let s = SchemaNode {
            is_entity: false,
            is_codelist: true,
            classification: "codelist".into(),
            ..base_schema()
        };
        assert!(!s.is_entity);
        assert!(s.is_codelist);
    }

    #[test]
    fn schema_node_serde_roundtrip() {
        let s = SchemaNode {
            description: Some("A candidate for a job position".into()),
            parent_schema: Some("recruiting/super_type.json".into()),
            has_all_of: true,
            ..base_schema()
        };
        let json = serde_json::to_string(&s).unwrap();
        let s2: SchemaNode = serde_json::from_str(&json).unwrap();
        assert_eq!(s, s2);
    }

    #[test]
    fn schema_classification_data_serde_roundtrip() {
        let d = SchemaClassificationData {
            title: "CandidateType".into(),
            domain: Some("recruiting".into()),
            namespace: None,
            rel_path: "recruiting/candidate_type.json".into(),
            schema_type: "object".into(),
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: true,
            composes_noun_type: true,
            field_count: 12,
            required_field_count: 4,
            ref_count: 3,
            in_degree: 1,
            is_enum: false,
            is_string_type: false,
            is_entity: true,
            source: None,
        };
        let json = serde_json::to_string(&d).unwrap();
        let d2: SchemaClassificationData = serde_json::from_str(&json).unwrap();
        assert_eq!(d, d2);
    }

    #[test]
    fn schema_classification_data_source_defaults_for_older_artifacts() {
        // Wire compat: payloads written before `is_entity`/`source` existed
        // (no `source` key on the node either) deserialize unchanged.
        let d: SchemaClassificationData =
            serde_json::from_str(r#"{"title":"T","rel_path":"t.json","schema_type":"object","is_codelist":false,"is_primitive_wrapper":false,"has_all_of":false,"composes_noun_type":false,"field_count":0,"required_field_count":0,"ref_count":0,"in_degree":0,"is_enum":false,"is_string_type":false}"#)
                .unwrap();
        assert!(!d.is_entity);
        assert_eq!(d.source, None);
    }

    #[test]
    fn schema_node_namespace_defaults_for_older_artifacts() {
        // Wire compat (issue #267): payloads written before `namespace`
        // existed deserialize with namespace = None.
        let s: SchemaNode = serde_json::from_str(
            r#"{"schema_id":"a/b.json","title":"T","schema_type":"object",
                "classification":"entity","rel_path":"a/b.json","pg_type":"JSONB",
                "rust_type":"t","sea_orm_type":"t","rust_type_name":"T",
                "pg_table_name":"t","api_path_segment":"t","is_entity":true,
                "is_codelist":false,"is_primitive_wrapper":false,"has_all_of":false,
                "has_one_of":false,"has_any_of":false,"has_definitions":false,
                "custom_annotations":{}}"#,
        )
        .unwrap();
        assert_eq!(s.namespace, None);
        let d: SchemaClassificationData =
            serde_json::from_str(r#"{"title":"T","rel_path":"t.json","schema_type":"object","is_codelist":false,"is_primitive_wrapper":false,"has_all_of":false,"composes_noun_type":false,"field_count":0,"required_field_count":0,"ref_count":0,"in_degree":0,"is_enum":false,"is_string_type":false}"#)
                .unwrap();
        assert_eq!(d.namespace, None);
    }
}
