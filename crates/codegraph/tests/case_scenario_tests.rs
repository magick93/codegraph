//! Generated case scenario tests (issue #880, epic #872 C8) — node-free
//! emission pins over the real driver.
//!
//! The scenarios themselves are DERIVED from each case's definition graph
//! (`codegraph_generate::cases::scenarios`, whose in-crate KATs pin the
//! derivation) and RUN by `case_runtime_compile_tests`, which compiles the
//! emitted file into its scratch crate and asserts every scenario passes
//! against the real cmmn-rs engine. These pins hold the emission contract:
//! the file lands at the app root's `tests/` (so the generated app's own
//! `cargo test` runs it), it names the app's library crate, it carries the
//! issue's example scenario, and a case-free app emits nothing.

use std::path::{Path, PathBuf};

use tempfile::TempDir;

mod case_runtime_support;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/case_runtime")
}

fn write_fixture() -> TempDir {
    let root = tempfile::tempdir().unwrap();
    for file in [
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
    ] {
        std::fs::copy(fixture_dir().join(file), root.path().join(file)).unwrap();
    }
    std::fs::create_dir_all(root.path().join("tables")).unwrap();
    std::fs::copy(
        fixture_dir().join("tables/refund-authority.md"),
        root.path().join("tables/refund-authority.md"),
    )
    .unwrap();
    root
}

async fn run(root: &Path, output: &Path, mox: &[PathBuf], ddd: &[PathBuf]) {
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
        mox_files: mox,
        rosetta_files: &[],
        ddd_files: ddd,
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
    .expect("the fixture generates");
}

/// Every emitted file whose path ends with `suffix`.
fn find(output: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut stack = vec![output.to_path_buf()];
    let mut found = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.to_string_lossy().ends_with(suffix) {
                found.push(path);
            }
        }
    }
    found
}

#[tokio::test]
async fn scenario_tests_land_beside_the_app_and_carry_the_derived_scenarios() {
    let root = write_fixture();
    case_runtime_support::patch_support_for_generation(root.path());
    let output = root.path().join("out");
    run(
        root.path(),
        &output,
        &[
            root.path().join("lending.mox"),
            root.path().join("support.mox"),
        ],
        &[
            root.path().join("lending.ddd"),
            root.path().join("support.ddd"),
        ],
    )
    .await;

    let module = find(&output, "src/cases/mod.rs");
    assert_eq!(module.len(), 1, "one case runtime: {module:?}");
    let app_dir = module[0]
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .unwrap();
    let scenarios = std::fs::read_to_string(app_dir.join("tests/case_scenarios.rs"))
        .expect("tests/case_scenarios.rs lands at the app root (the app's own `cargo test`)");
    let cargo = std::fs::read_to_string(app_dir.join("Cargo.toml")).unwrap();
    let lib_name = cargo
        .lines()
        .skip_while(|line| line.trim() != "[lib]")
        .find_map(|line| line.strip_prefix("name = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("the app's [lib] name");
    assert!(
        scenarios.contains(&format!("\nuse {lib_name} as app;\n")),
        "the scenarios name the app's library crate `{lib_name}`"
    );
    assert!(
        !cargo.contains("autotests = false"),
        "tests/*.rs is auto-discovered"
    );

    for name in [
        "fn commercial_loan_milestone_application_ready_entry_0()",
        "fn commercial_loan_required_score_application()",
        "fn commercial_loan_entry_score_application_when_holds()",
        "fn commercial_loan_entry_score_application_when_fails()",
        "fn commercial_loan_milestone_assessment_complete_entry_0()",
        "fn refund_desk_required_assess_refund()",
        "fn refund_desk_entry_assess_refund_when_holds()",
        "fn refund_desk_entry_assess_refund_when_fails()",
        "fn refund_desk_required_assess_authority()",
        "fn refund_desk_milestone_refund_settled_entry_0()",
        "fn refund_desk_required_close_ticket()",
        "fn refund_desk_milestone_ticket_settled_entry_0()",
        "fn refund_desk_discretionary_approve_refund()",
        "fn refund_desk_discretionary_escalate()",
    ] {
        assert!(scenarios.contains(name), "missing `{name}`");
    }
    // The issue's example: completing `ReviewTicket` enables `AssessRefund`
    // only while `decision == null` — the failing leg writes `decision`
    // while `AssessRefund` is armed.
    let failing = scenarios
        .split("fn refund_desk_entry_assess_refund_when_fails()")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .unwrap();
    for needle in [
        "watchers: &[\"AssessRefund\"],\n                item: \"decision\",\n                transition: \"Create\",",
        "scenario.assert_completed(\"ReviewTicket\");",
        "scenario.assert_waiting(\"AssessRefund\");",
    ] {
        assert!(
            failing.contains(needle),
            "missing `{needle}` in:\n{failing}"
        );
    }
    // The run's omissions are listed in the file, never silently dropped.
    assert!(scenarios.contains("//! Not derived for `RefundDesk`:"));
    assert!(scenarios.contains("`decision` is constrained by another criterion of the drive too"));
    // Over the generated runtime and an in-memory repository.
    assert!(scenarios.contains("runtime\n            .service_with(case, repository)"));
    assert!(scenarios.contains("impl CaseRepository for InMemory"));
}

/// Byte identity for case-free apps: no scenario file, no `tests/` entry.
#[tokio::test]
async fn a_case_free_app_emits_no_scenario_tests() {
    let root = write_fixture();
    let output = root.path().join("out-none");
    run(
        root.path(),
        &output,
        &[root.path().join("lending.mox")],
        &[],
    )
    .await;
    assert!(
        find(&output, "src/app_state.rs").len() == 1,
        "the app generated"
    );
    assert!(
        find(&output, "case_scenarios.rs").is_empty(),
        "a case-free app carries no scenario tests"
    );
}

/// Issue #880 review: a `tests/case_scenarios.rs` from a run that carried
/// cases is swept when the next run into the SAME tree carries none — it
/// would otherwise keep compiling against a case plane that is gone.
#[tokio::test]
async fn regenerating_without_cases_sweeps_the_stale_scenarios() {
    let root = write_fixture();
    case_runtime_support::patch_support_for_generation(root.path());
    let output = root.path().join("out");
    run(
        root.path(),
        &output,
        &[
            root.path().join("lending.mox"),
            root.path().join("support.mox"),
        ],
        &[
            root.path().join("lending.ddd"),
            root.path().join("support.ddd"),
        ],
    )
    .await;
    let emitted = find(&output, "tests/case_scenarios.rs");
    assert_eq!(emitted.len(), 1, "the first run emits the scenarios");
    // Removing every case while the committed cases.lock.json still pins
    // deployed versions is refused (CV1, issue #881); no instance runs in
    // this test, so the lock entries are pruned — the documented manual step.
    std::fs::remove_file(root.path().join("cases.lock.json"))
        .expect("the first run wrote the lock");
    run(
        root.path(),
        &output,
        &[root.path().join("lending.mox")],
        &[],
    )
    .await;
    assert!(
        !emitted[0].exists(),
        "the case-free regeneration sweeps {}",
        emitted[0].display()
    );
}
