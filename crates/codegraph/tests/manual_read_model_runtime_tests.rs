//! Runtime pin for a hand-written body's cross-domain read model (issue
//! #1115, item 2).
//!
//! A `.ddd` repository operation `RateRow[] ratesFor(String worker) sql
//! "queries/rates.sql"` on the payroll design reads the `core` domain's
//! `core.rate` table. The checker resolves the qualified name against the
//! physical schema; this gate EXECUTES the emitted cornucopia statement as
//! `app_user` under the request session bundle (the generated
//! `set_rls_session_vars` shape, a real wildcard API key) over the full
//! emitted migration band, and proves:
//! - the statement resolves the other domain's table (the serving role's
//!   search_path holds no domain schema, so it must be qualified);
//! - it returns every matching row, in the authored order;
//! - another organization's rows are invisible (core's tenant RLS applies
//!   to a payroll read model).
//!
//! Run: `cargo test -p codegraph --test manual_read_model_runtime_tests --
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
    manifest_dir().join("../../target/manual-read-model-runtime/app")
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
    let fixture = manifest_dir().join("tests/fixtures/manual_read_model");
    let scratch = tempfile::tempdir().expect("profiles tempdir");
    let profiles = write_profiles(scratch.path());
    let output = gate_app_dir();
    gate_reset::reset_generated_source(&output).expect("reset the gate app dir");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &fixture.join("domains.toml"),
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &[fixture.join("core.mox"), fixture.join("payroll.mox")],
            ddd_files: &[fixture.join("payroll.ddd")],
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
    .expect("generation over the read-model fixture must succeed");
    output
}

/// Every emitted statement of both domains, keyed by name.
fn emitted_queries(output: &Path) -> BTreeMap<String, EmittedQuery> {
    let mut out = BTreeMap::new();
    let entries = ["core", "payroll"].into_iter().flat_map(|domain| {
        fs::read_dir(output.join("queries").join(domain))
            .unwrap_or_else(|e| panic!("queries/{domain}: {e}"))
    });
    for entry in entries {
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
            "SELECT public.create_api_key('{org}'::uuid, 'read-model-runtime', \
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

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL or the docker fallback) and psql"]
async fn a_cross_domain_read_model_returns_many_rows_under_rls() {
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
    let queries = emitted_queries(&output);
    let read_model = queries
        .keys()
        .find(|name| name.starts_with("rates_for"))
        .cloned()
        .unwrap_or_else(|| panic!("no `rates_for` statement in {:?}", queries.keys()));
    assert!(
        queries[&read_model].body.contains("FROM core.rate r"),
        "the read model reads the core schema: {}",
        queries[&read_model].body
    );

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&url).expect("scratch target");
    apply_pgmq_band(&db, &scratch, &output)
        .await
        .expect("the emitted migration band applies");
    db.exec_as_admin(
        "GRANT USAGE, SELECT ON ALL SEQUENCES IN SCHEMA pgmq TO app_user; \
         GRANT SELECT, INSERT ON ALL TABLES IN SCHEMA pgmq TO app_user;",
    )
    .await
    .expect("grant the pgmq stand-in to app_user");

    let a_org = Uuid::new_v4();
    let a = Session {
        org: a_org,
        api_key_id: provision_key(&scratch, a_org).await,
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

    // Three rates for org A's worker, one for another worker, and two for
    // the same worker name in org B.
    for (session, worker, hourly) in [
        (a, "w-1", 31.5_f64),
        (a, "w-1", 20.0),
        (a, "w-1", 25.25),
        (a, "w-2", 99.0),
        (b, "w-1", 11.0),
        (b, "w-1", 12.0),
    ] {
        // The emitted create binds every column as text, in column order.
        let hourly = hourly.to_string();
        gate.create(session, "create_rate", &[&hourly, &worker])
            .await;
    }

    let hourly = |rows: &[Row]| -> Vec<f64> { rows.iter().map(|row| row.get("hourly")).collect() };
    let rows = gate.rows(a, &read_model, &[&"w-1"]).await;
    assert_eq!(
        hourly(&rows),
        vec![20.0, 25.25, 31.5],
        "org A's rates, in order"
    );
    assert!(
        rows.iter()
            .all(|row| row.get::<_, String>("worker") == "w-1")
    );
    let rows = gate.rows(b, &read_model, &[&"w-1"]).await;
    assert_eq!(hourly(&rows), vec![11.0, 12.0], "org B sees only its own");
    assert!(gate.rows(a, &read_model, &[&"w-3"]).await.is_empty());

    db.cleanup().await;
}
