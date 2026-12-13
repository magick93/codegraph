//! Restore and purge on the SeaORM repository impl (issue #1049 slice B).
//! The method set is [`EntityTree::lifecycle_ops`] — the set the trait
//! declares too. Both load the row with no marker filter, answer "not
//! found" for an unknown row (RLS hides another org's rows) and "Entity is
//! not deleted" for a live one, then clear the marker (restore) or delete
//! the row (purge; child tables cascade by FK).

use crate::code_writer::{CodeWriter, wln};

use super::helpers::emit_instrument;
use super::{EntityTree, RepositoryImplEmitter};

impl RepositoryImplEmitter {
    pub(crate) fn emit_lifecycle_ops_fns(&self, tree: &EntityTree, code: &mut CodeWriter) {
        let Some(marker) = tree.soft_delete() else {
            return;
        };
        let rust_type = tree.marker_rust_type(&marker);
        if tree.lifecycle_ops.restore.is_some() {
            wln!(code);
            emit_instrument(code, tree, "restore", "tx");
            wln!(code, "    async fn restore(");
            wln!(code, "        &self,");
            wln!(code, "        tx: &DatabaseTransaction,");
            wln!(code, "        id: Uuid,");
            if marker.restore_takes_state() {
                wln!(code, "        state: String,");
            }
            emit_load_deleted(tree, &marker, &rust_type, code);
            wln!(
                code,
                "        let mut active: crate::entity::{}::ActiveModel = model.into();",
                tree.entity_module
            );
            wln!(
                code,
                "        {}",
                marker.seaorm_restore(&rust_type, "state")
            );
            wln!(code, "        active.update(tx).await?;");
            wln!(code, "        Ok(())");
            wln!(code, "    }}");
        }
        if tree.lifecycle_ops.purge.is_some() {
            wln!(code);
            emit_instrument(code, tree, "purge", "tx");
            wln!(code, "    async fn purge(");
            wln!(code, "        &self,");
            wln!(code, "        tx: &DatabaseTransaction,");
            wln!(code, "        id: Uuid,");
            emit_load_deleted(tree, &marker, &rust_type, code);
            wln!(code, "        let _ = model;");
            wln!(
                code,
                "        crate::entity::{}::Entity::delete_by_id(id)",
                tree.entity_module
            );
            wln!(code, "            .exec(tx)");
            wln!(code, "            .await?;");
            wln!(code, "        Ok(())");
            wln!(code, "    }}");
        }
    }
}

/// The signature tail plus the load: `model` is the row, refused when it
/// is unknown or live.
fn emit_load_deleted(
    tree: &EntityTree,
    marker: &crate::lifecycle::SoftDeleteMarker,
    rust_type: &str,
    code: &mut CodeWriter,
) {
    wln!(
        code,
        "    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        let model = crate::entity::{}::Entity::find_by_id(id)",
        tree.entity_module
    );
    wln!(code, "            .one(tx)");
    wln!(code, "            .await?");
    wln!(
        code,
        "            .ok_or_else(|| Box::<dyn std::error::Error + Send + Sync>::from(\"not found\"))?;"
    );
    wln!(
        code,
        "        if !({}) {{",
        marker.seaorm_is_deleted("model", rust_type)
    );
    wln!(
        code,
        "            return Err(Box::<dyn std::error::Error + Send + Sync>::from(\"Entity is not deleted\"));"
    );
    wln!(code, "        }}");
}
