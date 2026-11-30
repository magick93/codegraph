# TDD — single-write statement bodies publish (issue #844)

Status: **LANDED** on `claude/optimistic-faraday-sbahdy`.

## 0. The contract chosen

The issue offered two contracts: per-arm semantics (decision-gated on an
upstream arm-scoping construct) or single-transaction body saves (a change
to the statement-body execution contract). This slice lands the subset that
needs NEITHER: a body with **exactly one write site** already runs in one
transaction, so the publish can ride it through the slice-b seam
unchanged. Bodies with two or more write sites keep the R4
`statement-body` refusal, now pinned by a corpus case.

A write site is a place the lowered body flushes `patch` through the update
command: each flushing `self.save(..)` (including saves in `if`/`else`
branches — each counts) and the end-of-body flush of an inferred transition
the body never saves.

## 1. The change

- `ddd/body_lower.rs`: `BodyPlan.write_sites` + `BodyPlan.publishing_block`
  (the same lowering re-run with the flush calling `update_with_events(…,
  PUBLISH_OUTGOING_SLOT, extract_traceparent(&headers))`). `block` is
  untouched — every non-publishing handler is byte-identical
  (`handler_matrix_tests`).
- `BodyPlan::block_for(publish_arg)` is the one splice;
  `service_ops/render/basic.rs::body_block` uses it.
- `events/producer/collect.rs::classify_arm`: single-write body ⇒
  `Transition(state)` when it keeps the inferred edge, else `Patch`.
- `api/handler/producer.rs::attach_publish_args`: accepts such Body routes.

## 2. Pins

| Pin | What it proves |
|---|---|
| `ddd::body_lower::tests::a_single_save_body_carries_a_publishing_variant` | the variant differs ONLY at the flush; the slot is filled only for a publishing op |
| `ddd::body_lower::tests::a_two_save_body_has_no_publishing_variant` | two saves ⇒ no variant |
| `events::producer::collect::tests::{single,multi}_write_statement_bodies_*` | the arm classification |
| `events_producer_corpus_tests` | `relabelTwice` (two saves) is the documented R4 sentence and plans nothing; `relabel` (one save) plans; the CLEAN handler calls `update_with_events` with `JobOutgoingEvent::JobRelabelled`; the catalogue marks it `arm: patch` |
| `events_producer_compile_tests -- --ignored` | the generated app with the single-save `adjust` body publishing compiles (#551) |

## 3. Deferred

Multi-write bodies (needs the upstream arm-scoping construct, EV2
direction); a live-gate body leg.
