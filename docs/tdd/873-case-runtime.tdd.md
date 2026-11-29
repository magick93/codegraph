# TDD record — issue #873 (epic #872 C1): the embedded CMMN case runtime

## Scope

Issue #873 asks for:

1. `DddModel.cases` (CM1) read → one `CaseDefinition` per case, reusing the
   reference lowering.
2. The cmmn-rs engine embedded in the `.deploy` hosting component.
3. A generated case instance store (instances, plan-item states, case file,
   sentry history, definition version).
4. Startup load + validation, failing fast on an engine deserialization error.
5. Generated-project tests: the `lending` and `support` cases load and start.

## Upstream reality (decided at planning)

`yestechgroup/pherolang#425` (CM1) and `#432` (CM8) are **open**: the `.ddd`
artifact carries no `cases` collection (`DDD_MODEL_FORMAT_VERSION` is 3), so
the CM1 wire shape deliverable cannot be implemented against any revision.

What DOES exist is the CM6 surface (`pherolang#436`, merged):
`compile_cmmn_str` with the five import buckets, resolved
`execute <alias>.Service.op` bindings, and `phero-backend-cmmn`'s reference
lowering. C1 therefore rides the standalone `.cmmn` artifact — consistent
with epic #872's D1 principle (codegraph consumes artifacts, never sources):
a `.cmmn` file IS an artifact surface. When CM1 lands, the same graph plane
and the same lowering take a `DddModel.cases` reader beside the `.cmmn`
pass; nothing in this slice is thrown away.

`cmmn-rs` could not be consumed as a git dependency at all (its
`xstate-core`/`xstate-ir` deps were `path = "../restingstate/..."`, which
cannot resolve from a checkout). Fixed upstream first:
**yestechgroup/cmmn-rs#3** (merged, `4482fed2`) pins them by rev at the same
restingstate commit codegraph carries (one restingstate in every tree), and
a scratch consumer proved the git path end to end before merge. The repo was
PRIVATE at that point, which surfaced as a CI-only failure: the PR's `test`
job could not clone it (a runner's token has no grant on another org's
private repo). It is now public like its siblings (pherolang, restingstate),
which is also what every generated case runtime needs — a pinned private
dependency would force credentials on consumers.

## The pherolang bump (`958acd0b` → `a0498bf8`)

Prerequisite, not scope. Fallout found and fixed red-first:

- `phero_driver::check_integrity` gained the case bucket — every call site
  passes it (doctor now passes the compiled `.cmmn` models, so pherolang's
  `X0016`/`X0017` case checks run over real artifacts).
- `E0416`: a repeated `emits` name in one clause is now a compile error, so
  the events-producer R5 fixture line was removed; R5 stays as the
  stale/hand-built-artifact gate, unit-pinned on the planner
  (`r5_duplicate_emission`), exactly the #668 word-table posture.
- `GRAPH_FORMAT_VERSION` 16 → 17 (the new `:CaseModel` node) with the
  artifact-kit fixture rename + all five literal sites + both kit KAT
  literals.
- The workers-gate wrapper (path deps into this repo) gained the new
  `RunArgs` field; `cargo fmt` reflowed the mechanical `RunArgs`/`DoctorArgs`
  construction updates across the test suite.

## Design decisions

- **One lowering at ingest, bytes in the graph.** `phero_backend_cmmn::generate`
  runs in the ingest pass; the lowered JSON rides `CaseNode.definition_json`
  and generation embeds it verbatim. There is no second lowering to drift,
  and the node-free gate byte-compares against pherolang's own goldens
  (`lending.case.json`, `support.case.json`).
- **The definition version is a content hash** (FNV-1a 64 hex, the
  workspace's existing checksum convention — no new dependency in
  codegraph-core). Instances record it; a regenerated definition is a new
  version by construction.
- **The engine port is synchronous, the app is async.** `CaseService` calls
  run on `spawn_blocking`; `PgCaseRepository` opens one connection per
  operation and installs the #169 scoped session inside an explicit
  transaction (`SET LOCAL ROLE` outside a transaction would silently not
  apply — the first implementation had exactly that bug and the compile gate
  is where the shape was reviewed).
- **Startup fails fast.** `CaseRuntime::new` deserializes + validates every
  embedded definition; `server.rs` builds it with `?`. No fallback to
  "disabled plane".
- **Monolith only (v1).** Workers topology emits nothing and warns: the
  deployment projection is C6's scope.
- **Testability seam**: `service_with(case, repository)` builds the validated
  service over any `CaseRepository`, which is how the compile gate executes
  "load and start" without a database.

## Gates

Node-free (PR CI):

```bash
cargo test -p codegraph --test case_runtime_tests            # 9
cargo test -p codegraph --test case_runtime_compile_tests    # 1 (#551 pin; builds a scratch crate)
cargo test -p codegraph --test pherolang_fixture_sweep       # .cmmn legs
cargo test -p codegraph --test artifact_kit_tests            # the v17 fixture
```

The compile gate's first runs caught real defects the string pins could not:

1. a non-`'static` `&str` escaping into `spawn_blocking` (E0521) — the case
   name is now owned before the closure;
2. the `KNOWN_CASES` literal emitted with unescaped quotes — the module did
   not parse;
3. the stack depth of the fixture's mox ingest exceeded the default 2 MiB
   test thread — the gate runs its generation on a 32 MiB thread.

## The stack finding (found by the gate sweep)

The pinned compiler resolves the Rune (`.rosetta`) builtin models on EVERY
domain lowering, and the new Rune expression parser (`phero_syntax::rune`)
recurses per nesting level. On a 2 MiB thread — the tokio worker default,
which is where the async driver and every consumer's `#[tokio::main]` run the
ingest — a model with `import sigil` overflows the stack. `ddd_pipeline_tests`
(the library fixture) failed on master's compiler settings and passed on the
previous pin, confirming the bump caused it; gdb's backtrace showed
`phero_syntax::rune::expr::expression <- sigil_syntax::parse <-
phero_rune_resolve::builtin_files`.

Fix in codegraph: `ingest/compiler_stack.rs` runs every phero compile
(`compile_files`, `compile_ddd_str`, `compile_evt_str`, `compile_cmmn_str`,
`compile_dmn_str`, `compile_deploy_str`, `compile_actors_str`, and the
`phero_ifml` compile/check/manifest entry points) on ONE dedicated 32 MiB
scoped thread, with transparent wrappers so call sites only change path. The
ingest, doctor, LSP, migrate and IFML paths all route through it, so the
recursion depth no longer depends on whichever executor runs the ingest.
Upstream follow-up: `stacker::maybe_grow` (or an iterative parser) in
`phero_syntax::rune`; the helper can then be retired.

## Recorded follow-ups

- CM1 `DddModel.cases` reader (same plane, same lowering).
- CM8 upstream validation of the lowering in pherolang CI.
- C2–C9 (API/worklist, executors, lifecycle events, Cedar case
  authorization, deployment projection, audit/OTel, scenario tests, instance
  versioning).
- A live Postgres round-trip gate for `PgCaseRepository` (the compile gate
  proves the plane compiles and the engine starts; the SQL is
  emission-pinned and relies on the platform's `public.get_current_org_id()`
  contract).
- `.dmn` graph ingest (#671) — decisions compile in-memory for the case
  compile only.
