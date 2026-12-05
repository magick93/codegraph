# #971: compile the CMMN plan to native Workflow code

Issues: #971 (proposal), #970 §5 (the question), #917 (the decisions this supersedes for
`cloudflareWorkers`).

## Decision

On `cloudflareWorkers` the case runtime is **Cloudflare Workflows *or* cmmn-rs, never
both**. The ORM works the same way: SeaORM *or* Cornucopia, chosen per deployment.

- **cmmn-rs** is the modeller, the ingestion-time validator (the one reference lowering, run
  at ingest and in doctor) and the **conformance oracle**. It is no longer the edge runtime.
- **Each case version compiles to a native Workflow** whose structure follows the plan model.
  The Workflow's persisted steps are the case history, with no second copy of the engine
  state.
- **The read model shrinks** from the full mirror to a task index.
- **Kubernetes and monolith targets** keep the embedded cmmn-rs engine (#919, #935).

This supersedes #917 decision 1 (cmmn-rs as wasm inside every Workflow) and decision 2
(the Workflow loop as an opaque interpreter shell plus the full projection) for
`cloudflareWorkers` only.

### Why

The #917 shell runs two durable state systems for one case:
- the engine snapshot in step results;
- the projection rewritten on every step (`case_instance.body`, `case_plan_item`,
  `case_file_item`, `case_sentry_history`, `case_command_outcome`).

That causes the following:
- **Consistency machinery.** The `sequence <= EXCLUDED.sequence` guard and outcome polling
  exist only to keep the two copies consistent.
- **Opaque introspection.** Workflows shows `apply:{seq}` / `wait:{seq}:{n}`, never
  `SignAgreement`.
- **Limits from the shell, not the case.** The 768 KiB snapshot cap applies on every step,
  `STEP_BUDGET` is burnt three steps per command, and a `deadline` step precedes every wait.
- **Unreviewable output.** The generated TS can't be reviewed against the `.cmmn`. The #970 §1
  FEEL bug survived partly for that reason.

## Spike (hard parts 1–2): green under the local Workflows runtime

`crates/codegraph/tests/fixtures/case_workflows_compile_spike/` is run by the ignored
`case_workflows_compile_spike` test, using `@cloudflare/vitest-plugin` 1.8.2 and
wrangler 4.160.1, the generated worker's pins.

| Question | Result |
|---|---|
| An exit criterion races a task's pending `waitForEvent` (there is no cancel). Does the instance complete while the losing wait is still pending? | **Yes.** The race runs outside any step and is pinned by `step.do("<Task>:settled", () => winner)`. |
| Does a late `sendEvent` for a terminated task flip the outcome? | **No.** The send is accepted and ignored; the output is unchanged. |
| Does the task win when it completes first? | **Yes.** |
| Is the pinned winner cached for replay? | **Yes**: `waitForStepResult("<Task>:settled")` returns the winner. |
| Do buffered events sent before the waits reach successive same-type waits in order? | **Yes, FIFO**: `[0, 1, 2]`. |
| Does an event for an item that never opens block or leak into another wait? | **Neither.** |

**End to end.** The compiled crewbase `Onboarding` (`src/compiled/onboarding.ts`, a golden kept
equal to the compiler's output by a unit test) runs under the same harness:
- It passes PreStart → ReadyToStart → DayOne.
- Planning `VerifyWorkRights` into PreStart works.
- `PrepareAgreement` is exited by `AgreementSigned`, with the exit pinned in
  `PreStart/PrepareAgreement:settled`.
- A `Pending` update leaves ConfirmStart open. The `Active` update exits it: this is the #970 §1
  criterion the FEEL lowering made unreachable.
- The instance completes.
- A missing required milestone holds the case in PreStart.

Two of the spike results are proven only locally:
- **Replay.** It is proven through the cached step value. A forced eviction mid-race was not
  reproduced locally.
- **Production behaviour.** These results come from miniflare. Re-run the spike against a
  deployed Workflow before the compiled runtime leaves preview.

## Mapping (as implemented in `cases/compile`)

| CMMN | Compiled |
|---|---|
| Stage | `stage_<Id>(rt, sig, file)`. Children start concurrently (`rt.item`), and the stage resolves on its **required** items, or on all of them under `autoComplete`. |
| Human task | `rt.human("<Stage>/<Task>", task, role)`: a named `waitForEvent` of type `complete-<Stage>-<Task>`. It re-arms past the 365-day limit. With a task hook, an `:open` / `:closed` step writes the task index. |
| Milestone | `rt.milestone("<Stage>/<M>")`: a named step. |
| Timer listener | `rt.timer("<Stage>/<T>", ms)`: a named sleep. The ISO duration is resolved at generate time. |
| Automated task | `rt.automated("<Stage>/<T>", task)`: the host hook runs inside a named, retried step. |
| Sentry, several on-parts (AND) | `Promise.all` over the sources' `done` signals. |
| Several entry criteria (OR) | `rt.settle("<path>:entered", …)`: a race pinned by a step. |
| Exit criterion | `rt.settle("<path>:settled", { completed: work, exited: exit })`. |
| Case-file on-part plus if-part | `rt.caseFile(sentry, item, transition, (file) => <TS>)`. The if-part is compiled to TS, e.g. `field(file, "worker", ["status"]) === "Active"`, so FEEL leaves the runtime. The listeners (`rt.listen`) run from the start and keep the case file current. Each event's dispatch to armed sentries is pinned in a step, so a replay fires the same sentries. |
| Planning table | `rt.plan(stage, options, start)`: a loop over `plan-<Stage>` waits. A planned item runs as its own branch, named `<Stage>/<Item>#<n>`. |

### Supported subset, and refusals

The compiler refuses each of the following by name. With no interpreter fallback on the edge,
doctor reports the refusal per case, and the case keeps the in-host runtime until the
compiler covers it:
- repetition rules;
- manual activation rules;
- conditional required rules;
- a sentry mixing plan-item and case-file on-parts, or carrying several case-file on-parts;
- an if-part without a case-file on-part;
- on-part events other than `Complete` (tasks/stages) and `Occur` (milestones/timers);
- exit criteria on milestones or timers;
- timers with a start trigger;
- non-timer listeners;
- a stage with neither required items nor `autoComplete`;
- discretionary items that are not human tasks, and applicability rules.

crewbase's `Onboarding` and `Offboarding` compile within the subset; the unit tests pin this.

### Known gaps in the first compiler slice

- **Stage termination.** When a stage completes, CMMN terminates its still-open children. The
  compiled plan leaves their waits pending: harmless to the instance, which completes
  regardless. But until the stage-closed signal is raced into each wait, the case API must
  refuse commands for items of a closed stage, using the task index.
- **Claim / start.** These are task-index transitions only. The Workflow waits on `complete`.
- **The `create` on-part.** It sees the item the case started with as its first transition, as
  the engine does at start.

## Read model: the task index

Workflows has no cross-instance query, so the worklist and "which open instances hold
aggregate X" still need an index. It shrinks to **thin rows written by the step that opens or
closes each human task**: instance, case, org, task path, role, state, and the held aggregate
ids.
- Instance detail and history come from the Workflow (`status()` output and the step log).
- The `body` mirror and the per-step multi-table rewrite go away.

## Commands

The API authorizes with Cedar (the #970 §4 policies), validates against the index, then
calls `sendEvent` with the typed event (`complete-<Stage>-<Task>`, `plan-<Stage>`,
`casefile-<item>-<transition>`) and answers 202. The consuming step writes the outcome row
for clients that poll.

## Oracle

The C8 witnesses (`cases/scenarios`) run against both runtimes:
- the in-host cmmn-rs engine, which yields the expected plan-item transition traces;
- the compiled Workflow, under vitest-pool-workers, which must produce the same traces.

A divergence fails CI instead of production.

## Cost per transition (one human task completion)

| | #917 shell | Compiled |
|---|---|---|
| Workflow steps | `wait` + `apply` + `deadline`, plus `project` | the task's wait, plus the milestones it triggers (each a named step) |
| Durable writes | the engine snapshot (≤ 768 KiB) in the step result, plus 5 projection tables | the step results (small), plus 1–2 index rows |
| Failure when the read side lags | the case API reads a stale `body`; the sequence guard repairs it | the index lags by at most the opening/closing step; detail is read from the Workflow itself |

What is given up:
- the **single** CMMN engine on the edge (mitigated by the oracle);
- runtime support for the constructs the compiler refuses, until they are covered.

## Status

Landed with this record:
- the compiler (`crates/codegraph-generate/src/cases/compile/`) and its runtime
  (`compile/runtime.ts`);
- unit tests over Onboarding and Offboarding;
- the spike.

Not yet emitted into consumer trees. The case worker still runs the #917 loop until the
following land, all under `case_workflows_preview`:
1. emitting `src/workflows/<file_stem>.ts` from the compiled plan, with `runtime/compiled.ts`;
2. the task-index migration replacing the projection band;
3. typed-event commands in the case API and the drain;
4. oracle traces in `scenarios.spec.ts`.
