//! DD10 read models read `NUMERIC` columns (issue #1074).
//!
//! The generated cornucopia crate maps `pg_catalog.numeric` to `String`
//! (rust_decimal's postgres impls are off on wasm32), and tokio-postgres's
//! `String: FromSql` refuses a `NUMERIC` value. The checked-SQL wrapper used
//! to select a decimal member as `q."amount"::numeric`, so every call failed
//! with `WrongType { postgres: Numeric, rust: "&str" }` although the checker
//! had accepted the read model.
//!
//! This binary runs the statement `render_cornucopia_query` emits against
//! real Postgres and reads each decimal member the way the generated crate
//! does — as `String` — then parses it into `rust_decimal::Decimal` like the
//! adapter. It also keeps the pre-fix shape as a negative leg, so the test
//! fails if the wrapper ever selects the raw `numeric` again.
//!
//! Ignored (the ops `runtime` lane): needs `DATABASE_URL`
//! (default `postgres://postgres:postgres@localhost:5432/postgres`).

use codegraph::generate::ddd::repository_sql::{SqlColumnPlan, SqlPlan, render_cornucopia_query};

fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:5432/postgres".to_string())
}

fn decimal(field: &str, optional: bool) -> SqlColumnPlan {
    SqlColumnPlan {
        column: field.to_string(),
        member: field.to_string(),
        field: field.to_string(),
        rust_type: "rust_decimal::Decimal".to_string(),
        optional,
        cast: "numeric".to_string(),
        parse: true,
    }
}

/// The executable statement of a rendered cornucopia query: the `--!`
/// header and `---` doc lines removed.
fn statement(rendered: &str) -> String {
    rendered
        .lines()
        .filter(|line| !line.starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL)"]
async fn a_decimal_member_reads_its_numeric_column() {
    let (client, connection) = tokio_postgres::connect(&database_url(), tokio_postgres::NoTls)
        .await
        .expect("connect to DATABASE_URL");
    tokio::spawn(connection);

    let plan = SqlPlan {
        path: "queries/amounts.sql".to_string(),
        source: "SELECT v.amount, v.fee\n\
                 FROM (VALUES (12.50::numeric(12, 2), NULL::numeric)) AS v(amount, fee)"
            .to_string(),
        capabilities: Vec::new(),
        binds: Vec::new(),
        columns: vec![decimal("amount", false), decimal("fee", true)],
        dto: "Amounts".to_string(),
    };
    let sql = statement(&render_cornucopia_query(&plan, "amounts", "amounts"));

    // The generated crate reads both members as `String` (nullable for the
    // optional one), exactly as cornucopia's row struct does.
    let row = client
        .query_one(&sql, &[])
        .await
        .unwrap_or_else(|e| panic!("run the rendered read model:\n{sql}\n{e:?}"));
    let amount: String = row
        .try_get("amount")
        .unwrap_or_else(|e| panic!("read `amount` as String:\n{sql}\n{e:?}"));
    let fee: Option<String> = row
        .try_get("fee")
        .unwrap_or_else(|e| panic!("read `fee` as Option<String>:\n{sql}\n{e:?}"));
    let parsed: rust_decimal::Decimal = amount.parse().expect("the adapter parses the text");
    assert_eq!(parsed, rust_decimal::Decimal::new(1250, 2));
    assert_eq!(fee, None);

    // The pre-fix shape: the raw `numeric` column cannot be read as String.
    let raw = sql.replace("\"::text AS", "\"::numeric AS");
    assert_ne!(raw, sql, "the rendered query casts decimal members to text");
    let row = client
        .query_one(&raw, &[])
        .await
        .expect("run the raw shape");
    assert!(
        row.try_get::<_, String>("amount").is_err(),
        "tokio-postgres refuses NUMERIC as String — the reason for the text cast"
    );
}
