use super::definition::{Condition, Definition};
use super::*;
use super::{SCENARIOS_HEADER, finalize};

const LENDING: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/lending.case.json");
const SUPPORT: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_runtime/support.case.json");
const SYNTHETIC: &str =
    include_str!("../../../../codegraph/tests/fixtures/case_scenarios/synthetic.case.json");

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
            "refund_desk_milestone_refund_raised_entry_0",
            "refund_desk_discretionary_approve_refund",
            "refund_desk_discretionary_escalate",
        ]
    );
    assert_eq!(scenarios.stages, ["Assessment", "RefundDesk_plan"]);
    assert_eq!(scenarios.stages_const, "REFUND_DESK_STAGES");
    // The host-raised listener (pherolang#452): the drive raises it.
    assert_eq!(
        scenarios.listeners,
        ["on_domain_event_ticket_RefundRequested"]
    );
    let raised = scenarios
        .tests
        .iter()
        .find(|test| test.name == "refund_desk_milestone_refund_raised_entry_0")
        .unwrap();
    assert!(
        raised.steps.iter().any(|step| matches!(
            step,
            ScenarioStep::Drive { only, .. }
                if only.iter().any(|item| item == "on_domain_event_ticket_RefundRequested")
        )),
        "{:?}",
        raised.steps
    );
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
/// `AssessRefund` is armed and proves the PRESENT value the if-part read.
#[test]
fn the_if_part_pair_falsifies_only_the_condition() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    // `AssessRefund`'s input mapping reads `value.ticketNo` off the ticket
    // (pherolang#467), so every ticket seed carries that field.
    let ticket = ticket_with_input();
    assert_eq!(
        test(&scenarios, "refund_desk_entry_assess_refund_when_holds").steps,
        [
            drive_step(&["Assessment", "ReviewTicket"], vec![ticket.clone()]),
            assertion("completed", "ReviewTicket"),
            ScenarioStep::AssertUncreated {
                item: "decision".into()
            },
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
            value("decision", r#"{"scenario":true}"#),
            assertion("waiting", "AssessRefund"),
        ]
    );
    // A field-equality if-part: the same update, with the field changed.
    let fails = test(&scenarios, "refund_desk_entry_ticket_settled_when_fails");
    assert_eq!(
        fails.steps,
        [
            drive_step(
                &[],
                vec![seed(
                    &["TicketSettled"],
                    "ticket",
                    "Update",
                    r#"{"state":"Resolved-violated","ticketNo":"scenario"}"#
                )]
            ),
            assertion("created", "ticket"),
            value(
                "ticket",
                r#"{"state":"Resolved-violated","ticketNo":"scenario"}"#
            ),
            assertion("waiting", "TicketSettled"),
        ]
    );
}

fn value(item: &str, value: &str) -> ScenarioStep {
    ScenarioStep::AssertValue {
        item: item.into(),
        value: value.into(),
    }
}

/// The seed a drive writes before completing `AssessRefund`: its
/// composition maps the `requested_cents` case-file item as an input (the
/// lowering emits parameter mappings since pherolang 04dad98), and the
/// engine refuses to start a task whose mapped input is unavailable.
fn requested_cents() -> ScenarioSeed {
    seed(
        &["AssessRefund"],
        "requested_cents",
        "Create",
        r#"{"scenario":true}"#,
    )
}

/// The ticket seed: `AssessRefund`'s input mapping reads `value.ticketNo`
/// (pherolang#467), and the ticket is created once, so every seed of it
/// carries the field.
fn ticket_with_input() -> ScenarioSeed {
    seed(
        &["Assessment"],
        "ticket",
        "Create",
        r#"{"ticketNo":"scenario"}"#,
    )
}

fn blocks(item: &str, blocks: bool) -> ScenarioStep {
    ScenarioStep::AssertBlocks {
        item: item.into(),
        blocks,
    }
}

/// A required item is observed WAITING (`Available`, never an open
/// Enabled/Active item) beside a non-required item in the same state: the
/// required one blocks `CompleteCase`, the other does not — required-ness,
/// not the open-item rule, is what the test sees.
#[test]
fn a_required_item_is_contrasted_with_a_waiting_non_required_sibling() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    let ticket = ticket_with_input();
    assert_eq!(
        test(&scenarios, "refund_desk_required_close_ticket").steps,
        [
            drive_step(&["Assessment"], vec![ticket.clone()]),
            assertion("waiting", "CloseTicket"),
            assertion("waiting", "RefundSettled"),
            blocks("CloseTicket", true),
            blocks("RefundSettled", false),
            drive_step(
                &[
                    "Assessment",
                    "ReviewTicket",
                    "AssessRefund",
                    "RefundSettled",
                    "CloseTicket"
                ],
                vec![ticket_with_input(), requested_cents()]
            ),
            assertion("completed", "CloseTicket"),
            blocks("CloseTicket", false),
        ]
    );
}

/// A milestone waits while only its containing stages are entered, then
/// occurs; a discretionary item is offered only in its active context.
#[test]
fn milestones_wait_and_discretionary_items_plan() {
    let scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    let ticket = ticket_with_input();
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
                vec![ticket_with_input(), requested_cents()]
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
                vec![ticket_with_input(), requested_cents()]
            ),
            assertion("completed", "ApproveRefund"),
        ]
    );
}

/// The lending case: a list if-part (`count(financials) > 0`) is satisfied
/// by a one-element list and falsified by an EMPTY list (present, not
/// absent); a two-on-part milestone needs both sources (`CreditAssessment`'s
/// own on-part fired before it was entered — the engine replays history into
/// sentries, so it is still witnessed).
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
    assert!(scenarios.skipped.is_empty(), "{:?}", scenarios.skipped);
    let witness = ["Intake", "VerifyBorrower", "ApplicationReady", "Assessment"];
    let financials = |value: &str| {
        vec![
            seed(&["ScoreApplication"], "financials", "Create", value),
            seed(&["ScoreApplication"], "financials", "Update", value),
        ]
    };
    let fails = test(
        &scenarios,
        "commercial_loan_entry_score_application_when_fails",
    );
    assert_eq!(
        fails.steps,
        [
            drive_step(&witness, financials("[]")),
            assertion("created", "financials"),
            value("financials", "[]"),
            assertion("waiting", "ScoreApplication"),
        ]
    );
    let holds = test(
        &scenarios,
        "commercial_loan_entry_score_application_when_holds",
    );
    assert_eq!(
        holds.steps[0],
        drive_step(&witness, financials(r#"[{"scenario":true}]"#))
    );
    // The required ScoreApplication is contrasted with the waiting,
    // non-required AssessmentComplete in the same stage.
    let required = test(&scenarios, "commercial_loan_required_score_application");
    assert_eq!(
        required.steps[..5],
        [
            drive_step(&witness, Vec::new()),
            assertion("waiting", "ScoreApplication"),
            assertion("waiting", "AssessmentComplete"),
            blocks("ScoreApplication", true),
            blocks("AssessmentComplete", false),
        ]
    );
}

/// The synthetic fixture carries each review shape (issue #880 review):
/// required tasks and milestones observed waiting (in an entered stage, or
/// in a stage not yet entered) beside a waiting non-required sibling;
/// required items that can never be observed waiting and a criterion-less
/// milestone (never occurs in the engine) as named omissions; if-parts over
/// items no on-part writes (seeded: a satisfying vs a present-but-violating
/// value); an if-part-only criterion (no on-part: its firing point is
/// engine-internal, so no write can be shown to precede it); an
/// OR criterion that would enter the item regardless; a planning context
/// that may self-activate; and collateral if-parts (another item's sentry
/// the drive fires, made evaluable).
#[test]
fn the_synthetic_fixture_derives_every_review_shape() {
    let scenarios = case_scenarios("Synthetic", SYNTHETIC).unwrap();
    assert_eq!(
        names(&scenarios),
        [
            "synthetic_required_req_task",
            "synthetic_required_req_ms",
            "synthetic_milestone_req_ms_entry_0",
            "synthetic_required_in_stage_req_task",
            "synthetic_entry_gate_when_holds",
            "synthetic_entry_gate_when_fails",
            "synthetic_entry_lister_when_holds",
            "synthetic_entry_lister_when_fails",
            "synthetic_discretionary_planned",
        ]
    );
    assert_eq!(
        scenarios.skipped,
        [
            "if-part `marker = {}` of `Early` (entry criterion 0): entry criterion 0 of \
             `Early` has no on-part; when the engine evaluates it is not derived",
            "if-part `blocker = {}` of `Either` (entry criterion 0): entry criterion 1 of \
             `Either` also fires under the drive",
            "required `RootReq`: `RootReq` cannot be observed waiting (`RootReq` has no entry \
             criterion and enters with its stage)",
            "required `RootReqMs`: `RootReqMs` cannot be observed waiting (`RootReqMs` has no \
             entry criterion and enters with its stage)",
            "milestone `RootReqMs` (no entry criterion): milestone `RootReqMs` has no entry \
             criterion and never occurs in the engine",
            "discretionary `Planned` (the not-yet-offered leg): the planning context `StageB` \
             has no entry criterion and may be active from the start",
        ]
    );
    let trigger = seed(&["StageA"], "trigger", "Create", r#"{"scenario":true}"#);
    // Collateral: completing `Prep` fires `Gate`'s and `Lister`'s sentries,
    // whose if-parts read `flags.mode` / `count(bag)` — seeded evaluable and
    // false (the engine fails the apply on an unevaluable if-part).
    let flags = |mode: &str| {
        seed(
            &["Gate"],
            "flags",
            "Create",
            &format!(r#"{{"mode":"{mode}"}}"#),
        )
    };
    let bag = |value: &str| seed(&["Lister"], "bag", "Create", value);
    // A required milestone: blocks while its criterion has not fired, not
    // after it occurs.
    assert_eq!(
        test(&scenarios, "synthetic_required_req_ms").steps,
        [
            drive_step(&["StageA"], vec![trigger.clone()]),
            assertion("waiting", "ReqMs"),
            assertion("waiting", "Sibling"),
            blocks("ReqMs", true),
            blocks("Sibling", false),
            drive_step(
                &["StageA", "Prep", "ReqTask", "ReqMs"],
                vec![bag("[]"), flags("go-violated"), trigger.clone()]
            ),
            assertion("completed", "ReqMs"),
            blocks("ReqMs", false),
        ]
    );
    // A criterion-less required task waits while its stage is not yet
    // entered (nothing driven at all).
    assert_eq!(
        test(&scenarios, "synthetic_required_in_stage_req_task").steps[..5],
        [
            drive_step(&[], Vec::new()),
            assertion("waiting", "InStageReqTask"),
            assertion("waiting", "Sibling"),
            blocks("InStageReqTask", true),
            blocks("Sibling", false),
        ]
    );
    // An if-part over an item no on-part writes: seeded, satisfying vs
    // present-but-violating, and the value proven.
    assert_eq!(
        test(&scenarios, "synthetic_entry_gate_when_holds").steps,
        [
            drive_step(
                &["StageA", "Prep"],
                vec![bag("[]"), flags("go"), trigger.clone()]
            ),
            assertion("completed", "Prep"),
            value("flags", r#"{"mode":"go"}"#),
            assertion("entered", "Gate"),
        ]
    );
    assert_eq!(
        test(&scenarios, "synthetic_entry_gate_when_fails").steps,
        [
            drive_step(
                &["StageA", "Prep"],
                vec![bag("[]"), flags("go-violated"), trigger.clone()]
            ),
            assertion("completed", "Prep"),
            value("flags", r#"{"mode":"go-violated"}"#),
            assertion("waiting", "Gate"),
        ]
    );
    assert_eq!(
        test(&scenarios, "synthetic_entry_lister_when_fails").steps[0],
        drive_step(
            &["StageA", "Prep"],
            vec![flags("go-violated"), bag("[]"), trigger]
        )
    );
    // The self-activating context: no not-yet-offered leg.
    assert_eq!(
        test(&scenarios, "synthetic_discretionary_planned").steps[..2],
        [
            drive_step(&["StageB"], Vec::new()),
            ScenarioStep::AssertOffered {
                discretionary: "disc_Planned".into(),
                offered: true
            },
        ]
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
    assert!(source.contains("value: r#\"{\"state\":\"Resolved\",\"ticketNo\":\"scenario\"}\"#,"));
    assert!(source.contains("scenario.assert_blocks(\"CloseTicket\", true);"));
    assert!(source.contains("scenario.assert_value(\"decision\", r#\"{\"scenario\":true}\"#);"));
    assert!(source.contains("scenario.assert_uncreated(\"decision\");"));
    assert!(source.contains("scenario.plan(\"disc_Escalate\", \"Assessment\");"));
    assert!(!source.contains("//! Not derived for `CommercialLoan`:"));
    assert!(source.contains(
        "//! Not derived for `RefundDesk`:\n//! - if-part `decision = {}` of `AssessAuthority`"
    ));
    assert!(source.contains("\n#![allow(clippy::all)]\n"));
}

/// Two cases snaking to one prefix, and a criterion suffix meeting an item
/// name (`Foo` criterion 1 vs item `Foo_1`), get deterministic `_N`
/// suffixes; the stage constants likewise.
#[test]
fn colliding_identifiers_are_disambiguated() {
    let json = definition(
        serde_json::json!({
            "C_plan": root(&["A", "Foo", "Foo_1"]),
            "A": { "kind": { "Task": {} } },
            "Foo": {
                "kind": { "Task": {} },
                "entry_criteria": [{ "sentry_ref": "s_foo_0" }, { "sentry_ref": "s_foo_1" }]
            },
            "Foo_1": { "kind": { "Task": {} }, "entry_criteria": [{ "sentry_ref": "s_foo1" }] }
        }),
        serde_json::json!({
            "s_foo_0": { "on_parts": [{ "PlanItem": { "source": "A", "event": "Complete" } }] },
            "s_foo_1": {
                "on_parts": [{ "CaseFileItem": { "source": "data", "transition": "Create" } }],
                "if_part": { "language": "Feel", "source": "count(data) > 0" }
            },
            "s_foo1": {
                "on_parts": [{ "PlanItem": { "source": "A", "event": "Complete" } }],
                "if_part": { "language": "Feel", "source": "count(other) > 0" }
            }
        }),
    );
    let one = case_scenarios("FooBar", &json).unwrap();
    let two = case_scenarios("Foo_Bar", &json).unwrap();
    assert!(names(&one).contains(&"foo_bar_entry_foo_1_when_holds"));
    let finalized = finalize(&[one, two]);
    let mut all: Vec<&str> = finalized
        .iter()
        .flat_map(|case| case.tests.iter().map(|test| test.name.as_str()))
        .collect();
    assert_eq!(
        all.iter()
            .filter(|name| name.starts_with("foo_bar_entry_foo_1_when_holds"))
            .count(),
        4,
        "{all:?}"
    );
    let total = all.len();
    all.sort_unstable();
    all.dedup();
    assert_eq!(all.len(), total, "every emitted test name is unique");
    assert_eq!(finalized[0].stages_const, "FOO_BAR_STAGES");
    assert_eq!(finalized[1].stages_const, "FOO_BAR_STAGES_2");
    let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let source = case_scenarios_module(&tera, "app", &finalized).unwrap();
    assert!(source.contains("fn foo_bar_entry_foo_1_when_holds_2()"));
    assert!(source.contains("const FOO_BAR_STAGES_2: &[&str]"));
}

/// A line break in a skip reason (an if-part source, an item name) can
/// never end the `//!` header or a `///` doc comment.
#[test]
fn comment_lines_are_folded_to_one_line() {
    let mut scenarios = case_scenarios("RefundDesk", SUPPORT).unwrap();
    scenarios
        .skipped
        .push("an injected\nfn evil() {}\r\nreason".to_string());
    scenarios.tests[0]
        .doc
        .push("doc\nfn evil2() {}".to_string());
    let tera = crate::template_engine::create_tera_with_overrides(&[]).unwrap();
    let source = case_scenarios_module(&tera, "app", &[scenarios]).unwrap();
    assert!(source.contains("//! - an injected fn evil() {}  reason\n"));
    assert!(source.contains("/// doc fn evil2() {}\n"));
    assert!(!source.contains("\nfn evil"));
}

/// The sweep removes a scenario file the run did not emit, keeps one it
/// did, and never touches a consumer file of the same name.
#[test]
fn the_sweep_removes_only_an_unemitted_generated_file() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join(SCENARIOS_FILE);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("{SCENARIOS_HEADER}\n")).unwrap();
    let emitted = std::collections::HashSet::from([path.clone()]);
    sweep_unemitted_case_scenarios(root.path(), &emitted);
    assert!(path.exists(), "an emitted file stays");
    sweep_unemitted_case_scenarios(root.path(), &std::collections::HashSet::new());
    assert!(!path.exists(), "an unemitted generated file is swept");
    std::fs::write(&path, "// consumer-owned\n").unwrap();
    sweep_unemitted_case_scenarios(root.path(), &std::collections::HashSet::new());
    assert!(path.exists(), "a consumer file is never removed");
}

/// Issue #878: a timer event listener fires on the CLOCK (the generated
/// timer worker, `cases::timers`), never on a scenario drive — a milestone
/// entered on a timer's `occur` is omitted by a named, timer-specific
/// reason, and the rest of the case still derives (support's own scenarios
/// are unchanged beside the synthesized timer).
#[test]
fn a_timer_on_part_is_a_named_skip_and_the_rest_still_derives() {
    let mut definition: serde_json::Value = serde_json::from_str(SUPPORT).unwrap();
    let plan = &mut definition["plan_model"];
    plan["plan_items"]["FollowUpTimer"] = serde_json::json!({
        "id": "FollowUpTimer", "name": "FollowUpTimer",
        "kind": {"EventListener": {"Timer": {"duration_iso": "PT1H"}}},
        "entry_criteria": [], "exit_criteria": [], "control": null
    });
    plan["plan_items"]["FollowedUp"] = serde_json::json!({
        "id": "FollowedUp", "name": "FollowedUp", "kind": {"Milestone": {}},
        "entry_criteria": [{"id": "crit_FollowedUp_entry_0", "sentry_ref": "sentry_FollowedUp_entry_0"}],
        "exit_criteria": [], "control": null
    });
    plan["sentries"]["sentry_FollowedUp_entry_0"] = serde_json::json!({
        "id": "sentry_FollowedUp_entry_0",
        "on_parts": [{"PlanItem": {"source": "FollowUpTimer", "event": "Occur"}}],
        "if_part": null
    });
    for child in ["FollowUpTimer", "FollowedUp"] {
        plan["plan_items"]["RefundDesk_plan"]["kind"]["Stage"]["children"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::Value::String(child.to_string()));
    }
    let timed = case_scenarios("RefundDesk", &definition.to_string()).unwrap();
    let plain = case_scenarios("RefundDesk", SUPPORT).unwrap();
    assert_eq!(names(&timed), names(&plain), "the timer adds no scenario");
    assert!(
        timed
            .skipped
            .iter()
            .any(|reason| reason.contains("FollowedUp")
                && reason.contains("`FollowUpTimer.occur` is a timer event listener")
                && reason.contains("timer worker")),
        "{:?}",
        timed.skipped
    );
}
