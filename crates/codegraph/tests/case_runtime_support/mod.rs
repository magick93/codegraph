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
/// Generation runs over a copy with those resolved; the golden, ingest and
/// hosting tests read the file verbatim. Recorded as follow-up gaps for the
/// epic #872 MVP (B6), which must run `examples/support` as written.
pub fn patch_support_for_generation(root: &Path) {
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
        .replace("            refundable = refundCents > 0;\n", "");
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
    assert_ne!(patched, source, "the support.ddd generation patch applies");
    std::fs::write(&path, patched).unwrap();
}
