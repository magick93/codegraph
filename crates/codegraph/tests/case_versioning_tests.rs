//! Case versioning through the driver (issue #881, epic #872 C9) — node-free.
//!
//! The generator keeps EVERY deployed case definition: the first run writes
//! a `cases.lock.json` beside `domains.toml`; a later run classifies each changed
//! case against the lock with the upstream CM7 classification
//! (`phero_backend_cmmn::compat::{classify, check_versions}`) and:
//!
//! - refuses a breaking change under an unchanged major (CV6), before any
//!   tree is written;
//! - refuses a breaking major bump with no declared migration, naming the
//!   `[[cases.migrations]]` declaration to add;
//! - accepts it once declared: both versions embedded, the lock appended,
//!   and the WRITE-ONCE migration hook scaffolded (a hand edit survives the
//!   next regeneration).
//!
//! The runtime half (two versions running side by side, the hook applied)
//! is `case_runtime_compile_tests` (`tests/case_versions.rs`).

use std::path::{Path, PathBuf};

mod case_runtime_support;
use case_runtime_support::patch_support_for_generation;

const FIXTURE_FILES: &[&str] = &[
    "lending.mox",
    "lending.ddd",
    "lending.evt",
    "lending.actor",
    "lending.cmmn",
    "support.mox",
    "support.ddd",
    "support.evt",
    "support.actor",
    "support.dmn",
    "support.cmmn",
    "domains.toml",
    "profiles.toml",
];

fn fixture(root: &Path) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime");
    for file in FIXTURE_FILES {
        std::fs::copy(dir.join(file), root.join(file)).unwrap();
    }
    std::fs::create_dir_all(root.join("tables")).unwrap();
    std::fs::copy(
        dir.join("tables/refund-authority.md"),
        root.join("tables/refund-authority.md"),
    )
    .unwrap();
    patch_support_for_generation(root);
}

async fn run(root: &Path, output: &Path) -> Result<(), String> {
    let mox_files = vec![root.join("lending.mox"), root.join("support.mox")];
    let ddd_files = vec![root.join("lending.ddd"), root.join("support.ddd")];
    codegraph::driver::run(codegraph::driver::RunArgs {
        integration_manifests: &[],
        schemas: None,
        classifier: None,
        config_path: &root.join("domains.toml"),
        output,
        extension_points_path: None,
        profile_name: "default",
        variant: None,
        profiles_config_path: Some(root.join("profiles.toml")),
        no_post_gen: true,
        template_dir: &[],
        ifml_files: &[],
        openapi_files: &[],
        mox_files: &mox_files,
        rosetta_files: &[],
        ddd_files: &ddd_files,
        evt_files: &[],
        deploy_files: &[],
        actor_files: &[],
        ifml_framework: &[],
        ifml_components: None,
        ifml_design_system: None,
        ux_rules: None,
        codegraph_rev: None,
        check: false,
    })
    .await
    .map_err(|error| error.to_string())
}

fn set_lending(root: &Path, version: &str, performer: &str) {
    let path = root.join("lending.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let base = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("version \""))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let patched = base
        .replace(
            "case CommercialLoan {\n",
            &format!("case CommercialLoan {{\n    version \"{version}\";\n"),
        )
        .replace(
            "            performer: relationship_manager;\n",
            &format!("            performer: {performer};\n"),
        );
    assert!(
        patched.contains(&format!("version \"{version}\"")),
        "{patched}"
    );
    std::fs::write(&path, patched).unwrap();
}

fn lock(root: &Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(root.join("cases.lock.json")).unwrap()).unwrap()
}

fn loan_versions(root: &Path) -> Vec<String> {
    lock(root)["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "CommercialLoan")
        .unwrap()["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|version| version["version"].as_str().unwrap_or("-").to_string())
        .collect()
}

/// The hook in the generated tree.
fn hook_path(output: &Path) -> PathBuf {
    output.join("src/cases/migrations/commercial_loan_1_0_0_2_0_0.rs")
}

/// The hook's source of truth, beside the lock (issue #881 review H1).
fn hook_source(root: &Path) -> PathBuf {
    root.join("case_migrations/commercial_loan_1_0_0_2_0_0.rs")
}

/// Four driver runs in one future exceed the 2 MiB test-thread stack (each
/// `driver::run` future is large), so the test drives them on a thread with
/// a 64 MiB stack.
#[test]
fn a_breaking_change_needs_a_major_bump_and_a_declared_migration() {
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(breaking_change_flow())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn breaking_change_flow() {
    let root = tempfile::tempdir().unwrap();
    fixture(root.path());
    let output = root.path().join("out");

    // v1: the first generation locks the definition.
    set_lending(root.path(), "1.0.0", "relationship_manager");
    run(root.path(), &output).await.expect("v1 generates");
    assert_eq!(loan_versions(root.path()), vec!["1.0.0"]);
    let v1_lock = std::fs::read_to_string(root.path().join("cases.lock.json")).unwrap();

    // A changed performer is BREAKING (CV4); under an unchanged major it is
    // a CV6 refusal — before any tree is written (the lock is untouched).
    set_lending(root.path(), "1.1.0", "credit_analyst");
    let refused = run(root.path(), &output).await.unwrap_err();
    assert!(refused.contains("case versioning"), "{refused}");
    assert!(refused.contains("(CV6)"), "{refused}");
    assert!(refused.contains("changed its performer"), "{refused}");
    assert_eq!(
        std::fs::read_to_string(root.path().join("cases.lock.json")).unwrap(),
        v1_lock,
        "a refused run writes nothing"
    );

    // A major bump without a declared migration: refused, naming the fix.
    set_lending(root.path(), "2.0.0", "credit_analyst");
    let refused = run(root.path(), &output).await.unwrap_err();
    assert!(refused.contains("BREAKING"), "{refused}");
    assert!(
        refused.contains(
            "[[cases.migrations]] case = \"CommercialLoan\" from = \"1.0.0\" to = \"2.0.0\""
        ),
        "{refused}"
    );
    assert!(!hook_path(&output).exists());

    // Declared: both versions embedded, the lock appended, the hook
    // scaffolded.
    let config = root.path().join("domains.toml");
    let mut domains = std::fs::read_to_string(&config).unwrap();
    domains.push_str(
        "\n[[cases.migrations]]\ncase = \"CommercialLoan\"\nfrom = \"1.0.0\"\nto = \"2.0.0\"\n",
    );
    std::fs::write(&config, domains).unwrap();
    run(root.path(), &output)
        .await
        .expect("the declared migration generates");
    assert_eq!(loan_versions(root.path()), vec!["1.0.0", "2.0.0"]);
    // Every case gets exactly ITS OWN hurl contract, from its latest
    // definition — an older version (here on the FIRST of the two designs)
    // never shifts the pairing (PR #927 review).
    let mut contracts: Vec<(String, String)> = std::fs::read_dir(output.join("hurl"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().contains("_cases_"))
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().to_string(),
                std::fs::read_to_string(entry.path()).unwrap(),
            )
        })
        .collect();
    contracts.sort();
    let names: Vec<&str> = contracts.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(
        names,
        vec!["70_cases_commercial_loan.hurl", "71_cases_refund_desk.hurl"],
        "one contract per case, none for an older version"
    );
    assert!(
        contracts[0].1.contains("cases/CommercialLoan"),
        "{}",
        contracts[0].1
    );
    assert!(!contracts[0].1.contains("RefundDesk"), "{}", contracts[0].1);
    assert!(
        contracts[1].1.contains("cases/RefundDesk"),
        "{}",
        contracts[1].1
    );
    assert!(
        !contracts[1].1.contains("CommercialLoan"),
        "{}",
        contracts[1].1
    );
    let module = std::fs::read_to_string(output.join("src/cases/mod.rs")).unwrap();
    assert!(module.contains("pub mod migrations;"), "{module}");
    assert!(
        module.contains("release: Some(\"1.0.0\"),\n        latest: false,"),
        "{module}"
    );
    assert!(
        module.contains("release: Some(\"2.0.0\"),\n        latest: true,"),
        "{module}"
    );
    let hook = std::fs::read_to_string(hook_path(&output)).expect("the hook is scaffolded");
    assert!(
        hook.contains("CV4 breaking: task 'VerifyBorrower' changed its performer"),
        "{hook}"
    );
    assert!(
        hook.contains("pub fn migrate(instance: CaseInstance)"),
        "{hook}"
    );
    let registry = std::fs::read_to_string(output.join("src/cases/migrations/mod.rs")).unwrap();
    assert!(
        registry.contains("pub mod commercial_loan_1_0_0_2_0_0;"),
        "{registry}"
    );
    assert!(
        std::fs::read_dir(output.join("src/cases/definitions"))
            .unwrap()
            .flatten()
            .filter(|entry| entry
                .file_name()
                .to_string_lossy()
                .starts_with("commercial_loan"))
            .count()
            == 2,
        "both CommercialLoan definitions embedded"
    );
    assert!(
        output
            .join("migrations/024400_case_versioning_audit.sql")
            .is_file()
    );

    // The lock and the hook's source live BESIDE domains.toml, not in the
    // generated tree: a hand edit of the source survives a WIPE of the whole
    // output (a fresh clone, `testkit clean`, a gate's tree reset), and an
    // unchanged model keeps the same lock.
    assert_eq!(
        std::fs::read_to_string(hook_source(root.path())).unwrap(),
        hook,
        "the scaffold is written to the source beside the lock"
    );
    let edited = format!("{hook}\n// hand-edited\n");
    std::fs::write(hook_source(root.path()), &edited).unwrap();
    let lock_before = std::fs::read_to_string(root.path().join("cases.lock.json")).unwrap();
    std::fs::remove_dir_all(&output).unwrap();
    run(root.path(), &output)
        .await
        .expect("regenerates into a wiped tree");
    assert_eq!(std::fs::read_to_string(hook_path(&output)).unwrap(), edited);
    assert_eq!(
        loan_versions(root.path()),
        vec!["1.0.0", "2.0.0"],
        "the lock survived"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("cases.lock.json")).unwrap(),
        lock_before
    );
}

/// Doctor (issue #881 review H1): owned cases with no lock beside
/// `domains.toml` while `generated/` already carries a case plane is a WARN
/// (its deployed definitions are unknown); a first generation is an INFO; a
/// present lock passes.
#[test]
fn doctor_warns_on_a_missing_lock_only_over_a_previous_generation() {
    use codegraph::init::commands::check_cases_lock;
    let root = tempfile::tempdir().unwrap();
    assert_eq!(
        check_cases_lock(root.path()),
        0,
        "a first generation is an INFO"
    );
    std::fs::create_dir_all(root.path().join("generated/src/cases")).unwrap();
    std::fs::write(root.path().join("generated/src/cases/mod.rs"), "").unwrap();
    assert_eq!(
        check_cases_lock(root.path()),
        1,
        "a previous generation without a lock WARNs"
    );
    std::fs::write(root.path().join("cases.lock.json"), "{}").unwrap();
    assert_eq!(check_cases_lock(root.path()), 0, "a present lock passes");
}
