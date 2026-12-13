//! Runtime pin for the `.ddd` persistence lifecycle (issue #1061).
//!
//! The emission pins (`ddd_lifecycle_tests`) and the compile gates prove the
//! lifecycle SQL is emitted and compiles; nothing EXECUTED it. This gate
//! generates the lifecycle fixture on the cornucopia provider, applies the
//! full emitted migration band to a scratch database
//! (`GateDb` + `apply_pgmq_band`, the `cornucopia_lifecycle_compile_tests`
//! setup), and runs the emitted `queries/shop/*.sql` statements as
//! `app_user` under the request session bundle (the five `app.*` GUCs plus
//! the `role` flip, one statement — `query.tera`'s `set_rls_session_vars`)
//! with a real wildcard API key, so the RESTRICTIVE scope policies and the
//! tenant RLS apply exactly as in a deployed app.
//!
//! What it proves, statement by statement (the sequence the generated
//! repository runs):
//! - a soft delete hides the row from the default reads and keeps it in the
//!   `_including_deleted` reads, for each marker kind — Timestamp (`Order`,
//!   a date feature), Status (`Invoice`) and Boolean (`Note`);
//! - the lifecycle probe answers deleted / live / no row;
//! - restore clears the marker (a Status restore takes the given state) and
//!   touches no live row; purge removes only a deleted row;
//! - `Restrict` (`Invoice`) finds a live contained `Payment` and stops
//!   finding it once the payment is deleted;
//! - `SoftCascade` (`Order`) marks the contained `Shipment` (stamped
//!   `CURRENT_DATE`, issue #1066) and the authored member `Refund` (issue
//!   #1065), and the root's read of its shipments then skips the cancelled
//!   one (issue #1059);
//! - another organization sees none of it, deleted rows included.
//!
//! The SeaORM provider's statements are built inside the generated Rust
//! (sea-query and raw strings), so they are not executable from here; its
//! plane is covered by `service_ops_compile_gate ::
//! generated_app_with_ddd_lifecycle_compiles` and the emission pins. The
//! `Ignore` propagation (detach on purge) has no fixture entity; its single
//! statement is unit-pinned (`lifecycle_propagation::tests`).
//!
//! Run: `cargo test -p codegraph --test ddd_lifecycle_runtime_tests --
//! --ignored --nocapture` (needs `psql` and a Postgres reachable through
//! `DATABASE_URL`, else the pinned docker fallback).

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use tokio_postgres::types::ToSql;
use tokio_postgres::{Client, Row};
use uuid::Uuid;

use test_framework::cornucopia_sql::{EmittedQuery, assert_no_placeholders, parse_emitted_queries};
use test_framework::pgmq::apply_pgmq_band;
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    manifest_dir().join("../..")
}

fn gate_app_dir() -> PathBuf {
    manifest_dir().join("../../target/ddd-lifecycle-runtime/app")
}

/// The workspace `workers-cornucopia` profile (the provider this gate runs).
fn write_profiles(dir: &Path) -> PathBuf {
    let text = fs::read_to_string(workspace_root().join("profiles.toml"))
        .expect("workspace profiles.toml")
        .replace(
            "domain_types_base = \"crates/hr-domain-types\"",
            "domain_types_base = \"crates/domain-types\"",
        );
    let path = dir.join("profiles.toml");
    fs::write(&path, text).expect("write the gate profiles.toml");
    path
}

async fn generate_tree() -> PathBuf {
    let fixture = manifest_dir().join("tests/fixtures/ddd_lifecycle");
    let scratch = tempfile::tempdir().expect("profiles tempdir");
    let profiles = write_profiles(scratch.path());
    let output = gate_app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &[fixture.join("shop.mox")],
            ddd_files: &[fixture.join("shop.ddd")],
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: "workers-cornucopia",
            profiles_config_path: Some(profiles),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation over the lifecycle fixture must succeed");
    output
}

/// Every emitted statement of the shop domain, keyed by name.
fn shop_queries(output: &Path) -> BTreeMap<String, EmittedQuery> {
    let mut out = BTreeMap::new();
    for entry in fs::read_dir(output.join("queries/shop")).expect("queries/shop") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|ext| ext == "sql") {
            out.extend(parse_emitted_queries(
                &fs::read_to_string(&path).expect("read a query file"),
            ));
        }
    }
    out
}

/// The statement with its `:name` placeholders bound positionally in the
/// annotation's declared order (longest names first, so `:id` never eats
/// the prefix of a longer name).
fn positional(query: &EmittedQuery) -> String {
    let names: Vec<String> = query
        .params
        .split(',')
        .map(|param| param.trim().trim_end_matches('?').to_string())
        .filter(|param| !param.is_empty())
        .collect();
    let mut order: Vec<(usize, &String)> = names.iter().enumerate().collect();
    order.sort_by_key(|(_, name)| std::cmp::Reverse(name.len()));
    let mut sql = query.body.clone();
    for (index, name) in order {
        sql = sql.replace(&format!(":{name}"), &format!("${}", index + 1));
    }
    assert_no_placeholders(&sql);
    sql
}

/// One organization's session: its org id and a real wildcard API key (the
/// scope policies resolve `app.current_api_key_id` against `api_keys`).
#[derive(Clone, Copy)]
struct Session {
    org: Uuid,
    api_key_id: Uuid,
}

struct Gate {
    client: Client,
    queries: BTreeMap<String, EmittedQuery>,
}

impl Gate {
    fn sql(&self, name: &str) -> String {
        positional(
            self.queries
                .get(name)
                .unwrap_or_else(|| panic!("the fixture emits no `{name}` statement")),
        )
    }

    /// Run one emitted statement in its own scoped transaction (the
    /// generated query/command wrapper's shape).
    async fn rows(
        &mut self,
        session: Session,
        name: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Vec<Row> {
        let sql = self.sql(name);
        self.raw(session, &sql, params).await
    }

    /// Run any SQL under the session bundle.
    async fn raw(
        &mut self,
        session: Session,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Vec<Row> {
        let tx = self.client.transaction().await.expect("begin scoped tx");
        set_rls_session_vars(&tx, session).await;
        let rows = tx
            .query(sql, params)
            .await
            .unwrap_or_else(|e| panic!("statement failed under app_user:\n{sql}\n{e:?}"));
        tx.commit().await.expect("commit scoped tx");
        rows
    }

    /// The rows an emitted UPDATE/DELETE touched.
    async fn affected(
        &mut self,
        session: Session,
        name: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> u64 {
        let sql = self.sql(name);
        let tx = self.client.transaction().await.expect("begin scoped tx");
        set_rls_session_vars(&tx, session).await;
        let count = tx
            .execute(&sql, params)
            .await
            .unwrap_or_else(|e| panic!("`{name}` failed under app_user:\n{sql}\n{e:?}"));
        tx.commit().await.expect("commit scoped tx");
        count
    }

    async fn create(
        &mut self,
        session: Session,
        name: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Uuid {
        let rows = self.rows(session, name, params).await;
        rows.first()
            .unwrap_or_else(|| panic!("`{name}` returned no id"))
            .get("id")
    }

    /// The lifecycle probe: `Some(deleted)`, `None` for no visible row.
    async fn deleted(&mut self, session: Session, name: &str, id: Uuid) -> Option<bool> {
        self.rows(session, name, &[&id])
            .await
            .first()
            .map(|row| row.get("deleted"))
    }

    async fn found(&mut self, session: Session, name: &str, id: Uuid) -> bool {
        !self.rows(session, name, &[&id]).await.is_empty()
    }
}

/// `query.tera`'s `set_rls_session_vars` in shape: the five GUCs and the
/// role flip in one statement, all transaction-local.
async fn set_rls_session_vars(tx: &tokio_postgres::Transaction<'_>, session: Session) {
    tx.execute(
        "SELECT set_config($1, $2, true), set_config($3, $4, true), \
                set_config($5, $6, true), set_config($7, $8, true), \
                set_config($9, $10, true), \
                set_config('role', 'app_user', true)",
        &[
            &"app.current_api_key",
            &session.api_key_id.to_string(),
            &"app.current_api_key_id",
            &session.api_key_id.to_string(),
            &"app.organization_id",
            &session.org.to_string(),
            &"app.user_id",
            &Uuid::nil().to_string(),
            &"app.role",
            &"api_key",
        ],
    )
    .await
    .expect("the session bundle");
}

async fn connect(url: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect to {url}: {e}"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// A wildcard-scoped API key for `org`, returning its id.
async fn provision_key(target: &codegraph_ops::pg::PgTarget, org: Uuid) -> Uuid {
    let out = codegraph_ops::db::psql_query(
        target,
        &format!(
            "SELECT public.create_api_key('{org}'::uuid, 'lifecycle-runtime', \
             '[{{\"entity_type\":\"*\",\"entity_id\":\"*\",\"action\":\"*\"}}]'::jsonb)::text;"
        ),
    )
    .await
    .expect("create_api_key");
    let value: serde_json::Value =
        serde_json::from_str(out.trim()).unwrap_or_else(|e| panic!("{e}: {out}"));
    value["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .unwrap_or_else(|| panic!("create_api_key returned no id: {out}"))
}

#[test]
fn placeholders_bind_in_declared_order_longest_first() {
    let query = EmittedQuery {
        params: "id, id_clear?, state".to_string(),
        body: "UPDATE t SET s = :state WHERE \"id\" = :id AND c = :id_clear".to_string(),
    };
    assert_eq!(
        positional(&query),
        "UPDATE t SET s = $3 WHERE \"id\" = $1 AND c = $2"
    );
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL or the docker fallback) and psql"]
async fn the_emitted_lifecycle_sql_runs_under_rls() {
    if !have_tool("psql") {
        println!("skipping: `psql` is not installed");
        return;
    }
    let Ok(base) = resolve_base_target().await else {
        println!("skipping: no usable postgres (DATABASE_URL + docker fallback failed)");
        return;
    };
    if !database_reachable(&base).await {
        println!("skipping: postgres not reachable");
        return;
    }
    let output = generate_tree().await;
    let queries = shop_queries(&output);

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&url).expect("scratch target");
    apply_pgmq_band(&db, &scratch, &output)
        .await
        .expect("the emitted migration band applies");
    // The functional pgmq stand-in creates its queue tables without the
    // sequence privilege real pgmq's queues hand the publishing role; the
    // entity event triggers publish as `app_user` on every write.
    db.exec_as_admin(
        "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA pgmq TO app_user; \
         GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA pgmq TO app_user;",
    )
    .await
    .expect("grant the pgmq stand-in to app_user");

    let a = Session {
        org: Uuid::new_v4(),
        api_key_id: Uuid::nil(),
    };
    let a = Session {
        api_key_id: provision_key(&scratch, a.org).await,
        ..a
    };
    let b_org = Uuid::new_v4();
    let b = Session {
        org: b_org,
        api_key_id: provision_key(&scratch, b_org).await,
    };
    let mut gate = Gate {
        client: connect(&url).await,
        queries,
    };

    timestamp_marker_soft_cascade_restore_purge(&mut gate, a, b).await;
    status_marker_restrict_and_restore(&mut gate, a).await;
    boolean_marker(&mut gate, a).await;

    db.cleanup().await;
}

/// `Order` (`marker Timestamp(deletedAt)`, a date feature; `propagation
/// SoftCascade`) over its contained `Shipment` and authored member `Refund`.
async fn timestamp_marker_soft_cascade_restore_purge(gate: &mut Gate, a: Session, b: Session) {
    let order = gate
        .create(a, "create_order", &[&"ORD-1", &None::<String>])
        .await;
    let shipment = Uuid::new_v4();
    gate.affected(
        a,
        "insert_order_shipment",
        &[&shipment, &order, &None::<String>, &"Kiwi Post"],
    )
    .await;
    let refund: Uuid = gate
        .raw(
            a,
            "INSERT INTO shop.refund (reason, voided, order_id) VALUES ('damaged', false, $1) \
             RETURNING id",
            &[&order],
        )
        .await[0]
        .get("id");
    assert_eq!(
        gate.deleted(a, "lifecycle_state_order", order).await,
        Some(false)
    );
    assert_eq!(
        gate.affected(a, "restore_order", &[&order]).await,
        0,
        "restore touches no live row (the repository's 409)"
    );
    assert_eq!(
        gate.affected(a, "purge_order", &[&order]).await,
        0,
        "purge touches no live row (the repository's 409)"
    );

    // The soft delete: the propagation steps, then the marker (one
    // transaction in the repository; separate statements here).
    gate.affected(a, "propagate_order_soft_0", &[&order]).await;
    gate.affected(a, "propagate_order_soft_1", &[&order]).await;
    assert_eq!(gate.affected(a, "delete_order", &[&order]).await, 1);

    assert!(
        !gate.found(a, "get_order", order).await,
        "a deleted order is hidden"
    );
    assert!(gate.found(a, "get_order_including_deleted", order).await);
    assert_eq!(
        gate.deleted(a, "lifecycle_state_order", order).await,
        Some(true)
    );
    let stamped: bool = gate
        .raw(
            a,
            "SELECT deleted_at = CURRENT_DATE FROM shop.\"order\" WHERE id = $1",
            &[&order],
        )
        .await[0]
        .get(0);
    assert!(stamped, "the date marker is stamped CURRENT_DATE");

    // SoftCascade: the shipment is cancelled (CURRENT_DATE, #1066) and the
    // authored member refund voided (#1065).
    let cancelled: bool = gate
        .raw(
            a,
            "SELECT cancelled_on = CURRENT_DATE FROM shop.shipment WHERE id = $1",
            &[&shipment],
        )
        .await[0]
        .get(0);
    assert!(
        cancelled,
        "the shipment is stamped CURRENT_DATE, like the order"
    );
    let voided: bool = gate
        .raw(
            a,
            "SELECT voided FROM shop.refund WHERE id = $1",
            &[&refund],
        )
        .await[0]
        .get(0);
    assert!(voided, "the authored member refund is soft-cascaded");
    // #1059: the root's read of its shipments skips the cancelled one.
    assert!(
        gate.rows(a, "list_order_shipment", &[&order])
            .await
            .is_empty(),
        "a soft-deleted contained shipment is not read into its order"
    );

    // Another organization sees none of it, deleted rows included.
    assert!(!gate.found(b, "get_order_including_deleted", order).await);
    assert_eq!(gate.deleted(b, "lifecycle_state_order", order).await, None);
    assert_eq!(gate.affected(b, "restore_order", &[&order]).await, 0);

    // Restore clears the marker.
    assert_eq!(gate.affected(a, "restore_order", &[&order]).await, 1);
    assert!(gate.found(a, "get_order", order).await);
    assert_eq!(gate.affected(a, "restore_order", &[&order]).await, 0);

    // Purge removes only a deleted row.
    assert_eq!(gate.affected(a, "delete_order", &[&order]).await, 1);
    assert_eq!(gate.affected(b, "purge_order", &[&order]).await, 0);
    assert_eq!(gate.affected(a, "purge_order", &[&order]).await, 1);
    assert_eq!(
        gate.deleted(a, "lifecycle_state_order", order).await,
        None,
        "a purged order is gone (the repository's 404)"
    );
}

/// `Invoice` (`marker Status(status, Archived)`, `propagation Restrict`)
/// over its contained `Payment`.
async fn status_marker_restrict_and_restore(gate: &mut Gate, a: Session) {
    let invoice = gate
        .create(a, "create_invoice", &[&"INV-1", &None::<String>, &"Active"])
        .await;
    let payment = Uuid::new_v4();
    gate.affected(a, "insert_invoice_payment", &[&payment, &invoice, &"PAY-1"])
        .await;
    let found = |rows: Vec<Row>| -> bool { rows[0].get("found") };
    assert!(
        found(gate.rows(a, "propagate_invoice_soft_0", &[&invoice]).await),
        "Restrict finds the live contained payment (the repository's 409)"
    );
    gate.raw(
        a,
        "UPDATE shop.payment SET deleted_at = NOW() WHERE id = $1",
        &[&payment],
    )
    .await;
    assert!(
        !found(gate.rows(a, "propagate_invoice_soft_0", &[&invoice]).await),
        "a deleted payment no longer restricts the soft delete"
    );
    assert!(
        found(gate.rows(a, "propagate_invoice_hard_0", &[&invoice]).await),
        "a hard delete restricts over any payment, deleted included"
    );

    assert_eq!(gate.affected(a, "delete_invoice", &[&invoice]).await, 1);
    assert!(!gate.found(a, "get_invoice", invoice).await);
    let status: String = gate
        .raw(
            a,
            "SELECT status FROM shop.invoice WHERE id = $1",
            &[&invoice],
        )
        .await[0]
        .get(0);
    assert_eq!(status, "Archived");
    assert_eq!(
        gate.deleted(a, "lifecycle_state_invoice", invoice).await,
        Some(true)
    );
    // A Status restore takes the given state.
    assert_eq!(
        gate.affected(a, "restore_invoice", &[&invoice, &"Active"])
            .await,
        1
    );
    assert!(gate.found(a, "get_invoice", invoice).await);
}

/// `Note` (`marker Boolean(isArchived)`, `visibility IncludeByDefault`):
/// the marker leaves the create DTO and defaults to false.
async fn boolean_marker(gate: &mut Gate, a: Session) {
    let note = gate.create(a, "create_note", &[&"remember"]).await;
    assert!(gate.found(a, "get_note", note).await, "a new note is live");
    assert_eq!(gate.affected(a, "delete_note", &[&note]).await, 1);
    assert_eq!(gate.affected(a, "delete_note", &[&note]).await, 0);
    assert!(!gate.found(a, "get_note", note).await);
    assert!(gate.found(a, "get_note_including_deleted", note).await);
}
