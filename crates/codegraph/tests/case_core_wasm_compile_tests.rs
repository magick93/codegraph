//! The wasm32 compile pin for the edge case engine (issue #936, part of
//! #917; the #551 policy).
//!
//! The Cloudflare Workflows case backend runs cmmn-rs compiled to
//! `wasm32-unknown-unknown` (the generated `cases-core` crate, W2 #930). The
//! W0 spike found the engine stack did not build for that target: crates.io
//! `dsntk 0.3.0` wraps Intel's C decimal library, its `isize`/`usize`
//! conversions were 64-bit only, the Java evaluator pulled
//! `reqwest::blocking`, and `uuid` had no wasm randomness source. Upstream
//! fixed all four: `yestechgroup/dsntk-rs@a7352b9` (a pure-Rust decimal128
//! backend on wasm32), `yestechgroup/cmmn-rs@30245e0` (the fork, plus
//! `uuid/js` on wasm32) and `yestechgroup/pherolang@ff6dd74` (the same
//! dsntk rev for `phero-backend-dmn`).
//!
//! This gate keeps it that way. It builds a scratch crate on exactly the
//! pins the emitted `Cargo.toml` carries (read from
//! `templates/scaffold/cargo_toml.tera`, so a pin move cannot leave the gate
//! behind) that links `cmmn-core`, `cmmn-json`, `cmmn-engine` and
//! `phero-backend-dmn`, then:
//!
//! 1. asserts the resolved lock carries exactly ONE `dsntk-feel` (the fork):
//!    two would mean a crate in the stack fell back to crates.io dsntk;
//! 2. `cargo check`s it natively and for `wasm32-unknown-unknown`.
//!
//! Teeth: the scratch crate is then made to depend on crates.io
//! `dsntk-feel 0.3.0` directly, and the wasm32 check must REJECT it, so a
//! regression to the C decimal library cannot pass.
//!
//! Ignored by default: it fetches git deps and compiles the engine stack for
//! two targets. It runs in the CI lane that installs the wasm32 target:
//!
//! ```bash
//! cargo test -p codegraph --test case_core_wasm_compile_tests -- --ignored --nocapture
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

const CMMN_GIT: &str = "https://github.com/yestechgroup/cmmn-rs";
const PHERO_GIT: &str = "https://github.com/yestechgroup/pherolang.git";

fn template() -> String {
    std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../codegraph-generate/templates/scaffold/cargo_toml.tera"),
    )
    .expect("the scaffold Cargo.toml template must be readable")
}

/// The `rev` the emitted `Cargo.toml` pins for `crate_name`.
fn emitted_rev(template: &str, crate_name: &str) -> String {
    let line = template
        .lines()
        .find(|line| line.starts_with(&format!("{crate_name} = ")))
        .unwrap_or_else(|| panic!("the emitted Cargo.toml no longer pins {crate_name}"));
    let rest = line
        .split("rev = \"")
        .nth(1)
        .unwrap_or_else(|| panic!("{crate_name} is not pinned by rev: {line}"));
    rest.split('"').next().unwrap().to_string()
}

#[test]
fn the_emitted_engine_pins_are_full_revs() {
    let template = template();
    for name in ["cmmn-core", "cmmn-json", "cmmn-engine", "phero-backend-dmn"] {
        let rev = emitted_rev(&template, name);
        assert!(
            rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()),
            "{name} must be pinned to a full commit sha, got {rev}"
        );
    }
    let cmmn = emitted_rev(&template, "cmmn-engine");
    for name in ["cmmn-core", "cmmn-json"] {
        assert_eq!(
            emitted_rev(&template, name),
            cmmn,
            "{name} must share cmmn-engine's rev"
        );
    }
}

const LIB_RS: &str = r#"//! The wasm32 surface `cases-core` (W2 #930) builds on.

pub use cmmn_core;
pub use phero_backend_dmn::DecisionEngine;

/// Parse a lowered definition and build the engine over it, the `start`
/// path's first two steps.
pub fn engine(definition_json: &str) -> Result<cmmn_engine::CaseEngine, String> {
    let definition =
        cmmn_json::parse_case_definition(definition_json).map_err(|e| e.to_string())?;
    cmmn_engine::CaseEngine::new(definition).map_err(|e| e.to_string())
}

/// Build the DMN evaluator a decision task runs (dsntk, pure-Rust decimals
/// on wasm32).
pub fn decisions(
    model: &phero_ir::dmn::DmnModel,
    tables: &[(String, String)],
) -> Result<DecisionEngine, String> {
    DecisionEngine::new(model, tables).map_err(|e| e.to_string())
}
"#;

fn manifest(cmmn_rev: &str, phero_rev: &str, extra: &str) -> String {
    format!(
        "[package]\n\
         name = \"case-core-wasm-pin\"\n\
         version = \"0.0.0\"\n\
         edition = \"2024\"\n\
         publish = false\n\
         \n\
         [workspace]\n\
         \n\
         [lib]\n\
         path = \"src/lib.rs\"\n\
         \n\
         [dependencies]\n\
         cmmn-core = {{ git = \"{CMMN_GIT}\", rev = \"{cmmn_rev}\" }}\n\
         cmmn-json = {{ git = \"{CMMN_GIT}\", rev = \"{cmmn_rev}\" }}\n\
         cmmn-engine = {{ git = \"{CMMN_GIT}\", rev = \"{cmmn_rev}\" }}\n\
         phero-ir = {{ git = \"{PHERO_GIT}\", rev = \"{phero_rev}\" }}\n\
         phero-backend-dmn = {{ git = \"{PHERO_GIT}\", rev = \"{phero_rev}\" }}\n\
         {extra}"
    )
}

fn cargo(root: &Path, target_dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new("cargo")
        .args(args)
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .expect("cargo must run")
}

fn report(out: &std::process::Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The `source` of every locked package called `name`.
fn locked_sources(lock: &str, name: &str) -> Vec<String> {
    lock.split("[[package]]")
        .filter(|block| block.contains(&format!("\nname = \"{name}\"\n")))
        .map(|block| {
            block
                .lines()
                .find_map(|line| line.strip_prefix("source = "))
                .unwrap_or("(path)")
                .trim_matches('"')
                .to_string()
        })
        .collect()
}

#[test]
#[ignore = "fetches git deps and compiles the engine stack for wasm32 (~2-4 min cold)"]
fn the_edge_engine_stack_builds_for_wasm32_on_one_dsntk() {
    let template = template();
    let cmmn_rev = emitted_rev(&template, "cmmn-engine");
    let phero_rev = emitted_rev(&template, "phero-backend-dmn");

    let scratch = tempfile::TempDir::new().unwrap();
    let root = scratch.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/lib.rs"), LIB_RS).unwrap();
    std::fs::write(root.join("Cargo.toml"), manifest(&cmmn_rev, &phero_rev, "")).unwrap();
    let target: PathBuf = std::env::temp_dir().join("case-core-wasm-compile-target");

    // 1. One dsntk in the tree.
    let out = cargo(root, &target, &["generate-lockfile"]);
    assert!(
        out.status.success(),
        "lock resolution failed:\n{}",
        report(&out)
    );
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
    let dsntk = locked_sources(&lock, "dsntk-feel");
    assert!(
        dsntk.len() == 1 && dsntk[0].contains("yestechgroup/dsntk-rs"),
        "the engine stack must resolve exactly one dsntk-feel, the fork: {dsntk:?}"
    );
    assert!(
        locked_sources(&lock, "dfp-number-sys").len() <= 1,
        "at most the native-only Intel backend may appear"
    );

    // 2. Native and wasm32.
    let out = cargo(root, &target, &["check", "--lib"]);
    assert!(
        out.status.success(),
        "native check failed:\n{}",
        report(&out)
    );
    let out = cargo(
        root,
        &target,
        &["check", "--lib", "--target", "wasm32-unknown-unknown"],
    );
    assert!(
        out.status.success(),
        "the edge engine stack must build for wasm32-unknown-unknown:\n{}",
        report(&out)
    );

    // Teeth: crates.io dsntk (Intel's C decimal library) must be rejected.
    std::fs::write(
        root.join("Cargo.toml"),
        manifest(&cmmn_rev, &phero_rev, "dsntk-feel = \"=0.3.0\"\n"),
    )
    .unwrap();
    let out = cargo(
        root,
        &target,
        &["check", "--lib", "--target", "wasm32-unknown-unknown"],
    );
    assert!(
        !out.status.success(),
        "the gate has no teeth: crates.io dsntk-feel 0.3.0 checked for wasm32"
    );
}
