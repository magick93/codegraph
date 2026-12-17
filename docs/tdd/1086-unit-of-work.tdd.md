# Issue #1086 — one transaction per request, pipelined round trips

## Problem

Generated persistence opened a transaction per repository call
(`client.transaction()` → `set_rls_session_vars` → one call → `COMMIT`).
Measured on Workers + Hyperdrive (crewbase staging): statements take 0.1 ms
in Postgres while the round trip between them is ~67 ms; `BEGIN`/`set_config`/
`COMMIT` were 69% of all statements. A 5-input decision op ran ~8
transactions (~32 round trips), and its inputs and write were not one
snapshot or rollback scope.

## Decisions

1. **Explicit threading, not a task-local.** Each query/command method has a
   `*_in(&self, tx, …)` twin; old signatures stay as wrappers. Compile pins
   see every call.
2. **One post-pass for the HTTP plane** (`api::unit_of_work::thread_unit`)
   instead of editing each template/renderer: it rewrites principal-passing
   calls and wraps the handler body in an `async` block so every early return
   and `?` rolls back and every `Ok` commits once. Templates, Rust-rendered
   service-op/guard/invariant/decision/include blocks and `_exec` callables
   are covered by one rule.
3. **`DbTx::Unit(&DbClient)`**: a manual `BEGIN` on the borrowed client lets
   `BEGIN` be pipelined with the session bundle; existing consumers of `&DbTx`
   (hook adapter, event publish, case triggers) are unchanged.
4. **`COMMIT` is not pipelined** with the request's statements. A multi-
   statement read (a root then its children) would send later statements
   after the queued `COMMIT`: outside the transaction and without the RLS
   session. Reads release with a ROLLBACK that is sent but not awaited.
5. **Pipelined reads only where independent**: one level of a hydration (all
   child tables + root junctions), and a run of checked-SQL read models in one
   `invokes` entry (they bind record fields, never each other's rows).
6. **`bulk_create` keeps per-item transactions** (its contract is per-item
   isolation).

## Round trips (cornucopia, pipelining on)

| request | before | after |
|---|---|---|
| GET with one child level | 11 | 4 (BEGIN+bundle, root, children, COMMIT-free release) → 3 awaited |
| PUT + reload | ~8 | BEGIN+bundle, update stmts, reload, COMMIT |
| 5-read-model decision op | ~32 | BEGIN+bundle, load, 5 reads (1), update, reload, COMMIT ≈ 8 |

## Verification

- `codegraph-generate` lib tests (incl. `api::unit_of_work` KATs and
  `a_child_level_reads_in_one_round_trip_when_pipelined`).
- `worker_wasm_compile_tests -- --ignored` (native + wasm32; the #536 teeth
  leg is now refused at `Tx::after_commit`'s `Send` bound).
- `grafeo_e2e_tests :: grafeo_generated_code_compiles` (SeaORM app,
  warning-free).

## Follow-ups

- A live gate counting round trips through a proxy.
- Verifying pipelining against hosted Hyperdrive (`db_pipelining = false` is
  the escape hatch).
- Joining grandchild levels across sibling children; the injected-guard
  `authorize` helper still opens its own unit.
