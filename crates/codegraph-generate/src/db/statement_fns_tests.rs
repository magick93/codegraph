use super::*;

const QUERIES: &str = "\
--! get_timecard (id) : (id, label, created_at, updated_at)
--- Get a single timecard by ID.
SELECT \"id\", \"label\", \"created_at\", \"updated_at\"
FROM \"time\".\"timecard\"
WHERE \"id\" = :id
    AND \"deleted_at\" IS NULL;

--! get_timecard_including_deleted (id) : (id, label, created_at, updated_at)
--- Get a single timecard by ID.
SELECT \"id\", \"label\", \"created_at\", \"updated_at\"
FROM \"time\".\"timecard\"
WHERE \"id\" = :id;

";

#[test]
fn query_bodies_are_read_without_header_doc_or_terminator() {
    let body = query_body(QUERIES, "get_timecard").unwrap();
    assert!(body.starts_with("SELECT \"id\""), "{body}");
    assert!(body.ends_with("IS NULL"), "{body}");
    let all = query_body(QUERIES, "get_timecard_including_deleted").unwrap();
    assert!(all.ends_with("= :id"), "{all}");
    assert!(query_body(QUERIES, "get_missing").is_err());
}

#[test]
fn placeholders_bind_whole_names_only() {
    assert_eq!(bind("\"id\" = :id", "id", "p_id"), "\"id\" = p_id");
    assert_eq!(
        bind("= ANY(:parent_ids::uuid[])", "parent_ids", "(ARRAY[p_id])"),
        "= ANY((ARRAY[p_id])::uuid[])"
    );
    // A cast or a longer name is not the placeholder.
    assert_eq!(bind("x::id, :idx", "id", "p_id"), "x::id, :idx");
}

#[test]
fn row_structs_follow_cornucopia_naming() {
    assert_eq!(row_struct("get_timecard"), "GetTimecard");
    assert_eq!(
        row_struct("list_timecard_timecard_items_batch"),
        "ListTimecardTimecardItemsBatch"
    );
}

#[test]
fn statement_fn_migrations_are_recognised_by_version_and_marker() {
    assert!(is_statement_fn_migration(
        "9012345678901_statement_fns_time_timecard.sql"
    ));
    assert!(!is_statement_fn_migration("000500_time_timecard.sql"));
    assert!(!is_statement_fn_migration(
        "9012345678901_time_timecard.sql"
    ));
    assert!(!is_statement_fn_migration("statement_fns_time.sql"));
}

fn project(provider: crate::profile::PersistenceProvider, flag: bool) -> crate::ProjectConfig {
    let mut project = crate::ProjectConfig::default();
    project.database.persistence_provider = provider;
    project.codegen.db_statement_functions = flag;
    project
}

#[test]
fn both_providers_call_statement_functions_on_postgres_only() {
    use crate::profile::PersistenceProvider::{Cornucopia, SeaOrm};
    assert!(statement_fns_target(&project(SeaOrm, true)));
    assert!(statement_fns_target(&project(Cornucopia, true)));
    assert!(!statement_fns_target(&project(SeaOrm, false)));
    let mut sqlite = project(SeaOrm, true);
    sqlite.database.database_target = crate::db::dialect::DatabaseTarget::Sqlite;
    assert!(!statement_fns_target(&sqlite));
}

#[test]
fn only_a_flagged_seaorm_unit_is_lazy_and_awaited() {
    use crate::profile::PersistenceProvider::{Cornucopia, SeaOrm};
    let lazy = project(SeaOrm, true);
    assert!(lazy_seaorm_unit(&lazy));
    assert_eq!(
        unit_conn(&lazy, "tx", ConnError::Domain),
        "tx.conn().await?"
    );
    assert_eq!(
        unit_conn(&lazy, "unit", ConnError::App),
        "unit.conn().await.map_err(crate::error::AppError::from_db_error)?"
    );
    for eager in [project(SeaOrm, false), project(Cornucopia, true)] {
        assert!(!lazy_seaorm_unit(&eager));
        assert_eq!(unit_conn(&eager, "unit", ConnError::App), "unit.conn()");
    }
}
