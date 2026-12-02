//! Native KATs over the generated `cases-core` crate (issue #930), compiled
//! into the crate's own `tests/` by `case_workflows_tests ::
//! generated_cases_core_compiles_and_runs`. They drive the JSON surface the
//! cases worker calls through wasm-bindgen.

use cases_core::engine::{MAX_SNAPSHOT_BYTES, validate};
use cases_core::json;
use serde_json::{Value, json};

const CASE: &str = "RefundDesk";
const ORG: &str = "00000000-0000-4000-8000-0000000000a1";
const NOW: &str = "2026-12-02T10:00:00Z";

fn version() -> String {
    cases_core::engine::DEFINITIONS
        .iter()
        .find(|(case, _, _)| *case == CASE)
        .map(|(_, version, _)| version.to_string())
        .expect("RefundDesk is embedded")
}

/// A BaseJump `owner`: the policy's first actor (Agent), who performs
/// `triage` and may raise a small refund.
fn agent() -> Value {
    json!({
        "actor": "user:00000000-0000-4000-8000-00000000000a",
        "userId": "00000000-0000-4000-8000-00000000000a",
        "organizationId": ORG,
        "role": "owner",
    })
}

/// A role mapping to no actor: performs nothing.
fn stranger() -> Value {
    json!({
        "actor": "user:00000000-0000-4000-8000-00000000000b",
        "userId": "00000000-0000-4000-8000-00000000000b",
        "organizationId": ORG,
        "role": "nobody",
    })
}

fn seed(refund_cents: i64) -> Value {
    json!({
        "ticket": {
            "id": "00000000-0000-4000-8000-0000000000c1",
            "ticketNo": "00000000-0000-4000-8000-0000000000c2",
            "refundCents": refund_cents,
            "internal": false,
        },
        "requested_cents": refund_cents,
    })
}

fn parse(raw: &str) -> Value {
    serde_json::from_str(raw).expect("the core answers JSON")
}

fn item_state(view: &Value, item: &str) -> String {
    view["planItems"]
        .as_array()
        .unwrap()
        .iter()
        .find(|plan_item| plan_item["definitionId"] == item)
        .unwrap_or_else(|| panic!("no plan item {item}: {view}"))["state"]
        .as_str()
        .unwrap()
        .to_string()
}

fn command(id: &str, principal: Value, item: &str, verb: &str) -> String {
    json!({
        "commandId": id,
        "principal": principal,
        "action": { "kind": "item", "item": item, "verb": verb },
    })
    .to_string()
}

fn started() -> Value {
    parse(
        &json::start(
            CASE,
            &version(),
            "11111111-1111-4111-8111-111111111111",
            &agent().to_string(),
            &seed(100).to_string(),
            NOW,
        )
        .expect("the case starts"),
    )
}

/// A started case with its manual `Assessment` stage activated.
fn activated() -> Value {
    let started = started();
    parse(
        &json::apply(
            CASE,
            started["snapshot"].as_str().unwrap(),
            &command("c-stage", agent(), "Assessment", "activate"),
            NOW,
        )
        .unwrap(),
    )
}

#[test]
fn every_embedded_definition_builds() {
    validate().expect("the embedded engines build");
}

#[test]
fn a_human_task_runs_claim_start_complete_over_snapshots() {
    let started = started();
    assert_eq!(started["outcome"]["status"], 200, "{started}");
    // `Assessment` is a manual-activation stage: it waits `Enabled` until
    // a participant activates it, and then its human task waits `Enabled`.
    assert_eq!(item_state(&started["view"], "Assessment"), "Enabled");
    assert_eq!(item_state(&started["view"], "ReviewTicket"), "Available");
    let result = parse(
        &json::apply(
            CASE,
            started["snapshot"].as_str().unwrap(),
            &command("c-stage", agent(), "Assessment", "activate"),
            NOW,
        )
        .unwrap(),
    );
    assert_eq!(result["outcome"]["status"], 200, "{result}");
    assert_eq!(item_state(&result["view"], "ReviewTicket"), "Enabled");
    let mut snapshot = result["snapshot"].as_str().unwrap().to_string();
    for (n, verb) in ["claim", "start", "complete"].into_iter().enumerate() {
        let gate = parse(
            &json::authorize(
                CASE,
                verb,
                "ReviewTicket",
                &agent().to_string(),
                &result["view"].to_string(),
                "",
            )
            .unwrap(),
        );
        assert_eq!(gate["status"], 200, "{verb}: {gate}");
        let next = parse(
            &json::apply(
                CASE,
                &snapshot,
                &command(&format!("c{n}"), agent(), "ReviewTicket", verb),
                NOW,
            )
            .unwrap(),
        );
        assert_eq!(next["outcome"]["status"], 200, "{verb}: {next}");
        snapshot = next["snapshot"].as_str().unwrap().to_string();
        if verb == "complete" {
            assert_eq!(item_state(&next["view"], "ReviewTicket"), "Completed");
            // The review enables the service task; a non-`auto` task waits
            // for its activation, which launches it (the Workflow runs it).
            assert_eq!(item_state(&next["view"], "AssessRefund"), "Enabled");
            let launched = parse(
                &json::apply(
                    CASE,
                    &snapshot,
                    &command("c-assess", agent(), "AssessRefund", "activate"),
                    NOW,
                )
                .unwrap(),
            );
            assert_eq!(launched["outcome"]["status"], 200, "{launched}");
            assert_eq!(item_state(&launched["view"], "AssessRefund"), "Active");
            let effects = launched["effects"].as_array().unwrap();
            assert!(
                effects.iter().any(|effect| effect["kind"] == "launchTask"
                    && effect["planItem"] == "AssessRefund"
                    && effect["processRef"]
                        .as_str()
                        .is_some_and(|reference| reference.ends_with("raiseRefund"))),
                "{effects:?}"
            );
            // An automated task is the Workflow's: no session completes it.
            let manual = parse(
                &json::apply(
                    CASE,
                    launched["snapshot"].as_str().unwrap(),
                    &command("c-manual", agent(), "AssessRefund", "complete"),
                    NOW,
                )
                .unwrap(),
            );
            assert_eq!(manual["outcome"]["status"], 409, "{manual}");
            // Every appended row carries the acting session.
            let history = next["view"]["history"].as_array().unwrap();
            assert!(history.iter().all(|row| row["actor"].is_string()), "{history:?}");
        }
    }
    // A Workflow replay of the same step reproduces the same snapshot.
    let replay = self::started();
    assert_eq!(replay["snapshot"], started["snapshot"]);
    // Repeating the completion is the engine's conflict.
    let repeat = parse(
        &json::apply(CASE, &snapshot, &command("c9", agent(), "ReviewTicket", "complete"), NOW)
            .unwrap(),
    );
    assert_eq!(repeat["outcome"]["status"], 409, "{repeat}");
}

#[test]
fn the_cedar_gate_refuses_what_the_policy_does_not_grant() {
    let result = started();
    let view = result["view"].to_string();
    // A session performing no case role cannot complete the triage task.
    let denied = parse(
        &json::authorize(CASE, "complete", "ReviewTicket", &stranger().to_string(), &view, "")
            .unwrap(),
    );
    assert_eq!(denied["status"], 403, "{denied}");
    // The start gate reads the seed: a refund over the grant's ceiling is
    // not the agent's to raise.
    let large = parse(
        &json::authorize(
            CASE,
            "start_case",
            "",
            &agent().to_string(),
            "",
            &seed(6000).to_string(),
        )
        .unwrap(),
    );
    assert_eq!(large["status"], 403, "{large}");
    let small = parse(
        &json::authorize(CASE, "start_case", "", &agent().to_string(), "", &seed(100).to_string())
            .unwrap(),
    );
    assert_eq!(small["status"], 200, "{small}");
}

#[test]
fn a_claim_held_by_another_session_is_a_conflict() {
    let result = activated();
    let snapshot = result["snapshot"].as_str().unwrap();
    let claimed = parse(
        &json::apply(CASE, snapshot, &command("c1", agent(), "ReviewTicket", "claim"), NOW)
            .unwrap(),
    );
    assert_eq!(claimed["outcome"]["status"], 200, "{claimed}");
    let other = json!({
        "actor": "user:00000000-0000-4000-8000-00000000000c",
        "userId": "00000000-0000-4000-8000-00000000000c",
        "organizationId": ORG,
        "role": "owner",
    });
    let stolen = parse(
        &json::apply(
            CASE,
            claimed["snapshot"].as_str().unwrap(),
            &command("c2", other, "ReviewTicket", "complete"),
            NOW,
        )
        .unwrap(),
    );
    assert_eq!(stolen["outcome"]["status"], 409, "{stolen}");
}

#[test]
fn nothing_is_due_without_an_armed_timer_and_settling_is_named() {
    let result = started();
    let snapshot = result["snapshot"].as_str().unwrap();
    let due = json::next_due(CASE, snapshot).unwrap();
    // The fixture's case carries no timer: nothing is ever due.
    assert_eq!(due, "", "unexpected deadline {due}");
    let fired = parse(&json::fire_timers(CASE, snapshot, "2027-01-01T00:00:00Z").unwrap());
    assert_eq!(fired["snapshot"], result["snapshot"]);
    let settle = json::settle(CASE).expect_err("settling is W4");
    assert!(settle.contains("#932"), "{settle}");
}

#[test]
fn an_oversized_snapshot_is_refused_by_name() {
    let big = "x".repeat(MAX_SNAPSHOT_BYTES);
    let result = json::start(
        CASE,
        &version(),
        "22222222-2222-4222-8222-222222222222",
        &agent().to_string(),
        &json!({ "ticket": { "refundCents": 100, "internal": false, "note": big }, "requested_cents": 100 })
            .to_string(),
        NOW,
    );
    let error = result.expect_err("an oversized snapshot is refused");
    assert!(error.contains("Workflows step budget"), "{error}");
}
