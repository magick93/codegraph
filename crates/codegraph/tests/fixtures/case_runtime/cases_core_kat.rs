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

/// The version new instances start on: its gate surface is the case name.
fn version() -> String {
    cases_core::engine::DEFINITIONS
        .iter()
        .find(|(case, _, surface, _)| *case == CASE && *surface == CASE)
        .map(|(_, version, _, _)| version.to_string())
        .expect("RefundDesk is embedded")
}

/// The retired version the compile pin's first generation deployed
/// (issue #934): its gate surface is `{case}:{hash}`.
fn retired_version() -> String {
    cases_core::engine::DEFINITIONS
        .iter()
        .find(|(case, _, surface, _)| *case == CASE && *surface != CASE)
        .map(|(_, version, _, _)| version.to_string())
        .expect("the retired RefundDesk version stays embedded")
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
fn nothing_is_due_without_an_armed_timer() {
    let result = started();
    let snapshot = result["snapshot"].as_str().unwrap();
    let due = json::next_due(CASE, snapshot).unwrap();
    // The fixture's case carries no timer: nothing is ever due.
    assert_eq!(due, "", "unexpected deadline {due}");
    let fired = parse(&json::fire_timers(CASE, snapshot, "2027-01-01T00:00:00Z").unwrap());
    assert_eq!(fired["snapshot"], result["snapshot"]);
}

fn apply(snapshot: &str, id: &str, principal: Value, item: &str, verb: &str) -> Value {
    let next = parse(&json::apply(CASE, snapshot, &command(id, principal, item, verb), NOW).unwrap());
    assert_eq!(next["outcome"]["status"], 200, "{item} {verb}: {next}");
    next
}

fn snapshot_of(result: &Value) -> &str {
    result["snapshot"].as_str().unwrap()
}

fn launch(result: &Value, item: &str) -> Value {
    result["effects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|effect| effect["kind"] == "launchTask" && effect["planItem"] == item)
        .unwrap_or_else(|| panic!("{item} was not launched: {result}"))
        .clone()
}

/// The service task `AssessRefund` launched by the agent's activation, over
/// a case file the decision layer can assess (issue #932).
fn assess_refund_launched() -> Value {
    let started = parse(
        &json::start(
            CASE,
            &version(),
            "33333333-3333-4333-8333-333333333333",
            &agent().to_string(),
            &json!({
                "ticket": {
                    "id": "00000000-0000-4000-8000-0000000000c1",
                    "ticketNo": "00000000-0000-4000-8000-0000000000c2",
                    "refundCents": 0,
                    "internal": false,
                    "needsRefund": true,
                },
                "helper": { "active": true },
                "requested_cents": 2500,
            })
            .to_string(),
            NOW,
        )
        .unwrap(),
    );
    let mut result = apply(snapshot_of(&started), "s", agent(), "Assessment", "activate");
    for verb in ["claim", "start", "complete"] {
        result = apply(snapshot_of(&result), verb, agent(), "ReviewTicket", verb);
    }
    apply(snapshot_of(&result), "assess", agent(), "AssessRefund", "activate")
}

fn task_plan(result: &Value, pii: &str) -> Value {
    parse(&json::prepare_task(CASE, snapshot_of(result), pii).unwrap())
}

fn verdict(result: &Value, pii: &str, status: u16, code: &str) -> Value {
    let response = json!({ "status": status, "code": code, "message": "m" }).to_string();
    parse(&json::task_verdict(CASE, snapshot_of(result), pii, &response).unwrap())
}

fn settle(result: &Value, settlement: &Value) -> Value {
    parse(&json::settle(CASE, snapshot_of(result), &settlement.to_string(), NOW).unwrap())
}

/// Issue #932: the launched operation runs as its launching user over the
/// domain worker's route; its success completes the task, and the settle's
/// launch (the decision) inherits the launcher.
#[test]
fn a_launched_operation_runs_as_its_launcher_and_settles() {
    let launched = assess_refund_launched();
    let effect = launch(&launched, "AssessRefund");
    assert_eq!(effect["launcher"], agent()["actor"], "{effect}");
    let pii = effect["planItemInstance"].as_str().unwrap();
    let plan = task_plan(&launched, pii);
    assert_eq!(plan["kind"], "operation", "{plan}");
    assert_eq!(plan["userId"], agent()["userId"]);
    let path = plan["path"].as_str().unwrap();
    assert!(path.ends_with("/actions/raise_refund"), "{path}");
    assert!(path.contains("/00000000-0000-4000-8000-0000000000c1/"), "{path}");
    assert!(plan["binding"].as_str().unwrap().ends_with("_WORKER"), "{plan}");
    assert_eq!(plan["body"]["cents"], 2500, "{plan}");
    assert_eq!(
        plan["idempotencyKey"],
        format!("33333333-3333-4333-8333-333333333333:{pii}")
    );
    // A definite undeclared 5xx is transient: the Workflow retries the call.
    assert_eq!(verdict(&launched, pii, 503, "INTERNAL_ERROR")["kind"], "retry");
    let done = verdict(&launched, pii, 200, "");
    assert_eq!(done["kind"], "complete", "{done}");
    let settled = settle(&launched, &done);
    assert_eq!(item_state(&settled["view"], "AssessRefund"), "Completed");
    // A replayed settle of a task no longer `Active` changes nothing.
    let again = settle(&settled, &done);
    assert_eq!(again["snapshot"], settled["snapshot"]);
    assert_eq!(task_plan(&settled, pii)["kind"], "settled");
    // The completion enables the decision task; activating it launches it.
    let decided = apply(snapshot_of(&settled), "authority", agent(), "AssessAuthority", "activate");
    let decision = launch(&decided, "AssessAuthority");
    let decision_pii = decision["planItemInstance"].as_str().unwrap();
    assert_eq!(task_plan(&decided, decision_pii)["kind"], "decision");
    let outcome = parse(
        &json::evaluate_decision(CASE, snapshot_of(&decided), decision_pii, NOW).unwrap(),
    );
    assert_eq!(outcome["kind"], "complete", "{outcome}");
    let assessed = settle(&decided, &outcome);
    assert_eq!(item_state(&assessed["view"], "AssessAuthority"), "Completed");
    let assessment = assessed["view"]["caseFile"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["definitionId"] == "assessment")
        .unwrap_or_else(|| panic!("no assessment on file: {assessed}"));
    assert_eq!(assessment["value"], "approved at the desk");
}

/// A code the operation declares in `throws` faults the task with the
/// DECLARED name; another 4xx faults with its code.
#[test]
fn a_declared_throw_faults_the_task_with_its_declared_name() {
    let launched = assess_refund_launched();
    let pii = launch(&launched, "AssessRefund")["planItemInstance"]
        .as_str()
        .unwrap()
        .to_string();
    let declared = verdict(&launched, &pii, 404, "NOT_FOUND");
    assert_eq!(declared["kind"], "fault", "{declared}");
    assert_eq!(declared["errorName"], "NotFound", "{declared}");
    let forbidden = verdict(&launched, &pii, 403, "FORBIDDEN");
    assert_eq!(forbidden["errorName"], "FORBIDDEN", "{forbidden}");
    let faulted = settle(&launched, &declared);
    assert_eq!(item_state(&faulted["view"], "AssessRefund"), "Failed");
    let stamp = faulted["view"]["history"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(stamp["action"], "fault:NotFound", "{stamp}");
}

/// A task no session launched is the System principal's: a capability-gated
/// operation is never its to invoke.
#[test]
fn the_system_principal_never_invokes_a_capability_gated_operation() {
    let launched = assess_refund_launched();
    let pii = launch(&launched, "AssessRefund")["planItemInstance"]
        .as_str()
        .unwrap()
        .to_string();
    let mut snapshot: Value = serde_json::from_str(snapshot_of(&launched)).unwrap();
    snapshot["launchers"] = json!({});
    let plan = parse(&json::prepare_task(CASE, &snapshot.to_string(), &pii).unwrap());
    assert_eq!(plan["kind"], "fault", "{plan}");
    assert_eq!(plan["errorName"], "SYSTEM_FORBIDDEN", "{plan}");
    // An API-key launcher holds no credential the edge can present.
    snapshot["launchers"] = json!({ pii.clone(): "api_key:00000000-0000-4000-8000-0000000000d1" });
    let plan = parse(&json::prepare_task(CASE, &snapshot.to_string(), &pii).unwrap());
    assert_eq!(plan["errorName"], "EDGE_PRINCIPAL_UNSUPPORTED", "{plan}");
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

/// The scenario probes (issue #933): the required items `CompleteCase`
/// names, and the discretionary items offered — read off a snapshot, never
/// changing it.
#[test]
fn the_probes_name_blockers_and_planning_options_without_changing_the_snapshot() {
    let result = activated();
    let snapshot = snapshot_of(&result).to_string();
    let blockers: Vec<String> =
        serde_json::from_str(&json::blockers(CASE, &snapshot).expect("blockers")).unwrap();
    assert!(blockers.contains(&"AssessRefund".to_string()), "{blockers:?}");
    assert!(!blockers.contains(&"RefundSettled".to_string()), "{blockers:?}");
    let options: Vec<Value> =
        serde_json::from_str(&json::planning_options(CASE, &snapshot).expect("options")).unwrap();
    let approve = options
        .iter()
        .find(|option| option["item"] == "disc_ApproveRefund")
        .expect("ApproveRefund is offered once Assessment is active");
    assert_eq!(approve["definition"], "ApproveRefund");
    assert_eq!(item_state(&result["view"], "Assessment"), "Active");
    // Probing never moves the case.
    let again: Vec<String> =
        serde_json::from_str(&json::blockers(CASE, &snapshot).expect("blockers")).unwrap();
    assert_eq!(blockers, again);
    // Before Assessment is active nothing is offered.
    let options: Vec<Value> = serde_json::from_str(
        &json::planning_options(CASE, snapshot_of(&started())).expect("options"),
    )
    .unwrap();
    assert!(options.is_empty(), "{options:?}");
}

#[test]
fn a_retired_version_runs_and_is_gated_by_its_own_definition() {
    // The first generation's RefundDesk 0.9.0 gave `ReviewTicket` to the
    // `escalation` role (Manager); the latest gives it to `triage` (Agent).
    // An instance keeps its version, so the same agent is refused on the
    // retired instance and admitted on the latest one.
    let retired = retired_version();
    assert_ne!(retired, version());
    assert_eq!(
        cases_core::engine::surface(CASE, &retired),
        format!("{CASE}:{retired}")
    );
    let old = parse(
        &json::start(
            CASE,
            &retired,
            "22222222-2222-4222-8222-222222222222",
            &agent().to_string(),
            &seed(100).to_string(),
            NOW,
        )
        .expect("a retired version still starts its stored instances"),
    );
    assert_eq!(old["view"]["definitionVersion"], retired.as_str(), "{old}");
    let claim = |view: &Value| {
        parse(
            &json::authorize(
                CASE,
                "claim",
                "ReviewTicket",
                &agent().to_string(),
                &view.to_string(),
                "",
            )
            .unwrap(),
        )
    };
    let denied = claim(&old["view"]);
    assert_eq!(denied["status"], 403, "{denied}");
    let admitted = claim(&started()["view"]);
    assert_eq!(admitted["status"], 200, "{admitted}");
}

/// The events drain's System principal (issue #934).
fn system_event() -> Value {
    json!({
        "actor": "system:event:TicketType",
        "userId": null,
        "apiKeyId": null,
        "organizationId": ORG,
        "role": "system",
    })
}

#[test]
fn the_events_drain_writes_only_observed_items_and_skips_an_unchanged_row() {
    let result = started();
    let view = result["view"].to_string();
    let system = system_event().to_string();
    let gate = |verb: &str, item: &str| {
        parse(&json::authorize(CASE, verb, item, &system, &view, "").unwrap())
    };
    // The generated permit covers the case-file item holding the ticket by
    // identity — and nothing a session does.
    assert_eq!(gate("case_file_update", "ticket")["status"], 200);
    let unobserved = gate("case_file_update", "decision");
    assert_eq!(unobserved["status"], 403, "{unobserved}");
    let verb = gate("complete", "ReviewTicket");
    assert_eq!(verb["status"], 403, "{verb}");
    // A re-delivered (or feature-neutral) change leaves the case as it was.
    let update = |value: Value| {
        json!({
            "commandId": "event-1-ticket",
            "principal": system_event(),
            "action": { "kind": "caseFileUpdate", "item": "ticket", "value": value },
        })
        .to_string()
    };
    let snapshot = snapshot_of(&result);
    let same = parse(&json::apply(CASE, snapshot, &update(seed(100)["ticket"].clone()), NOW).unwrap());
    assert_eq!(same["outcome"]["status"], 200, "{same}");
    assert_eq!(same["view"]["sequence"], result["view"]["sequence"], "{same}");
    let mut changed = seed(100)["ticket"].clone();
    changed["refundCents"] = json!(250);
    let moved = parse(&json::apply(CASE, snapshot, &update(changed), NOW).unwrap());
    assert_eq!(moved["outcome"]["status"], 200, "{moved}");
    assert_ne!(moved["view"]["sequence"], result["view"]["sequence"], "{moved}");
}
