# TDD — the workers/cornucopia publishing leg is live-gated (issue #842)

Status: **LANDED** on `842-workers-producer-live-gate`.

## 0. The gap, verified

Issue #820 slice (b) landed the events-producer publishing seam on BOTH
persistence legs — `templates/events/emit.tera` renders
`publish_{channel}_in_tx` over `&impl ConnectionTrait` for SeaORM and over
`&impl GenericClient` for cornucopia — but its live evidence
(`events_producer_live_gate`) boots the MONOLITH (SeaORM) app. Nothing
executed the cornucopia leg: it was template-pinned and wasm-compiled only
(`worker_wasm_compile_tests`). The transaction property the seam promises —
*a failing publish rolls the write and the earlier publishes back* — was
live-proven on SeaORM alone.

Service-op action handlers are monolith-only (the #338/#590 posture), so
the workers plane cannot be driven over HTTP. The issue sanctions the
alternative this gate takes: **a harness-level invocation of the generated
command path** (the `hooks_cornucopia_runtime_tests` pattern — assemble the
emitted command path verbatim over real Postgres). Worker routing of the
action plane is therefore NOT a prerequisite, and is not landed here.

## 1. Design

- **Generate with the workers topology, harvest the worker crate's own
  files.** `driver::run` over the payroll fixture with the
  `workers-cornucopia` profile (`dependency_strategy = "path"`,
  `events_producer = true`). The gate assembles
  `workers/payroll/src/{command.rs, repository.rs, dto_*.rs,
  events/{contracts,emit}.rs, db_client.rs, error.rs, domain/payroll/errors.rs,
  codelist/mod.rs, api/links.rs}` VERBATIM into a scratch crate, so what is
  proven is exactly what the worker compiles — not a monolith-cornucopia
  stand-in.
- **One hand-written repository stand-in.** The generated
  `cornucopia_repository_impl.rs` needs the cornucopia CLI's typed query
  functions (no CI lane owes that); the stand-in spells the generated
  trait's exact method set (`create` / `find_by_id(db, id, include_deleted)`
  / `update` / `delete` / `list`, every box the #813
  `Box<dyn Error + Send + Sync>`) with REAL SQL through the erased
  `GenericClient` — the publish block's post-write re-read rides
  `find_by_id`, so the row must come back with the DTO's own field names.
  The repository plane has its own pins; this gate targets the publish seam.
- **Drive the seam the action handler drives.** The scratch test calls
  `update_with_events(row, UpdatePayRunRequest { pay_run_status: Posted },
  …, &[PayRunPosted, PayRunAudited], Some(TRACEPARENT))` — the call the
  monolith action handler makes for `approve`.
- **A real API key id.** The generated RESTRICTIVE `scope_enforced_*`
  policies resolve `app.current_api_key_id` against a real key, and the
  command's `set_rls_session_vars` always writes that GUC — so the harness
  provisions a wildcard-scoped key and passes its id (a random uuid answers
  P0403). The command's own session-context bundle is the RLS boundary —
  since #888 one round trip whose last entry is
  `set_config('role', 'app_user', true)`, so `current_user` is `app_user`
  inside the transaction;
  the scratch test's admin connection (the DB owner: BYPASSRLS on the
  Supabase image) seeds rows and reads the FORCE-RLS tables for assertions.
- **Fixture delta.** Under the workers topology every pgmq queue needs
  exactly one draining worker, and an all-primitive event votes for no
  domain (`events/placement.rs` Tier 2 → Tier 4 hard error). The monolith
  fixture's `PayRunAudited { total: int }` therefore hard-errors "no drain
  under the workers topology"; the gate's `PayRunAudited` carries
  `payRunStatus: PayRunStatus`, so both channels resolve to the payroll
  worker.
- **Scratch crate mechanics.** `[workspace]` in the app manifest makes it
  its own root — cargo would otherwise walk up into the repo's workspace
  and reject it as a non-member. The scratch `CARGO_TARGET_DIR` lives beside
  the swept source tree, so the dependency cache survives every run (the
  #694 split). `#![allow(warnings)]` at the scratch root: the lib modules
  are the generated files verbatim, and their lint surface belongs to the
  compile pins.
- **Shared gate setup.** `prepare_pgmq`, `stage_migrations` and the one-shot
  `apply_pgmq_band` moved out of the monolith gate into
  `test_framework/pgmq.rs`; both producer gates run ONE implementation of
  the #820b setup dance.
- **No generated output moved.** No template, generator or graph change;
  every canary and golden is untouched.

## 2. Gates

| Gate | Command | Pins |
|---|---|---|
| **Node-free PR-CI pin** | `cargo test -p codegraph --test events_producer_workers_runtime_tests` | `generated_workers_producer_tree_is_assembly_ready`: every `VERBATIM_FILES` entry exists in the worker crate (the ONE list the pin and the assembly read); the emitted `domain-types` crate exists; `publish_{payroll,audit}_in_tx(client: &impl GenericClient, …)` + two `SELECT pgmq.send($1, $2)` binds + no `ConnectionTrait`; inside `update_impl`: write → publish → the path's ONE commit, each publish binding `&tx` first; `update_with_events` exists; the producer identity in the publish context; both catalogue marks naming their real queues; the worker owns the drains |
| **Live gate** | `cargo test -p codegraph --test events_producer_workers_runtime_tests -- --ignored --nocapture` | scratch DB → prelude → `apply_pgmq_band` → `app_user` has `USAGE` on pgmq → a scoped key id → the scratch workspace compiles and its three legs pass |
| Leg 1 (live) | — | one typed envelope per channel: `event`/`event_type`/`version`/`channel`/`domain`; payload `pay_run_id`/`total`/`pay_run_status`/`previous_state`/`next_state`/`correlation_id`/`organization_id`/`occurred_on`; `entity_table`/`entity_id`; `traceparent`; `tenant_id`; the row is `Posted` |
| Leg 2 (live) | — | the audit queue renamed away → `update_with_events` answers `Err`, `q_events_payroll` gains no row (the FIRST publish rolled back too), the row is still `Draft` |
| Leg 3 (live) | — | the queue restored → the replay publishes both; exactly one row per event per committed approve; the row is `Posted` |
| Monolith leg (regression) | `cargo test -p codegraph --test events_producer_live_gate -- --ignored --nocapture` | green after the shared-helper refactor (65 s, boots the app, drives the action over HTTP) |
| Lane pairing | `cargo test -p codegraph --test ci_local_contract` | the two new `run:` steps appear in the justfile |
| Support matrix | `cargo test -p codegraph --lib init::support_matrix` | the ordered feature list is unchanged; the `events producer` reason no longer claims "no live gate" |
| Cache reclamation | every gate binary including `gate_reset` | `a_build_cache_is_reclaimed_whole` (app build + scratch build, the source tree untouched), `an_absent_build_cache_is_not_an_error` |

## 3. Red → green (what each run taught)

1. **RED (TOML)** — `failed to parse profiles config: duplicate key
   domain_types_base`. The `workers-cornucopia` profile already pins a
   `domain_types_base`; the surgery must REPLACE it, not add beside.
2. **RED (assertion bug)** — "the publish must sit between the write and
   the commit". The first cut searched `tx.commit()` from the file start
   and found the CREATE path's commit. Fixed by searching after the publish
   block — then shown still too loose by mutation C (§4).
3. **RED (assembly)** — `error[E0583]: file not found for module
   command` ×12. The verbatim files were copied to `app/<path>` instead of
   `app/src/<path>`: `VERBATIM_FILES` is relative to the worker's `src/`.
4. **RED (stand-in)** — `the trait bound u64: ToSql is not satisfied`.
   tokio-postgres has no `ToSql` for `u64`; the paging arithmetic binds as
   `i64`.
5. **GREEN** on the lane's Supabase image (real pgmq 1.5.1): 16 migration
   files applied, `app_user` granted, all three legs in 12.9 s warm.

## 4. Mutation teeth (run, red, restore)

**A — the cornucopia publish is a no-op** (`templates/events/emit.tera`:
the `client.execute("SELECT pgmq.send($1, $2)", …)` replaced by
`let _ = (queue, envelope);`).

Node-free pin:

```
assertion `left == right` failed: both channels bind the envelope as a JSONB parameter
```

Live gate:

```
thread 'producer_publishes_rolls_back_and_replays_inside_the_cornucopia_transaction' panicked at tests/runtime.rs:152:5:
assertion `left == right` failed: exactly one PayRunPosted message
```

**B — the publish error is swallowed**
(`events/producer/render.rs`: the publish call's
`.map_err({domain_error}::from_repo_err)?;` → `.ok();`). Leg 1 still passes
(the publish itself works); leg 2 fails:

```
a failing second publish must fail the save, got Ok(())
```

**C — the publish moves past the commit**
(`templates/ddd/command_update.tera`: `tx.commit()` placed before
`{{ producer.publish_block }}`). **The first cut of the ordering pin PASSED
— vacuously.** It searched the commit after the publish in the WHOLE file,
found the delete path's commit further down, and the order check held. The
pin now slices `update_impl`'s own body (`method_body`), asserts exactly
one commit inside it, and checks each publish binds `&tx` first:

```
the publish must sit between the write and the commit
```

Restored after each; the clean tree is green on both layers.

## 5. The CI run: a disk ceiling, not a gate defect

The first `test-ops-integration` run: lint, test and audit green; BOTH
producer steps green (the workers leg 2 m 17 s — all three legs — and the
monolith leg 3 m 32 s); and then the **design-invariant gate behind them
failed with `No space left on device` on the runner's own diag log**, its
step having produced no test output at all.

The two gates add ~2.7 GB of build output to the job (1.8 GB for the
monolith app build, 0.9 GB for the scratch workspace — in line with the
job's other app-building gates), on a runner that was evidently already
within that margin of its ceiling. Two fixes:

- **Headroom, the way the `test` job already has it**: the ops job now runs
  `jlumbroso/free-disk-space` before its toolchain step — tooling only
  (`docker-images: false`: the job's Supabase service container is already
  running when steps begin, and the media gate pulls RustFS mid-job).
  `large-packages` removes azure-cli, Chrome, Firefox, PowerShell, mono,
  LLVM, PHP, MongoDB, MySQL and gcloud — nothing the job needs; `psql` is
  apt-installed after it.
- **Each gate cleans up after itself**: `gate_reset::reclaim_build_cache_on_ci`
  removes the gate's own `CARGO_TARGET_DIR` once its result is determined —
  on CI only (`CI=true`), so a local warm re-run stays warm. The removal is
  pinned (`a_build_cache_is_reclaimed_whole` — app build and scratch build
  alike, the source tree untouched; `an_absent_build_cache_is_not_an_error`);
  the `CI` predicate is a one-line env read, deliberately not unit-tested
  (no test in this suite mutates the environment — parallel-test races).
  It also keeps `rust-cache` from shipping the gigabytes.

The rule now reads both halves: locally the cache BESIDE the swept source
survives (#694); on CI it is reclaimed once the gate has run.

## 6. Findings outside the gate's scope (recorded, not fixed)

- **The monolith `events_producer_live_gate` was wired into NO lane** — it
  landed with slice (b) but appeared in neither `ci.yml` nor the justfile.
  Both producer gates now ride `test-ops-integration` and the justfile
  (`ops-producer-workers`, `ops-producer-monolith`). The monolith leg runs
  AFTER the hurl install: it skips — vacuously green — without hurl.
- **The generated command's publish `match` carries an unreachable `_ => {}`
  arm** when the outgoing enum's variants are all covered (a warning in the
  scratch compile, harmless; the generated crate's own pins own it).
- **`workers/Cargo.toml` relativises `codegraph-type-contracts` against the
  output directory** (`../../../../../../../codegraph-type-contracts`), which
  escapes the checkout for a deep output path such as a gate's
  `target/<gate>/app`. `domain-types/Cargo.toml` uses the absolute path and
  is correct. No gate compiles the generated workers workspace (they
  assemble their own), so this is latent; a consumer with a deep output
  root would hit it.
- **The ops lane's other app-building gates do not reclaim their caches.**
  `service_ops_hurl_gate`, `ddd_invariants_live_gate`, `media_runtime_tests`
  and the ignored `boot_migration_tests` each leave a full app build behind
  on the runner. `gate_reset::reclaim_build_cache_on_ci` is there for them
  (one call once the result is determined); adopting it lane-wide is a
  follow-up, kept out of this PR to leave those gates untouched.

## 7. Deferred

The worker-routed action plane (a publish triggered over HTTP under
workers), statement-body publishing arms, and an operator-preinstalled
admin-owned `pgmq`.
