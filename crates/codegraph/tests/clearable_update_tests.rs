//! An update can clear an optional field (issue #1056).
//!
//! Update DTO fields used to be a single `Option<T>`, so a JSON `null` and an
//! absent key both meant "keep": a stored optional value could never be
//! cleared, and a composite range could never be made open-ended again. An
//! optional single-valued update field is now `Option<Option<T>>`, JSON merge
//! patch semantics: absent keeps, `null` clears, a value sets.
//!
//! # What runs
//!
//! * `optional_update_fields_are_merge_patch_fields` (PR CI, node- and
//!   DB-free): generates a model with an optional column and a composite
//!   range with an optional end through the real driver (cornucopia and
//!   SeaORM), and pins the update DTO, the shared `patch` module, the
//!   cornucopia `_clear` parameters and the SeaORM present flag.
//! * `null_clears_and_absent_keeps_in_postgres` (`#[ignore]`, Postgres):
//!   applies the emitted table DDL and runs the EMITTED cornucopia
//!   `update_employment` statement and the EMITTED SeaORM range clause:
//!   absent keeps both values, `null` clears the note and opens the range
//!   (`[2026-01-01,)`), and a value sets the end again.
//!
//! ```bash
//! cargo test -p codegraph --test clearable_update_tests -- --ignored --nocapture
//! ```

mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};

use test_framework::postgres::{GateDb, resolve_base_target};
use tokio_postgres::Client;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

const MODEL_MOX: &str = r#"
package staff

class EmploymentType {
    String title
    String[0..1] note
    date validFrom
    date[0..1] validTo
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.staff]
label = "Staff"
schema_dir = "staff"
postgres_schema = "staff"
"#;

const CLASSIFIER_TOML: &str = r#"
[[composite_ranges]]
schema = "EmploymentType"
start = "validFrom"
end = "validTo"
column = "effective_period"
postgres = "DATERANGE"
rust = "DateRange"
"#;

const PROFILES_TOML: &str = r#"
[profiles.cornucopia-clear.meta]
name = "cornucopia-clear"
version = "1.0.0"
description = "clearable update fields"

[profiles.cornucopia-clear.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.cornucopia-clear.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "event", "handler", "lifecycle_trait",
    "domain_types_dto", "domain_types_query_service",
    "errors", "router", "links",
    "cornucopia_config", "basejump_setup", "pgmq_setup", "platform_schema",
    "workflow_seed", "hook_registry", "domain_types_scaffold", "codelist",
    "openapi",
]
output = "generated/"
"#;

/// Generate the model; `cornucopia` picks the cornucopia profile, otherwise
/// the plan-less (SeaORM) path runs.
async fn generate(cornucopia: bool) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("domains.toml");
    let classifier = root.path().join("classifier.toml");
    let profiles = root.path().join("profiles.toml");
    let mox = root.path().join("model/staff.mox");
    fs::write(&config, DOMAINS_TOML).unwrap();
    fs::write(&classifier, CLASSIFIER_TOML).unwrap();
    fs::write(&profiles, PROFILES_TOML).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    fs::write(&mox, MODEL_MOX).unwrap();
    let output = root.path().join("generated-out");
    let mox_files = vec![mox];
    let missing_profiles = root.path().join("no-profiles.toml");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            classifier: Some(classifier.as_path()),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: if cornucopia {
                "cornucopia-clear"
            } else {
                "default"
            },
            // A nonexistent path runs the plan-less (all generators) path.
            profiles_config_path: Some(if cornucopia {
                profiles.clone()
            } else {
                missing_profiles
            }),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    (root, output)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// Find the one emitted file whose path ends with `suffix`.
fn find_emitted(dir: &Path, suffix: &str) -> PathBuf {
    let mut stack = vec![dir.to_path_buf()];
    let mut hits = Vec::new();
    while let Some(next) = stack.pop() {
        for entry in fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                hits.push(path);
            }
        }
    }
    assert_eq!(hits.len(), 1, "exactly one `{suffix}`: {hits:#?}");
    hits.pop().unwrap()
}

/// The text of the `--! {name} ...` statement: its annotation line and body.
fn statement<'a>(sql: &'a str, name: &str) -> &'a str {
    let start = sql
        .find(&format!("--! {name} "))
        .unwrap_or_else(|| panic!("missing `--! {name}`:\n{sql}"));
    let rest = &sql[start..];
    &rest[..=rest.find(';').expect("terminated")]
}

/// The SeaORM update's range `SET` clause: the `format!` literal the emitted
/// repository pushes for `effective_period`.
fn seaorm_range_clause(repository: &str) -> String {
    let marker = "set_clauses.push(format!(\"effective_period = ";
    let start = repository
        .find(marker)
        .unwrap_or_else(|| panic!("no range SET clause:\n{repository}"))
        + "set_clauses.push(format!(\"".len();
    let rest = &repository[start..];
    rest[..rest.find("\", ").expect("format literal ends")].replace("\\\"", "\"")
}

#[tokio::test(flavor = "multi_thread")]
async fn optional_update_fields_are_merge_patch_fields() {
    let (_root, output) = generate(true).await;
    let update = read(&find_emitted(&output, "src/staff/employment/dto_update.rs"));
    for needle in [
        "pub note: Option<Option<String>>,",
        "pub valid_to: Option<Option<chrono::NaiveDate>>,",
        "deserialize_with = \"crate::patch::some\"",
        "pub title: Option<String>,",
        "pub valid_from: Option<chrono::NaiveDate>,",
    ] {
        assert!(update.contains(needle), "missing `{needle}`:\n{update}");
    }
    let lib = read(&output.join("src/lib.rs"));
    assert!(lib.contains("pub mod patch;"), "{lib}");
    assert!(
        read(&output.join("src/patch.rs")).contains("pub fn some<'de, D, T>"),
        "the shared patch module"
    );
    let sql = read(&output.join("queries/staff/employment.sql"));
    let update_sql = statement(&sql, "update_employment");
    assert!(
        update_sql.contains("note?, note_clear,")
            && update_sql.contains("valid_to?, valid_to_clear)"),
        "{update_sql}"
    );

    let (_root, seaorm) = generate(false).await;
    let repository = read(&find_emitted(
        &seaorm,
        "staff/employment/repository_impl.rs",
    ));
    assert!(
        repository.contains("if let Some(v) = cmd.note { model.note = Set(v); }"),
        "{repository}"
    );
    assert!(
        seaorm_range_clause(&repository).contains("CASE WHEN ${}::boolean THEN ${}::date"),
        "{repository}"
    );
}

/// Rewrite `:name` placeholders to `$n` in first-occurrence order (what
/// cornucopia does), returning the SQL and the parameter order.
fn positional(statement: &str) -> (String, Vec<String>) {
    let body: String = statement
        .lines()
        .filter(|l| !l.starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");
    let body = body.trim().trim_end_matches(';').to_string();
    let mut order: Vec<String> = Vec::new();
    let mut out = String::new();
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let prev_colon = i > 0 && chars[i - 1] == ':';
        let next_ident = chars
            .get(i + 1)
            .is_some_and(|n| n.is_ascii_alphabetic() || *n == '_');
        if c == ':' && !prev_colon && chars.get(i + 1) != Some(&':') && next_ident {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_ascii_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            let name: String = chars[i + 1..j].iter().collect();
            let n = match order.iter().position(|p| *p == name) {
                Some(n) => n + 1,
                None => {
                    order.push(name);
                    order.len()
                }
            };
            out.push_str(&format!("${n}"));
            i = j;
        } else {
            out.push(c);
            i += 1;
        }
    }
    (out, order)
}

const BOOTSTRAP: &str = r#"
CREATE EXTENSION IF NOT EXISTS pgcrypto;
DO $$
BEGIN
    PERFORM pg_advisory_xact_lock(999100001);
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'app_user') THEN
        CREATE ROLE app_user NOLOGIN;
    END IF;
    IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'api_key') THEN
        CREATE ROLE api_key NOLOGIN;
    END IF;
END $$;
CREATE OR REPLACE FUNCTION public.get_current_org_id()
RETURNS uuid AS $$
BEGIN
  RETURN nullif(current_setting('app.organization_id', true), '')::uuid;
END;
$$ LANGUAGE plpgsql STABLE;
"#;

async fn connect(url: &str) -> Client {
    let (client, connection) = tokio_postgres::connect(url, tokio_postgres::NoTls)
        .await
        .unwrap_or_else(|e| panic!("connect to {url}: {e}"));
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
}

/// One request to the emitted cornucopia update. `None` = the key is
/// absent; `Some(None)` = `null`; `Some(Some(v))` = a value.
struct Patch {
    note: Option<Option<&'static str>>,
    valid_to: Option<Option<&'static str>>,
}

async fn stored(client: &Client, id: Uuid) -> (Option<String>, String) {
    let row = client
        .query_one(
            "SELECT note, effective_period::text FROM \"staff\".\"employment\" WHERE id = $1",
            &[&id],
        )
        .await
        .unwrap();
    (row.get(0), row.get(1))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Postgres (DATABASE_URL or the docker fallback); see the module docs"]
async fn null_clears_and_absent_keeps_in_postgres() {
    let (_root, output) = generate(true).await;
    let sql = read(&output.join("queries/staff/employment.sql"));
    let (update_sql, order) = positional(statement(&sql, "update_employment"));
    assert_eq!(
        order,
        [
            "note",
            "note_clear",
            "title",
            "valid_from",
            "valid_to",
            "valid_to_clear",
            "id"
        ],
        "first-occurrence order of the update placeholders"
    );

    let base = resolve_base_target()
        .await
        .expect("resolve a Postgres base target (DATABASE_URL or the docker fallback)");
    let db = GateDb::create(base).await.expect("per-run database");
    let client = connect(&db.url()).await;
    client.batch_execute(BOOTSTRAP).await.expect("bootstrap");
    let table = find_emitted(&output.join("migrations"), "_staff_employment.sql");
    client
        .batch_execute(&read(&table))
        .await
        .unwrap_or_else(|e| panic!("apply {}: {e:?}", table.display()));

    let org = Uuid::new_v4();
    client
        .batch_execute(&format!("SET app.organization_id = '{org}';"))
        .await
        .unwrap();
    let id = Uuid::new_v4();
    client
        .execute(
            "INSERT INTO \"staff\".\"employment\" (id, platform_organization_id, title, note, effective_period) \
             VALUES ($1, $2, 'engineer', 'probation', '[2026-01-01,2026-06-30)')",
            &[&id, &org],
        )
        .await
        .expect("seed");

    let run = |patch: Patch| {
        let client = &client;
        let update_sql = &update_sql;
        async move {
            let title: Option<String> = None;
            let note: Option<String> = patch.note.flatten().map(str::to_string);
            let note_clear = matches!(patch.note, Some(None));
            let valid_from: Option<String> = None;
            let valid_to: Option<String> = patch.valid_to.flatten().map(str::to_string);
            let valid_to_clear = matches!(patch.valid_to, Some(None));
            let params: [&(dyn ToSql + Sync); 7] = [
                &note,
                &note_clear,
                &title,
                &valid_from,
                &valid_to,
                &valid_to_clear,
                &id,
            ];
            client
                .execute(update_sql.as_str(), &params)
                .await
                .unwrap_or_else(|e| panic!("update: {e:?}\n{update_sql}"));
        }
    };

    // Absent keys keep both values.
    run(Patch {
        note: None,
        valid_to: None,
    })
    .await;
    assert_eq!(
        stored(&client, id).await,
        (Some("probation".into()), "[2026-01-01,2026-06-30)".into())
    );

    // `null` clears the note and opens the range; the start is kept.
    run(Patch {
        note: Some(None),
        valid_to: Some(None),
    })
    .await;
    assert_eq!(stored(&client, id).await, (None, "[2026-01-01,)".into()));

    // A value sets the end again.
    run(Patch {
        note: Some(Some("permanent")),
        valid_to: Some(Some("2026-12-31")),
    })
    .await;
    assert_eq!(
        stored(&client, id).await,
        (Some("permanent".into()), "[2026-01-01,2026-12-31)".into())
    );

    // The SeaORM leg: the emitted range clause, bound as the repository
    // binds it (start, then the end's present flag and value).
    let (_seaorm_root, seaorm) = generate(false).await;
    let repository = read(&find_emitted(
        &seaorm,
        "staff/employment/repository_impl.rs",
    ));
    let clause = seaorm_range_clause(&repository);
    // Fill the three `${}` binds with literals, in bind order.
    let seaorm_update = |start: &str, present: &str, end: &str| {
        let mut filled = clause.clone();
        for literal in [start, present, end] {
            filled = filled.replacen("${}", literal, 1);
        }
        let statement = format!("UPDATE \"staff\".\"employment\" SET {filled} WHERE id = '{id}'");
        let client = &client;
        async move {
            client
                .batch_execute(&statement)
                .await
                .unwrap_or_else(|e| panic!("seaorm update: {e:?}\n{statement}"));
        }
    };
    seaorm_update("NULL", "false", "NULL").await;
    assert_eq!(stored(&client, id).await.1, "[2026-01-01,2026-12-31)");
    seaorm_update("NULL", "true", "NULL").await;
    assert_eq!(stored(&client, id).await.1, "[2026-01-01,)");
}
