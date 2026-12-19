//! The optimistic-locking column (issue #1091, Phase 2 slice 2).
//!
//! A versioned entity (`EntityLifecycle::optimistic_lock`) carries
//! `lock_version BIGINT NOT NULL DEFAULT 1`. The column is added by its OWN
//! migration file, never by the table file: an applied table file whose
//! bytes change is a hard boot-runner error, so an existing database gains the
//! column from a new file instead. The file is content-versioned
//! (`8{12 digits}_lock_version_{schema}_{table}.sql`), sorts after every
//! table file, and is never renumbered (`is_lock_version_migration`).

use std::path::Path;

use crate::lifecycle::LOCK_VERSION_COLUMN;
use crate::traits::GeneratedFile;

/// The marker that names a lock-version migration file.
const MIGRATION_MARKER: &str = "_lock_version_";

/// The `ADD COLUMN` migration for one versioned table. `sqlite` has no
/// `ADD COLUMN IF NOT EXISTS`; the file applies once (the boot runner tracks
/// it), so the plain form is enough there.
#[must_use]
pub fn migration(output_dir: &Path, schema: &str, table: &str, sqlite: bool) -> GeneratedFile {
    let content = if sqlite {
        format!(
            "-- Optimistic locking (issue #1091): every update bumps {LOCK_VERSION_COLUMN}.\n\
             ALTER TABLE \"{table}\" ADD COLUMN \"{LOCK_VERSION_COLUMN}\" INTEGER NOT NULL DEFAULT 1;\n"
        )
    } else {
        format!(
            "-- Optimistic locking (issue #1091): every update bumps {LOCK_VERSION_COLUMN}.\n\
             ALTER TABLE \"{schema}\".\"{table}\" ADD COLUMN IF NOT EXISTS \"{LOCK_VERSION_COLUMN}\" BIGINT NOT NULL DEFAULT 1;\n"
        )
    };
    let version = format!(
        "8{:012}",
        super::statement_fns::fnv1a(content.as_bytes()) % 1_000_000_000_000
    );
    GeneratedFile {
        path: super::migrations_root(output_dir)
            .join(format!("{version}{MIGRATION_MARKER}{schema}_{table}.sql")),
        content,
    }
}

/// The ONE bump statement both providers run before an update (issue
/// #1091): it increments `lock_version` on the LIVE row, takes its row lock,
/// and returns the version the row had before (`previous`). No row means no
/// live row. `table` is the qualified table as the caller spells it, `id`
/// the id placeholder (`$1` / `:id`), `live` the soft-delete predicate.
#[must_use]
pub fn bump_sql(table: &str, id: &str, live: Option<&str>) -> String {
    let mut sql = format!(
        "UPDATE {table} SET \"{LOCK_VERSION_COLUMN}\" = \"{LOCK_VERSION_COLUMN}\" + 1 WHERE \"id\" = {id}"
    );
    if let Some(live) = live {
        sql.push_str(" AND ");
        sql.push_str(live);
    }
    sql.push_str(&format!(
        " RETURNING \"{LOCK_VERSION_COLUMN}\" - 1 AS \"previous\""
    ));
    sql
}

/// The live row's version, read INTO the plpgsql variable `into` under a
/// row lock (`FOR UPDATE`): the update function compares it with
/// `If-Match` BEFORE anything is written.
#[must_use]
pub fn lock_sql(table: &str, id: &str, live: Option<&str>, into: &str) -> String {
    let mut sql =
        format!("SELECT \"{LOCK_VERSION_COLUMN}\" INTO {into} FROM {table} WHERE \"id\" = {id}");
    if let Some(live) = live {
        sql.push_str(" AND ");
        sql.push_str(live);
    }
    sql.push_str(" FOR UPDATE");
    sql
}

/// Whether a migration file name is a lock-version file (content-versioned,
/// so the pipeline never renumbers it).
#[must_use]
pub fn is_lock_version_migration(name: &str) -> bool {
    let Some((version, rest)) = name.split_once('_') else {
        return false;
    };
    version.len() == 13
        && version.starts_with('8')
        && version.chars().all(|c| c.is_ascii_digit())
        && format!("_{rest}").starts_with(MIGRATION_MARKER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_migration_adds_the_column_and_is_content_versioned() {
        let file = migration(Path::new("out"), "shop", "order", false);
        assert!(
            file.content.contains(
                "ALTER TABLE \"shop\".\"order\" ADD COLUMN IF NOT EXISTS \"lock_version\" BIGINT NOT NULL DEFAULT 1;"
            ),
            "{}",
            file.content
        );
        let name = file.path.file_name().unwrap().to_str().unwrap().to_string();
        assert!(is_lock_version_migration(&name), "{name}");
        assert!(name.ends_with("_lock_version_shop_order.sql"), "{name}");
        // Same table, same bytes, same name; another table, another name.
        let again = migration(Path::new("out"), "shop", "order", false);
        assert_eq!(again.path, file.path);
        let other = migration(Path::new("out"), "shop", "invoice", false);
        assert_ne!(other.path, file.path);
        assert!(!is_lock_version_migration("000501_shop_order.sql"));
        assert!(!is_lock_version_migration(
            "9000000000001_statement_fns_shop_order.sql"
        ));
        let sqlite = migration(Path::new("out"), "shop", "order", true);
        assert!(
            !sqlite.content.contains("IF NOT EXISTS"),
            "{}",
            sqlite.content
        );
    }
}
