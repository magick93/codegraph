//! Shared helpers of the case-runtime tests (`case_runtime_tests`,
//! `case_runtime_compile_tests`).

use std::path::Path;

/// The codegraph-side gaps the verbatim upstream fixtures still trip when
/// the WHOLE design generates:
///
/// - support: the create-shaped `raise(NewTicket)` cannot map the standalone
///   boundary onto `CreateTicketRequest` — it omits the required
///   `refundCents` (issue #913: the machine state and the sole business
///   identity now default server-side, `refundCents` has no server value; the
///   example fix is upstream), so the copy drops `raise`;
/// - lending: `assess` is abstract (a 501 seam the case executor refuses), so
///   the copy designs `Borrower` with a repository and makes `assess` its
///   `findById` delegation.
///
/// Everything else in `support.ddd` generates verbatim since #912/#914/#915.
/// The verbatim `raiseRefund` declaration (pherolang#465: a statement body
/// that loads by the business identity and calls the domain op — lowered
/// since #912/#915). Tests that need a different shape replace it.
#[allow(dead_code)]
pub const RAISE_REFUND_VERBATIM: &str = "            /// Executed by the refund-desk case's `AssessRefund` service task,\n            /// so it carries a body: load the ticket, then ask the domain\n            /// whether the refund fits its limit (pherolang#465).\n            boolean raiseRefund(String ticketNo, int cents) capability RaiseRefund emits RefundRequested { ticketNo = ticketNo; refundCents = cents; } throws NotFound => TicketRepository {\n                let ticket = self.findById(ticketNo) else error NotFound(\"Ticket\", ticketNo);\n                return ticket.raiseRefund(cents);\n            }\n";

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
    let patched = source.replace(
        "            Ticket raise(NewTicket draft) emits TicketRaised;\n",
        "",
    );
    assert_ne!(patched, source, "the support.ddd generation patch applies");
    std::fs::write(&path, patched).unwrap();
}

/// The verbatim `RefundRaised` milestone (support.cmmn, pherolang#452): a
/// domain-event on-part the reference lowering bridges through the
/// host-raised listener `on_domain_event_ticket_RefundRequested`.
#[allow(dead_code)]
pub const REFUND_RAISED_VERBATIM: &str =
    "    /// The refund request the ticket's aggregate emits (`raiseRefund`'s
    /// `RefundRequested`), watched as a domain event: the reference
    /// lowering bridges it through a host-raised listener the host fires
    /// when the outbox row lands (pherolang#452).
    milestone RefundRaised {
        entry on ticket.RefundRequested;
    }
";

/// Drop `RefundRaised` (the Cloudflare Workflows edge does not raise
/// host-raised listeners yet — its copy omits the listener the run would
/// refuse).
#[allow(dead_code)]
pub fn strip_refund_raised(root: &Path) {
    let path = root.join("support.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let patched = source.replace(REFUND_RAISED_VERBATIM, "");
    assert_ne!(
        patched, source,
        "the support.cmmn RefundRaised strip applies"
    );
    std::fs::write(&path, patched).unwrap();
}

/// The ticket machine's `claim` edge (support.ddd).
#[allow(dead_code)]
pub const CLAIM_EDGE: &str = "                Open -> InProgress via claim;\n";

/// Make `ticket.claim` a transition the case file cannot observe
/// (pherolang#452): a `reassign` self-loop also enters `InProgress`, so the
/// reference lowering bridges `entry on ticket.claim` through the
/// host-raised listener `on_transition_ticket_claim` — watched by a new
/// `Claimed` milestone.
#[allow(dead_code)]
pub fn patch_support_for_transition_listener(root: &Path) {
    let path = root.join("support.ddd");
    let source = std::fs::read_to_string(&path).unwrap();
    let patched = source.replace(
        CLAIM_EDGE,
        &format!("{CLAIM_EDGE}                InProgress -> InProgress via reassign;\n"),
    );
    assert_ne!(patched, source, "the support.ddd reassign patch applies");
    std::fs::write(&path, patched).unwrap();
    let path = root.join("support.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let patched = source.replace(
        TICKET_SETTLED_VERBATIM,
        &format!(
            "{TICKET_SETTLED_VERBATIM}    milestone Claimed {{\n        entry on ticket.claim;\n    }}\n"
        ),
    );
    assert_ne!(patched, source, "the support.cmmn Claimed patch applies");
    std::fs::write(&path, patched).unwrap();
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

/// The verbatim anchor `author_support_timers` inserts before (the case-level
/// `TicketSettled` milestone).
const TICKET_SETTLED_DOC: &str =
    "    /// The ticket's own resolution, watched through its machine: `resolve`\n";

/// Author a timer-bearing `RefundDesk` in the scratch `support.cmmn` (issue
/// #911): `.cmmn` timer syntax (pherolang#464) — `FollowUpTimer`,
/// `UnpermittedTimer` and `SecondTimer` (`after "<duration>"`, children of
/// the case plan) plus the `FollowedUp` milestone on `FollowUpTimer.occur` —
/// so the REAL compiler, the reference lowering, the timer collector and the
/// Cedar planner produce the definition, the `TIMERS` table and the System
/// principal's `timer_fired` permits. The generator permits every collected
/// timer; [`revoke_timer_permit`] removes one to exercise the denied leg.
#[allow(dead_code)]
pub fn author_support_timers(root: &Path, duration: &str) {
    let path = root.join("support.cmmn");
    let source = std::fs::read_to_string(&path).unwrap();
    let timers = format!(
        "    /// A follow-up reminder (issue #911 gate).\n    timer FollowUpTimer {{\n        after \"{duration}\";\n    }}\n\
         \x20   /// A timer whose System permit the gate revokes.\n    timer UnpermittedTimer {{\n        after \"{duration}\";\n    }}\n\
         \x20   /// A second permitted timer.\n    timer SecondTimer {{\n        after \"{duration}\";\n    }}\n\
         \x20   /// Reached when the follow-up fires.\n    milestone FollowedUp {{\n        entry on FollowUpTimer.occur;\n    }}\n"
    );
    assert!(
        source.contains(TICKET_SETTLED_DOC),
        "the support case carries TicketSettled"
    );
    std::fs::write(
        &path,
        source.replacen(
            TICKET_SETTLED_DOC,
            &format!("{timers}{TICKET_SETTLED_DOC}"),
            1,
        ),
    )
    .unwrap();
}

/// Drop the System principal's generated `timer_fired` permit for
/// `RefundDesk/<listener>` from an emitted `case_policies.cedar` (a stale or
/// narrowed policy — the denied-timer leg).
#[allow(dead_code)]
pub fn revoke_timer_permit(cases: &Path, listener: &str) {
    let path = cases.join("case_policies.cedar");
    let text = std::fs::read_to_string(&path).unwrap();
    let needle = format!("Cases::Task::\"RefundDesk/{listener}\");");
    let kept: Vec<&str> = text
        .lines()
        .filter(|line| !(line.contains("\"timer_fired\"") && line.contains(&needle)))
        .collect();
    assert!(
        kept.len() < text.lines().count(),
        "the generated permit for {listener} exists"
    );
    std::fs::write(&path, format!("{}\n", kept.join("\n"))).unwrap();
}
