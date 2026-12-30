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
//!   every filter combination (equality × date / integer range windows,
//!   issue #1001) that `count` is the true filtered count and that pages
//!   0..n of 10 partition exactly the filtered rows:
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

type Date wraps String { format "date" }

class ShiftType {
    String status
    Date day
    Long minutes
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
filter_fields = ["status", "worker_id", "day", "minutes"]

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
ux_rules = true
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
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: &mox_files,
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profile_name: PROFILE,
            profiles_config_path: Some(profiles.clone()),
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

/// Every list/count filter parameter, in placeholder order: equality per
/// filter field, `__gte/__lte/__gt/__lt` after each orderable one (issue
/// #1001), then the nested child filter.
const FILTER_PARAMS: [&str; 13] = [
    "f_day",
    "f_day__gte",
    "f_day__lte",
    "f_day__gt",
    "f_day__lt",
    "f_minutes",
    "f_minutes__gte",
    "f_minutes__lte",
    "f_minutes__gt",
    "f_minutes__lt",
    "f_status",
    "f_worker_id",
    "f_breaks__cover_id",
];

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
            list.contains("ORDER BY \"created_at\" DESC, \"id\" DESC\nLIMIT"),
            "the page order ends with the unique id (issue #1144):\n{list}"
        );
        assert!(
            list.contains("EXISTS (SELECT 1 FROM \"roster\".\"shift_breaks\" _c"),
            "the nested filter is an EXISTS on the child table:\n{list}"
        );
        assert!(
            list.contains("(:f_day__gte::text IS NULL OR \"day\" >= :f_day__gte::text::date)")
                && list.contains(
                    "(:f_minutes__lt::text IS NULL OR \"minutes\" < :f_minutes__lt::text::int8)"
                ),
            "orderable filters take range operators (issue #1001):\n{list}"
        );
    }
    // `?sort=` (issue #1153): its own statement, one CASE pair per sortable
    // column, `id` last.
    let sorted = statement(&sql, "list_shift_sorted");
    assert!(
        sorted.starts_with(&format!(
            "--! list_shift_sorted ({params}, include_deleted, sort, descending, page_size, offset)"
        )),
        "the sorted list takes every filter:\n{sorted}"
    );
    assert!(
        sorted.contains(
            "CASE WHEN :sort::text = 'minutes' AND NOT :descending::bool THEN \"minutes\" END ASC,"
        ) && sorted.contains(
            "CASE WHEN :sort::text = 'minutes' AND :descending::bool THEN \"minutes\" END DESC,"
        ) && sorted.contains("\"id\" ASC\nLIMIT"),
        "{sorted}"
    );
    assert!(
        !sql.contains("--! filter_"),
        "no per-filter id queries remain:\n{sql}"
    );

    let adapter = read(&find_emitted(
        &output,
        "domain/roster/shift/cornucopia_repository_impl.rs",
    ));
    let list = adapter_method(&adapter, "list");
    let binds = FILTER_PARAMS.map(|p| format!("&{p}")).join(", ");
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
        list.contains(&format!(
            "list_shift_sorted().bind(db, {binds}, &include_deleted, &sort, &descending, &page_size_i, &offset)"
        )),
        "a sorted request runs the sorted statement:\n{list}"
    );
    assert!(
        list.contains("let f_day__gte: Option<String> = filters.get(\"day[gte]\").cloned();"),
        "a range operator reaches the adapter as `field[op]`:\n{list}"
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
    /// ISO `YYYY-MM-DD`, so string order is date order.
    day: String,
    minutes: i64,
    covers: Vec<Uuid>,
}

/// A filter combination: parameter name → value (absent = NULL bind).
type Filter = std::collections::BTreeMap<&'static str, String>;

fn matches(shift: &Shift, filter: &Filter) -> bool {
    filter.iter().all(|(param, v)| {
        let minutes = || v.parse::<i64>().expect("numeric operand");
        match *param {
            "f_status" => v == shift.status,
            "f_worker_id" => *v == shift.worker.to_string(),
            "f_breaks__cover_id" => shift.covers.iter().any(|c| c.to_string() == *v),
            "f_day" => shift.day == *v,
            "f_day__gte" => shift.day >= *v,
            "f_day__lte" => shift.day <= *v,
            "f_day__gt" => shift.day > *v,
            "f_day__lt" => shift.day < *v,
            "f_minutes" => shift.minutes == minutes(),
            "f_minutes__gte" => shift.minutes >= minutes(),
            "f_minutes__lte" => shift.minutes <= minutes(),
            "f_minutes__gt" => shift.minutes > minutes(),
            "f_minutes__lt" => shift.minutes < minutes(),
            other => panic!("unknown filter parameter `{other}`"),
        }
    })
}

/// The filter's value per [`FILTER_PARAMS`] entry (None = NULL bind).
fn filter_values(filter: &Filter) -> Vec<Option<String>> {
    FILTER_PARAMS
        .iter()
        .map(|p| filter.get(p).cloned())
        .collect()
}

/// Bind `values` (by parameter name) plus paging in the statement's order.
fn args<'a>(
    order: &[String],
    values: &'a [Option<String>],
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
                    &values[at]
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
    let mut expected_list_order: Vec<&str> = FILTER_PARAMS.to_vec();
    expected_list_order.extend(["page_size", "offset"]);
    assert_eq!(
        list_order, expected_list_order,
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
    // One transaction, so every shift shares one `created_at` and only the
    // `id` tiebreaker keeps the pages disjoint (issue #1144).
    client.batch_execute("BEGIN").await.unwrap();
    for (w, worker) in workers.iter().enumerate() {
        for s in 0..SHIFTS_PER_WORKER {
            let shift = Shift {
                id: Uuid::new_v4(),
                status: if s % 2 == 0 { "open" } else { "closed" },
                worker: *worker,
                day: format!("2026-01-{:02}", s + 1),
                minutes: 30 * (s as i64 % 6),
                covers: if s % 3 == 0 {
                    vec![workers[(w + 1) % WORKERS]]
                } else {
                    Vec::new()
                },
            };
            client
                .execute(
                    "INSERT INTO \"roster\".\"shift\" (id, platform_organization_id, status, worker_id, day, minutes) VALUES ($1, $2, $3, $4, $5::text::date, $6::int8)",
                    &[&shift.id, &org, &shift.status, worker, &shift.day, &shift.minutes],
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
    client.batch_execute("COMMIT").await.unwrap();
    let stamps: i64 = client
        .query_one(
            "SELECT COUNT(DISTINCT created_at) FROM \"roster\".\"shift\"",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(stamps, 1, "the seeded shifts must tie on created_at");

    // ── Every combination of: no filter / a value per equality filter ×
    // a range window (issue #1001) ──
    let statuses = [None, Some("open"), Some("closed")];
    let refs: Vec<Option<String>> = std::iter::once(None)
        .chain(workers.iter().map(|w| Some(w.to_string())))
        .collect();
    let windows: [&[(&'static str, &str)]; 5] = [
        &[],
        &[("f_day__gte", "2026-01-05"), ("f_day__lt", "2026-01-15")],
        &[("f_minutes__gt", "30"), ("f_minutes__lte", "90")],
        &[("f_day__lte", "2026-01-05"), ("f_minutes__gte", "90")],
        &[("f_day", "2026-01-07")],
    ];
    let mut combinations = 0;
    for status in &statuses {
        for worker in &refs {
            for cover in &refs {
                for window in &windows {
                    let mut filter = Filter::new();
                    if let Some(v) = status {
                        filter.insert("f_status", v.to_string());
                    }
                    if let Some(v) = worker {
                        filter.insert("f_worker_id", v.clone());
                    }
                    if let Some(v) = cover {
                        filter.insert("f_breaks__cover_id", v.clone());
                    }
                    for (param, v) in window.iter() {
                        filter.insert(param, v.to_string());
                    }
                    let values = filter_values(&filter);
                    let expected: BTreeSet<Uuid> = shifts
                        .iter()
                        .filter(|s| matches(s, &filter))
                        .map(|s| s.id)
                        .collect();

                    let zero = 0i64;
                    let count_args = args(&count_order, &values, &PAGE_SIZE, &zero);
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
                        let list_args = args(&list_order, &values, &PAGE_SIZE, &offset);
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
    }
    assert!(shifts.iter().all(|s| matches(s, &Filter::new())));
    for window in &windows[1..] {
        let mut filter = Filter::new();
        for (param, v) in window.iter() {
            filter.insert(param, v.to_string());
        }
        let n = shifts.iter().filter(|s| matches(s, &filter)).count();
        assert!(
            n > 0 && n < shifts.len(),
            "range window {window:?} must select a strict subset ({n})"
        );
    }
    sorted_pages_follow_the_column(&client, &sql, &shifts).await;
    println!(
        "[filters] {combinations} filter combinations over {} shifts: counts and pages match",
        shifts.len()
    );

    drop(client);
    db.cleanup().await;
}

/// `?sort=minutes` both ways (issue #1153): pages follow the column, ties
/// fall back to `id`, and a filter still applies.
async fn sorted_pages_follow_the_column(client: &Client, sql: &str, shifts: &[Shift]) {
    let (sorted_sql, order) = positional(statement(sql, "list_shift_sorted"));
    let mut expected_order: Vec<&str> = FILTER_PARAMS.to_vec();
    expected_order.extend([
        "include_deleted",
        "sort",
        "descending",
        "page_size",
        "offset",
    ]);
    assert_eq!(order, expected_order, "the adapter's bind order");
    let filter = Filter::from([("f_status", "open".to_string())]);
    let values = filter_values(&filter);
    for descending in [false, true] {
        let mut expected: Vec<&Shift> = shifts.iter().filter(|s| matches(s, &filter)).collect();
        expected.sort_by(|a, b| {
            let by_minutes = a.minutes.cmp(&b.minutes);
            let by_minutes = if descending {
                by_minutes.reverse()
            } else {
                by_minutes
            };
            by_minutes.then(a.id.cmp(&b.id))
        });
        let mut seen = Vec::new();
        for page in 0..10i64 {
            let offset = page * 7;
            let mut binds: Vec<&(dyn ToSql + Sync)> =
                values.iter().map(|v| v as &(dyn ToSql + Sync)).collect();
            binds.extend([
                &false as &(dyn ToSql + Sync),
                &"minutes",
                &descending,
                &7i64,
                &offset,
            ]);
            let rows = client.query(&sorted_sql, &binds).await.expect("sorted");
            seen.extend(rows.iter().map(|r| r.get::<_, Uuid>("id")));
        }
        let expected: Vec<Uuid> = expected.iter().map(|s| s.id).collect();
        assert_eq!(seen, expected, "descending = {descending}");
    }
}
