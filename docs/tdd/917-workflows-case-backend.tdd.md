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

## W3 (#931) and W5 (#918): the cases worker against a stubbed engine

**Opt-in.** The plane is generated only with `case_workflows_preview = true` under `[features]`.
It is a strict bool that defaults off, and it is threaded through `BuildPlan` →
`ProjectConfig.codegen` → `ValidationOptions`.

**Refusals.**
- Without the flag, a resolved Workflows hosting is the named `workflows_pending_refusal`. It
  is kept in `CaseProjection.pending` and enforced by `refusals_with(false)`.
- A monolith run whose cases are hosted on Workflows is refused. The plane is a set of
  workers, so the fix the refusal names is `deployment_topology = "workers"`.

**What is generated** (`cases/workflows.rs`, `templates/cases/workflows/*.tera`, under
`workers/cases/`):

- **The Workflow classes.** There is one `WorkflowEntrypoint` class per
  `(case, definition version)`, named `RefundDeskWorkflow{hash8}` with binding
  `CASE_REFUND_DESK_{HASH8}`. The definition is embedded verbatim, and wrangler sets
  `limits.steps = 25000`.
- **The run loop** (`runtime/loop.ts`):
  - Every engine call runs inside a `step.do`.
  - Engine steps never retry, so an engine failure becomes a `NonRetryableError`.
  - Step names are keyed by sequence plus a wait counter. The counter advances before each
    wait, because a rejected command leaves the sequence unchanged and a reused name would
    replay its cached event forever.
  - The authoritative Cedar gate runs inside the apply step.
  - A `waitForEvent` timeout fires the due timers.
  - An automated task is the named `AutomatedTaskUnsupported` failure until W4.
  - Snapshots are capped at 768 KiB, and a step-budget guard faults before the 25000-step
    ceiling.
- **The case API** (`index.ts`):
  - It keeps the C2 routes and status codes.
  - It authenticates like the generated worker middleware: `sk_` keys go through
    `public.verify_api_key`, and HS256 JWTs are resolved with `resolve_user_org` plus the
    BaseJump role.
  - It fast-fails against the projection.
  - Start creates the instance with `create({ id: instanceId })`.
  - An action calls `sendEvent`, then polls the persisted command outcome for 5 s or less,
    and answers 202 with a command URL if none arrives.
  - The stub engine answers 501.
- **The engine.** `core/index.ts` is a named stub (`CoreUnavailableError`) until `cases-core`
  lands (#930, blocked on #936).
- **The projection store**, selected by the CM5 `caseStore` resolution:
  - `postgres` reuses the `024000` tables and adds `024500_case_workflows.sql` (command
    outcomes, tenant RLS). It writes inside the #169 bundle, with a monotonic upsert on
    `sequence`.
  - `d1` uses `workers/cases/migrations/0001_case_projection.sql`. Every row and every query
    carries `organization_id`, and each write is one atomic `batch` guarded on the stored
    sequence.
- **The gateway** binds `CASES` (`WorkerScaffoldContext.cases_worker`), so
  `/api/v1/cases/*` forwards to the cases worker. With the field unset, the gateway
  templates render byte-identically (diffed against the pre-change templates).

**Finding.** The pinned compiler admits only `d1` as a `cloudflareWorkers` engine or case
store (`target_engines`), so a compiler-legal edge selects the D1 projection. The Postgres
variant is generated and typechecked through the renderer. The upstream ask is item 2 of
`docs/proposals/007`.

**Finding.** The workers-topology validation pass recurses past the 2 MiB test-thread stack
in a debug build. Tests that drive it run on a 32 MiB thread, the `with_compiler_stack`
size. Whether the production entry points need the same treatment is unverified.

**Gates.**
- `cargo test -p codegraph-generate --lib -- cases::workflows`: 8 tests covering naming,
  per-version classes, the stub, the loop's step keys and ordering, both projections, and
  the unknown-store refusal.
- `-- scaffold::worker::tests::gateway_binds_the_cases_worker_only_when_cases_run_on_workflows`.
- `cargo test -p codegraph --test case_workflows_tests`: the real driver over the support
  fixture with an edge `.deploy`, plus the refusal without the preview.
- `-- --ignored`: `npm install` plus `tsc --noEmit --strict` over the emitted worker, for both
  the D1 run and the Postgres renderer. The gate's first run caught a missing `override`.

**Deferred.**
- The real engine (#930/#936).
- Service and decision tasks (W4).
- `vitest-pool-workers` scenarios and the live gate (W6).
- Versioning ledger, events and doctor parity (W7).
- ES256 JWTs in the cases worker (it refuses them by name).
- Continue-as-new beyond the step budget.

## W4 (#932): automated tasks on the edge

**Red first.** The run loop threw `AutomatedTaskUnsupported` on every launch, and
`settle` was a named error, so support's `AssessRefund` stopped the instance. The KATs
below failed against that core (no `prepare_task`/`task_verdict`/`evaluate_decision`,
`settle` taking only the case name).

**Decisions.**

- **One binding table.** The edge renders the in-host `executor.tera` verbatim and the
  in-host `decisions.tera` with `edge` (the caller's clock), so the edge and the
  in-host dispatcher cannot disagree on what a task runs, how its body is read, or how
  an answer maps to a fault.
- **The Workflow is the outbox.** The call's answer is a persisted step result: a replay
  never calls again. The call step never retries; a thrown step (crash, 2-minute
  timeout) is an unknown outcome → `OutcomeLost`, the in-host rule. Only a definite
  undeclared 5xx retries, with the in-host backoff, up to 5 attempts.
- **The principal.** Operations run as the launching USER: the cases worker mints a
  5-minute HS256 session (`sub`, `aud = authenticated`) with the project's JWT secret,
  inside the call step; the domain worker re-resolves the user's current role, which is
  the in-host launcher re-verification. API-key launchers and the System principal hold
  no credential the edge can present: their operations fault
  `EDGE_PRINCIPAL_UNSUPPORTED` instead of borrowing a wider authority. The System
  principal's Cedar permits still gate (`invoke`, `settle`), as in-host.
- **Routes.** The gateway strips `/api/{v}/{domain}`, so the Workflow calls
  `/{segment}[/{id}]/actions/{snake}` directly on the domain worker over a per-domain
  service binding (`{DOMAIN}_WORKER`, the worker name the gateway binds).

**Residuals (recorded).** An isolate that dies after the domain worker committed but
before the step persisted re-runs the call on resumption (Workflows re-executes an
unfinished step): the call carries `Idempotency-Key: {instance}:{plan item instance}`,
which the generated op routes do not honour yet. A user with several organizations is
resolved to `resolve_user_org`'s choice by the domain worker. Edge outcomes write no
`case_audit` rows.

**Gates.** `case_workflows_tests -- --ignored generated_cases_core_compiles_and_runs`
(native KATs + wasm32 check, the `live-a` shard), the in-crate
`cases::workflows::tests::automated_tasks_call_the_domain_worker_once_as_the_launcher`,
and the `tsc --strict` typecheck of the D1 run and the Postgres renderer.

## W6 (#933), slice 1: the live gate

**Feasibility, measured here.**
- wrangler 4.160 runs Workflows locally: steps, `waitForEvent` and `sendEvent`.
- A Workflow module imports the wasm-bindgen `--target web` output through the CompiledWasm
  import. Cedar and dsntk both evaluate inside workerd.
- The release `cases_core.wasm` is 8.9 MB uncompressed.

**Findings the gate made.**
- `wrangler dev` children (`workerd`) outlive a killed node process. A leftover stub kept the
  `case-runtime-support` dev-registry name and silently answered the next run's binding, so
  the operation "ran" with zero calls recorded. Each dev server now runs in its own process
  group, which the gate kills, and each run has its own `WRANGLER_REGISTRY_PATH`.
- With no `[rbac.role_actors]` map, BaseJump `member` maps to the policy's last actor
  (`Manager`, which extends Agent), so it performs triage. The stranger leg therefore uses a
  role that maps to no actor.
- The wasm-bindgen CLI must match the library version exactly. The crate now pins `=0.2.130`,
  and CI installs the same literal.

**Teeth.** Removing the call's `idempotency-key` header fails the drive ("the call carries
the task's idempotency key"). The apply-step authorize cannot be reached past the API's
fast-fail gate over HTTP, so it stays unit-pinned by the run-loop pin.

## W6 (#933), slice 2: generated scenario specs

**Red.** No edge app shipped scenario tests: the C8 witnesses ran only
in-host, so a case-logic divergence between the in-host runtime and the
Workflow loop (snapshots, step keys, the apply-step gate) had no test.

**Feasibility (recorded).**
- `@cloudflare/vitest-pool-workers` is deprecated; its successor is
  `@cloudflare/vitest-plugin` (a Vite plugin: `cloudflareTest({ wrangler, miniflare })`).
- Pins at least two weeks old: plugin `1.8.2`, `vitest 5.1.0`, `vite 8.3.8`.
- npm 10.9 crashes resolving vitest's optional peers ("Cannot read
  properties of null (reading 'edgesOut')"), even in an empty project.
  `legacy-peer-deps=true` installs cleanly, and `vite` is then a direct
  pin, because the peer is skipped.
- The Workflows binding, the `CompiledWasm` import of the wasm-bindgen
  output, D1 (`applyD1Migrations`) and `introspectWorkflowInstance` all work
  in the pool without config changes. The Hyperdrive binding needs
  `CLOUDFLARE_HYPERDRIVE_LOCAL_CONNECTION_STRING_HYPERDRIVE` set to load at
  all; the scenarios never use it.

**Design.**
- **Commands.** Sent with `instance.sendEvent`, the API's path rather than
  `mockEvent`, so the apply-step authorize and `apply` run for every
  scenario command.
- **State.** The authoritative snapshot is read from step results,
  following the run loop's own step names. The D1 projection holds no
  snapshot, and the `blockers`/`planningOptions` probes need one.
- **Principal and automated tasks.** Bypass API key; automated tasks settle
  by fiat via `mockStepResult` on `prepare:`/`decide:`. Both mirror the
  in-host drive, which bypasses the gate and completes tasks itself. The
  real calls are slice 1's.

**Green.** RefundDesk, 12/12 in about 5 s. The live gate runs the specs and
holds the vitest JSON report to the spec's declared count.

**Teeth.** Making the interpreter's `start` a no-op fails 9/12.
