# Proposal 007: `cloudflare.workflows` hosts cases on `cloudflareWorkers`

**Status:** draft, for yestechgroup/pherolang (Epic CM, CM5 #429).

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
2. Optional: add `workflows` to the case-hosting vocabulary in the `.deploy` docs, and keep the
   `caseStore` vocabulary unchanged. Under Workflows, `caseStore` names the projection store
   (`postgres` or `d1`) and not the instance store.

## Interim (codegraph)

Until this lands, a `.deploy` declares both mappings. codegraph hosts the case on Workflows
whenever `cloudflare.workflows` is present.

`case_deployment_tests::a_workflows_mapping_resolves_a_cloudflare_workflows_hosting` pins the
current compiler behaviour: both mappings compile, and a Workflows-only edge is refused. When
the ask lands, that test flips.
