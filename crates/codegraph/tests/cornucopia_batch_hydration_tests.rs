//! Batched child hydration for the cornucopia repository plane (issue #997).
//!
//! Generated cornucopia adapters used to read an aggregate's child
//! collections with one statement per parent row, and its grandchildren with
//! one per child row. On Cloudflare Workers + Hyperdrive every statement is a
//! remote round trip (a few hundred ms), so a timecard list page of 184 rows
//! took minutes. The fix gives every child table, at any depth, a
//! `list_{e}_{child}_batch (parent_ids)` statement (`= ANY(...)`, keyed by
//! `batch_parent_id`), and the adapter loads each level once per page and
//! groups in memory.
//!
//! # What runs
//!
//! * `two_level_model_emits_constant_statement_hydration` (PR CI, node- and
//!   DB-free): generates a two-level `contains` aggregate (timecard → items →
//!   allowances, plus timecard → rates) through the real driver and pins
//!   that the emitted SQL carries a batched read per child table and that
//!   the emitted `list` / `find_by_id` issue no statement inside a row loop,
//!   so the number of statements is constant in the number of rows.
//! * `batched_reads_equal_per_parent_reads` (`#[ignore]`, Postgres): applies
//!   the emitted table DDL, seeds 200 roots × 5 items × 3 allowances (+ 2
//!   rates per root), and asserts that the three batched statements return
//!   exactly the rows the per-parent statements return, one statement per
//!   child table against 200 + 1000 + 200 per-parent ones:
//!
//! ```bash
//! cargo test -p codegraph --test cornucopia_batch_hydration_tests -- --ignored --nocapture
//! ```

mod test_framework;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use test_framework::postgres::{GateDb, resolve_base_target};
use tokio_postgres::Client;
use uuid::Uuid;

const MODEL_MOX: &str = r#"
package time

class TimecardType {
    String label
    contains TimecardItemType[0..*] items
    contains TimecardRateType[0..*] rates
}

class TimecardItemType {
    String note
    contains TimecardAllowanceType[0..*] allowances
}

class TimecardAllowanceType {
    String code
}

class TimecardRateType {
    String name
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.time]
label = "Time"
schema_dir = "time"
postgres_schema = "time"

[domains.time.entity_config.TimecardType]
role = "root"
"#;

const PROFILES_TOML: &str = r#"
[profiles.cornucopia-batch.meta]
name = "cornucopia-batch"
version = "1.0.0"
description = "cornucopia batched child hydration"

[profiles.cornucopia-batch.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.cornucopia-batch.api]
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

const PROFILE: &str = "cornucopia-batch";

async fn generate() -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let config = root.path().join("domains.toml");
    let profiles = root.path().join("profiles.toml");
    let mox = root.path().join("model/time.mox");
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

const BATCHES: [&str; 3] = [
    "list_timecard_timecard_items_batch",
    "list_timecard_timecard_items_allowances_batch",
    "list_timecard_timecard_rates_batch",
];

#[tokio::test]
async fn two_level_model_emits_constant_statement_hydration() {
    let (_root, output) = generate().await;

    let sql = read(&output.join("queries/time/timecard.sql"));
    for batch in BATCHES {
        let header = format!("--! {batch} (parent_ids) : (id, batch_parent_id");
        assert!(sql.contains(&header), "missing `{header}`:\n{sql}");
    }
    assert_eq!(
        sql.matches("= ANY(:parent_ids::uuid[])").count(),
        BATCHES.len(),
        "one batched read per child table:\n{sql}"
    );

    let adapter = read(&find_emitted(
        &output,
        "domain/time/timecard/cornucopia_repository_impl.rs",
    ));

    // LIST: the page, then each child level once — nothing in the row loop.
    let list = adapter_method(&adapter, "list");
    for (_, body) in list.split("for row in rows {").enumerate().skip(1) {
        // The loop body ends at the first `items.push(resp);` that follows.
        let loop_body = body.split("items.push(resp);").next().unwrap();
        assert!(
            !loop_body.contains(".bind(db"),
            "no statement may run inside the list row loop (issue #997):\n{list}"
        );
    }
    for batch in BATCHES {
        assert!(
            list.contains(&format!("timecard::{batch}().bind(db, &")),
            "the list reads `{batch}` once per page:\n{list}"
        );
    }

    // GET: each child table once, never once per child row.
    let find_by_id = adapter_method(&adapter, "find_by_id");
    for batch in BATCHES {
        let calls = find_by_id.matches(&format!("timecard::{batch}()")).count();
        assert!(calls >= 1, "find_by_id reads `{batch}`:\n{find_by_id}");
    }
    for per_parent in [
        "list_timecard_timecard_items()",
        "list_timecard_timecard_items_allowances()",
        "list_timecard_timecard_rates()",
    ] {
        assert!(
            !adapter.contains(per_parent),
            "the adapter no longer reads `{per_parent}` per parent:\n{adapter}"
        );
    }
}

// ── Postgres leg ──

#[derive(Debug)]
struct EmittedQuery {
    body: String,
}

/// Every `--!` statement of an emitted query file (comment lines dropped,
/// the terminating `;` stripped).
fn parse_emitted_queries(sql: &str) -> BTreeMap<String, EmittedQuery> {
    let mut out = BTreeMap::new();
    let mut lines = sql.lines();
    while let Some(line) = lines.next() {
        let Some(rest) = line.strip_prefix("--! ") else {
            continue;
        };
        let name = rest.split_whitespace().next().unwrap().to_string();
        let mut body = Vec::new();
        for raw in lines.by_ref() {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with("---") {
                continue;
            }
            body.push(trimmed.to_string());
            if trimmed.ends_with(';') {
                break;
            }
        }
        let body = body.join("\n");
        let body = body.strip_suffix(';').expect("terminated").to_string();
        out.insert(name, EmittedQuery { body });
    }
    out
}

/// Bind the statement's single named parameter positionally.
fn bind_one(query: &EmittedQuery, param: &str) -> String {
    let sql = query.body.replace(&format!(":{param}"), "$1");
    assert!(
        !sql.replace("::", "").contains(':'),
        "unsubstituted placeholder: {sql}"
    );
    sql
}

const BOOTSTRAP: &str = r#"
CREATE EXTENSION IF NOT EXISTS pgcrypto;
DO $$
BEGIN
    PERFORM pg_advisory_xact_lock(997100001);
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

/// Apply the bootstrap + the emitted `timecard` table DDL, which creates the
/// root AND its contained child tables at every depth (no RLS band: the owner
/// reads every row, which is what an equality check of two read shapes
/// needs).
async fn apply_tables(client: &Client, migrations: &Path) {
    client.batch_execute(BOOTSTRAP).await.expect("bootstrap");
    let mut files: Vec<PathBuf> = fs::read_dir(migrations)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    files.sort();
    let suffix = "_time_timecard.sql";
    let path = files
        .iter()
        .find(|p| p.to_string_lossy().ends_with(suffix))
        .unwrap_or_else(|| panic!("no emitted `{suffix}` in {files:#?}"));
    client
        .batch_execute(&read(path))
        .await
        .unwrap_or_else(|e| panic!("apply {}: {e:?}", path.display()));
}

/// The data columns a child row reads, as one comparable string per row.
fn row_key(row: &tokio_postgres::Row) -> String {
    let id: Uuid = row.get("id");
    let mut parts = vec![id.to_string()];
    for column in row.columns() {
        let name = column.name();
        if name == "id" || name == "batch_parent_id" {
            continue;
        }
        let value: Option<String> = row.try_get::<_, Option<String>>(name).unwrap_or_else(|_| {
            row.try_get::<_, Option<Uuid>>(name)
                .ok()
                .flatten()
                .map(|u| u.to_string())
        });
        parts.push(format!("{name}={value:?}"));
    }
    parts.join("|")
}

#[tokio::test]
#[ignore = "needs Postgres (DATABASE_URL or the docker fallback); see the module docs"]
async fn batched_reads_equal_per_parent_reads() {
    const ROOTS: usize = 200;
    const ITEMS: usize = 5;
    const ALLOWANCES: usize = 3;
    const RATES: usize = 2;

    let (_root, output) = generate().await;
    let queries = parse_emitted_queries(&read(&output.join("queries/time/timecard.sql")));
    let query = |name: &str| {
        queries
            .get(name)
            .unwrap_or_else(|| panic!("missing generated query {name}"))
    };

    let base = resolve_base_target()
        .await
        .expect("resolve a Postgres base target (DATABASE_URL or the docker fallback)");
    let db = GateDb::create(base).await.expect("per-run database");
    let client = connect(&db.url()).await;
    apply_tables(&client, &output.join("migrations")).await;

    // ── Seed through the emitted inserts' tables (owner, explicit tenant) ──
    let org = Uuid::new_v4();
    client
        .batch_execute(&format!("SET app.organization_id = '{org}';"))
        .await
        .unwrap();
    let mut roots = Vec::new();
    let mut items = Vec::new();
    for r in 0..ROOTS {
        let root = Uuid::new_v4();
        client
            .execute(
                "INSERT INTO \"time\".\"timecard\" (id, platform_organization_id, label) VALUES ($1, $2, $3)",
                &[&root, &org, &format!("card {r}")],
            )
            .await
            .expect("seed timecard");
        for i in 0..ITEMS {
            let item = Uuid::new_v4();
            client
                .execute(
                    "INSERT INTO \"time\".\"timecard_items\" (id, timecard_id, note) VALUES ($1, $2, $3)",
                    &[&item, &root, &format!("item {r}.{i}")],
                )
                .await
                .expect("seed item");
            for a in 0..ALLOWANCES {
                client
                    .execute(
                        "INSERT INTO \"time\".\"timecard_items_allowances\" (id, timecard_items_id, code) VALUES ($1, $2, $3)",
                        &[&Uuid::new_v4(), &item, &format!("A{r}.{i}.{a}")],
                    )
                    .await
                    .expect("seed allowance");
            }
            items.push(item);
        }
        for k in 0..RATES {
            client
                .execute(
                    "INSERT INTO \"time\".\"timecard_rates\" (id, timecard_id, name) VALUES ($1, $2, $3)",
                    &[&Uuid::new_v4(), &root, &format!("rate {r}.{k}")],
                )
                .await
                .expect("seed rate");
        }
        roots.push(root);
    }

    // ── Compare: one batched statement vs one statement per parent ──
    for (child, fk, parents, per_parent_rows) in [
        ("timecard_items", "timecard_id", &roots, ITEMS),
        (
            "timecard_items_allowances",
            "timecard_items_id",
            &items,
            ALLOWANCES,
        ),
        ("timecard_rates", "timecard_id", &roots, RATES),
    ] {
        let single = bind_one(query(&format!("list_timecard_{child}")), fk);
        let batch = bind_one(query(&format!("list_timecard_{child}_batch")), "parent_ids");

        let mut expected: BTreeMap<Uuid, BTreeSet<String>> = BTreeMap::new();
        for parent in parents.iter() {
            let rows = client
                .query(&single, &[parent])
                .await
                .expect("per-parent read");
            assert_eq!(rows.len(), per_parent_rows, "{child} seed per parent");
            expected.insert(*parent, rows.iter().map(row_key).collect());
        }

        let rows = client
            .query(&batch, &[&parents.as_slice()])
            .await
            .expect("batched read");
        let mut actual: BTreeMap<Uuid, BTreeSet<String>> = BTreeMap::new();
        for row in &rows {
            let parent: Uuid = row.get("batch_parent_id");
            actual.entry(parent).or_default().insert(row_key(row));
        }
        assert_eq!(
            actual, expected,
            "`list_timecard_{child}_batch` must group exactly the per-parent rows"
        );
        println!(
            "[batch] {child}: 1 statement for {} parents ({} rows) vs {} per-parent statements",
            parents.len(),
            rows.len(),
            parents.len()
        );
    }

    drop(client);
    db.cleanup().await;
}
