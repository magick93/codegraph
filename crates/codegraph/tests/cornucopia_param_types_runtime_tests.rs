//! Runtime pin for the parameter-type table the generated
//! `cornucopia-queries/build.rs` writes (issue #964).
//!
//! The Hyperdrive client sends cornucopia's SQL through tokio-postgres's
//! unnamed typed protocol, which needs every parameter's Postgres type. The
//! build script records them in `src/param_types.rs` after codegen. No other
//! gate runs the real build script (they swap in
//! `test_framework::cornucopia_queries_stub`), so this one does, end to end:
//!
//! 1. Create a per-run database on `DATABASE_URL` with an enum, a table and
//!    a few cornucopia queries covering a built-in parameter, an enum
//!    parameter (user type: written with OID 0), a `uuid[]` parameter
//!    (built-in array) and a `mood[]` parameter (user-type array: its OID
//!    travels inside the value, so the statement is left out of the table).
//! 2. Lay out `queries/` + `cornucopia-queries/` from the real
//!    `build_rs()`, `cornucopia_toml()` and `initial_manifest()`, plus an
//!    `app` binary that depends on the generated crate.
//! 3. Build and run the app against the database: it looks up each
//!    generated statement's types and runs it with `query_typed` /
//!    `execute_typed`, including an enum result column.
//! 4. Check the written table's shape.
//!
//! Ignored by default: downloads crates.io deps and builds cornucopia
//! (~1-2 min).
//!
//! ```bash
//! DATABASE_URL=postgres://postgres:postgres@localhost:5432/postgres \
//!   cargo test -p codegraph --test cornucopia_param_types_runtime_tests -- --ignored --nocapture
//! ```

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph_generate::db::cornucopia_config::{build_rs, cornucopia_toml, initial_manifest};

#[allow(dead_code)]
mod build_script {
    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../codegraph-generate/src/db/cornucopia_build/param_types.rs"
    ));
}

const SCHEMA: &str = r#"
CREATE TYPE mood AS ENUM ('happy', 'sad');
CREATE TABLE people (
    id uuid PRIMARY KEY,
    name text NOT NULL,
    mood mood NOT NULL
);
"#;

const QUERIES: &str = r#"--! insert_person
INSERT INTO people (id, name, mood) VALUES (:id, :name, :mood);

--! people_by_mood
SELECT name, mood FROM people WHERE mood = :mood ORDER BY name;

--! people_by_ids
SELECT name FROM people WHERE id = ANY(:ids) ORDER BY name;

--! people_by_moods
SELECT name FROM people WHERE mood = ANY(:moods) ORDER BY name;

--! count_people
SELECT count(*) AS n FROM people;
"#;

const APP_CARGO_TOML: &str = r#"[package]
name = "param-types-app"
version = "0.1.0"
edition = "2024"
publish = false

[workspace]

[dependencies]
cornucopia-queries = { path = "../cornucopia-queries" }
tokio = { version = "1", features = ["rt", "macros"] }
tokio-postgres = { version = "0.7.18", features = ["with-uuid-1"] }
uuid = { version = "1", features = ["v4"] }
"#;

/// The app: `SQL_*` constants are filled in by the test from the generated
/// sources, so they are exactly the strings cornucopia hands the client.
const APP_MAIN_RS: &str = r#"
use cornucopia_queries::param_types::param_types;
use tokio_postgres::types::{FromSql, IsNull, Kind, ToSql, Type, to_sql_checked};

/// An enum value checked by name and kind, as cornucopia's own enums are.
#[derive(Debug)]
struct Mood(String);

impl ToSql for Mood {
    fn to_sql(&self, _: &Type, out: &mut bytes::BytesMut) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        out.extend_from_slice(self.0.as_bytes());
        Ok(IsNull::No)
    }
    fn accepts(ty: &Type) -> bool {
        ty.name() == "mood" && matches!(ty.kind(), Kind::Enum(_))
    }
    to_sql_checked!();
}

impl<'a> FromSql<'a> for Mood {
    fn from_sql(_: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Mood(String::from_utf8(raw.to_vec())?))
    }
    fn accepts(ty: &Type) -> bool {
        <Mood as ToSql>::accepts(ty)
    }
}

fn types(sql: &str) -> &'static [Type] {
    param_types(sql).unwrap_or_else(|| panic!("no parameter types for {sql}"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let url = std::env::var("PARAM_TYPES_DATABASE_URL").unwrap();
    let (client, conn) = tokio_postgres::connect(&url, tokio_postgres::NoTls).await.unwrap();
    tokio::spawn(conn);

    // Built-in types come through as they are; the enum with OID 0.
    let insert = types(SQL_INSERT_PERSON);
    assert_eq!(insert.len(), 3);
    assert_eq!(insert[0], Type::UUID);
    assert_eq!(insert[1], Type::TEXT);
    assert_eq!(insert[2].name(), "mood");
    assert_eq!(insert[2].oid(), 0, "a user type's OID differs per database");
    assert_eq!(insert[2].kind(), &Kind::Enum(vec!["happy".into(), "sad".into()]));
    assert_eq!(types(SQL_PEOPLE_BY_IDS), &[Type::UUID_ARRAY]);
    assert!(param_types(SQL_PEOPLE_BY_MOODS).is_none(), "mood[] carries its element OID on the wire");
    assert!(param_types(SQL_COUNT_PEOPLE).is_none(), "no parameters, no entry");
    assert!(param_types("SELECT 1").is_none());

    let ann = uuid::Uuid::new_v4();
    let bob = uuid::Uuid::new_v4();
    for (id, name, mood) in [(ann, "ann", "happy"), (bob, "bob", "sad")] {
        let mood = Mood(mood.into());
        let params: [(&(dyn ToSql + Sync), Type); 3] =
            [(&id, insert[0].clone()), (&name, insert[1].clone()), (&mood, insert[2].clone())];
        assert_eq!(client.execute_typed(SQL_INSERT_PERSON, &params).await.unwrap(), 1);
    }

    // Enum parameter and enum result column.
    let happy = Mood("happy".into());
    let rows = client
        .query_typed(SQL_PEOPLE_BY_MOOD, &[(&happy, types(SQL_PEOPLE_BY_MOOD)[0].clone())])
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<_, &str>(0), "ann");
    assert_eq!(rows[0].get::<_, Mood>(1).0, "happy");

    let ids = vec![ann, bob];
    let rows = client
        .query_typed(SQL_PEOPLE_BY_IDS, &[(&ids, types(SQL_PEOPLE_BY_IDS)[0].clone())])
        .await
        .unwrap();
    let names: Vec<&str> = rows.iter().map(|r| r.get(0)).collect();
    assert_eq!(names, ["ann", "bob"]);

    let n: i64 = client.query_typed_one(SQL_COUNT_PEOPLE, &[]).await.unwrap().get(0);
    assert_eq!(n, 2);
    println!("param-types app: ok");
}
"#;

fn base_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:5432/postgres".to_string())
}

/// `url` with its database name replaced.
fn with_db(url: &str, db: &str) -> String {
    let (head, tail) = url
        .rsplit_once('/')
        .expect("DATABASE_URL has a database path");
    let query = tail
        .split_once('?')
        .map(|(_, q)| format!("?{q}"))
        .unwrap_or_default();
    format!("{head}/{db}{query}")
}

async fn connect(url: &str) -> tokio_postgres::Client {
    let (client, conn) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect to {url}: {e}"));
    tokio::spawn(conn);
    client
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

fn cargo(dir: &Path, args: &[&str], db_url: &str) {
    let target = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/param-types-gate");
    let status = Command::new("cargo")
        .args(args)
        .current_dir(dir)
        .env("CARGO_TARGET_DIR", target)
        .env("CORNUCOPIA_DATABASE_URL", db_url)
        .env("PARAM_TYPES_DATABASE_URL", db_url)
        .env("CARGO_TERM_COLOR", "never")
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "cargo {args:?} failed in {}",
        dir.display()
    );
}

/// The `SQL_*` constants for the app, from the generated sources.
fn sql_constants(generated_src: &Path) -> String {
    let mut sqls = BTreeSet::new();
    build_script::collect_statement_sql(generated_src, &mut sqls);
    let find = |needle: &str| -> String {
        let hits: Vec<&String> = sqls.iter().filter(|s| s.contains(needle)).collect();
        assert_eq!(
            hits.len(),
            1,
            "one generated statement contains {needle:?}: {sqls:#?}"
        );
        hits[0].clone()
    };
    [
        ("INSERT_PERSON", find("INSERT INTO people")),
        ("PEOPLE_BY_MOOD", find("WHERE mood = $1")),
        ("PEOPLE_BY_IDS", find("id = ANY")),
        ("PEOPLE_BY_MOODS", find("mood = ANY")),
        ("COUNT_PEOPLE", find("count(*)")),
    ]
    .iter()
    .map(|(name, sql)| format!("const SQL_{name}: &str = {sql:?};\n"))
    .collect()
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL) and builds cornucopia from crates.io, ~1-2 min"]
async fn build_script_writes_param_types_the_typed_protocol_runs_with() {
    // ── 1. Per-run database ──
    let base = base_url();
    let admin = connect(&base).await;
    let db = format!(
        "cg_param_types_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    );
    admin
        .batch_execute(&format!("CREATE DATABASE {db}"))
        .await
        .unwrap();
    let url = with_db(&base, &db);
    connect(&url).await.batch_execute(SCHEMA).await.unwrap();

    // ── 2. The generated crate, from the real scaffolding ──
    let root = tempfile::TempDir::new().unwrap();
    let root: PathBuf = root.keep();
    write(&root.join("queries/people.sql"), QUERIES);
    let crate_dir = root.join("cornucopia-queries");
    write(&crate_dir.join("build.rs"), &build_rs());
    write(&crate_dir.join("cornucopia.toml"), &cornucopia_toml());
    write(&crate_dir.join("Cargo.toml"), &initial_manifest());
    write(&crate_dir.join("src/lib.rs"), "//! placeholder\n");
    // Codegen runs on the first build; the app needs its SQL strings.
    cargo(&crate_dir, &["build", "--quiet"], &url);

    let generated = std::fs::read_to_string(crate_dir.join("src/param_types.rs"))
        .expect("build.rs wrote src/param_types.rs");
    println!("{generated}");
    assert!(generated.contains("DO NOT EDIT"));
    assert!(
        generated.contains("// 1 statement(s) with parameters left out"),
        "people_by_moods"
    );
    assert!(generated.contains("Type::from_oid(2950)"), "uuid, built in");
    assert!(
        generated.contains("Type::from_oid(2951)"),
        "uuid[], built in"
    );
    assert!(generated.contains("Type::new(\"mood\".to_string(), 0, Kind::Enum("));
    assert!(
        std::fs::read_to_string(crate_dir.join("src/lib.rs"))
            .unwrap()
            .contains("pub mod param_types;"),
        "lib.rs declares the table"
    );
    assert!(
        crate_dir.join("build.rs").exists(),
        "build.rs survives codegen"
    );

    // ── 3. The app runs every generated statement typed ──
    let app = root.join("app");
    write(
        &app.join("Cargo.toml"),
        &format!("{APP_CARGO_TOML}bytes = \"1\"\n"),
    );
    write(
        &app.join("src/main.rs"),
        &format!("{}{APP_MAIN_RS}", sql_constants(&crate_dir.join("src"))),
    );
    cargo(&app, &["run", "--quiet"], &url);

    // ── Cleanup (left behind on failure, for inspection) ──
    let _ = std::fs::remove_dir_all(&root);
    let _ = admin
        .batch_execute(&format!("DROP DATABASE {db} WITH (FORCE)"))
        .await;
}
