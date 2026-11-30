use super::definition::{Condition, Definition};
use super::*;

const LENDING: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/lending.case.json");
const SUPPORT: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/support.case.json");

fn names(scenarios: &CaseScenarios) -> Vec<&str> {
    scenarios
        .tests
        .iter()
        .map(|test| test.name.as_str())
        .collect()
}

fn test<'a>(scenarios: &'a CaseScenarios, name: &str) -> &'a ScenarioTest {
    scenarios
        .tests
        .iter()
        .find(|test| test.name == name)
        .unwrap_or_else(|| panic!("no scenario `{name}` in {:?}", names(scenarios)))
}

fn assertion(op: &str, item: &str) -> ScenarioStep {
    match op {
        "waiting" => ScenarioStep::AssertWaiting { item: item.into() },
        "entered" => ScenarioStep::AssertEntered { item: item.into() },
        "completed" => ScenarioStep::AssertCompleted { item: item.into() },
        "created" => ScenarioStep::AssertCreated { item: item.into() },
        other => panic!("unknown assertion {other}"),
    }
}

fn seed(watchers: &[&str], item: &str, transition: &str, value: &str) -> ScenarioSeed {
    ScenarioSeed {
        watchers: watchers.iter().map(|w| w.to_string()).collect(),
        item: item.into(),
        transition: transition.into(),
        value: value.into(),
    }
}

fn drive_step(only: &[&str], seeds: Vec<ScenarioSeed>) -> ScenarioStep {
    ScenarioStep::Drive {
        only: only.iter().map(|o| o.to_string()).collect(),
        seeds,
    }
}

/// Every required item, milestone entry criterion, recognised if-part and
/// discretionary item of the support case yields its scenario, in
/// declaration order.
#[test]
fn support_derives_every_scenario_kind() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    assert_eq!(
        names(&scenarios),
        [
            "refund_desk_required_assess_refund",
            "refund_desk_entry_assess_refund_when_holds",
            "refund_desk_entry_assess_refund_when_fails",
            "refund_desk_required_assess_authority",
            "refund_desk_entry_assess_authority_when_holds",
            "refund_desk_milestone_refund_settled_entry_0",
            "refund_desk_required_close_ticket",
            "refund_desk_milestone_ticket_settled_entry_0",
            "refund_desk_entry_ticket_settled_when_holds",
            "refund_desk_entry_ticket_settled_when_fails",
            "refund_desk_discretionary_approve_refund",
            "refund_desk_discretionary_escalate",
        ]
    );
    assert_eq!(scenarios.stages, ["Assessment", "RefundDesk_plan"]);
    // AssessRefund and AssessAuthority both require `decision == null`:
    // falsifying it for one would also block the other's witness.
    assert_eq!(
        scenarios.skipped,
        [
            "if-part `decision = {}` of `AssessAuthority` (entry criterion 0) (the failing leg): \
          `decision` is constrained by another criterion of the drive too"
        ]
    );
}

/// The issue's example: completing `ReviewTicket` enables `AssessRefund`
/// only while `decision == null` — the failing leg writes `decision` once
/// `AssessRefund` is armed, before the review completes.
#[test]
fn the_if_part_pair_falsifies_only_the_condition() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    let ticket = seed(&["Assessment"], "ticket", "Create", r#"{"scenario":true}"#);
    assert_eq!(
        test(&scenarios, "refund_desk_entry_assess_refund_when_holds").steps,
        [
            drive_step(&["Assessment", "ReviewTicket"], vec![ticket.clone()]),
            assertion("completed", "ReviewTicket"),
            assertion("entered", "AssessRefund"),
        ]
    );
    assert_eq!(
        test(&scenarios, "refund_desk_entry_assess_refund_when_fails").steps,
        [
            drive_step(
                &["Assessment", "ReviewTicket"],
                vec![
                    seed(
                        &["AssessRefund"],
                        "decision",
                        "Create",
                        r#"{"scenario":true}"#
                    ),
                    ticket,
                ]
            ),
            assertion("completed", "ReviewTicket"),
            assertion("waiting", "AssessRefund"),
        ]
    );
    // A field-equality if-part: the same update, with the field changed.
    let fails = test(&scenarios, "refund_desk_entry_ticket_settled_when_fails");
    assert_eq!(
        fails.steps[0],
        drive_step(
            &[],
            vec![seed(
                &["TicketSettled"],
                "ticket",
                "Update",
                r#"{"state":"Resolved-violated"}"#
            )]
        )
    );
    let holds = test(&scenarios, "refund_desk_entry_ticket_settled_when_holds");
    assert_eq!(
        holds.steps[0],
        drive_step(
            &[],
            vec![seed(
                &["TicketSettled"],
                "ticket",
                "Update",
                r#"{"state":"Resolved"}"#
            )]
        )
    );
    assert_eq!(holds.steps[2], assertion("completed", "TicketSettled"));
}

/// A required item blocks completion before its witness drive completes it
/// (the item itself withheld from the first drive), and not after.
#[test]
fn a_required_item_blocks_then_settles() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    let ticket = seed(&["Assessment"], "ticket", "Create", r#"{"scenario":true}"#);
    let witness = [
        "Assessment",
        "ReviewTicket",
        "AssessRefund",
        "RefundSettled",
    ];
    assert_eq!(
        test(&scenarios, "refund_desk_required_close_ticket").steps,
        [
            drive_step(&witness, vec![ticket.clone()]),
            ScenarioStep::AssertBlocks {
                item: "CloseTicket".into(),
                blocks: true
            },
            drive_step(
                &[
                    "Assessment",
                    "ReviewTicket",
                    "AssessRefund",
                    "RefundSettled",
                    "CloseTicket"
                ],
                vec![ticket]
            ),
            assertion("completed", "CloseTicket"),
            ScenarioStep::AssertBlocks {
                item: "CloseTicket".into(),
                blocks: false
            },
        ]
    );
}

/// A milestone waits while only its containing stages are entered, then
/// occurs; a discretionary item is offered only in its active context.
#[test]
fn milestones_wait_and_discretionary_items_plan() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    let ticket = seed(&["Assessment"], "ticket", "Create", r#"{"scenario":true}"#);
    assert_eq!(
        test(&scenarios, "refund_desk_milestone_refund_settled_entry_0").steps,
        [
            drive_step(&["Assessment"], vec![ticket.clone()]),
            assertion("waiting", "RefundSettled"),
            drive_step(
                &[
                    "Assessment",
                    "ReviewTicket",
                    "AssessRefund",
                    "RefundSettled"
                ],
                vec![ticket.clone()]
            ),
            assertion("completed", "RefundSettled"),
        ]
    );
    assert_eq!(
        test(&scenarios, "refund_desk_discretionary_approve_refund").steps,
        [
            ScenarioStep::AssertOffered {
                discretionary: "disc_ApproveRefund".into(),
                offered: false
            },
            drive_step(&["Assessment"], vec![ticket.clone()]),
            ScenarioStep::AssertOffered {
                discretionary: "disc_ApproveRefund".into(),
                offered: true
            },
            ScenarioStep::Plan {
                discretionary: "disc_ApproveRefund".into(),
                context: "Assessment".into()
            },
            assertion("waiting", "ApproveRefund"),
            drive_step(
                &[
                    "Assessment",
                    "ReviewTicket",
                    "AssessRefund",
                    "ApproveRefund"
                ],
                vec![ticket]
            ),
            assertion("completed", "ApproveRefund"),
        ]
    );
}

/// The lending case: a list if-part (`count(financials) > 0`) is satisfied
/// by a one-element list and falsified by an empty one; a two-on-part
/// milestone needs both sources (`CreditAssessment`'s own on-part fired
/// before it existed — the engine replays history into sentries, so it is
/// still witnessed).
#[test]
fn lending_derives_list_conditions_and_multi_source_milestones() {
    let scenarios = case_scenarios("CommercialLoan", LENDING).unwrap();
    assert_eq!(
        names(&scenarios),
        [
            "commercial_loan_milestone_application_ready_entry_0",
            "commercial_loan_required_score_application",
            "commercial_loan_entry_score_application_when_holds",
            "commercial_loan_entry_score_application_when_fails",
            "commercial_loan_milestone_assessment_complete_entry_0",
        ]
    );
    let holds = test(
        &scenarios,
        "commercial_loan_entry_score_application_when_holds",
    );
    let fails = test(
        &scenarios,
        "commercial_loan_entry_score_application_when_fails",
    );
    let witness = ["Intake", "VerifyBorrower", "ApplicationReady", "Assessment"];
    let financials = |value: &str| {
        vec![
            seed(&["ScoreApplication"], "financials", "Create", value),
            seed(&["ScoreApplication"], "financials", "Update", value),
        ]
    };
    assert_eq!(
        holds.steps[0],
        drive_step(&witness, financials(r#"[{"scenario":true}]"#))
    );
    assert_eq!(fails.steps[0], drive_step(&witness, financials("[]")));
    assert_eq!(
        fails.steps[1..],
        [
            assertion("created", "financials"),
            assertion("waiting", "ScoreApplication")
        ]
    );
    assert!(scenarios.skipped.is_empty(), "{:?}", scenarios.skipped);
    let milestone = test(
        &scenarios,
        "commercial_loan_milestone_assessment_complete_entry_0",
    );
    assert_eq!(
        milestone.steps[0],
        drive_step(
            &["Intake", "VerifyBorrower", "ApplicationReady", "Assessment"],
            Vec::new()
        )
    );
    assert_eq!(
        milestone.steps[1],
        assertion("waiting", "AssessmentComplete")
    );
    assert_eq!(
        milestone.steps[2],
        drive_step(
            &[
                "Intake",
                "VerifyBorrower",
                "ApplicationReady",
                "Assessment",
                "CreditAssessment",
                "ScoreApplication",
                "AssessmentComplete"
            ],
            financials(r#"[{"scenario":true}]"#)
        )
    );
}

fn definition(items: serde_json::Value, sentries: serde_json::Value) -> String {
    serde_json::json!({
        "id": "C",
        "case_file_model": { "items": { "data": {}, "other": {} } },
        "plan_model": {
            "id": "C_plan",
            "plan_items": items,
            "sentries": sentries,
            "planning_tables": {},
            "discretionary_items": {}
        }
    })
    .to_string()
}

fn root(children: &[&str]) -> serde_json::Value {
    serde_json::json!({ "kind": { "Stage": { "children": children, "auto_complete": true } } })
}

/// Shapes outside the closed subset are named omissions, never guesses.
#[test]
fn unsupported_shapes_are_named_omissions() {
    let json = definition(
        serde_json::json!({
            "C_plan": root(&["A", "B", "M", "S"]),
            "A": { "kind": { "Task": {} } },
            "B": {
                "kind": { "Task": {} },
                "entry_criteria": [{ "sentry_ref": "s_b" }],
                "control": { "required_rule": { "condition": { "source": "data > 1" } } }
            },
            "M": { "kind": { "Milestone": {} }, "entry_criteria": [{ "sentry_ref": "s_m" }] },
            "S": {
                "kind": { "Stage": { "children": [], "auto_complete": false } },
                "control": { "required_rule": { "condition": null } }
            }
        }),
        serde_json::json!({
            "s_b": {
                "on_parts": [{ "PlanItem": { "source": "A", "event": "Complete" } }],
                "if_part": { "language": "Feel", "source": "data.amount > 3" }
            },
            "s_m": { "on_parts": [{ "PlanItem": { "source": "A", "event": "Terminate" } }] }
        }),
    );
    let scenarios = case_scenarios("C", &json).unwrap();
    assert!(scenarios.tests.is_empty(), "{:?}", names(&scenarios));
    assert_eq!(
        scenarios.skipped,
        [
            "required `B`: the required rule carries a condition",
            "if-part `data.amount > 3` of `B` (entry criterion 0): the condition is outside the \
             recognised forms",
            "entry criterion 0 of milestone `M`: the on-part `A.terminate` is not derived (only a \
             contained task's `complete` and a milestone's `occur` are)",
            "required `S`: a required stage completes through its children (not derived)",
        ]
    );
}

/// An item that must stay uncreated for one criterion while the drive
/// writes it for another cannot be witnessed.
#[test]
fn contradictory_writes_are_named() {
    let json = definition(
        serde_json::json!({
            "C_plan": root(&["A", "M"]),
            "A": { "kind": { "Task": {} }, "entry_criteria": [{ "sentry_ref": "s_a" }] },
            "M": { "kind": { "Milestone": {} }, "entry_criteria": [{ "sentry_ref": "s_m" }] }
        }),
        serde_json::json!({
            "s_a": {
                "on_parts": [{ "CaseFileItem": { "source": "data", "transition": "Create" } }]
            },
            "s_m": {
                "on_parts": [{ "PlanItem": { "source": "A", "event": "Complete" } }],
                "if_part": { "language": "Feel", "source": "data = {}" }
            }
        }),
    );
    let scenarios = case_scenarios("C", &json).unwrap();
    assert!(
        scenarios.skipped.iter().any(|reason| reason
            .contains("`data` must stay uncreated for `M` while the drive writes it")),
        "{:?}",
        scenarios.skipped
    );
}

#[test]
fn conditions_parse_the_recognised_forms_only() {
    let file = ["decision", "financials", "ticket"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        Condition::parse("decision = {}", &file),
        Some(Condition::Absent("decision".into()))
    );
    assert_eq!(
        Condition::parse("count(financials) > 0", &file),
        Some(Condition::NonEmpty("financials".into()))
    );
    assert_eq!(
        Condition::parse("ticket.state = \"Resolved\"", &file),
        Some(Condition::FieldEquals {
            item: "ticket".into(),
            field: "state".into(),
            literal: "Resolved".into()
        })
    );
    for refused in [
        "unknown = {}",
        "count(financials) > 1",
        "ticket.state = \"Res\\\"olved\"",
        "ticket.state != \"Resolved\"",
        "decision = null",
        "ticket.a.b = \"x\"",
    ] {
        assert_eq!(Condition::parse(refused, &file), None, "{refused}");
    }
}

#[test]
fn malformed_definitions_are_named_errors() {
    let error = case_scenarios("C", "{}").unwrap_err().to_string();
    assert!(error.contains("case `C`"), "{error}");
    assert!(error.contains("no `plan_model`"), "{error}");
    assert!(Definition::parse("not json").is_err());
}

/// The emitted file names the library crate once, declares one `#[test]`
/// per scenario, embeds the seeds verbatim, and lists the omissions.
#[test]
fn the_template_renders_every_scenario() {
    let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let cases = [
        case_scenarios("CommercialLoan", LENDING).unwrap(),
        case_scenarios("RefundDesk", SUPPORT).unwrap(),
    ];
    let source = case_scenarios_module(&tera, "my_app", &cases).unwrap();
    assert_eq!(source.matches("use my_app as app;").count(), 1);
    let declared = source.matches("#[test]\nfn ").count();
    assert_eq!(
        declared,
        cases.iter().map(|case| case.tests.len()).sum::<usize>()
    );
    assert!(
        source.contains(
            "const REFUND_DESK_STAGES: &[&str] = &[\"Assessment\", \"RefundDesk_plan\"];"
        )
    );
    assert!(source.contains("value: r#\"{\"state\":\"Resolved\"}\"#,"));
    assert!(source.contains("scenario.assert_blocks(\"CloseTicket\", true);"));
    assert!(source.contains("scenario.plan(\"disc_Escalate\", \"Assessment\");"));
    assert!(!source.contains("//! Not derived for `CommercialLoan`:"));
    assert!(source.contains(
        "//! Not derived for `RefundDesk`:\n//! - if-part `decision = {}` of `AssessAuthority`"
    ));
    assert!(source.contains("\n#![allow(clippy::all)]\n"));
}
