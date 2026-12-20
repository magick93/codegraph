//! Contained-collection inserts on the cornucopia repository adapter (issue
//! #1109) — the twin of `repository_emitter::child::emit_contained_add_fns`.

use crate::code_writer::{CodeWriter, wln};
use crate::ddd::repository_emitter::EntityTree;

/// The contained-collection inserts (issue #1109): one row (and its nested
/// rows) through the same `insert_{e}_{child}` queries the create runs.
pub(super) fn emit_adapter_contained_adds(
    tree: &EntityTree,
    domain_types_crate: &str,
    code: &mut CodeWriter,
) {
    for add in &tree.contained_adds {
        let Some(child) = tree
            .child_tables
            .iter()
            .find(|c| c.field_name == add.field && !c.is_back_ref)
        else {
            continue;
        };
        let request = add.request_type(domain_types_crate, &tree.schema_name, &tree.module_name);
        wln!(code);
        wln!(
            code,
            "    /// Insert one `{}` row under `parent_id` (issue #1109).",
            add.field
        );
        wln!(code, "    async fn {}(", add.method);
        wln!(code, "        &self,");
        wln!(code, "        tx: &C,");
        wln!(code, "        parent_id: Uuid,");
        wln!(code, "        item: &{request},");
        wln!(
            code,
            "    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
        );
        super::cornucopia_repo::emit_child_insert_one(
            code,
            tree,
            child,
            "item",
            "parent_id",
            "child_id",
            2,
        );
        wln!(code, "        Ok(())");
        wln!(code, "    }}");
    }
}
