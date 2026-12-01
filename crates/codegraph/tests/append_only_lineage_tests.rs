//! Append-only lineage on the cornucopia provider (issue #284 slice B
//! part 2).
//!
//! The SeaORM half is COMPILED by
//! `repository_compile_tests::append_only_lineage_plane_compiles`. The
//! cornucopia CRUD halves have no scratch-crate pin of their own (their
//! compile coverage is `worker_wasm_compile_tests`, whose hand-stubbed
//! fixture carries no append-only entity — a recorded follow-up), so this
//! node-free pin holds the contract the compiler would: every lineage
//! query the adapter calls is a `--!` query the emitted SQL declares,
//! called with exactly the header's parameter count, and the adapter file
//! parses.

use std::fs;
use std::path::{Path, PathBuf};

const MODEL_MOX: &str = r#"
package ledger

class AccountType {
    String name
}

class NoteType {
    String text
}

class SnapshotType {
    String label
    refers AccountType [1..1] account
    contains NoteType[] notes
}
"#;

const DOMAINS_TOML: &str = r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.ledger]
label = "Ledger"
schema_dir = "ledger"
postgres_schema = "ledger"

[domains.ledger.entity_config.SnapshotType]
operations = ["create", "read", "list"]
"#;

const PROFILES_TOML: &str = r#"
[profiles.lineage.meta]
name = "lineage"
version = "1.0.0"
description = "append-only lineage on cornucopia"

[profiles.lineage.features]
persistence_provider = "cornucopia"
deployment_topology = "monolith"

[profiles.lineage.api]
generators = [
    "ddl", "cornucopia_queries", "cornucopia_repo", "dto", "repository",
    "command", "query", "handler", "domain_types_dto", "errors", "router",
    "cornucopia_config", "domain_types_scaffold", "codelist",
]
output = "generated/"
"#;

async fn generate(root: &Path) -> PathBuf {
    fs::write(root.join("domains.toml"), DOMAINS_TOML).unwrap();
    fs::write(root.join("profiles.toml"), PROFILES_TOML).unwrap();
    fs::write(root.join("ledger.mox"), MODEL_MOX).unwrap();
    let output = root.join("generated");
    let mox = vec![root.join("ledger.mox")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output: &output,
        extension_points_path: None,
        profile_name: "lineage",
        variant: None,
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox,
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
    output
}

/// The first file under `dir` whose name satisfies `pred`.
fn find_file(dir: &Path, pred: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(found) = find_file(&path, pred) {
                return Some(found);
            }
        } else if pred(&path) {
            return Some(path);
        }
    }
    None
}

/// `--! name (a, b?) : (...)` → `(name, param count)`.
fn sql_queries(sql: &str) -> Vec<(String, usize)> {
    sql.lines()
        .filter_map(|line| line.strip_prefix("--! "))
        .map(|header| {
            let name = header
                .split([' ', '('])
                .next()
                .unwrap_or_default()
                .to_string();
            let params = header
                .split_once('(')
                .filter(|_| {
                    !header
                        .trim_start_matches(&name)
                        .trim_start()
                        .starts_with(':')
                })
                .and_then(|(_, rest)| rest.split_once(')'))
                .map(|(inner, _)| inner.split(',').filter(|p| !p.trim().is_empty()).count())
                .unwrap_or(0);
            (name, params)
        })
        .collect()
}

/// Every `{name}().bind(db_or_tx, args…)` call in `src` → `(name, arg count)`.
fn adapter_calls(src: &str, names: &[&str]) -> Vec<(String, usize)> {
    let mut calls = Vec::new();
    for name in names {
        let needle = format!("::{name}().bind(");
        for (i, _) in src.match_indices(&needle) {
            // Count top-level commas up to the balancing `)` (bind
            // expressions carry their own parentheses).
            let rest = &src[i + needle.len()..];
            let (mut depth, mut args) = (0usize, 1usize);
            for c in rest.chars() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' if depth == 0 => break,
                    ')' | ']' | '}' => depth -= 1,
                    ',' if depth == 0 => args += 1,
                    _ => {}
                }
            }
            // The first argument is the client; the rest are the binds.
            calls.push((name.to_string(), args - 1));
        }
    }
    calls
}

#[tokio::test]
async fn cornucopia_lineage_adapter_calls_the_emitted_lineage_queries() {
    let dir = tempfile::tempdir().unwrap();
    let output = generate(dir.path()).await;

    let sql_path = find_file(&output, &|p| {
        p.extension().is_some_and(|x| x == "sql")
            && p.to_string_lossy().contains("queries")
            && p.file_stem().is_some_and(|s| s == "snapshot")
    })
    .expect("snapshot cornucopia SQL");
    let sql = fs::read_to_string(&sql_path).unwrap();
    let queries = sql_queries(&sql);
    let declared = |name: &str| queries.iter().find(|(n, _)| n == name).map(|(_, p)| *p);

    let lineage = [
        "create_successor_snapshot",
        "successors_of_snapshot",
        "latest_for_root_snapshot",
        "as_of_snapshot",
    ];
    for name in lineage {
        assert!(declared(name).is_some(), "SQL lacks --! {name}:\n{sql}");
    }
    assert!(
        sql.contains("\"predecessor_id\" = :predecessor_id")
            && sql.contains("\"account_id\" = :account_id")
            && sql.contains(":as_of::text::timestamptz"),
        "{sql}"
    );
    // create_successor = create + the trailing lineage pointer.
    assert_eq!(
        declared("create_successor_snapshot"),
        declared("create_snapshot").map(|n| n + 1),
        "create_successor binds create's params plus predecessor_id:\n{sql}"
    );

    let adapter_path = find_file(&output, &|p| {
        p.file_name()
            .is_some_and(|n| n == "cornucopia_repository_impl.rs")
            && p.to_string_lossy().contains("snapshot")
    })
    .expect("snapshot cornucopia adapter");
    let adapter = fs::read_to_string(&adapter_path).unwrap();
    syn::parse_file(&adapter).unwrap_or_else(|e| panic!("adapter must parse: {e}\n{adapter}"));
    for method in [
        "async fn create_successor(",
        "async fn successors_of(",
        "async fn latest_for_root(",
        "async fn as_of(",
    ] {
        assert!(adapter.contains(method), "adapter lacks {method}");
    }
    let calls = adapter_calls(&adapter, &lineage);
    assert_eq!(
        calls.len(),
        lineage.len(),
        "one call per lineage query: {calls:?}"
    );
    for (name, binds) in calls {
        assert_eq!(
            Some(binds),
            declared(&name),
            "{name} is called with {binds} bind(s) but its header declares {:?}",
            declared(&name)
        );
    }

    // The mutable account carries no lineage surface on either half.
    let account_sql = find_file(&output, &|p| {
        p.extension().is_some_and(|x| x == "sql")
            && p.to_string_lossy().contains("queries")
            && p.file_stem().is_some_and(|s| s == "account")
    })
    .expect("account SQL");
    let account_sql = fs::read_to_string(account_sql).unwrap();
    assert!(!account_sql.contains("successor"), "{account_sql}");
}
