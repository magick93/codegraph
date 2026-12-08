//! Cornucopia list filters run in SQL (issue #999).
//!
//! The cornucopia `list` used to page the unfiltered table and drop
//! non-matching rows in memory, while `count` ignored the filters: with any
//! filter set, `total` was the org-wide count and pages came back short or
//! empty. Every filter is now a nullable parameter of both `list_{e}` and
//! `count_{e}` (`(:f_x::text IS NULL OR "col" = :f_x::text::cast)`, nested
//! filters as `EXISTS`), and the adapter binds them in the placeholder
//! first-occurrence order. Pages are 0-based (`OFFSET page * page_size`).
//!
//! # What runs
//!
//! * `list_and_count_carry_every_filter` (PR CI, node- and DB-free):
//!   generates a model with a text filter (`status`), a ref filter
//!   (`worker_id`) and a nested child-table filter (`breaks.cover_id`)
//!   through the real driver, and pins that list and count take the same
//!   nullable parameters and that the adapter filters nothing in memory.
//! * `filtered_pages_partition_the_filtered_set` (`#[ignore]`, Postgres):
//!   applies the emitted DDL, seeds 3 workers × 25 shifts, and asserts for
//!   every filter combination that `count` is the true filtered count and
//!   that pages 0..n of 10 partition exactly the filtered rows:
//!
//! ```bash
//! cargo test -p codegraph --test cornucopia_list_filter_tests -- --ignored --nocapture
//! ```

mod test_framework;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use test_framework::postgres::{GateDb, resolve_base_target};
use tokio_postgres::Client;
use tokio_postgres::types::ToSql;
use uuid::Uuid;

const MODEL_MOX: &str = r#"
package roster

class WorkerType {
    String name
}

class ShiftType {
    String status
    refers WorkerType [1..1] worker
    contains ShiftBreakType[0..*] breaks
}

class ShiftBreakType {
    String kind
    refers WorkerType [0..1] cover
}
"#;
const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.roster]
label = "Roster"
schema_dir = "roster"
postgres_schema = "roster"

[domains.roster.entity_config.ShiftType]
role = "root"
filter_fields = ["status", "worker_id"]

[domains.roster.entity_config.WorkerType]
role = "root"
"#;

const PROFILES_TOML: &str = r#"
[profiles.cornucopia-filters.meta]
name = "cornucopia-filters"
version = "1.0.0"
description = "cornucopia list filters in SQL"

[profiles.cornucopia-filters.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.cornucopia-filters.api]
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

const PROFILE: &str = "cornucopia-filters";

async fn generate() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("domains.toml");
    let profiles = root.path().join("profiles.toml");
    let mox = root.path().join("model/roster.mox");
    fs::write(&config, DOMAINS_TOML).unwrap();
    fs::write(&profiles, PROFILES_TOML).unwrap();
    fs::create_dir_all(root.path().join("model")).unwrap();
    fs::write(&mox, MODEL_MOX).unwrap();
    let output = root.path().join("generated-out");
    let mox_files = vec![mox];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &config,
        output: &output,
        extension_points_path: None,
        profile_name: PROFILE,
        variant: None,
        profiles_config_path: Some(profiles.clone()),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &[],
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        codegraph_rev: None,
        check: false,
        ux_rules: None,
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
    assert_eq!(
        hits.len(),
        1,
        "exactly one `{suffix}` under {}: {hits:#?}",
        dir.display()
    );
    hits.pop().unwrap()
}

/// One trait method of the emitted adapter, from its signature through its
/// closing brace at method indentation.
fn adapter_method(adapter: &str, method: &str) -> String {
    let start = adapter
        .find(&format!("    async fn {method}("))
        .unwrap_or_else(|| panic!("the adapter must emit `{method}`:\n{adapter}"));
    let rest = &adapter[start..];
    let end = rest
        .find("\n    }\n")
        .unwrap_or_else(|| panic!("`{method}` must close:\n{rest}"));
    rest[..end].to_string()
}

const FILTER_PARAMS: [&str; 3] = ["f_status", "f_worker_id", "f_breaks__cover_id"];

/// The text of the `--! {name} ...` statement: its annotation line and body.
fn statement<'a>(sql: &'a str, name: &str) -> &'a str {
    let start = sql
        .find(&format!("--! {name} "))
        .unwrap_or_else(|| panic!("missing `--! {name}`:\n{sql}"));
    let rest = &sql[start..];
    &rest[..=rest.find(';').expect("terminated")]
}

#[tokio::test]
async fn list_and_count_carry_every_filter() {
    let (_root, output) = generate().await;
    let sql = read(&output.join("queries/roster/shift.sql"));
    let params = FILTER_PARAMS.map(|p| format!("{p}?")).join(", ");
    for suffix in ["", "_including_deleted"] {
        let list = statement(&sql, &format!("list_shift{suffix}"));
        assert!(
            list.starts_with(&format!(
                "--! list_shift{suffix} ({params}, offset, page_size)"
            )),
            "the list takes every filter:\n{list}"
        );
        let count = statement(&sql, &format!("count_shift{suffix}"));
        assert!(
            count.starts_with(&format!("--! count_shift{suffix} ({params}) : (count)")),
            "the count takes the list's filters:\n{count}"
        );
        for param in FILTER_PARAMS {
            let null_arm = format!("(:{param}::text IS NULL OR ");
            assert!(list.contains(&null_arm), "{param} in the list:\n{list}");
            assert!(count.contains(&null_arm), "{param} in the count:\n{count}");
        }
        assert!(
            list.contains("EXISTS (SELECT 1 FROM \"roster\".\"shift_breaks\" _c"),
            "the nested filter is an EXISTS on the child table:\n{list}"
        );
    }
    assert!(
        !sql.contains("--! filter_"),
        "no per-filter id queries remain:\n{sql}"
    );

    let adapter = read(&find_emitted(
        &output,
        "domain/roster/shift/cornucopia_repository_impl.rs",
    ));
    let list = adapter_method(&adapter, "list");
    let binds = "&f_status, &f_worker_id, &f_breaks__cover_id";
    assert!(
        list.contains(&format!("count_shift().bind(db, {binds})")),
        "the count binds every filter:\n{list}"
    );
    assert!(
        list.contains(&format!(
            "list_shift().bind(db, {binds}, &page_size_i, &offset)"
        )),
        "the list binds every filter, then page_size and offset:\n{list}"
    );
    assert!(
        list.contains("page.saturating_mul(page_size)"),
        "pages are 0-based:\n{list}"
    );
    assert!(
        !list.contains("items.len()"),
        "total is the filtered count, never the page length:\n{list}"
    );
}

// ── Postgres leg ──

/// Replace each named parameter by `$n`, numbered by first occurrence (the
/// numbering cornucopia uses), and return the SQL with the parameter order.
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

/// Apply the bootstrap + the emitted `worker` and `shift` table DDL (the
/// latter creates the contained `shift_breaks` child table).
async fn apply_tables(client: &Client, migrations: &Path) {
    client.batch_execute(BOOTSTRAP).await.expect("bootstrap");
    let mut files: Vec<PathBuf> = fs::read_dir(migrations)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    for suffix in ["_roster_worker.sql", "_roster_shift.sql"] {
        let path = files
            .iter()
            .find(|p| p.to_string_lossy().ends_with(suffix))
            .unwrap_or_else(|| panic!("no emitted `{suffix}` in {files:#?}"));
        client
            .batch_execute(&read(path))
            .await
            .unwrap_or_else(|e| panic!("apply {}: {e:?}", path.display()));
    }
}

/// One seeded shift and the values its filters see.
struct Shift {
    id: Uuid,
    status: &'static str,
    worker: Uuid,
    covers: Vec<Uuid>,
}

fn matches(shift: &Shift, filter: &[Option<String>; 3]) -> bool {
    let [status, worker, cover] = filter;
    status.as_deref().is_none_or(|s| s == shift.status)
        && worker
            .as_deref()
            .is_none_or(|w| w == shift.worker.to_string())
        && cover
            .as_deref()
            .is_none_or(|c| shift.covers.iter().any(|v| v.to_string() == c))
}

/// Bind `filter` (by parameter name) plus paging in the statement's order.
fn args<'a>(
    order: &[String],
    filter: &'a [Option<String>; 3],
    page_size: &'a i64,
    offset: &'a i64,
) -> Vec<&'a (dyn ToSql + Sync)> {
    order
        .iter()
        .map(|name| -> &'a (dyn ToSql + Sync) {
            match name.as_str() {
                "page_size" => page_size,
                "offset" => offset,
                other => {
                    let at = FILTER_PARAMS
                        .iter()
                        .position(|p| *p == other)
                        .unwrap_or_else(|| panic!("unexpected parameter `{other}`"));
                    &filter[at]
                }
            }
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL or the docker fallback); see the module docs"]
async fn filtered_pages_partition_the_filtered_set() {
    const WORKERS: usize = 3;
    const SHIFTS_PER_WORKER: usize = 25;
    const PAGE_SIZE: i64 = 10;

    let (_root, output) = generate().await;
    let sql = read(&output.join("queries/roster/shift.sql"));
    let (list_sql, list_order) = positional(statement(&sql, "list_shift"));
    let (count_sql, count_order) = positional(statement(&sql, "count_shift"));
    assert_eq!(
        list_order,
        [
            "f_status",
            "f_worker_id",
            "f_breaks__cover_id",
            "page_size",
            "offset"
        ],
        "first-occurrence order of the list placeholders"
    );
    assert_eq!(count_order, FILTER_PARAMS, "count placeholders");

    let base = resolve_base_target()
        .await
        .expect("resolve a Postgres base target (DATABASE_URL or the docker fallback)");
    let db = GateDb::create(base).await.expect("per-run database");
    let client = connect(&db.url()).await;
    apply_tables(&client, &output.join("migrations")).await;

    // ── Seed: 3 workers × 25 shifts; every 3rd shift has a break covered by
    // the next worker; every other shift is "open".
    let org = Uuid::new_v4();
    client
        .batch_execute(&format!("SET app.organization_id = '{org}';"))
        .await
        .unwrap();
    let workers: Vec<Uuid> = (0..WORKERS).map(|_| Uuid::new_v4()).collect();
    for (w, worker) in workers.iter().enumerate() {
        client
            .execute(
                "INSERT INTO \"roster\".\"worker\" (id, platform_organization_id, name) VALUES ($1, $2, $3)",
                &[worker, &org, &format!("worker {w}")],
            )
            .await
            .expect("seed worker");
    }
    let mut shifts = Vec::new();
    for (w, worker) in workers.iter().enumerate() {
        for s in 0..SHIFTS_PER_WORKER {
            let shift = Shift {
                id: Uuid::new_v4(),
                status: if s % 2 == 0 { "open" } else { "closed" },
                worker: *worker,
                covers: if s % 3 == 0 {
                    vec![workers[(w + 1) % WORKERS]]
                } else {
                    Vec::new()
                },
            };
            client
                .execute(
                    "INSERT INTO \"roster\".\"shift\" (id, platform_organization_id, status, worker_id) VALUES ($1, $2, $3, $4)",
                    &[&shift.id, &org, &shift.status, worker],
                )
                .await
                .expect("seed shift");
            for cover in &shift.covers {
                client
                    .execute(
                        "INSERT INTO \"roster\".\"shift_breaks\" (id, shift_id, kind, cover_id) VALUES ($1, $2, $3, $4)",
                        &[&Uuid::new_v4(), &shift.id, &"lunch", cover],
                    )
                    .await
                    .expect("seed break");
            }
            shifts.push(shift);
        }
    }

    // ── Every combination of: no filter / a value per filter ──
    let statuses = [None, Some("open".to_string()), Some("closed".to_string())];
    let refs: Vec<Option<String>> = std::iter::once(None)
        .chain(workers.iter().map(|w| Some(w.to_string())))
        .collect();
    let mut combinations = 0;
    for status in &statuses {
        for worker in &refs {
            for cover in &refs {
                let filter = [status.clone(), worker.clone(), cover.clone()];
                let expected: BTreeSet<Uuid> = shifts
                    .iter()
                    .filter(|s| matches(s, &filter))
                    .map(|s| s.id)
                    .collect();

                let zero = 0i64;
                let count_args = args(&count_order, &filter, &PAGE_SIZE, &zero);
                let count: i64 = client
                    .query_one(&count_sql, &count_args)
                    .await
                    .expect("count")
                    .get("count");
                assert_eq!(
                    count as usize,
                    expected.len(),
                    "count is the filtered count for {filter:?}"
                );

                let mut seen = BTreeSet::new();
                let mut page = 0i64;
                loop {
                    let offset = page * PAGE_SIZE;
                    let list_args = args(&list_order, &filter, &PAGE_SIZE, &offset);
                    let rows = client.query(&list_sql, &list_args).await.expect("list");
                    assert!(rows.len() as i64 <= PAGE_SIZE);
                    for row in &rows {
                        let id: Uuid = row.get("id");
                        assert!(seen.insert(id), "page {page} repeats {id} for {filter:?}");
                    }
                    if (rows.len() as i64) < PAGE_SIZE {
                        break;
                    }
                    page += 1;
                }
                assert_eq!(
                    seen, expected,
                    "pages 0..={page} partition exactly the filtered rows for {filter:?}"
                );
                combinations += 1;
            }
        }
    }
    let all = [None, None, None];
    assert!(shifts.iter().all(|s| matches(s, &all)));
    println!(
        "[filters] {combinations} filter combinations over {} shifts: counts and pages match",
        shifts.len()
    );

    drop(client);
    db.cleanup().await;
}
