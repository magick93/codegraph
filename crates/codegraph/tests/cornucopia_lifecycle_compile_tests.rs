//! Compile pin for the cornucopia half of the `.ddd` persistence lifecycle
//! (issue #1049, the #551 policy).
//!
//! The SeaORM half compiles in `repository_compile_tests` and
//! `service_ops_compile_gate`. The cornucopia half — the modeled-marker
//! CRUD SQL, the restore/purge plane (`lifecycle_state_{e}` probe,
//! `restore_{e}`, `purge_{e}` and their adapter methods), the propagation
//! queries (`propagate_{e}_{soft|hard}_{n}`) and the command methods —
//! compiles here against the REAL `cornucopia-queries` crate: its build
//! script runs cornucopia over the generated `queries/` against a database
//! migrated with the generated band, so a query the adapter calls with the
//! wrong name, arity or row type fails the check (a stub would only mirror
//! what the test author wrote).
//!
//! The fixture (`tests/fixtures/ddd_lifecycle`) generates with the
//! `workers-cornucopia` profile (workers ⇒ cornucopia); the `shop` worker
//! crate is checked natively. Ignored: needs Postgres and a cold build of
//! cornucopia + the worker dependencies (the ops lane).
//!
//! ```bash
//! cargo test -p codegraph --test cornucopia_lifecycle_compile_tests -- --ignored --nocapture
//! ```

#[path = "gate_reset.rs"]
mod gate_reset;

#[path = "test_framework/mod.rs"]
mod test_framework;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use test_framework::pgmq::apply_pgmq_band;
use test_framework::postgres::{GateDb, database_reachable, resolve_base_target};
use test_framework::process::have_tool;

const DOMAIN: &str = "shop";

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn workspace_root() -> PathBuf {
    manifest_dir().join("../..")
}

fn gate_root() -> PathBuf {
    manifest_dir().join("../../target/cornucopia-lifecycle-gate")
}

fn gate_app_dir() -> PathBuf {
    gate_root().join("app")
}

/// The cargo cache lives BESIDE the swept app tree (the #694 split).
fn gate_target_dir() -> PathBuf {
    gate_root().join("target")
}

/// The `workers-cornucopia` profile with path deps (the producer gates'
/// surgery: the profile already pins a `domain_types_base`, so it is
/// REPLACED — a duplicate key is a TOML parse error).
fn write_profiles(dir: &Path) -> PathBuf {
    let type_contracts = workspace_root().join("crates/codegraph-type-contracts");
    let mut text = fs::read_to_string(workspace_root().join("profiles.toml"))
        .expect("workspace profiles.toml");
    text = text.replace(
        "domain_types_base = \"crates/hr-domain-types\"",
        &format!(
            "domain_types_base = \"crates/domain-types\"\n\
             type_contracts_base = \"{}\"",
            type_contracts.display()
        ),
    );
    text = text.replace(
        "[profiles.workers-cornucopia.features]\n",
        "[profiles.workers-cornucopia.features]\ndependency_strategy = \"path\"\n",
    );
    // The worker lib declares the SeaORM entity module for its native
    // slice; the workers profile omits the generator (the wasm gate's
    // generator list carries it too).
    text = text.replace(
        "    \"ddl\", \"cornucopia_queries\", \"cornucopia_repo\",",
        "    \"ddl\", \"sea_orm_entity\", \"cornucopia_queries\", \"cornucopia_repo\",",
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

/// The worker crate's package name (`name = "…"` in its manifest).
fn worker_crate(output: &Path) -> String {
    let manifest = fs::read_to_string(output.join("workers").join(DOMAIN).join("Cargo.toml"))
        .expect("the shop worker manifest");
    manifest
        .lines()
        .find_map(|line| {
            line.trim()
                .strip_prefix("name = \"")
                .and_then(|rest| rest.strip_suffix('"'))
        })
        .expect("the worker package name")
        .to_string()
}

/// The emitted cornucopia surface the check is about to compile — pinned
/// first so a regression fails before any build spend.
fn assert_emitted_surface(output: &Path) {
    let invoice = fs::read_to_string(output.join("queries/shop/invoice.sql")).unwrap();
    for query in [
        "--! lifecycle_state_invoice (id) : (deleted)",
        "--! restore_invoice (id, state)",
        "--! propagate_invoice_soft_0 (id) : (found)",
    ] {
        assert!(invoice.contains(query), "missing `{query}`:\n{invoice}");
    }
    let order = fs::read_to_string(output.join("queries/shop/order.sql")).unwrap();
    for query in ["--! purge_order (id)", "--! propagate_order_soft_0 (id)"] {
        assert!(order.contains(query), "missing `{query}`:\n{order}");
    }
}

#[tokio::test]
#[ignore = "needs Postgres and a cold build of cornucopia + the worker crate"]
async fn cornucopia_lifecycle_plane_compiles_against_real_queries() {
    for tool in ["psql", "cargo"] {
        if !have_tool(tool) {
            println!("skipping: `{tool}` is not installed");
            return;
        }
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
    assert_emitted_surface(&output);

    let db = GateDb::create(base).await.expect("scratch database");
    db.apply_prelude().await.expect("prelude");
    let db_url = db.url();
    let scratch = codegraph_ops::pg::PgTarget::from_url(&db_url).expect("scratch target");
    let migrated = apply_pgmq_band(&db, &scratch, &output).await;

    let check = migrated.map(|()| {
        Command::new("cargo")
            .arg("check")
            .arg("-p")
            .arg(worker_crate(&output))
            .arg("--manifest-path")
            .arg(output.join("workers").join("Cargo.toml"))
            .env("CORNUCOPIA_DATABASE_URL", &db_url)
            .env("CARGO_TARGET_DIR", gate_target_dir())
            .env("CARGO_TERM_COLOR", "never")
            .output()
            .expect("failed to spawn cargo check")
    });
    db.cleanup().await;
    gate_reset::reclaim_build_cache_on_ci(&gate_target_dir());

    let out = check.expect("the generated migration band must apply");
    assert!(
        out.status.success(),
        "the cornucopia lifecycle plane must compile against the real queries:\n\
         --- stdout ---\n{}\n--- stderr ---\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}
