# #1091 — One statement per operation

On Workers + Hyperdrive every SQL statement costs a ~63 ms pool→origin round
trip, and pipelining does not overlap them (#1090). Request time is the
number of statements, not the work in them. The initiative generates Postgres
functions so each operation reaches the origin as one statement (reads) or
two (gather + write for service ops). The plan is phased; this record grows
with each phase.

## Phase 0 — the measurement gate (landed)

`crates/codegraph/tests/test_framework/statement_counter.rs` is a TCP proxy
between a generated app and Postgres. It forwards the wire protocol byte for
byte and parses both directions:

- a **statement** is a simple `Query` or an extended `Execute`;
- a **flight** (round trip) opens when the client sends traffic while no
  flight is open, and closes when every sync point sent in it (`Query` or
  `Sync`) has its `ReadyForQuery`. Pipelined messages join the open flight;
  a named prepare is a flight of its own.

TLS cannot be counted: the proxied URL forces `sslmode=disable`, and a
connection that still negotiates TLS fails the measurement. So does an
operation that records no statement (the app bypassed the proxy). Neither can
read as a zero.

`statement_count_runtime_tests` generates one model (a root with child and
grandchild collections and a `refers[]` junction) as the SeaORM monolith and
as a native cornucopia worker built against the real cornucopia, boots each
behind the proxy, and drives create, get, list and update. Drain polls are
filtered (`is_background`); the API-key usage log is not. Every count must
stay within `tests/fixtures/statement_counts/baseline.txt`; a count below its
ceiling prints a note to tighten it (`STATEMENT_COUNT_BLESS=1`).

### The baseline (master `b9b5ef1`, local Postgres 16)

| leg | operation | statements | flights |
|---|---|---|---|
| monolith | create | 19 | 37 |
| monolith | get | 11 | 21 |
| monolith | list | 12 | 19 |
| monolith | update | 12 | 19 |
| worker | create | 18 | 15 |
| worker | get | 10 | 6 |
| worker | list | 11 | 7 |
| worker | update | 11 | 8 |

Findings:

- **The cornucopia client does pipeline.** `BEGIN` and the session bundle
  share one flight, and each child level's batch reads share one. So the
  serialization #1090 measured on staging happens past the client (Hyperdrive
  or the tunnel), not in the generated `HyperdriveStream` or tokio-postgres.
- **The worker GET** is `verify_api_key`, `BEGIN`+bundle, the root, one
  flight per child level, then `ROLLBACK` sent beside the usage log: 6
  flights. The phase-1 target is the key check, one function call, and the
  usage log.
- **The SeaORM monolith reads children per parent row** (#997 batching is
  cornucopia-only), and sqlx prepares each statement in a flight of its own,
  so a GET is 11 statements in 21 flights. Phase 1's shared function and
  decoder close both.
- **Creates write one row per statement**: 18 statements for a root with
  two items, three allowances, a rate and a junction link. Phase 2's write
  function folds them.

Counts are stable across runs (fresh database and app each run). Teeth: a
ceiling lowered below the measured count fails the gate naming the
operation.

```bash
cargo test -p codegraph --test statement_count_runtime_tests            # node-free KATs
cargo test -p codegraph --test statement_count_runtime_tests -- --ignored --nocapture
```
