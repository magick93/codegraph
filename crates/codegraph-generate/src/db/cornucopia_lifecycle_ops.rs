//! Cornucopia SQL for restore and purge (issue #1049 slice B). The adapter
//! half is `ddd/cornucopia_repo_lifecycle_ops.rs`; the method set is
//! [`EntityTree::lifecycle_ops`], shared with the trait and the SeaORM impl.

use crate::ddd::repository_emitter::EntityTree;

/// Restore/purge (issue #1049 slice B): a `lifecycle_state_{e}` probe
/// (`deleted` for a row the session can see, no row otherwise) so the
/// adapter tells 404 from 409, then the restoring UPDATE / the purging
/// DELETE, each limited to soft-deleted rows.
pub(crate) fn write_lifecycle_ops_queries(
    sql: &mut String,
    table: &str,
    entity_name: &str,
    tree: &EntityTree,
) {
    let Some(sd) = tree.soft_delete() else {
        return;
    };
    if tree.lifecycle_ops.is_empty() {
        return;
    }
    let col = format!("\"{}\"", sd.column);
    let deleted = sd.sql_deleted(&col);
    sql.push_str(&format!(
        "--! lifecycle_state_{entity_name} (id) : (deleted)\n\
         --- Whether a {entity_name} is soft-deleted (no row: unknown or hidden).\n\
         SELECT ({deleted}) AS deleted\n\
         FROM {table}\n\
         WHERE \"id\" = :id;\n\n"
    ));
    if tree.lifecycle_ops.restore.is_some() {
        let params = if sd.restore_takes_state() {
            "id, state"
        } else {
            "id"
        };
        sql.push_str(&format!(
            "--! restore_{entity_name} ({params})\n\
             --- Restore a soft-deleted {entity_name}.\n\
             UPDATE {table}\n\
             SET {}\n\
             WHERE \"id\" = :id\n  AND {deleted};\n\n",
            sd.sql_restore(&col, ":state"),
        ));
    }
    if tree.lifecycle_ops.purge.is_some() {
        sql.push_str(&format!(
            "--! purge_{entity_name} (id)\n\
             --- Hard-delete a soft-deleted {entity_name}.\n\
             DELETE FROM {table}\n\
             WHERE \"id\" = :id\n  AND {deleted};\n\n"
        ));
    }
}

/// The lifecycle's propagation steps (issue #1049 slice C) as named queries:
/// `propagate_{e}_soft_{n}` / `propagate_{e}_hard_{n}`, keyed by the parent
/// id. A `Restrict` step returns `found`; the adapter refuses when true.
pub(crate) fn write_propagation_queries(sql: &mut String, entity_name: &str, tree: &EntityTree) {
    use crate::lifecycle_propagation::ContainedAction;
    for (phase, steps) in [
        ("soft", &tree.propagation.soft),
        ("hard", &tree.propagation.hard),
    ] {
        for (n, step) in steps.iter().enumerate() {
            let returns = match step.action {
                ContainedAction::RefuseIfAny { .. } => " : (found)",
                _ => "",
            };
            sql.push_str(&format!(
                "--! propagate_{entity_name}_{phase}_{n} (id){returns}\n\
                 --- Lifecycle propagation over a contained table (issue #1049).\n\
                 {};\n\n",
                step.sql(":id")
            ));
        }
    }
}
