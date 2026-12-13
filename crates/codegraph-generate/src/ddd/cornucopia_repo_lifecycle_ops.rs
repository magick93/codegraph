//! Restore and purge on the cornucopia repository adapter (issue #1049
//! slice B) — the twin of `repository_emitter::lifecycle_ops`. The SQL is
//! `db::cornucopia_lifecycle_ops`; the method set is
//! [`EntityTree::lifecycle_ops`]. The `lifecycle_state_{e}` probe tells an
//! unknown (or RLS-hidden) row ("not found") from a live one ("Entity is
//! not deleted") before the write.

use crate::code_writer::{CodeWriter, wln};
use crate::ddd::repository_emitter::EntityTree;

use super::cornucopia_repo::qmod;

pub(crate) fn emit_adapter_lifecycle_ops(tree: &EntityTree, code: &mut CodeWriter) {
    let Some(marker) = tree.soft_delete() else {
        return;
    };
    let snake = codegraph_naming::to_snake_case(&tree.entity_name);
    let qmod = qmod(tree);
    let with_state = marker.restore_takes_state();
    if tree.lifecycle_ops.restore.is_some() {
        wln!(code);
        wln!(code, "    async fn restore(");
        wln!(code, "        &self,");
        wln!(code, "        tx: &C,");
        wln!(code, "        id: Uuid,");
        if with_state {
            wln!(code, "        state: String,");
        }
        emit_probe(&qmod, &snake, code);
        let state_bind = if with_state { ", &state" } else { "" };
        wln!(
            code,
            "        {qmod}::restore_{snake}().bind(tx, &id{state_bind}).await.map_err(db_err)?;"
        );
        wln!(code, "        Ok(())");
        wln!(code, "    }}");
    }
    if tree.lifecycle_ops.purge.is_some() {
        wln!(code);
        wln!(code, "    async fn purge(");
        wln!(code, "        &self,");
        wln!(code, "        tx: &C,");
        wln!(code, "        id: Uuid,");
        emit_probe(&qmod, &snake, code);
        wln!(
            code,
            "        {qmod}::purge_{snake}().bind(tx, &id).await.map_err(db_err)?;"
        );
        wln!(code, "        Ok(())");
        wln!(code, "    }}");
    }
}

/// The signature tail plus the probe: refuse an unknown or live row.
fn emit_probe(qmod: &str, snake: &str, code: &mut CodeWriter) {
    wln!(
        code,
        "    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {{"
    );
    wln!(
        code,
        "        match {qmod}::lifecycle_state_{snake}().bind(tx, &id).opt().await.map_err(db_err)? {{"
    );
    wln!(
        code,
        "            None => return Err(\"not found\".into()),"
    );
    wln!(
        code,
        "            Some(false) => return Err(\"Entity is not deleted\".into()),"
    );
    wln!(code, "            Some(true) => {{}}");
    wln!(code, "        }}");
}
