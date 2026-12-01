//! Append-only lineage on the SeaORM repository impl (issue #284 slice B
//! part 2): `create_successor`, `successors_of`, and — when the entity has
//! a root scope column — `latest_for_root` / `as_of`. The method set comes
//! from [`EntityTree::lineage`], the derivation the trait reads too.
//! Semantics: [`crate::lineage`].

use crate::code_writer::{CodeWriter, wln};

use super::crud::CrudAction;
use super::finders::emit_rows_result;
use super::{EntityTree, Lineage, LineageRoot, RepositoryImplEmitter};

impl RepositoryImplEmitter {
    pub(crate) fn emit_lineage_fns(&self, tree: &EntityTree, code: &mut CodeWriter) {
        let Some(Lineage { root }) = tree.lineage() else {
            return;
        };
        // The successor insert is the create body with the lineage pointer;
        // it rides the CRUD dispatcher like every other method.
        self.emit_crud_operations(tree, code, &[CrudAction::CreateSuccessor]);
        emit_successors_of(tree, code);
        if let Some(root) = root {
            emit_root_read(tree, &root, false, code);
            emit_root_read(tree, &root, true, code);
        }
    }
}

fn column(tree: &EntityTree, variant: &str) -> String {
    format!("crate::entity::{}::Column::{variant}", tree.entity_module)
}

fn emit_signature_tail(tree: &EntityTree, many: bool, code: &mut CodeWriter) {
    let ret = if many {
        format!("Vec<{}Response>", tree.entity_name)
    } else {
        format!("Option<{}Response>", tree.entity_name)
    };
    wln!(
        code,
        "    ) -> Result<{ret}, Box<dyn std::error::Error + Send + Sync>> {{"
    );
}

fn emit_instrument(tree: &EntityTree, operation: &str, code: &mut CodeWriter) {
    wln!(
        code,
        "    #[tracing::instrument(skip(self, db), fields(db.operation = \"{operation}\", db.table = \"{}.{}\"))]",
        tree.schema_name,
        tree.table_name
    );
}

/// `successors_of(predecessor_id)`: every snapshot that supersedes the
/// given row (more than one on a fan-out), oldest first.
fn emit_successors_of(tree: &EntityTree, code: &mut CodeWriter) {
    wln!(code);
    wln!(
        code,
        "    /// Snapshots superseding `predecessor_id`, oldest first (append-only lineage)."
    );
    emit_instrument(tree, "lineage_successors", code);
    wln!(code, "    async fn successors_of(");
    wln!(code, "        &self,");
    wln!(code, "        db: &DatabaseTransaction,");
    wln!(code, "        predecessor_id: Uuid,");
    emit_signature_tail(tree, true, code);
    wln!(
        code,
        "        let query = crate::entity::{}::Entity::find()",
        tree.entity_module
    );
    wln!(
        code,
        "            .filter({}.eq(predecessor_id))",
        column(tree, "PredecessorId")
    );
    wln!(
        code,
        "            .order_by_asc({})",
        column(tree, "CreatedAt")
    );
    wln!(code, "            .order_by_asc({});", column(tree, "Id"));
    emit_rows_result(tree, true, None, code);
}

/// `latest_for_root(root)` / `as_of(root, at)`: the newest snapshot within
/// the root scope (optionally created at or before `at`); identity breaks
/// `created_at` ties so the answer is deterministic.
fn emit_root_read(tree: &EntityTree, root: &LineageRoot, as_of: bool, code: &mut CodeWriter) {
    let param = &root.field_name;
    wln!(code);
    if as_of {
        wln!(
            code,
            "    /// The newest snapshot for `{param}` created at or before `as_of` (append-only lineage)."
        );
        emit_instrument(tree, "lineage_as_of", code);
        wln!(code, "    async fn as_of(");
    } else {
        wln!(
            code,
            "    /// The newest snapshot for `{param}` (append-only lineage)."
        );
        emit_instrument(tree, "lineage_latest", code);
        wln!(code, "    async fn latest_for_root(");
    }
    wln!(code, "        &self,");
    wln!(code, "        db: &DatabaseTransaction,");
    wln!(code, "        {param}: Uuid,");
    if as_of {
        wln!(code, "        as_of: chrono::DateTime<chrono::Utc>,");
    }
    emit_signature_tail(tree, false, code);
    wln!(
        code,
        "        let query = crate::entity::{}::Entity::find()",
        tree.entity_module
    );
    wln!(
        code,
        "            .filter({}.eq({param}))",
        column(tree, &root.variant)
    );
    if as_of {
        wln!(
            code,
            "            .filter({}.lte(as_of))",
            column(tree, "CreatedAt")
        );
    }
    wln!(
        code,
        "            .order_by_desc({})",
        column(tree, "CreatedAt")
    );
    wln!(code, "            .order_by_desc({});", column(tree, "Id"));
    emit_rows_result(tree, false, None, code);
}
