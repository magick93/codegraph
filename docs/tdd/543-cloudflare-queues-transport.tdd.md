# TDD — Cloudflare Queues as an events transport (issue #543)

Status: **LANDED** on `claude/optimistic-faraday-sbahdy`.

## 0. Shape

`events_transport = "cloudflare_queues"` (strict string feature, default
`"pgmq"`) binds every DSL channel to `Transport::CloudflareQueues(CfChannel
{ binding, queue_name })` — capabilities `{persisted, push}`, neither
transactional nor ordered. Consumers branch on capabilities: `push` ⇒ the
worker's `#[event(queue)]` entry point, not a drain loop.

## 1. Decisions

- **Workers only.** The value without `deployment_topology = "workers"` is a
  config error: a Cloudflare Queue is a Worker binding.
- **Trigger publications stay on pgmq by construction.** Only DSL channels
  rebind; the per-domain trigger channels (`pgmq.send` inside Postgres) keep
  pgmq. A DSL channel named like a domain gets its own Cloudflare queue (no
  collapse into the trigger queue).
- **One queue entry point per worker.** worker-rs exposes one
  `#[event(queue)]`; the generated handler takes `MessageBatch<Value>` and
  branches on `message_batch.queue()` — event queues dispatch envelopes,
  the webhook queue decodes `DeliveryJob`. Rendered only when the worker
  consumes a CF queue; the typed webhook handler is otherwise unchanged.
- **Retries/DLQ are the queue's.** The owner's `[[queues.consumers]]` carries
  `max_retries` (the at-least-once default) and `dead_letter_queue =
  "{queue}-dlq"`; `retry()` on any failed consumer.
- **Not transactional ⇒ not a producer target.** The transactional events
  producer stays pgmq-only; a CF-only event refuses with the R12 Cloudflare
  sentence.
- **Idempotency/archive refused.** Both key on the pgmq `msg_id`; the pairing
  is a config error, a recorded deferral.
- **Native dev.** No Cloudflare queue offline: `EventSink` dispatches inline
  to the registered consumers.

## 2. Pins

| Pin | What it proves |
|---|---|
| `events::model::tests::cloudflare_selection_binds_dsl_channels_only` | binding, capabilities, trigger channels stay pgmq, no pgmq setup queue for a CF channel |
| `events::model::tests::events_transport_parses_strictly`, `profile::tests::events_transport_feature_is_strict_and_workers_only` | strict parse + the three config refusals |
| `evt_workers_tests::cloudflare_queues_bind_the_channel_and_wire_the_queue_consumer` | emit sink, wrangler producer/consumer/DLQ, the queue handler branch, no pgmq drain of the CF channel, consumer placement |
| `worker_wasm_compile_tests::generated_worker_with_cloudflare_event_queues_checks -- --ignored` | the #551 pin: the worker with the CF events plane compiles native AND wasm32 |

## 3. Found on the way

The compile pin was the FIRST gate to compile the events plane under the
workers topology with `.evt` input: the #611 dead-letter fn in
`webhook/dispatch_worker.tera` named an unimported `ClientSource` (E0405 on
every workers + `.evt` app). Fixed by qualifying the path; flag-off output is
unchanged (the fn is `has_events`-gated).

## 4. Deferred

sqlite + workers (workers require cornucopia/Postgres today); idempotency
and archive over CF; per-channel transport choice; `.deploy` queue component
settings carrying the binding name.
