# Proposal 007: `cloudflare.workflows` hosts cases on `cloudflareWorkers`

**Status:** **implemented upstream** — both asks shipped in pherolang fe7aa85 (#478: `cloudflare.workflows` alone supplies `durableState` + `timers`; #479: an external `postgres` database mapped to `cloudflare.hyperdrive` is admitted on `cloudflareWorkers`). codegraph consumes them at the ff6dd74 pin.

**Consumer:** codegraph #917, which hosts `.cmmn` cases on Cloudflare Workflows.

## Problem

CM5 rule 9 refuses a case-owning component on `cloudflareWorkers` unless the profile maps the
component's kind to `cloudflare.durableObjects`. The check is `phero-driver/src/deploy.rs`,
`CASE_HOSTING_MAPPING`, and the diagnostic reads:

> component 'api' requires capability 'durableState', which target 'cloudflareWorkers' does
> not provide

codegraph's edge case backend is **Cloudflare Workflows**, not a hand-built Durable Objects
store. A Workflow instance supplies both capabilities natively:

- **`durableState`:** persisted `step.do` results.
- **`timers`:** `step.sleepUntil` and the `waitForEvent` timeout.

A model that says `api -> cloudflare.workflows` is therefore correct, and today it fails to
compile.

## Ask

1. Accept `cloudflare.workflows` as a case-hosting mapping. Either mapping satisfies
   `durableState` and `timers` on `cloudflareWorkers`.
2. Admit `postgres` as a `cloudflareWorkers` engine for an external database reached through
   Hyperdrive, for example `db.storage: external` with a `database -> cloudflare.hyperdrive`
   mapping. Today `target_engines(CloudflareWorkers)` is `["d1"]`, so both rule 10 (the
   database engine) and rule 12 (the case store) refuse it. codegraph's own workers topology
   keeps its domain data in Postgres over Hyperdrive, and the Workflows backend can project
   its read model there, but no compiler-legal `.deploy` can say so.
3. Optional: add `workflows` to the case-hosting vocabulary in the `.deploy` docs. Under
   Workflows, `caseStore` names the projection store (`postgres` or `d1`) and not the
   instance store.

## Interim (codegraph)

Until this lands:

- a `.deploy` declares both mappings, and codegraph hosts the case on Workflows whenever
  `cloudflare.workflows` is present;
- the only compiler-legal projection store on the edge is `d1`. The Postgres projection is
  generated and typechecked, pinned by
  `case_workflows_tests::generated_postgres_projection_worker_typechecks`, but no `.deploy`
  can select it yet.

`case_deployment_tests::a_workflows_mapping_resolves_a_cloudflare_workflows_hosting` pins the
current compiler behaviour: both mappings compile, and a Workflows-only edge is refused. When
the ask lands, that test flips.
