//! Hyperdrive wire protocol pins (issue #964, with #958 and #960).
//!
//! Hyperdrive sometimes answers `Parse` without `ParseComplete`; tokio-postgres's
//! named `prepare` then fails with `unexpected message from server`. These
//! tests run real tokio-postgres against `fake_pg`, a fake backend that can
//! leave the message out, and pin:
//!
//! - the bug itself, on a plain connection;
//! - that the unnamed typed protocol (`query_typed*`, `execute_typed`), which
//!   the generated `db_client.rs` now uses, works without `ParseComplete`;
//! - that the generated `PgWireStream` (the `pg_wire.tera` template, included
//!   here verbatim) inserts the missing message, so named prepares and the
//!   type lookup for a custom result column work too, and that it still drops
//!   statement `Close` messages (#958);
//! - the generated typed dispatch (`typed.tera`, also included verbatim);
//! - the parameter-type writer of the generated cornucopia build script.
//!
//! No database needed: everything runs over in-memory duplex pipes.

#[path = "hyperdrive_wire/fake_pg.rs"]
mod fake_pg;

#[allow(dead_code)]
mod pg_wire {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../codegraph-generate/templates/scaffold/db_client/pg_wire.tera"
    ));
}

#[path = "hyperdrive_wire/typed_dispatch.rs"]
mod typed_dispatch;

#[path = "hyperdrive_wire/param_types_gen.rs"]
mod param_types_gen;

use std::sync::{Arc, Mutex};

use fake_pg::{Behaviour, MOOD_OID, Omit, SeenLog};
use pg_wire::{PgWireStream, WireDir, WireObserver};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_postgres::config::SslMode;
use tokio_postgres::types::{Kind, Type};
use tokio_postgres::{Client, NoTls};

/// Records every traced message, like the generated `WireTrace` does.
#[derive(Debug, Clone, Default)]
struct Log(Arc<Mutex<Vec<(WireDir, u8, u8)>>>);

impl WireObserver for Log {
    fn record(&self, dir: WireDir, tag: u8, _len: u32, detail: u8) {
        self.0.lock().unwrap().push((dir, tag, detail));
    }
}

impl Log {
    fn count(&self, dir: WireDir) -> usize {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|(d, ..)| *d == dir)
            .count()
    }
}

/// Connection to a fake server, its log, and the client-side trace.
struct Conn {
    client: Client,
    seen: SeenLog,
    log: Log,
}

impl Conn {
    fn omitted(&self) -> u32 {
        self.seen.lock().unwrap().omitted
    }

    fn server_saw(&self, tag: u8, detail: u8) -> bool {
        self.seen.lock().unwrap().messages.contains(&(tag, detail))
    }
}

async fn start<S>(stream: S) -> Client
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let mut config = tokio_postgres::Config::new();
    config
        .user("test")
        .dbname("test")
        .ssl_mode(SslMode::Disable);
    let (client, connection) = config.connect_raw(stream, NoTls).await.expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// A connection without the repair: tokio-postgres straight on the socket.
async fn plain(behaviour: Behaviour) -> Conn {
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let seen = SeenLog::default();
    tokio::spawn(fake_pg::serve(server_io, behaviour, seen.clone()));
    Conn {
        client: start(client_io).await,
        seen,
        log: Log::default(),
    }
}

/// A connection through `PgWireStream`, with a pipe of `capacity` bytes.
async fn repaired_with(behaviour: Behaviour, capacity: usize) -> Conn {
    let (client_io, server_io) = tokio::io::duplex(capacity);
    let seen = SeenLog::default();
    tokio::spawn(fake_pg::serve(server_io, behaviour, seen.clone()));
    let log = Log::default();
    let client = start(PgWireStream::new(client_io, log.clone())).await;
    Conn { client, seen, log }
}

async fn repaired(behaviour: Behaviour) -> Conn {
    repaired_with(behaviour, 64 * 1024).await
}

fn is_unexpected_message(err: &tokio_postgres::Error) -> bool {
    err.as_db_error().is_none() && err.to_string().contains("unexpected message")
}

// ── The bug ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn named_prepare_fails_when_parse_complete_is_missing() {
    let conn = plain(Behaviour::omit(Omit::First)).await;
    let err = conn
        .client
        .query("SELECT $1::text AS echo", &[&"hi"])
        .await
        .expect_err("a named prepare must fail without ParseComplete");
    assert!(is_unexpected_message(&err), "got {err}");
    assert_eq!(conn.omitted(), 1);
}

#[tokio::test]
async fn fake_server_behaves_like_postgres_when_nothing_is_omitted() {
    let conn = plain(Behaviour::omit(Omit::None)).await;
    let rows = conn
        .client
        .query("SELECT $1::text AS echo", &[&"hi"])
        .await
        .unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "hi");
    let rows = conn
        .client
        .query("SELECT mood FROM people", &[])
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(conn.omitted(), 0);
}

// ── Items 1 and 2: the unnamed typed protocol needs no ParseComplete ────────

#[tokio::test]
async fn typed_calls_work_without_parse_complete() {
    let conn = plain(Behaviour::omit(Omit::All)).await;
    let c = &conn.client;

    let rows = c
        .query_typed("SELECT $1::text AS echo", &[(&"a", Type::TEXT)])
        .await
        .unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "a");

    let row = c
        .query_typed_one("SELECT $1::text AS echo", &[(&"b", Type::TEXT)])
        .await
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), "b");

    let row = c
        .query_typed_opt("SELECT $1::text AS echo", &[(&"c", Type::TEXT)])
        .await
        .unwrap();
    assert_eq!(row.unwrap().get::<_, &str>(0), "c");
    let none = c
        .query_typed_opt("SELECT $1::text AS echo WHERE false", &[(&"d", Type::TEXT)])
        .await
        .unwrap();
    assert!(none.is_none());

    let n = c
        .execute_typed("UPDATE people SET n = $1", &[(&7i32, Type::INT4)])
        .await
        .unwrap();
    assert_eq!(n, 3);

    let rows = c.query_typed("SELECT 42 AS answer", &[]).await.unwrap();
    assert_eq!(rows[0].get::<_, i32>(0), 42);

    let stream = c
        .query_typed_raw(
            "SELECT $1::text AS echo",
            vec![(
                &"e" as &(dyn tokio_postgres::types::ToSql + Sync),
                Type::TEXT,
            )],
        )
        .await
        .unwrap();
    let rows: Vec<_> = futures::TryStreamExt::try_collect(stream).await.unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "e");

    assert!(conn.omitted() >= 6, "every Parse went unanswered");
}

// ── Item 3: a custom result type needs a named prepare inside tokio-postgres ─

#[tokio::test]
async fn custom_result_type_lookup_fails_without_the_repair() {
    let conn = plain(Behaviour::omit(Omit::All)).await;
    let err = conn
        .client
        .query_typed("SELECT mood FROM people", &[])
        .await
        .expect_err("the hidden typeinfo prepare must fail without ParseComplete");
    assert!(is_unexpected_message(&err), "got {err}");
}

#[tokio::test]
async fn repair_makes_custom_result_type_lookup_work() {
    let conn = repaired(Behaviour::omit(Omit::All)).await;
    let rows = conn
        .client
        .query_typed("SELECT mood FROM people", &[])
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    let ty = rows[0].columns()[0].type_();
    assert_eq!(ty.name(), "mood");
    assert_eq!(ty.oid(), MOOD_OID);
    assert_eq!(ty.kind(), &Kind::Enum(vec!["happy".into(), "sad".into()]));
    assert!(
        conn.log.count(WireDir::Synthesized) >= 2,
        "typeinfo + enum prepares were repaired"
    );
}

// ── The repair ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn repair_makes_named_prepare_work() {
    let conn = repaired(Behaviour::omit(Omit::All)).await;
    let c = &conn.client;
    let rows = c.query("SELECT $1::text AS echo", &[&"hi"]).await.unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "hi");

    let stmt = c.prepare("SELECT 42 AS answer").await.unwrap();
    assert_eq!(c.query_one(&stmt, &[]).await.unwrap().get::<_, i32>(0), 42);
    drop(stmt);

    assert_eq!(
        c.execute("UPDATE people SET n = $1", &[&1i32])
            .await
            .unwrap(),
        3
    );
    assert_eq!(
        conn.log.count(WireDir::Synthesized),
        conn.omitted() as usize
    );
}

#[tokio::test]
async fn repair_matches_the_first_parse_trace() {
    let conn = repaired(Behaviour::omit(Omit::First)).await;
    for word in ["one", "two", "three"] {
        let rows = conn
            .client
            .query("SELECT $1::text AS echo", &[&word])
            .await
            .unwrap();
        assert_eq!(rows[0].get::<_, &str>(0), word);
    }
    assert_eq!(conn.omitted(), 1);
    assert_eq!(conn.log.count(WireDir::Synthesized), 1);
}

#[tokio::test]
async fn repair_inserts_nothing_when_the_server_sends_parse_complete() {
    let conn = repaired(Behaviour::omit(Omit::None)).await;
    let c = &conn.client;
    c.query("SELECT $1::text AS echo", &[&"x"]).await.unwrap();
    c.query_typed("SELECT mood FROM people", &[]).await.unwrap();
    c.execute_typed("UPDATE people SET n = $1", &[(&1i32, Type::INT4)])
        .await
        .unwrap();
    assert_eq!(conn.log.count(WireDir::Synthesized), 0);
}

#[tokio::test]
async fn repair_leaves_a_failed_segment_alone() {
    let conn = repaired(Behaviour::omit(Omit::All)).await;
    let c = &conn.client;
    let err = c
        .query("SELECT boom", &[])
        .await
        .expect_err("unknown query");
    assert!(
        err.as_db_error().is_some(),
        "server error comes through as itself: {err}"
    );
    let err = c
        .query_typed("SELECT boom", &[])
        .await
        .expect_err("unknown query");
    assert!(
        err.as_db_error().is_some(),
        "server error comes through as itself: {err}"
    );
    assert_eq!(
        conn.log.count(WireDir::Synthesized),
        0,
        "nothing inserted before an ErrorResponse"
    );

    // The connection is still in step afterwards.
    let rows = c
        .query("SELECT $1::text AS echo", &[&"after"])
        .await
        .unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "after");
}

#[tokio::test]
async fn repair_ignores_asynchronous_notices() {
    let conn = repaired(Behaviour {
        omit: Omit::All,
        notices: true,
    })
    .await;
    let rows = conn
        .client
        .query("SELECT $1::text AS echo", &[&"n"])
        .await
        .unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "n");
    let rows = conn
        .client
        .query_typed("SELECT mood FROM people", &[])
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        conn.log.count(WireDir::Synthesized),
        conn.omitted() as usize
    );
}

#[tokio::test]
async fn repair_handles_pipelined_requests() {
    let conn = repaired(Behaviour::omit(Omit::All)).await;
    let c = &conn.client;
    let (a, b, d, e) = tokio::join!(
        c.query("SELECT $1::text AS echo", &[&"a"]),
        c.query_typed("SELECT $1::text AS echo", &[(&"b", Type::TEXT)]),
        c.query_typed("SELECT mood FROM people", &[]),
        c.execute("UPDATE people SET n = $1", &[&2i32]),
    );
    assert_eq!(a.unwrap()[0].get::<_, &str>(0), "a");
    assert_eq!(b.unwrap()[0].get::<_, &str>(0), "b");
    assert_eq!(d.unwrap().len(), 2);
    assert_eq!(e.unwrap(), 3);
    assert_eq!(
        conn.log.count(WireDir::Synthesized),
        conn.omitted() as usize
    );
}

#[tokio::test]
async fn repair_handles_messages_split_across_reads_and_writes() {
    // A 7-byte pipe splits nearly every message header and body.
    let conn = repaired_with(Behaviour::omit(Omit::All), 7).await;
    let c = &conn.client;
    for word in ["split", "again"] {
        let rows = c.query("SELECT $1::text AS echo", &[&word]).await.unwrap();
        assert_eq!(rows[0].get::<_, &str>(0), word);
    }
    let row = c
        .query_typed_one("SELECT $1::text AS echo", &[(&"typed", Type::TEXT)])
        .await
        .unwrap();
    assert_eq!(row.get::<_, &str>(0), "typed");
    assert_eq!(
        c.execute("UPDATE people SET n = $1", &[&5i32])
            .await
            .unwrap(),
        3
    );
    // No custom result type here: with one message per read, tokio-postgres
    // itself (no stream, nothing omitted) stalls while it looks a type up,
    // because its per-request response channel fills before the lookup's
    // reply can be read. That is upstream behaviour, not the repair's.
    assert_eq!(
        conn.log.count(WireDir::Synthesized),
        conn.omitted() as usize
    );
    assert!(conn.omitted() >= 4);
}

#[tokio::test]
async fn repair_works_inside_transactions() {
    let mut conn = repaired(Behaviour::omit(Omit::All)).await;
    let tx = conn.client.transaction().await.unwrap();
    let rows = tx.query("SELECT $1::text AS echo", &[&"tx"]).await.unwrap();
    assert_eq!(rows[0].get::<_, &str>(0), "tx");
    tx.execute_typed("UPDATE people SET n = $1", &[(&3i32, Type::INT4)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(
        conn.server_saw(b'Q', 0),
        "BEGIN/COMMIT went out as simple queries"
    );
}

// ── #958: statement Close never reaches the server ──────────────────────────

#[tokio::test]
async fn statement_close_is_dropped_and_its_sync_kept() {
    let conn = repaired(Behaviour::omit(Omit::None)).await;
    let c = &conn.client;
    let stmt = c.prepare("SELECT 42 AS answer").await.unwrap();
    c.query(&stmt, &[]).await.unwrap();
    drop(stmt);
    // A later call runs after the dropped statement's Close + Sync went out.
    c.query("SELECT $1::text AS echo", &[&"next"])
        .await
        .unwrap();
    c.query("SELECT 42 AS answer", &[]).await.unwrap();

    assert!(
        !conn.server_saw(b'C', b'S'),
        "statement Close reached the server"
    );
    assert!(
        conn.log.count(WireDir::Dropped) >= 1,
        "the Close was traced as dropped"
    );
}

#[tokio::test]
async fn portal_close_still_reaches_the_server() {
    let mut conn = repaired(Behaviour::omit(Omit::None)).await;
    let tx = conn.client.transaction().await.unwrap();
    let stmt = tx.prepare("SELECT 42 AS answer").await.unwrap();
    let portal = tx.bind(&stmt, &[]).await.unwrap();
    drop(portal);
    tx.query("SELECT 42 AS answer", &[]).await.unwrap();
    tx.commit().await.unwrap();
    assert!(conn.server_saw(b'C', b'P'), "portal Close passes through");
    assert!(!conn.server_saw(b'C', b'S'));
}

#[tokio::test]
async fn plain_connection_does_send_statement_close() {
    // Control for the test above: without the stream the Close does go out.
    let conn = plain(Behaviour::omit(Omit::None)).await;
    let stmt = conn.client.prepare("SELECT 42 AS answer").await.unwrap();
    drop(stmt);
    conn.client.query("SELECT 42 AS answer", &[]).await.unwrap();
    assert!(conn.server_saw(b'C', b'S'));
}
