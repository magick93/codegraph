use std::collections::BTreeSet;

use super::*;

const ONBOARDING: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/onboarding.case.json");
const OFFBOARDING: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/offboarding.case.json");
const SUPPORT: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/support.case.json");

fn items(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[test]
fn onboarding_compiles_to_named_steps_that_read_as_the_plan() {
    let plan = compile_case("Onboarding", ONBOARDING).expect("onboarding compiles");
    let module = &plan.module;
    // Human tasks are named waits under their stage.
    for wait in [
        "rt.human(\"PreStart/SignAgreement\", \"SignAgreement\", \"newHire\")",
        "rt.human(\"PreStart/SetUpPay\", \"SetUpPay\", \"payroll\")",
        "rt.human(\"DayOne/Induction\", \"Induction\", \"manager\")",
    ] {
        assert!(module.contains(wait), "missing {wait}:\n{module}");
    }
    // Milestones are named steps; the AND join is a Promise.all.
    assert!(module.contains("await rt.milestone(\"PreStart/ReadyToStart\");"));
    assert!(module.contains(
        "await Promise.all([sig[\"AgreementSigned\"].done, sig[\"TaxCodeDeclared\"].done, \
         sig[\"PayReady\"].done]);"
    ));
    // The 14-day timer is a named sleep.
    assert!(module.contains("await rt.timer(\"PreStart/PreStartOverdue\", 1209600000);"));
    // ChaseOutstanding enters on the timer and exits on ReadyToStart: the
    // race is pinned by a named step.
    assert!(module.contains("rt.settle(\"PreStart/ChaseOutstanding:settled\""));
    // The #970 §1 criterion compiles to TS over the case file.
    assert!(
        module.contains(
            "rt.caseFile(\"sentry_ConfirmStart_exit_0\", \"worker\", \"update\", (file) => \
             field(file, \"worker\", [\"status\"]) === \"Active\")"
        ),
        "{module}"
    );
    assert!(module.contains("rt.listen(\"worker\", \"update\");"));
    // Planning tables: VerifyWorkRights is planned into PreStart.
    assert!(module.contains("rt.plan(\"PreStart\", [\"VerifyWorkRights\"]"));
    // No FEEL survives into the runtime.
    assert!(!module.contains(" = \"Active\""), "{module}");
    // PreStart enters on `worker.create`, ConfirmStart / Induction on
    // `worker.update`.
    assert_eq!(
        plan.case_file_keys,
        vec![
            ("worker".to_string(), "create".to_string()),
            ("worker".to_string(), "update".to_string())
        ]
    );
    assert!(plan.steps.contains(&"DayOne/ConfirmStart".to_string()));
}

#[test]
fn offboarding_compiles() {
    let plan = compile_case("Offboarding", OFFBOARDING).expect("offboarding compiles");
    assert!(
        plan.module
            .contains("rt.human(\"Exit/IncludeFinalPay\", \"IncludeFinalPay\", \"payroll\")")
    );
    // The Exit stage completes on its required items.
    assert!(
        plan.module
            .contains("// Completes when its required items have; its open tasks then close.")
    );
}

#[test]
fn constructs_outside_the_subset_are_refused_by_name() {
    // The support case drives automated tasks with a decision and a
    // host-raised listener: refusals name each construct.
    match compile_case("RefundDesk", SUPPORT) {
        Ok(_) => {}
        Err(refusals) => {
            assert!(!refusals.is_empty());
            for refusal in &refusals {
                assert!(!refusal.reason.is_empty(), "{refusal}");
            }
        }
    }
    let mut value: serde_json::Value = serde_json::from_str(OFFBOARDING).unwrap();
    value["plan_model"]["plan_items"]["Handover"]["control"] = serde_json::json!({
        "manual_activation_rule": null,
        "required_rule": null,
        "repetition_rule": {"condition": null}
    });
    let refusals = compile_case("Offboarding", &value.to_string()).unwrap_err();
    assert_eq!(refusals.len(), 1, "{refusals:?}");
    assert_eq!(refusals[0].at, "Handover");
    assert!(refusals[0].reason.contains("repetition"));
}

#[test]
fn conditions_compile_to_typescript() {
    let file = items(&["worker", "ticket"]);
    for (feel, ts) in [
        ("worker = {}", "absent(file, \"worker\")"),
        ("worker != {}", "!absent(file, \"worker\")"),
        ("count(ticket) > 0", "count(file, \"ticket\") > 0"),
        (
            "worker.status = \"Active\"",
            "field(file, \"worker\", [\"status\"]) === \"Active\"",
        ),
        (
            "worker.pay.cents != 0",
            "field(file, \"worker\", [\"pay\", \"cents\"]) !== 0",
        ),
        (
            "(worker != {}) and (ticket.state = \"Open\" or ticket.state = \"New\")",
            "(!absent(file, \"worker\")) && ((field(file, \"ticket\", [\"state\"]) === \"Open\") \
             || (field(file, \"ticket\", [\"state\"]) === \"New\"))",
        ),
    ] {
        assert_eq!(compile_condition(feel, &file).unwrap(), ts, "{feel}");
    }
    assert!(compile_condition("worker.status = Status.Active", &file).is_err());
    assert!(compile_condition("other.status = \"x\"", &file).is_err());
    assert!(compile_condition("worker.status > 3", &file).is_err());
}

#[test]
fn iso_durations() {
    assert_eq!(iso_millis("P14D").unwrap(), 14 * 86_400_000);
    assert_eq!(iso_millis("PT1H30M").unwrap(), 5_400_000);
    assert_eq!(iso_millis("P1DT2S").unwrap(), 86_402_000);
    assert!(iso_millis("P1M").is_err());
    assert!(iso_millis("14 days").is_err());
}

/// The compiled Onboarding and the runtime are checked in beside the
/// Workflows compile spike, which drives them end to end under the local
/// Workflows runtime (`case_workflows_compile_spike`). Re-bless with
/// `CASES_COMPILE_BLESS=1`.
#[test]
fn compiled_onboarding_matches_the_spike_golden() {
    let spike = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../codegraph/tests/fixtures/case_workflows_compile_spike/src");
    let plan = compile_case("Onboarding", ONBOARDING).expect("onboarding compiles");
    let golden = [
        (spike.join("compiled/onboarding.ts"), plan.module.clone()),
        (
            spike.join("runtime/compiled.ts"),
            COMPILED_RUNTIME_TS.to_string(),
        ),
    ];
    for (path, content) in golden {
        if std::env::var_os("CASES_COMPILE_BLESS").is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &content).unwrap();
            continue;
        }
        let committed = std::fs::read_to_string(&path).unwrap_or_default();
        assert_eq!(
            committed,
            content,
            "{} is stale — re-bless with CASES_COMPILE_BLESS=1",
            path.display()
        );
    }
}
