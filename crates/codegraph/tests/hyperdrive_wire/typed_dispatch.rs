//! Pins for the generated typed dispatch (`typed.tera`, issue #964), included
//! verbatim and run against `fake_pg` with every `ParseComplete` left out.

#[allow(dead_code)]
mod typed {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../codegraph-generate/templates/scaffold/db_client/typed.tera"
    ));
}

use tokio_postgres::types::{ToSql, Type};

use super::fake_pg::{self, Behaviour, Omit, SeenLog};

/// Stand-in for the generated `cornucopia_queries::param_types::param_types`.
fn lookup(sql: &str) -> Option<&'static [Type]> {
    static ECHO: [Type; 1] = [Type::TEXT];
    static UPDATE: [Type; 1] = [Type::INT4];
    match sql {
        "SELECT $1::text AS echo" => Some(&ECHO),
        "UPDATE people SET n = $1" => Some(&UPDATE),
        _ => None,
    }
}

#[test]
fn sql_of_reads_strings_and_skips_statements() {
    let s: &str = "SELECT 1";
    assert_eq!(typed::sql_of(s), Some("SELECT 1"));
    let owned = String::from("SELECT 2");
    assert_eq!(typed::sql_of(&owned), Some("SELECT 2"));
    assert_eq!(typed::sql_of::<String>(&owned), Some("SELECT 2"));
}

#[tokio::test]
async fn sql_of_returns_none_for_a_prepared_statement() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    tokio::spawn(fake_pg::serve(
        server_io,
        Behaviour::omit(Omit::None),
        SeenLog::default(),
    ));
    let mut config = tokio_postgres::Config::new();
    config
        .user("t")
        .dbname("t")
        .ssl_mode(tokio_postgres::config::SslMode::Disable);
    let (client, conn) = config
        .connect_raw(client_io, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);
    let stmt = client.prepare("SELECT 42 AS answer").await.unwrap();
    assert_eq!(typed::sql_of(&stmt), None);
    assert!(
        typed::plan(&stmt, &[], lookup).is_none(),
        "a Statement always falls back"
    );
}

#[test]
fn typed_params_pairs_known_queries_only() {
    let text: &(dyn ToSql + Sync) = &"x";
    let n: &(dyn ToSql + Sync) = &1i32;

    let typed = typed::typed_params("SELECT $1::text AS echo", &[text], lookup).unwrap();
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].1, Type::TEXT);

    // No parameters: typed with none, whatever the SQL.
    assert_eq!(
        typed::typed_params("SELECT anything", &[], lookup)
            .unwrap()
            .len(),
        0
    );
    // Unknown SQL with parameters: fall back.
    assert!(typed::typed_params("SELECT unknown($1)", &[text], lookup).is_none());
    // Count mismatch: fall back rather than send a wrong Parse.
    assert!(typed::typed_params("SELECT $1::text AS echo", &[text, n], lookup).is_none());
}

#[test]
fn typed_raw_hands_items_back_on_fallback() {
    let typed = typed::typed_raw("UPDATE people SET n = $1", vec![5i32], lookup).unwrap();
    assert_eq!(typed, vec![(5i32, Type::INT4)]);
    assert_eq!(
        typed::typed_raw("SELECT 1", Vec::<i32>::new(), lookup).unwrap(),
        vec![]
    );
    assert_eq!(
        typed::typed_raw("SELECT nope($1)", vec![9i32], lookup).unwrap_err(),
        vec![9i32]
    );
    assert_eq!(
        typed::typed_raw("UPDATE people SET n = $1", vec![1i32, 2], lookup).unwrap_err(),
        vec![1, 2]
    );
}

#[tokio::test]
async fn planned_calls_run_without_parse_complete() {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let seen = SeenLog::default();
    tokio::spawn(fake_pg::serve(
        server_io,
        Behaviour::omit(Omit::All),
        seen.clone(),
    ));
    let mut config = tokio_postgres::Config::new();
    config
        .user("t")
        .dbname("t")
        .ssl_mode(tokio_postgres::config::SslMode::Disable);
    let (client, conn) = config
        .connect_raw(client_io, tokio_postgres::NoTls)
        .await
        .unwrap();
    tokio::spawn(conn);

    // What the generated GenericClient arms do for cornucopia's calls.
    let word: &(dyn ToSql + Sync) = &"typed";
    let (sql, params) =
        typed::plan("SELECT $1::text AS echo", &[word], lookup).expect("known query");
    let row = client.query_typed_one(sql, &params).await.unwrap();
    assert_eq!(row.get::<_, &str>(0), "typed");

    let n: &(dyn ToSql + Sync) = &4i32;
    let (sql, params) = typed::plan("UPDATE people SET n = $1", &[n], lookup).unwrap();
    assert_eq!(client.execute_typed(sql, &params).await.unwrap(), 3);

    let (sql, params) = typed::plan("SELECT 42 AS answer", &[], lookup).unwrap();
    assert_eq!(
        client.query_typed(sql, &params).await.unwrap()[0].get::<_, i32>(0),
        42
    );

    let typed = typed::typed_raw("SELECT $1::text AS echo", vec!["raw"], lookup).unwrap();
    let rows: Vec<_> = futures::TryStreamExt::try_collect(
        client
            .query_typed_raw("SELECT $1::text AS echo", typed)
            .await
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "raw");

    assert_eq!(
        seen.lock().unwrap().omitted,
        4,
        "every Parse went unanswered and every call still worked"
    );
}
