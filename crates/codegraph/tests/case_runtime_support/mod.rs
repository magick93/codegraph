//! Shared helpers of the case-runtime tests (`case_runtime_tests`,
//! `case_runtime_compile_tests`).

use std::path::Path;

/// The codegraph-side refusals the verbatim upstream `support.ddd` trips
/// when the WHOLE design generates (the case plane itself is unaffected —
/// the case lowering reads no DTO boundary or statement body):
///
/// - the create-shaped `raise(NewTicket)` cannot map the standalone boundary
///   onto `CreateTicketRequest` (it omits the required `refundCents`/`state`
///   columns and the `ticketNo` business id, which the sole `id` feature
///   forces to `Uuid` — #767 + #522), so the copy drops `raise`;
/// - the `TicketSummary` projection selects `ticketNo` (a `Uuid` column,
///   #522) as a `String` and derives the boolean `refundable` (projection
///   derives are numeric-only, #768), so the copy drops both members;
/// - `updateTicket`'s statement body loads by a parameter
///   (`self.findById(ticketNo)`) and reads `TicketState.Resolved`, both
///   outside the #662 lowering subset, so the copy drops the op.
///
/// - the case service tasks' operations must lower to an executable route
///   for the case executor (issue #875 — a 501 seam is a named refusal): the
///   verbatim `raiseRefund` binds `Ticket` through its `RaiseRefund`
///   capability (the case's own `.actor` policy reaches the graph since
///   #874) but its body (pherolang#465) loads by a parameter, outside the
///   #662 subset, so the copy makes it a `save` delegation on
///   `TicketRepository` declaring `throws NotFound` (the declared-error
///   fault mapping's real binding); the lending `assess` is abstract too, so
///   the copy designs `Borrower` with a repository and makes `assess` its
///   `findById` delegation.
///
/// Generation runs over a copy with those resolved; the golden, ingest and
/// hosting tests read the file verbatim. Recorded as follow-up gaps for the
/// epic #872 MVP (B6), which must run `examples/support` as written.
/// The verbatim `raiseRefund` declaration (capability-bound; since
/// pherolang#465 it carries a statement body that loads by a parameter —
/// `self.findById(ticketNo)` — which is outside the #662 lowering subset).
pub const RAISE_REFUND_VERBATIM: &str = "            /// Executed by the refund-desk case's `AssessRefund` service task,\n            /// so it carries a body: load the ticket, then ask the domain\n            /// whether the refund fits its limit (pherolang#465).\n            boolean raiseRefund(String ticketNo, int cents) capability RaiseRefund emits RefundRequested { ticketNo = ticketNo; refundCents = cents; } throws NotFound => TicketRepository {\n                let ticket = self.findById(ticketNo) else error NotFound(\"Ticket\", ticketNo);\n                return ticket.raiseRefund(cents);\n            }\n";

/// The verbatim `AssessRefund` input bindings (support.cmmn, pherolang#467):
/// they name `raiseRefund`'s parameters, which the generation copy's
/// parameterless delegation does not declare.
pub const ASSESS_REFUND_INPUTS: &str = "            // The ticket number reads off the ticket; the amount is the\n            // requested one (pherolang#467).\n            inputs { ticket cents = requested_cents }\n";

/// The verbatim `ScoreApplication` input bindings (lending.cmmn): they name
/// `assess`'s parameters, which the generation copy's `findById` delegation
/// does not declare.
pub const SCORE_APPLICATION_INPUTS: &str =
    "            inputs { statements = financials borrower }\n";

/// Drop `needle` from the `.cmmn` file at `path` (a generation copy whose
/// design no longer declares the bound parameters).
fn strip_from(path: &Path, needle: &str) {
    let source = std::fs::read_to_string(path).unwrap();
    assert!(
        source.contains(needle),
        "{} carries the input bindings",
        path.display()
    );
    std::fs::write(path, source.replace(needle, "")).unwrap();
}

/// The generation copy's `raiseRefund`: an executable `save` delegation.
pub const RAISE_REFUND_DELEGATION: &str =
    "            raiseRefund => TicketRepository.save throws NotFound;\n";

#[allow(dead_code)]
pub fn patch_support_for_generation(root: &Path) {
    patch_lending_for_generation(root);
    patch_support_only_for_generation(root);
}

/// The lending half of [`patch_support_for_generation`].
#[allow(dead_code)]
fn patch_lending_for_generation(root: &Path) {
    let lending = root.join("lending.ddd");
    let source = std::fs::read_to_string(&lending).unwrap();
    let patched = source
        .replace(
            "            CreditAssessmentResult assess(FinancialStatements statements, Borrower borrower) capability AssessCredit emits FinancialStatementsReceived, LoanApplicationSubmitted;\n",
            "            assess => BorrowerRepository.findById;\n",
        )
        .replace(
            "        case \"lending.cmmn\";",
            "        entity Borrower scaffold\n            repository BorrowerRepository {\n                findById;\n                findAll;\n                save;\n                delete;\n            }\n        case \"lending.cmmn\";",
        );
    assert_ne!(patched, source, "the lending.ddd generation patch applies");
    std::fs::write(&lending, patched).unwrap();
    strip_from(&root.join("lending.cmmn"), SCORE_APPLICATION_INPUTS);
}

/// The support half of [`patch_support_for_generation`] — for runs over the
/// support design alone (issue #878's deployment tests and MVP gate).
#[allow(dead_code)]
pub fn patch_support_only_for_generation(root: &Path) {
    let path = root.join("support.ddd");
    let source = std::fs::read_to_string(&path).unwrap();
    let patched = source
        .replace(
            "            Ticket raise(NewTicket draft) emits TicketRaised;\n",
            "",
        )
        .replace(
            "            ticketNo;\n            title;\n            state;",
            "            title;\n            state;",
        )
        .replace("            refundable = refundCents > 0;\n", "")
        .replace(RAISE_REFUND_VERBATIM, RAISE_REFUND_DELEGATION);
    // `updateTicket`'s statement body (`self.findById(ticketNo)` and the
    // `TicketState.Resolved` enum read) is outside the #662 lowering subset.
    let start = patched
        .find("            boolean updateTicket(")
        .expect("support.ddd declares updateTicket");
    let end = start
        + patched[start..]
            .find("            }\n")
            .expect("updateTicket's body closes")
        + "            }\n".len();
    let patched = format!("{}{}", &patched[..start], &patched[end..]);
    assert!(
        !patched.contains("self.findById(ticketNo)"),
        "the support.ddd generation patch replaces the bodied raiseRefund"
    );
    assert_ne!(patched, source, "the support.ddd generation patch applies");
    std::fs::write(&path, patched).unwrap();
    strip_from(&root.join("support.cmmn"), ASSESS_REFUND_INPUTS);
}

/// The verbatim `TicketSettled` milestone (support.cmmn): reached through
/// the ticket's `resolve` machine transition (state-observed, pherolang#452).
#[allow(dead_code)]
pub const TICKET_SETTLED_VERBATIM: &str =
    "    milestone TicketSettled {\n        entry on ticket.resolve;\n    }\n";

/// The events copy (issue #876): the milestone also PUBLISHES, so a
/// transition of the aggregate drives the whole chain — aggregate save →
/// case-file update → milestone → outbox message.
#[allow(dead_code)]
pub const TICKET_SETTLED_EMITTING: &str = "    milestone TicketSettled {\n        entry on ticket.resolve;\n        emits TicketResolved;\n    }\n";

/// Make `TicketSettled` emit `TicketResolved` (the events gates' copy).
#[allow(dead_code)]
pub fn patch_support_for_events(root: &Path) {
    let path = root.join("support.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let patched = source.replace(TICKET_SETTLED_VERBATIM, TICKET_SETTLED_EMITTING);
    assert_ne!(patched, source, "the support.cmmn events patch applies");
    std::fs::write(&path, patched).unwrap();
}

/// The verbatim `support.mox` `Ticket` ops read their parameter (`cents`) in
/// an `expr` body, outside the #517 mox-op subset: the domain-types crate
/// would declare a `mox_types` module the generator refused to write. Whole-
/// app builds (the compile gate, the MVP gate) drop the two ops from their
/// copy — a pre-existing gap unrelated to the case plane.
#[allow(dead_code)]
pub fn drop_unlowerable_mox_ops(root: &Path) {
    let mox = root.join("support.mox");
    let source = std::fs::read_to_string(&mox).unwrap();
    let start = source
        .find("    op boolean raiseRefund(")
        .expect("support.mox declares raiseRefund");
    let end = source[start..]
        .find("\n}\n")
        .map(|offset| start + offset + 1)
        .expect("the Ticket class closes");
    std::fs::write(&mox, format!("{}{}", &source[..start], &source[end..])).unwrap();
}

/// Synthesize a timer-bearing `RefundDesk` in the scratch copy (issue
/// #878): `.cmmn` has no timer syntax upstream, so the fixture carries no
/// timer listener. Adds `FollowUpTimer` + `UnpermittedTimer` (`duration`, children
/// of the case plan, plus a permitted `SecondTimer`) and the `FollowedUp` milestone on
/// `FollowUpTimer.occur` to the lowered definition, the two listeners to the
/// emitted `TIMERS` table, and — exactly as the generator emits it for a
/// collected timer (`cases::cedar`, pinned in-crate) — the System
/// principal's `timer_fired` permit for `FollowUpTimer` ONLY.
#[allow(dead_code)]
pub fn synthesize_timers(cases: &Path, duration: &str) {
    let path = cases.join("definitions/refund_desk.json");
    let mut definition: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let plan = &mut definition["plan_model"];
    let timer = |id: &str| {
        serde_json::json!({
            "id": id, "name": id,
            "kind": {"EventListener": {"Timer": {"duration_iso": duration}}},
            "entry_criteria": [], "exit_criteria": [], "control": null
        })
    };
    plan["plan_items"]["FollowUpTimer"] = timer("FollowUpTimer");
    plan["plan_items"]["UnpermittedTimer"] = timer("UnpermittedTimer");
    plan["plan_items"]["SecondTimer"] = timer("SecondTimer");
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
    let children = plan["plan_items"]["RefundDesk_plan"]["kind"]["Stage"]["children"]
        .as_array_mut()
        .expect("the case plan stage lists its children");
    for child in [
        "FollowUpTimer",
        "UnpermittedTimer",
        "SecondTimer",
        "FollowedUp",
    ] {
        children.push(serde_json::Value::String(child.to_string()));
    }
    std::fs::write(&path, serde_json::to_string(&definition).unwrap()).unwrap();

    let timers = cases.join("timers.rs");
    let text = std::fs::read_to_string(&timers).unwrap();
    // The table may already list generated timers (the lending case's
    // `AssessmentSla` since the pherolang 04dad98 fixtures, the compile pin's
    // v1 `CommercialLoan`, issue #881); RefundDesk carries none, so the
    // synthesized rows are prepended.
    let header = "pub const TIMERS: &[(&str, &str)] = &[\n";
    assert!(text.contains(header), "the fixture emits the timer table");
    assert!(
        !text.contains("(\"RefundDesk\","),
        "the fixture's RefundDesk carries no generated timer"
    );
    std::fs::write(
        &timers,
        text.replacen(
            header,
            "pub const TIMERS: &[(&str, &str)] = &[\n    (\"RefundDesk\", \"FollowUpTimer\"),\n    \
             (\"RefundDesk\", \"UnpermittedTimer\"),\n    (\"RefundDesk\", \"SecondTimer\"),\n",
            1,
        ),
    )
    .unwrap();

    let policies = cases.join("case_policies.cedar");
    let mut text = std::fs::read_to_string(&policies).unwrap();
    text.push_str(
        "\npermit(principal == Cases::System::\"case-runtime\", action == \
         Cases::Action::\"timer_fired\", resource == Cases::Task::\"RefundDesk/FollowUpTimer\");\n\
         permit(principal == Cases::System::\"case-runtime\", action == \
         Cases::Action::\"timer_fired\", resource == Cases::Task::\"RefundDesk/SecondTimer\");\n",
    );
    std::fs::write(&policies, text).unwrap();
}
