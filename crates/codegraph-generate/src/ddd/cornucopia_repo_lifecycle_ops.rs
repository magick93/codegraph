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
        // cornucopia numbers parameters by FIRST OCCURRENCE in the body:
        // `SET "col" = :state WHERE "id" = :id` binds the state first.
        let binds = if with_state { "&state, &id" } else { "&id" };
        wln!(
            code,
            "        {qmod}::restore_{snake}().bind(tx, {binds}).await.map_err(db_err)?;"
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
        emit_adapter_propagation(tree, "hard", code);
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

/// The lifecycle's propagation steps (issue #1049 slice C) for `phase`
/// (`soft` / `hard`), run before the parent row moves. Nothing renders for
/// an empty plan.
pub(crate) fn emit_adapter_propagation(tree: &EntityTree, phase: &str, code: &mut CodeWriter) {
    use crate::lifecycle_propagation::{CONTAINED_RECORDS_ERROR, ContainedAction};
    let steps = if phase == "soft" {
        &tree.propagation.soft
    } else {
        &tree.propagation.hard
    };
    let snake = codegraph_naming::to_snake_case(&tree.entity_name);
    let qmod = qmod(tree);
    for (n, step) in steps.iter().enumerate() {
        let query = format!("{qmod}::propagate_{snake}_{phase}_{n}()");
        match step.action {
            ContainedAction::RefuseIfAny { .. } => {
                wln!(
                    code,
                    "        // Lifecycle `propagation Restrict` (issue #1049)."
                );
                wln!(
                    code,
                    "        if {query}.bind(tx, &id).one().await.map_err(db_err)? {{"
                );
                wln!(
                    code,
                    "            return Err({CONTAINED_RECORDS_ERROR:?}.into());"
                );
                wln!(code, "        }}");
            }
            _ => {
                wln!(code, "        // Lifecycle propagation (issue #1049).");
                wln!(
                    code,
                    "        {query}.bind(tx, &id).await.map_err(db_err)?;"
                );
            }
        }
    }
}
