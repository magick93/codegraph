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

## Phase 1, slice 1 — the one-statement GET on cornucopia (landed)

`db_statement_functions = true` (strict `[features]` bool, default off;
`BuildPlan` → `CodegenConfig`) makes a cornucopia GET one statement. Flag off
is byte-identical: the canaries hold, and the flag-off worker tree was diffed
file by file against the committed code's output.

- **The function** (`codegraph-generate/src/db/statement_fns.rs`):
  `"{schema}"."cg_get_{e}_v{hash}"(p_session jsonb, p_id uuid,
  p_include_deleted boolean) RETURNS jsonb`, `plpgsql`, `SECURITY INVOKER`,
  `VOLATILE`. It sets every `app.*` key of `p_session` with `set_config(…,
  true)`, flips the role to `app_user`, then reads the root and every child
  level. Its SELECTs are the bodies of the entity's own generated `get_{e}`
  / `get_{e}_including_deleted` / `list_{e}_{child}_batch` queries, read
  back from the rendered queries file, so the function cannot select
  anything the expanded path does not. Child ids of a deeper level come from
  the decoded rows of the level above (`jsonb_array_elements`). The result
  is `{"root": …, "<batch query name>": [rows…]}`.
- **Names and files**: the name carries FNV-1a of the body (`_v{8 hex}`);
  the migration `migrations/9{12 digits}_statement_fns_{domain}_{e}.sql`
  takes its version from the same hash, so a new shape is a new function and
  a new Supabase version. `pipeline::write_entity_results` passes these files
  through without a sequence number (`is_statement_fn_migration`).
- **The adapter** (`ddd/cornucopia_repo_aggregate.rs`):
  `find_aggregate_by_id(db, session, id[, include_deleted])` calls the
  `cg_get_{e}` cornucopia query and decodes the JSON into cornucopia's own
  row structs (they derive `Deserialize`). The response is hydrated by the
  same emitter as `find_by_id`, which now takes a source: each batch read
  comes from the decoded rows instead of a query
  (`cornucopia_repo_hydrate::Source::Aggregate`).
- **The lazy unit of work** (`uow.tera`, `db_client.tera`, flag on only):
  `begin` sends nothing. `DbTx::Unit(&DbClient, Option<&LazyBegin>)`: the
  first ordinary statement sends `BEGIN` and the session bundle once (a
  `futures::lock::Mutex` serializes concurrent first statements); the
  function connection (`Tx::fn_conn`, `None`) never begins.
  `commit`/`ROLLBACK` are skipped when nothing began. `Tx::session_json` is
  the bundle's `(GUC, value)` pairs (`session_pairs`, the one list) as JSON.
  Inside a begun transaction (the update re-read) the call joins it.
- **One predicate**: `statement_fns::serves_get(project, loaders)` — flag
  on, cornucopia, and the query handler's `find_by_id` loader (#869). The
  SQL, the trait method, the adapter and `query.tera` all ask it.
- A `bytea`/`inet` column is a named refusal (the JSON transport cannot
  carry it to its row type).

### Measured (same fixture as Phase 0)

| worker | statements / flights before | with statement functions |
|---|---|---|
| get | 10 / 6 | **3 / 3** (key check, the call, the usage log) |
| update | 11 / 8 | 7 / 6 (the re-read is the call) |
| create | 18 / 15 | 14 / 13 (the re-read is the call) |
| list | 11 / 7 | 11 / 7 (slice 2: **3 / 3**) |

### Gates

- `statement_count_runtime_tests` gains the `worker-fns` leg: its GET body
  must equal the expanded worker's (ids and timestamps masked); another
  organization's key gets 404 through the function; a deleted row is 404 by
  default and 200 with `?include_deleted=true`; the leg adds no compiler
  warning over the expanded worker. Teeth: without the role flip in the
  function, the cross-tenant read answers 200 and the gate fails.
- `worker_wasm_compile_tests :: generated_worker_with_statement_functions_checks`
  (#551): the flag-on worker compiles natively and for wasm32 against the
  stub, whose surface is pinned to the emitted `--!` names (`cg_get_*`
  included).
- KATs: `cargo test -p codegraph-generate --lib -- statement_fns`.

### Recorded

- Two compiler warnings in the flag-off generated worker predate #1091
  (`domain-types` `dto_update.rs` unused import, `worker.rs` unneeded
  `mut`); the gate holds the statement-function leg to "no new warning".
- `jsonb_agg` keeps the junction's `ORDER BY` from its subquery (Postgres
  does in practice; it is not a documented guarantee).
- Old function versions are never dropped (GC is a follow-up).
- Next slices: list (count + page + children in one call, filters through
  `list_filter_params`), search, the scoped GET, then the SeaORM monolith on
  the same functions.

## Phase 1, slice 2 — the one-statement list (landed)

- **The function**: `cg_list_{e}_v{hash}(p_session jsonb, p_filters jsonb,
  p_page_size bigint, p_offset bigint, p_include_deleted boolean,
  p_children jsonb) RETURNS jsonb` → `{total, rows, <batch query name>:
  [rows…]}`. The total and the page are the bodies of the generated
  `count_{e}` / `list_{e}` (or their `_including_deleted` twins), so the
  filters, the soft-delete marker, the `created_at DESC` order and the
  paging are the expanded path's. Every filter placeholder `:f_x` becomes
  `(p_filters->>'f_x')`: the filters travel as one JSON object keyed by
  `cornucopia_list_filters::list_filter_params` (the one derivation), so
  every list function has the same signature. The page's children are read
  with the batch bodies over the page ids; a top-level read runs only when
  the `p_children` sparse fieldset (`NULL` = all) names its field (#1002).
- Both functions of an entity share one migration file; its version is the
  hash of all of them.
- **Adapter**: `list_aggregate(db, session, page, page_size, filters[,
  include_deleted][, sort], children)` builds the filter object and the
  fieldset array, decodes `{Entity}ListAggregate` (`total`, `rows` as
  `list_{e}`'s row struct, one field per batch) and hydrates each row
  through the shared emitter (`emit_rows_prefetch_from_aggregate`).
  `serves_list(project, has_list)` is the one predicate.
- **Measured**: worker list 11 statements / 7 round trips → **3 / 3** (key
  check, the call, the usage log).
- **Gate**: the `worker-fns` leg's list, sparse list
  (`?fields[timecard]=label`), past-the-end page, matching filter and
  non-matching filter must each equal the expanded worker's body (the
  fixture gained `filter_fields = ["label"]`). Teeth: binding the filters as
  `NULL` in the function makes the non-matching filter differ and the gate
  fail. The wasm leg's stub gains `cg_list_*`, pinned to the emitted names.

## Phase 1, slice 3 — the one-statement search and scoped GET (landed)

- **Scoped GET**: `cg_get_scoped_{e}_v{hash}(p_session jsonb, p_id uuid,
  p_parent_id uuid, p_include_deleted boolean)` — the GET builder
  (`get_definition`) over the `get_{e}_scoped` bodies instead of `get_{e}`,
  so a row under another parent is `NULL` (404). The plain GET renders
  byte-identically (its function name, a hash of the body, did not move).
  Adapter `find_aggregate_by_id_scoped` decodes `{Entity}ScopedAggregate`;
  predicate `serves_get_scoped(project, loaders)` (the query handler's
  `find_by_id_scoped` loader).
- **Search**: `cg_search_{e}_v{hash}(p_session jsonb, p_q text,
  p_page_size bigint, p_offset bigint, p_include_deleted boolean)` →
  `{total, rows, <batches>}`. The hit ids are the `search_{e}` body
  (`ARRAY(...)`, rank order) and the total `search_count_{e}`; each row is
  the `get_{e}` body's row for its id, appended in order (a hit with no row
  is skipped) — the expanded path's per-hit `find_by_id`, inside one call.
  The children are read once over all hits. The page arithmetic stays in
  the adapter, as `search_ids` has it (1-based, unlike list). Adapter
  `search_aggregate` decodes `{Entity}SearchAggregate` (rows are `get_{e}`'s
  row struct); predicate `serves_search(project, has_fts)`.
- `ServedReads::for_tree` gathers the four predicates; `entity_functions`
  takes it.
- **Measured** (worker, statements / round trips): scoped GET 8 / 5 →
  **3 / 3**; search over three hits 22 / 14 → **3 / 3** (the expanded path is
  N+1: ids, count, then one hydrated `find_by_id` per hit).
- **Gate**: the fixture gained a nested child (`TimecardNoteType`, `role =
  "child"`, with its own `tags` child level) and FTS on the timecard label.
  The `worker-fns` scoped GET, search (three hits with distinct ranks),
  search miss and search page 2 must equal the expanded worker's bodies; a
  note fetched under another parent and another organization's scoped GET
  must answer 404. Search is the list endpoint's `?q=`. Teeth: binding the
  parent as the column itself (`"timecard_id" = "timecard_id"`) makes the
  wrong-parent read 200 and the gate fail; reversing the hit order makes
  the search body differ and the gate fail. The wasm leg's stub gains
  `cg_get_scoped_*` / `cg_search_*` (pinned to the emitted names); its
  fixture serves the scoped GET (`pay_run_line`) but has no FTS entity, so
  the search adapter is compiled only by the live gate's native build.
- **Not done**: semantic (pgvector) search has the same N+1 shape and no
  fixture; the SeaORM monolith.

## Phase 1, slice 4 — the SeaORM monolith calls the same functions (landed)

- **One migration for both providers.** `statement_fns::statement_functions_for`
  builds the functions from the queries the cornucopia generator renders
  (`cornucopia_queries::entity_tree_and_pg_types` + `render_entity_sql`, one
  shared helper), so a SeaORM build gets the same functions, names and
  migration file as a cornucopia build of the same model (the timecard GET
  is `cg_get_timecard_v5ca21732` on both). The SeaORM repository generator
  (`ddd/repository.rs`) writes the migration. The `serves_*` predicates no
  longer require cornucopia; they require the flag and a Postgres target
  (`statement_fns_target`). `EntityFunctions.names` carries each function's
  qualified name for the SeaORM caller.
- **Lazy SeaORM unit** (`scaffold/uow.tera`, flag on): `Tx` holds the pool
  and a `tokio::sync::OnceCell<DatabaseTransaction>`. `Tx::conn()` is async
  and begins the transaction + the session bundle on first use;
  `Tx::fn_conn()` returns `FnConn::Tx` once begun (so a command's re-read
  sees its own uncommitted row) and `FnConn::Pool` otherwise; `commit`
  commits only a begun unit. Every SeaORM `conn()` call site awaits it,
  spelled once (`statement_fns::unit_conn`, `ConnError::{Domain, App}`;
  the templates test `db_statement_functions` and the provider).
- **Decode**: `ddd/cornucopia_repo_aggregate.rs` now emits for a `Plane`
  (`Cornucopia` | `SeaOrm(&FunctionNames)`). The SeaORM plane decodes the
  JSON into local row structs of the cornucopia rows' shape
  (`emit_seaorm_row_structs`: numeric and codelist columns as `String`, as
  the cornucopia queries select and the hydration parses them) and calls
  the function with one raw statement on `FnConn::call_function`. The
  hydration is the cornucopia emitter, unchanged
  (`ddd/repository_emitter/aggregate.rs` wires it into the impl). The
  cornucopia output is byte-identical.
- **Two behaviours kept per provider.** A sorted list (`?sort=`) keeps the
  expanded SeaORM query (the function takes no ORDER BY; the query handler
  calls `list_aggregate` only when `sort` is `None`). The SeaORM search
  keeps its 0-based paging (`page * page_size`, as its list), while the
  cornucopia search keeps its 1-based paging. Recorded: the two providers'
  search paging already disagreed before this slice.
- **Measured** (monolith, statements / round trips): get 11 / 21 → **3 / 10**,
  list 12 / 19 → **3 / 10**, scoped GET 8 / 14 → **3 / 10**, search 22 / 29 →
  **3 / 10**, create 19 / 37 → 14 / 28, update 12 / 19 → 7 / 14 (the lazy
  unit drops the unused `BEGIN` + session of a read, and a command's re-read
  is one call). The remaining round trips are sqlx's per-statement prepare.
- **Gate**: a fourth leg, `monolith-fns`; every recorded body must equal the
  `monolith` leg's (GET, list incl. sparse/filters/past-the-end, scoped GET,
  wrong-parent and cross-tenant 404s, search hit/miss/page 2, and a sorted
  list). The dispatcher's `find_webhook_subscriptions` joins the background
  filter (it handled an earlier write's event inside a measurement window).
  Teeth: `fn_conn` always on the pool → the create's re-read 500s ("Created
  entity not found"); no sorted-list fallback → the sorted body differs.
  `repository_compile_tests :: statement_function_repository_plane_compiles`
  compiles the SeaORM plane (all four reads + `uow.rs`) without a database.
- **Not done**: semantic search (both providers); the cornucopia/SeaORM
  search paging difference.

## Phase 2, slice 1 — the one-statement update (landed)

With `db_statement_functions = true` a PUT is the API-key check, ONE
function call and the usage log, on both providers.

- **The function** (`db/statement_fns_write.rs`):
  `cg_update_{e}_v{hash}(p_session jsonb, p_id uuid, p_patch jsonb)`, in the
  entity's statement-function migration. It installs the session, then runs
  the entity's own generated write bodies, read back from the queries file:
  `update_{e}` (`GET DIAGNOSTICS` → `RETURN NULL` when no row was updated),
  per child table (only when `p_patch ? '<field>'`) `delete_{e}_{child}` and
  `insert_{e}_{child}` per element (`gen_random_uuid()` ids, grandchildren
  under their row's id), per junction `unlink_…` and `link_…`. It returns the
  GET function's aggregate, which the adapter already decodes.
- **The patch** (`ddd/update_patch.rs`): one JSON object keyed by the
  queries' parameters (read from the `--!` headers on the SQL side). The
  generated `{e}_update_patch(&cmd)` builds it from the cornucopia adapter's
  own bind expressions (`update_bind_entries`, `child_bind_expr`), so a
  column receives the same text on both paths, and a key is present exactly
  when the expanded path acts on it (a missing scalar binds NULL, which the
  body's `COALESCE` keeps; a clear flag only when `null` was sent).
- **Fallback, not refusal** (`update_shape_supported`): an array,
  structured-wrapper or composite-range column, a contained entity or a
  range/array child column keeps the expanded update (the untyped
  placeholders of those bodies cannot take text). An update with
  in-transaction work (hooks, a producer, a case trigger) runs the expanded
  update and reads the row back through the GET function.
- **Command and handler**: `update_returning[_in]` returns
  `Option<{E}Response>`; the PUT calls it instead of `update` + `find_by_id`.
  `update_in` (service ops) is unchanged in this slice.
- **The cache** (#1082): a write function must never be answered by
  Hyperdrive's query cache. `Tx::fn_write_conn` runs it inside a begun unit's
  transaction, else on the unit's fresh source (the workers' `_NOCACHE`
  binding, `UowClient::with_fresh_source`), else begins the unit (no cache
  answers inside a transaction). Every flagged worker therefore declares the
  cache-disabled binding (`WorkerDomain.fresh_writes`), and a deploy
  environment without its id is refused. On wasm32, when the binding is
  missing and the fresh source falls back to the cached one, the unit's
  transaction is used.
- **Measured** (statements / round trips): worker PUT 7 / 6 → **3 / 3**,
  monolith PUT 7 / 14 → **3 / 10**.
- **Gate**: unmeasured PUTs after the measured requests (so sqlx's prepared
  statements do not shift earlier counts): replacing items with nested
  allowances, rates and the junction; a label-only PUT that must keep them;
  clearing an optional with `null`; the GET after; an unknown id; another
  organization's id. Every body equals the expanded leg's. Teeth: replacing
  children without the `p_patch ?` guard → `get after updates` differs.
  `worker_wasm_compile_tests` checks the update plane native + wasm32;
  `repository_compile_tests` compiles the SeaORM `update_aggregate` and
  patch builder; `worker_env_tests` pins the cache-disabled refusal.
- **Next**: the optimistic-locking `version` column + `If-Match` (a `.ddd`
  default, both providers) and `p_expected_version`; create and delete
  functions; service-op gather functions; single-write statement bodies;
  `update_in` through the function for service ops.

## Phase 2, slice 2 — the lock version and `If-Match`

Decisions (with the user): the column follows the `.ddd` design default
(`optimisticLocking` is on for every entity design, both providers, NOT behind
`db_statement_functions`); `If-Match` is optional (no header = last write
wins, `*` = any); a stale `If-Match` answers 412 `PRECONDITION_FAILED`; the
generated UIs send it in the same slice.

- **Schema without touching applied files.** `lock_version BIGINT NOT NULL
  DEFAULT 1` rides its own content-versioned migration
  (`8{12}_lock_version_{schema}_{table}.sql`). Editing the table file would
  change an applied file's checksum, which the boot runner refuses.
- **One bump statement.** `UPDATE … SET lock_version = lock_version + 1 …
  RETURNING lock_version - 1` both locks the row and reports the version the
  caller must have seen. The command compares it with `If-Match` and errors
  (412) when stale; the request's unit rolls the bump back. No live row is not
  an error here: the existing re-read answers 404 with its usual message (the
  gate caught the first version, which answered a different 404 text).
- **The function checks before writing.** `cg_update_…(…, p_expected)` reads
  the version under `FOR UPDATE` first and returns `{"stale_version": v}`
  without writing; a bump-then-check would have committed the bump on the
  autocommit (fresh-source) path.
- **Measured** (`statement_count_runtime_tests`, the versioned
  `DocumentType`): `locked-update` is 3 statements / 3 round trips on
  worker-fns and 3 statements on monolith-fns; the expanded paths pay one
  statement for the bump (monolith 8 / worker 8). Every other baseline line
  is unchanged.
- **Teeth.** Disabling the stale comparison in both the command and the
  function makes the gate fail on the stale `If-Match` leg.
- **Recorded, not done.** Child-entity writes, soft delete and restore do
  not bump the version; the legacy entity
  client-plane stores send no `If-Match`; dot-path includes of a versioned
  target leave `lock_version` at its default.

## Phase 2, slice 3 — the one-statement create and delete (landed)

- **Create.** `cg_create_{e}` reads one JSON body keyed by `create_{e}`'s
  parameters (the adapter's own bind expressions), inserts the row
  (`RETURNING "id" INTO v_id`), its child rows (fresh ids, grandchildren
  under their parent row) and junction links, and returns the GET
  aggregate. A child entity passes `p_parent_id`. The handler's single-item
  POST calls `create_returning`; guards and invariants still run on the
  returned row (the compensating delete reads `response.id`). Hooks or a
  case start keep the expanded create and read back through the GET
  function.
- **Delete.** `cg_delete_{e}` runs `delete_{e}` and returns whether a row
  was deleted; the command maps `false` to 404. Hooks keep the expanded
  delete; a lifecycle propagation step is not served.
- **Measured** (same fixture): create 14 → 3 statements on both function
  legs (worker 13 → 3 round trips); delete 6 (worker) / 7 (monolith) → 3.
  The expanded legs gain a `delete` line; nothing else moved except the
  monolith-fns flight counts, which vary with connection timing.
- **Behaviour.** A SeaORM hard delete of a missing row answered 204 on the
  expanded path; the function path answers 404, like cornucopia.
- **Recorded, not done.** (Bulk create: see "The one-statement bulk
  create". Service-op writes: slice 4.)


## Phase 2, slice 4 — service-op writes (landed)

- **What moved.** A service op's write used to call the expanded command
  (`update` / `create`) and then re-read the row with `find_by_id`. With
  the flag on it calls `update_returning` / `create_returning`, which write
  and return the aggregate in one function call: the `save` delegation arm,
  a statement body's save (`body_lower::returning_write`), the aggregate
  child `add` / `save`, and the collection-level create (#767).
- **One rule.** `statement_fns::ReturningWrites::decide` (served write ∧ the
  operation in the effective set) is what the command generator emits the
  methods by and what the service-op plane calls them by, so a call never
  names a missing method. The route plane gets the flag through
  `BodyRenderContext.statement_functions` and builds the tree with
  `served_writes_with`.
- **Publishing ops** (#820) were kept expanded here and landed later (see
  "Publishing ops write through the function"). Deletes were already one
  statement (`delete_in`, slice 3).
- **Measured** (`DocumentService.rename` / `.discard` on the versioned
  `DocumentType`): action save 9 → 4 statements on both function legs (key
  check, record load, the write, usage log); action delete 7 (worker) /
  8 (monolith) → 4. Bodies equal per provider pair; another organization's
  action 404s at the record load.
- **Gate fixes.** The monolith webhook dispatcher's `pgmq.list_queues()`
  poll joined `is_background`: it landed inside a measured window. Flights
  now count only on connections that ran one of the request's kept
  statements (`WireReport.flight_log`): the dispatcher's pool opening and
  polling during a window added up to ~45 statement-less flights to a
  monolith request and made those ceilings flaky. A statement-less flight
  (a named prepare) goes with the next statement on its connection: it
  counts before a request statement and is dropped before a background one
  (the dispatcher shares the SeaORM pool, so connection alone cannot tell
  them apart). The SeaORM legs keep a 3-flight tolerance (`flight_slack`):
  sqlx caches prepared statements per pooled connection, so a statement's
  Parse round trip depends on which connection the request gets. Statement
  ceilings and the cornucopia legs stay exact. The baseline was re-blessed
  once for this; monolith flight counts dropped.
- **Compile pin.** `service_ops_compile_gate ::
  generated_service_op_writes_with_statement_functions_compile` generates
  the payroll (save arms + statement body), aggregate-child and
  dto-boundary (collection create) fixtures with the flag on and builds
  each warning-free.
- **Found by the compile pin** (slice 1/3 edges, fixed here): an entity
  with nothing to write (the payroll fixture's codelist-shaped roots) has a
  defaults-only `--! create_x : (id)` query with no parameter list, which
  `query_params` did not recognise ("the generated query is missing"); and
  its update patch builder left an unused `mut` and `cmd`. Both builders
  now bind `_` and skip the `mut` when there is nothing to write.

## Phase 3, part A — one gather statement for decision ops (landed)

The user chose the gather over a DSL construct for ops that run other ops
(that needs a pherolang grammar change; recorded below). Chained `invokes`
(#987) already let one op run several decision services in order with one
load and one save; what it still paid was one statement per checked-SQL
read model.

- **The function.** `cg_gather_{e}_{op}_v{hash}(p_session, p_id,
  p_include_deleted)` is the GET body (`get_root_definition`, which the GET
  itself now calls with no extras) plus one `'rm_<method>'` entry per read
  model: `(SELECT to_jsonb(r) FROM (<select>) AS r LIMIT 1)`, `NULL` when the
  statement returns no row. `<select>` is `repository_sql::cornucopia_select`
  (extracted from `render_cornucopia_query`, so the gather and the
  read-model query run the same statement); each placeholder is bound to a
  scalar subquery on the stored row, keeping the column's own type and the
  query's placeholder casts. The cornucopia query passes `false`: an action
  loads a live record.
- **One plan.** `statement_fns_gather::plan_for_route` runs in the
  service-op route plane over the decision calls the route already resolved
  and the repository tree slice 4 builds (`statement_fns::served_writes_tree`).
  `ServiceOpRoute.gather` carries it; `gather_plans` reads it back for the
  query generator, the repository trait, the adapter and the query handler.
  Not gathered: the SeaORM provider (checked SQL is cornucopia-only), a
  hooks crate (`on_query` runs on the expanded load), mox derived fields
  (populated by `find_by_id_in`), a GET the query plane does not serve, a
  nested record load (the scoped GET), and any read-model argument that is
  not one plain stored column.
- **Exactness.** The handler snapshots the decision context (`stored`) before
  the body overlay. A read model's gathered row is used only while each of
  its arguments in the context still equals the stored record's value;
  otherwise the read model runs as before. So a body override, or an earlier
  `invokes` entry deciding an argument field, gets the expanded result.
  Read-model failures inside the gather surface through the record load's
  error mapping (a SQLSTATE class-22 data error is still a 422).
- **Cache.** The query-handler method runs on `Tx::fn_write_conn`: the
  gather feeds a write, so a cached answer from the Hyperdrive query cache
  would decide over stale data.
- **Measured** (the workers' `TaskService.grade` op over a `facts` read
  model): worker 10 statements / 9 flights → worker-fns 4 / 4 (key check,
  gather, the write, usage log). Bodies equal across the worker legs for the
  gathered case, a task with no peer, and a body that renames the task
  (the read model runs again with the new title), plus another
  organization's 404. The decision op exists on the worker legs only.
- **Teeth.** Forcing the gathered row whatever the arguments makes the
  renamed task read its stored title's peers: the gate fails on its grade.
- **Gate tolerance.** An unblessed run counted 14 flights for the SeaORM
  `monolith-fns action-delete` against a blessed 9, with the same four
  statements (the pool's statement-less round trips on the request's
  connections move between runs). The monolith legs' flight tolerance went
  from 3 to 6; statement ceilings and the cornucopia legs stay exact.
- **Recorded.** A DSL construct for an op that runs other service ops in
  order (part B, needs pherolang); nested decision ops; the gather and the
  write are separate calls (not one transaction), as the slice-4 record load
  and write are; non-gathered action record loads still read through the
  cached function connection.
- **wasm32 pin (landed).** The worker compile fixture's `grade` op reads the
  single-row `peersFor` read model through `peers.dmn`, so
  `worker_wasm_compile_tests :: generated_worker_with_statement_functions_checks`
  asserts the op is gathered and compiles the gather adapter, query handler
  and handler native + wasm32 (the stub covers `cg_gather_pay_run_grade` and
  `peers_for_pay_run`). Teeth: the adapter calling `.opt()` instead of
  `.one()` fails the check (E0599).


## The one-statement bulk create (landed)

- **The function.** `cg_bulk_create_{e}(p_session, p_items[, p_parent_id])`
  installs the session once and loops over the items. Each item runs the
  single create's steps (one shared emitter, `create_steps`, so the bulk
  and single paths write the same rows) inside `BEGIN … EXCEPTION WHEN
  OTHERS`. That block is a subtransaction, so a failing item's writes roll
  back while the others stay: the partial success the expanded path had
  with one transaction per item. Each failure reports `RETURNED_SQLSTATE`,
  `MESSAGE_TEXT` and `CONSTRAINT_NAME`.
- **One classifier.** The command maps each item error through
  `classify_sqlstate`, the same SQLSTATE table `classify_db_error` applies
  (one template block, rendered with the flag on). A 23503 item reads
  "foreign key constraint `…` violated: …" on both paths.
- **Unit.** `bulk_create_returning_in` runs on the request's unit, so the
  call goes through `fn_write_conn` (the cache-disabled source on
  Workers) and its post-commit effects (log, extension-point notify) wait
  for the commit.
- **Kept.** Hooks (`before/after_bulk_create`) and case starts keep the
  expanded per-item path, then read the rows back through the GET
  function.
- **Measured** (3 items, one failing on a missing junction target): 33
  statements → 3 on both function legs. The bodies are equal per provider,
  including the failed item's error.
- **Behaviour.** The items of one batch share a transaction timestamp, so
  their `created_at` is equal. List order among them falls to the id
  tiebreaker.


## Workflow transitions bump the version (landed)

- **Where.** The workflow engine writes the entity's status column itself
  (`codegraph-workflow/src/engine.rs::write_entity_status`, shared by user
  transitions, approval completion, rejection and timers). With the
  optimistic-lock column present it now also runs
  `"lock_version" = "lock_version" + 1` in the same UPDATE.
- **How the engine knows.** The definition load adds one column to its
  existing statement: `EXISTS (… pg_attribute WHERE attrelid =
  to_regclass(format('%I.%I', domain, table)) AND attname = 'lock_version')
  AS versioned`. No extra round trip. Not in the seed envelope: that file is
  an applied migration and a changed checksum is a hard boot error. Not on
  `TransitionContext`: timers build their own context. A modeled feature
  named `lock_version` is refused, so the catalog fact is exact. The column
  is read leniently (`WfRow::get_opt_bool`), so a `WorkflowTx` that omits
  it keeps the plain write.
- **Decision.** The workflow routes take no `If-Match` (user decision).
- **Gates.** `write_both_tests`: the bumped statement, the plain statement
  for an absent/false column, the catalog check in the load query; the live
  pin's versioned `pay_slip` table reads `lock_version = 2` after a
  transition. Teeth: dropping the bump fails the node-free pin and the live
  assertion (1 vs 2).

## Publishing ops write through the function (landed)

- **Command.** `update_with_events_returning[_in]` (emitted when the update
  is served and the entity has producer plans,
  `templates/ddd/command_update_events_returning.tera`): the lifecycle
  guard, ONE `update_aggregate` call (`update_aggregate_with_previous` when
  an event binds `previousState`, see below), then the publishes from the row it returned, then
  the after-commit log and notify. `None` (no row updated) publishes
  nothing; a stale `If-Match` is 412 as on the PUT.
- **Same transaction.** The write must commit with its publishes, so it
  never uses `fn_write_conn`'s fresh source. Cornucopia calls the new
  `Tx::fn_tx_conn` (begins the unit, returns its client); SeaORM begins with
  `unit.conn()` and `fn_conn()` is then the transaction.
- **Payloads.** `render_publish_block_bound` is the publish block with the
  post-write `find_by_id` replaced by `let after = &updated;`.
- **Handlers.** The update arm and the single-write statement body call it
  with the outgoing events and the traceparent; neither re-reads.
- **Extras.** Hooks or case triggers beside the publish: the expanded
  update, then a read-back through the GET function.
- **Gates.** `events_producer_live_gate` now runs twice, flag off then on,
  over one app directory (typed envelope, rollback of the write and the
  first message when the second publish fails, replay). Teeth: running the
  function on the pool instead of the unit fails the rollback leg. The
  worker compile leg with statement functions publishes from `annotate`
  (native + wasm32); a type mutation in the cornucopia branch fails it.
- **Gate fixes found on a plain Postgres.** The pgmq stand-in's `msg_id`
  is an identity column, as in pgmq 1.5.1 (a `BIGSERIAL` needed a sequence
  grant the band never gives). The live gate counts only producer
  envelopes (`message ? 'event'`): the CRUD trigger also enqueues on the
  domain's queue.

## The previous state rides the update function (landed)

An event that binds `previousState` / `fromState` needed the pre-write row,
which the returning publishing update read with a separate `find_by_id`.

- **SQL.** `cg_update_{e}` takes a last `p_previous boolean`. When set, it
  reads the GET aggregate before the write (after the row lock and the stale
  refusal on a versioned entity) and returns the updated aggregate merged
  with `{"previous": …}`. A NULL result (no row updated) stays NULL. Every
  served update function carries the parameter; it is not a producer
  decision in the DB plane.
- **Repository.** Both planes emit `update_aggregate_with_previous(…,
  previous)` → `Option<(Response, Option<Response>)>`; the pre-write
  aggregate hydrates like the updated one. `update_aggregate` passes
  `false`.
- **Command.** When a plan needs the previous state
  (`ProducerCommandContext.needs_previous_state`), the returning publishing
  update calls it with `!outgoing.is_empty()` and binds `publish_before`;
  the bound publish block is unchanged. The expanded publishing update and
  the extras branch keep `render_pre_read`.
- **Semantics.** The same read the pre-read did: inside the transaction,
  before the write, not row-locked on an unversioned entity.
- **Gates.** `statement_fns_write_tests` (parameter, read placement, merge);
  `events_producer_live_gate` (the payroll fixture binds `previousState`;
  the flag-on run asserts the call and no pre-read, and the payload carries
  the previous state); the worker wasm and repository compile pins.
