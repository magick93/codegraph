//! The sole-identity column (issues #522 + #821).
//!
//! A class with exactly ONE `id` feature keeps that feature as its own
//! column (datatype forced to `UUID` at ingest). The generated surrogate
//! `id UUID` stays the primary key and the target of every FK; the feature
//! is a business identity, so the DDL makes it UNIQUE (per tenant on
//! tenant-scoped tables). Multiple `id` features are a composite natural
//! key and get no constraint.
//!
//! This is the ONE derivation of "which column is the sole identity": the
//! DDL index and the run-path `sole_identity_fk_collision` WARN both read
//! it, so they cannot disagree about the column.

use codegraph_core::types::PropertyNode;
use codegraph_naming::to_snake_case;

/// The column of a class's sole `id` feature, or `None` when the class has
/// zero or several `id` features, or when the feature IS the surrogate `id`
/// column (already unique as the primary key).
pub fn sole_identity_column(props: &[PropertyNode]) -> Option<String> {
    let mut ids = props.iter().filter(|p| p.is_id);
    let sole = ids.next()?;
    if ids.next().is_some() {
        return None;
    }
    let column = if sole.pg_column_name.is_empty() {
        to_snake_case(&sole.name)
    } else {
        sole.pg_column_name.clone()
    };
    (column != "id").then_some(column)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prop(name: &str, column: &str, is_id: bool) -> PropertyNode {
        PropertyNode {
            name: name.into(),
            prop_type: "string".into(),
            description: None,
            format: None,
            is_required: true,
            is_nullable: false,
            is_id,
            type_expr: None,
            logical_type: None,
            stores_key: false,
            is_array: false,
            min_items: None,
            max_items: None,
            pattern: None,
            min_length: None,
            max_length: None,
            minimum: None,
            maximum: None,
            pg_column_name: column.into(),
            pg_column_type: "UUID".into(),
            rust_field_name: name.into(),
            rust_field_type: "uuid::Uuid".into(),
            sea_orm_type: "Uuid".into(),
            render_strategy: "scalar".into(),
            ref_target: None,
            classification: None,
            projection: None,
            classification_kind: None,
            ui_override_detail: None,
            ui_override_list_cell: None,
            ui_override_form: None,
            ui_override_inline: None,
            collection: Default::default(),
        }
    }

    #[test]
    fn no_id_feature_has_no_identity_column() {
        assert_eq!(sole_identity_column(&[prop("title", "title", false)]), None);
    }

    #[test]
    fn one_id_feature_is_the_identity_column() {
        let props = [prop("title", "title", false), prop("workerId", "", true)];
        assert_eq!(sole_identity_column(&props).as_deref(), Some("worker_id"));
    }

    #[test]
    fn the_declared_column_name_wins_over_the_feature_name() {
        let props = [prop("workerId", "worker_number", true)];
        assert_eq!(
            sole_identity_column(&props).as_deref(),
            Some("worker_number")
        );
    }

    #[test]
    fn composite_keys_have_no_sole_identity_column() {
        let props = [prop("a", "a", true), prop("b", "b", true)];
        assert_eq!(sole_identity_column(&props), None);
    }

    #[test]
    fn a_feature_named_id_is_the_primary_key_already() {
        assert_eq!(sole_identity_column(&[prop("id", "", true)]), None);
    }
}
