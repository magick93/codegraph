//! Every plane addresses a nested entity by the route the router mounts.
//!
//! `codegraph_generate::route_topology` owns the nesting rule. These pins run
//! the whole pipeline over a model whose parent has a configured
//! `path_segment` and is itself referenced by another entity, the two shapes
//! on which the planes used to disagree with the router.

use std::fs;
use std::path::Path;

const MOX: &str = r#"package payroll

/// A pay calendar: it holds pay runs, but config does not nest them.
class Calendar {
    String name
    contains PayRun[] runs
}

/// A pay run.
class PayRun {
    String title
    refers PayRunLine[] lines opposite payRun
}

/// One line of a pay run.
class PayRunLine {
    String lineCode
    refers PayRun[0..1] payRun opposite lines
}
"#;

const DOMAINS: &str = r#"
[defaults]
type_suffix = "Type"
operations = ["create", "read", "update", "delete", "list"]

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
entities = ["Calendar", "PayRun", "PayRunLine"]

[domains.payroll.entity_config.PayRun]
path_segment = "runs"

[domains.payroll.entity_config.PayRunLine]
role = "child"
parent = "PayRun"
parent_ref = "pay_run_id"
"#;

async fn generate(domains: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("domains.toml");
    let mox = dir.path().join("payroll.mox");
    fs::write(&config, domains).unwrap();
    fs::write(&mox, MOX).unwrap();
    let output = dir.path().join("out");
    codegraph::driver::run(codegraph::driver::RunArgs {
        config_path: &config,
        output: &output,
        sources: codegraph::driver::SourceArgs {
            mox_files: std::slice::from_ref(&mox),
            ..Default::default()
        },
        generation: codegraph::driver::GenerationArgs::default(),
        execution: codegraph::driver::ExecutionArgs {
            profiles_config_path: Some(dir.path().join("absent.toml")),
            no_post_gen: true,
            ..Default::default()
        },
    })
    .await
    .expect("generation must succeed");
    dir
}

fn read(dir: &tempfile::TempDir, rel: &str) -> String {
    let path = dir.path().join("out").join(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The `path = "…"` values of a handler's utoipa annotations.
fn documented_paths(handler: &str) -> Vec<&str> {
    handler
        .lines()
        .filter_map(|line| line.trim().strip_prefix("path = \"")?.split('"').next())
        .collect()
}

#[tokio::test]
async fn child_handlers_document_the_mounted_path() {
    let dir = generate(DOMAINS).await;
    let router = read(&dir, "src/api/payroll/router.rs");
    assert!(
        router.contains(".nest(\"/runs\", pay_run_routes())"),
        "{router}"
    );
    assert!(
        router.contains(".nest(\"/{run_id}/pay-run-line\", pay_run_line_routes())"),
        "{router}"
    );

    let handler = read(&dir, "src/api/payroll/pay_run_line_handler.rs");
    let paths = documented_paths(&handler);
    assert!(!paths.is_empty(), "{handler}");
    for path in paths {
        assert!(
            path.starts_with("/api/v1/payroll/runs/{run_id}/pay-run-line"),
            "documented {path}, but the router mounts /runs/{{run_id}}/pay-run-line"
        );
    }
}

/// `PayRun` has no role, so the router mounts it at the domain level although
/// `Calendar` contains it. Its child's route therefore carries two ids; a
/// handler extracting three answers every request with an error.
#[tokio::test]
async fn a_contained_parent_without_a_role_adds_no_path_parameter() {
    let dir = generate(DOMAINS).await;
    let handler = read(&dir, "src/api/payroll/pay_run_line_handler.rs");
    assert!(
        handler.contains("Path((parent_id, id)): Path<(Uuid, Uuid)>"),
        "{handler}"
    );
    assert!(!handler.contains("_grandparent_id"), "{handler}");
}

/// Links in the parent's responses follow the child's configured segment.
#[tokio::test]
async fn parent_links_use_the_childs_configured_segment() {
    let domains = DOMAINS.replace(
        "parent_ref = \"pay_run_id\"",
        "parent_ref = \"pay_run_id\"\npath_segment = \"lines\"",
    );
    let dir = generate(&domains).await;
    let router = read(&dir, "src/api/payroll/router.rs");
    assert!(router.contains("/{run_id}/lines"), "{router}");
    let parent = read(&dir, "src/api/payroll/pay_run_handler.rs");
    assert!(
        parent.contains("\"lines\"") && !parent.contains("\"pay-run-line\""),
        "{parent}"
    );
}

/// The UI nests its pages by the same topology.
#[tokio::test]
async fn ui_pages_nest_like_the_router() {
    let dir = generate(DOMAINS).await;
    let routes = dir.path().join("out/ui/src/routes");
    let mut dirs = Vec::new();
    collect_dirs(&routes, &mut dirs);
    let lines: Vec<&String> = dirs
        .iter()
        .filter(|d| d.contains("/(app)/") && d.ends_with("/pay-run-line"))
        .collect();
    assert!(!lines.is_empty(), "{dirs:?}");
    for line in lines {
        assert!(
            line.ends_with("(app)/payroll/runs/[run_id]/pay-run-line"),
            "{dirs:#?}"
        );
    }
}

fn collect_dirs(root: &Path, out: &mut Vec<String>) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.path().is_dir() {
            out.push(entry.path().to_string_lossy().replace('\\', "/"));
            collect_dirs(&entry.path(), out);
        }
    }
}
