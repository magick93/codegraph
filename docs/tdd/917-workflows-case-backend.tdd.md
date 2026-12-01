# #917: Cloudflare Workflows case backend (W0 spike + W1 projection)

Tracking issue: #917. Slices: W0 #928, W1 #929, W2 #930, W3 #931, W4 #932, W5 #918,
W6 #933, W7 #934. Epic: #872.

## Decision

Cases on `cloudflareWorkers` run on **Cloudflare Workflows**, not on a Durable Objects
`CaseRepository`. The original #917 design is superseded.

A Workflow instance provides each of the following as a platform primitive:

- **Durable, single-writer state:** persisted `step.do` results, up to 1 MiB per step.
- **Serialized input:** `step.waitForEvent` / `instance.sendEvent`. An event sent before the
  matching wait is buffered.
- **Timers:** the `waitForEvent` timeout (1 s to 365 d, default 24 h) and `step.sleepUntil`.
- **Retries:** `step.do` retry config and `NonRetryableError`.

On Durable Objects we would have had to build each of these by hand: a CAS store, an outbox,
a timer index and lease, and alarms.

How the backend is built:

- **Engine.** The generated Workflow is TypeScript, because Workflows supports only TS and
  Python. The CMMN semantics run in cmmn-rs compiled to wasm.
- **Read model.** The Workflow instance is the authority for case state. The worklist,
  history, claims and cross-instance queries come from a configurable projection store:
  `postgres` (Hyperdrive) or `d1`.

The full design is in the body of #917.

## W1: projection (landed with this record)

`cases/deploy.rs::project` decides how a case is hosted:

| Edge input | Result |
|---|---|
| A `cloudflareWorkers` profile mapping the hosting component's kind to `cloudflare.workflows` | `CaseWorkflowHosting { case, deployment, profile, component, case_store }` |
| `cloudflare.durableObjects` (the superseded mapping) | Named refusal that points at `cloudflare.workflows` |
| No mapping | Named refusal naming the mapping the profile lacks |

How the projection store is chosen:

- It uses the CM5 rule-12 resolution: the host's `caseStore`, else the connected database's
  `engine`, else `postgres`. A Workflows hosting has no run-level default.
- `postgres` and `d1` are accepted. Anything else is a named refusal.

Until W3 (#931) lands, a resolved hosting is still refused by name
(`workflows_pending_refusal`). A case plane that silently emits nothing must never pass
validation. Delete that refusal with #931.

In-host behaviour is unchanged. The edge-only refusal text moved from "the Durable Objects
case backend is deferred" to the Workflows mapping.

## W0: spike results

### Q1: does the engine stack compile for `wasm32-unknown-unknown`?

Each crate was checked with `cargo check --target wasm32-unknown-unknown` in a scratch
workspace on the repo toolchain (1.100.0).

| Crate | Result |
|---|---|
| `cedar-policy ~4.15` | **Compiles.** |
| `cmmn-core`, `cmmn-json`, `cmmn-engine` @ 4482fed2 | **Blocked**, by the four issues below. |
| `phero-backend-dmn` @ 4168a7aa (dsntk fork `yestechgroup/dsntk-rs@b926458`) | **Blocked**, by the same dsntk issues. |

The blocking issues, in the order they surfaced:

1. **`uuid` needs a randomness source on wasm32.**
   - Fix: enable `uuid = { features = ["js"] }` in the core crate. Feature unification
     carries it to the dependencies.
2. **`dfp-number-sys` 0.2.14 (Intel's C decimal-float library).**
   - It sits behind `dsntk-feel-number`, which is the FEEL number type for both if-parts
     and DMN.
   - Its `cc` build fails on `sys/signal.h`, because wasm32-unknown-unknown has no libc.
   - Even if it built, the C objects need libc at link time.
   - **This is the real blocker.**
3. **`dsntk-feel-number` is 64-bit only.** Its `isize`/`usize` conversions are
   `compile_error!` on 32-bit targets.
   - Fix: convert through `i64`/`u64` with `try_into` (patched in the spike).
4. **`dsntk-feel-evaluator` uses `reqwest::blocking` unconditionally**, for the external
   Java-function evaluator.
   - Fix: gate it off wasm32 (patched in the spike).

With 2 stubbed (build script skipped, `libc` C types replaced by `core::ffi`), and with 3 and
4 patched, the whole cmmn-engine stack **type-checks for wasm32**. Nothing else in the engine
is wasm-hostile.

**What has to be done before W2:**
- Add a pure-Rust decimal backend for `FeelNumber`, behind a feature, to replace
  `dfp-number-sys` (for example a decimal128 implementation in Rust).
- Fix the two dsntk source issues (3 and 4).

These changes belong in the `yestechgroup/dsntk-rs` fork, and cmmn-rs must then depend on that
fork, not on crates.io `dsntk 0.3.0`. That keeps a single dsntk in the tree.

The alternative is to statically link wasi-libc into a `wasm32-unknown-unknown` module for
the C library. It was rejected: signal and fenv emulation is fragile, and it leaves WASI
imports that the Workers runtime would have to satisfy.

FEEL numeric conformance must be re-proven against the pure-Rust backend, because rounding
semantics are part of the DMN contract. Run the existing `phero-backend-dmn` goldens under
both backends.

### Q2: can a Workflow TS module import wasm-bindgen output?

Open. This needs node and wrangler. Answer it in W2/W3 with the `tsc` gate and a
`wrangler dev` smoke test.

### Q3: are buffered same-type events delivered FIFO?

Open. The docs confirm that an event sent before the matching `waitForEvent` is buffered,
but they do not state the ordering. Answer it in W3 with a `vitest-pool-workers` probe.

Fallback if events are not FIFO: every command carries the snapshot sequence it was issued
against, and the apply step answers a stale command with a 409.

### Q4: does the pinned pherolang compiler accept `api -> cloudflare.workflows`?

**Only beside the Durable Objects mapping.** The mapping vocabulary is open. However, the CM5
capability check (`phero-driver/src/deploy.rs`, `CASE_HOSTING_MAPPING`) requires
`<kind> -> cloudflare.durableObjects` for any case-owning component on `cloudflareWorkers`.
Without it the compiler reports that `durableState` and `timers` are not provided.

Interim rule: a `.deploy` declares both mappings, and codegraph hosts the case on Workflows
whenever the Workflows mapping is present.

`case_deployment_tests::a_workflows_mapping_resolves_a_cloudflare_workflows_hosting` pins both
halves:
- both mappings resolve to a Workflows hosting;
- a Workflows-only edge is refused by the compiler.

The upstream ask is to accept `cloudflare.workflows` as providing `durableState` and `timers`.
It is drafted in `docs/proposals/007-cmmn-cloudflare-workflows.md`. When it lands, flip the
second half of the test and drop the Durable Objects mapping from the fixtures.

## Gates

- `cargo test -p codegraph-generate --lib -- cases::deploy`
  - 11 KATs, including the Workflows hosting, the store resolution, an unsupported store,
    another kind's mapping, and the superseded mapping refusal.
- `cargo test -p codegraph --test case_deployment_tests`
  - Includes the real-compiler mapping pin for Q4.
