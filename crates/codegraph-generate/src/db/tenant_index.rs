//! The tenant index behind the org-isolation policies (issue #1166).
//!
//! `rls.tera` filters every tenant table by `platform_organization_id`. A
//! read with no other selective predicate therefore needs an index that
//! starts with that column, or it scans every tenant's rows.
//!
//! Each index has its OWN migration file, one per table. The table and RLS
//! files are applied files, and a changed applied file is a hard boot-runner
//! error. The file is content-versioned
//! (`7{12 digits}_{schema}_{table}_tenant_index.sql`): its bytes depend only
//! on the table's name, so a later model change never renames an applied
//! migration. The name does not end like the table's own file, which tools find
//! by its `_{schema}_{table}.sql` ending. It sorts after every table file and is never renumbered
//! ([`is_tenant_index_migration`]).

use std::path::Path;

use crate::db::ddl::DdlContext;
use crate::traits::GeneratedFile;

/// The ending that names a tenant-index migration file.
const MIGRATION_SUFFIX: &str = "_tenant_index.sql";

const TENANT_COLUMN: &str = "platform_organization_id";

/// The tenant-index migration for one table with org-isolation policies, or
/// `None` when one of its indexes already starts with the tenant column (the
/// per-tenant unique index of a business id, issue #821).
#[must_use]
pub(crate) fn migration(output_dir: &Path, ctx: &DdlContext) -> Option<GeneratedFile> {
    let covered = ctx
        .indexes
        .iter()
        .any(|idx| idx.columns.first().is_some_and(|c| c == TENANT_COLUMN));
    if covered {
        return None;
    }
    let (schema, table) = (&ctx.schema_name, &ctx.table_name);
    let index = codegraph_naming::truncate_pg_identifier(&format!("idx_{table}_tenant"));
    let content = format!(
        "-- The org-isolation policies filter every read by tenant (issue #1166).\n\
         CREATE INDEX IF NOT EXISTS \"{index}\" ON \"{schema}\".\"{table}\" (\"{TENANT_COLUMN}\");\n"
    );
    let version = format!(
        "7{:012}",
        super::statement_fns::fnv1a(content.as_bytes()) % 1_000_000_000_000
    );
    Some(GeneratedFile {
        path: super::migrations_root(output_dir)
            .join(format!("{version}_{schema}_{table}{MIGRATION_SUFFIX}")),
        content,
    })
}

/// Whether a migration file name is a tenant-index file (content-versioned,
/// so the pipeline never renumbers it).
#[must_use]
pub fn is_tenant_index_migration(name: &str) -> bool {
    let Some((version, _)) = name.split_once('_') else {
        return false;
    };
    version.len() == 13
        && version.starts_with('7')
        && version.chars().all(|c| c.is_ascii_digit())
        && name.ends_with(MIGRATION_SUFFIX)
}
