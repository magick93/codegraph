# AGENTS.md

## Project structure

Workspace root `Cargo.toml` with 13 crates:

| Crate | Purpose |
|-------|---------|
| `codegraph` | Main binary: CLI, ingest, classify, validate + project init/doctor/add-domain lifecycle |
| `codegraph-generate` | The 60+ generators, generator traits, template engine, profile/BuildPlan |
| `codegraph-core` | Graph data model: `GraphQuerier`, `GraphIngestor`, node/edge types |
| `codegraph-grafeo` | Grafeo graph database adapter implementing core traits |
| `codegraph-backend` | Backend factory (currently Grafeo-only) |
| `codegraph-type-contracts` | Type system: PgType, RustType, DddFieldProjection |
| `codegraph-naming` | Identifier naming: snake_case, PascalCase, PG identifier handling, `NameTokens` |
| `codegraph-targets` | Target realisations (#1010): Postgres / Rust / SeaORM spellings of the neutral `TypeExpr` + `NameTokens` (+ `stores_key`); `property::realise` is the single producer of a property's stored spellings |
| `codegraph-classifier` | Config-driven JSON schema type classification |
| `codegraph-config` | Domain config parsing (`domains.toml`, classifier.toml, profiles.toml) + `OpsManifest` |
| `codegraph-ext-points` | Extension points config types |
| `codegraph-workflow` | Generic state machine workflow engine (SeaORM) |
| `ast-ifml` | auto-lsp AST definitions for IFML |
| `codegraph-ops` | Rust test & deploy harness (see "Ops Harness" section) |

The 13 members above are the workspace (the IFML DSL parser lives upstream in
the pherolang repo as `phero-ifml`, consumed as a rev-pinned git dep — see the
"IFML Integration" section). The tree also carries
non-workspace directories: `codegraph-vscode/` (IFML VS Code extension),
`crates/tree-sitter-ifml/` and `crates/tree-sitter-mox/` (editor grammars),
and `crates/review/` (regenerated fixture app exercised by
`grafeo_e2e_tests`). None are workspace members.

## Build cache (mbx)

`mbx` (mr boxington) is the machine-wide compilation cache for this
workspace. Cargo still resolves and decides what to build; mbx restores
matching compilations from a shared store and coordinates parallel builds.
A wiped `target/` rebuilt through mbx restored in seconds in the trial
(6.5 s vs 6:34 for `cargo build --workspace`; 15 s vs 7:20 for the
~200-target test compile).

- **Run cargo through mbx.** `mbx setup` installs the cargo shim so plain
  `cargo`, `just ci-local`, and agent commands route through it; or call
  `mbx build` / `mbx test` directly. Use one mode per checkout — alternating
  mbx and plain cargo in one checkout recompiles build-script units.
- **Toolchain and flags are cache keys.** `rust-toolchain.toml` pins the
  compiler (bump it deliberately, never via a silent `rustup update`), and the
  `RUSTFLAGS="-C debuginfo=0"` convention in `just test` / `just ci-local` is
  the test-build key set. A bare `cargo test` uses a different key set — keep
  a given build flavour consistent.
- **Expected non-hits, not bugs.** `crates/tree-sitter-ifml` and
  `crates/tree-sitter-mox` (`crate-type = ["staticlib", …]`) are never
  published to the shared cache — they use private incremental reuse. Build
  scripts that ask to rerun every build (the 369-template `.tera` embed) are
  likewise re-executed. Everything else — including wasm32 links and C
  compiles from `cc`/CMake build scripts — is cacheable.
- **Store.** `~/.cache/mbx`, 90 GiB default budget with automatic GC;
  `mbx cache stats` and `mbx gc --dry-run` inspect it. `.mbx.toml` opts test
  binaries into the machine-wide scheduler so concurrent agents cannot
  oversubscribe the box.
- Escape hatch: plain `cargo` keeps working; `MBX_*` variables disable
  individual features (see https://mr-boxington.jdx.dev/configuration).

## mox-First Modeling (epic #228)

`.mox` (pherolang) is the **primary text-based modeling language**; JSON
Schema is the legacy/import surface. `codegraph run --mox-files model.mox
--config domains.toml --output out/` works without `--schemas`. Pipeline
order in `driver::run`: **Pass mox** (bridges classes → Schema/Property/
CodeList nodes; provenance `custom_annotations["source"]="mox"`; entity vs
VO is author-declarative — a class targeted only by `contains` is a VO,
`refers` wins) → **Pass schemas** (skips mox-covered titles; mox wins
title conflicts by ordering) → IFML/api/openapi → auto-classify (bypasses
mox schemas). `--schemas` alone emits a deprecation WARN pointing at
`codegraph migrate` (which converts JSON Schema dirs to `.mox` packages,
parse-verified). Key files: `crates/codegraph/src/ingest/mox_ingest.rs`
(bridge + import scan + `wire_alias_refs`), `ingest/async_ingest.rs`
(`ingest_schemas_with_skips`, `ingest_imported_schemas`),
`classify/mod.rs` (priority-0 mox bypass), `migrate.rs` + embedded
`migrate/stdlib.mox`. Equivalence gate:
`crates/codegraph/tests/mox_equivalence_tests.rs` pins full-tree
byte-identity between equivalent JSON Schema and `.mox` models.
`docs/mox-simplification-ledger.md` is the deletion roadmap for the
JSON-Schema inference machinery.

**`classifier.toml` composite ranges apply to mox/rosetta classes**:
`[[composite_ranges]]` (`schema` = the class title, `start`/`end` = feature
names) collapse the two features into one range column (e.g. `DATERANGE`).
The range pass (`async_ingest::ingest_composite_ranges`) runs inside every
JSON pass; a run with no JSON pass (mox- or rosetta-only) gets it from
`driver::ingestion::models`, exactly once (the node insert is not
idempotent). An entry naming a schema or field the graph lacks prints
`warning: classifier: composite range …` instead of being dropped silently.
Gate: `cargo test -p codegraph --test mox_composite_range_tests` + the
`driver::ingestion::models` unit tests.

**The collapse is storage only (issues #1051–#1053)**: the request/response
DTOs, the hurl contract, the UI and the gRPC messages keep the two modeled
fields (`valid_from: NaiveDate`, `valid_to: Option<NaiveDate>`); only the
repository converts them to and from the range column. One resolver,
`codegraph_generate::composite_range::range_bounds` (column, range type,
element type, bound Rust type, the start/end DTO fields), feeds every plane.
A range type outside the built-ins, a bound type the codec cannot convert, or
a missing start/end feature answers `None` with a WARN — the planes then keep
the column unexposed, never a DTO field nothing stores.

- **The codec is ONE shared module**: `{domain_types}/src/pg_range.rs`
  (source `composite_range/codec.rs`), emitted and declared (`pub mod
  pg_range;`) by the domain-types scaffold only when some entity stores a
  range; the app's repositories, the cornucopia adapters and the worker crates
  import it (`use domain_types::pg_range;`). A profile that omits
  `domain_types_scaffold` (the `api.lite` variant) does not regenerate the
  crate's `lib.rs` at all, so it cannot carry ranges. `RangeBound` (impls for
  date, timestamp, timestamptz, int4, int8, numeric, String) + `PgRange<T>`
  (`from_bounds`/`into_bounds`, `to_pg_literal`/`from_pg_literal`): half-open
  `[start, end)`, unbounded sides, `empty`, quoted bounds; an inclusive bound
  of a discrete type normalizes, of a continuous type is refused; an end not
  after the start is refused.
- **Writes**: the create binds the codec literal (`$n::daterange` on SeaORM,
  `:col::text::daterange` on cornucopia); the update rebuilds the column in
  SQL — `daterange(COALESCE($a::date, lower(col)), COALESCE($b::date,
  upper(col)), '[)')` — so a bound the request leaves out keeps its stored
  value. **Reads** split the text literal (`pg_range::start/end`); a required
  bound over a NULL column (a row from before #1053, when nothing stored the
  range) reads as the type's default.
- **Child tables**: a contained value object's composite range gets the same
  typed fields in its row DTO (it used to be an opaque `String`) and the same
  write/read conversion on both providers. Child range columns now SELECT
  `::text` on SeaORM — selecting the range type failed the `String` decode,
  which the nullable read swallowed into `None`, so child ranges (composite or
  range-wrapper) always read back empty before.
- **Invalid ranges are 422**: the codec's `RangeError` displays
  `INVALID_RANGE: …`, which `classify_db_error` maps to Unprocessable (marker
  stripped), and SQLSTATE class 22 ("data exception" — e.g. a partial update
  whose kept bound inverts the range, a bad date, an overflow) is
  Unprocessable too instead of 500.
- `?sort=` on a bound orders by `lower(..)`/`upper(..)` of the column
  on both providers. Includes of a ranged target split its range too.
- **Clearing an optional bound (issue #1056)**: an optional end (or start) is
  a clearable update field (see "Update DTOs are merge patches" below):
  `{"valid_to": null}` opens that side of the range. SeaORM binds a present
  flag (`CASE WHEN $p::boolean THEN $v ELSE upper(col) END`), cornucopia a
  `_clear` flag (`COALESCE(:v, CASE WHEN :v_clear THEN NULL ELSE upper(col)
  END)`).
- **Range-wrapper open ends (issue #1055)**: `[range_wrappers.X] open_end =
  true` rides `PropertyNode.open_end` (set at JSON ingest from the
  classification, a Grafeo prop written only when true) to the form's
  `openEnd={true}`. `CompositeRange.open_end` is gone: a composite range takes
  its open end from the end feature's optionality. `GRAPH_FORMAT_VERSION`
  33 → 34. Gates: `--test range_wrapper_open_end_tests` + the Grafeo
  `property_open_end_round_trips` pin.
- Gates: `--test composite_range_codec_tests` (the shared file EXECUTED: 12
  KATs incl. the 422 marker), `--test repository_compile_tests
  composite_range` (#551 pin: root + child create/update/reads + an include
  compile against the shared module), `--test mox_composite_range_tests`,
  `--test error_mapping_runtime_tests` (the class-22 and marker legs, live
  Postgres under `--ignored`), and the `composite_range` unit tests (cornucopia
  SQL + adapter, sort).

**Update DTOs are merge patches (issue #1056, BREAKING)**: an optional,
single-valued update field is `Option<Option<T>>` — an absent key keeps the
stored value, `null` clears it (`Some(None)`), a value sets it
(`Some(Some(v))`). Before, a single `Option<T>` read `null` as "keep", so an
optional value could never be cleared.

- **One derivation**: `ddd::dto::clearable_update_fields` (non-array, not
  required, not `id`, not immutable — which covers workflow-managed and
  derived fields). The update DTO template and `EntityTree.clearable_fields`
  (keyed by the DTO field name) both read it; `EntityTree::is_clearable` is the
  repository-side test. Arrays keep `Option<Vec<T>>` (an empty list already
  clears), required fields keep `Option<T>`.
- **Serde**: `#[serde(default, skip_serializing_if = "Option::is_none",
  deserialize_with = "crate::patch::some")]` + `#[schema(value_type =
  Option<T>)]`. `crate::patch::some` lives in the domain-types crate's
  `src/patch.rs` (`domain_types::scaffold::PATCH_FILE`), emitted and declared
  only when some update DTO carries a clearable field. The DTO serializes back
  as the same patch, so the invariant candidate (`to_value(&body)`) clears too.
- **Writers**: SeaORM `Set(v.map(..))` (the per-kind conversion inside the
  option; a structured wrapper `and_then`); a clearable range-cast column
  stores `NULL`. Cornucopia: `"c" = COALESCE(:c::text::cast, CASE WHEN
  :c_clear::boolean THEN NULL ELSE "c" END)` — the value then its flag in the
  params, which is also the adapter's bind order
  (`&cmd.c.as_ref().and_then(|v| v.as_ref())…`, `&matches!(cmd.c,
  Some(None))`). `boundary_map` wraps a clearable field as `Some(Some(x))` /
  `x.map(Some)`. The machine guard needs no change (a `null` that differs from
  the current state is refused).
- **Consumer migration**: hand-written code constructing
  `Update{Entity}Request` spells a clearable field `Some(Some(v))`; a
  hand-written impl or stub of a cornucopia `update_{e}` query takes the extra
  `bool` per clearable field. API clients sending `null` for an optional field
  now clear it.
- Gates: `cargo test -p codegraph-generate --lib -- refers_junction` (the
  serde KAT `optional_update_field_is_a_merge_patch`, compiled in a scratch
  crate) + `composite_range` (cornucopia SQL + bind-order KATs), `--test
  clearable_update_tests` (emission pin; `-- --ignored` runs the emitted
  cornucopia update and SeaORM range clause on Postgres: absent keeps, `null`
  clears and opens `[2026-01-01,)`), `--test repository_compile_tests` and
  `worker_wasm_compile_tests -- --ignored` (the #551 pins).

**Identity mapping (the `id` modifier, issues #522 + #821)**: counted per
class over its bridged (stored) feature set. Exactly **one** `id` feature ⇒
the feature keeps its OWN column with its declared datatype forced to
`UUID` (every layer agrees on Uuid for it). It is NOT the primary key: the
generated surrogate `id UUID` column stays the primary key AND the target
of every FK. The feature is a business identity, so the table migration
makes it **UNIQUE per tenant**: `CREATE UNIQUE INDEX IF NOT EXISTS
uq_{table}_{column} ON …(platform_organization_id, {column})` (just
`({column})` on a global table; a tenant-scoped index keeps a duplicate in
another org from acting as an existence oracle). One derivation picks the
column, `codegraph_generate::db::ddl::sole_identity_column` (zero or 2+
`id` features, or a feature that IS `id`, yield none); the DDL index
(`db/ddl/query/artifacts.rs::add_identity_unique_index`, emitted only when
the column is a real column of the table) and the WARN below both read it.
**Consumer migration note**: a database already holding duplicate values
for a sole `id` feature fails the migrate naming `uq_{table}_{column}` —
dedupe the rows first (the index is never built over silently-dropped
data). There is still no link from the feature to `id`. So `class Worker { id readonly Identifier workerId }` yields
`worker.worker_id UUID` (the business id) on the root table while every
child table's `worker_id` is `REFERENCES worker(id)` (the surrogate) —
name-based binding (event payloads, `?include=`, hand-written handlers)
must not read `{entity}_id` as the business id. When the feature's column
equals the class's derived parent-FK column
(`codegraph_naming::child_parent_fk_column(<table>)`), the run-path
validation pass WARNs (`sole_identity_fk_collision`, Warning severity,
naming the class/feature/column and the rename fix, e.g. `workerNumber`).
Doctor parity is a recorded follow-up (doctor holds no graph); unifying
the feature with the primary key is out of scope (it would retire the
surrogate — an emitted-contract change across every plane). **Multiple** `id` features ⇒ composite
natural key (the Sculptor convention) — every part keeps its declared
mapping (String→TEXT, wraps-String→TEXT, `format "uuid"`→UUID, dates→DATE,
…) and the generated surrogate `id UUID` column stays the storage key
(natural-key parts are plain columns; no UNIQUE; never warns). Gates:
`cargo test -p codegraph --test mox_identity_tests`.

**Datatypes map by their wrapped base (issue #896)**: a declared `format`
wins (`uuid`/`date`/`date-time`/`email`/`uri`/`json`/`decimal`, unknown →
TEXT); with no format a datatype maps exactly like a feature typed with the
primitive it `wraps` — `type AmountCents wraps int` is `INTEGER`/`i32`,
`wraps double` `DOUBLE PRECISION`/`f64`, `wraps long` `BIGINT`/`i64`, `wraps
boolean`/`date` likewise, `wraps String` stays `TEXT`/`String`; an opaque or
unrecognized base is TEXT with a warning. ONE mapping
(`mox_ingest::DatatypeFacts` + `datatype_pg_type`, reading
`DatatypeDef.platform`) feeds the class bridge AND the `.evt` payload
lowering (`DatatypeLowering`), so a column and an event field cannot
disagree (#898); `prop_type` reports the base's JSON type. Sigil-imported
Rune type aliases ride the same rule (`number` → `double`). **Consumer
migration note**: an existing database holding such a column as TEXT needs
`ALTER TABLE … ALTER COLUMN … TYPE INTEGER USING col::integer` (or the
matching type); the boot runner names the changed migration as checksum
drift. `GRAPH_FORMAT_VERSION` 21 → 22. Gates: `mox_ingest_tests ::
datatype_without_format_maps_by_its_wrapped_base`, the in-crate
`platform_spellings_parse_into_primitives` + `evt_ingest ::
payload_datatypes_lower_by_their_wrapped_base`.

**Vocabularies are codelists (issue #1047)**: a `.mox` `vocabulary` bridges
like an enum (`mox_ingest/vocabulary.rs` + the enum passes in `bridge.rs`): a
`CodeList` with one `EnumValue` per vendored entry (key = code, snapshot
order, the `name` or `label` facet as display name), a codelist `SchemaNode`,
and the reference edges of every feature typed with it. So it gets the seeded
`common.<table>`, the Rust enum, the FK and the hurl value. The `:Vocabulary`
node keeps the typed facets; no table stores them. pherolang itself refuses a
missing or empty snapshot; codegraph refuses two keys that become one Rust
variant (`Pa`/`PA`), on the run path and in doctor. Gate: `cargo test -p
codegraph --test mox_vocabulary_field_tests`.

**Collection kinds (`{ unique }` / `{ set }`, issue #664)**: upstream DD6
lowers `T[] { set }` to `Feature.collection = set` + `constraints.unique`,
and `T[] { unique }` to `constraints.unique` only. The bridge maps them onto
ONE field, `PropertyNode.collection: CollectionKind { List (default),
UniqueList, Set }` (serde-defaulted, omitted for a list; Grafeo writes the
`collection` prop only for a non-list kind — `GRAPH_FORMAT_VERSION` 23 →
24), and every plane asks it:

- **List** (`T[]`): unchanged everywhere — pinned by
  `collection_set_tests :: list_only_model_is_byte_identical`, a per-file
  sha256 oracle (`fixtures/collection_list_only_tree.sha256`) blessed on the
  PRE-#664 generator over a model carrying every list shape (re-bless only
  for a deliberate, enumerated change: `COLLECTION_BLESS=1`).
- **Set** (`T[] { set }`): the DTOs (`domain_types/dto_*.tera`, via
  `DtoField.collection` / `ChildDtoContext.is_set`) render
  `std::collections::BTreeSet<T>` — sorted, deduplicated,
  order-insensitive `==`; utoipa projects `uniqueItems: true` for a
  `BTreeSet` for free. Covered element shapes: primitive arrays, `refers`
  junctions (`BTreeSet<uuid::Uuid>`) and codelist arrays (a `BTreeSet` of
  the child-row DTO, which derives `PartialEq, Eq, PartialOrd, Ord`; the
  element codelist enum gains `PartialOrd, Ord` — declaration order — ONLY
  when some set targets it, `codelist::rust_enum::set_element_codelists`).
  The entity column stays `Vec<T>`: the repository collects into and out of
  the set (`DtoValueKind::Collection`, both providers).
- **Unique list** (`T[] { unique }`): stays an ordered `Vec<T>` — NOT a set
  (the distinction is asserted) — and dedupes on write, first occurrence
  wins (`repository_emitter::DEDUPE_ORDERED`, `PartialEq` only, so the
  `double[] { unique }` fallback works).
- **Persistence** (set + unique): a distinct array column gets
  `CHECK ({schema}.cg_array_is_distinct(col)) NOT VALID` (an IMMUTABLE
  helper emitted in that table's migration only — a CHECK cannot hold a
  subquery; `NOT VALID` never re-validates pre-existing rows); a distinct
  junction / codelist child table gets `uq_{child}_{parent_fk}_{value}`
  after a dedupe that keeps the oldest row, in the child's RLS migration
  (the #852 NO FORCE window) or the table migration for a global parent.
  Writers link with `ON CONFLICT ({parent_fk}, {value}) DO NOTHING`
  (SeaORM `junction_insert_sql` / `child_insert_sql`, cornucopia
  `link_…` / `insert_…`). A CHECK violation is 23514 → 422 (#828).
- **UI**: the entity TanStack form gives a distinct array zod
  `.refine((a) => new Set(a).size === a.length, "Values must be unique")`
  (`ZodCheck::Distinct`); a junction's add pushes a new row only when no blank row is
  pending, a primitive array's change handler dedupes (`new Set(v)`).
- **Refusals**: a `float`/`double` set (or a datatype wrapping one) is a
  hard `Error::MoxModel` naming the feature and the documented fallback
  `double[] x { unique }` (`unordered_set_element_refusal`) — no tree is
  written.
- **Deferred (recorded)**: contained-VO sets (`contains VO[] { set }`) WARN
  and stay ordered lists (a child row DTO has no element order to key on);
  `uniqueItems` on a unique-list `Vec` (utoipa 6 has no field attribute for
  it); the IFML plane (renders no array mode); events payload schemas; a
  live Postgres round-trip of the set links (compile pin + serde KAT cover
  the emitted shape). Gates: `cargo test -p codegraph --test
  collection_set_tests` (6, incl. the serde KAT compiling the emitted DTOs)
  + `--test mox_ingest_tests -- collection float_set` + `--test
  repository_compile_tests -- collection_set` (the #551 pin).

**Explicit table names (the `table` annotation, issue #668)**: `class X
table "pay_run_rows"` (upstream pherolang#177 `ClassDef::table_name`) is the
effective storage table on EVERY plane — the mox bridge writes the declared
spelling into `SchemaNode.pg_table_name`, the ONE field the DDL
(`db/ddl/query/`), the SeaORM entity (`db/entity.rs`), the repository
emitter, the filters and the hurl/openapi naming all read, so the planes
cannot drift (`SchemaNode::declares_table_name`/`derived_table_name` tell a
declaration from a derived default). The declared spelling is
snake_case-normalized (a changing normalization WARNs — `pg_table_name` is
also the module/file stem); URLs are unaffected (`api_path_segment` stays
title-derived); the composition child-table derivation follows the DECLARED
parent (`pay_run_rows_lines`). A declared table colliding with another
class's table in the same domain is a hard `Error::Config` naming both
classes (`consistency::check_entity_module_collisions`, the declared-table
message — upstream E0301 covers the same-package pair, this gate covers
cross-package/one-domain). Gates: `cargo test -p codegraph --test
mox_table_name_tests` + `--test module_collision_tests` + the
`mox_ingest_tests` bridge pins.

**Register classes (issue #668)**: `register Role { … }` (upstream
pherolang#181, `ClassKind::Register`) is an org/role noun space — attributes
only, no relations, no `extends`, no table annotation — so it maps onto the
REFERENCE-DATA (codelist/seed-table) plane: a `CodeList` node plus a
`classification = "codelist"` `SchemaNode` carrying
`custom_annotations["mox_class_kind"] = "register"`
(`codegraph_core::types::{MOX_CLASS_KIND, MOX_CLASS_KIND_REGISTER}`,
`SchemaNode::is_register_class`). `ordering::compute_generation_order` SKIPS
register schemas — that skip is what removes the entity module, table,
repository, handlers, routes and UI pages, leaving the `common.{table}` seed
migration and the (zero-variant `empty_enum.tera`) codelist Rust enum the
codelist generators own. Declared attributes still ingest as properties (the
model graph stays non-lossy; projecting them into the seed table is a
recorded follow-up, as is the CRUD-free *entity* reading of a register,
which needs the api/op plane). References TO a register stay ordinary class
references (`role_id UUID` columns / junction child tables). Rationale and
the rejected alternatives: `docs/tdd/668-mox-tables.tdd.md`.

**`migrate` escapes from the compiler's word tables (issue #668)**:
`phero_syntax::words::KEYWORDS` (aliased `MOX_KEYWORDS`) drives
`migrate::emit_name`; the old hand-copied list had drifted (`event`,
`channel`, `publishes`, `subscription` missing) and could emit identifiers
the compiler rejects. `MOX_CONTEXTUAL` words are never escaped — `register`
is special only at the top-level item position. Gate:
`migrate_tests::keyword_heavy_schema_round_trips_through_the_compiler`
(a schema spelling every documented word must compile round-trip).

### `import schema` (JSON Schema types from .mox)

```mox
package todo

import schema "schemas/todo_item.json" as TodoItem

class TodoListType {
    refers TodoItem[] items
}
```

pherolang owns the NAME (opaque nominal registration, `SchemaImports`
provider API, upstream `yestechgroup/pherolang` rev `699b3a5`+); codegraph
owns the GRAPH: imported files flow through the existing classifier-aware
JSON pipeline (`ingest_imported_schemas` — wrapper/range/codelist config
keeps working), and `wire_alias_refs` resolves deferred alias-typed
features to real titles after the schema pass (exact → `+type_suffix` →
warning). Missing/invalid import targets are **hard errors** (structural,
unlike advisory `.actor` imports); `doctor --mox-files` validates them.
Import scan is a line-scan (declaration must start its trimmed line with
`import schema `). Actor-policy domains carrying imports compile via
`compile_actors_str_with_imports`.

### `import rune` (rosetta types from .mox, issues #608 + the ff6dd74 rename)

`import rune "cdm/math.rosetta"` (pherolang ff6dd74; `import sigil` stays a
parse alias until 1.0 and `pherolang fmt` rewrites it — the codegraph line
scan accepts both) in a `.mox` model is satisfied by the
mox ingest itself — not by `--rosetta-files`, which stays a separate model
source. `ingest::phero_imports::rune_imports_for_mox` keys the named file
`(mox path, import path as written)` resolved relative to the `.mox` file,
plus the sibling `*.rosetta` pool (`discover_rosetta_files`, the CLI's
workspace walk) so rosetta-internal namespace imports resolve; the `.ddd`/
`.evt` ingests apply the same rule to their imported domains. The driver
lowers the needed rosetta closure into the model as its own packages, so the
ordinary class/enum bridge carries them; a lowered package whose namespace
matches no `domains.toml` key (`cdm.base.math`) lands in the domain of the
`.mox` file that imports sigil (`mox_ingest::sigil_package_domains`). A
missing NAMED import is a hard `Error::MoxRuneImport` naming both paths
(the `import schema` contract); an unreadable sibling only warns. Passing
the same files via `--rosetta-files` is safe: the rosetta pass never
overrides a title the mox pass bridged. Every `.mox` compile site uses the
helper — the run path, doctor (`check_mox_files` hard-fails a missing
import; the graph/extension-point/incomplete-feature passes reuse it), the
LSP `MoxState`, and the `.actor` policy domains. Gate: `cargo test -p
codegraph --test mox_sigil_import_tests` (5).

### LSP for `.mox` (MoxState)

`codegraph lsp --mox-files <file>...` builds an in-process `MoxState`
(`crates/codegraph/src/lsp/mox.rs`) from the compiled mox workspace and
serves: unknown-type diagnostics (tree-sitter queries over `type:`/
`superclass:` fields), import-target-must-exist errors, completions in
`refers`/`contains`/`container`/`extends`/`on` contexts and type
positions, and type-position hover. Degradation contract (pinned by
tests): without `--mox-files`, `.mox` documents are quiet on semantics;
parser-level syntax diagnostics still flow; the LSP never fails to start.
Editor grammar: `codegraph-vscode/grammar-mox/` (corpus-tested) →
committed parser in `crates/tree-sitter-mox/` (regenerate with
`npx tree-sitter generate --abi 14`, copy `src/parser.c`,
`node-types.json`, `src/tree_sitter/parser.h` into the crate). Follow-up:
VS Code extension must register the `mox` language + `.mox` extension and
pass per-file parser initializationOptions; actor-internals validation
belongs to upstream phero-lsp.

Rosetta (Rune DSL) is the sibling primary model source (sigil-parsed,
bridged, auto-scored): integration guide at `docs/rosetta.md`, construct
matrix + defects ledger at `docs/rosetta-gap-analysis.md`.

### Function bindings (issues #450 B0 + #337 B1)

Per-function `implementation` (dsl|manual|sql|external) / `exposure`
(internal|http|event) for modeled sigil funcs, configured in a top-level
`[functions."Name"]` table in domains.toml (`codegraph-config/src/config/
functions.rs` on `DomainConfig.functions`). Strict validation: unknown
function name (vs graph), `implementation = "sql"` on
`database_target = "sqlite"` (a Postgres function has no sqlite
counterpart — `FunctionBindings::validate_for_target`, enforced on the
run path via `BuildPlan.database_target` and in doctor), and — for
HTTP-exposed functions — input/output types resolving to no generated
Rust type. The driver checks run pre-generation
(`validate.rs::check_function_bindings` for names/values +
`codegraph-generate::ddd::functions_api::check_exposed_function_types`
for API-plane resolvability) because the domain-generator phase collects
errors non-fatally — a broken binding must never half-generate.

- **Split layout**: a domain with a non-default binding emits
  `functions/{mod,generated,manual}.rs` instead of `functions.rs`
  (`ddd/functions.rs`): `generated.rs` = transpiled bodies, `mod.rs` =
  the `ManualImpls` trait (one method per manual function), plus
  `FunctionContext` (persistence handle: `client_source` on workers +
  cornucopia, else `db: sea_orm::DatabaseConnection`). **Breaking
  (codegraph#671):** methods are `async fn f(&self, ctx: &FunctionContext,
  ..) -> Result<T, String>` (`#[async_trait]`), no longer sync+pure — hand
  `manual.rs` files from before must add `async`, `ctx` and the `Result`.
  Write-once `provide.rs` (`manual_impls()`) registers the provider; the
  server and worker handlers call it (no more hard-coded `None`). An
  invoked `.dmn` input that matches no record/body field binds to the
  same-named manual function (its params bind by name), awaited before
  `decisions::apply`; errors → 422 `DECISION_INPUT_FAILED`. The functions
  plane is worker-routed. An all-manual domain emits no `generated.rs`.
  **Request-scoped sessions (codegraph#976):** `FunctionContext` also
  carries `identity: Option<RequestIdentity>` (`api_key_id`,
  `organization_id`, `user_id`, `role`); both call sites (the functions
  HTTP handler — which now extracts `Extension<ApiKeyInfo>` for manual
  endpoints only — and the decision input provider) build it with
  `from_request(&state, &api_key_info)`. `ctx.scope(&tx)` installs the
  query plane's RLS bundle on a transaction the function opened (SeaORM:
  `ctx.scoped()` opens + scopes; cornucopia: `ctx.client()` then
  `transaction()` + `scope`). The bundle is the SAME template,
  `ddd/_session_context.tera`, rendered into `functions/mod.rs`'s private
  `mod session` with `session_pub` / `session_error = "String"` (unset
  variables keep the query/command render byte-identical). The raw
  `db`/`client_source` stays and is documented UNSCOPED; `from_state`
  carries no identity and `scope` refuses on it. Gates: the
  `ddd_decisions_live_gate` cross-tenant leg (another org's same-named
  run with two lines does not reach the count), the wasm worker gate's
  scoped `manual.rs`, and the E2 functions compile gate.
  **Failures (issue #1131):** `return Err(ctx.refuse(status, code,
  message))` answers that 4xx as an `AppError`; every other error answers 500
  `INTERNAL_ERROR` with its text logged, not sent. The refusal travels in the
  context beside the unchanged `Result<T, String>` signature, and counts only
  when the returned string equals its message. `sql` and `external`
  endpoints answer their failures the same way (`functions/http_errors.rs`).
  A domain whose exposed functions are all `dsl` keeps its bytes. The
  decision input provider ignores refusals (422 `DECISION_INPUT_FAILED`).
  Gates: `cargo test -p codegraph --test function_refusal_tests` (the emitted
  endpoint run over HTTP) and `hurl/91_manual_function.hurl` in the
  `workers_live_gate` fixture.
  `manual.rs` = **write-once** `DefaultManualImpls` stubs (generator
  emits only when absent — hand edits survive regen; the trait re-emits,
  so signature drift fails to compile in the hand file). Layout
  transitions sweep the stale sibling themselves; `clean_generated_output`
  preserves the `functions` dir (it would otherwise be swept as a stale
  entity dir, destroying hand edits every run). manual.rs versioning:
  gitignore-exception block seeded by the init scaffold (documented in
  rosetta.md; `#[path]` outside `generated/` rejected as fragile).
- **Implied generator (issue #1030)**: a non-default binding
  (`FunctionBindings::requires_functions_plane`) keeps the `functions`
  domain generator in the registry even when the plan omits it or
  `rosetta_backend` is off (`registry.rs` domain-gen filter). The router
  (`has_functions_http`), OpenAPI, AppState slots and CLI catalog read the
  bindings straight from graph + config, so without the implication the
  tree referenced `functions_api.rs`/`functions/` it never emitted while
  reporting 0 errors. Doctor prints an INFO line. Pinned by
  `rosetta_function_tests::http_binding_implies_the_functions_generator`
  and `custom_endpoints_tests`.
- **CLI binding (issue #1030)**: `ApiCatalog.functions` lists every
  HTTP-exposed function (entity-less domains included); an IFML action
  with no `target:` resolves against it by case-insensitive name
  (`resolve::choose_function`: none → `ActionWithoutTarget`, several →
  `AmbiguousOperation`). `ResolvedCall.entity` is empty for such calls.
- **B1 HTTP** (`exposure = "http"`, riding the existing `functions`
  capability): `src/api/{domain}/functions_api.rs` — request/response
  DTOs from typed inputs, `#[utoipa::path]` POST handlers,
  `functions_routes()` merged into the domain router via
  `RouterContext.has_functions_http` (auth inherited from the shared
  `/api` layer). Complete dsl fns call the generated body; partial
  (any `todo!`/`TODO(#263)` in the emitted body) answer 501 naming the
  gap; manual fns call `AppState.{domain}_manual_impls` (slot gated on
  `ScaffoldDomain.has_manual_functions`, constructed `None`) and 501
  until registered. Exposed signatures resolve through the API plane
  (`functions_api::resolve_api_type`): primitives builtin, codelists →
  `crate::codelist::{Enum}`, entities → `{Title}Response` (serde+
  ToSchema derived); VOs/unknown are refused. OpenAPI registers paths +
  schemas via `PerDomainOpenApiContext.functions` — no
  `skip_serializing_if` on Tera-context vecs (empty must serialize as
  `[]` or iteration errors).
- **Byte-identity**: absent `[functions]` table (or all-default entries)
  ⇒ single-file layout, no routes/OpenAPI/slots — pinned by
  `function_binding_absent_is_byte_identical` plus the unchanged #263
  goldens.
- **sql** (`implementation = "sql"`, slice B): `migrations/022000_functions.sql`
  (new global `functions_sql` generator, Postgres-only, binding-driven so
  it registers unconditionally) — one `CREATE OR REPLACE FUNCTION
  {schema}.{fn_snake}` per function, LANGUAGE plpgsql, lowered from the
  same `Expr::to_json` payloads (`ddd/functions_sql.rs`: literals, input/
  output refs, `+ - * /`, comparisons, and/or/not, CASE WHEN, alias reads
  via JSON-level substitution; a single plain set-on-output collapses to
  a pure RETURN; `GRANT EXECUTE … TO app_user`). Out-of-subset bodies
  (dispatch heads, extends, collection algebra, navigation, pathed/
  alias-targeted assignment) keep the migration + signature but emit a
  `RAISE EXCEPTION` stub + completion brief — the module is the record.
  Signature slots resolve to primitives, dates-as-text, and codelists
  (`text` on the wire — serde round-trips the generated enum both
  directions via `enum_text`/`enum_from_text`); entity/VO/array/optional
  slots are hard generation errors naming the function (#517 contract).
  Call plane: async `SqlFnImpls` trait in `functions/mod.rs` (the #450
  async trait class — explicit `&DatabaseConnection`) + regenerated
  `functions/sql_impl.rs` `DefaultSqlImpls` running
  `SELECT * FROM {schema}.{fn}($1, …)`; http-exposed sql fns dispatch
  through the default impl (gapped bodies 501 naming the migration).
- **external** (`implementation = "external"`, slice C / issue #339):
  `functions/mod.rs` emits typed `{Fn}Request`/`{Fn}Response` structs
  (serde, dto-casing-aware) + the async `ExternalFnImpls` trait; the
  write-once `manual.rs` gains `DefaultExternalImpls` — an injected
  `reqwest::Client` with one pre-wired handler per function (POST
  `{base_url}/{fn_snake}`, `.json(&request)`, decoding
  `json::<{Fn}Response>()`; path/auth stay the hand-owned `TODO(#339)`
  part). AppState: `{domain}_external_impls` provider slot +
  `{domain}_service_base_url` config slot (env
  `{DOMAIN}_SERVICE_BASE_URL`), gated on
  `ScaffoldDomain.has_external_functions` (`domains_with_external`).
  external+http endpoints dispatch through the slot + URL, whatever the
  modeled body looks like (it never runs here, issue #1134); unregistered
  answers 501 naming the trait, the slot, and the env var. External
  signatures resolve through the API plane (primitives, codelists,
  entity Response DTOs — VO-typed refused).
- **event** (`exposure = "event"`, slice D / issue #340):
  `EventArchitecture.function_consumers` folds event-exposed functions in
  BEFORE the `.evt` early return — one synthetic consumer group
  (`FunctionEventHandler`/`FunctionEventsContext`/
  `register_function_events`) through the existing
  `consumers_context_for`, so `consumers.tera` is UNTOUCHED (payload =
  raw envelope JSON; keyed on the envelope `event` field = the fn snake
  name; the existing registry/dispatch/delete-condition machinery fires).
  `is_empty()` counts function consumers — a functions-only project
  emits the events module + drain with no `.evt` input. The monolith
  drain spawn widens to `has_webhooks or has_function_events`
  (`ScaffoldContext.has_function_events`, skip-if-false); lib/main
  declare `pub mod webhook_dispatch;` under the same disjunction, and
  `webhook_dispatch` is IMPLIED into the plan when a function-event
  binding exists (the spawn without the module would be E0433) — the
  webhook CRUD surface stays capability-gated. Workers topology warns
  once and skips function-consumer placement (the recorded deferral; the
  rest of the functions plane is worker-routed).
- Gates: `cargo test -p codegraph --test rosetta_function_tests` (25:
  binding resolution, sqlite refusal, byte-identity, split+write-once,
  HTTP surface, 501s, VO refusal, sql migration+impl, external
  structs/hook/slots, event consumers + drain) + `-- --ignored
  emitted_crate_compiles_with_exposed_functions` (the E2 compile gate,
  warning-free, ops `ops-core` shard + `just ops-functions-compile`: all
  three slices together, plus a `depot` domain with external functions and
  no manual one, input-less calls and codelist results; a `manual.rs`
  written before #1134 needs the hand edit in `docs/rosetta.md`) + `--test init_tests ::doctor_validates_function_bindings` +
  the in-crate `ddd::functions_sql` lowering unit tests.
- Deferred: VO-typed exposed signatures (VO projection),
  `sql` and `external` functions on Workers (refused by name since #1131:
  `FunctionBindings::validate_for_target`, on the run path and in doctor,
  with or without `--mox-files`), function-event consumer placement on
  Workers (still skipped with a warning). Also deferred: the
  `.evt`-only monolith drain-spawn gap (pre-existing — the spawn widened
  for function events only), sql auto-invocation from event consumers.
  B2 eligibility-rule endpoint guards (#338) have LANDED: see
  "Eligibility rules → real endpoint guards (issue #338)" below.

## Eligibility rules → real endpoint guards (issue #338)

Sigil `eligibility rule N from T: expr` is now a REAL guard, not
doc-comment wiring. `ddd/rules.rs` owns the shared resolution:
`eligibility_guards_for(db, config, domain, title) -> Vec<EligibilityGuard>`
(eligibility rules whose body transpiles to `bool` over the entity's
resolved ApiOperations restricted to create/read/update/delete — list and
search row-filtering stay a documented follow-up).

- **Emitted `rules.rs` functions take the real record type** —
  `pub fn {snake}(input: &{Entity}Response) -> bool`, imported from the
  entity's `dto_response` module (pre-#338 they referenced the bare sigil
  title, which resolves to nothing in the generated app). Unresolvable
  inputs keep the bare title.
- **Handler-site insertion** (`templates/api/handler.tera` + the
  pre-rendered guard blocks `build_guard_blocks` passes in the context —
  whitespace-exact so flag-off stays byte-identical): update/delete
  load-or-404 then evaluate (the root handler gains the load; the child
  handler binds its existing ownership load via `let existing`); get_by_id
  evaluates over the loaded record; create evaluates over the CREATED
  record and an ineligible write is COMPENSATED (a commands.delete, the
  auditable soft-delete shape) before the 403. Denials are
  `AppError::forbidden` naming the rule; the four guarded utoipa responses
  document the 403.
- **Flag plumbing**: the handler flag rides the build plan —
  `HandlerGenerator::with_rules_guards(plan.has_domain_gen("rules"))`,
  registry-wired. `rules` is a worker-routed domain generator since
  issue #1074, so under workers each domain worker carries its own
  `rules.rs` and its handlers call it. No rules in the graph ⇒ empty
  context ⇒ byte-identical handler (ux canaries hold).
- **Fixture**: `tests/fixtures/rosetta/grant.rosetta` —
  `GrantApplicationType` (auto-scores entity: in_degree 3 + 9 fields) with
  `eligibility rule PositiveGrant: amount > 0.0`, bridged into the review
  fixture by the shared regen (which now ingests the rosetta model and
  runs the driver's auto-classify pass). The checked-in fixture tree is
  regenerated (enumerated: the grant entity plane, rules.rs, the guarded
  handler, hurl renumbering). The gate's hand-authored
  `hurl/90_eligibility_rule_403.hurl` is committed OUTSIDE the generated
  tree (`tests/fixtures/review_gate/hurl/` — the workers fixture's
  409-contract precedent) and the gate seeds it into the regenerated
  fixture's hurl dir before its assertions: no recipe produces it, so the
  #694 ledger sweep and the #747 drift pin neither own nor reject it, and
  the seed self-heals after `grafeo_candidate_inspect_output`'s wholesale
  wipe (issue #775).
- Gates: `cargo test -p codegraph --test template_harness ::
  rules_guards` (8, node-free PR-CI) + the updated
  `rosetta_rule_tests` golden (record-typed signatures + import + new
  guard-wiring doc) + `--test rules_guard_api_gate -- --ignored` (the
  live acceptance gate: fixture regen → migrations (pgmq shim per
  `authz_contract`) → axum boot → hurl 403/201 + psql compensation proof).
- Deferred: list/search row-filtering (guards evaluate per record only),
  bulk-create guard coverage, rules over pre-load context (auth context +
  path params).


## Chart plane (issue #577)

Charts are MODELED artifacts, not bolt-ons: a top-level `[charts."name"]`
table in domains.toml (the `[functions]` precedent) ingests into
`ChartDefinition` graph nodes (the 6-layer node-family pattern), and the
registry-wired `ui_charts` global generator renders one SvelteKit route per
chart. An OrgChart is one chart kind among a CLOSED vocabulary —
`org | bar | line | pie | radar | metric` (the #574-era `ui_orgchart`
generator, which read no graph data and hardcoded the crewbase surface, is
retired).

- **Config** (`codegraph-config/src/config/charts.rs` on
  `DomainConfig.charts`): `kind` (closed serde enum, unknown = hard parse
  error), `entity` (exact → `+type_suffix` resolution), optional
  `title`/`route` (default kebab of the name), and a per-kind payload table
  that MUST match the kind (`[charts."x".org]` / `.series` / `.metric` —
  missing or foreign tables are hard errors). Org:
  `hierarchy_field` (default: the entity config's), `label_fields`,
  `detail_fields`, `max_depth`. Series (bar/line/pie/radar):
  `label_field`, `value_fields`, `aggregate` (sum|avg|count|min|max).
  Metric: `value_field`, `aggregate`, `label`. Kind string sets are pinned
  equal to the core mirror (`codegraph_core::types::ChartKind`) by a KAT.
- **Ingest** (driver **Pass charts**, `ingest/chart_ingest.rs`, after the
  schema passes): resolves entity refs (exact → suffix → WARN + `None`)
  and field references against the graph (`ChartBindsEntity` /
  `ChartBindsProperty(role)` edges — misses WARN and drop). Unresolved
  bindings are GENERATION errors naming the chart (never bare names in
  templates). The deprecated per-entity `has_orgchart = true` is sugar:
  WARN + a synthesized org chart keyed `{kebab entity}-org` — ONLY when
  the entity config also carries `hierarchy_field` (entities without one
  were promised nothing by the dead generator, so the sugar skips them
  with a WARN; `sugar_skipped_no_hierarchy` counts them).
- **Generation** (`codegraph-generate/src/charts/mod.rs` +
  `templates/ui/charts/{page,load}.tera`): `ChartRoute::resolve` rehydrates
  the payload, resolves the real endpoint through the SAME chain the IFML
  plane uses (`ifml::api_paths::resolve_entity_api`), and validates —
  no-list bindings, org charts without a resolvable self-referencing
  hierarchy, and unknown fields are hard `Error::Config`s naming the
  chart. Loads fetch the entity's RLS-scoped collection through the #574
  S1 contract (`apiFetch`, origin-relative) and aggregate CLIENT-SIDE over
  one `page_size=200` page (documented v1 decision — no aggregate API
  plane); org loads assemble the hierarchy over the configured
  `hierarchy_field` in TS. Pages are self-contained Svelte 5 (recursive
  `{#snippet}` tree, flex bars, SVG line/radar, conic-gradient pie, metric
  block) with the testid contract `chart-{route}` / `-node` / `-plot` /
  `-empty`; no chart library, no consumer-owned imports (the
  `@crewbase/ui` build break is gone). The `--ifml-components` mapping
  hook renders `type = "{kind}chart"` mapped components instead of the
  built-in markup (conventional props: `nodes` / `series` / `value` +
  `label`). `ui_scaffold`'s app layout gains a nav entry per chart
  (`ChartNavItem`, gated loop — no charts ⇒ byte-identical).
- **Capability audit (the #577 class-killer)**: `registry.rs::
  charts_capability_audit::every_global_capability_has_a_registry_
  constructor` builds a MAXIMAL context (a plan listing every Global
  capability name, extension points, emdash plugins, monolith + workers
  union) and asserts every `cap(..., Global, ...)` entry in
  `base_capabilities()` has a construction site — a listed-but-never-built
  generator fails the test naming the capability. Teeth validated: the
  audit's first runs caught the graph itself missing, and removing the
  charts construction fails with exactly `["ui_charts"]`.
- **Gates**: `cargo test -p codegraph --test charts_pipeline_tests` (11:
  grafeo round-trip + bindings, sugar synth + skip, ingest/generation
  validation errors naming the chart, org/series/metric emission
  contracts incl. apiFetch + model-driven paths + no `@crewbase`, mapped
  component, no-charts ⇒ nothing, BTreeMap determinism) +
  `charts_capability_audit` in-crate + `cargo test -p codegraph-config --
  lib -- charts` (5). Byte-identity: no charts + no sugar ⇒ zero files
  and unchanged templates (canaries hold).
- **Deferred**: server-side aggregate endpoints (`?aggregate=` GROUP BY
  plane); IFML `type: chart` ChartSpec ↔ ChartDefinition unification (+ an
  `org` kind upstream in pherolang — tracked in the pherolang repo);
  ux-rules rule 31 second half (`[[collection]] display = "chart"` →
  `CollectionPlan::Chart`); dashboard composition (multi-chart routes);
  chart-aware doctor/LSP validation; e2e render specs via the entity POM;
  remote-functions (`data.remote.ts`) chart loads riding
  `entity_remote_functions`.

## mox op/derived consuming generator (issue #501, quality bar #508, compile contract #517)

The #218 ingest surface (`MoxOperationNode`/`MoxDerivedFeatureNode`)
generates code on the quality bar of issue #508 (R1–R4) with the #517
compile contract — "we support mox" carries NO topology asterisk and
every emitted type resolves within the generated tree:

- **One model surface** (`ddd/mox_ops.rs` → `{domain_types_base}/src/{domain}/mox_types.rs`):
  row mirrors + `from_response` + the `Resource` arena + the op impls
  live TOGETHER (the phero-backend-rust layout). The app-side
  `src/domain/<domain>/mox_ops.rs` is **retired** (an inherent impl on a
  foreign type is E0116 — the #517 compile pin exposed this); the plane
  is reachable from every band through the domain-types dependency
  alone.
- **DTO-shaped mirrors (issue #517)**: mirror field names/types/wrappers
  are exactly the `{Entity}Response` surface — the DTO layer's
  kind-driven resolution (`build_dto_context`: entity refs → `uuid::Uuid`
  with `_id` names, codelists → `crate::codelist::{Enum}` imports,
  structured wrappers → `types_import_prefix`, VO children → same-file
  child-struct types). Never bare names; `p.rust_field_type` is only
  trusted for primitives. `from_response(&r)` is the Response → mirror
  copy the runner wiring uses (handler/query copy lists collapsed into
  it).
- **`Resource`** (issue #508 R4): request context + a synchronous arena
  (`res.get_<class>(id)`/`insert_<class>`) — lowered `x.field`
  navigation resolves through it (the phero-backend-rust contract).
- **Op signatures (issue #517)**: every slot RESOLVES — primitives map
  per the pherolang contract, known class refs (incl. `pkg::Name`/suffix forms)
  → `uuid::Uuid` (the `{Class}Id` slot), codelists →
  `{domain_types}::codelist::{Enum}`; **unresolvable slots are generation
  errors naming the op** (never a bare name). `rust` bodies embed
  VERBATIM; `expr` bodies lower through `mox_expr`'s normative subset
  (refused bodies are generation errors too — #508 R3); body-less ops
  keep the `todo!` seam and never route. `"mox_ops"` rides every band
  incl. `workers-cornucopia` and `fullstack.variants.lite`.
- **Runner wiring (issue #508 R2)**: qualifying ops (bodied,
  all-primitive signature) route as `POST {id}/op/{snake}` — the handler
  loads the row, `from_response`s it into the mirror, builds the
  `Resource` arena and INVOKES the op; derived response fields are
  populated at SELECT time in the query plane.
- **Compile pin (issue #517)**: `cargo test -p codegraph --test
  mox_plane_compile_tests` — the emitted plane (mirrors + ops) compiles
  in a sea_orm-free crate on native AND `wasm32-unknown-unknown`, over
  a fixture with class-ref/codelist/`Vec<ClassRef>` fields and a
  class-ref op param (the CI `test` job installs the wasm32 target).
  The repo's `tests/fixtures` CandidateType carries the 7 formerly-bare
  class-typed fields.
- **Doctor seam section**: `codegraph doctor --mox-files` prints every
  body-less op via `bodyless_op_seams()` (pub, in `init/doctor/model_files.rs`) as
  `INFO mox — body-less op <pkg>::<Class>::<op>` — INFO only.
- **Op parameters are in scope (issue #916)**: an `expr` body reads its
  parameters beside the class features (a parameter shadows a same-named
  feature), and the pre-generation check `mox_ops`
  (`ddd::mox_ops::mox_op_refusals`) renders the plane per domain over the
  generation order — a refused op fails the run BEFORE any tree, so the
  domain-types scaffold never declares a `mox_types` module that was not
  written.
- **Presence gating**: no ops/derived features ⇒ no files, no routes,
  byte-identical output. Gates:
  `cargo test -p codegraph --test mox_ops_tests` (6) +
  `mox_dto_tests` + `mox_plane_compile_tests` (3).
- **Lambda family in `mox_expr` (issues #519, #527, #528 — fixed)**: the
  locals stack carries an optional element `FieldBinding` per binding, so
  closure params of class-typed collections navigate through the arena
  (`b.title` → `res.get_book((*b)).map(|o| ..)`, refs-1/refs-2 reads);
  lookups resolve innermost-first (nested same-name params shadow
  correctly); params key by the normalized identifier the closure
  declares (camelCase params read what they bind). Refusals keep the
  named generation error.
- **Deferred / follow-ups**: class-ref
  parameter/return lowering beyond `Uuid` slots with arena `From`
  conversions; op routes for non-primitive signature slots; `res`-aware
  derived-feature arena building in dto context; openapi/hurl coverage of
  the op routes.

## DDD design models as generator input (issue #449)

pherolang's Sculptor-style design layer: `.ddd` files compile — against their
imported `.mox` domains (which may `import schema` JSON / `import sigil`
rosetta) — into the versioned `phero_ir::ddd::DddModel` wire artifact
(format v1). `codegraph run --mox-files model.mox --ddd-files design.ddd
--config domains.toml --output out/` ingests the design (driver **Pass ddd**,
after the IFML pass) and the DDD generators become model-driven. Normative
docs: `docs/DDD.md` upstream; driver contract `phero_driver::compile_ddd_str`.

- **Import resolution**: imports resolve relative to the `.ddd` file
  (line-scan `import "x.mox"`, transitive mox via
  `ingest/phero_imports.rs` — the deduped home of `collect_domains`/
  `scan_imports`, shared with `ifml_actor_import.rs`); `import schema` via
  `scan_schema_imports`; `import sigil` content is the named file PLUS a
  candidate pool of every sibling `*.rosetta` (dot/`target` subtrees
  skipped, depth 16) — the pherolang CLI's directory-walk rule.
- **Hard error on design errors** (rosetta precedent):
  `Error::DddModel{file, reason}` with `phero_driver::render`-ed per-file
  diagnostics; a broken design never half-ingests. Class resolution is
  exact → `+type_suffix` → warn (the `wire_alias_refs` chain) at ingest;
  mox-unknown classes are pherolang compile errors (hard), graph-unknown classes
  ingest softly with `resolved_title = None` and skip mapping.
- **Graph plane** (phero-free): `DddModelGraph` + node families
  `DddApplication/DddModule/DddDesign/DddRepository/DddRepositoryOperation/
  DddService/DddSearch` in `codegraph-core/src/types/ddd.rs`; 7 edge types
  (`DddHasModule/Design/Repository/Service/Search/Operation`, 
  `DddBindsClass`); DDL in schema_ddl.rs. Trait surface is ONE composite
  pair (the `ingest_actor_policy` whole-artifact contract):
  `ingest_ddd_model(&DddModelGraph)` + `get_ddd_models() ->
  Vec<DddModelGraph>` (Mock + Grafeo + CachingQuerier). **Ordering
  contract**: nodes carry `ordinal`s; reads restore module-major
  declaration order (designs → services → searches per module) — the
  converter must walk pherolang modules in order. Signatures ride as phero-ir
  serde JSON (`type_json`/`return_type`), rehydrated by codegraph-generate
  (which may depend on phero-ir; codegraph-core may NOT). CachingQuerier
  caches `get_ddd_models`/`get_evt_models` (first-read-wins): every
  ddd-aware generator context rebuilds the design surface from these
  readbacks, and uncached they re-run several GQL queries + a whole-model
  JSON parse per entity per generator (~7,000 readbacks ≈ 80% of a
  9-package consumer's generation wall clock). Safe because the wrapper
  is created only in the generation phase — the graph is immutable there.
- **Mapping** (`codegraph-generate/src/ddd/design.rs`):
  `DddDesignSurface::from_graph(db)` indexes by resolved title. Design
  repository builtins become the TOP-priority ops source
  (`findById→read`, `findAll→list`, `save→create+update`, `delete→delete`;
  a design without a repository maps to an EMPTY op set) — override
  applied inside the ddd/ context builders (repository trait +
  `EntityTree`, dto, command, query) AND in `resolve_entity_operations`
  (api/api_model.rs, issue #449 parity). **Gating invariant**: every
  consumer of the op set must respect the EMPTY set — handler/command/
  query generators emit nothing, the router gates read/list routes too
  (`RouterEntity.has_read`/`has_list` — a template emitting unconditional
  routes points at handlers that were never generated), and the scaffold
  app_state/server templates gate the command-handler wiring on
  `entity.has_commands` (the query plane exists for every entity; the
  command plane only when a mutating op survives). Value designs and
  no-repository entities are the shapes that expose a non-gated consumer.
  **DD9 typed queries (issue #659) — the preferred declared-op shape.** An
  operation carrying a `query` block (`where`/`sort`/`page`/`capability`)
  lowers through `ddd/repository_query.rs` into a provider-neutral
  `QueryPlan` (`EntityTree.design_finders` → `DesignFinder {
  kind: Query, query: Some(plan) }`): the predicate becomes a
  **parameterized** store query (SeaORM `Condition` builder / cornucopia
  named binds), `sort` becomes the ORDER BY with the identity tiebreaker
  (`, "id" ASC`) so a page is deterministic, and `page limit/max` becomes
  the runtime `limit`/`offset` parameters (default = `limit`, cap = `max`;
  out-of-range clamps — the HTTP 400 is a follow-up on the unbuilt route).
  Predicate bind values are ALWAYS parameters — even literals are bound
  (`:_lit0`) — so string interpolation is structurally impossible. Closed
  subset: stored scalar feature refs (`self.x`/bare), operation parameters,
  string/number/boolean/date literals, `== != < <= > >=`, `&& || !`
  (negation pushed down to atoms), parentheses, `field == null` /
  `!= null` → `IS NULL`/`IS NOT NULL`, bare `bool` columns. EVERY other
  construct is a **named hard rejection** naming the repository, the
  operation, and the construct (`query Repo.op: arithmetic (+) …
  cannot be lowered …`) — checked pre-generation by
  `ValidationPass::check_repository_queries` (`query_refusals`) so no tree
  is ever half-written, and never a silently broader query. v1 deferrals:
  `page cursor` lowers LIMIT/OFFSET with a one-time WARN (keyset
  predicate), class-typed parameter navigation, DTO-boundary returns,
  runtime `capabilities` enforcement (documented on the method, enforced
  by the actor/RLS plane), and a generated HTTP route.
  **DD10 checked SQL read models (pherolang#505).** An operation carrying
  `sql "<path>"` (`DddRepositoryOperation.sql_json`, phero-ir
  `SqlQuerySpec`) lowers through `ddd/repository_sql.rs` into a
  `DesignFinder { kind: Sql, sql: Some(SqlPlan), projection: Some(dto) }`.
  The split: pherolang checks what needs no schema (one read-only
  statement, `:name` placeholders vs parameters, explicit projection vs
  the returned DTO's members); codegraph checks names, types and
  nullability against the physical schema it derives
  (`repository_sql::physical_schema` — the SAME `DdlGenerator` contexts the
  migrations render, plus the child-table implicit columns, audit band,
  FTS/embedding/user-scope columns and codelist tables; verified column-for-
  column against a migrated Postgres) via polyglot-sql
  (`validate_with_schema` + `analyze_query`), pre-generation in
  `ValidationPass::check_repository_sql` (`sql_refusals`) — every finding a
  named refusal `sql query `Repo.op` (path): …`. Emission is
  cornucopia-only: the authored statement is embedded as a subquery
  (`SELECT q."f"::<cast> AS "f", … FROM (<sql>) AS q("f", …)`, positional
  aliases, placeholders renamed snake_case and cast where the bind needs
  it), so the row type follows the DTO; the adapter builds the DTO field by
  field (`numeric`/codelists parse from text — a decimal member selects
  `q."f"::text`, because the cornucopia crate reads `numeric` as `String`
  (rust_decimal compiles its Postgres impls out on wasm32) and
  tokio-postgres's `String: FromSql` refuses `NUMERIC`; the plan keeps
  `numeric` as the member's cast for the type check. Text is the plane's
  transport for every type wasm32 cannot decode natively, and exact for
  `NUMERIC`; a generated binary codec was rejected, issue #1074. Gate:
  `ddd_sql_numeric_runtime_tests -- --ignored`, which reads a row against
  real Postgres); a one-column statement makes
  cornucopia return the bare scalar, so a single-member DTO is built from the
  row value itself (`amount: row`, issue #984). Wraps-datatype params bind
  the type the ingest recorded under `sql_json.bindTypes` (the evt
  `DatatypeLowering`, sole-identity → `uuid::Uuid`). SeaORM refuses by name
  (`ValidationOptions.persistence_provider`); its impl carries an erroring
  stub only so trait and impl stay in step. polyglot recurses deeply: the
  check runs on a 32 MiB thread (the `compiler_stack` rationale). Gate:
  `ddd_sql_query_tests` (+ `repository_sql` unit tests). Follow-up:
  pherolang#506 moves the class→table mapping upstream so the LSP can run
  the schema half too. **Checker hardening (issue #978)**: polyglot
  (pinned exactly by phero-driver; seen up to 0.14.6) types `temporal - temporal` as the left
  operand, so the check validates a COPY of the statement in which every
  `date - date` (operand types from polyglot's own `annotate_types` over the
  same schema) is wrapped in `CAST(… AS INT)` — Postgres' integer day count
  (`ddd/repository_sql_check_text.rs`); the emitted query keeps the authored
  text. An authored cast around a placeholder whose target differs from the
  declared bind type (`CAST(:window AS interval)` / `:window::interval` with
  `String window`) would make Postgres infer the cast target as the
  parameter type, which cornucopia cannot bind; the emitted query binds the
  declared type first (`CAST(CAST(:window AS text) AS interval)`,
  `SqlBind.declared`). An UNCAST placeholder whose context forces another
  type is still caught only by cornucopia's live build (recorded limit).
  The same copy wraps every `array_to_string(…)` in `CAST(… AS text)`
  (issue #1080: polyglot types it as its array argument, so a UNION against
  a text column was E215). A UNION inside a CTE read through `*` by another
  CTE's UNION — reported by crewbase as E216 "left 1, right 9" — passes on
  the pinned polyglot for every shape tried, and is pinned by
  `repository_sql::tests::a_union_inside_a_cte_is_accepted`; the exact
  failing query is still to be supplied. **Tables are schema-qualified
  (issue #1115)**: the serving role's search_path is `public, extensions`,
  so the statement names every table `schema.table` (`core.rate`). polyglot
  matches a table by name alone, so
  `repository_sql_check_text::table_refusals` refuses, by name, an
  unqualified domain table (naming the schema to write) and a qualifier the
  table does not live in. Other qualified names (`pgmq.*`, platform tables)
  and CTE names are left alone. **`dto_boundaries` is implied (issue #979)**: `domain_types_scaffold`
  declares `pub mod dto;` from the graph alone, so a plan carrying the
  scaffold but not `dto_boundaries` still runs it (WARN naming the
  generator; the `evt_events` "implied beats omitted" precedent in
  `registry.rs`), and `codegraph doctor --ddd-files` prints `WARN dto
  boundaries — …` (`init/dto_boundaries_check.rs`).
  **Service ops over checked SQL are HTTP `QUERY` routes (issue #977)**:
  `history => EmploymentRepository.historyFor` — a delegation to a repository
  op of the route entity's own design class carrying `sql "<path>"` — lowers
  to `ExecutionKind::SqlRead` (`ddd/service_ops/sql_read.rs`, the finder the
  DD10 plane already lowers, so the route cannot drift from the repository
  method) instead of the 501 seam. The route is COLLECTION-level
  (`…/{entity}/actions/{op}`, no record load) and is served on the HTTP
  `QUERY` method and on `POST` (issue #1130: OpenAPI documents it as `post`,
  so a generated client sends that): axum has no `QUERY` filter, so the router mounts
  `axum::routing::any` and the handler answers 405 to every other method
  (the workers gateway relays a `QUERY` as a `POST` with
  `X-HTTP-Method-Override: QUERY` — worker-rs `Method` cannot spell QUERY; the
  gateway CORS allow-list gains `QUERY`). Parameters bind by AUTHORED name
  from the JSON body (a missing/mistyped one is a 422 `FieldError` naming
  it); the finder runs through a cornucopia query-handler method emitted per
  sql finder (`design.rs::sql_finders_for` → `ddd/query.rs`) inside the
  request's RLS session bundle; a single-row return answers 404 on no row.
  utoipa 6 has no `query` operation, so the path documents `post` plus
  `extensions(("x-http-method" = json!("QUERY")))`. The hurl contract pins a
  `QUERY` 200 (`isCollection` for a many-row read) and a `QUERY {}` 422
  naming the first parameter. A `when` guard on such an op is a named
  refusal (no record to evaluate it over). IFML/cases leave the route
  unbuilt (no POM QUERY surface). Gate: `ddd_sql_query_tests ::
  a_service_op_over_a_checked_sql_read_is_a_query_route` + the
  `worker_wasm_compile_tests` surface assertion.
  **Decisions read checked SQL, and evaluate without writing (issue #980)**:
  a `.dmn` input that matches no record/body field binds FIRST to a
  same-named checked-SQL op of the entity's repository that returns ONE row
  of a ONE-member DTO, its parameters bound to entity fields by name
  (`decisions.rs::sql_provider_for`; precedence: field > checked SQL >
  manual function); the handler calls the query-plane method with the
  request identity and inserts `row.<member>` (no row → null). A multi-row
  return, a multi-member DTO or an unbindable parameter is a named
  refusal. An ABSTRACT op (no body, no delegation) that `invokes` a decision
  and returns a DTO boundary lowers to `ExecutionKind::Evaluate`:
  item-level `QUERY …/{id}/actions/{op}`, the record loaded (404), the body
  laid over it for the decision inputs, and the DTO built from exactly its
  members — a member bound to a decision output reads the evaluated value,
  every other member reads the stored record (never the body). Nothing is
  written; an unfillable DTO answers 422 `DECISION_RESULT_FAILED`. The
  boundary's derived direction does not matter (upstream marks a standalone
  boundary `input` unless it has a `derive` member). Gate:
  `ddd_sql_query_tests ::
  a_decision_input_reads_a_checked_sql_model_and_an_evaluation_is_a_query_route`.
  **Chained `invokes` and multi-input read models (issue #987, items 1 + 3)**:
  - The `invokes` entries of one op evaluate in declaration order, and a
    later entry sees what earlier ones decided. A DMN input binds, in
    order, to:
    1. a field;
    2. an earlier entry's output, by output name (or by decision name for a
       single output);
    3. a checked-SQL read model;
    4. a manual function.
  - Every entry but the last binds its evaluation
    (`let evaluated = …apply(…)?;`, since `apply` returns the result) and
    calls the generated `decisions::export`. That lays its field-bound
    outputs, plus the outputs later entries read, into `decision_context`.
    A field an earlier entry decided therefore carries the decided value.
  - A single-`invokes` op renders byte-identically.
  - An entry whose outputs bind no field is not an error when a later entry
    reads them.
  - A single-row read model now supplies EVERY unbound input named like one
    of its DTO members; its own name need not match. The #980 by-name,
    one-member rule still binds.
  - The read model is planned once per op, attached to the first entry that
    needs it with the union of its members, so it runs once per evaluation.
    No row means every member is null.
  - Two read models supplying one input is a named generation error.
  - Gates: the `ddd::decisions` KATs, `ddd_decision_chain_tests` (with the
    rule-13 chain: one service, one `apply`), and
    `service_ops_compile_gate -- --ignored
    generated_app_with_design_decisions_compiles_and_evaluates` (the chained
    `shout` op evaluated through the embedded engine).
  Declared ops WITHOUT a query block keep the **deprecated equality
  finder** path (`findByX(x)` Sculptor semantics: equality
  on the snake_cased param, single → `Option<E>`, multiplicity → `Vec<E>`)
  — trait (repository.tera, whitespace-controlled design-gated block) +
  SeaORM impl + cornucopia query/adapter; non-lowerable finders warn+skip
  (kept because consumer models still declare them; new models should use
  `where`). Parameter typing (issue #523):
  primitives and the `Uuid`/`DateTime`/`Decimal` named family map
  directly; any other named type (`.mox` wraps datatypes) resolves to its
  **column projection** — the named feature's base `rust_field_type` — so
  finders declare model types and bind the columns the DTOs expose.
  Parameter binding: direct columns first (the `id` surrogate by name),
  then contained-value columns — bare param names resolve against
  unique child/grandchild columns (`contains T[]` children, back-refs
  included) and generate one **EXISTS** equality subquery per child table
  with that table's params ANDed inside (same-row semantics; dotted
  `taxIdentifiers.number` syntax is upstream-blocked by the pherolang
  grammar). Ambiguous contained matches and nesting deeper than
  grandchild drop with a dedicated reason; every skipped-finder warning
  names its cause (unresolvable type X / no column named Y / ambiguous
  contained / type mismatch). The SeaORM binds go through `eq_arg`
  (repository_emitter/finders.rs): `ColumnTrait::eq` takes
  `impl Into<Value>` and sea-orm implements `From<T>` only for OWNED
  values, so `eq_arg` binds bare only Copy scalars (primitives, `Uuid`)
  and `.clone()`s everything else — params arrive crate-qualified
  (`chrono::NaiveDate`), so the test keys off Copy, not off non-Copy
  spellings. The Condition builder path spells `sea_orm::Condition` (the
  re-export), not `sea_query::`. `flags.auditable` WINS over the
  domains.toml/policy fallback (still ANDed with `!append_only`);
  `cache`/`nonPersistent` warn-and-record. Design
  `search` drives `has_fts` (text fields), `filter_fields`, and the FTS
  language (search default analyzer); boosts recorded only. DTO
  create/update emission follows design ops (`dto_response` always).
  Stereotype vs `is_entity` mismatch warns (mox owns entity/VO).
  **One filter set per entity (issue #1085; the business id is always in it,
  #1161, unless `filter_fields = []`)**:
  `filter_fields::entity_filter_fields[_with]` is THE resolution — the
  design search's `filters` when a search exists (a domains.toml
  `filter_fields` beside it warns and is ignored), else `filter_fields`,
  else the auto-discovery heuristic — and `filter_fields::entity_has_fts`
  the one FTS answer (the router's `/search` mount and the API contract
  read it too). The list handler (`ALLOWED_FILTER_KEYS` /
  `ORDERABLE_FILTER_KEYS`), the repository trait + both impls, the query
  handler, the CLI and the nested-filter plane all read them, so a
  declared filter is never refused 400 by a handler whose repository
  would serve it (the pre-#1085 handler and CLI read the heuristic only).
  A declared filter naming no stored property, or a many-valued one, is a
  hard pre-generation error (`ValidationPass::check_search_filters`, check
  `search_filter`; `design::search_filter_refusals`) — never a
  warn-and-skip. The hurl entity contract gains one LIST leg per
  orderable resolved filter (`filter[x][gte]=<operand>` → 200 +
  collection). Gates: `ddd_pipeline_tests ::
  declared_search_filters_reach_the_list_handler_with_range_operators`
  (+ the handler/repository agreement sweep), the equivalence gate (now
  including the handler), and `cargo test -p codegraph-generate --lib --
  design_generation_tests` (the shared resolution + the refusal over a
  hand-built graph — pherolang already rejects an unknown filter name at
  compile, so the refusal guards stale or hand-built artifacts and array
  filters).
- **Sculptor semantics (pherolang #47, carried through the pin moves)**: entity designs are
  `auditable` + `optimisticLocking` by DEFAULT — the artifact bools carry
  the effective decision, `!flag` opts out, negating default-off flags is
  a compile error. `protected` ops (service + repository) lower onto the
  graph (`is_protected` node prop, read-compat default false) but stay OFF
  the public API plane: `operations_for` excludes them, so `protected
  save` means no create/update endpoints while the repository still
  lowers. New validations (hard `Error::DddModel`): value designs demand
  `readonly` features, cross-aggregate `refers` to a non-root member is
  rejected, `scaffold` requires a repository. The two query built-ins
  lower onto the finder plane with consumer-known signatures
  (`DesignFinder.kind`): `findByKeys` → equality on every `id` feature
  (surrogate `id: Uuid` fallback), single row; `findByExample` →
  `Option`-wrapped equality on every stored non-id scalar feature (None
  filters out — SeaORM `Condition` builder, cornucopia
  `(:p IS NULL OR col = :p)` idiom), many rows; feature universe from the
  graph (`EntityFeatures::from_graph`), enum/class features excluded.
  `optimisticLocking` is lowered (issue #1091): see "Optimistic locking:
  the lock version and `If-Match`".
- **Gates**: `cargo test -p codegraph --test ddd_golden_tests` (committed
  pherolang `library.{mox,ddd,ddd.json}` fixture byte-compared in-process —
  the CLI-gates treatment, node-free) and `--test ddd_pipeline_tests`
  (end-to-end mox+ddd generation, determinism, and the
  config-driven-vs-design-driven BYTE-EQUALITY equivalence gate) plus
  `--test ddd_ingest_tests`. Flag-off byte-identity holds: no `.ddd`
  input ⇒ no nodes ⇒ unchanged output (repository.tera is the only
  template touched; the finder block is empty-loop-inert).
- **Deferred**: ~~service `=>`/`inject` → handler/query wiring~~ (RETIRED for
  delegation ops by the #590 service-op plane — see "Service ops lower to
  API surface"; service-to-service/search delegation and `save` payloads
  remain seams); `compile_ddd_str_with_actors` (capabilities recorded
  unvalidated, same as the pherolang CLI); cache emission; nonPersistent DDL suppression; search backends beyond
  Postgres FTS + document projections; per-field analyzers/boosts in the
  FTS plumbing; ddd on the classify/ifml-generate paths; LSP for `.ddd`.

### Authored aggregate boundaries + design invariants (DD4/DD5, issue #666 — slice 1: ingest mirrors)

pherolang 0.3's DD4/DD5 payloads ingest NOW (the enforcement plane is the
#666 epic's later slices): `DddDesignNode.aggregate_boundary`
(`Option<DddAggregateBoundary>` — ONE typed blob carrying BOTH the
aggregate-root verdict `is_root` and the member's `membership { root_json,
origin }`, the `AggregateOrigin::{Authored, Derived}` enum mirrored as
`DddAggregateOrigin`) and `DddDesignNode.invariants` (`Vec<DddInvariant>`,
verbatim expressions in declaration order — no name/index upstream). The
root `TypeRef` serializes at the ingest boundary (`root_json`, codegraph-core
takes no phero-* deps); both node fields are serde-defaulted/skip-if-absent
so a design with neither serializes exactly as before. Grafeo: the `:DddDesign`
node gains `aggregate_json` + `invariants_json` nullable props (`aggregate_json`
is NULL ⇔ the undecided boundary; `invariants_json` is always written, `[]`
empty — the `child_operations_json` precedent), and
**`GRAPH_FORMAT_VERSION`
11 → 12** (a warm pre-#666 cache would serve an UNDECIDED boundary and no
invariants — the authored facts the enforcement plane consumes; artifact-kit
fixture now `graph_document_v12.md`). Gates: `cargo test -p codegraph --test
ddd_ingest_tests` (8: conversion mirrors incl. both origin arms + the
MockEngine round-trip pin) + `cargo test -p codegraph-grafeo --test
grafeo_query_tests` (deep Grafeo round-trip over both blobs) +
`--test artifact_kit_tests --test artifact_tests`. Byte identity: no `.ddd`
input change ⇒ zero generated-output movement (the canaries hold).

**Slice 2 — invariants lower to typed predicate fns (landed)**:
`ddd/invariants.rs` re-parses each verbatim expression with
`phero_expr::parse` and lowers it through the own-record subset the #590
`when` guards use — over `input`, not `response` (`lower_invariant` lives in
`service_ops/when_lower.rs`, whose lowering is now parameterized by the
record identifier and a `LowerWording` context {subject, noun, refusal
tails} so the when-wording stays byte-identical — the service_ops pins
prove it). One
`pub fn {class_snake}_invariant_{index}(input: &{Entity}Response) -> bool`
per invariant, emitted into the domain's `rules.rs` plane beside the #338
eligibility guards (the `RulesGenerator` now runs when rules OR invariants
exist; the section is gated — no invariants ⇒ byte-identical, and the
record-type/import resolution is the guards' own `record_type_for`). The
`index` is the declaration-order position (0-based) and IS the
`invariantIndex` the enforcement plane reports (slice 4's 409 detail).
Refusals (the `body_refusals` posture): arithmetic, navigation beyond
own-record scalars (a cross-aggregate read), collection algebra and list
literals, lambdas, `let`/`if`, operation calls, `?.`, ordering on
codelist/date/bool fields, unknown fields, unparseable source, and
non-boolean roots (the upstream phero-driver bool typing re-proven on the
re-parsed AST — construct refusals fire first, the shape proof second).
`invariants_for(db, config, domain, title)` returns only ever-complete
plans; `invariant_refusals(...)` (per title) and
`all_invariant_refusals(db, config)` (the walker — it also names designs
whose class resolved to no schema) feed `ValidationPass::check_invariants`
(check `invariant`, ERROR severity) so nothing is half-written. Each
refusal names the domain, the class, the invariant index, and the
construct, and states the invariant is not emitted. A dto design carrying
invariants (a stale graph — upstream refuses them) and a value-object
projection with no record plane (`{Entity}Response` unresolvable) are
named refusals too. Gates: the `ddd::invariants` unit KATs (13: typed
lowerings, machine-state binding, Option idioms, every refusal class,
MockEngine plan/refusal resolvers) + `cargo test -p codegraph --test
ddd_invariant_tests` (3: emission into `rules.rs`, the no-invariant twin,
the validation + fail-closed-emission refusal over the production mox+ddd
front doors). Deferred: handler call sites + hurl legs land in slice 4;
emission rides the `rules` generator's plan membership (a plan without
`rules` carries no invariant predicates — slice 4's call sites must gate
on the same membership).

**Slice 4d — invariants enforce at create/save/transition (landed)**:
the predicate fns become REAL handler-side enforcement, mirroring #338's
`build_guard_blocks` shape. `HandlerGenerator` consumes slice 2's
`ddd::invariants::enforcement_for` (the `InvariantEnforcement { class,
plans }` — the DESIGNED class name rides out for the 409 detail; the
lowering is never re-derived) under the SAME gating the eligibility
guards use: `with_rules_guards` (the `rules` plan membership) AND
monolith topology. `build_invariant_blocks` pre-renders whitespace-exact
blocks; empty context = byte-identical handler (the canaries hold, no
re-bless):

- **CREATE** evaluates the CREATED record (server-generated fields exist
  only post-insert) in declaration order and **COMPENSATES** on violation
  — a best-effort `commands.delete` (the #338 auditable soft-delete
  shape; an entity with no delete op answers straight 409 with a comment
  naming the gap) — before the 409.
- **UPDATE** builds the **CANDIDATE before the write**: the loaded
  record's JSON (`serde_json::to_value`) with the request patch applied
  (`serde_json::to_value(&body)` — the Update DTO serializes
  `skip_serializing_if = "Option::is_none"`, so it IS the patch) and
  decoded back into `{Entity}Response` (`from_value`); a violation
  answers 409 and the write never starts. The generated command is a
  single transaction, so handler-level pre-write evaluation is
  observably identical to in-transaction rollback for the shapes we
  support (documented in the emitted comments). The root arm carries its
  own load-or-404 when no eligibility guard bound `existing`; a child arm
  CLAIMS the `let existing = ` ownership prefix (at most one plane claims
  it — merged in Rust, one template key).
- **TRANSITION** (the state-aware update arm, `ExecutionKind::Update`):
  `ServiceOpRoute.invariant_block` (pre-rendered by the handler
  generator — `routes_for_entity` results are post-processed, so the
  service-op plane needs no plan knowledge) applies the action patch —
  the machine state move INCLUDED — to the candidate after the
  idempotent-read early return, before `let cmd`; a transition that
  would leave an invariant false answers 409 pre-write.
- **MEMBERS**: a root entity whose aggregate CHILDREN carry invariants
  (config `role = "child"` children ∪ the 4b authored index — consumed
  via the new `AuthoredBoundaryIndex::members_of`, never re-derived; one
  routed level, the 4b depth cap) loads each member's rows through the
  scoped fetch the repository already exposes (`list_filtered` under the
  parent-FK filter — the child→root FK column rides the canonical
  `fk::resolve_parent_fk_column_same_domain`) in BOTH the create and
  update blocks and evaluates the member predicates pre-write. A member
  violation names the member class, its index, and
  `aggregateRoot` = the root's designed class.
- **409 detail**: `AppError { status: CONFLICT, code: "INVARIANT_VIOLATION",
  message: "Invariant {index} of `{class}` violated: {expr}", details:
  [class, invariantIndex, aggregateRoot?] }` — built as a struct literal
  in the pre-rendered block (the `service_op_not_implemented` precedent;
  `code` is `&'static str`, so NO error.tera constructor and flag-off
  output never moves). The wire envelope is `error.code` +
  `error.details` as `FieldError { field, message }` entries — the
  AppError API's structured-detail surface. utoipa documents the 409 on
  every guarded route (create/update + the action route, whose wording
  names both denial classes when a machine-bound op carries invariants).
- **Workers topology (issue #1074)**: the rules plane is worker-routed
  (`DomainGeneratorKind::Rules::is_worker_routed`), so each domain worker
  carries `src/domain/{domain}/rules.rs` and its handlers enforce the same
  409 `INVARIANT_VIOLATION` as the monolith (the predicates read only the
  record's own fields). The remaining gap is a build plan WITHOUT the
  `rules` generator, on either topology: `check_invariants` emits a
  Warning-severity finding naming the counts and the opt-in
  (`ValidationOptions.rules_plane_missing`, set by the driver from the
  plan; plan-less runs stay quiet). The doctor support-matrix cell for
  `rules` under workers is gone. Gates:
  `ddd_invariant_tests :: invariants_warn_only_when_the_plan_lacks_the_rules_plane`
  + `:: workers_topology_handler_enforces_invariants` +
  `worker_wasm_compile_tests -- --ignored` (the fixture's PayRun design
  carries an invariant and the plan lists `rules`: native + wasm32).
- Gates: `cargo test -p codegraph --test ddd_invariant_tests` (18:
  the slice-2 three + create compensation/409-detail, the candidate
  pre-write ordering pin, the transition-arm pin (state patch before
  candidate, candidate before write), the member-validation pin
  (aggregateRoot detail, both blocks), the child ownership-prefix pin,
  the flag-off twin, the workers WARN + monolith-quiet pair, and the
  hurl legs below). The compile pin rides
  `service_ops_compile_gate ::
  generated_app_with_design_invariants_compiles` (ignored; its first
  runs caught TWO real emitted-code defects the string pins could not
  see — an unbalanced `Some(vec![` and the ux-sort-widened `list_filtered`
  arity the member fetch missed).

**Slice 4e — hurl legs, the live gate (landed)**:
`hurl_contract` gains `.with_rules_guards(plan_has_domain("rules"))`
(registry-wired — the handler call sites and predicates exist only under
that plan membership) and evaluates the AUTHORED invariant expressions
against the contract's OWN bodies — the **FreshFixtureGuard three-verdict
model** (the #663 posture: never guess a status, a mis-pinned leg fails
the suite as hard in either direction). The evaluator lives in
`api/hurl_contract/invariants.rs` (the #751 split — `decide_invariant_plan`
→ closed collector → `invariant_contract_facts`):

- **Denied** — a literal comparison over the contract's own values
  provably fails (plain `&&` from the root, `field <op> literal` leaves
  with the field present in the body — the contract seeds REQUIRED fields
  only) → the violating-create leg posts the contract's OWN create URL
  (nested routes included) with ONE satisfied leaf flipped to its
  provably-rejected seed (`violating_value`: Gt/Ge → literal − 1,
  Lt/Le → +1, Eq → mutated, Ne → the literal) and pins **409** +
  `jsonpath "$.error.code" == "INVARIANT_VIOLATION"`. A body that
  already violates posts verbatim.
- **Satisfied** — every decided leaf holds and nothing is undecidable →
  no leg (the create succeeds).
- **Unverifiable** — any comparison the collector cannot decide (an
  absent optional field, arithmetic, collections, negation it cannot
  flip, `||` over an undecided sibling, non-name/literal leaves) → the
  leg is OMITTED with the documented omission comment naming the
  invariant (the `Body { may_refuse }` precedent). MIXED verdicts never
  mis-fire: one provably failing conjunct decides the conjunction.
- **UPDATE**: the candidate is the create values with the update values
  applied; a provable violation flips the PUT roundtrip itself — it pins
  409 + the INVARIANT_VIOLATION assert and drops the update-landed echo
  (the row is provably unchanged; the read-back stays 200).
- The verdicts ride `decide_invariant_plan` (phero_expr parse → closed
  collector: `&&`/`||` folds, negation via `UnOp::Not`, numeric Int/Float
  cross-compare, string/bool/ISO-date ordering; dates ride their literal
  text). Silent for every entity without invariants — byte-identical
  contract (`hurl_contract_tests` goldens hold, no re-bless).
- **The live gate** `ddd_invariants_live_gate` (ignored, OWN test binary
  — its fixture must not collide with `review_api_suite`'s shared review
  fixture; since #746 this is a fixture-ownership reason, not a
  type-registry one); modeled on
  `service_ops_hurl_gate`): own fixture (the review fixture is shared
  with `review_api_suite` and must not move), persistent gate dir with
  the generated SOURCE deleted first (#687), driver regen → GateDb
  scratch (pgmq shim) → boot → hurl the emitted ROOT + actions contracts
  (the violating-create leg 409s + compensates; the CHILD contract is
  pinned by shape only — its LIST entry reads the parent capture it
  introduces later, so it cannot run standalone, the ops `[hurl]` skip
  convention; its nested violating-create leg runs live in probe part 1)
  → hand-authored probes:
  a transition patch carrying `total: -1` answers 409 + the detail keys
  asserted, the clean submit advances Draft → Calculated, a violating
  PUT answers 409, and the member leg stamps the child row violating
  DIRECTLY IN THE DB (no API sequence can persist a violating member —
  the member's own plane enforces the same predicate — so the root-save
  member validation is proven against a stale row) and PUTs the root
  with a VALID total → 409 naming `PayRunLineType` + `aggregateRoot`.
  psql proofs: 0 live violating rows (compensation), the probe row's
  total unchanged at 42, the machine state exactly `Calculated`, and the
  stamped member untouched.
- **Opt-in (the #338 shape)**: the default profile does NOT carry the
  `rules` generator; consumers opt in with `rosetta_backend = true` +
  `"rules"` in the `[api]` generators list (both gates inject exactly
  that — the `review_api_suite_regen` precedent). Presence gating keeps
  every non-opted run byte-identical.
- Gates: `cargo test -p codegraph --test ddd_invariants_live_gate --
  --ignored --nocapture` (wired into CI's `test-ops-integration` job and
  the `just ci-local ops-invariants-live` recipe) + the node-free pins
  above. Deferred: member validation on transition-arm saves (the CRUD
  update/create blocks carry it; a machine-bound save evaluates the
  entity's OWN invariants only), member fetch beyond the first 1000 rows
  (`list_filtered` page cap — documented v1), a member child exposing no
  `list` op skips member validation silently (the fetch does not exist
  to consume).

**Slice 4b — authored boundaries warn on disagreement and drive child
routing (landed)**: `ddd/aggregate.rs` (codegraph-generate) is the
graph-only consumer plane for the slice-1 mirrors. One resolver answers
every consumer: `AuthoredBoundaryIndex::from_graph` (authored member →
in-domain-resolved root title + the root's domain; a class PROVEN root by
a member's authored declaration; contradictory member-proven-root graphs
keep the ROOT verdict — upstream E0386 — and authored chains deeper than
one routed level degrade deterministically), `authored_routing_parent`
(parent title + FK column — config `parent_ref` still owns the FK when it
names one, else the refers-derived candidate pointing AT the authored
parent), and `authored_root_proven` (the per-entity root proof).

- **The WARN classes** (`aggregate_boundary_warnings`, Warning severity,
  the `dead_surface_warnings` posture; wired as check #18
  `check_aggregate_boundaries` in `validate.rs`'s `run_with_topology` —
  the tuple widened r17 → r18): (i) authored member whose route plane
  keeps a top-level (root) surface while it carries its own repository;
  (ii) authored ROOT vs config `role = "child"`; (iii) authored member vs
  a config `parent` that is not the authored root (authored WINS for
  routing; the WARN records the override); (iv) the authored root class
  resolving to no schema. Every WARN names the class, the authored fact,
  and the derived fact; `Derived` memberships NEVER warn.
- **Authored-root detection is the member-authored proof, deliberately**:
  the phero-ir artifact records the origin of a ROOT verdict nowhere
  (roots carry `isAggregateRoot` alone; only a non-root's membership
  carries `origin`), so "authored root" is keyed on a sibling design
  authoring `aggregate <ThisClass>` — the detectable subset that never
  fires on the containment-derived verdict most entities carry.
- **Routing preference order** (all planes read ONE resolver, so they
  cannot drift): authored member > config `role = "child"` + `parent` >
  graph parent candidates; a proven root overrides a config child
  declaration (top-level root); undecided means EXACTLY today's
  derivation, byte-identical (every gate is `is_empty()`/`None` on models
  without authored boundaries). Consumption sites: the ROUTER's Source 0
  in `build_router_context` (`apply_authored_nesting`, setting
  role/parent/children with the FK column; Source 1 skips proven roots);
  the HANDLER topology (`apply_authored_parent` between the config and
  graph arms — re-points the parent, clears it on the root override);
  `fk.rs::resolve_parent_fk_column_same_domain` step 1.5 (the authored
  FK feeds the query/command/repository/cornucopia/media planes in ONE
  place — `find_by_id_scoped` exists for authored children, matching the
  nested two-uuid handlers); the service-op plane (`routes_for_entity`'s
  `scoped` + the child-op nesting gate `is_nested_child_of` + the
  injected-scope child refusal); and the hurl-side twin
  `resolve_nesting_chain` (authored hop when config is silent, same fk
  resolution — the contract cannot disagree with the router). The #692
  `child_parent_load` needs NO change: it reads the parent through the
  declaring root design, and the fail-closed gate consumes the parent's
  parent_ref from the same helper.
- **Doctor parity**: `check_ddd_files` (now taking the config) warns via
  `aggregate_boundary_warnings_from_compiled_model` — the compiled-model
  half of (ii) and (iii) only (doctor holds no graph, so (iv)/(i) stay
  run-path-only). WARN only, never hard.
- **Upstream Rule 6 shapes the fixtures**: only aggregate roots may
  declare a repository, so a compiler-legal authored member carries NO
  repository (and no `scaffold`) — its op set is empty by design and the
  authored clauses are exactly `entity X root …` / `entity Y aggregate X`
  (a bare design body is a dto-member-block parse error). The
  repository-bearing authored member — the full child plane with child
  ops + parent load — is reachable ONLY through the slice-1 graph mirror:
  `service_ops_fixture.rs::authored_boundary_graph` hand-builds the
  `DddModelGraph` over the mox-bridged schemas and slice 4b consumes the
  MIRROR (stale graphs / hand-built artifacts / future compiler
  evolution). Compiler-legal fixtures: `tests/fixtures/ddd/aggregate.{mox,ddd}`
  (sweep compiles them clean + the sweep pin asserts the artifact origins)
  and `child_ops_ddd_with_authored_boundary` (authored clauses over the
  child-ops fixture for the WARN/router pins).
- **Byte identity**: no authored boundary means zero movement everywhere
  (the fk/router/handler/service-op/hurl arms are all `None`-gated).
  Gates: `cargo test -p codegraph --test service_ops_tests` (33, incl.
  the mirror-origin, routing+parent-load, and both WARN-over-router pins)
  + `--test init_tests ::
  doctor_warns_on_aggregate_boundary_config_disagreements` (the
  baseline-delta doctor pin) + the in-crate `ddd::aggregate` KATs (10:
  root_json parsing, index extraction, chain degradation, contradiction,
  MockEngine WARN walker) + `--test pherolang_fixture_sweep` + the
  standing canaries re-verified green with no re-bless.
- **Deferred to the enforcement slices**: depth-2 authored chains (the
  depth cap degrades them to one routed level; the depth-2 authored
  handler surface is the recorded follow-up); slice 4d's enforcement (its
  handler call sites must consume `ddd::aggregate`'s resolver, NOT
  re-derive); slice 4e's hurl legs. The authored root of an entity is
  cheapest at handler-build time via
  `crate::ddd::aggregate::authored_routing_parent(db, config, domain,
  title)` — one cached `get_ddd_models` read; on the compiled-model side,
  `authored_root_class_name` over the membership's `root_json`
  (`{"type":"class","value":{…,"name":…}}`, the `value.name` leaf).

## Service ops lower to API surface (issue #590)

`.ddd` service operations are the application surface, not documentation:
a public (non-`protected`) op with a resolvable entity binding emits
`POST /api/{version}/{domain}/{entity}/{id}/actions/{op_snake}` — the
exact wire shape the #559 IFML action buttons already POST, killing the
dead-button class. The actor policy authored in `.actor` imports becomes
RUNTIME enforcement at the route: the op-level `when (...)` transition
guard, capability membership, `never_both` separation-of-duties
conflicts, and per-grant `when` conditions all evaluate server-side in
the handler over the loaded record (`AppError::forbidden` naming the
capability/rule). `Owner`→first/`member`→last role mapping mirrors the
IFML hydration convention; **API-key sessions bypass the policy gates**
(RLS scopes still apply) so hurl contracts and persona keys keep working
— documented v1 semantics, and the default `api_key_mode = "bypass"`;
`api_key_mode = "agent"` gates keys as agent principals (see "API-key
authorization modes (issue #635)").

- **Module** (`codegraph-generate/src/ddd/service_ops/`): entity-binding
  resolution (capability class → schema title exact/`+Type`; delegation
  to a repository of the model; class-typed signature), `PolicySurface`
  (BaseJump role → capability → grant `when` sources via
  `resolve_effective_permits`; `get_actor_policy().never_both` — its
  first consumer), `lower_when_to_rust` (the Rust twin of `db/expr_sql`:
  same closed subset, codelist/date fields compare via `Display`,
  Option-aware comparisons, refusals are hard generation errors naming
  the capability), and the per-op `authorize` fn rendered at generation
  time (pre-rendered, whitespace-exact — the #338 guard-block pattern).
  Note the pherolang actor compiler already rejects single-file `never_both`
  violations statically — the runtime SoD gate exists for policies
  MERGED across multiple `.actor` imports (each file valid, union
  violates).
- **Emission**: `RouterEntity.service_ops` + `HandlerContext.service_ops`
  (root entities only — child bindings are a recorded follow-up; filled in
  `build_router_context`, which the router and the api contract share) → gated
  loops in `templates/api/{router,handler}.tera` (provider-generic: the
  handlers call only the queries/commands API, so the plane rides BOTH
  topologies — pinned compiling natively AND on wasm32 by
  `worker_wasm_compile_tests`, whose PayRun fixture now carries a
  capability-gated op). Execution lowering (v1 + the #661/#662 slices):
  repository `delete` delegations wire to the command plane, `findById`
  delegations return the record, a checked `.ddd` body lowers into the
  handler (#662), a declared `transition`/`when` selects a machine edge
  (#660), and a `child_operations` op drives the child plane (#661).
  What still answers **501 NOT_IMPLEMENTED naming the gap** is exactly
  the unbindable remainder: service-to-service and `search` delegation,
  an `abstract` op, and a body outside the #662 lowering subset (each
  refusal is named at generation time, never a silent no-op).
  OpenAPI registers the paths via `PerDomainOpenApiContext.service_ops`
  (NO skip_serializing_if); hurl gains a per-entity
  `{nn}_{domain}_{module}_actions.hurl` contract (fresh CREATE fixture
  then one POST per op pinning 200/501; the 403 surface rides JWT
  sessions).
- **The op-level `when` condition** rides the graph now: phero-ir
  `ServiceOperation.condition` (trunk pin 194056b) →
  `DddServiceOperation.condition` (`#[serde(default)]`, inside the
  `:DddService.operations_json` blob — **`GRAPH_FORMAT_VERSION` bumped
  1→2** (historical: the constant is 10 today — see "Format bump
  discipline + doctor signal") so cached graphs cold-re-ingest; the
  artifact-kit canonical fixtures moved to v2) → lowered into the
  authorize fn BEFORE the
  api_key bypass (business semantics apply to every session). Upstream
  note: the pherolang compiler only admits an op-level `when` on modules with
  exactly one machine-bearing design (typed lifecycles) — grant `when`s
  are the unconditional-availability path.
- **Ask 1 diagnostics (WARN, transitional)**:
  `dead_surface_warnings` (entity-unbound ops — service ops binding no
  entity, child ops whose class resolves to no schema) +
  `ifml_dead_triggers` (`.ifml` action names binding ci-case-insensitive
  to a dead op: "action 'X' targets op 'Service::op' which emits no API
  surface (<reason>); the trigger is dead") ride the run-path validation
  pass (`validate.rs::check_service_op_surface`, Warning severity).
  **Issue #619 — a `protected` op is warned about ONLY when an `.ifml`
  action binds it, and then exactly once** (by `ifml_dead_triggers`,
  naming the action). Sculptor `protected` is a valid, intentional
  visibility, so an op no action binds is by design — no WARN, and no
  INFO channel either. Before #619 `dead_surface_warnings` warned on
  EVERY protected op (19 WARNs on a 10-domain consumer, ~9 actionable)
  and a bound one was reported twice. The join is ONE function
  (`service_ops::protected_binding` over `OpRef`s — service ops outrank
  same-named child ops, which are action targets too: the IFML action
  planner resolves against `routes_for_entity`, which carries child-op
  routes), the line is ONE shape (`dead_trigger_message`), and the three
  former unconditional sites are retired: the `dead_surface_warnings`
  branches (service + child ops) and the generation-time
  `child-op-protected` `warn_once` in `routes.rs`. Doctor parity without
  the graph: `check_ddd_files` no longer warns on protected ops (the
  entity-unbound class keeps its graph-free mirror WARN), and
  `doctor_graph::report_protected_op_dead_triggers` joins the compiled
  designs + flows the cross-surface gather already holds (the two artifact
  sets upstream's `check_action_bindings` joins) and prints the run path's
  line per bound protected op. The entity-unbound class is untouched — it
  still warns from both checks when an action binds it. Gates:
  `cargo test -p codegraph-generate --lib -- ddd::service_ops::dead_surface_tests`
  (10) + `cargo test -p codegraph --test service_ops_tests -- protected_op
  entity_unbound status_bypass` (4) + `--test init_tests -- protected` (2,
  the doctor baseline-delta pair) + the in-crate
  `doctor_graph::tests::protected_op_dead_triggers_join_compiled_designs_with_flows`.
- **Ask 3 (WARN)**: `validate.rs::check_status_bypass` — an entity with a
  `domains.toml` workflow whose status field is not codelist-bound warns
  that scaffold CRUD bypasses the machine (typed lifecycles = pherolang
  #114 — LANDED at 194056b as Rule 16: a `.ddd` entity design whose
  resolved class carries a bare-String `status`/`state` feature is a
  COMPILE error upstream; codegraph's WARN still covers the
  domains.toml-only/no-`.ddd` path, and the library golden fixture was
  repaired with `enum MediaStatus` to satisfy Rule 16).
- **Gates**: `cargo test -p codegraph --test service_ops_tests` (4,
  node-free: routes/handlers/policy gates incl. a merged-policy SoD
  denial + hurl/OpenAPI pins + the no-services byte-identity shape +
  both validation WARNs) + `--test service_ops_compile_gate -- --ignored`
  (the #551 compile pin: `driver::run` over the fixture with
  `dependency_strategy = "path"`, then the app `cargo check`s clean —
  its first run caught `Err(<literal>)` as `&str` and the unused-load
  seam) + the in-crate `ddd::service_ops` unit KATs (14: lowering subset,
  refusals, SoD/capability/when rendering, the basejump role mapping) +
  `worker_wasm_compile_tests` (workers leg). Flag-off byte-identity
  pinned by the standing canaries (a first-cut handler.tera edit leaked
  one blank line into flag-off output — the canary caught it; whitespace
  trim fix applied).
- **State-aware action contracts (P0 hardening)**: the generated
  `_actions.hurl` file simulates the machine from its declared initial
  state in declaration order. A machine-bound op pins 200 and advances
  only when its transition is valid from the CURRENT state; an
  out-of-order op pins 409 (the handler refuses it), and one exercised
  transition is replayed after the sequence to GUARANTEE a wrong-state
  409 leg. Seams pin 501. The route model is an exhaustive
  `ExecutionKind::{Delete, Read, Update{state}, Seam{reason}}` (no
  boolean pack) with `StateName`/`TriggerName`/`WireKey` newtypes.
  Transition-selection semantics are explicit and tested: op-name →
  trigger (exact, then entity-suffix stripped), op-level `when` state
  equality, then the capability-sharing heuristic (a protected internal
  op carrying the trigger — `preparePayRun` → `calculate`/`Calculate`
  advances Draft → Calculating; a protected op with no trigger match is
  a plain update). Self transitions are legal no-ops; a body-driven op
  (`changeStatus`) resolves the DTO body's target against the CURRENT
  state's out-edges (issue #831 — `MachineRuntime::resolve_target`; see
  the section below) and an empty body is an idempotent read;
  workflow-managed/immutable state fields fail closed instead of
  silently no-oping. Cross-entity (child/aggregate) delegation
  (`addTimecardItem`, `punch`, `ingestHours`, assignment/deployment) is
  a 501 seam naming the target repository/class — never a silent parent
  patch.
- **Executable statement bodies (issue #662, consuming pherolang#178)**:
  a checked `.ddd` body (`bodies["stmt"]` = canonical `StmtBody` JSON,
  `body_receiver` = the `=> Repository` bound as `self`, `throws` = the
  declared raise vocabulary) now LOWERS into the handler instead of
  answering the 501 seam. `ExecutionKind::Body { plan }` takes PRECEDENCE
  over the `save`→Update delegation; `plan.block` is pre-rendered
  (`ddd/body_lower.rs`) and consumed verbatim by `handler.tera`
  (the #338/#590 pre-rendered-block pattern). A bodied op binds its entity
  through `bind_entity` step **3** (the `=> Repository`'s design class) —
  it declares no delegation.
  **Closed subset** (every expression slot is phero-expr source text,
  parsed and lowered): `let x = self.findById("current") else error
  NotFound(..)` → the ROUTE's address-scoped load (the action is addressed
  by id; any other argument is refused); `let x = <feature path> |
  <literal> | <param>`; `let x = <optional feature> else error V(..)` →
  `let Some(x) = … else { return Err(<V>) }`; `guard <bool> else error
  V(..)` → a real 4xx; `local.field = <value>` → the typed write PLUS the
  DTO wire-key patch entry; `let y = self.save(local)` → the entity's
  update command with the accumulated patch, bound to the RELOADED
  `{Entity}Response` (an assignment no save persists is a REFUSAL, never a
  silently dropped write); `if`/`else`; `return` → the `{ "data": … }`
  envelope. The response is `latest.unwrap_or(response)` (fresh after a
  save/transition). Action parameters extract from the POST body by their
  AUTHORED name (primitives only; an unread parameter still validates then
  binds `_`).
  **Raise vocabulary → the generated error plane** (total, never a silent
  fallback): prelude `NotFound(resource, key)` → `AppError::not_found`
  (404), `Conflict(detail)` → `AppError::conflict` (409); a DECLARED error
  → its own `{Domain}Error` variant's `http_status()`/`code()` (typically
  422 for validation), via `errors::declared_error_defs` — the SAME
  derivation the errors generator uses, so the two planes cannot drift.
  utoipa documents every status via `BodyPlan.responses`.
  **Since #912/#915**: `let x = self.findById(<param>) else error …` keyed
  on the entity's sole `id` business identity lowers as an IDENTITY CHECK on
  the route's RLS-scoped loaded record (a parameter naming another record
  is the declared raise — never a second load escaping the route's
  authorization); a codelist field compared to an enum member
  (`x.state != TicketState.Resolved`) compares by variant name (`Debug`,
  equality only); a declared mox op called on the loaded aggregate
  (`ticket.raiseRefund(cents)`) runs the domain-types mirror's method over a
  `Resource` arena (`api::handler::routable_mox_ops`). A payload-bearing
  declared raise renders its declared status/code as literals (the struct
  variant cannot be named as a value — a latent #665 defect the compile
  gate found).
  **Refusal class** (the DD9 `query_refusals` posture): arithmetic,
  collection algebra/literals/lambdas, non-builtin calls
  (`self.<op>` — a domain-op call needs the mox `Resource` arena,
  `TODO(#662)`), nested assignment paths, whole-local reassignment,
  cross-aggregate `self.findById` arguments, non-Option `let … else`,
  assignment-without-save, codelist/date comparisons, record/collection
  raises, reserved handler locals, an entity with no `read`/`update`
  plane, a receiver for another design class, an empty body, a
  non-canonical payload, and a raise naming no generated variant. Each is
  `Refusal("service op `X` of service `Y`: the body uses <construct> …")`
  and is surfaced by **`ValidationPass::check_service_op_bodies`**
  (`service_ops::body_refusals`) as a HARD pre-generation error — the
  domain-generator phase collects its own errors non-fatally, so
  validation is what makes it fail BEFORE any tree is written.
  **Machine boundary** (`TODO(#662)`): a body that leaves the state field
  alone keeps the inferred transition (the #590 P0 patch arm, applied
  first); a body that assigns the state field OWNS the machine — the
  inferred transition is dropped and a comment names it. Unifying the two
  is a recorded follow-up; workflow-managed/immutable state fields get no
  inferred transition.
  **Graph**: `DddServiceOperation.{bodies, body_receiver, throws}`
  (serde-defaulted; the body payload stays opaque — codegraph-core may not
  depend on phero-expr) and **`GRAPH_FORMAT_VERSION` 7** — the bump that
  introduced the field set AT THAT MOMENT (it stood at 7 then; later bumps
  took it to 10 — #660's `transition`, #668's declared tables/register
  classes and #661's `child_scope`/`child_operations` — renaming the
  artifact kit fixture along the way to `graph_document_v10.md`; for the
  CURRENT constant and fixture see the "Format bump discipline + doctor
  signal" bullet under "Consumer Performance & Persisted-Graph Cache"),
  because a warm cache written pre-#662 deserializes the bodies as EMPTY
  and would silently degrade every bodied op to the 501 seam. hurl: a body
  that may answer 4xx
  emits NO leg
  (no deterministic status — the live gate drives it with a probe); a
  lowerable body leg carries its declared parameters as the action body.
  Gates: `cargo test -p codegraph --test service_ops_tests` (16) +
  `cargo test -p codegraph-generate --lib -- ddd::body_lower` (11) +
  `--test ddd_ingest_tests` (7) + `--test service_ops_compile_gate --
  --ignored --nocapture` (the #551 pin, green) + `--test
  service_ops_hurl_gate -- --ignored --nocapture` (live: create 201 →
  bodied op 200 + psql `total = 150` → guard-denied replay 409 with
  `$.error.code == "CONFLICT"`). Byte-identity: a body-less model emits
  exactly the pre-#662 handler (the raise-doc block folds into the seam
  block's `{% endif %}` so it adds no newline) and the actions contract is
  unchanged for parameter-less ops.

### Modeled DTO boundaries (DD3, issue #667)

A `.ddd` `dto` design is a transport boundary, not a class design. Ingest used
to DROP it: a standalone DTO has no `Design::class`, and a mirror/projection
design kept only its `stereotype` — the shape (direction + ordered members)
never reached the graph. #667 makes the boundary a plane:

- **Graph** (`DddModelGraph.dto_shapes: Vec<DddDtoShapeNode>`, module-major by
  the owning design's ordinal; `DddDtoMember { name, kind: select|derive|
  declared, type_json, multiplicity_json, path, expression }`) + the Grafeo
  `DddDtoShape` node and `DddHasDtoShape` edge. Standalone boundaries land here
  with no `DddDesign` node; mirror/projection designs still land as design
  nodes. **`GRAPH_FORMAT_VERSION` 13 → 14** (`graph_document_v14.md`).
  `DddIngestStats.dto_shapes` prints only when non-zero (pre-#667 stats line
  byte-identical).
- **Generation** (`ddd/dto_boundaries.rs`, global `dto_boundaries` capability,
  presence-gated): one file per `.ddd` module at
  `{domain_types_base}/src/dto/{module}.rs` + the index, in the SHARED
  domain-types crate (worker action handlers must reach the same type). EVERY
  boundary (mirror, projection, standalone) is a STRUCT carrying exactly its
  modeled members (snake_case fields, project dto casing,
  `deny_unknown_fields` on inputs, derived members documented with their
  expression). **Deviation from the issue's "mirror → the existing
  `{Entity}Response`"**: review proved an alias widens a subset projection into
  the full response (extra fields, lax unknown-field handling) and breaks on
  `table "…"` renames (the alias target was derived from the title, not the
  emitted `pg_table_name`); the exact-member struct is the honest contract.
  Member typing: primitives via `phero_type_to_rust` (named datatypes
  normalized — bare `Uuid`/`NaiveDate` become the qualified paths the module
  can name), ENTITY class refs → `uuid::Uuid`, codelists → the generated enum,
  nested boundaries imported across modules, multiplicity → `Option`/`Vec`
  (`Vec` fields carry `#[serde(default)]`, so an omitted list is valid). Named refusals:
  interface/unresolvable member, a non-entity (value-object/structured) class
  ref, an unresolved class, an undeclared nested boundary, derivation without
  source, boundary name colliding with a generated entity DTO type. The
  domain-types scaffold declares `pub mod dto;` only when the graph carries
  shapes.
- **Payload slots** (`ddd/body_params.rs` — split out of the #751 over-limit
  `body_lower.rs`): `DtoBoundaryIndex` (with graph-backed `sample`s: project
  wire casing, arrays for many-valued members, the FIRST codelist value) lives
  beside the generator (wire-valid: project casing, `[]` for a lower-0
  collection, `[one]` otherwise, the first codelist value, and the named
  datatype samples `Uuid`/`DateTime`/`Decimal`/`Date`); `body_params` resolves
  a `DddTypeRef::Dto` parameter to
  `{domain_types_crate}::dto::{module}::{Name}`, and a LONE boundary parameter
  makes the endpoint body the DTO itself (`BodyParam.direct_body`, honoured by
  the pre-rendered extraction — an optional one deserializes the INNER type —
  by the hurl action body, and by the handler's utoipa `request_body`).
  Output-only boundaries (any derived member) and unknown boundaries are named
  refusals riding `ValidationPass::check_service_op_bodies`. Both OpenAPI
  documents register every boundary as a component schema.
- **Reference-id members (issue #1104)**: a `select` member `person =
  person.id` over the source class's scalar `refers Person person` selects the
  stored FK: the boundary types it `uuid::Uuid` and the mapping fills the
  `person_id` request field (`dto_boundaries::reference_id_field`, the
  `resolve_field` convention). A required one counts as a required entity
  reference (no hurl create leg).
- **Collection-level create body (issue #767)**: a **create-shaped** op — no
  statement body, no machine transition, no record-scoped load, a lone modeled
  INPUT boundary parameter, a return slot resolving to the bound entity's
  designed class, and the entity's op set exposing `create` — lowers to
  `POST /api/{v}/{domain}/{entity}/actions/{op}` (COLLECTION level, 201). Its
  body IS the boundary; `ddd/boundary_map.rs::plan_boundary_request` maps the
  members onto the entity's generated `Create{Entity}Request` by snake_case
  identity, using the DTO generator's OWN context (`build_dto_context`) so the
  mapping cannot drift from the emitted struct. Primitive types unify through
  the payload plane's one mapping (`payload_field_rust_type`: `int`→`i32`,
  `long`→`i64`, `float`→`f32`, `double`→`f64`) — the boundary generator's
  members were re-pointed at it, so a boundary member and the column it fills
  agree by construction. (`short`/`byte` columns project `i16` while the
  payload mapping says `i32`, so such a member REFUSES by name — the mapping
  never casts silently.) Refusals are NAMED pre-generation errors — the
  `body_refusals` walk now covers ops carrying a modeled-boundary parameter
  (not only bodied ops) AND the child-op target titles, so a mapping refusal
  fails the run BEFORE any tree: a member with no request field, a type
  disagreement (both spellings named), a boundary that omits a REQUIRED field,
  an OPTIONAL (`0..1`) boundary parameter (a create body is always present),
  and a required boundary parameter whose minimal body is unrepresentable (a
  member codelist with ZERO values ⇒ a variantless enum).
  Uncovered OPTIONAL fields default to `None` and are documented on the op. Two
  uncovered REQUIRED fields have a server-side value (issue #913,
  `boundary_map::ServerValues`): the entity machine's status field starts
  at the machine's declared initial state (the codelist's own wire value,
  decoded through the field's type), and a sole `id` business identity is
  `Uuid::new_v4()` — both documented on the op; every other uncovered
  required field stays the named refusal.
  The route runs the CRUD create's own gates (eligibility guards + design
  invariants, compensation included) and documents 201/403/422 (+409 when the
  entity carries enforceable invariants). A boundary payload extracts through
  the VALIDATION-shaped extraction (422 + a `FieldError`), matching the DTO
  plane rather than the #667 body's bare 400. A payload carrying a REQUIRED
  entity reference emits no hurl create leg (a generated contract cannot seed
  an arbitrary target row, so the leg would post the nil uuid and 500) — the
  ownership failure legs still emit. **Child aggregate ops** declaring a
  boundary whose source class resolves to the child now CONSTRUCT the child's
  `Create`/`Update{Child}Request` from it (the handler deserializes the
  boundary, so the hurl legs send the boundary sample) instead of the
  `child-dto-payload` WARN; a boundary for another class keeps the WARN and the
  child's own request DTO. The handler deserializes the BOUNDARY, so a
  boundary-carrying child action takes the FULL boundary as its body (a partial
  update-DTO patch is refused 422 with a field detail — the live gate's
  hand-authored ownership probe pins both legs). A nested child entity's create-shaped op is NOT
  collection-level (the child-op plane owns that anchor) and keeps its seam,
  and so does an op carrying an op-level `when` guard (a guard evaluates over
  the LOADED record; a guard over the created record is the CRUD create's
  eligibility plane, and doing it here is a recorded follow-up). The IFML
  runtime action button / remote command surface SKIPS a create-shaped op (it
  is item-addressed; a button would POST the old item URL) until the POM gains
  a collection-add mode.
  A `save` DELEGATION is accepted by the predicate too, but the pinned
  compiler cannot express one — a delegating service member declares no
  parameter list — so that arm is reachable only through a hand-built
  artifact, and the reclassification is WARNed per op so it is visible. The
  boundary index is memoized per generation pass (`BoundaryIndexCache` on the
  handler/router/hurl/openapi generator instances — the free
  `build_router_context` still rebuilds it per call), and `from_models` no
  longer precomputes samples (OpenAPI never reads them). The IFML/POM
  collection-add action surface stays the recorded #661 follow-up — the action
  planner leaves `Create` unbuilt rather than guessing a drive sequence.
  Byte identity: every branch is gated, but a child-op handler whose carrier is
  NOT a modeled boundary gains a few BLANK lines from the new `{% if payload %}`
  nesting (formatting only — no canary or golden covers service-op handlers;
  enumerated in PR #771). A required VO-array (`contains T[]`) child can never
  be carried by a boundary (structured classes are refused), so an entity with
  one makes every create-shaped op a named refusal.
- **Deferred (filed)**: ~~#768 — projections as read models~~ (LANDED, see
  below); the POM collection-add surface (#661).

### Projections are read models (issue #768)

A `.ddd` projection is now a COMPUTED read model end to end — one
construction site, two read paths, named refusals:

- **The constructor** (`ddd/boundary_derive.rs` +
  `templates/domain_types/dto_boundaries.tera`): every output-direction
  boundary whose source class resolves to a generation-order entity emits
  `impl {Projection} { pub fn from_row(r: &{Entity}Response) -> Self }`
  into its boundary module (the import spells
  `crate::{domain}::{module}::dto_response::{Entity}Response` — the
  domain-types Response the entity plane emits). `select` members copy the
  matching response field Option-aware (a required member over an optional
  column refuses; `String` clones, `Copy` primitives assign);
  `derive` members lower a BOUNDED arithmetic subset — `+ - * /` + unary
  minus over numeric stored-field refs, numeric literals, parentheses
  (navigation, calls, strings, dates, codelists, Option columns: NAMED
  generation errors naming boundary + member, the `query_refusals`
  posture). Division: plain `/`, a literal-zero divisor refused at
  generation time, a field divisor documented (Rust panic semantics).
  Type adaptation is EXPLICIT — same-type verbatim, widening
  (`i32→i64/f32/f64`, `f32→f64`) through `From`, every narrowing/lossy
  direction (`i64→i32`, `i64→f64`, `f64→f32`, float→int) refused by name.
- **Pre-generation teeth**: `ValidationPass::check_projection_boundaries`
  (`boundary_derive::projection_refusals`) plans every projection
  constructor BEFORE any tree — an unplannable derive member fails the run
  naming the boundary + member (`projection_boundary` check). Negative
  fixture `tests/fixtures/dto_boundaries_projection_bad/` (a STRING-typed
  derive — compiler-legal, refused here).
- **The finder plane** (`design.rs::resolve_finder_signature`): a return
  slot of `{"dto":"X"}` is ACCEPTED when the boundary's source class is the
  designing entity — `DesignFinder.projection` rides the tree and the
  trait (`repository.tera`) + SeaORM impl (`repository_emitter/finders.rs`)
  + cornucopia adapter (`cornucopia_repo.rs`) return
  `Option<{Projection}>`/`Vec<{Projection}>`, mapping the loaded row(s)
  through `from_row`. The app response module RE-EXPORTS the projection
  types (`dto_response.tera` gains `projection_imports`) so every plane
  spells them beside `{Entity}Response` with the same `super::dto_response`
  import rule.
- **The endpoints** (`service_ops`): a PUBLIC abstract op whose return slot
  is a projection boundary of the bound entity — stateless (no params) or
  record-scoped (one class-typed param naming the entity) →
  `ExecutionKind::ProjectionRead`; single return = item-addressed
  `POST …/{entity}/{id}/actions/{op}` (200 + record-load 404), `Vec`
  return = collection-addressed `POST …/{entity}/actions/{op}` over the
  RLS-scoped collection (200, no 404). utoipa `body = domain_types::dto::
  {module}::{Projection}` / `[…]` (the #667 component registration
  resolves). An op-level `when` guard lowers into the item authorize
  (over the loaded record) — a collection read with a guard is a NAMED
  pre-generation refusal (authorize has no record to evaluate). The
  #449/#590 gating invariant holds: the item read REQUIRES the entity's
  `read` op and the collection read its `list` op — an entity whose design
  exposes neither refuses pre-tree by name (the walker walks the routes
  plane's own predicate; a no-read/no-list model would emit a handler
  naming a query method that does not exist). A foreign-source boundary
  and an INPUT-direction boundary (the constructor plane emits `from_row`
  for output shapes only) keep the 501 seam / refuse by name.
- **hurl** (`api/hurl_contract/actions.rs`): each derived member FOLDS over
  the contract's own create body (`derive_fold.rs` — integer arithmetic
  stays integer, `/` truncates) and the leg asserts the computed value —
  the derived member provably COMPUTES; an unseedable expression omits its
  one assert. The item read adds the deterministic zero-uuid 404. The
  IFML planner gives the item read a real button (an `Ok` leg) and leaves
  the collection-addressed shape unbuilt (the #767 collection case).
- **Gates**: `--test ddd_dto_boundaries_tests` (the constructor emission,
  explicit adaptation, both endpoints end to end, the negative refusal) ·
  `--test repository_compile_tests ::projection_finder_emission_compiles`
  (the #551 pin: trait + impl + re-export chain compile; its first runs
  caught the owned-`Option::map` bug) · `--test service_ops_compile_gate ::
  generated_app_with_projection_reads_compiles` (the FULL app with both
  endpoints + the finder plane + the derived-value hurl assert; its first
  runs caught the ux-sort `list_filtered` arity) · the `ddd::boundary_derive`
  (23 KATs) + `ddd::design` + `ddd::service_ops::predicate_tests` units ·
  the standing canaries hold with NO re-bless (no dto shapes in any
  canaried tree).
- **Deferred**: `Vec<Projection>` paging beyond the 1000-row cap; a
  collection-read POM surface (the IFML button is item-addressed); derive
  members over optional numeric columns.
- **Issue #914**: a `select` member typed `String` over a `Uuid` column (a
  sole `id` business identity, #522) copies through an EXPLICIT
  `.to_string()` (Option-aware); a `boolean` derive member lowers
  comparisons over the numeric arithmetic subset (the narrowest numeric
  type both sides widen into), required `bool` fields, boolean literals and
  `&& || !` — strings/dates/codelists/Option columns stay named refusals.
  The hurl fold omits a boolean derive's assert (`fold_derive` is
  arithmetic-only).
- **Gates**: `cargo test -p codegraph --test ddd_dto_boundaries_tests` (mirror
  alias, projection/standalone shape, no-shape byte identity, collision +
  member refusals, body-param KATs, the #767 mapping refusals/defaults, and an
  end-to-end `driver::run` over `tests/fixtures/dto_boundaries/` asserting the
  emitted module, the crate index, the direct-body extraction, both OpenAPI
  registrations, the collection-level route/handler/hurl leg, and that the
  primitive-parameter op keeps its item-addressed 501 seam) +
  `--test ddd_dto_boundaries_compile_tests` (the #551 pin: the emitted plane
  compiles native AND wasm32 in a sea_orm-free scratch crate) +
  `--test artifact_kit_tests` (the bump) + the standing canaries.

### Composite service operations (issue #1104, pherolang#525)

`onboard => [PersonService.enrol, WorkerService.register,
EmploymentService.start { manager = enrol }] capability Onboard throws
Conflict;` runs several service operations in one unit of work. Each step
is a public BODY operation of an injected service with one DTO input
(upstream E0433–E0440); bindings arrive resolved, implicit ones included.

- **Graph**: `DddServiceOperation.steps: Vec<DddStepRef { service,
  service_ref, operation, bindings: Vec<DddStepBinding { member,
  from_step }> }>` and `emitted_refs: Vec<DddEmittedRef { name, contract,
  payload: Vec<DddPayloadBinding { field, expr, explicit }> }>` inside
  `:DddService.operations_json` (`GRAPH_FORMAT_VERSION` 36 for the steps,
  37 for the emitted-event payload bindings). `is_composite()` on both the
  IR and the mirror.
- **The steps lower on their own**: a body that is exactly `let x =
  self.create(<input>); return x;`, over the receiver's declared `X
  create(XDraft input)` repository op (`ddd::design::is_declared_create`,
  which also keeps that op out of the equality-finder plane), is the #767
  create-shaped op written out: `create_shape::is_create_body` routes it to
  `create_execution` (collection-level `POST …/{entity}/actions/{op}`, 201).
  Any other body calling `self.create` is a named body refusal naming the
  supported shape.
- **The composite route** (`ddd/service_ops/composite.rs`,
  `ExecutionKind::Composite { plan: CompositePlan }`): collection-level
  `POST …/{first step entity}/actions/{op}`, body `{ "<step op>": <step
  input>, … }`, answering `201 { data: { "<step op>": <record>, … }, meta }`.
  - Each step is planned from its OWN route (`routes_for_entity_inner(…,
    false)` on the step's entity), so its authorize, guards, invariants and
    throws are the step's. The composite op's capability renders a
    record-less authorize fn.
  - A step op emits a second callable, `{fn}_exec_in(unit: &crate::uow::Tx<'_>,
    …) -> Result<{Entity}Response, AppError>` (`render_exec_in_block`, the
    create arm ending `Ok(response)`), only when some composite runs it, so
    other trees stay byte-identical. `thread_unit` leaves a fn with that
    parameter as it is; a fn calling
    `_exec_in(&unit,` opens one unit and commits it once.
  - A bound member (`register.person`) is filled with the earlier step's
    record `id` (wire key under the DTO casing); a client value for it, a
    missing or unknown step key, or a non-object input is a 422 naming it.
    Any error returns before the commit, so the earlier steps roll back.
  - With `db_statement_functions` on, the composite calls `unit.begin_now()`
    (new on both providers' `Tx`) before the first step: a statement-function
    write on an unbegun unit would run on the fresh autocommit source.
  - OpenAPI: a doc-only `{Op}CompositeRequest` (one field per step, typed as
    its boundary) is the `request_body`; 201/403/409/422 documented.
  - hurl (the first step entity's actions contract): a 201 leg (every step's
    boundary sample, bound members left out) and a 422 leg (the last step
    left out, after the earlier steps ran). A step with an unbound required
    entity reference omits both (the #767 rule). No repeat-409 leg: the
    fixture's steps generate their sole identities server-side.
  - IFML/CLI: unbuilt (collection-level, like #767).
- **Publishing** (`events_producer = true`): `EmissionArm::Composite`
  (`events/producer/collect.rs::composite_emission`) binds every event field
  from its explicit `emits` binding `<step>.<member>` against that step's
  `{Entity}Response` (`ProducerBinding::Step`; the #820 adaptation rules,
  `Uuid` → `String` included). A field with no binding, a binding naming no
  step or member, an optional source or a type disagreement is the new R13
  refusal (`messages::r13`). The handler publishes after the last step,
  before the commit, on the unit's connection
  (`render::render_composite_publish`, `BodyRenderContext.unit_conn`), so a
  failed publish rolls every step back. The first step entity's command plane
  never renders a composite plan; the catalogue mark names the arm
  `composite`.
- **Refusals** (`service_ops::composite_refusals`, check
  `service_op_composite`, before any tree is written): a composite whose
  first step binds no entity, and every planner refusal — a step that does
  not lower as a create, a nested-child step, a cross-domain step under the
  workers topology, a binding whose member is not an entity-id member of the
  step's boundary, a composite carrying a `when` guard. Doctor no longer
  fails on composites (the planner needs the graph). `body_refusals` skips
  composites so a refusal is reported once.
- **Reference-id samples**: a boundary member `person = person.id` samples
  as a uuid (it fills the stored FK), not the id feature's own type.
- Gates: `cargo test -p codegraph --test composite_service_op_tests` (the
  mirror, no refusal over the fixture, the route/handler/`_exec_in`/hurl
  pins, the publishing pin) + `cargo test -p codegraph-generate --lib --
  api::unit_of_work` (the two new `thread_unit` modes) +
  `service_ops_compile_gate -- --ignored
  generated_app_with_create_step_bodies_compiles
  generated_app_with_composites_compiles` (three variants: plain,
  statement functions, statement functions + producer over the fixture's
  `.evt` plus a channel and a subscription).
- Non-create steps (update, transition, delete, read) are blocked upstream:
  a step's only input is one DTO, and pherolang's body checker gives DTOs no
  readable members, so a step cannot name the record it loads
  (`E0360 … unknown feature `worker` on class `WorkerRef``). Proposal 009
  (`docs/proposals/009-dto-members-in-statement-bodies.md`) asks for typed
  DTO members; codegraph then lowers input-addressed bodies (the load on the
  request's unit, a collection-level route) and accepts them as steps.
- Deferred: cross-domain composites under workers, the live rollback gate
  over Postgres, a repeat-409 hurl leg for client-keyed steps, and an
  IFML/CLI surface.
- Recorded, not fixed: an `.evt` with no subscription emits unused imports
  in `src/events/consumers.rs` (and with no channel, in `emit.rs`) — a
  pre-existing warning in the events plane, as are its `sea_orm` raw-SQL
  imports without `event_idempotency`; the compile gate's publishing variant
  adds a subscription and turns idempotency on.

### Declared error vocabulary + `throws` (DD7, issue #665)

The DD7 error vocabulary is now a generated plane end to end — ingest,
variants, per-surface documentation, and deterministic hurl legs — with ONE
derivation so the enum and every consumer cannot drift:

- **Ingest**: `DddModel.errors` (application scope) and `Module.errors`
  (module scope) mirror as `DddErrorDecl { name, description, fields:
  Vec<DddParam> }` (the type/multiplicity discipline) onto
  `DddApplicationNode.errors` / `DddModuleNode.errors` (serde-defaulted).
  **`GRAPH_FORMAT_VERSION` 12 → 13** (new `errors_json` props on both node
  types — a warm pre-#665 cache deserializes both as EMPTY, silently
  vanishing every declared variant and mapping every `throws` entry to
  nothing, so it cold-re-ingests; the artifact-kit fixture is
  `graph_document_v13.md` and the kit-runner rejection literal moved to 14
  with it).
- **One derivation** (`ddd/errors.rs::declared_error_defs`): the
  domains.toml-seeded `ErrorDefinitionNode`s fold FIRST (existing
  behavior), then the `.ddd` declarations fold in per domain —
  application-scope errors into every domain hosting a module of their
  model, module-scope errors into that module's domain (module name =
  domain). Application-scope errors ALSO fold into the domain hosting an entity
  the application designs (pherolang#473: errors belong to the
  application, never a package — a `desk` module over a `support` package
  raises its errors in the `support` domain). A domains.toml override keyed by the declared name
  (`[domains.payroll.errors]` → `ErrorDefConfig`, seeded by the
  `ingest_api_model` walk) keeps its description/status and ADOPTS the
  model's payload fields; a declaration no config names generates as a
  default-422 variant with the SCREAMING_SNAKE name as the envelope code.
  Prelude names cannot be shadowed (`TEMPLATE_BUILTIN_VARIANTS` filters
  both sources). Payload fields resolve through the shared
  `signature_type` slot rules widened for this plane only — codelist
  enums → `crate::codelist::{Enum}`, class refs → the `Uuid` slot;
  collections/wraps/DTO boundaries are NAMED refusals
  (`error_field_defs`). The generated variant carries the payload as
  named fields, and the #662 declared raise renders them into the error
  envelope's `details` entries in declaration order (`FieldError
  { field, message }` — the entity/IFML fail legs already parse
  `details`, so the payload reaches the UI planes free; the #582
  `[object Object]` class stays dead). Unit variants render BYTE-
  IDENTICAL to the pre-#665 template (`RenderedError` pre-renders the
  variant block and the `{ .. }`-aware match arms in Rust — no Tera
  whitespace leakage).
- **Non-body surfaces**: `ServiceOpRoute.throws` +
  `.raise_responses` carry the resolved vocabulary per op. Every surface
  (delegations, seams, child ops) documents its declared statuses on the
  action path's utoipa `responses(...)` — MINUS the statuses the
  surface's base set already documents (404 record-load, 409 machine
  update, 422 child payload, 501 seam), so no status documents twice.
  Where executable, enforcement already exists (load-or-404 IS the
  NotFound enforcement; machine/invariant 409 IS Conflict); a pure
  delegation declaring an error its lowering cannot raise is DOCUMENTED-
  ONLY, never refused — upstream mandates complete transitive supersets,
  and the contract stays honest. Bodies keep the #662 enforcement.
- **Closed-subset refusal**: a `throws` entry resolving to no prelude
  error and no declared variant is a NAMED generation error
  (`routes.rs::throws_responses`) surfaced pre-tree by
  `ValidationPass::check_service_op_throws` (`throws_refusals`, the
  `body_refusals` posture). Upstream E0373 rejects unknown names at
  compile time, so the gate exists for the stale/hand-built artifact
  class (pinned by a hand-built `DddModelGraph` — the compiler cannot
  produce that shape).
- **hurl**: a delegation declaring `throws NotFound` gets ONE
  deterministic 404 leg per actions contract (the zero-uuid action path —
  the load-or-404 is the route's existence contract, so the declared-
  error path is provable without guessing; delete ops' legs defer with
  their deletes). Declared non-prelude errors get NO leg (the #662
  `may_refuse` rule stands — the fixture cannot prove when a guard fires;
  deterministic-leg proving is the recorded deferral).
- **Gates**: `cargo test -p codegraph --test service_ops_tests` (36 —
  vocabulary generation + delegation documentation + the hurl 404 leg +
  the hand-built refusal + the override merge) · `cargo test
  -p codegraph-generate --lib -- ddd::service_ops` (42 KATs incl. the
  `throws_responses` covered-status grouping and the payload-slot
  mappings) · `--test ddd_ingest_tests` (both-scope round-trips) · the
  grafeo deep round-trip (`ddd_fixture` carries errors, equality-pinned)
  · `--test artifact_kit_tests` (the 13 bump) · the standing canaries
  (throws-free models emit byte-identical errors.rs/handler/hurl).
- **Deferred** (named, not guessed): the vocabulary catalogue (#616
  precedent — the issue does not ask for one); repository/query/mox-ops
  `throws` consumption (the generated SQL planes raise nothing declared);
  deterministic non-prelude hurl legs (guard-determinism proving);
  payload `details` typing beyond stringified Display values; i18n and a
  compiler-generated error hierarchy (the issue's own out-of-scope).

### Injected-scope `when` guards (issue #663, `condition_paths`)

pherolang#180's `ServiceOperation.condition_paths` — the resolved field
paths of a `when` condition, split `OwnRecord` / `Injected { repository,
class }` — is the guard plane's cross-entity arm: `submit =>
PayRunRepository.save when (payRunStatus == Draft &&
TimecardRepository.timecardStatus == Approved)` lowers into a REAL guard
instead of the generation error "field access …, which is not an
own-record field".

- **Ingest**: `DddServiceOperation.condition_paths`
  (`DddConditionScope`/`DddConditionPath` typed mirrors — the
  `DddTransitionRef` discipline), mapped in `service_operation_node`;
  **`GRAPH_FORMAT_VERSION` 10 → 11** at that bump (the cache inputs hash
  does not cover the codegraph rev — see "Format bump discipline").
- **Lowering** (`ddd/service_ops/when_lower.rs::lower_when_scoped`): the scope table
  carries one `InjectedScope` per distinct (repository, class) in
  declaration order. A dotted path whose ROOT names the declared
  dependency name (the upstream `PathScan` contract — `inject
  TimecardRepository;` ⇒ root `TimecardRepository`) lowers over the
  LOADED RELATED RECORD; own-record bare names lower over `response`
  exactly as before (byte-identical). The emitted authorize fn becomes
  `async fn service_op_{snake}_authorize(&AppState, &ApiKeyInfo,
  &response)` ONLY when injected paths exist: it extracts the id from the
  own-record scalar entity-ref FK (exactly ONE such reference — zero,
  ambiguous, child-role, unread, or schema-missing shapes are NAMED
  generation errors), loads the injected aggregate through the sibling
  domain's query slot (`state.{domain}_{module}_queries.find_by_id`, RLS
  -scoped by the session context, auditable arity included), then
  evaluates — Option-aware, `Display`-based for codelists/dates, the
  own-record idiom. The enum-literal namespace is module-global: the
  injected machines' states bind as bare names beside the op entity's.
  `handler.tera`'s call site gains the gated async variant
  (`op.authorize_async`).
- **Closed subset, hard-error policy** (never a silently broader guard):
  dotted chains deeper than ONE segment under an injected root refuse
  naming the full path; cross-scope field-to-field comparisons refuse; a
  child op carrying an injected path refuses (the child row IS its
  guard's record); `guard_refusals` rides `ValidationPass::
  check_service_op_guards` (the `body_refusals` posture) so nothing is
  half-written. STILL REFUSED (unchanged): arithmetic, `?.`, lambdas,
  collection algebra, `let`/`if`, non-scalar comparisons, ordering on
  codelist/date fields — every pre-#663 refusal that does not involve an
  injected path.
- **Multi-machine modules**: an op-level `when` on a module with several
  machine-bearing designs lowers (the restriction lived upstream and is
  lifted at the 4f497e1 pin; ambiguous bare names are upstream E0354 and
  never reach the lowering). The `condition_paths` OWN-record entries
  (emitted exactly where the owning machine is not a priori derivable)
  are the acceptance evidence; the lowering itself keeps the re-parse
  path and needs no paths for own-record resolution.
- **hurl** (`api/hurl_contract.rs::state_aware_legs`): the guard's
  fresh-fixture verdict is a THREE-value model — never a guess, because a
  mis-pinned leg fails the suite as hard in either direction (a guessed
  403 that comes back 200 is a false positive, not a safe fallback):
  - **Denied** → pin 403: PROVABLE failure on a fresh row — some scope's
    FK is OPTIONAL (the create body omits nullable props, so the fresh
    FK is NULL and the gate denies before evaluating), or a
    machine-decided comparison fails on the related record's initial
    state (`==` non-initial / `!=` initial) under plain AND from the
    root. The machine stream does not advance.
  - **Satisfied** → normal legs: every scope's FK is REQUIRED and every
    comparison is machine-decided and passing on the fresh row
    (`==` initial / `!=` non-initial).
  - **Unverifiable** → the leg is OMITTED with the documented header (the
    `Body { may_refuse }` precedent): any comparison the collector does
    not fully understand. The collector only pushes comparisons under
    PLAIN AND from the root AND machine-decidable at collect time — a
    non-machine Eq/Ne conjunct's fresh value is fixture-seeded (required
    ints seed 42, strings seed `contract-{table}`, codelists seed
    `values[0]` — EXCEPT a machine-bound field, which seeds the machine's
    DECLARED initial; issue #752) — so ordering comparisons, same-scope field-to-field,
    exotic literals, non-machine fields, negation (`!(X)` flips
    polarity), and `||` (the guard may pass via the own-record side) all
    mark the condition undecided. MIXED guards never mis-verdict: a
    failing machine-decided conjunct under plain AND is still provable
    Denied even beside undecided siblings (the failing conjunct decides
    the conjunction); everything else with an undecided part omits.
    Pure own-record leaf comparisons are skipped without marking (the
    own-machine state is the existing state-aware planner's input; a
    non-transition op's own-record conjunct naming a non-initial state
    pinning 200 is the documented pre-#663 surface).
- **Workers topology (issue #1113, the #663 refusal retired)**: a worker
  crate's `AppState` holds only its own domain's query slots, so under
  `deployment_topology = "workers"` each injected scope carries a
  `DirectLoad` (`when_lower.rs`, built by `routes.rs::direct_load`): one
  `SELECT "col"::cast, … FROM "{domain}"."{table}" WHERE "id" = $1 [AND
  <live>]` of exactly the columns the condition reads, run on the
  request's own unit (`crate::db_client::TypedClient::query_typed_opt(
  unit.conn(), …)`) — same transaction and RLS session as the write, so a
  foreign or soft-deleted row reads as absent and denies. The row decodes
  into a local struct with the lowered field names (codelists and dates
  as text — their `Display` — ints `i64`, floats `f64`), so the guard's
  lowering is unchanged. The async authorize fn takes `unit:
  &crate::uow::Tx<'_>` (`ServiceOpRoute.authorize_unit`); the monolith
  keeps the query-plane load (byte-identical). Gates: `service_ops_tests
  :: injected_guards_lower_under_workers_topology` + the
  `worker_wasm_compile_tests` fixture's `review` op (native + wasm32).
- **Gates**: `cargo test -p codegraph --test service_ops_tests` (27:
  the guard end-to-end + the refusal classes + the multi-machine pin +
  the workers refusal incl. the threaded-validation pin),
  `cargo test -p codegraph-generate --lib -- ddd::service_ops` (39, incl.
  the fresh-fixture-verdict KATs and the
  mixed-machine-and-undecidable KAT — both round-2 review
  counterexamples),
  `--test ddd_ingest_tests`, `--test artifact_kit_tests` (the bump),
  `--test service_ops_compile_gate -- --ignored` (the #551 pin: the emitted
  async handler must compile in the SAME binary as the payroll/release
  legs — the injected-guard leg declares `PayRunType` in a different
  domain, proving the per-run type registry (#746); its first runs caught
  the design-op override missing rust-name lookups),
  plus the standing canaries (flag-off byte-identical, no re-bless).
- **Deferred**: a class-typed service-parameter arm as the id source
  (today's source is the own-record FK only); `db/expr_sql.rs` policy-
  plane cross-table predicates (the #663 issue scopes them OUT — the
  policy plane keeps `expr_sql`'s own-record subset); ~~injected guards
  under the workers topology~~ (landed, issue #1113 — see above); the IFML action e2e planner's injected-guard legs (the hurl
  contract carries them; the guard fixture is not an IFML fixture);
  `DddConditionPath.field_type` rides the graph unread (the documented
  lowering contract for consumers — the lowering re-parses the source);
  a mixed entity (bodied op + injected-guarded op) can surface one
  refusal twice through `check_service_op_bodies` +
  `check_service_op_guards` (both run `routes_for_entity`; identical
  text, different check names); the child-op-with-injected-path refusal
  branch is defensive (the upstream compiler rejects injected paths in a
  `children` block — no service means no injections to resolve —
  verified in the pinned phero-driver, `child_ops.rs` conditions with
  `injections: &[]`); an op whose OWN-RECORD `when` conjunct names a
  non-initial state on a non-transition route can still pin 200 while
  the handler 403s — the pre-#663 own-record surface, unchanged by #663
  (the injected planner reasons only about injected conjuncts).

### The body-driven selector resolves from the CURRENT state (issue #831)

A body-driven op (the machine field moves through the Update DTO, no
`transition` binding, no op-name/capability trigger match) used to collect
the machine's edges MACHINE-WIDE and then ask whether the current state
offered exactly one legal target — so any state with two out-edges refused
a target that was unique FROM THAT STATE (`Pending -> Active` beside
`Pending -> Terminated` answered `409 "no unambiguous transition from the
current state (legal targets: Active, Terminated)"`, and the consumer's
`changeStatus` could not activate a Pending worker at all; the same class
hits every `Inactive → Active` reactivation codelist).

- **The kernel answers the real question**:
  `MachineRuntime::resolve_target(current, target) ->
  TargetResolution` (`codegraph-workflow`) restricts the edges to the
  CURRENT state FIRST, then matches the requested target. Three outcomes,
  each exhaustive: `Unique { event, guard }` (one distinct event reaches
  it — the conditional guard variants of that event collapse; the kernel's
  first-match order owns that choice), `NoTransition { legal }` (the
  state's OWN distinct targets, declaration order, empty at a terminal
  state), and `Ambiguous { edges }` (≥2 DISTINCT events to one target from
  the current state — the request named no trigger, so the refusal names
  the competing edges). `edges_from(current)` is the ONE derivation behind
  both the read model (`available_transitions`) and `resolve_target`, so
  the UI's offered set and the write plane's legality check cannot drift.
- **The rendered arm** (`ddd/service_ops/render/update.rs::
  push_whitelist_arm`) is a `match runtime.resolve_target(...)`; no
  candidate list is baked (`ServiceOpState.all` is a planner-only fact now
  and its content changes nothing in the handler). Wire messages: the
  `NoTransition` arm keeps the `…: no transition from the current state`
  contract plus ` (legal targets: …)` when the state offers any; the
  `Ambiguous` arm keeps the `no unambiguous transition from the current
  state` prefix and appends ` — competing edges: `event`[ (guarded by
  `guard`)], …`.
- **The named-transition arm is untouched** — it filters the op's DECLARED
  targets, which is the right universe for an op that names its edge (the
  consumer's `activate_worker`, `transition … .Activate`).
- **Fixtures/gates**: the payroll fixture machine gained the consumer's
  shape (`Cancelled` is a fan-in target from Draft and Calculating; `Draft`
  offers two targets; `Cancelled -> Draft` by two distinct events is a real
  ambiguity). In-crate KATs on the kernel (`resolve_target_*`,
  `edges_from_is_the_read_models_edge_set`) + the node-free
  `body_driven_selector_resolves_against_the_current_state` (the emitted
  `archive`/`declines` arms carry `resolve_target` and NO
  `let legal: Vec<&str> = [` / `match legal.as_slice()`), the
  re-blessed `handler_matrix.sha256` (exactly ONE permutation,
  `root_service_ops`, +6 lines), and the live `service_ops_hurl_gate`
  probe legs: Draft → `{pay_run_status: Calculating}` 200 (the pre-#831
  409), `{pay_run_status: Draft}` from Calculating 409 naming
  `Approved, Cancelled`, `{pay_run_status: Cancelled}` 200 (the fan-in
  target), and `{pay_run_status: Draft}` from Cancelled 409 naming
  `Reinstate`/`Reopen`.
- **Recorded**: the machine kernel does not EVALUATE guards on this arm
  (unchanged — the save/update plane checks edge existence; guards are the
  workflow engine's decision path), and the IFML action planner posts an
  empty body for a body-driven op (an idempotent 200), so the selector's
  live proof is the hurl contract/probe rather than a generated action
  spec.

### Aggregate child operations (issue #661)

Upstream proposal 004 (`Design.child_operations` + `ServiceOperation.
child_scope: ChildRef { feature, class, action }`) is now the executable
child plane — the cross-aggregate 501 seam retires FOR OPS THAT CARRY IT:

- **Ingest** (`ingest/ddd_ingest.rs::service_operation_node`, one
  conversion shared by service ops and child ops so the planes cannot
  drift): `DddDesignNode.child_operations` (the `children <Root>` block;
  `extend` is the deprecated upstream alias) + `DddServiceOperation.
  child_scope: DddChildRef`. Grafeo: `DddDesign.child_operations_json` (one
  serde blob, always `[]` for an extend-less design) — and
  **`GRAPH_FORMAT_VERSION` 9 → 10** (#668 took 8 → 9 first): a pre-#661 warm
  cache would serve NO child operations (the pre-#661 silent drop), so it
  cold-re-ingests. At that bump the artifact kit fixture was renamed
  `graph_document_v9.md` → `v10.md` (`format_version_too_new` stepped to the
  literal 11 there); that rename produced the fixture name that is CURRENT
  today — for the live constant and fixture see "Format bump discipline +
  doctor signal".
- **Lowering** (`ddd/service_ops/routes.rs::routes_for_entity`): a child op is
  declared on the ROOT's design but ACTS on the child, so `routes_for_entity
  (CHILD)` collects the ops whose `childScope.class` resolves to it and
  reuses the WS4 nested shape verbatim — the parent's `.nest(…)` mounts the
  child routes fn, the scoped `find_by_id_scoped(child_id, parent_id)` load
  IS the parent ownership contract, and `ExecutionKind::ChildOp { action,
  feature, child_class, read_back }` drives the CHILD's command plane:
  `add` → the child's create command (`create(item, parent_id, …)`, i.e.
  create-and-link; COLLECTION-level route `…/{parent}/{parent_id}/{child}/
  actions/{op}` because the element does not exist yet), `save` → the
  child's update command, `remove` → the child's delete command (item-level
  `…/{child_id}/actions/{op}` per the issue's route). Child ops are
  ungated upstream (no capability/veto binds them), so no authorize fn
  emits unless a `when` guard survives lowering.
- **Fail-closed seams (never a silent write)**: a child action whose child
  plane lacks the required op (`add`→create, `save`→update,
  `remove`→delete), a non-object parameter (a scalar cannot be bound; the
  child id rides the path), an `add` with a `when` guard (no record exists
  pre-add), and a `when` guard with no `read` plane all answer 501 naming
  the fix. A child op whose class resolves to no schema, or whose entity
  is NOT declared a nested child of that root (domains.toml `role = "child"`
  + `parent` + `parent_ref`) emits NO route and a WARN naming the modeling
  fix — never a top-level route that drops the parent anchor. A `protected`
  child op emits no route and no WARN of its own (issue #619: it warns only
  when an `.ifml` action binds it, through `ifml_dead_triggers`).
  Contained children (mox `contains` ⇒ value object, upstream Rule 6
  forbids a standalone repository) lower on the ROOT instead (issue #1109,
  below).
- **The retained cross-aggregate refusal** (an op WITHOUT `child_scope`
  whose delegation targets another class's repository) keeps its 501 and
  its improved message: it names `children <Root> { … => <feature>.<add|
  remove|save> }` (and `childScope`) as the construct that WOULD lower it,
  and keeps "Refusing to patch the parent row silently".
- **hurl** (`api/hurl_contract.rs::child_action_legs`): the child's actions
  contract gains, per action, the leg plus its FAILURE leg — `add` posts the
  entity's create body collection-level, captures `added_{snake}_id`, then a
  read-back `GET …/{added_id}` (200, `$.data.id` exists) and a bogus-key
  body pinning the create DTO's `deny_unknown_fields` 422; `save` posts the
  update body and pins an unknown id's 404; `remove` deletes the captured
  element (deferred LAST like every delete) and pins the same 404. The
  parent ownership failure is the zero-uuid-under-this-parent 404.
- **OpenAPI/POM**: the utoipa path nests (collection-level for `add`) and
  registers through the child's module; the IFML action plane bills
  `remove`/`save` as `Ok` legs and leaves `add` unbuilt (the POM action
  surface is item-addressed; a collection-add POM surface is a recorded
  follow-up).
- Gates: `cargo test -p codegraph --test service_ops_tests` (16: ingest
  scope mirror, nested routes/handlers/hurl, the fail-closed nesting
  variant, the improved seam) + `--test service_ops_compile_gate --
  --ignored` (native; the child action handlers compile against the child's
  DTOs) + `--test worker_wasm_compile_tests -- --ignored` (the same
  handlers on wasm32 in the cornucopia worker) + `--test
  service_ops_hurl_gate -- --ignored` (live: create → add 200 → read-back
  200 → save 200 → remove 200, the 422/404 failure legs, a hand-authored
  two-parent ownership probe, and a psql proof that A owns exactly the
  added line while B owns none) + `--test artifact_kit_tests`. Byte
  identity: a model with no `children` block emits exactly the pre-#661
  router/handler/actions contract (the canaries hold; every new template
  branch is `child_op`-gated).
- **Deferred**: contained-VO child ops (upstream Rule 6 — no standalone
  repository; `contains` children have no child plane), grandchild
  generalization beyond the already-emitted depth-2 route, the M:N
  junction write (`refers T[]` without a back-ref column lowers to a
  junction table; the action's link is the config child back-ref FK — a
  junction-only aggregate link is not written), and a modeled child op
  over a cross-domain child (since #692 a cross-domain PARENT is a named
  generation error). ~~A collection-add POM/action-spec leg~~ — **retired
  by #692** (see below).
- **Deferred**: delegation breadth beyond the lowered set
  (service-to-service, `search`); api_key capability enforcement
  (JWT-only policy gates); hurl 403 legs over JWT
  personas; register-class properties (issue Ask 4, upstream pherolang
  #83); ~~a collection-add POM/action-spec leg~~ — **retired by #692**.
  **Landed, no longer
  deferred** (the ledger drifted): the live `service_ops_hurl_gate`
  (WS1, state-aware contract + psql proofs), the IFML action-op e2e spec
  category + POM surface (WS6 via the #591 manifest), the doctor
  WARN for entity-unbound ops (WS5, `codegraph doctor --ddd-files`), and
  op-level `when` beyond machine-bearing modules (pherolang #114 lifted
  upstream; #663 pins the acceptance + the qualified form).
  #662 body plane — domain-op calls (`self.<op>`) + collection mutation
  (refused by name, mox-arena coupling), body-assigned machine state vs the
  designed transitions (`TODO(#662)`), `codegraph doctor --ddd-files` body
  parity (the run path + validation pass own it), class-typed action
  parameters, and the child-plane body leg in the live gate (unit-pinned);
  #660 — a live hurl leg over the binding fixture (the node-free contract
  pins + the copy-gate compile pin cover the emitted shape; the live gate
  keeps driving the unbound payroll fixture), `codegraph doctor
  --ddd-files` binding parity (needs the graph to bind an op to its
  entity), and the module ambiguity set's cross-file reach (see below).

### Child operations guard on the parent's state (issue #1107)

pherolang#528 lets a `children <Root>` operation carry the service op's
`capability` clause and a `when` guard that reads the aggregate root through
the `root` qualifier: `addLine(PayRunLineDraft line) => lines.add capability
RecordPayRunLines when (root.payRunStatus == Draft);`. Bare names stay the
child's own fields.

- **Capability**: rides the existing authorize fn (`op.capabilities`). When
  the guard reads the root, the authorize fn gates the capability only.
- **The guard** (`ddd/service_ops/root_guard.rs`, `RootGuard` on
  `ExecutionKind::ChildOp`): the handler locks the parent row on the
  request's unit of work (`SELECT 1 FROM "{domain}"."{table}" WHERE "id" =
  $1 FOR SHARE` — SeaORM `query_one_raw` on `unit.conn()`, awaited when the
  unit is lazy; cornucopia `TypedClient::query_typed_opt` with `Type::UUID`,
  the #964 rule), loads it through the parent's RLS-scoped `find_by_id`
  (both 404 for an unknown or foreign parent), then evaluates the whole
  condition over `root_record` (and `response`, the loaded child, on
  `save`/`remove`) and refuses with 403 before any write. On `add` it
  replaces the #692 parent load. The lock (`RowLock`, from the project)
  holds until the request commits, so a concurrent transition of the parent
  waits; `FOR SHARE` needs the session's UPDATE rights on the parent row
  (RLS UPDATE policies apply).
- **Lowering**: `when_lower::lower_when_scoped` with the root as a scope
  (`root` → `root_record`, the parent's fields and machine states). An `add`
  guard may read only the root (no child row yet); anything outside the
  closed subset is a named generation error, surfaced pre-tree by
  `check_service_op_guards`. Qualified enum literals
  (`PayRunStatus.Draft`) now lower when the member is a declared state.
  The parent's plain `find_by_id` is required (the #692 fail-closed rule).
- **hurl** (`child_action_legs`): the #663 three-verdict model over a fresh
  parent in its machine's initial state — Satisfied keeps the 2xx legs,
  Denied pins 403 (no element written), anything reading a child field or a
  non-machine root field is Unverifiable and omits the 2xx leg. The 404
  failure legs stay. A fixture proves one verdict per guard, so the allowed
  and refused legs come from guards naming different states.
- **IFML** (`ifml/route_generator/child_actions.rs`): a form whose action
  targets a child `add` (`on save -> action("AddLine")`) posts
  `{parent_base}/${viewParams.<parent param>}/{child}/actions/{op}` with the
  form's fields (the parent param is the view param named like the router's
  `{parent}_id`, else the view's id param; the parent from config `parent`,
  else the authored boundary), never a top-level child path or a root op,
  and refreshes the page on success (`await invalidateAll();`; under the
  remote plane, `RemoteCommandKind::ChildAdd` and a refresh of every query
  the page awaits). The action no longer renders an item-addressed button.
- **Gates**: `cargo test -p codegraph --test child_op_root_guard_tests`
  (lock → load → guard → write order on all three actions, the capability
  gate, the hurl verdicts, the IFML submit + refresh against the mounted
  route) + `service_ops_compile_gate -- --ignored
  generated_app_with_root_guarded_child_operations_compiles` (SeaORM, eager
  and lazy units) + `worker_wasm_compile_tests -- --ignored` (the fixture's
  `addLine`/`saveLine` carry a root guard: cornucopia, native + wasm32).
- **Live gate**: `service_ops_hurl_gate -- --ignored
  root_guarded_child_actions_serve_over_http` (the ops `live-b` shard,
  which runs the whole binary): the emitted contract with an API key, then a probe as
  JWT persona sessions (`test_framework::personas`, shared with the case MVP
  gate) — the member's `add` 403s on the capability, the Draft-guarded
  `add`/`save`/`relabel` land and `remove` 403s; the gate stamps the parent
  `Calculated` over psql, after which those three 403 and `remove` lands; a
  psql proof that no refused leg wrote a row. Teeth: a guard rendered always
  true fails both `remove` legs.
- **Recorded**: a root guard that reads an operation parameter
  (`line.quantity`) is a named refusal; IFML `save`/`remove` child actions on
  item rows.

### Child operations on a contained collection (issue #1109)

A `children <Root>` `add` over a CONTAINED collection (`contains Item[]
items`) used to compile and then emit nothing (the child pass skipped every
non-entity child, with no warning). It now lowers to ONE insert into the
root's own child table (`time.timecard_items`, never a standalone
`time.timecard_item`), so every read of the root sees the row.

- **One derivation** (`ddd/service_ops/contained.rs`): `contained_child_ops`
  (an array property of the root whose element is a non-entity schema,
  reached through the op's `childScope.feature`), `contained_adds` (the
  lowered `add`s, one per field) — read by the repository trait, both
  repository impls, the command plane and the route plane.
- **Route**: on the ROOT, item-addressed: `POST …/{root}/{root_id}/actions/
  {op}` (`ExecutionKind::ContainedAdd`, rendered by
  `render/child_op.rs::contained_add_block`). The capability rides the
  authorize fn (no record); a `root.` guard is the #1107 lock + load + check
  (a guard reading anything else is a named refusal — the row does not
  exist yet); otherwise the #692 load-or-404. The body is one validated
  `Create{Root}{Child}Request`; the answer is 201 with the reloaded root.
- **Writes**: `{Root}Repository::add_{field}_item(tx, parent_id, &item)` —
  SeaORM `repository_emitter/child.rs::emit_contained_add_fns`, cornucopia
  `cornucopia_repo_contained.rs` (the create's own `insert_{e}_{child}`
  query, grandchildren included) — and the command's
  `add_{field}_item[_in]`.
- **IFML**: a form whose action targets the contained `add` posts the root's
  route (`child_actions.rs::contained_add_binding`), the root id read from
  the view param named like the router's (`timecardId`), else the view's id.
- **Route gaps are named** (`contained::child_op_route_gaps`): the run-path
  `child_op_route` Warning and `doctor --ddd-files` (`doctor_child_ops.rs`,
  `WARN child operation — …`, the same text) name every non-protected child
  operation that gets no route: a contained `save`/`remove` (not lowered
  yet), a child that is neither an entity nor a contained collection, an
  unresolved class, and an entity child not declared nested.
- **Gates**: `cargo test -p codegraph --test contained_child_op_tests` (the
  emitted surface, the route-gap warning, the IFML submit, doctor parity) +
  `service_ops_compile_gate -- --ignored
  generated_app_with_contained_child_adds_compiles` (SeaORM, eager and lazy
  units) + `worker_wasm_compile_tests -- --ignored` (the fixture's
  `addAnnotation` over the contained `annotations`: cornucopia, native +
  wasm32) + the live `service_ops_hurl_gate -- --ignored
  contained_child_add_serves_over_http` (Open → 201 and the row reads back;
  Submitted → 403 and nothing written; a member without the capability →
  403). Teeth: a guard dropped from the block fails the Submitted leg.
- **Recorded**: `save`/`remove` by row id (child rows carry no id in their
  response DTO yet), and the POM action surface (body-less buttons) leaves
  the contained add unbuilt.

### A contained add moves the root's version (issue #1112)

A contained `add` changes the root, so a versioned root (the `.ddd`
`optimisticLocking` default) bumps its `lock_version` in the insert's
transaction, BEFORE the insert (`command_contained_add.tera`: the
repository's `bump_version`; no live root ⇒ `NotFound`). A `PUT` holding
the pre-add `ETag` is then refused 412 instead of replacing the list and
dropping the new row. The `updated_at` stamp moves with the bump (the
table's update trigger). The #1107 root guard locks the parent `FOR
UPDATE` for a versioned root (`render/child_op.rs::ParentLock`) — a `FOR
SHARE` followed by the bump's `UPDATE` deadlocks two concurrent adds — and
the 201 carries the new version as `ETag`
(`ExecutionKind::ContainedAdd.versioned`). Unversioned roots and entity
child ops keep `FOR SHARE` and no bump. Gate: `contained_child_op_tests ::
contained_add_inserts_one_row_into_the_roots_child_table` (lock order,
the bump before the insert, the ETag). Recorded: contained `save`/`remove`
must take the same bump when they land; no live leg yet drives the stale
`PUT` 412 or two concurrent adds.

### Caller guards and guard-aware actions (issue #1113)

- **`[service_ops."Service.op"]`** in domains.toml
  (`codegraph_config::ServiceOpGuardConfig`, `deny_unknown_fields`):
  `forbid_self = "subject.userId"` names the record's SUBJECT — a stored
  field of the bound record, or one scalar reference then a field of the
  record it names — and `unless_roles = ["owner"]` the org roles exempt
  from it. The `.ddd` grammar cannot name the caller yet, so the rule rides
  config (the `[functions]` precedent); `docs/proposals/
  008-caller-guards.md` is the upstream ask.
- **Rendering** (`ddd/service_ops/self_guard.rs`, `ServiceOpRoute.
  self_guard_block`, slotted after the authorize call in
  `api/handler/service_op.tera`): the caller's `user_id` equal to the
  subject's text form answers 403 naming the rule, before any write. A nil
  user (an agent key), an exempt role, an absent subject, and — under
  `api_key_mode = "bypass"` — every API-key session pass. A path through a
  reference reads `"{column}"::text` of the referenced row on the
  request's unit (SeaORM `query_one_raw`, cornucopia `TypedClient`), live
  predicate included, on both topologies.
- **Refusals** (`ValidationPass::check_service_op_guards`, `guard_refusals`):
  a key naming no service operation, a path that is not one or two
  identifiers, an unknown field, a many-valued subject, a hop over a
  non-reference, and an op with no record load are named pre-generation
  errors.
- **The UI hides actions its guard would refuse**
  (`ddd/service_ops/client_guard.rs`): an op-level `when` over the bound
  record's OWN fields lowers to TypeScript (`ServiceOpRoute.client_guard`,
  `__record__` placeholder; `===`/`!==`, numeric orderings, null checks,
  `&& || !`, bare and qualified machine states; codelists compare by wire
  value, which is their `Display`). The IFML route generator ANDs it into
  the action button's `{#if}` gate over the details record (`data.{item}`
  on the client plane, the component's awaited query under the remote
  plane). Anything the record cannot decide (an injected or root path,
  arithmetic, calls) leaves the button to the server. The action spec's
  403 leg for such an op asserts the button is gone and POSTs the route
  directly, expecting 403 (`ActionTest.client_guarded`).
- **Gates**: `service_ops_tests` (`a_caller_guard_*`,
  `no_caller_guard_keeps_the_route_unchanged`), the `self_guard` and
  `client_guard` KATs, `action_guard_ui_tests` (the gated button + the spec
  leg), and the `worker_wasm_compile_tests` fixture's `review` op (both
  guards, cornucopia, native + wasm32).
- **The UI hides an action from the record's subject**: a caller guard
  whose subject is a field of the bound record has a client copy,
  `callerMayAct(__record__?.<wire key>, [<unless_roles>])`
  (`ServiceOpRoute.client_caller_guard`, from `self_guard::SelfGuardPlan`),
  ANDed into the button's gate beside the `when` copy. The page imports it
  from `$lib/caller` (`ControlGateContext.caller_import`;
  `route_generator::CALLER_TS`, regenerated each run, emitted only when a
  page uses it). The integrated `(views)` layouts publish the user's id and
  organization role (`__USER_ID__`, `__USER_ORG_ROLE__`, from the session
  and its BaseJump account) when some page carries a caller guard, guarded
  views or not; standalone trees publish nothing, so the helper shows the
  action and the server decides. A subject behind a reference has no client
  copy (the page does not hold the referenced row).
- **Form components gate their action buttons too**: the guards apply over
  the form's loaded record (`data.{formData}`, or the remote query),
  prefixed with `record &&` because a form in create mode holds none.
- **Live legs** (`service_ops_hurl_gate -- --ignored
  contained_child_add_serves_over_http`, `CALLER_GUARD_PROBE`): the
  contained fixture's `reviewTimecard` carries `forbid_self =
  "approverUserId"`, `unless_roles = ["owner"]`; as JWT personas the member
  on a timecard about themselves answers 403 naming the rule, the owner on
  their own 200, the member on the owner's 200. The generated hurl contract
  still carries no self-guard legs (its requests ride an API key, which has
  no user).
- **Gates (UI)**: `action_guard_ui_tests` (the caller-gated button and
  helper, the form component's gated buttons, the no-guard twin) +
  `route_generator::tests::hydration_layouts_are_integrated_only` +
  `self_guard::tests::the_client_copy_reads_the_records_own_field_with_the_exempt_roles`.

### Separation of duties per person and record (issue #968)

`never_both` in a `.actor` policy is decided per ROLE at generation time, and
pherolang refuses one actor holding both sides. A pair moved to
`domains.toml` is decided per PERSON at run time, and an organization may
switch it off:

```toml
[rbac.separation_of_duties]
pay_run_approval = { pair = ["PreparePayRun", "ApprovePayRun"], default = "enforced", tenant_configurable = true }
```

- **Migrating a pair**: delete its `never_both` from the `.actor` file and
  add the rule. One role may then hold both capabilities.
  `separation_of_duties::role_level_groups` takes a configured pair out of
  every role-level check (service-op arms, the static case forbids), and
  doctor's `separationOfDuty` analytic skips it (`analyze_sweeps_with`), so a
  pair declared in two merged policies is covered too.
- **The gate** (`ddd/service_ops/separation.rs`, `ServiceOpRoute.separation`):
  one `SELECT platform.separation_of_duties_gate(…)` on the request's own
  unit, last in the prelude (after authorize and the caller guard), so `_exec`
  and the #1115 `_in` forms both run it. The function takes a per-record
  advisory lock, refuses (403 naming the rule and both capabilities) whoever
  performed the other side, else inserts the ledger row. A failed or 409
  operation rolls its row back.
  - **The record**: the operation's own; the aggregate ROOT for a child
    operation; the new row for a create-shaped op (recorded after the insert).
  - Reads (`findById`, projections, checked SQL, evaluations) and 501 seams
    perform no duty. CRUD writes are not duties either.
  - **The principal** is the user; an API key is the user who created it, else
    its own. Under `api_key_mode = "bypass"` keys are recorded but not refused.
- **SQL**: `027000_separation_of_duties.sql` (both topologies, only with a
  rule): the ledger, the per-organization setting, and the log of setting
  changes. `app_user` has SELECT policies only; writes go through the
  `SECURITY DEFINER` functions. Records older than the migration have no
  ledger rows, so their second step is not refused.
- **The opt-out**: `GET /api/{v}/separation-of-duties`, `PUT
  …/{rule} {"enforced": false}` (`api/separation_of_duties_routes.tera`,
  included by the monolith and gateway auth routes). Admits
  `authz::admin_roles`, or a key scope `platform.separation_of_duties.*`. A
  rule without `tenant_configurable` answers 403.
- **Refusals**: `separation_refusals` (check `separation_of_duties`): a side no
  writing routed operation carries, two sides that never share a record, an
  operation holding both, a composite holding one.
  `separation_of_duties::project_refusals`: SQLite, or `tenant_configurable`
  without the auth routes.
- **hurl**: `07_separation_of_duties.hurl` (the settings), and, under `agent` /
  `per_key`, the actions contract's three legs: same key 403, a second minted
  key 200, and the same key 200 on a fresh record with the rule off
  (`api/hurl_contract/separation.rs`).
- **Cases**: the pair keeps its per-instance Cedar forbids
  (`CaseCedarPlan::instance_partners`). They do NOT read the organization's
  opt-out: an opted-out user is still refused inside one case instance.
- **Gates**: `cargo test -p codegraph --test separation_of_duties_tests`, and
  `-- --ignored` (ops `live-b`, `just ops-separation-of-duties`: both
  transaction shapes, the emitted contracts, two JWT users, the change log, and
  simultaneous duties); the worker fixture carries a rule
  (`worker_wasm_compile_tests -- --ignored`).
- **Recorded**: a settings page in the generated UI, hiding the action button
  from the refused user, and a `.actor` spelling.

### Hand-written operation bodies (issue #1115)

A service operation whose logic is code, not a `.ddd` statement body (a pay
run calculation), runs INSIDE the generated route, so it needs no credential
of its own: the request already carries the tenant, the caller and the RLS
session. The `.ddd` grammar cannot spell it yet, so it rides
`[service_ops."Service.op"] implemented = "manual"` in domains.toml
(`codegraph_config::ServiceOpImplementation`, strict: any other value is a
parse error).

- **Route** (`ExecutionKind::Manual`, `service_ops/self_guard.rs::
  manual_execution`, rendered by `render/basic.rs::manual_block`): the
  generated route keeps everything but the body — item-addressed `POST
  …/{id}/actions/{op}`, the record load (scoped for a nested child), the
  authorize fn, the caller guard, one unit of work. The body calls
  `crate::domain::{domain}::{module}::manual_ops::{op_snake}(&context,
  response, body)` and answers `{ data: <returned aggregate> }`. The manual
  flag wins over every other classification (create shape, projection,
  checked SQL, decision evaluation).
- **The context** (`api/handler/manual_ops.rs::CONTEXT_BLOCK`, emitted into
  the handler module): `ManualOpContext { unit, state, api_key_info,
  headers, correlation_id }`. `unit` is the request's `crate::uow::Tx`; the
  body calls the generated handlers' `*_in(context.unit, …)` twins, so every
  read and write joins the one transaction. `unit_of_work::thread_unit`
  treats the `ManualOpContext {` marker as a write: `Ok` commits, `Err`
  (an `AppError`, a 4xx for a business refusal) rolls back.
- **The body file**: `src/domain/{domain}/{module}/manual_ops.rs` in the
  monolith or the domain's worker crate (the handler generator is
  worker-routed, so both topologies are one rule). Write-once stub (one
  501-answering function per manual op) unless `[manual_ops] dir = "<dir>"`
  (relative to domains.toml) names a committed `{dir}/{domain}/{module}.rs`,
  copied verbatim every run (a missing file is a config error naming the
  signatures it must define). The context type stays emitted while a body
  file exists, so a body whose operations moved back to generated lowerings
  keeps compiling.
- **Refusals** (`guard_refusals`, check `service_op_guard`): a manual op
  that is `protected`, binds no entity, or whose entity exposes no `read`;
  `invokes` on a manual op is the existing #671 "non-update" refusal.
- **Contracts**: the hurl actions contract pins only the record load's 404
  (zero uuid) — the body's outcome is the consumer's; the IFML action
  planner leaves the action unbuilt; the events producer treats it as
  non-publishing (`hand-written`).
- **Gates**: `cargo test -p codegraph --test manual_service_op_tests`
  (node-free: call order unit → load → gate → body, commit on `Ok`, the
  stub, write-once, the committed copy, the nested child, the 404 leg, the
  refusals) + the `api::handler::manual_ops` KATs +
  `service_ops_compile_gate -- --ignored
  generated_app_with_manual_operation_bodies_compiles` (SeaORM: a committed
  body writing through `update_in` on the unit) + `worker_wasm_compile_tests
  -- --ignored` (the fixture's `calculate`, cornucopia, native + wasm32).
- **Read models (item 2)**: every DD10 checked-SQL operation of a
  repository already has a query-handler pair `{op}` / `{op}_in(tx, ..)`;
  a `dto Row[]` return gives `Vec<Row>`. The body calls
  `context.state.{d}_{m}_queries.{op}_in(context.unit, ..)`, so the read
  joins the request's transaction and RLS session. The statement may read
  another domain's tables (one database), named `schema.table` (see the
  DD10 section). Under workers, declare the read model on a repository of
  the worker's own domain: its query slot is the only one in that AppState.
  Checked SQL is cornucopia-only (SeaORM refuses it by name).
- **Decision services (item 3)**: a manual op's `invokes` is a
  declaration, not a lowering (`route_decision_calls` returns nothing for
  `ExecutionKind::Manual`). `ddd/decisions_typed.rs` appends a `services`
  module to the domain's `decisions.rs` with one typed function per invoked
  service:
  `crate::domain::{d}::decisions::services::{service}(&{Service}Input) ->
  Result<{Service}Output, DecisionError>`.
  - Fields follow the DMN names (snake_case, `serde(rename)`), typed
    through `phero_type_to_rust`.
  - A compound decision gets a `{Service}{Decision}` struct.
  - A type it cannot name is `serde_json::Value`.
  - `Decimal` travels as a JSON number (the generated crates serialize it as
    a string, which FEEL would not read as a number).
  - The function runs the module's own `evaluate` (the one dsntk
    evaluator). A null output is `DecisionError::NoRuleMatched`. Nothing is
    persisted.
  - The write-once stub lists the invoked functions. An unresolvable
    `invokes` on a manual op is a named `service_op_guard` refusal.
  - Trees without manual decision ops are byte-identical.
- **Gates (items 2–3)**:
  - `ddd_decision_chain_tests ::
    a_manual_operation_calls_its_decision_services_in_process`.
  - `service_ops_compile_gate -- --ignored
    generated_app_with_design_decisions_compiles_and_evaluates`: the
    committed `tests/fixtures/manual_decisions` body chains two typed
    services, and the example evaluates them through the real engine.
  - `worker_wasm_compile_tests -- --ignored`: the worker body calls
    `labels_for_in` and `note_for_name`, native + wasm32.
  - `manual_read_model_runtime_tests -- --ignored` (ops `runtime` shard,
    `just ops-manual-read-model`): a payroll read model over `core.rate`,
    executed as `app_user`, returns every row in order, and another org
    sees none of them.
- **One transaction, whatever the flags**: under `db_statement_functions`
  the exec fn calls `unit.begin_now()` before its first statement
  (`ExecutionKind::Manual.begin_unit`). A write on an unbegun unit would run
  alone on the fresh source and survive a later `Err`.
- **The declared transition runs first**: `calculate => Repo.save transition
  X.Calculate` on a manual op moves the record before the body
  (`render/update.rs::transition_before_body`: the kernel probe, 409 when
  illegal, the design invariants, the write), and the body receives the moved
  record. Only the authored binding counts; the name and capability
  heuristics never apply to a manual op.
- **`service_op_{op}_in(unit, state, api_key_info, headers, <path ids>,
  body) -> Result<{E}Response, AppError>`**: a generated operation on the
  body's unit. It runs the route's own steps (load or gather, gates,
  decisions, transition, invariants, write) and commits nothing. Emitted only
  in a domain holding a manual op (`domain_has_manual_op`), for operations
  answering their record: update, statement body, create, read, child
  `add`/`save`, manual. Not for deletes (call `delete_in`), projections,
  checked SQL, evaluations, composites, or a body that returns another value.
  `render/record.rs` derives it from the SAME rendered arm by replacing each
  data envelope with `Ok(record)`; an answer it does not recognise has no
  `_in` form. The load/gate prelude is one template
  (`api/handler/service_op_prelude.tera`).
- **Bulk writes (item 4)**: `{E}CommandHandler::create_all_in(unit, items,
  [parent_id,] source)` (`ddd/command_create_all.tera`, same gating) creates
  N records or none and returns them in order. With statement functions on it
  is one `cg_bulk_create_{e}` call on the unit's own transaction (never the
  fresh source), with an item's database error classified by SQLSTATE.
  Otherwise, and for an entity with hooks or a case start, it loops
  `create_in`. Both paths name the refused item. The run's contained lists go in one write through
  `update_returning_in`, or a generated op's `_in` form.
- **Generated ops on many records**: `service_ops_{op}_in(unit, state,
  api_key_info, headers, items: Vec<(Uuid, Option<Value>)>)`
  (`api/handler/service_ops_in.tera`, `db/statement_fns_batch.rs`) answers
  one `Result` per record, in order: one statement loads them all
  (`cg_gathers_{e}_{op}`, or `cg_gets_{e}` without read models), each is
  decided by the single op's own prelude and arm (`service_ops_{op}_decide`),
  one statement writes them all (`cg_bulk_update_{e}`, a subtransaction per
  item). The SQL calls the single op's functions per id, so there is no second
  body. A refused record leaves the others written: the caller decides whether
  the unit goes on. Every record is read before any is written, so an op whose
  answer depends on another record of the same call needs the single form, and
  an id named twice is refused. Emitted with statement functions on cornucopia,
  for the update ops of an entity with a decision op, in a domain that holds a
  hand-written body (`runs_on_many`). The statement-count gate pins 2 records
  and 10 at the same cost (`decide-2`, `decide-10`).
- **Decision engines are kept**: `decisions::evaluate` builds a model's engine
  once per thread. The memory of a dropped `DecisionEngine` is not freed
  (measured: 50 builds of three models kept 13, 17 and 39 MB; 20,000
  evaluations kept 0.5 MB), so an engine per question ended the worker.
- **Stable for bodies**: `decisions::{evaluate, export, MODEL_KEYS}` and
  `decisions::services`. A rename is a breaking change.
- **Background runs (item 5)**: `run = "background"` with `on_failure = {
  transition = "Fail", reason = "failureReason" }`
  (`service_ops/background.rs`).
  - The request runs the gates, applies the transition and inserts a
    `platform.operation_job` row (`migrations/026000_operation_jobs.sql`), all
    in one transaction, and answers 202 with the moved record and `job_id`.
    The row holds the request's session.
  - `src/operation_jobs.rs` (`scaffold/operation_jobs.tera` +
    `operation_jobs/transport.tera`, monolith and each domain worker) claims a job (16 minute lease), checks that the principal
    still holds that session (key active; membership AND role unchanged), then
    runs the body through `{fn}_job` on a unit installing exactly that
    session. The request's gates do not run again. The run locks its job
    row for the whole transaction and writes the success mark in it; a claim
    skips a locked row. So two runs never overlap (they would deadlock on the
    record), and a redelivered job commits once.
  - A 4xx is final; anything else is tried 3 times (10 s, then 60 s). A run
    that cannot finish goes through `{fn}_failed`: the failure transition and
    the reason (an internal error only by its code). It uses the recorded
    session, or the job's organization with no principal when that session
    was revoked. That fallback never runs the body.
  - Transport: a Cloudflare Queue `{app}-{domain}-operations` (binding
    `OPERATION_QUEUE`, one message per batch, `[limits] cpu_ms = 300000`)
    carries the job id. The every-minute cron re-sends due jobs, so an
    environment with `crons = false` is refused. Natively a tokio loop polls
    (`OPERATION_JOB_POLL_SECS`, default 5) and an enqueue wakes it.
  - Refused by name: no `implemented = "manual"`, no declared transition, no
    `on_failure`, a failure transition that does not leave the entered state,
    a reason that is not a writable optional `String`, a nested child entity,
    a SQLite target.
- **Status of a background run**: `GET /api/{v}/{domain}/operations/{job_id}`
  answers `status` (`pending`, `running`, `succeeded`, `failed`,
  `cancelled`), `cancel_requested_at`, `error`,
  `record_url` and the timestamps.
  - The starting 202 sends it as `Location` and `meta.status_url`, with
    `Retry-After`.
  - It is per domain because a worker serves only its own domain. The route file
    is `src/api/{domain}/operations.rs` (`api/operations.tera`); the read is
    `operation_jobs::status`.
  - The organization's row-level security applies. Within it, the session that
    started the run may read it, and so may one that can read the record.
  - An entity mounted at `/operations` in such a domain is a named refusal.
  - A workflow transition's 202 sends `Location` too: the record's `/workflow`.
    It has no `Retry-After`, because people decide.
  - Both CORS layers expose `Location`, `Retry-After` and `ETag`.
- **`src/jobs.rs` holds the rules every durable job shares**
  (`scaffold/jobs.tera`, both topologies): `RetryPolicy` (runs, delays), what a
  claim does with a job whose run died (`step`), and the `poll` loop. Background
  operations, case tasks and webhook deliveries each declare a `RETRY`.
  - `Replay::Safe` only where a repeat is harmless: the work commits with its
    success mark, or the receiver can tell a repeat. A case task's operation
    commits on its own, so it is `Replay::Never` and faults `OutcomeLost`.
  - The tables and claim SQL stay separate: they are applied migrations, and
    their leases differ.
- **Webhook retries** (`webhook/delivery_rules.tera`, both dispatchers): five
  tries, waiting 1, 6 and 36 minutes and 3.6 hours in between (plus jitter on
  the monolith). `POST …/deliveries/{id}/retry` starts over with all of them.
  - A last try due for over a day is never sent: before this rule the
    dispatchers stopped one try early, and those rows are still there.
- **`AuthInfo::may_administer(area, name, action)`** (`scaffold/admin_access.tera`,
  in both middlewares) is the one check for administrative routes. Do not test
  roles or `platform.*` scopes in a handler.
- **Cancelling a background run**: `POST …/operations/{job_id}/cancel`
  (`operation_jobs/cancel.tera`).
  - A waiting job is cancelled at once (200). A running one answers 202: the
    run asks `platform.operation_cancel_requested` before it commits, and rolls
    back. The body is not interrupted, so it still runs to its end. A job that
    succeeded or failed is 409; repeating a cancel is 200.
  - The session that started the run may cancel it, and so may an
    administrator (`AuthInfo::may_administer`: role, or `platform.operations.cancel`).
    Another session that can read it gets 403.
  - The record takes the `on_failure` transition, with "The operation was
    cancelled" as the reason. There is no separate `on_cancel`.
  - The request is a row in `platform.operation_cancellation`, not a column of
    the job: a run holds its job row locked until it ends. Do not add a foreign
    key to it; that check waits for the same lock.
- **Finished-run webhooks**: subscribe with `event_entity =
  "background_operation"`. `event_type` is `operation_succeeded`,
  `operation_failed` or `operation_cancelled`.
  - A trigger on the job row queues the event on `events_{domain}` in the
    transaction that finishes the job, only when a webhook subscribes to it. The
    normal webhook dispatcher signs and sends it. `payload` (`data` under
    CloudEvents) is the operation as the status route gives it, without
    `record_url`. The job's input is never sent.
  - On Workers the domain needs `webhooks = true`, like for record events.
- Both came after `026000_operation_jobs.sql` had been applied, so they ride
  `028000_operation_events.sql`.
- **Finished work is cleaned up** (issue #1145), per domain, in
  `[domains.<domain>.retention]` (`codegraph_config::RetentionConfig`). Ages are
  days since the work finished, or `"never"`:
  - `clear_input_after_days` (7): an operation's request body; a delivered
    webhook's payload and response.
  - `delete_after_days` (30): succeeded and cancelled operations, delivered
    webhooks.
  - `delete_failed_after_days` (90): failed operations, webhooks that were given
    up. A failed webhook keeps its payload until then, because Retry needs it.
  - The ages are compiled into `src/jobs.rs` (`RETENTION`): every domain on the
    monolith, a worker's own domain on Workers. Clean-ups run once a minute
    (native loop or cron), 1000 rows a statement.
  - Operations go through `platform.clean_up_operation_jobs`
    (`029000_operation_retention.sql`; `app_user` has no `DELETE` there), webhooks
    through the statements in `webhook/delivery_rules.tera`
    (`0020_webhook_retention.sql` holds their indexes). With
    `event_idempotency`, `event_consumption` rows go after a fixed 30 days.
  - A deleted operation's status answers 404; the route's API document says how
    long it is kept.
  - Never clean up `separation_of_duties_ledger`: that would let someone perform
    both sides of a pair. `case_task_dispatch` and `case_audit` still live as
    long as their case instance.
- **Gates (items 4–5)**: `manual_service_op_tests` (node-free: every pin and
  refusal above) + `service_ops_compile_gate -- --ignored
  generated_app_with_manual_operation_bodies_compiles` (SeaORM, both flag
  settings) + `statement_count_runtime_tests -- --ignored`, whose four legs
  (both providers, both flag settings) drive the bodies in
  `tests/fixtures/manual_op_gate` over HTTP and Postgres: rollback after a
  write, a failing bulk item, two organizations' jobs at once, a lease
  that ran out under a live run, a refusal, three crashes, an interrupted
  run, a revoked key, a changed role, a cancelled waiting and running job, one
  event per finished job, the clean-up of old jobs. The function legs write 2 or 10 records in the same number of
  statements. The worker legs also check the crate for wasm32.
- **Not covered**: a hosted Cloudflare Queue (the consumer branch is only
  compile-checked). **Deferred**: background ops on nested child entities,
  a Workflow transport, `.ddd` syntax for these settings.

### The collection add loads the parent first (issue #692)

The #661 collection-level `add` called the child's create command directly
with NO parent check — a bogus or foreign-org `parent_id` reached the FK
and Postgres `23503` surfaced as a 500 (the domain error classifier maps
only scope/role/RLS markers). The `add` now proves the parent row exists
BEFORE the create, and the IFML/hurl planes gained the collection-add
legs:

- **Handler** (`templates/api/handler.tera`'s `add` sub-arm): a parent
  load-or-404 BEFORE `_commands.create` —
  `state.{domain}_{parent_module}_queries.find_by_id(parent_id,
  [auditable false], api_key_info.…)` → `from_domain_error` →
  `AppError::not_found(format!("{Parent} {parent_id} not found"))`, the
  `record_load` block's whitespace/shape. The query plane is RLS-scoped,
  so a cross-tenant parent answers None → 404 (the repo convention: 404
  never 403 for cross-tenant); a genuine FK failure after the check stays
  a 500.
- **Route planning** (`ddd/service_ops/routes.rs::child_parent_load`):
  the parent-load facts (parent module, auditable arity, entity name)
  ride `ExecutionKind::ChildOp.parent_load` (`ChildParentLoad`), resolved
  with the EXACT rule the query plane uses to emit `find_by_id`
  (`resolve_entity_operations` — design-surface override included — plus
  the `has_create or (has_read and not parent_ref)` mirror of query.tera's
  `uses_find_by_id`, the parent_ref from the canonical
  `resolve_parent_fk_column_same_domain`). **Fail closed**: a parent
  whose resolved op set exposes no plain by-id load, and a cross-domain
  parent (child ops are same-domain by construction — the #663 posture),
  are NAMED generation errors at route planning — never a handler that
  references a method the query plane does not carry. Seamed adds render
  the 501 arm and pay no parent resolution. The refusals also ride the
  pre-generation pass: `child_parent_load_refusals` (validation.rs) →
  `ValidationPass::check_child_add_parent_load` (check name
  `child_op_parent_load`, Error severity).
- **hurl** (`api/hurl_contract.rs`): the add contract gains the
  bogus-parent 404 failure leg — the same collection URL with the
  ZERO-UUID PARENT segment (`OpLeg.full_url` used verbatim, the new
  `zero_uuid_parent_base` replaces every non-`base_url` capture in
  `item_url_base`), the child's create body, `expect 404`. A leg that
  500s (the FK surfacing) or 200s (a missing parent check) fails the
  contract.
- **IFML action plane**: `ActionActKind::NotFound` (404) joins
  Ok/Conflict/Forbidden/NotImplemented; `plan_action_legs`' `ChildOp add`
  arm now returns the sound `[200, 404]` pair (the TODO(#661) empty-vec
  gap retired); `build_collection_add` builds the
  `ActionCollectionAdd` payload (PARENT fixture from `with_required_
  entries` + `add_required_refs` on the config parent, the child's typed
  create body dep-wired under the `add` prefix, the collection route
  from the SAME segments the API plane mounts); the POM gains
  `async add{Child}(payload, parentId)` (`PomAction::collection` —
  `page.request.post` to the collection route, returning
  `{ ok, status, id }`; the `apiUrl` import is payload-gated) BESIDE the
  unchanged item-addressed button methods; `render_action_spec` renders
  the collection-add test (seed the parent → POST add under the seeded
  parent, 200 + created id → bogus-parent POST, 404) with zero raw
  testids. The build_action_spec gate keys on the built payload — a
  child-bound component's zeroed CRUD api (`resolve_entity_api` zeroes
  `role = "child"` surfaces) no longer hides aggregate ops; models
  without child ops keep byte-identical output (routes are empty and the
  loop continues either way).
- **Gates**: `cargo test -p codegraph --test service_ops_tests` (29: the
  parent-load-before-create pin, the fail-closed pin over a parent design
  narrowed to `findAll`, the bogus-parent hurl leg pins beside the
  existing add-leg pins) + `cargo test -p codegraph-generate --lib --
  ddd::service_ops` + the in-crate collection-add POM/leg pins
  (`collection_add_plans_ok_then_not_found_legs`,
  `collection_add_renders_a_pom_method_posting_the_collection_route`,
  `collection_add_spec_drives_the_pom_method_with_the_parent_fixture`) +
  `--test worker_wasm_compile_tests -- --ignored` (the same-domain parent
  load compiles in the cornucopia worker, native + wasm32) + the live
  `service_ops_hurl_gate` (the `CHILD_OWNERSHIP_PROBE` bogus-parent 404
  leg + `assert_child_emitted_surface`'s emitted-contract pin).
  Byte-identity: everything is gated on a declared child op — the
  ux/forms canaries hold without re-bless.
- **Deferred**: a depth-2 `add` whose parent exposes only the SCOPED
  read (no `create`) refuses named — the grandparent-addressed scoped
  load is a recorded follow-up.

### The authored transition binding is the selector (issue #660)

A `save` delegation may declare `name => Repository.save transition
<Trigger>` (or `transition <EnumType>.<Trigger>`; upstream pherolang#176).
That binding is now the **PRIMARY** selector for the operation's machine
transition — the heuristics the plane shipped with infer the same thing from
the op's name and are demoted to a **no-binding fallback**:

- **Resolution** (`ddd/service_ops/transitions.rs::resolved_transitions` →
  `resolve_transition_binding`): the trigger must be one the machine bound to
  the entity declares — an explicit `via` name **or** a bare arrow's derived
  lowerCamel target (`-> Posted` ⇒ `posted`); the optional qualifier is the
  machine's **enum TYPE** name (`PayRunStatus.Reverse`, never the field) and
  must match the bound machine. The resolved `(from, to)` pair(s) become
  `ServiceOpState.op` exactly — no heuristic arm runs alongside, so an op
  named nothing like its trigger (or named like a *different* trigger) still
  applies the declared edge.
- **Hard errors, never a silent fallback**: an unknown trigger (the error
  lists the declared vocabulary), an explicit+derived ambiguity, an
  unqualified binding in a module with more than one machine-bearing design,
  a qualifier naming another machine, and a binding on an entity with no
  machine are `Error`-severity `service_op_transition_binding` findings from
  `ValidationPass::check_transition_bindings`
  (`service_ops::transition_binding_errors`) BEFORE any tree is written —
  the DD9 `query_refusals` / #662 `check_service_op_bodies` posture. The
  ambiguity set is the bound entity's module inside its own
  `DddModelGraph` (one model = one design file); upstream already rejects an
  unqualified binding there, so this covers the stale/hand-built-artifact
  class.
- **The fallback that survives, and why**: the binding is PER OP, so a model
  can bind `approve` and leave `escalate` unbound (the gate fixture does
  exactly that) — every unbound machine-touching op still needs the #590
  heuristics. All three stay: (1) op-name → trigger (exact, then
  entity-suffix-stripped — consumer ops are still spelled `submitPayRun`),
  (2) the op-level `when` source states (the `approve => save when
  (escalation == none)` shape), (3) the capability-sharing `protected`-op
  arm (`preparePayRun` → `calculate`). They now report **one WARN per op**
  (`transition_binding_warnings`, same check name) naming the binding the op
  lacks, so an inference is visible in the run log instead of silently
  re-selecting after a rename. Nothing became unreachable; nothing was
  deleted.
- **hurl contracts** need no change: `state_aware_legs` simulates off
  `ExecutionKind::transition_state()`, so the authored pairs drive the
  declaration-order 200s, the guaranteed wrong-state 409 replay and the 501
  seams identically (`templates/hurl/actions.tera` untouched).
- **Fixtures**: `tests/service_ops_fixture.rs` gains the mox-first
  `RELEASE_*` fixture — TWO machine-bearing designs in ONE module (the
  qualifier-forcing shape) with three bound ops (`prepareRelease`,
  `finalize`, `prepareReview`) whose names resemble no trigger, plus an
  unbound read tap and an unbound `findAll` seam tap. PAYROLL_DDD stays **unbound** so the fallback and its WARNs
  stay pinned. `tests/fixtures/ifml_gate/refunds.ddd`'s `approve` gains
  `transition Escalate` (resolved pair unchanged: none → escalated), so the
  nightly gate exercises the primary path.
- **Format bump**: `GRAPH_FORMAT_VERSION` 7 → 8 at that bump (the artifact
  kit fixture was renamed `graph_document_v7.md` → `v8.md` then; it is
  `graph_document_v12.md` now, and the `format_version_too_new` case pins a
  LITERAL next version that every bump must move by hand — see "Format bump
  discipline + doctor signal" for the current constant) — the binding
  rides the serde-serialized `operations_json` blob, so a warm cache would
  read it as `None` and silently serve the heuristics.
- **Gates**: `cargo test -p codegraph --test service_ops_tests` (13: mirror,
  routes/handlers, the hurl state stream + replay, the per-op WARN, the hard
  error) + `cargo test -p codegraph-generate --lib -- ddd::service_ops` (35,
  the resolver KATs incl. both multi-machine errors) +
  `artifact_kit_tests` (2) + `ddd_ingest_tests` (7) + the standing
  `service_ops_compile_gate` (2 ignored, the #551 pin) +
  `service_ops_hurl_gate` (ignored, live; both live tests **delete their
  generated source tree** before regenerating — the app-side cargo cache
  lives in a separate `target/`, and a leftover numbered `_actions.hurl`
  from an older generation is still discovered by its suffix and hurl'd
  against a newer app, which read as a missing-required-field regression
  on a clean master, #687) +
  `cargo test -p codegraph --test pherolang_fixture_sweep` (the `.ddd`
  fixtures still compile under the pin).


## Events DSL as generator input (issues #454, #455)

pherolang `.evt` event contracts compile — against their imported `.mox`
domains — into the events plane: typed payload contracts, per-channel
publishers, per-subscription consumers, and the transport bindings behind
them. `codegraph run --mox-files model.mox --evt-files events.evt --config
domains.toml --output out/` ingests the contracts (driver **Pass evt**, after
the ddd pass, part of the graph-cache inputs group) and the events
generators become model-driven; `--evt-files` also rides `codegraph doctor`
(`check_evt_files`).

- **Pipeline**: `ingest_evt_files`
  (`crates/codegraph/src/ingest/evt_ingest.rs`) reads each contract file,
  collects its transitively imported `.mox` domains (the shared
  `phero_imports` plumbing; imports resolve relative to the `.evt` file,
  `import schema`/`import sigil` content included), compiles with
  `phero_driver::compile_evt_str`, and hard-errors on any error-severity
  diagnostic (`Error::EvtModel`, the `Error::DddModel` precedent — a broken
  contract never half-ingests). Payload field types resolve against the
  ingested schema titles: exact → title + `type_suffix` → warn + count on
  miss; primitives resolve silently (never a warning, never counted).
- **Semantic IR (#455)**: `codegraph-generate/src/events/model.rs` —
  `EventArchitecture::from_graph` builds `events` (payload fields mapped to
  Rust: pherolang primitives, resolved schemas' `rust_type_name`,
  `serde_json::Value` on a miss) / `channels` / `domain_channels` /
  `subscriptions`. `PublicationSource::{Application, Database(Trigger)}`
  folds the CRUD-diff per-table trigger plane in as the implicit
  per-domain channels — a provenance-only rewire
  (`enumerate_event_trigger_tables` shares the ONE DDL-context
  enumeration with `DdlGenerator`; `domain_event_trigger.tera` output
  unchanged). `Transport::{Pgmq, Unbound}` + `capabilities()` —
  capabilities, not technologies: channels bind pgmq only on a
  `has_plpgsql()` target; sqlite runs leave them unbound (warned once per
  channel) and skip the persisted surface.
  `DeliveryPolicy::at_least_once_default()` = today's dispatch constants
  (5 retries / 10s exponential-backoff base / 30s visibility timeout).
  Queue naming is `events_{channel}` (codegraph convention); a channel
  named like a domain COLLAPSES into the domain queue — the domain
  migration band owns its creation, warned once.
- **Emission**: the presence-gated global `evt_events` generator →
  `src/events/{mod,contracts,emit,consumers}.rs` (one payload struct +
  `{EVENT}_VERSION` const per declared event; one event enum +
  `publish_{channel}` per pgmq-bound channel; one handler trait +
  dispatcher per subscription plus the process-wide registry). The Native
  superset envelope carries 11 keys (`event`, `version`, `channel`,
  `payload`, `event_type`, `domain`, `entity_table`, `entity_id`,
  `tenant_id`, `occurred_at`, `correlation_id`) with `event_type` = the
  declared event name so `find_webhook_subscriptions` matching is
  unchanged. The webhook drain dispatches through the registry
  (`dispatch_registered(&self.db, &message) == 0` delete condition),
  `webhook_api.rs` gains vocabulary validation (declared events ∪
  created/updated/deleted), and the scaffold's graph-driven `has_events`
  gates `pub mod events;` + the gated `anyhow` in lib.rs/Cargo.toml.
- **Consumer-owned handlers survive regeneration (P1)**: a top-level
  `[events] handlers = "consumer_handlers.rs"` in domains.toml (path
  relative to the config file) points the generator at a COMMITTED
  consumer source. The generator copies it verbatim to
  `src/event_handlers/handlers.rs` on every run, so a clean
  clone/regenerate keeps the implementation. The regenerated
  `src/event_handlers/mod.rs` still references every current consumer
  (`register_all`), so a new subscription fails to compile until the
  committed file implements it — the trait-list check. Absent the
  config ⇒ the historical write-once scaffold (byte-identical).
  Gate: `evt_pipeline_tests::committed_event_handlers_source_is_copied_verbatim`.
- **Gates**: `cargo test -p codegraph --test evt_golden_tests` (the
  committed pherolang `orders.{mox,evt,evt.json}` conformance fixture
  byte-compared in-process — the CLI-gates treatment, node-free),
  `--test evt_ingest_tests` (conversion/resolution/hard-error semantics +
  the inputs group), and `--test evt_pipeline_tests` (end-to-end mox+evt
  generation through `driver::run`, determinism, and the flag-off
  contract: no `.evt` ⇒ no `src/events/` and byte-identical common tree
  modulo the gated webhook files + module index). Flag-off byte-identity
  is pinned in-crate by `src/evt_golden/*` (dispatch/api_endpoints/lib/
  cargo_toml/consumers/emit) + `src/events/pgmq_setup_pre_evt_template.rs`
  + the canaries.

### Events under workers + the persistence-agnostic plane (issue #505)

The events plane compiles and drains in the workers topology — the
queue-backed answer to the push plane's fire-and-forget event loss (the
IRB filing flow gets at-least-once delivery, not "eventually, with
reconciliation").

- **Leg 1 — un-SeaORM**: `events/consumers.tera` + `events/emit.tera` are
  provider-parameterized. The sea_orm branch is byte-identical to
  pre-#505 (pinned by `evt_golden/{consumers,emit}_pre_workers.rs` canaries);
  the cornucopia branch types the plane on the persistence-agnostic
  handle — `{Consumer}Context { db: &DbClient }`, `dispatch_registered(
  source: &dyn ClientSource, envelope)` acquiring one client per consumer
  dispatch, publish parameterized over `pgmq.send($1, $2)` (the sea_orm
  escaping workaround is gone there), and **idempotent** `register_*`
  (worker isolates may re-run bootstrap per request). Worker crates carry
  no sea_orm on wasm32 — this is what makes the plane compile there.
- **Leg 2 — placement** (`events/placement.rs`): the soundness invariant
  is that a pgmq delete is queue-global while the registry is
  process-local, so every queue gets EXACTLY ONE draining worker hosting
  ALL its consumers. Ownership resolves name → payload-domain (the
  derived `EventDefinition.domain`; all-primitive events don't vote) →
  `.deploy` queue-component `connects` edge → **hard `Error::Config`**
  naming the channel, the ambiguous candidates, and the deploy fix.
  Consumers ride queue owners (a consumer subscribing to events on two
  queues compiles into both owners; dispatch filters by event name).
  Inert without `.evt`.
- **Emission**: `EvtEventsGenerator::with_workers_topology` (set from
  `ctx.workers_topology` in the registry) emits
  `workers/{domain}/src/events/{mod,contracts,emit,consumers}.rs` per
  queue-owning worker — contracts/emit are full per-worker copies
  (publish fns carry ALL bound channels: producers are un-attributed app
  code), consumers only the placed ones. The output-root `src/events/`
  is NOT emitted under workers (it was dead output there). Non-cornucopia
  workers + `.evt` warns once and emits nothing.
- **Worker wiring**: `WorkerDomain.has_events`/`extra_event_queues` gate
  `pub mod events;` (worker_lib/main), the scheduled handler (the drain
  cron auto-adds like webhooks), the native `WebhookDispatcher` spawn,
  the gated `anyhow` dep, and the dispatch module itself (emitted when
  `has_webhooks || has_events` — it is the drain home for both planes;
  wrangler queue blocks stay has_webhooks-gated). The drain's delete
  condition becomes `all jobs dispatched && typed_failures == 0` —
  trigger envelopes carry no `event` key and dispatch zero consumers, so
  they delete as before. At-least-once: vt 30s < cron 60s ⇒ consumers
  must be idempotent. The dispatch cycle runs once per owned queue
  (own trigger queue + assigned channels).
- **Gates**: `cargo test -p codegraph --test evt_workers_tests` (the
  workers leg + flag-off byte-identity over the worker tree, node-free)
  and the in-crate placement unit tests (`events::placement::tests`).
- **Delivery model consumed (pherolang #31 slice 2, landed at 194056b)**:
  a subscription's declared `delivery` block now rides the graph
  (`EvtSubscriptionNode.delivery`/`.when`, `EvtChannelNode.scope`,
  `EvtEventNode.cloud_events` — serde-defaulted mirrors) and FOLDS into
  queue-level drain facts (`EventArchitecture.drain`): when every
  subscription's EFFECTIVE policy (declared, or today's default) agrees,
  the drains lower the declared `timeout_seconds` as the `pgmq.read`
  visibility timeout and `at_most_once` as an unconditional-delete
  disposition (`evt_delivery` in the drain contexts — present ONLY on a
  non-default fold, so flag-off output is byte-identical); any mix falls
  back to today's 30s/at-least-once (warned once). Unlowered knobs
  (`max_attempts`, `backoff_seconds`, a declared `dead_letter` channel
  name) and `effectively_once` (dedup keys unmodeled — lowers to
  at-least-once) warn once as recorded deferrals.
- **Deferred**: ~~`Transport::CloudflareQueues` (issue #543)~~ (LANDED —
  see "Cloudflare Queues as an events transport (issue #543)"); Leg 3 hooks
  contract retirement (issue #505); CloudEvents envelope variant (the
  declarative `cloud_events` attribute input landed — the envelope
  emission is the remaining slice); per-queue delivery folds (the v1
  fold is architecture-wide); subscription `when` filters + channel
  `scope` topic templates (mirrored, unconsumed); deployment-profile
  transport bindings (#455 §13); full Connector SPI (#455 §14);
  publisher/aggregate binding + event domain attribution (pherolang issue
  drafts, see below); webhook `DECLARED` vocabulary validation parity in
  the cornucopia worker variant; LSP for `.evt`.

### The events hardening epic (issues #609–#616, one PR)

Eight issues materialized the upstream pherolang #31 asks onto the
existing #454/#455 plane. All ride ONE presence gate (`.evt` or
function-consumer input ⇒ non-empty `EventArchitecture`) — no new
capabilities, `evt_events` stays implied into every plan, and flag-off
(no `.evt` input) remains byte-identical (the standing canaries +
`forms_pre_feature_tree`/`ux_rules_pre_feature_tree`/
`policy_rls` snapshot re-blessed for exactly the enumerated deltas).

- **CloudEvents envelope variant (#609)**: `event_envelope =
  "native" | "cloudevents"` under `[features]` (string feature, unknown
  = hard config error, the `deployment_topology` precedent; default
  native = today's bytes). `events/model.rs::EnvelopeVariant` owns the
  DERIVED mapping table (type ← declared event name, source ←
  `/{domain}` else `/{channel}`, subject ← `{entity_table}/{entity_id}`
  when present, id ← publish-time uuid, time ← occurred_at,
  datacontenttype, data ← payload; native identity keys survive as CE
  extension attributes `version/channel/domain/correlationid/tenantid`).
  emit.tera (both provider legs) + the plpgsql trigger envelope
  (pgmq_setup.tera) emit CE under the flag; the drains + webhook POST
  speak BOTH shapes via the shared `event_name_of`/`payload_of`
  normalizers (mixed producers route correctly), and the POST
  content-type switches to `application/cloudevents+json`. The #511
  body-only HMAC covers the CE body unchanged. When upstream pherolang #31
  adds CE attribute DECLARATIONS they override the derived defaults —
  the mapping stays in the one table.
- **Generated consumer idempotency (#612)**: `event_idempotency` bool
  feature (strict, default off). The drain's dispatch path keys each
  delivery on (pgmq msg_id BIGINT, consumer) through
  `platform.event_consumption` (composite PK, in 0005, created before
  the blanket grants; no tenant RLS — system surface). Insert-first
  serializes concurrent deliveries; the row is RELEASED on handler
  failure (the ledger records SUCCESSES — marking before the handler
  with no release would let the drain delete a message whose only
  consumer never handled it); ledger-write errors fail OPEN (at-least-once
  is the floor). The generated doc flips to "idempotency keying is
  generated; handlers may still be non-transactional".
- **Dead-letter queue (#611)**: unconditional under events presence (a
  defect fix). `dispatch_registered` reports per-consumer outcomes
  (`ConsumerOutcome { consumer, ok, error }`; per-consumer dispatch
  returns `Result<(), String>` so error texts survive); the drains
  dead-letter a message once pgmq's `read_ct` reaches the attempt
  budget with consumers still failing: lazy `pgmq.create` of
  `{queue}_dlq`, send with the `_dlq` failure metadata
  (consumers/errors/attempts/failed_at), delete from the source queue.
  Moved is TERMINAL for the delete condition — a poison message can no
  longer starve its queue or (by the one-draining-worker invariant) its
  siblings. DLQ queues are created lazily on first dead-letter (never
  in the migration band) and ride the source queue's owner. Ops verb:
  `testkit dlq [--requeue] [--channel] [--limit]` (plpgsql loop:
  read once, strip `_dlq`, send to source, delete; names sanitized).
- **Delivery metrics + traceparent (#613)**: `EventContext.traceparent:
  Option<String>` (consumers' hand-written publishers get a migration
  note) rides the envelope as an ADDITIVE key (null when not captured —
  the event_type precedent) on both variants; the webhook POST
  propagates it as an UNSIGNED transport header beside the body-only
  signature. The drain instruments the delivery path through the
  existing Prometheus recorder: events_{received,processed,retried,
  failed,dead_lettered} + webhook_{delivered,retry_scheduled,
  endpoint_deactivated}; labels are identity NAMES only (queue/event/
  consumer/endpoint/attempt) — never payload fields. Workers (no
  metrics dep on wasm) emit structured tracing lines — the documented
  asymmetry. Goldens re-blessed: EMIT_PRE_WORKERS (+traceparent,
  Copy dropped), DISPATCH_PRE_EVT (counters + header on the shared
  drain path).
- **Per-event JSON Schemas (#614)**: `events::docs` (pure projections,
  tree-global, emitted once by `EvtEventsGenerator` regardless of
  topology, inert without `.evt`): `schemas/events/{Event}.json`
  (2020-12, declaration-order properties, pherolang primitives → JSON types,
  unmapped/resolved-schema-typed fields PERMISSIVE with the resolution
  recorded + a one-time WARN — never silently strict) and
  `{Event}.Envelope.json` (native 12-key or CE wrapper, payload `$ref`
  resolving to the sibling file). Registry publication explicitly out
  of scope.
- **AsyncAPI 3.0.0 (#610)**: `docs/asyncapi.json` from the same
  projection — channels keyed by pgmq queue (the domain-queue collapse
  falls out of the keying; sqlite/unbound channels recorded `x-unbound`),
  one component message per declared event with an EXTERNAL payload ref
  to the #614 schemas, publish op per channel, subscribe op per
  subscription (operationId = consumer), the envelope documented via
  `x-envelope`. No `servers` entry: pgmq has no registered AsyncAPI
  protocol — an `x-pgmq` channel binding instead of a lying transport.
- **Archive + replay (#615)**: `event_archive` bool feature (default
  off — archiving doubles write volume, it must never silently turn on).
  `platform.event_archive` (msg_id PK, channel, event, envelope JSONB,
  occurred_at, dispatched_at + replay index) in 0005; the drain
  ARCHIVES each DELIVERED envelope at the delete site (on-dispatch —
  only delivered events are replayable) and sweeps past-retention rows
  (default 30d) every cycle; both legs. Ops verb: `testkit replay
  [--event GLOB] [--channel] [--from] [--to] [--limit]` — v1 semantics:
  re-publish to the CHANNEL (all subscribers re-receive; #612 keying
  makes it safe), fresh pgmq msg_ids, correlation_id preserved
  verbatim, `replayed_from` marker; history is NOT consumed.
- **Event catalogue (#616)**: `docs/events.md` — per-event sections
  (version, owning domain, payload fields with rust types + resolved
  schema titles, publishing channels + transport, subscriptions +
  consumers + delivery policies), the cross-plane `emits` edges (`.ddd`
  service ops declaring event emission — phero-ir
  `ServiceOperation.emits`, carried through the graph mirror as
  `DddServiceOperation.emits`, serde-defaulted), the synthetic
  function-consumer entries (#450 slice D), a fenced-mermaid dependency
  view, and governance slots (owner/classification/retention/pii —
  pherolang #31 item 14) that render when the artifact carries them and
  stay omitted otherwise. Pure projection — no new graph edges.
- **Runtime gate (`events_runtime_tests`, ignored, the
  test-ops-integration lane)**: assembles the GENERATED events module +
  drain VERBATIM into a scratch crate (sea_orm leg) over real Postgres
  with a FUNCTIONAL pgmq stand-in (real queue tables with
  msg_id/read_ct/vt semantics; staged over `0003_pgmq_setup.sql` — the
  authz_contract pattern). Pins: the poison consumer dead-letters with
  metadata after the budget while the sibling was delivered exactly
  once across the redelivery window (idempotency), failed deliveries
  release their ledger rows, delivered envelopes archive, and the
  replay verb re-publishes with fresh identity + marker (consumers
  re-run). Its first runs caught three REAL emitted-code defects string
  pins could not see: a `return 0` in the Vec-returning
  `dispatch_registered` (the events plane had never been compiled
  standalone), `rows_affected` as method-not-field on sea-orm 2, and
  the DLQ call-site's `queue` move/borrow mix.
- **Gates**: `cargo test -p codegraph --test evt_cloudevents_tests`
  (2), `--test evt_idempotency_tests` (2), `--test
  events_runtime_tests -- --ignored` (the live lane), the in-crate
  `evt_events` pins (42) + `events::docs` pins, `cargo test -p
  codegraph-ops` (247: dlq 5 + replay 5 + the harness suites),
  evt_pipeline/evt_workers pins extended (the evt-only file set now
  includes `schemas/events/*` + `docs/{asyncapi,events}.md`).
- **Deferred**: CE attribute declarations from upstream pherolang #31
  (override the derived mapping); per-subscription idempotency/replay
  DSL syntax (upstream slice 2); generated admin endpoints for
  replay/DLQ (ops verbs only in v1); schema-registry publication
  (#614's excluded half); cornucopia-leg runtime test (the wasm gate +
  template pins cover it); DLQ retention/dead-letter policy
  configuration (fixed convention + default policy in v1).

### pgmq resolves by parameter type — every `pgmq.delete` is typed (issue #825)

The workers drain binds its pgmq statements through `tokio-postgres`'
`client.execute(sql, &[…])`, which prepares with NO declared parameter
types: the server infers them, and an untyped parameter arrives as
`unknown`. pgmq ships TWO `delete` overloads (`delete(text, bigint)` and
`delete(text, bigint[])`; pgmq 1.5.1), so `SELECT pgmq.delete($1, $2)` is
ambiguous there (`42725: function pgmq.delete(unknown, unknown) is not
unique`) and FAILED on every workers consumer: no dead-letter move ever
completed (each replay of the poison message added another DLQ copy) and
no processed message was ever removed (each later drain replayed it). The
monolith drain ran the SAME text healthy — SeaORM/sqlx declares each
parameter's type from the bound value, so the server never has to guess.

- **Every `pgmq.delete` call site is typed** — `pgmq.delete($1::text,
  $2::bigint)` — in BOTH dispatch templates (the drain delete and the
  dead-letter move: `webhook/dispatch_worker.tera`, `webhook/dispatch.tera`)
  and in the byte-identity golden `evt_golden/dispatch_pre_evt.rs`. One
  spelling on both legs, so neither can drift back.
  `pgmq.send` / `pgmq.read` / `pgmq.create` stay untyped: each is
  unambiguous at its arity against pgmq 1.5.1 (PREPARE-verified), and the
  runtime pin below holds that true for every statement the dispatcher
  emits.
- **The stand-in mirrors the OVERLOAD SET**
  (`tests/test_framework/pgmq.rs`): the events runtime gate had always run
  the MONOLITH drain against a stand-in whose `pgmq.delete` had ONE
  overload — faithful in behaviour, not in function resolution — which is
  why no gate saw the defect. One shared stand-in for every gate (the
  `pgmq` schema + its functions only; the harness roles stay with the gate
  that needs them).
- **Pins (`webhook_dispatch_pgmq_tests`)**. Node-free (PR CI): every
  `pgmq.delete` in both templates is the typed spelling; the workers
  dispatcher's pgmq surface is pinned to the exact statement set; the
  statement extractor reads Rust string continuations and escapes the way
  the compiler does (with its own KAT). Runtime (ignored, the
  test-ops-integration lane): every pgmq statement of the RENDERED
  workers dispatcher PREPARES under tokio-postgres' untyped binding, and
  the processed-message delete — the emitted text, bound `&queue, &msg_id`
  as the dispatcher binds it — removes the row. The pin reports the
  SQLSTATE and the server message, never tokio-postgres' bare `db error`
  (the #810 blindness — `Display` renders only the error KIND).
  `events_runtime_tests` gains the removal contract on the monolith leg
  (the source queue ends empty; the DLQ holds exactly one copy).
- **Teeth**: on the pre-fix templates the runtime leg fails with
  `db error (42725: function pgmq.delete(unknown, unknown) is not unique)`
  and both node-free legs fail naming `SELECT pgmq.delete($1, $2)`.
- **Byte identity**: `src/webhook_dispatch.rs` moves by ONE line in the
  flag-OFF trees (the drain delete — the dead-letter twin renders only
  with the events plane on). The `forms`/`ux_rules` canaries were
  re-blessed, the `policy_rls_tests` per-file hash snapshot re-blessed
  for its one `src/webhook_dispatch.rs` key, and the review fixture
  regenerated — enumerated per file against the pre-change template
  through the driver's template-override directory (235 files, 1
  changed).
- **Gates**: `cargo test -p codegraph --test
  webhook_dispatch_pgmq_tests` (3 node-free + the ignored runtime leg),
  `--test events_runtime_tests -- --ignored`,
  `cargo test -p codegraph-generate --lib -- evt_events` (the flag-off
  golden stays byte-identical to `dispatch.tera`),
  `--test upstream_overrides_tests`, and the standing canaries.
- **Deferred**: the full cornucopia-leg events runtime test (the whole
  workers drain end to end, not only its pgmq statements) — the wasm gate,
  the template pins and this statement-level runtime pin cover it. The ops
  `dlq` verb's `pgmq.delete('{queue}', r.msg_id)` binds a `text` literal
  and a typed `bigint` row value, so it resolves without casts.

### The events producer planner (issue #820 slice a)

`.ddd` service-op `emits` clauses are lowered onto `.evt` payloads at
generation time. Slice (a) is the **planner + refusal contract only**: no
publishing, no new graph node/edge/property, `GRAPH_FORMAT_VERSION` untouched.
The normative sentence catalogue is `docs/events-producer.md`; the plan is a
pure derivation gated by the `events_producer` feature (strict bool, default
OFF = zero diagnostics, byte-identical).

- **Planner** (`codegraph-generate/src/events/producer/`): `planner.rs` is
  pure over `ProducerInputs`; `messages.rs` owns one formatter per sentence
  (run path `events producer: {body}`, doctor `WARN events producer — {body}`);
  `collect.rs` owns every graph read behind the `ProducerSource` trait
  (`GraphProducerSource` = production, `StaticProducerSource` = KATs / future
  compiled source). `ProducerPlan` (event identity + service/op + entity +
  arm + field bindings) is reused verbatim by the publishing slice.
- **The domain is the entity's, never the module's** (crewbase#101): a
  `.ddd` `module` is a grouping inside the application (`leave.ddd`'s
  `module requests` over the `leave` package). Each site's `domain` comes
  from the bound entity's schema via the shared `crate::entity_domain`
  helper; the module name stands in only when no entity is bound. The DD7
  error fold (`ddd/errors.rs`) follows the same rule: a module's errors
  reach every domain hosting an entity it designs.
- **One naming rule**: the `{Entity}Response` surface comes from
  `build_dto_context` (the DTO plane's own `resolve_dto_fields`). Matching is
  exact snake equality (camel payload vs snake DTO binds); a `_code`-stripped
  or edit-distance-only spelling is an R1 near miss with a deterministic
  candidate (snake → `strip_code_suffix_safe` → prefix-normalised Levenshtein
  ≤ 2, ties lexicographic). R9 = no `{Entity}Response` at all (unbound
  op/missing schema) or an unavailable context fact.
- **Context facts** (`§Context bindings`): `occurredOn`,
  `previousState`/`fromState`, `nextState`/`toState` (transition arms only),
  `correlationId`, `organizationId`; a record match wins with W3, a context
  type disagreement is R10.
- **Arms**: transition + plain patch publish; create-shaped / delete /
  read-only / seam / protected / child-bound are R4 with the reason named.
  W2 uses the op's OWN writes on a transition and the Update-DTO writable set
  on a patch; R6 refuses a `…Changed` fact whose anchor the patch cannot
  write.
- **Validation**: `ValidationOptions { workers_topology, events_producer }` +
  `run_with_options`; `check_event_producers` (`events_producer`, Error)
  returns NOTHING when the flag is off. The driver threads the plan flag;
  plan-less runs validate with it off.
- **Doctor parity**: `codegraph doctor --ddd-files … --evt-files …` builds a
  scratch in-memory Grafeo graph from the same sources (scoped worker thread +
  current-thread runtime; doctor stays sync) and runs the SAME planner,
  printing identical bodies as `WARN events producer — …`; presence-gated on
  an `emits` → declared-event join; analysis failure is one INFO line. The
  `ProducerSource` trait is the configurable seam (no CLI knob in this slice).
- **Gates**: `cargo test -p codegraph-generate --lib -- events::producer` (31
  sentence/decision KATs) + `cargo test -p codegraph --test
  events_producer_tests` (6: end-to-end sentences, flag-on hard errors,
  flag-off zero diagnostics + a successful plan-less run, doctor WARN + exit
  0, flag-inert generation) + the standing canaries. Mutation teeth recorded
  in `docs/tdd/820a-events-producer-planner.tdd.md` (drop the `_code`
  projection → the nearest KAT fails; ignore the flag → the flag-off pins
  fail).
- **Deferred**: a doctor source CLI knob.

### The events producer publishing plane (issue #820 slice b)

With `events_producer = true`, a planned `emits` binding PUBLISHES inside the
command's transaction. Flag OFF stays byte-identical (handler matrix,
review-fixture drift, evt pipeline/workers and ux/policy canaries hold).

- **Transaction seam**: `templates/ddd/command_update.tera` (included by
  `command.tera`) emits `{Entity}OutgoingEvent`, `update_with_events(…,
  outgoing, traceparent)` and a shared `update_impl`; the plain `update()`
  keeps its signature and passes `&[], None`. Placement: repository write →
  `after_update_tx` hook → publish → `commit()`; a publish error propagates
  and rolls the write (and the earlier publishes) back. The post-write
  re-read (`repo.find_by_id(&tx, id)`) builds the payload; the pre-write
  re-read runs only when a binding uses `previousState`
  (`ProducerPlan.needs_previous_state`).
- **Provider-neutral publish**: `templates/events/emit.tera` gains
  `publish_{channel}_in_tx` on both legs (SeaORM `&impl ConnectionTrait`,
  cornucopia `&impl GenericClient`) with the existing `publish_*` as a thin
  wrapper. `EventContext` gains `entity_table`/`entity_id` under the flag and
  both envelopes (native + CloudEvents `entitytable`/`entityid`) carry them;
  the inbound W3C `traceparent` is captured by the handler
  (`extract_traceparent`, support.tera, gated on `has_producer_events`).
- **Pure render** (`events/producer/render.rs`): the planner's `ProducerPlan`
  lowers to the generated text (outgoing enum, pre-read, publish block,
  handler argument) with the contract's type adaptations and the contracts'
  `to_snake_case` field projection (#835). The command generator pre-renders;
  the template carries no binding logic.
- **Fanout**: one publish per bound DSL channel declaring the event
  (`events::model::declared_channels`, sharing `collect_channels` with the
  events generator); any failure rolls the whole operation back.
- **`ProducerPlanIndex`** (on `GeneratorContext`): the planner runs once per
  run and is injected into the command + handler generators.
- **R11/R12 + statement bodies** (`docs/events-producer.md`): R12 — no
  persisted (pgmq-bound) channel; R11 — the entity exposes no `read` for the
  in-transaction re-read; a statement-body op is R4
  (`NonPublishing("statement-body")` — a body's saves are multiple
  transactions).
- **Live gate fix (the 403)**: the scratch prelude creates `pgmq` as the
  Supabase image's superuser (the #727 M6 constraint); `CREATE EXTENSION`
  requires ownership of its declared schema, so the NOSUPERUSER migration
  role could not install it, phase-1 swallowed the failure, and `app_user`
  never got `USAGE` → 42501 → 403 at the publish. Gate-only fix:
  `GateDb::exec_as_admin` + `prepare_pgmq` drop the placeholder as admin and
  install the extension as the migration role (the ownership a real project
  gets from its own `0003`; no migration output moved). Plain Postgres uses
  the functional shim before the band with only `0003`'s `CREATE EXTENSION`
  line neutralised. pgmq 1.5.1 registers queue tables in the extension, so
  the rollback leg RENAMES the audit queue (a `DROP` is refused) and reads
  the `message` column (not `payload`).
- **Gates**: `cargo test -p codegraph-generate --lib -- events::producer
  evt_events` (91) + `cargo test -p codegraph --test events_producer_tests`
  (7) + `--test events_producer_compile_tests -- --ignored` (the #551
  generated-app `cargo check`) + `--test events_producer_live_gate --
  --ignored --nocapture` (real HTTP: typed envelope incl. identity +
  traceparent; a failing second publish rolls the write and the first
  message back; the replay publishes both) + the standing canaries.
  Record: `docs/tdd/820b-events-producer-publishing.tdd.md` (teeth: ignore
  the flag → the flag-off emit golden fails; publish on `&self.db` instead
  of `&tx` → the rollback pin fails).
- **Deferred**: ~~a workers live gate for the publishing plane~~ (LANDED —
  #842, see "The workers/cornucopia publishing leg is live-gated" below;
  action handlers stay monolith-only, so the gate invokes the command path
  directly), ~~statement-body publishing arms~~ (single-write bodies LANDED —
  #844, below; multi-write bodies stay R4), and an operator-preinstalled
  admin-owned `pgmq` (the template cannot grant as a non-owner; the standard
  migration-owned path is what the gate proves). The catalogue's marks landed
  in slice (c) — see the section above.

### The events producer catalogue marks (issue #820 slice c)

With `events_producer = true`, the generated `docs/events.md` marks every
declared event's runtime publication. Flag OFF (the shipped default) keeps the
catalogue byte-identical — the marks render only when the run's producer
report is present, so no shipped profile moves and no canary re-blesses.

- **ONE planner run, two consumers**: `build_generator_context` builds a
  `ProducerReport` (`producer::report_for_run` — `Some` whenever the flag is ON
  and the planner succeeded, INCLUDING the zero-plan case) and derives the
  slice-(b) `ProducerPlanIndex` from it, storing both on `GeneratorContext`.
  The publishing plane keeps its pre-existing gate: the derived index is
  filtered to non-empty, so a zero-plan report still yields `None`
  `producer_plans` and byte-identical command/handler output. The events
  generator gets the report via `EvtEventsGenerator::with_producer_report`
  (registry-wired, the `.with_event_handlers` precedent). No second planner
  run, no graph data, no `GRAPH_FORMAT_VERSION` move. **Zero-plan consistency**:
  a flag-ON run where no operation declares an `emits` still marks every
  declared event `not emitted` — the flag being on and "nothing publishes" are
  distinguishable, and only a flag-OFF (or failed-analysis) run renders no
  marks.
- **Pure projection** (`events/docs.rs::runtime_publication_mark`, threaded as
  `catalogue_markdown(…, producer_report: Option<&ProducerReport>)` and
  `document_artifacts(…, producer_report)`): one line, its own paragraph,
  directly after the per-event metadata table (before `### Payload`) —
  `Runtime publication: published at runtime by {Service}.{op} (arm:
  transition|patch; queue: {queue})`. Several emitting operations and/or
  channels stay ONE line: ops join `", "` in declaration order, and the keys
  pluralize with their deduped values in the plan's order (`arms: …`,
  `queues: …`). Queues are the plan's own `publish` list —
  `ProducerChannel.queue`, never a re-derived channel name. A declared event no
  operation binds renders `Runtime publication: not emitted — no modeled
  service operation declares this event`.
- **Refusal marks are NOT rendered, by construction**: a flag-ON run hard-fails
  every R*/W* finding in `ValidationPass::check_event_producers` before any
  file is written, so a refused binding cannot exist in a written tree. The
  sentences stay on the validation + doctor surfaces (`docs/events-producer.md`
  is normative for both).
- **Corpus fixture** (`crates/codegraph/tests/fixtures/events_producer_corpus/`):
  one `.mox` (a nullable feature, a contained VO collection, a
  workflow-managed status, a String money field; plus a machine-bearing
  second class) with its `.ddd`/`.evt`, encoding class A (clean record
  payload), class B (clock + `previousState`/`nextState` + correlation/
  organization context) and class C by FIRST blocker: R1 near-miss
  (`statusCode` → `status`), R1 no candidate (`xyzzy`), R2 nullable source,
  R3 contained-child-only source, R7 `String` payload vs `i32` column, R9
  `previousState` on a machine-less patch, and R4 no-runtime-site (a
  `protected` op + a `findAll` seam) so "no partial publish" is evidenced.
- **Gates**: `cargo test -p codegraph --test events_producer_corpus_tests` (6:
  the exact documented sentences in declaration order over the FULL corpus +
  no plan for any refused pair + flag-ON hard errors / flag-OFF silence + a
  plan-less flag-OFF run succeeding; then generation over a CLEAN A/B subset
  asserting `publish_*_in_tx(` per class and the EXACT catalogue lines —
  single/multi-op, `arm:`/`arms:`, `queue:`/`queues:`, and the unbound line —
  plus the enumerated flag-ON → flag-OFF delta: stripping the mark lines
  reproduces the flag-OFF catalogue byte-for-byte; a ZERO-PLAN flag-ON run
  marks every declared event unbound with no published line while the flag-OFF
  run over the SAME no-`emits` designs carries no mark and the command plane
  stays byte-identical) + the shipped-default pin
  (`shipped_profiles_keep_the_producer_flag_off` — the repo's in-test profiles
  never read `profiles.toml`, so this is the only pin on the product default,
  and it is what mutation proof 2 bites) + the in-crate
  `events::docs::producer_mark_tests` (2 pluralization/unbound/no-report KATs)
  + the extended `events_producer_live_gate` (the generated catalogue carries
  both payroll marks naming their real queues) + the standing evt/ux/policy
  canaries (no movement: no canaried tree enables the flag).
  Record: `docs/tdd/820c-events-producer-catalogue.tdd.md` (teeth: drop the
  mark line → the corpus catalogue assertion fails; flip
  `events_producer = true` in the shipped `profiles.toml` → the flag-off
  byte-identity pins fail).
- **Deferred**: ~~statement-body publishing arms~~ (single-write bodies —
  #844), ~~a workers live gate for the
  publishing plane~~ (LANDED — #842, below), an operator-preinstalled
  admin-owned `pgmq`, and a per-event *refusal* mark (unreachable until a
  flag-ON run can write a tree with refusals — today it cannot).

### The workers/cornucopia publishing leg is live-gated (issue #842)

Slice (b)'s live evidence booted the MONOLITH (SeaORM) app; the cornucopia
`publish_{channel}_in_tx` (`&impl GenericClient`) was template-pinned and
wasm-compiled only. `events_producer_workers_runtime_tests` closes that — in
the issue's sanctioned scope: service-op action handlers are monolith-only
(#338/#590), so the workers plane cannot be driven over HTTP, and the gate
invokes the generated command path directly (the
`hooks_cornucopia_runtime_tests` pattern). Two layers:

- **Node-free PR-CI pin** `generated_workers_producer_tree_is_assembly_ready`:
  `driver::run` over the payroll fixture with the `workers-cornucopia`
  profile (`dependency_strategy = "path"`, `events_producer = true` — the
  profile already pins a `domain_types_base`, so the surgery REPLACES it, a
  duplicate key is a TOML parse error) asserts the worker crate carries every
  file the assembly copies verbatim (`VERBATIM_FILES` — the ONE list the pin
  and the assembly read, so they cannot drift), the cornucopia publish leg's
  shape (`publish_{payroll,audit}_in_tx(client: &impl GenericClient, …)`,
  two `SELECT pgmq.send($1, $2)` binds, no `ConnectionTrait`), the seam
  INSIDE `update_impl`'s own body (write → publish → the path's ONE commit,
  each publish binding `&tx` first), both catalogue marks naming their real
  queues, and that the payroll worker owns the drains.
- **Live lane** (ignored, `test-ops-integration`): scratch DB → prelude →
  `test_framework::pgmq::apply_pgmq_band` → a wildcard-scoped API KEY ID
  (the generated RESTRICTIVE scope policies resolve
  `app.current_api_key_id` against a real key — a random uuid answers
  P0403) → a scratch cargo workspace assembling the worker crate's own
  `command.rs`, repository trait, DTOs, `events/{contracts,emit}.rs`,
  `db_client.rs`, error planes and codelist VERBATIM over the
  runtime-capable `cornucopia-queries` stub, the emitted `domain-types`
  crate whole, and the ONE hand-written repository stand-in (real SQL
  through the erased `GenericClient`; its boxes spell the #813
  `Send + Sync` type) → `cargo test` driving `update_with_events` (the
  call the monolith action handler makes). Legs: the typed envelope per
  channel (payload fields, `entity_table`/`entity_id`, `traceparent`,
  `tenant_id`); the audit queue RENAMED away → the second publish fails, the
  save answers `Err`, the first message AND the write vanish; restored → the
  replay leaves exactly one row per event. The scratch crate's
  `[workspace]` table makes it its own root (cargo would otherwise walk up
  into the repo's workspace and reject it as a non-member); the scratch
  `CARGO_TARGET_DIR` lives beside the swept source tree (the #694 split).
- **Fixture constraint**: under the workers topology every queue needs
  exactly one draining worker, and an all-primitive event votes for no
  domain (`events/placement.rs` Tier 2) — the monolith fixture's
  `PayRunAudited { total: int }` hard-errors "no drain under the workers
  topology". The gate's `PayRunAudited` carries
  `payRunStatus: PayRunStatus` so both channels resolve to the payroll
  worker.
- **Teeth** (`docs/tdd/842-workers-producer-live-gate.tdd.md`): a no-op
  cornucopia publish (`emit.tera`) fails the pin's `pgmq.send` assertion and
  live leg 1; a swallowed publish error (`render.rs`) fails live leg 2
  ("a failing second publish must fail the save, got Ok(())"); the publish
  moved past the commit (`command_update.tera`) fails the ordering pin — the
  FIRST cut of that pin passed vacuously (a whole-file search found the
  delete path's commit), which is why it now reasons inside `update_impl`.
- **Shared setup**: `prepare_pgmq`/`stage_migrations`/`apply_pgmq_band`
  moved from the monolith gate into `test_framework/pgmq.rs`; both producer
  gates run ONE implementation.
- **Lane wiring**: BOTH producer gates ride `test-ops-integration` + the
  justfile (`ops-producer-workers`, `ops-producer-monolith`) — the monolith
  `events_producer_live_gate` had landed with slice (b) but was wired into
  NO lane; it runs AFTER the hurl install because it skips (vacuously
  green) without hurl. The support-matrix cell (`events_producer = true`
  under workers) stays a WARN with an accurate reason: the cornucopia seam
  is live-gated, but no worker route triggers a publish over HTTP.
- **Lane disk (found by the first CI run)**: both legs green, and the
  design-invariant gate BEHIND them died of `No space left on device` on
  the runner's own diag log — ~3 GB of app/scratch build output on a job
  already at the ceiling. Two fixes: the ops job now runs `free-disk-space`
  like the `test` job (tooling only — `docker-images: false`, its Supabase
  service container is already running and the media gate pulls RustFS
  mid-job), and each producer gate reclaims its OWN build cache once its
  result is determined (`gate_reset::reclaim_build_cache_on_ci`, a no-op
  locally).
- **Still deferred**: the worker-routed action plane (a publish triggered
  over HTTP under workers), multi-write statement-body publishing (needs an
  upstream arm-scoping construct — #844), and an operator-preinstalled
  admin-owned `pgmq`.

### Single-write statement bodies publish (issue #844)

A `.ddd` statement body (`ExecutionKind::Body`, the #662 lowering) issues one
`commands.update` per flushing `self.save(..)` — each its own transaction —
so slice (b) refused every emitting body as R4 `statement-body`. A body with
EXACTLY ONE write site now publishes inside that site's transaction through
the slice-b seam; two or more write sites stay the named refusal (a publish
per save would emit facts a later write contradicts; arm-scoped emission is
an upstream construct).

- **Lowering** (`ddd/body_lower.rs`): `BodyPlan.write_sites` counts the
  flushes (each flushing save + the end-of-body inferred-transition flush);
  when it is 1, `lower_body` re-runs the SAME lowering with the flush calling
  `update_with_events(…, PUBLISH_OUTGOING_SLOT, extract_traceparent(&headers))`
  into `BodyPlan.publishing_block`. `block` never moves (byte identity).
  `BodyPlan::block_for(publish_arg)` is the one splice:
  `service_ops/render/basic.rs::body_block` fills the slot only for a
  publishing op.
- **Arm** (`events/producer/collect.rs::classify_arm`): a body with a
  publishing block is `Transition(state)` when it keeps the inferred machine
  edge (`BodyPlan.state`), else `Patch`; a body that assigns the state field
  owns the machine and publishes as a patch (transition facts answer R9).
  `api/handler/producer.rs::attach_publish_args` accepts those Body routes.
- **Semantics**: the publish runs only when the flush runs (never on the
  empty-patch / idempotent-read branch); a raise after the save leaves the
  write AND its event committed, as it leaves the write committed today.
- **Gates**: `cargo test -p codegraph-generate --lib -- ddd::body_lower
  events::producer` (the single/two-save KATs + the arm KATs) +
  `--test events_producer_corpus_tests` (the corpus `relabelTwice` op pins
  the R4 sentence; `relabel` plans; the CLEAN subset's handler calls
  `update_with_events` with `JobOutgoingEvent::JobRelabelled` and the
  catalogue marks it) + `--test events_producer_compile_tests -- --ignored`
  (the #551 pin, extended with the single-save `adjust` body). Record:
  `docs/tdd/844-statement-body-publishing.tdd.md`.
- **Deferred**: multi-write bodies (decision-gated on an upstream
  arm-scoping construct, the EV2 direction); a live-gate body leg (the
  compile pin + corpus pins cover the emitted shape).

### Declared-id payloads bind their column (issue #898)

An aggregate whose sole `id` feature is `id readonly Identifier leaveRequestId`
(`type Identifier wraps String`) keeps that column, forced to `UUID`
(#522/#821). The `.evt` payload `leaveRequestId: Identifier` used to lower to
`serde_json::Value` (`events/model.rs::map_field` resolved datatypes against
graph schemas, and datatypes are none), so the producer refused the
pherolang-clean binding (R7 `serde_json::Value` vs `uuid::Uuid`; the reported
R9 did not reproduce on the issue's own fixture at this pin).

- **Ingest** (`ingest/evt_ingest.rs::DatatypeLowering`): built from the
  event compile's `domains_model` (the union the field types were lowered
  against). A datatype-typed field records `EvtEventField.datatype:
  EvtDatatypeNode { name, format, sole_identity, rust_type }`. ONE datatype,
  ONE Rust type: `sole_identity` (the datatype types some class's sole `id`
  feature, the bridge's own counting over `ordered_bridge_features`) ⇒
  `uuid::Uuid`; otherwise the bridge's own mapping
  (`mox_ingest::datatype_pg_type`, extracted so the class bridge and the event
  lowering share it). `map_field` consults it after the phero primitive
  family and before schemas. **`GRAPH_FORMAT_VERSION` 19 → 20.**
- **Binding**: unchanged planner — the record match binds the declared column
  for any spelling (`agreementId` → `agreement_id`); W1 stays the no-column
  surrogate arm. A failed `{Entity}Response` surface build (the only remaining
  route to R9 for a bound entity) now warns naming the error instead of
  vanishing (`collect.rs`).
- **Gates**: `cargo test -p codegraph --test
  events_producer_declared_id_tests` (the issue's fixture plans with zero
  refusals and binds the declared columns as `uuid::Uuid`; doctor prints no
  producer refusal; the pherolang↔producer parity check — every emission the
  compiler binds with its contract never refuses R9) + the planner KATs
  `declared_entity_id_binds_the_identity_column` /
  `declared_id_with_a_non_entity_name_binds_the_identity_column` + the
  artifact-kit bump tests. Teeth: disabling the datatype lowering fails the
  fixture test with both R7 sentences. Record:
  `docs/tdd/898-declared-id-payloads.tdd.md`.

### Cloudflare Queues as an events transport (issue #543)

`events_transport = "cloudflare_queues"` (profiles.toml `[features]`, strict;
default `"pgmq"` = byte-identical) binds every DSL channel to a Cloudflare
Queue instead of pgmq. The abstraction lives in the model, not in
generated-code traits: consumers branch on `TransportCapabilities`.

- **Config** (`profile/plan.rs`): `BuildPlan.events_transport` →
  `ProjectConfig.codegen.events_transport`. Hard `Error::Config`s: the value
  without `deployment_topology = "workers"` (a Cloudflare Queue is a Worker
  binding), and together with `event_idempotency` / `event_archive` (both key
  on the pgmq `msg_id` a Cloudflare message does not carry — recorded v1
  deferral).
- **Model** (`events/model.rs`): `Transport::CloudflareQueues(CfChannel {
  binding: EVENTS_{CHANNEL}, queue_name: {app}-events-{channel} })`,
  capabilities `{persisted, push}` (not transactional, not ordered).
  `TransportSelection::from_project` is the ONE binding input
  (`EventArchitecture::from_graph_with`, `declared_channels_with`; the old
  entry points default to pgmq). Only DSL channels rebind: the per-domain
  trigger channels publish with `pgmq.send` inside Postgres and stay pgmq, so
  constraint 1 of the issue holds by construction (a channel named like a
  domain gets its OWN Cloudflare queue — no collapse). `bound_channels()` =
  persisted (pgmq + CF); `pgmq_channels()` feeds the drains and the pgmq
  setup migration; `cf_channels()` the Cloudflare plane.
- **Placement** (`events/placement.rs`): the same owner tiers; each CF queue
  gets exactly one consumer worker (`worker_cf_queues`), consumers ride it,
  and `drains_any` counts it (the `has_events` gate).
- **Emission**: `events/emit.tera` (cornucopia leg) gains `EventSink`
  (wasm32: `env.queue(binding).send` on the worker event loop via
  `spawn_local` + oneshot — `Send`-safe from axum; native: inline
  `dispatch_registered`, no Cloudflare queue offline) and a CF publish fn
  `publish_{channel}(sink: &EventSink, …) -> Result<(), String>` with the
  same envelope. `worker.tera`'s `#[event(queue)]` becomes a
  `MessageBatch<serde_json::Value>` handler branching on
  `message_batch.queue()` (event queues → `dispatch_registered`, ack on zero
  failures, `retry()` otherwise; the webhook queue → `DeliveryJob`) only when
  the worker consumes a CF queue — otherwise the typed webhook handler is
  byte-identical. `worker_wrangler.tera` emits `[[queues.producers]]` per CF
  channel and the owner's `[[queues.consumers]]` with `max_retries` (the
  at-least-once default) and `dead_letter_queue = "{queue}-dlq"`
  (`scaffold/worker/domain.rs::attach_cf_event_queues`). Docs: AsyncAPI
  `x-cloudflare-queues {queue, binding}`, `events.md` transport column
  `cloudflare-queues`.
- **Producer**: the transactional producer stays pgmq-only (a Cloudflare
  Queue cannot join the command's transaction); an event published only on
  CF channels refuses with the R12 Cloudflare sentence
  (`messages::r12_cloudflare`), on the run path, in validation
  (`ValidationOptions.events_transport`) and in doctor.
- **Gates**: `cargo test -p codegraph-generate --lib -- cloudflare
  events_transport` (binding, capabilities, pgmq-setup exclusion, strict
  parse, the topology/idempotency/archive refusals) + `cargo test -p
  codegraph --test evt_workers_tests` (emit sink, wrangler producer/consumer
  + DLQ, the queue handler branch, no pgmq drain of the CF channel; the
  flag-off twin unchanged) + `--test worker_wasm_compile_tests
  generated_worker_with_cloudflare_event_queues_checks -- --ignored` (the
  #551 pin: native + wasm32). Record:
  `docs/tdd/543-cloudflare-queues-transport.tdd.md`.
- **Found by the compile pin**: it is the first gate to compile the events
  plane under workers WITH `.evt` input — the #611 dead-letter fn in
  `webhook/dispatch_worker.tera` named an unimported `ClientSource` (E0405 on
  every workers + `.evt` app); the path is now qualified (`has_events`-gated,
  flag-off unchanged).
- **Deferred**: `sqlite + workers` (workers require cornucopia, which is
  Postgres-only today); idempotency/archive over CF; `.deploy` queue
  component settings carrying the binding name (pherolang #49 slice 2);
  per-channel transport choice (the v1 selection is project-wide).

## Deployment models as generator input (pherolang #49)

pherolang `.deploy` deployment models compile — against their imported `.ddd`
designs and `.ifml` flows — into the deployment plane: applications of
components (kinded: api/worker/database/queue/objectStore/frontend) and
`connects` edges, profiles (closed targets incl. `cloudflareWorkers` +
defaults/policies/mappings), and deployments. `codegraph run
--deploy-files fleet.deploy ...` ingests them (driver **Pass deploy**, after
the evt pass, part of the graph-cache inputs group — a `.deploy` edit
busts `.graph-cache/`); `--deploy-files` also rides `codegraph doctor`
(`check_deploy_files`, plus two cross-checks: a `cloudflareWorkers`
profile ⇔ the resolved `deployment_topology = "workers"`, and per-domain
component coverage — the second warns, the first is hard).

- **Pipeline**: `ingest_deploy_files`
  (`crates/codegraph/src/ingest/deploy_ingest.rs`) reads each deployment
  file, resolves its imports relative to the file (`.ddd` designs compile
  through the shared `read_and_compile_ddd` union path, `.ifml` flows via
  `parse_ifml_file`), compiles with `phero_driver::compile_deploy_str`, and
  hard-errors on any error-severity diagnostic (`Error::DeployModel` — a
  broken deployment model never half-ingests).
- **Storage**: ONE `:DeployModel` node per source file — `source_path` +
  `model_json` (the whole `codegraph_core::types::DeployModelGraph` typed
  mirror serialized; consumers always want the model whole, so the
  evt/ddd per-family node split buys nothing here). Upsert-by-source_path;
  readback deserializes + sorts by `source_path`
  (`ingestor/nodes_deploy.rs`, `querier/deploy.rs`).
- **Derivation** (workers scaffold,
  `codegraph-generate/src/scaffold/worker/deploy.rs`): `DeployShape` resolves the
  first `cloudflareWorkers` profile → its first deployment → that
  application; absent/unresolvable = pure config behavior (flag-off
  identity). Component ↔ worker bridges BY NAME (a domain-named api/worker
  component is that domain's worker); `connects` edges REPLACE the
  `service_bindings_or_depends()` fallback per domain (explicit
  `domains.toml` `service_bindings` still win; edges to non-domain
  components are skipped); an api component named `gateway` narrows the
  gateway's `[[services]]` to exactly the domains receiving a
  `connects gateway -> X` (no gateway component ⇒ bind-all, byte-identical
  template output). Composition children whose
  `child_table_name(parent, field)` collides with their own `pg_table_name`
  hoist the parent's child-table column shape into their standalone
  migration (the `GraphQuerier::composition_table_conflict` plane); the
  parent's inline block still adds the FK/index to the now-existing table.
- **Gates**: `cargo test -p codegraph --test deploy_ingest_tests`
  (conversion/hard-error/cache-input semantics), the grafeo round-trip
  tests in `querier/deploy.rs`, the doctor cross-check tests in
  `init_tests.rs`, and the scaffold derivation tests in
  `scaffold/worker/`.
- **Workerd parity** (from the first full consumer run — hr-platform never
  exercised these): the gateway carries a CORS layer under the monolith's
  `CORS_ALLOWED_ORIGINS` contract (dependency-free `gateway/src/cors.rs`,
  native middleware + wasm fetch-boundary handling — the inbound wasm body
  is `worker::Body`, so `from_fn` cannot span the seam). Its preflight
  allow-list (`cors::ALLOW_HEADERS`) must name every header the generated
  UI client sends — `x-correlation-id` rides every write (issue #1080);
  `scaffold::worker::tests::gateway_cors_allows_every_header_the_ui_client_sends`
  scans `ui/scaffold/api_client.tera` and fails on a missing one. wrangler's
  `[build]` assumes `cargo install worker-build` as a prerequisite (the
  per-worker reinstall cost three minutes per worker); `pub mod entity`
  (SeaORM) is `#[cfg(feature = "native")]` — SeaORM cannot link wasm32 and
  nothing in the wasm slice references it; cornucopia SELECT columns alias
  to the Rust field names and findByExample headers mark optional params
  with `?` (nullability is header-driven, and bare `:p IS NULL` references
  are indeterminate at prepare time).
- **Deferred**: crons/observability/webhook queues/hyperdrive names as
  `.deploy` component settings (needs phero-driver setting-vocabulary
  extensions); `queue`/`objectStore` components driving worker queues;
  `remote_include_mode = "http"` over service bindings; non-workers
  targets (standalone/dockerCompose/kubernetes backends do not exist yet
  — pherolang #49 slice 2).

## Case plane: the embedded CMMN runtime (issue #873, epic #872 C1 + B1 + C3)

A `.ddd` design application OWNS its `.cmmn` cases (pherolang CM1,
ADR 0014: a `case "<path>";` module member), and the owned cases become a
RUNNING runtime in the generated app: `codegraph run --mox-files model.mox
--ddd-files design.ddd ...` — the cases ride the `.ddd` pass (driver
**Pass ddd**, its stats line gains `, N cases` only when a design owns
some) and `codegraph doctor --ddd-files`. **There is no standalone
`--cmmn-files` input** (removed in epic #872 batch B1 — under D1 the design
artifact is the contract): a `.cmmn` file reaches codegraph only through
its owning design.

- **Front door + one lowering, goldens.**
  `ingest/ddd_ingest.rs::read_and_compile_ddd` runs the upstream
  `phero_driver::project::gather_ddd_app_imports` (on the 32 MiB compiler
  stack — the gather COMPILES the owned cases' imported designs/actors/
  contracts/decisions, the `.dmn` tables included) and feeds the result
  through `with_owned_cases`; a non-empty `case_errors` is a hard
  `Error::DddModel`, an unprovided member is the driver's E0417 (a design
  compile error, so a hard ingest/doctor failure). The owned sources ride
  `DddCompiled.case_sources`. `ingest/cmmn_ingest.rs` lowers every owned case
  through **`phero_backend_cmmn::generate_owned(&DddModel, &Model)`** — the
  ONE reference lowering the compiler's own goldens pin. The node-free gate
  byte-compares our output against pherolang's
  `tests/conformance/cmmn/lending.case.json` and
  `examples/artifacts/support.case.json`. Lowering rejections
  (`GenerateError`, the Cedar convention) are hard `Error::CmmnModel`s
  naming the owning design.
- **Graph plane.** `CaseModelGraph` (codegraph-core `types/case.rs`) — one
  per OWNING `.ddd` file (`source_path`), the `.deploy` `model_json`
  precedent. Each `CaseNode` carries the owning `module` (= the case's host
  module), the member `source` as written, the owned file's own
  `design_imports` (path + alias), `description`, `version` (CM7),
  `requires` + `requires_ref` (CM3), `emits` + `emission_json` +
  `subscriptions` (CM4), the engine-ready `definition_json` + its FNV-1a
  `definition_hash` (= the definition version), roles (+ `actor_ref`),
  case-file items (type, bounds, `design { module, stereotype,
  aggregate_root, by_identity }`), and flat plan items (kind keyword,
  performer, `execute` + `execute_ref {service, module, operation}`,
  `invokes` + `invokes_ref {service, contract, version}`, `requires` +
  `requires_ref`, milestone `emits`, `entry`/`exit` criteria with their
  on-parts — `Item`/`CaseFile`/`Event`/CM2 `Transition`/`DomainEvent` —
  and `when` if-parts, stage children, `required`). Event references keep
  the verbatim phero-ir `EventRef` JSON (`ref_json`; arm + payload
  bindings) beside their identity. All new fields are serde-defaulted /
  skip-if-empty. Trait: `ingest_case_model`/`get_case_models` (Mock upserts
  by source path and sorts; Grafeo `:CaseModel` node; CachingQuerier
  first-read-wins). **`GRAPH_FORMAT_VERSION` 16 → 17** introduced the plane
  (#873), **17 → 18** the owned-case shape (B1).
- **Hosting** (`cases::hosts::resolve_case_hosts`): the `.deploy`
  `design "<path>[#<Module>]"` binding whose resolved path (against the
  `.deploy` file's directory) is the owning design file, and whose
  `#<Module>` — when written — is the owning module, names the hosting
  component. No binding ⇒ the monolith app (`app`) is the default host.
- **Generation** (`CaseRuntimeGenerator`, Global, presence-gated — registers
  unconditionally, emits zero files without cases). The module is a
  directory, `codegraph-generate/src/cases/{mod,runtime,repository,
  migration,hosts}.rs`, and every emitted Rust/SQL body is a Tera template
  (`templates/cases/{mod,repository,migration}.tera`) so follow-up batches
  touch disjoint files; the B1 split is byte-identical, pinned by
  `cases::tests::templates_render_the_pre_split_bytes` (FNV-1a of the three
  renders captured from the pre-split emitters):
  - `src/cases/definitions/{case_snake}.json` — the lowered bytes verbatim;
  - `src/cases/mod.rs` — the static definition registry (`include_str!`,
    the machine-kernel precedent) + `CaseRuntime`, whose `new` deserializes
    every definition with `cmmn-json` and validates it with
    `CaseEngine::new` — **fail fast**: `server.rs` builds it with `?`, so a
    bad definition aborts boot naming the case, never a silently disabled
    plane. `service_with(case, repository)` exposes the validated engine
    over any `CaseRepository` (the test seam the compile gate uses);
    `start_case`/`apply_case`/`load_case`/`list_cases` run the synchronous
    engine port on `spawn_blocking` over the org-scoped store.
  - `src/cases/repository.rs` — `PgCaseRepository` implements
    `cmmn_engine::CaseRepository` (the SYNCHRONOUS port) over the app's
    Postgres: every operation is one transaction installing the #169 bundle
    (the five `app.*` GUCs + `SET LOCAL ROLE app_user`), the instance save
    is a compare-and-swap on the stored `sequence` (`RepoError::Conflict` /
    `NotFound` / `AlreadyExists`), and the projections refresh from the
    persisted snapshot inside that transaction.
  - `migrations/024000_case_runtime.sql` (static band after media):
    `platform.case_definition` (name, version = content hash, JSON),
    `platform.case_instance` (snapshot `body` JSONB + CAS `sequence` +
    `definition_version` + tenant), and the queryable projections —
    `case_plan_item` (state/kind/performer), `case_file_item` (aggregate
    references by id), `case_sentry_history` (the event log, keyed
    `(instance_id, sequence)`) — with tenant RLS on the instance and
    `EXISTS`-scoped child policies, plus the `app_user` grants.
  - App wiring, all presence-gated (flag off ⇒ byte-identical):
    `AppState::case_runtime`, `pub mod cases;` in lib.rs AND `mod cases;` in
    main.rs (the binary re-declares the module tree), and the Cargo deps
    (`cmmn-core`/`cmmn-json`/`cmmn-engine` git @ 2e39d01 + the synchronous
    `postgres` client with chrono/uuid/serde_json support).
- **Workers topology** hosts cases only on **Cloudflare Workflows** (#917,
  which supersedes the deferred Durable Objects backend). Until that backend's
  generator lands (#931), it is a NAMED rejection. See "Deployment
  projection" and "Cloudflare Workflows case backend" below.
- **Domain keys.** A design that owns cases compiles against ONE domain
  list shared with its cases: every `.mox` takes the upstream gather's
  resolved key, matched by RESOLVED location (`DomainSource.resolved`), and a
  case-only domain joins under its own key — each file is fed exactly once
  whatever spelling the design and the case use (`../model/x.mox` vs
  `./../model/x.mox`). A case-less design keeps its as-written keys
  (byte-identical).
- **Unique case names.** The plane keys a case by name
  (`definitions/{case_snake}.json`, hosting, the runtime registry), so two
  cases whose names or snake stems collide — across owning designs or within
  one — are a named hard `Error::CmmnModel` at ingest
  (`cmmn_ingest::OwnedCaseNames`), before any tree is written; re-ingesting
  one design is an upsert.
- **Cache.** `cmmn_ingest::owned_case_input_files` joins, through the owning
  `.ddd` (`artifact::collect_run_inputs`): every owned `.cmmn` (members read
  from the PARSED design, so `module m { case "x.cmmn"; }` on one line is
  found), each case's DIRECT imports (`.mox`/`.ddd`/`.actor`/`.evt`/`.dmn`)
  and every imported `.dmn`'s `logic table "<path>"` markdown. Recorded
  limits: owned cases declared in `.ddd` FRAGMENTS are not hashed (fragments
  are not hashed at all — pre-existing), and imports are followed ONE level
  (an imported `.actor`'s own imports, or another design's imports, are not
  re-walked).
- **Doctor** (`check_ddd_files`): the owned cases compile with the design
  (an unprovided member fails the design, E0417) and the reference lowering
  runs — a `PASS ddd cases — … owns N case(s)` line, or a hard `FAIL ddd
  cases` on a lowering rejection. The union-integrity gather carries every
  design's owned cases as one case artifact per design, so pherolang's case
  checks (`X0016`/`X0017`) run over real artifacts.
- **Fixtures**: `tests/fixtures/case_runtime/` carries upstream
  `examples/support` verbatim (`support.ddd` owns `support.cmmn`, Ticket
  machine, `version`/`requires`/`emits`) and the conformance lending case
  under a codegraph-authored owning `lending.ddd` (the upstream conformance
  `lending.ddd` owns nothing — the copy adds `case "lending.cmmn";`);
  `tests/fixtures/ddd/owned/` + `owned-cases.ddd.json` are the upstream
  CM1 conformance pair. `support.ddd` generates VERBATIM: since
  pherolang#482 the `NewTicket` boundary carries `refundCents`, so
  `raise(NewTicket)` maps onto `CreateTicketRequest` (the machine `state`
  and the sole business identity `ticketNo` default server-side, #913).
  The only generation copy left is lending's abstract `assess` delegation
  (`tests/case_runtime_support::patch_support_for_generation`); everything
  in `support.ddd`/`support.mox`/`support.cmmn` generates verbatim since
  #912/#914/#915/#916 and pherolang#482.
- **Gates**: `cargo test -p codegraph --test case_runtime_tests` (13: the
  upstream-golden byte equality for both owned cases, the graph mirror incl.
  every B1 field, upsert, no case node for a case-less design, `.deploy`
  hosting + the other-module negative, the generation contract incl. the
  fail-fast `?` wiring, the no-case byte identity, the owned-`.cmmn` cache
  input plus its imports and decision tables, the duplicate-case-name hard
  error, and doctor pass / missing-member E0417 hard fail) +
  `--test case_runtime_compile_tests` (the #551 pin: the emitted plane
  compiles against the real engine in a scratch crate and STARTS the lending
  and support cases over an in-memory repository) + `--test
  ddd_golden_tests :: owned_cases_compile_inside_the_design_and_match_the_upstream_golden`
  + `:: owned_case_domains_merge_by_resolved_location`
  + the owned-case leg of `pherolang_fixture_sweep` (every `.cmmn` fixture
  is owned; every owning design lowers) + the Grafeo
  `querier::case::round_trip_tests` (every B1 field) + the in-crate
  `cases::tests` + the standing canaries.
- **Executor wiring (issue #875, epic #872 C3)** — the engine's executor
  seam is keyed by the task's `processRef` (the lowering writes the
  `execute` qualified name for a service task and the `invokes` name for a
  decision task, both as `Process` compositions with `mappings: []`);
  `cases/executor.rs` (codegraph-generate, `plan_case_executors`) binds each
  reference to generated code, rendered into `src/cases/{executor,dispatch,
  operations,outbox}.rs` (+ `decisions.rs` and `decisions/` when a decision
  task exists):
  - **The async bridge — the recorded transaction-semantics decision.** The
    engine runs `TaskExecutor::execute` SYNCHRONOUSLY inside `apply` on a
    `spawn_blocking` thread; op handlers are async. The generated
    `CaseTaskExecutor` therefore answers `completed = false` ("launched")
    and records a `PendingDispatch`; the store writes it as a
    `platform.case_task_dispatch` OUTBOX row in the SAME CAS save that
    activated the task (`PgCaseRepository::with_dispatch_buffer`; a non-uuid
    case id is a hard store error, never a dropped launch). The row is keyed
    on the ACTIVATION — `(instance, plan item instance, activation
    sequence)`, the history length of the launching save — so a legitimate
    re-activation is a new row, never dropped by the idempotent insert; a
    CAS conflict on a settle discards the launches its failed apply recorded
    before re-applying. A tokio dispatcher (`cases::dispatch::spawn`,
    started by `server.rs`) claims due rows (`FOR UPDATE SKIP LOCKED`;
    `next_attempt_at` backoff; stale `running` claims reclaimed after 300 s),
    awaits the bound op in-process, then settles the task — output writes +
    `Complete` (or `Fault`) through the engine and ONE CAS save — in a
    SEPARATE transaction. **A task completes only after its operation
    committed, and no operation is ever re-invoked after it may have
    committed:**
    - nothing runs unless the plan item is still `Active`; immediately
      before the call the claim is re-fenced AND the row marked invoked
      (`op_started_at`) — a lost claim aborts the row untouched;
    - the outcome is STORED on the row (`outcome` JSONB, 3 bounded
      attempts) and the settle starts only once the store is CONFIRMED (a
      lost claim or an unstorable outcome abandons the row); a failed
      settle (or a crash after the store) settles from the stored outcome;
      a CAS `Conflict` reloads and re-applies it
      (`executor::settle_retrying`, 3 attempts);
    - a row marked invoked with NO stored outcome — a crash, an outcome that
      could not be stored, or a timed-out call — is an UNKNOWN outcome: the
      next claim faults the task **`OutcomeLost`** (recorded on the row, for
      operator attention), never a re-run;
    - only a DEFINITE transient failure (an undeclared 5xx — the op
      errored) clears the marker and retries with exponential backoff (5 s
      doubling, 300 s cap); a sixth claim faults `RetriesExhausted`
      without running; a store error loading the case counts against the
      same budget;
    - each op call has a timeout (`CASE_TASK_TIMEOUT_SECS`, default 120 s,
      below the 300 s reclaim): a timeout returns the row to `pending` with
      backoff but KEEPS the invoked marker, so the retry resolves it as
      `OutcomeLost` rather than invoking a call whose outcome is unknown;
    - every write after the claim (`touch`, `record_outcome`, `finish`) is
      fenced on `claimed_at` + `attempts`; a failed `finish` is logged and
      the batch continues.

    Residual (documented): an op whose handler COMMITS and then answers a
    5xx (e.g. a failing post-commit re-read) is retried — the dispatcher
    cannot tell it from a pre-commit failure.
  - **The outbox's tenancy**: `case_task_dispatch` carries tenant RLS
    (`tenant_isolation_case_task_dispatch`, `tenant_id =
    public.get_current_org_id()`), so the serving role reads and writes only
    its own organization's rows; the store inserts inside the #169 scoped
    save, and the dispatcher's per-row writes run in a transaction scoped
    to the row's tenant. Its ONE cross-tenant path is the `SECURITY
    DEFINER` claim function `platform.claim_case_task_dispatches(limit,
    stale_secs)` (owner rights, touches only this table, `search_path`
    pinned) — the least invasive choice: no owner connection is assumed
    (the serving pool may be `APP_DATABASE_URL`). Execute privilege: both
    definer functions REVOKE `EXECUTE` from `PUBLIC` (a function's default
    grant) and from `anon`/`authenticated`/`api_key` where they exist (the
    PostgREST roles on Supabase); only `app_user` — the app's own dispatcher
    connection, never a tenant's SQL — may call them. **Live gate**: `cargo
    test -p codegraph --test case_outbox_runtime_tests -- --ignored
    --nocapture` (CI `test-ops-integration`, `just ops-case-outbox`)
    generates the fixture with the current generators, applies the set,
    re-applies the case band twice (idempotent), and asserts — as `app_user`
    — tenant-B rows invisible / not updatable / not insertable for org A,
    the claim crossing tenants while honouring `next_attempt_at`, a fresh
    claim not reclaimed and a stale one reclaimed (attempts counted), two
    concurrent claims disjoint (SKIP LOCKED), the key check (active true;
    revoked / expired / foreign-org false), and the execute privileges.
    Mutation-checked: a permissive policy and a dropped `REVOKE … FROM
    PUBLIC` each fail it. Runs on plain `postgres:16` too (the GateDb
    prelude supplies the Supabase roles).
  - **The op callable**: every service-op handler's body is extracted into
    `pub async fn service_op_{snake}_exec(state, api_key_info, headers,
    <path ids>, body)` and the axum handler is a thin wrapper
    (`templates/api/handler/service_op.tera`, the `exec_*` strings on
    `PathExtractors`, now `api/handler/path_extractors.rs`). **Accepted
    delta for service-op apps WITHOUT cases**: every service-op handler of
    every app now renders as the wrapper + `_exec` pair (behavior-
    preserving — enumerated by the `handler_matrix` re-bless: a pure
    insertion in `root_service_ops`, `service_ops_child_roles` and
    `grandchild_full_crud_with_service_ops`; the `_exec` fns are never
    OpenAPI-registered). `executeRef` resolves to the route through
    `routes_for_entity`; the record of an item-addressed route is the ONE
    single-valued case-file item whose class resolves to the bound entity;
    the body carries the case-file items named like the op's parameters.
  - **Automated tasks are executor-owned**: the case API refuses
    `complete` AND `terminate` on a plan item with an executor binding
    (service/decision tasks) with 409 — a manual complete would skip the
    bound operation, a manual terminate would race the dispatched one
    (`item_action_on`; scratch pin
    `the_case_api_refuses_to_complete_or_terminate_an_automated_task`).
    `activate` stays (it is what launches a non-`auto` task).
  - **The principal (#875 × #874).** A task launched by a case route
    records its LAUNCHER on the outbox row (`launcher_actor`,
    `launcher_user_id`, `launcher_api_key_id`, `launcher_role` — B2's
    `CaseStamp.launcher`, the session as the route's gate saw it; the org is
    the row's tenant). The route builds its service through
    `CaseStore::executing_repository` (`CaseContext::executing_service`), so
    the launches and the stamp land in the SAME pooled save transaction. A
    dispatcher SETTLE is stamped with the settled task's launcher
    (`dispatch::settle_stamp`, `CaseRuntime::settle_on_store`), so a task the
    settle activates inherits it — a chain runs as its launcher. At dispatch
    time the launcher is RE-VERIFIED (`outbox::verify_launcher`: an API key
    still active, unexpired and of the org — `SECURITY DEFINER
    platform.case_launcher_key_active`, since `api_keys_private` is closed
    to the serving role; a JWT user re-resolved through the middleware's own
    `public.resolve_jwt_context` into the same org, its CURRENT role
    replacing the recorded one); a launcher that no longer qualifies faults
    the task **`LAUNCHER_REVOKED`**. The op then runs AS that principal
    (`executor::invocation_principal` → `operations::session`), so its
    authorize fn, actor-policy gates and RLS scopes apply exactly as for the
    launcher; a launcher lacking the op's capability gets the route's 403,
    which FAULTS the task (`FORBIDDEN`). Service-op action routes mount NO
    route-level `require_permission` layer (`router.tera` adds no
    `.guard(...)` to `/actions/{op}`): the authorize fn inside `{op}_exec`
    is their whole gate, so nothing route-level is skipped by the in-process
    call. A task with no launcher anywhere in its chain (an engine-only
    activation with no stamped save, e.g. future timers) runs as the case
    plane's SYSTEM principal — since #877 only through its enumerated Cedar
    permits (see "Cedar case authorization"): a capability-gated operation
    faults `SYSTEM_FORBIDDEN` instead of riding the API-key arm.
  - **Throws → Fault**: a failed call whose envelope code is in the op's
    `throws` (prelude `NOT_FOUND`/`CONFLICT`, declared variants via
    `ddd::errors::declared_error_defs`) faults the task with the DECLARED
    name; other 4xx fault with their code. The error name is recorded on
    the outbox row (`error_name`, `error_message`) with `fault_sequence` —
    the fault's history sequence, joinable with `case_sentry_history`.
  - **Decision tasks**: the case's gathered `.dmn` models (+ `logic table`
    markdown) now ride the graph (`CaseModelGraph.decision_models`, plan
    item `decision_inputs`/`decision_outputs`/`decision_model`;
    **`GRAPH_FORMAT_VERSION` 18 → 19**; an unreadable model or table is a
    hard ingest error naming the file) and embed under
    `src/cases/decisions/`, pinned to the `invokesRef` contract; the
    generated app gains `phero-ir` + `phero-backend-dmn` (the dsntk fork)
    only when a decision task exists, and `CaseRuntime::new` builds every
    engine at boot (fail fast). Because the lowering emits NO input/output
    mappings, the executor cannot see the case file inline, so decisions
    ride the same outbox: the dispatcher evaluates the service against the
    case file loaded at settle time (`inputs` items by name; re-evaluated on
    a conflict reload — no side effect) and writes the result to the
    `outputs` items (a single output takes the whole value) plus the
    completion in ONE save.
  - **Pre-generation refusals** (`ValidationPass::check_case_executors`,
    check `case_executor`, Error; planned with the generation route context
    — topology and API-key modes from the run's options): no
    `executeRef`/`invokesRef`; an op not in the design graph, `protected`,
    binding no entity, or emitting no route; a 501 seam (abstract /
    unlowerable op — it would fault on every run); an aggregate child op, or
    ANY op of an entity whose route nests under a parent (the `_exec`
    callable takes the parent/grandparent ids, which no case-file item
    supplies); an item-addressed op with zero, several, or a multi-valued
    case-file item holding its record; an unresolvable `throws` entry; a
    decision model not gathered or an input/output naming no case-file
    item. Checked under workers too: the Cloudflare Workflows backend binds
    the same task table (#932).
  - **Fixtures**: the verbatim `raiseRefund` (pherolang#465) carries a
    statement body that lowers since #912/#915 and binds `Ticket` through
    its `RaiseRefund` capability, so the System principal never invokes it
    (a launcher must); lending's `assess` is abstract, so the generation
    copy designs `Borrower` with a repository and makes `assess` its
    `findById` delegation (`tests/case_runtime_support`). Non-`auto`
    process tasks land `Enabled`: their activation (B2's `activate` route)
    is what launches them.
  - **Gates**: `cargo test -p codegraph --test case_executor_tests` (node-
    free: the binding table, the `_exec` calls, the embedded model, the
    outbox + dispatcher wiring, and the planner's refusals over the fixture
    graph — none for the generation copy, a named one for a 501 seam and
    for a nested child entity's op, the verbatim abstract op's seam
    refusal, an unbindable op; the launcher-recording SQL, the route stamp
    and the `invocation_principal` call) + `--test case_runtime_compile_tests` (the scratch crate runs
    `tests/fixtures/case_runtime/execute_tasks.rs` over the real engine +
    dsntk: a launch that completes only on settle, idempotent re-settle, a
    CAS conflict reloaded and re-applied, the stored-outcome JSON
    round-trip, the backoff curve, a declared `NotFound` fault with its
    history sequence, the invocation principal (launcher vs system), a
    launcher's 403 faulting the task, the decision's "approved at the desk"
    outcome written to `assessment`, and — `launcher_tasks.rs`, through the
    REAL case routes — a task launched by an `activate` action recording the
    acting session as its launcher, a dispatcher settle stamped with that
    launcher (chained launches inherit it), and the 409 on a manual
    complete/terminate of an automated task; the conflict test also pins
    that the conflicting apply's launches are discarded) + the node-free
    pins on the fence/marker/`OutcomeLost`/`LAUNCHER_REVOKED`/timeout
    emission, the outbox RLS + `SECURITY DEFINER` claim, the activation key,
    and the generated `phero-*` rev == the workspace pin + `--test
    service_ops_compile_gate -- --ignored
    generated_app_with_case_executors_compiles` (the whole app, operation
    seam against the real handlers; its first run caught `main.tera`
    declaring `mod cases;` only in the admin-CLI branch — the binary
    re-declares the module tree, so every CLI-less case app failed E0433;
    fixed) + `handler_matrix_tests` (re-blessed: the `_exec` extraction is
    a pure insertion in the three service-op permutations).
  - **Upstream gaps (recorded for pherolang)**: the reference lowering
    emits decision tasks as `Process` compositions with `mappings: []` —
    lowering `DecisionTaskBinding.inputs/outputs` to engine mappings would
    let the evaluation move inline into the executor; service tasks carry
    no input mapping either, so an op's body is assembled by matching its
    parameter names to case-file item names (a codegraph convention, not a
    modeled mapping). Codegraph-side: application-scope `.ddd` errors fold
    only into domains named like a hosting module (`desk` ≠ `support`), so
    a declared `TicketAlreadyResolved` is unreachable from the support
    domain's `throws`; a live Postgres round-trip of the outbox/dispatcher
    is a recorded follow-up (the SQL is emission-pinned).
- **Deferred (recorded)**: C4–C9 (C2, the case API, landed — below; C3, the
  executor wiring, landed — above;
  lifecycle events, enforced authorization, deployment projection, audit,
  scenario tests, instance versioning); `.dmn` graph ingest (#671); `.ddd`
  fragments' owned cases (the design front door compiles the root only, as
  before); a live Postgres round-trip gate for the store (the compile gate
  proves the repository compiles and the engine starts; the SQL is pinned
  by emission and `public.get_current_org_id()` is the platform helper's
  own contract).

### The case API: routes, worklist, history, the gate seam (issue #874, epic #872 C2)

The embedded runtime becomes an HTTP surface people act on, following the
#590 service-op lowering contract (capability-gated routes, the shared error
vocabulary, OpenAPI + hurl pinned). Presence-gated with the rest of the case
plane: no owned case ⇒ none of it is emitted (pinned by
`a_run_without_cases_emits_no_case_api`).

- **Routes** (`src/cases/routes.rs` ← `templates/cases/router.tera` +
  the `router/{core,handlers}.tera` fragments (the 500-line template budget), nested
  by `server.tera` at `/api/{v}/cases` beside `/reports`, behind the auth
  middleware): `POST /{case}` (201; an optional `{"case_file": {…}}` body is
  applied as `CaseFileCreate` actions right after the start — an unknown
  item is a 422), `GET /{case}/{id}` (state, plan items with kind/state/
  performer/claim, milestones, case file), `GET /{case}/{id}/history`,
  `GET /worklist`, `POST /{case}/{id}/items/{item}/{claim|start|complete|
  terminate|activate}`, `POST /{case}/{id}/discretionary/{item}/plan`.
  `{item}` is the plan-item NAME (its engine definition id), resolved to the
  live (first non-terminal) instance. `start`/`activate` both apply
  `CaseAction::Start` (CMMN `manualStart` from `Enabled`); an `auto;` item
  never waits `Enabled`, so activating it is the engine's 409. `plan`
  resolves the engine's own `planning_options` (the active context the
  discretionary item can be planned into) — none ⇒ 409.
- **The core is synchronous and test-drivable**: every handler is a thin
  `spawn_blocking` wrapper over a `*_on(&CaseContext, …)` function
  (`CaseContext { runtime, store, info }`) — the engine port is synchronous.
  `src/cases/store.rs` (`templates/cases/store.tera`) is the store seam
  (`CaseStore`: the stamped engine repository, `upsert_definition`, `claim`,
  `claims`, `worklist`, `history`); `CaseRuntime` implements it over
  `PgCaseRepository`, tests inject an in-memory store.
- **The gate seam** (`src/cases/authz.rs` ← `templates/cases/authz.tera`,
  planned by `codegraph_generate::cases::authz::case_authz_plan`): ONE
  function, `cases::authz::authorize(verb, case, item, &ApiKeyInfo) ->
  Result<(), AppError>` — unknown case/item 404, denial 403 naming the
  capability or role. v1 is **capability membership**, resolved at
  generation time from the SAME policy plane the service-op gates read
  (`PolicySurface::from_graph` + `resolve_effective_permits`, forbid wins,
  the BaseJump role → actor mapping `basejump_role_actors`): start needs the
  case's `requires`; item verbs need the item's `requires` AND that the
  session PERFORMS the item's performer role — its mapped actor is the role's
  `actorRef` or extends it transitively (`Manager extends Agent` performs a
  `triage as Agent` role); read/history need participation (holds the case
  capability or performs a case role). `api_key_mode = "bypass"` (default):
  keys pass every gate (RLS still scopes); `"agent"`: keys hold the
  agent-admitted permits and perform every case role. **Fail closed**: only
  an UNCONDITIONAL permit counts as held — a capability a role reaches only
  through `when`-guarded grants was a 403 in B2. **Superseded by #877**:
  the body is now Cedar (see "Cedar case authorization" below) — grant
  `when`s evaluate over the case file, `never_both` is enforced statically
  AND per instance from the sentry history; `authorize` gained a `facts:
  &CaseFacts` argument. API-key bypass is unchanged.
- **The cases' `.actor` imports reach the graph**: `ingest_owned_cases`
  merges each owned case's `.actor` imports (`ifml_actor_import::
  resolve_actor_models` + the new `merge_actor_models`) and ingests them via
  `ingest_actor_policy`, each file once per run (`OwnedCaseNames.
  actor_files`). The graph carries ONE policy node (Grafeo MERGE+SETs it,
  the mock replaces it), so every policy source — the IFML imports and each
  owning design's cases, in either order — writes through
  `ifml_actor_import::ingest_actor_policy_merged`: the stored node is
  unioned with the new one (blocks, `never_both` groups compared as sets,
  purposes, delegations — deduped) and a grant the graph already carries
  (actor, capability, effect, `when`, session kind) is not inserted again.
  Without it a case's policy silently dropped the IFML pass's `never_both`
  groups and with them the service-op SoD gates (pinned both orders by
  `case_api_tests :: an_ifml_never_both_survives_the_case_policy_ingest` /
  `a_case_never_both_survives_a_later_ifml_policy_ingest`, over Grafeo). Before #874 a case-only policy never reached the graph
  (only `.ifml` imports ingested policies), so every case gate would have
  denied every human session.
- **Store**: the migration's appended block adds `case_plan_item.claimed_by`/
  `claimed_at` and `case_sentry_history.actor`/`action` (idempotent `ADD
  COLUMN IF NOT EXISTS`) + a worklist index. The projection refresh now
  UPSERTS plan items (claims survive every save; rows for vanished instances
  are deleted) and the history is append-only (`ON CONFLICT (instance_id,
  sequence) DO NOTHING`), each appended row stamped with the acting session
  (`user:<id>` / `api_key:<id>`) and the case verb (`PgCaseRepository::
  with_stamp`). Claims: only an `Enabled`/`Active` human task, unclaimed or
  already the actor's (idempotent); another session's claim answers 409 on
  claim/start/complete/terminate. **Decision**: a human task claimed by one
  session cannot be started, completed or terminated by anyone else (409);
  an UNCLAIMED task may be acted on by any session the gate admits (claiming
  is optional). The route fast-fails, and the store enforces the claim
  INSIDE the save transaction: a stamped action carries
  `CaseStamp.claim_guard` (the targeted item instance), and
  `PgCaseRepository::save` locks that `case_plan_item` row (`FOR UPDATE`)
  before the CAS write and refuses another actor's claim (a
  `CLAIM_HELD`-marked store error the routes answer 409) — never
  check-then-act. The item instance a route acts on is deterministic: a
  non-terminal instance the caller has claimed, else the first non-terminal
  one, else the first, in creation order (`plan_items` is an
  insertion-ordered `IndexMap`).
- **Atomic start**: the case starts and its `case_file` seed is applied IN
  MEMORY (`CaseEngine::start` + `apply`), then ONE create-style save
  persists it — a failing seed leaves no half-seeded case.
- **Connection pool** (`src/cases/pool.rs` ← `templates/cases/pool.tera`):
  `CasePool` (a `Mutex<Vec<postgres::Client>>`, no new dependency), built
  once in `CaseRuntime::new` and sized by `CASE_DB_POOL_SIZE` (default 8
  idle clients); connections open lazily, every store call runs through
  `CasePool::with_client`, and a client whose operation failed is dropped,
  never reused. The worklist is every `Enabled`/`Active`
  human (`User`) task the caller may complete (the same `authorize`
  predicate), across the organization's instances.
- **Errors**: `ServiceError::CaseNotFound`/`RepoError::NotFound`/
  `TransitionError::UnknownInstance` → 404; `CaseExists`/`RepoError::
  Conflict`/`AlreadyExists`, `EngineError::{Transition, CaseNotActive,
  Planning, Timer, UserEventOnNonUserListener, TaskMapping}` → 409;
  `EngineError::Expression` → 422 (an if-part cannot evaluate over the case
  file the request supplied); `EngineError::UnsupportedTask` → 501 (an
  automated task with no executor — epic #872 C3 wires them);
  `DidNotQuiesce`/`Definition`/`DefinitionMismatch`/`TimerDuration` → 500
  (definition defects: a retry cannot succeed, so 409 would mislead). The
  match is exhaustive — a new engine error is a compile error, never a
  silent 500. `service_with` failures are 404 only for an unknown case name,
  otherwise 500. Discretionary planning matches the item by its definition
  id only.
- **OpenAPI**: `OpenApiContext.cases` / `PerDomainOpenApiContext.cases`
  (`OpenApiCase { name, module }`; the domain document registers the cases
  its module owns; empty under the workers topology) register the six paths,
  the nine schemas and a `cases` tag in `openapi_all.tera` /
  `openapi_domain.tera` (whitespace-neutral `{% if %}` blocks — no case ⇒
  byte-identical documents).
- **hurl** (`hurl/{70+i}_cases_{case_snake}.hurl` ← `templates/hurl/
  cases.tera`, `cases::hurl`): start 201 (capture) → read → (activate every
  manual stage on the way) → worklist → claim → start (if the task waits
  `Enabled`) → complete 200 → the illegal repeat 409 → unknown id 404 →
  history. Never a guessed status: `first_human_task` walks the LOWERED
  definition from the root stage through children with no entry criterion
  and a decidable manual-activation rule (`spec::entry_activation`: absent or
  `true` ⇒ `Enabled`, `auto;` = `false` ⇒ `Active`, any condition ⇒
  undecidable); a case with no reachable human task (support: `Assessment`
  enters on `ticket.create`) keeps start/read/worklist/404/history and names
  why the task legs are omitted. Under `api_key_mode = "agent"` a key not
  holding the case capability pins only the start 403.
- **Gates**: `cargo test -p codegraph-generate --lib -- cases::authz` (3:
  an unconditional permit is held, a conditional-only permit is not — the
  #877 denial text rendered —, a `never_both` holder is denied while key
  bypass stays) + `cargo test -p codegraph --test case_api_tests` (13, node-free — incl. the
  review hardening pins: in-transaction claim guard, atomic start, the pool,
  exhaustive engine-error mapping, and the merged policy in both orders:
  routes + server nest + error mapping, the gate's capability/performer
  resolution through `actorRef` + `extends`, the case policy reaching the
  graph, the claim/history store shape, OpenAPI registration, the hurl
  contract's leg order for both fixtures, and the no-case run carrying no
  case API) + `--test case_runtime_compile_tests` (the #551 pin, extended:
  the emitted `authz`/`store`/`routes` modules compile against the REAL
  `scaffold/error.tera` envelope with an OpenAPI probe over the real
  handlers, and a scratch test drives start → activate → worklist → claim →
  start → complete → illegal repeat 409, another session's claim 409,
  unknown instance/item/action 404, a capability 403, the fail-closed 403
  for a manager holding `RaiseRefund` only via Agent's `when` grant, the start body's case
  file and discretionary planning over an in-memory store) + the in-crate
  `cases::spec`/`cases::hurl` KATs + `cases::tests` (the B1 byte-identity
  pins, re-pinned for the store/migration/module changes — see below).
- **Re-pin (B1 `templates_render_the_pre_split_bytes`)**: the three FNV pins
  moved deliberately — `mod.tera` gains the three `pub mod` declarations,
  `repository.tera` the stamp field/`with_stamp`, the UPSERT/append-only
  refresh and the claim/claims/worklist/history reads (the `repository_reads.tera`
  fragment), `migration.tera` the
  appended claim/actor block. No other generated output moves for a
  case-less model.
- **Deferred**: a live Postgres/HTTP gate for the case routes (the compile
  pin drives the core over an in-memory store; the SQL is emission-pinned);
  the discretionary item's `authorized_roles` (the lowering emits none today);
  claim release/reassignment; paging the worklist; `platform.case_definition`
  is a GLOBAL upsert (keyed by case name, not tenant — the embedded
  definitions are identical across tenants, but the row is written by every
  start; a per-deployment seed is the follow-up); the hurl case band numbers
  `70 + index` with no collision check against hand-authored contracts or a
  case count past 19 (the `80_`/`90_` hand-authored precedent).

### Case lifecycle + events (issue #876, epic #872 C4)

A case reacts to the domain instead of polling it, and publishes what it
achieves. Planned by `codegraph-generate/src/cases/events.rs`
(`plan_case_events`), rendered into `src/cases/events.rs`
(`templates/cases/events.tera` + `events/consumer.tera`) — always emitted
with the case plane, its tables empty when nothing applies.

- **Aggregate triggers.** Every aggregate a case-file item holds BY
  IDENTITY (`CaseFileDesignNode::by_identity`, CM2; class → schema through
  `schema_title_for_class`) gets ONE pre-rendered block in its command
  plane's shared update body (`CommandContext.case_trigger`,
  `render_trigger_block`, slotted before the producer publish block and the
  commit in `templates/ddd/command_update.tera`). The CRUD `PUT` and every
  machine-transition service op route through that body, so both fire.
  **Only `update` triggers**: create, delete and the domains.toml
  `workflow_action` transitions (`workflow_service.transition`) do not. The
  block runs the emitted `cases::events::aggregate_change_sql` — a
  `pgmq.send('case_runtime_events', jsonb_build_object(…))` carrying the
  aggregate type, id, tenant and version (the row's `updated_at`, read in
  the same transaction) and NO payload — so the message commits with the
  write (the outbox, at-least-once). A state-observed machine transition is
  lowered UPSTREAM to a case-file `update` on-part plus the FEEL state test
  (pherolang#452), so the update IS the transition. Gating: monolith only
  (the case plane); SeaORM only — a cornucopia monolith prints a named
  WARN instead; an entity no case holds renders byte-identical.
- **The consumer** (`CaseRuntime::drain_case_events`, spawned by
  `cases::events::spawn` from `server.rs`): `pgmq.read` (with `read_ct`),
  then per message: RE-READ the aggregate row under the message tenant's
  #169 scoped session (`to_jsonb` of the row; soft-deleted or invisible =
  nothing to apply — the payload is never trusted), find the ACTIVE
  instances whose case-file item holds the id (`case_file_item.value` = the
  id or `value->>'id'`; suspended/completed/terminated/closed cases are not
  updated), and apply `CaseFileUpdate` with the row's STORED features under
  their model names — the column through the DTO plane's `resolve_field`
  (`stored_feature_columns`: a scalar `refers vendor` reads `vendor_id`
  back as `vendor`, a `…Code` codelist its `status_code` column back as
  `statusCode`; collections, contained VOs, composite/media wrappers are
  not copied) — plus `id`. Applied as the SYSTEM session: history rows
  carry the actor `system:event:<Aggregate>`; the ONE system-session call
  site is `cases::events::apply_as_system`, which asks the Cedar case gate
  FIRST (`authz::authorize_system(SystemAction::CaseFileUpdate, case,
  item)`, #877 — the System principal's enumerated permit covers exactly
  the by-identity items the consumer observes). A denial applies nothing
  and dead-letters the message with the reason (a denial beside a
  transient failure rides the attempt budget instead).
- **Exactly-once effect.** The delivery's ledger row `(msg_id,
  case_runtime_events:<instance>)` (`platform.event_consumption`) and the
  item's version marker (`platform.case_file_version`, a guarded
  `ON CONFLICT … WHERE version < EXCLUDED.version`) are written by
  `record_consumption` INSIDE the case save (`PgCaseRepository::
  with_consumption`), so a delivery is consumed exactly when its update
  commits; a duplicate or an older version refuses the save
  (`ALREADY_CONSUMED` / `STALE_VERSION`) and counts as unchanged. A
  pre-check skips consumed deliveries and messages/rows not newer than the
  marker; an unchanged value is skipped — a replay or out-of-order
  delivery changes nothing. A message is deleted (`pgmq.delete($1::text,
  $2::bigint)`, #825) only once every target is handled. **Dead letters**
  (`case_runtime_events_dlq`, the #611 `_dlq` metadata shape, send + delete
  in ONE transaction): at once for a message that can never succeed
  (unreadable, a nil organization, an unobserved aggregate), and once
  `read_ct` reaches `CASE_EVENTS_MAX_ATTEMPTS` (default 5) for a transient
  failure. The ledger's own rows are swept past
  `CASE_EVENTS_LEDGER_RETENTION_DAYS` (default 30) every poll.
- **Emissions.** `PgCaseRepository::save` calls
  `events::publish_emissions` inside its transaction after the projection
  refresh: the history the save appends (from `expected_sequence`) is
  scanned for `PlanItemOccurred` (a milestone `emits`) and `CaseCompleted`
  (the case `emits`), and each event is `pgmq.send`-ed to every queue of the
  ingested `.evt` channels publishing it (`events_{channel}`), else to the
  case plane's own `case_emissions` queue (a generation WARN names it). The
  envelope is the native events-plane shape (or CloudEvents 1.0 under
  `event_envelope = "cloudevents"`, with a deterministic
  `<instance>:<sequence>:<event>` id) plus `emission: "outbox"` (the EV3
  contract) and the case identity; the payload is the case-file snapshot.
- **Migration** `024100_case_events.sql` (`case_events_migration`, emitted
  only when a case observes an aggregate or emits; `024000_case_runtime.sql`
  stays byte-stable so an applied app never hits checksum drift). It
  RAISEs, by name, when pgmq is missing; creates the trigger queue, its
  DLQ and every emission queue (the `.evt` channel queues too, so an
  emission never targets a missing queue); the ledger + version-marker
  tables (marker under tenant RLS); the two `case_file_item` lookup
  expression indexes; and `app_user` grants of SELECT/INSERT/UPDATE/DELETE
  on those queues only (the serving role is producer AND consumer — the
  drain runs on the app's connection — so it needs send, read and delete,
  but never TRUNCATE/REFERENCES/TRIGGER). A **sqlite** target with case
  events is a named run-path refusal (no pgmq). The internal queue names
  cannot collide with a domain or channel: the events plane only creates
  `events_*` queues.
- **Host-raised listeners (pherolang#452)**: a bare `.evt` event on-part,
  a machine-transition on-part the case file cannot observe (not
  `soleEntry`) and a domain-event on-part LOWER upstream to generated `User`
  listeners (`on_event_<E>`, `on_transition_<item>_<t>`,
  `on_domain_event_<item>_<E>`). The ingest mirrors upstream's wiring table
  (`phero_backend_cmmn::external_listeners_owned`) verbatim onto
  `CaseNode.listeners`, the one naming source. A graph carrying external
  on-parts but no table predates format 25 and is refused as stale.
  - **What the in-host runtime raises.** Planned by
    `cases::events::plan_listeners` into `PlannedListener`s and rendered as
    `LISTENERS`. Every listener needs its case-file item to hold a generated
    entity by identity (an observed `AggregateTrigger`).
    - A **domain event**: every emitting operation (`<Service>.<op>`) must
      route on that aggregate, addressed by its record id. The op's handler
      wraps its execution block (`events::wrap_with_signals`, attached in the
      handler post-pass) and, once the response is a success, sends
      `CaseSignal::DomainEvent` on `case_runtime_events`
      (`signal_domain_event`).
    - A **machine transition**: its machine field must be a stored column of
      the aggregate. The update transaction (`ddd/command_update.tera`)
      captures the field BEFORE the write (`machine_state_sql`) and, after it,
      sends `CaseSignal::Transition` only when the field moved
      (`aggregate_transition_sql`).
  - **The consumer** (`raise_listeners`) raises every listener the signal
    matches. A transition matches on the field, its target and one of the
    on-part's source states.
    - It raises with `CaseAction::UserEvent` on every ACTIVE instance holding
      the aggregate, as the System principal, behind an enumerated
      `raise_listener` Cedar permit (`CaseCedarPlan.system_listeners`).
    - The ledger row is keyed `(msg_id, case_runtime_events:<instance>:<listener>)`
      and written in the same save, so a redelivery raises nothing twice.
    - A listener not waiting (already raised, or its stage not entered)
      changes nothing.
  - **Still named refusals** (`ValidationPass::check_case_events`, check
    `case_events`, Error; doctor prints the graph-free subset,
    `events::listener_refusals`, as `FAIL case events — …`):
    - A bare `.evt` event listener. The in-host events plane delivers `.evt`
      events only to the consumers its subscriptions declare, and the
      monolith drain does not spawn for `.evt`-only apps.
    - Every listener under the workers topology (the Workflows edge).
    - A domain event whose operation is protected, unbound, child-scoped,
      collection-level or a 501 seam.
    - A transition another trigger shares (same source, same target): the
      signal names states, not triggers.
  - **Recorded.**
    - The domain-event signal is sent after the operation, outside its
      transaction: a crash in between loses it. An in-transaction enqueue
      for the writing arms is the follow-up.
    - The transition capture is SeaORM-only, like the aggregate trigger; a
      cornucopia monolith keeps the existing warning.
  - NOT expressible upstream at all (no IR on-part, so nothing to refuse): a
    repository-SAVE on-part distinct from a case-file update.
  - **Fixtures.** `support.cmmn` / `support.case.json` are upstream's
    verbatim again (the `RefundRaised` milestone). The Workflows edge tests
    strip `RefundRaised` (`case_runtime_support::strip_refund_raised`).
    `patch_support_for_transition_listener` adds a `reassign` self-loop and a
    `Claimed` milestone on `ticket.claim`.
  - **Gates.**
    - `cargo test -p codegraph-generate --lib -- cases::`
    - `--test case_events_tests` (domain-event and transition emission, the
      shared-edge refusal)
    - `--test case_workflows_tests` (the edge refusal)
    - `--test case_runtime_compile_tests` (scenarios raise `User` listeners:
      `ItemKind::UserListener`)
    - `--test service_ops_compile_gate -- --ignored
      generated_app_with_case_executors_compiles` (the handler wrapper and the
      transition capture compile)
    - `--test case_events_runtime_tests -- --ignored` (live: the signal
      raises `RefundRaised` once; a real move raises `Claimed`; a self-loop
      sends nothing)
  - **Record.** `docs/tdd/452-case-listeners.tdd.md`.
- **Case start on the aggregate's creation (issue #910, pherolang#463
  `start on <item>.create;`)**: read from each case's verbatim phero-ir
  `CaseDef` (`case_def_json`, no format bump) by
  `cases::events::create_start_item`. The aggregate's CREATE transaction
  enqueues `aggregate_created_sql` (the change message plus `created:
  true`, before the commit — `CommandContext.case_start`, same
  monolith/SeaORM gating as the update trigger); the consumer's
  `start_cases` re-reads the row, asks the Cedar gate
  (`SystemAction::StartCase` — the System principal's one enumerated
  `start_case` permit per start item), starts the case on its LATEST
  definition with the start item seeded IN MEMORY, and persists it with
  ONE create-style save under the deterministic
  `start_instance_id(case, aggregate_id)` — a redelivery finds it stored
  (`AlreadyExists` → unchanged): exactly one start. A start on a machine
  transition or a domain event is a WARN (v1 starts on creation only).
  The seed is the aggregate's STORED features; the host supplies the rest
  of the case file through the case API's `PUT /cases/{case}/{id}/
  case-file/{item}` (created when absent, updated otherwise; gated by the
  case's start authorization over the instance; same CAS as every action).
- **Gates**: `cargo test -p codegraph-generate --lib -- cases::events`
  (planner KATs: both refusals, the fallback queue, the `resolve_field`
  projection incl. `statusCode`/`vendor`) · `cargo test -p codegraph
  --test case_events_tests` (node-free: the trigger inside the update
  transaction with no payload, only held aggregates carry it, the tables,
  channel resolution + queue creation with `.evt` ingested, the new band
  vs the byte-stable runtime band, the sqlite refusal, both upstream gaps
  as named run errors) · `--test case_runtime_compile_tests` (the #551 pin:
  `events.rs` compiles and its pure surface runs) · `--test
  case_events_runtime_tests -- --ignored` (live, CI `test-ops-integration`
  + `just ops-case-events`; the drive is
  `fixtures/case_runtime/events_drain.rs`: a real ticket row updated in one
  app_user transaction with the emitted trigger statement → re-read →
  `TicketSettled` occurs → `TicketResolved` in the outbox; a terminated
  case untouched; replay, out-of-order and ledger redelivery change
  nothing; poison and the attempt budget dead-letter) · the command-plane
  block compiles in the whole app through
  `service_ops_compile_gate::generated_app_with_case_executors_compiles`.
- **Deferred**: event payload bindings for case emissions (the snapshot is
  v1); `.evt` subscriptions → consumers (upstream EventOnPart); triggers on
  create/delete/`workflow_action` and in the cornucopia command plane;
  updates to a suspended case (skipped, not queued for resume); an
  entity-declared `version` column as the guard (codegraph emits none —
  `updated_at` is the version; a table without it has no guard and relies
  on the ledger + equal-value skip); multi-valued by-identity items (the
  lookup matches single values); doctor parity for the pgmq requirement
  (doctor holds no graph — the migration RAISE and the run-path sqlite
  refusal are the checks).

### Cedar case authorization (issue #877, epic #872 C5)

The case gate (`cases::authz::authorize`, the B2 seam) is now evaluated by
the REAL Cedar engine: the generated app links `cedar-policy = "~4.15"` (emitted Cargo, gated on
cases; the compile pin evaluates against exactly that requirement and
`case_runtime_compile_tests::the_emitted_cedar_pin_is_the_tested_one`
fails on a drift) and embeds TWO SEPARATE policy sets, each parsed once and
validated at boot (`CaseRuntime::new` → `authz::validate_policies`, fail
fast — `CaseRuntimeError::Policies`): `src/cases/actor_policies.cedar`
(evaluated ONLY for capability holds) and `src/cases/case_policies.cedar`
(case verbs, exercised capabilities, the System principal). Nothing an
actor policy splices verbatim (`cedar { … }`, e.g.
`permit(principal, action, resource);`) can reach a `Cases` action or the
System principal. The two layers:

- **The actor policy, upstream's lowering.** At ingest
  (`cmmn_ingest::owned_case_cedar`) every `.actor` the owned cases import is
  lowered through `phero_backend_cedar::generate(&ActorModel,
  &domains_model)` — the ONE upstream Cedar lowering — and the `<Block>.cedar`
  text rides `CaseModelGraph.cedar_policies` (one per block, first wins);
  generation splices it verbatim. **`GRAPH_FORMAT_VERSION` 20 → 21** (a warm
  pre-#877 cache would carry no policy set and every capability would deny;
  artifact kit fixture `graph_document_v21.md`). An upstream refusal (a
  session-kind grant, a `when` outside Cedar's decidable subset) rides
  `CaseModelGraph.cedar_refusal` and is a HARD pre-generation error
  (`ValidationPass::check_case_authorization`, check `case_authorization`;
  the generator refuses too) — never a policy-less gate. Also refused,
  named: an `actors` block named `Cases` (the case-action namespace), and
  one block declared by two policy files with DIFFERENT content (keeping
  either would drop the other's grants and forbids; identical content
  dedupes).
- **The case-action policies, codegraph's.** Upstream has no case-level
  Cedar (it knows actors and capabilities, not CMMN verbs), so codegraph
  emits them behind ONE function, `cases::cedar::case_action_policies`
  (namespace `Cases`): per case verb (`start_case`, `read`, `history`, and the
  item verbs `claim`/`start`/`complete`/`terminate`/`activate`/`plan`) a
  permit naming the actor types that perform the item's role (`Role.actorRef`
  + every `extends` descendant — upstream's exact-type `is` convention),
  guarded by `context.held.contains(<requires>)` — an unknown role, or one
  binding no actor, is performed by NOBODY (fail closed; B2 treated an
  unbound role as performed by everyone); participation permits for
  performer-less items and reads (a case role, or the case capability);
  static `never_both` forbids over `context.granted`; per-instance
  `never_both` forbids over `context.completed`; the `exercise` permits +
  forbids a dispatched operation's launcher is checked against; and the
  System principal's enumerated permits. Comment lines fold newlines, and
  every name `authz.tera` renders into a Rust string literal must be in the
  identifier/path alphabet (a named generation error otherwise). Every forbid carries an `@reason` annotation the gate
  returns as the 403 message.

**The decision** (`authz::decide`, the generated `authz/decide.tera`): a
session evaluates as the Cedar actor types its BaseJump role maps to
(`basejump_role_actors`; a role mapping to none is a plain `Cases::Session`,
which only unscoped permits admit). (1) For each capability the target
requires, the session HOLDS it when some type is permitted
`Block::Action::"<Capability>"` on the **bound record** — the ONE case-file
item whose type is the capability's class (`RECORDS`), its JSON value's
booleans/integers/strings as the resource's attributes. Grant `when`
guards are therefore real Cedar conditions over the case file
(`permit RaiseRefund when (refundCents > 0 && refundCents <= 5000)` admits a
start seeding a ticket with `refundCents: 100`, denies `0`/`6000`). **Fail
closed**: an absent record, a missing or non-primitive attribute (a
fractional number), a class binding 0 or 2+ case-file items — the condition
errors, and ANY evaluation error denies (Cedar skips erroring policies, which
would fail OPEN for a forbid). (2) The case-action request runs with
`context = { held, granted, completed }`. The start gate reads the START
BODY's case file; reads and item verbs read the loaded instance (the routes
now load before authorizing — `authz::targets` keeps the unknown case/item
404 first).

**Per-instance separation of duties.** `CaseFacts::of_instance` reads the
instance's `case_sentry_history`: the `CaseStarted` row stamped with the
acting session contributes the case's `requires` (opening a refund desk IS
raising the refund, CM3), and every `PlanItemCompleted` row stamped with it
contributes the item's `acts_with` — its `requires` plus the bound
operation's declared capabilities (`OperationBinding.capabilities`, so a
service task's launcher EXERCISED the op's capability).
`never_both { RaiseRefund, ApproveRefund }` ⇒ the session that started the
refund desk (or whose launch completed a `capability RaiseRefund`
operation) cannot claim/start/complete `ApproveRefund` on the same case;
another session can.
A cascade a session's action caused is attributed to it. The static B2
check stays (a session holding both sides is denied, now as a Cedar forbid).
The worklist evaluates each row with its instance's facts (loaded once per
instance). **Identity**: separation of duties is per PRINCIPAL — an API key
resolves to the user who created it (`api_keys.created_by`, through the
SECURITY DEFINER `platform.case_api_key_owner` in its own migration
`024200_case_authz.sql`, PUBLIC/anon/authenticated/api_key revoked,
app_user granted; `CaseStore::key_owners`), so a user and
their own keys are one principal; a key with no recorded creator is its own.
**No stale decisions**: the routes apply the action to the AUTHORIZED
snapshot and the save compare-and-swaps on its history length, so a history
that moved between the decision and the write (a concurrent completion of a
`never_both` partner, a case-file change a grant `when` read) answers 409.
**Dispatched operations**: before invoking a launcher's task (and before
the invoked marker, keeping B3's fence), `authz::launcher_exercise` runs
the per-instance check for the launcher against the task's exercised
capabilities over the instance history; a conflict faults the task
`SOD_FORBIDDEN` without running the operation.

**The System principal** (`Cases::System::"case-runtime"`) is the authority
a task runs with when no acting session launched it (B3's launcher-less
dispatch, B4's aggregate-triggered case-file updates). It is NOT a bypass:
`authz::authorize_system(SystemAction, case, target)` admits only the
generated permits — `invoke` on a bound task whose operation declares NO
capability (decision tasks included), `settle` on every bound task,
`case_file_update` on the case-file items a design references by identity.
A capability-gated operation is never the System's (it holds no actor
capability): the dispatcher checks `invoke` before calling and faults the
task `SYSTEM_FORBIDDEN` naming the capability, and a launcher-less
COMPLETION must be admitted to `settle` (else it faults
`SYSTEM_FORBIDDEN`; a fault always settles — it never advances the case
past its failure); every other action is Cedar's default deny, named. The B3 outbox `SECURITY DEFINER` revokes are unchanged.
B4's consumer must call `authorize_system(SystemAction::CaseFileUpdate, …)`
before applying an update (the permit set is generated here).

**`api_key_mode`** keeps the B2 semantics: `"bypass"` (default) — key
sessions pass every case gate, per-instance SoD included (RLS still
scopes); `"agent"` — keys evaluate as every actor type whose grants admit
agent sessions (the union, as before), their static `never_both` set is the
union of those grants. Session-kind grants (`permit human X`) are refused by
upstream's Cedar lowering, so `unmodified_grants` only decides whether human
roles / agent keys get actor types at all.

- **hurl**: under `api_key_mode = "agent"` an item whose capability the key
  provably cannot hold (no grant at all, or a `never_both` conflict — never a
  conditional grant, whose `when` might hold) pins a deterministic
  `COMPLETE … 403` leg (`CaseAuthzPlan::api_key_denied`); the start-denial
  leg stays.
- **Gates**: `cargo test -p codegraph-generate --lib -- cases::` (the Cedar
  emitter KATs in `cases::cedar` — performer permits, static + per-instance
  forbids, the enumerated System principal, the capability-gated op refusal
  — plus the hurl 403 KAT and the re-pinned module hash) +
  `cargo test -p codegraph --test case_api_tests` (the generated
  `authz.rs`/`{actor,case}_policies.cedar`/Cargo/key-owner migration/CAS
  save/dispatcher-order pins, agent mode) +
  `--test case_runtime_compile_tests` (the #551 pin, extended: the scratch
  crate links the REAL `cedar-policy` and `tests/cedar_authz.rs` evaluates
  the emitted policy set — an unheld capability, the wrong role, a `when`
  false / unevaluable, static SoD, SoD across the instance history, and a
  System action not permitted all 403/refuse; their admitted twins pass;
  plus the separate-sets pin, a user and their own key as one principal,
  the launcher `exercise` check, and — in `case_api.rs` — a history that
  moved between the decision and the write answering 409, red against the
  pre-fix reload-and-apply path) + `case_outbox_runtime_tests -- --ignored`
  (the B3 live gate, re-run green over a throwaway PG16 cluster).
- **Re-pin**: `cases::tests::templates_render_the_pre_split_bytes` — module
  (`Policies` variant + the boot validation) and repository (`key_owners`);
  the `024000_case_runtime.sql` hash stays MASTER's — an applied migration
  never changes (the boot runner hard-errors on a changed checksum), so the
  key-owner lookup ships as its OWN file, `024200_case_authz.sql`
  (`cases/authz_migration.tera`, after B4's `024100_case_events.sql`),
  pinned by `the_case_authz_migration_is_its_own_pinned_file`.
- **Upstream gaps (named, not guessed)**: `phero_backend_cedar` has no
  case-level Cedar (case verbs, role performance, `never_both` — which it
  degrades to a comment — or a system principal); codegraph emits those
  behind `case_action_policies`. Session-kind grants are refused upstream
  (pherolang#181 part B), so a `.actor` carrying one makes the case plane a
  named generation refusal. Cedar has no decimals in upstream's attribute
  mapping: fractional case-file numbers are left out of the record (fail
  closed).
- **Deferred**: a role mapping that reaches every actor (BaseJump maps only
  owner/member/manager/employee — `Finance` is reachable by no JWT role in
  the support fixture, so the SoD/role legs are pinned at the gate, not over
  HTTP); a live Postgres/HTTP gate for the Cedar plane; Cedar schema
  validation of the policy set (upstream emits `<Block>.cedarschema.json`;
  the gate evaluates schema-less).

### Deployment projection, the timer worker, the MVP gate (issue #878, epic #872 C6)

The case plane is projected onto the hosting component's `.deploy`
TARGET (`codegraph-generate/src/cases/deploy.rs`, `project_cases`; the host
is `resolve_case_hosts`, whose `CaseHost` now carries the `application` and
the `.deploy` source):

- **In-host targets.** `standalone`, `dockerCompose` and `kubernetes` run
  the engine IN the hosting app process (runtime, dispatcher, event
  consumer, timer worker). Which deployments a run projects onto is the
  run's topology: a monolith run selects the hosting application's in-host
  deployments (upstream `examples/support` declares kubernetes AND an edge
  deployment — the monolith run takes kubernetes); a workers run is the
  edge.
- **The edge hosts cases on Cloudflare Workflows** (#917, W1 #929). This
  covers a case hosted only on `cloudflareWorkers`, and any case under the
  workers topology.
  - The case resolves to a `CaseWorkflowHosting` when an edge profile maps the
    hosting component's kind to `cloudflare.workflows`.
  - Without that mapping it fails pre-generation. The refusal names the
    deployment and the mapping it lacks. The superseded
    `cloudflare.durableObjects` mapping is refused too, with a pointer to the
    Workflows mapping.
  - The projection store resolves exactly as in-host. `postgres` and `d1` are
    accepted, and anything else is refused by name.
  - Until the Workflows generator lands (#931), a resolved hosting is ALSO
    refused by name (`workflows_pending_refusal`), so the plane is never
    silently empty.
  - The pre-#878 workers WARN and silent non-emission are retired.
- **The case store** follows upstream rule 12: the hosting component's
  effective `caseStore` (component baseline → profile `defaults` →
  deployment `configure`, rule 8), else the effective `engine` of the
  database component it `connects` to, else the run's `database_target`.
  `postgres` is the only v1 store; `sqlite`, `d1` and `durableObjects` are
  named refusals. A sqlite `database_target` refuses the case plane by name
  WHATEVER the `.deploy` says (the generated app is a sqlite app: no pgmq,
  no RLS) — `case_events_tests::a_sqlite_target_refuses_the_case_events_plane`
  now asserts the validation failure; the generator's "no pgmq" check stays
  as the defensive second line. Several distinct `dockerCompose` deployments
  of the hosting application are a named refusal (one compose file per
  app).
- **Validation**: `ValidationPass::check_case_deployment` (check
  `case_deployment`, Error, BOTH topologies — `cases::case_deployment_refusals`);
  the generator refuses too for plan-less callers.
- **`docker-compose.yml` + `Dockerfile`** (`cases/compose.rs`,
  `templates/cases/{docker_compose,dockerfile}.tera`), emitted at the app
  root ONLY for a `dockerCompose` deployment, plus a `.dockerignore`
  (`target/`, `.env`, `.env.*`, `.graph-cache/`): the database component as
  the Supabase Postgres image `public.ecr.aws/supabase/postgres:17.6.1.132`
  (`POSTGRES_USER: supabase_admin`; port bound to `127.0.0.1` only; the
  image ships `pgmq`, which the band's `CREATE EXTENSION` installs), the
  hosting component as the app service (`build: .`, `BIND_ADDR` from the
  component's `port` setting — default 3000 —, `MIGRATIONS_DIR`), `depends_on`
  the healthy database. Secrets have NO defaults — `POSTGRES_PASSWORD`,
  `APP_USER_PASSWORD` and `SUPABASE_JWT_SECRET` are `${…:?}`-required. The
  app migrates as the owner (`DATABASE_URL`, `postgres`) and SERVES — the
  case runtime included — through the NOBYPASSRLS `app_user` pool
  (`APP_DATABASE_URL`). `.deploy` env values are YAML-escaped with `$`
  doubled (no compose interpolation); a multi-line value or an invalid
  name is WARNed and not emitted. The app applies the band itself at boot
  (`platform._migrations`). The Dockerfile builds `rust:1.100.1-bookworm`
  (tag confirmed on Docker Hub; pinned to `rust-toolchain.toml` by
  `the_rust_image_follows_the_toolchain_pin` — a THIRD site to move on a
  toolchain bump) into `debian:bookworm-slim`, running as a non-root
  `app` user; path dependencies outside the app dir
  (`dependency_strategy = "path"`) are not in the build context.
- **The timer worker** (`src/cases/timers.rs` ← `templates/cases/timers.tera`,
  `cases/timers.rs`): the timers are read from the LOWERED definitions
  (`plan_items.*.kind.EventListener.Timer`, which `.cmmn` `timer X { after
  "PT72H"; }` lowers to — pherolang#464), `TIMERS` lists `(case,
  listener)`.
  - **The due index** (`024300_case_timers.sql`, emitted only when a timer
    exists): `platform.case_timer_due` — one row per ACTIVE instance with an
    armed timer the System principal may fire, holding its earliest such
    deadline (`next_due`, indexed) and a lease. Every case save refreshes it
    INSIDE the save transaction (`PgCaseRepository::with_timer_index`,
    attached by `CaseRuntime::repository`; `TimerIndex::refresh` upserts or
    deletes; a case without timers issues no statement). Tenant RLS +
    `app_user` grants. Instances started before a definition gained a
    timer are not indexed until their next save (versioning, C9).
  - **The lease** `platform.claim_case_timers(limit, lease_secs)` — the
    worker's ONE cross-tenant read, `SECURITY DEFINER`, ids only, EXECUTE
    revoked from PUBLIC/anon/authenticated/api_key and granted to app_user —
    returns only `next_due <= now()` rows that are not leased, earliest
    first, `FOR UPDATE SKIP LOCKED`, and leases them 60 s: no starvation by
    never-saved instances, no double fire across replicas, a failing
    instance retried after its lease while the rest proceed. A successful
    fire's save re-indexes (and releases) the row.
  - **Firing**: `timers::spawn` (in `server.rs`, beside the dispatcher and
    the event consumer; `None` when no case carries a timer) polls every
    `CASE_TIMER_POLL_SECS` (15 s); per leased instance, under its tenant's
    scoped store, `CaseRuntime::fire_due_timers_on` asks
    `CaseEngine::due_timers(now)`, checks `authz::authorize_system(
    SystemAction::TimerFired, case, listener)` (`case_policies.cedar`
    carries one `timer_fired` permit per collected listener —
    `CaseCedarPlan.system_timers` — and nothing else, so a denied timer
    stays armed and is never indexed), and applies `CaseAction::TimerFired`
    through the EXECUTING store stamped `system:timer`/`timer_fired` (tasks
    it activates launch through the outbox in the same CAS save). Each timer
    is handled on its own: a failure is recorded (`TimerPass.failed`) and
    its siblings still fire; a CAS conflict (`TimerPass.conflicted`) logs at
    DEBUG and the next poll retries; repeated warnings (denied, failed,
    poll errors) log on the first occurrence and then every 20th.
    Repetition is the engine's. At most 16 fires per instance per pass.
- **The MVP gate** `case_mvp_compose_gate` (ignored; CI
  `test-ops-integration`, `just ops-case-mvp`): generates the support app
  (`support.{mox,ddd,evt,actor,dmn,cmmn}` + the fixture `support.deploy`,
  whose `local` deployment now targets `dockerCompose`), builds it, and
  drives the five MVP steps over HTTP. **Compose mode** runs under `CI` (a
  Docker daemon REQUIRED — none fails closed) or `CASE_MVP_COMPOSE=1`:
  `docker compose up --wait db` on the GENERATED file (a unique project name
  per run; `down -v` from a drop guard armed before the first `up`, so every
  exit path tears down), the band applied over a scratch database inside it
  (the shared GateDb recipe, cleaned up after), then `up --wait api` with a
  gate override running the host-built binary in `ubuntu:24.04` (path deps
  are outside the build context and a cold in-image release build does not
  fit the lane). The override is sound only when the host glibc is not newer
  than the image's (the ubuntu-24.04 runner), hence the mode choice;
  everywhere else **local mode** runs the same drive against the app booted
  on the host over a scratch Postgres with the pgmq stand-in. Both modes
  serve through the `app_user` pool (`APP_DATABASE_URL`). **Disk (the
  #842 ceiling)**: the case live gates that build (`case_events_runtime_tests`,
  `case_timers_runtime_tests`, the MVP gate) call
  `gate_reset::reclaim_build_cache_on_ci` once their result is decided —
  before asserting, and the MVP gate also when the app build fails — and on
  CI the compose teardown runs `down -v --rmi local` and removes the pulled
  `ubuntu:24.04` image (the Supabase image stays: the job's service
  container runs it); `case_outbox_runtime_tests` builds nothing. The ops
  job logs `df -h /` before and after the case gates. The five steps: (1) `POST /support/ticket` then
  `POST /cases/RefundDesk` seeding the ticket as the case file — the case
  starts through the C2 start route because **no IR wires an entity create
  to a case start** (upstream gap; `entry on ticket.create` is a CASE-FILE
  create); (2) the Agent persona's worklist carries `ReviewTicket`, and
  the Customer persona's `complete` answers 403 (issue #922: both are JWT
  sessions — HS256 over `SUPABASE_JWT_SECRET`, `aud = authenticated`, the
  token GoTrue issues — for `auth.users` rows with BaseJump memberships;
  `[rbac.role_actors]` maps `owner` → `Agent`, `member` → `Customer`; on
  plain Postgres a minimal `auth.users` + BaseJump stand-in is installed
  before the band); (3) claim/start/complete `ReviewTicket` → activate
  `AssessRefund` (the dispatcher runs `raiseRefund`) → activate
  `AssessAuthority` (dsntk: "approved at the desk" on file); (4) exactly
  one `RefundApproved` for the case on `pgmq.q_events_refunds`; (5) every
  history row carries an actor. Reclaims its build cache on CI.
- **The MVP drive since #910**: step 1 creates the ticket and NO start
  route is called — the create starts `RefundDesk` (found at its
  deterministic id); the gate then supplies `helper`, `requested_cents`
  and the ticket's derived `needsRefund` through the case-file route (the
  consumer seeds stored features only). The design is the verbatim
  upstream `support.ddd` (`raise(NewTicket)` included, pherolang#482).
- **Gates**: `cargo test -p codegraph-generate --lib -- cases::` (the
  projection KATs in `cases::deploy` — in-host targets, the connected
  database's engine, an explicit `caseStore`, the edge with and without the
  Durable Objects mapping, kubernetes beside an edge, the no-binding store —
  plus `cases::compose`, `cases::timers` and the `timer_fired` permit in
  `cases::cedar`) · `cargo test -p codegraph --test case_deployment_tests`
  (node-free, over the driver: the compose projection's files and content,
  the inert timer worker + its server spawn, the upstream kubernetes+edge
  shape, the edge-only rejection writing no tree, the sqlite and `d1`
  store refusals) · `--test case_runtime_compile_tests` (the #551 pin,
  extended: the emitted `timers.rs` compiles and `tests/fire_timers.rs`
  drives it over a `RefundDesk` whose timers are AUTHORED in `.cmmn`
  (`case_runtime_support::author_support_timers`, #911; one generated
  permit revoked for the denied leg) — not due before
  the deadline, fired as `system:timer` and cascading to a milestone after
  it, a listener with no System permit denied and left armed, and one
  failing timer not blocking its sibling) · `--test case_timers_runtime_tests
  -- --ignored` (live, CI `test-ops-integration` + `just ops-case-timers`:
  024300 applies and re-applies idempotently; `claim_case_timers` is
  cross-tenant, due-only, earliest first and leased; EXECUTE revoked from
  PUBLIC/anon/authenticated/api_key, granted to app_user; and — the scratch
  drive `fixtures/case_runtime/timers_drive.rs` over an authored PT1S
  `RefundDesk` — the start save indexes the instance, the startup
  backfill re-indexes an instance whose due row is missing (#920), one
  `fire_once` fires
  both permitted timers of two tenants, a second fires nothing, the denied
  listener stays armed, the due rows are gone and the history is stamped
  `system:timer`) · `--test case_mvp_compose_gate -- --ignored` (live).
- **Re-pin**: `cases::tests::templates_render_the_pre_split_bytes` — module
  (`pub mod timers;`, the `timer_index` field, its construction, and
  `repository()` attaching it) and repository (the `timer_index` field +
  `with_timer_index` + the in-save `refresh` call), each a pure insertion;
  the 024000 pin is untouched.
- **Deferred**: the Cloudflare Workflows backend's generator (#917,
  replacing the Durable Objects plan); an in-host sqlite case store (#935);
  kubernetes manifests (the projection runs the engine in-host; no
  manifest generator exists).
- **Timer backfill (issue #920)**: a timer-bearing run also emits
  `024310_case_timer_backfill.sql` (024300 unchanged):
  `platform.case_timer_backfill_candidates(cases, after, limit)` —
  `SECURITY DEFINER`, ids only, keyset-paged, EXECUTE for app_user only —
  lists the instances of timer-bearing cases with NO due row; the worker's
  startup sweep (`CaseRuntime::backfill_timer_index`) refreshes each under
  its tenant's session on its PINNED engine, so an instance started before
  its definition gained a timer fires without a save.
- **Doctor parity (issue #921)**: `codegraph doctor --ddd-files
  --deploy-files` ingests the same sources into a scratch graph and runs the
  run path's `cases::case_deployment_refusals` (`doctor_cases.rs`), printing
  each refusal as `FAIL case deployment — <the same text>` (hard). Pinned by
  `case_deployment_tests::doctor_reports_the_run_paths_case_deployment_refusals`.

### Cloudflare Workflows case backend (issue #917, slices #928–#934 + #918)

The edge target for cases. It replaces the Durable Objects plan.

**Runtime model.**
- Each `(case, definition hash)` becomes a generated TypeScript
  `WorkflowEntrypoint`. Workflows supports only TS and Python.
- The CMMN semantics are computed by cmmn-rs compiled to wasm, in a generated
  `cases-core` crate. Every engine call runs inside a `step.do`.
- Human actions and domain events arrive through `step.waitForEvent`. Timers
  are its timeout. Automated tasks are `step.do` calls to service-binding op
  routes, keyed by an idempotency key.
- The Workflow instance is the authority for case state.
- The worklist, history and claims are served from a configurable projection
  store: `postgres` via Hyperdrive, or `d1`. The store is selected by the
  CM5 `caseStore` resolution.

**Landed so far.**
- **W1, the projection** (see "Deployment projection" above):
  `CaseWorkflowHosting`, `WORKFLOWS_MAPPING`, and the pending refusal.
- **W0, the spike record**: `docs/tdd/917-workflows-case-backend.tdd.md`.
  - `cedar-policy` compiles for wasm32.
  - cmmn-engine and phero-backend-dmn are blocked by dsntk. The blockers are
    the `dfp-number-sys` C decimal library (the real one; it needs a pure-Rust
    `FeelNumber` backend), 64-bit-only conversions, an unconditional
    `reqwest::blocking` Java evaluator, and `uuid` needing its `js` feature.
  - With those patched, the stack type-checks for wasm32.
  - Since pherolang fe7aa85 (#478) `cloudflare.workflows` alone supplies CM5's
    `durableState`/`timers`, so a `.deploy` maps only the Workflows resource (ask 1 of
    `docs/proposals/007-cmmn-cloudflare-workflows.md` — shipped).

- **W3 (#931) + W5 (#918), the cases worker against a stubbed engine.**
  - **Opt-in.** The worker is generated only with `case_workflows_preview = true`. That is a
    strict `[features]` bool, threaded `BuildPlan` → `ProjectConfig.codegen` →
    `ValidationOptions`. Without it, the resolved hosting is refused by name
    (`CaseProjection.pending`, enforced by `refusals_with`). A monolith run is refused too,
    because the plane is a set of workers.
  - **Where it lives.** `cases/workflows.rs` renders `templates/cases/workflows/*.tera`
    into `workers/cases/`.
  - **One Workflow class per case version.** Each `(case, definition hash)` gets its own
    `WorkflowEntrypoint`, named `{Case}Workflow{hash8}`, with binding
    `CASE_{CASE}_{HASH8}`.
  - **The run loop** (`runtime/loop.ts`): every engine call runs in `step.do`. Step names
    are keyed by sequence plus a wait counter that advances before each wait.
    `waitForEvent` timeouts fire timers. The authoritative Cedar gate runs in the apply
    step.
  - **The case API** keeps the C2 routes. It authenticates like the worker middleware, then
    a command is `sendEvent` plus a poll of the outcome for 5 s or less, falling back to 202.
  - **The engine** was a stub until W2 (below); `CoreUnavailableError` remains for a
    missing wasm build.
  - **Projection stores.**
    - `postgres`: the `024000` tables plus `024500_case_workflows.sql` (command outcomes).
    - `d1`: the worker's own `migrations/0001_case_projection.sql`, with org-scoped queries
      and an atomic, sequence-guarded `batch`.
  - **Gateway.** It binds `CASES`; with the binding unset the gateway output is
    byte-identical.
  - **Postgres over Hyperdrive.** Since pherolang fe7aa85 (#479) `cloudflareWorkers`
    admits an external `postgres` database mapped `database -> cloudflare.hyperdrive`, so
    the Postgres projection is selectable (ask 2 of `docs/proposals/007` — shipped).
- **W2 (#930), the `cases-core` wasm engine.** `cases/workflows_core.rs` renders
  `templates/cases/workflows/core/*.tera` into `workers/cases-core/`, its own cargo
  workspace (`cdylib` + `rlib`), built for wasm32 by `wrangler.jsonc`'s build command
  (`cargo build --target wasm32-unknown-unknown` + `wasm-bindgen --target web`);
  `core/index.ts` loads it with `initSync` over the CompiledWasm import (declared by the
  emitted `core/wasm.d.ts` + `wasm_module.d.ts`, so `tsc` passes without a build).
  - **The engine** (`engine.rs`) drives cmmn-rs (the in-host pin, `CMMN_REV`, held equal
    by a unit test) over a serialized snapshot `{ instance, version, organization_id,
    stamps, claims }` — the edge has no store, so the history stamps and the claims ride
    the snapshot. Ids come from a `SequentialAllocator` continuing from the snapshot and
    the clock is the `now` argument, so a Workflow replay reproduces the snapshot. The
    snapshot is capped at 768 KiB (a named error — a step returns at most 1 MiB).
    `apply` mirrors the in-host routes: the item-instance choice, another session's claim
    → 409, `complete`/`terminate` of an automated task → 409, the `EngineError` status
    table. Automated tasks are recorded as `launchTask` effects (the Workflow runs them —
    W4 below); case/milestone `emits` become `emit` effects. `fireTimers`/`nextDue` fire only timers the System principal may fire,
    stamped `system:timer`.
  - **The Cedar gate is the in-host one.** `src/cases/authz.rs` is the SAME
    `cases/authz.tera` render (`case_authz_module_for(…, edge = true)`, which leaves out
    the dispatcher-only `launcher_exercise`; the in-host render is byte-identical) over
    the same two policy files, through shim `error`/`middleware`/`cases::store` modules.
    The facts are rebuilt from the view the worker holds (`facts_of_view` = the
    `CaseFacts::of_instance` rule); the start gate reads the seed. On the edge an API key
    is its own principal (no key-owner lookup).
  - **Gate**: `case_workflows_tests -- --ignored generated_cases_core_compiles_and_runs`
    (the #551 pin, the `live-a` ops shard): the crate's native KATs
    (`fixtures/case_runtime/cases_core_kat.rs` — claim/start/complete over snapshots, the
    replay-identical snapshot, the 409s, the Cedar 403s for a role-less session and an
    over-ceiling refund seed, timers, the size cap) + `cargo check` for wasm32.
- **W4 (#932), automated tasks run on the edge.** The in-host C3 contract
  (`executor.tera`, the dispatcher), with the Workflow's persisted steps in place of the
  outbox.
  - **One binding table.** The edge gate plans `plan_case_executors_for` (refusals are
    named; the validation pass's `case_executor` check now runs under workers too). The
    crate renders the SAME `cases/executor.tera` (`src/cases/executor.rs`) and, when a
    decision task exists, `cases/decisions.tera` with `edge` (its `evaluate` takes the
    caller's `now`; the in-host render is byte-identical) + `phero-ir`/
    `phero-backend-dmn` at `PHERO_REV` (held equal to the in-host pin by a unit test).
    `OperationBinding` gains `path_segment` (the router's own resolution) and `snake`;
    the engine's `ROUTES` table spells each route under the domain worker
    (`/{segment}[/{id}]/actions/{snake}` — the gateway strips `/api/{v}/{domain}`).
  - **The launcher.** The snapshot records `launchers` (task instance → the stamped
    session whose action launched it; a system stamp records none), the `launchTask`
    effect carries it, and a settle is stamped with it, so chained launches inherit it.
  - **Engine surface** (`engine/tasks.tera`): `prepareTask` (a task no longer `Active` →
    `settled`; unbound → `UNBOUND_TASK`; no launcher → the System principal's `invoke`
    permit, else `SYSTEM_FORBIDDEN`; an operation launched by an API key or the System
    principal → `EDGE_PRINCIPAL_UNSUPPORTED` — the edge holds no credential for them;
    else the path, the body from `operation_call`, the user, and the idempotency key
    `{instance}:{plan item instance}`), `taskVerdict` (`operation_verdict`: a declared
    `throws` code → its DECLARED name, another 4xx → its code, an undeclared 5xx →
    `retry`), `evaluateDecision` (dsntk in the engine; a failure → `DecisionFailed`), and
    `settle` (outputs then `Complete`, or `Fault`; a no-longer-`Active` task is a no-op;
    a launcher-less completion must pass the System `settle` permit, else
    `SYSTEM_FORBIDDEN`; stamped `settle` / `fault:<name>`).
  - **The run loop** (`runtime/tasks.ts`): after the start and after every command (or
    timer fire), every launch — and every launch its settle makes — runs to settlement
    before the next wait. Steps are keyed by the task instance: `prepare:` → `invoke:{pii}:
    {attempt}` (retries 0, 2-minute timeout) or `decide:` → `settle:` → the projection.
    The call POSTs over the per-domain service binding `{DOMAIN}_WORKER` (wrangler
    `services` + `Env`, from `workflows::operation_workers`) with a 5-minute HS256 session
    for the launching user (`runtime/jwt.ts`, minted inside the step, never persisted) —
    the domain worker's middleware re-resolves their CURRENT role. A thrown call step is
    an unknown outcome → `OutcomeLost`, never re-run; a definite 5xx retries after
    `step.sleep` (5 s doubling, 300 s cap) up to 5 attempts → `RetriesExhausted`. The
    command still answers with its own outcome.
  - **Gate**: the same compile pin — `cases_core_kat.rs` adds the operation plan
    (path/body/user/key), 5xx → retry, settle-complete, the replayed settle no-op, the
    decision's "approved at the desk" outcome written to `assessment`, the declared
    `NotFound` fault, and the System/API-key refusals; plus the in-crate
    `automated_tasks_call_the_domain_worker_once_as_the_launcher` pin and the `tsc`
    typecheck. Recorded: API-key and System-launched operations on the edge (a scoped
    service credential), `case_audit` rows for edge outcomes, a domain-side
    `Idempotency-Key` honouring.
- **W6 (#933), the live gate.** `case_workflows_tests::case_workflows_live_gate`
  (ignored; the `live-b` ops shard, `just ops-case-workflows-live`) boots the GENERATED
  cases worker under `wrangler dev`.
  - **Setup.**
    - The generated build command produces the release wasm and the wasm-bindgen output.
    - `wrangler deploy --dry-run` proves the bundle; this is the #936 Q2.
    - The D1 migration is applied locally.
    - Hyperdrive points at a scratch Postgres that carries the `resolve_user_org` +
      BaseJump stand-in.
    - A stub domain worker sits behind `SUPPORT_WORKER`
      (`fixtures/case_runtime/workflows_live/`).
  - **Drive** (`drive.mjs`):
    - start → worklist → a no-actor role 403 → claim/start/complete.
    - The service task POSTs exactly once to the domain worker as its launcher, with the
      task's `Idempotency-Key` and the `raiseRefund` body.
    - The milestone occurs.
    - The decision runs in the wasm engine in workerd and writes "approved at the desk".
    - Every history row is stamped, and the settle is stamped with the launcher.
  - **Gate mechanics.**
    - Each `wrangler dev` runs in its own process group; killing node alone orphans
      `workerd`, and an orphaned stub keeps answering under the registry name.
    - `WRANGLER_REGISTRY_PATH` is per run.
    - `wasm-bindgen` is pinned EXACTLY (`WASM_BINDGEN_VERSION`), and CI installs the same
      literal (`the_ci_wasm_bindgen_install_matches_the_crate_pin`).
  - **Teeth.** Dropping the idempotency key fails the gate.
  - **Recorded.**
    - The apply-step authorize is not reachable past the API's fast-fail over HTTP, so it
      stays unit-pinned (the run-loop pin).

- **W6 (#933), slice 2: generated scenario specs.** The C8 witnesses
  (`cases::scenarios::case_scenarios`, the in-host `tests/case_scenarios.rs`
  steps verbatim) are re-emitted as `workers/cases/test/scenarios.spec.ts`. They
  run with `npm test` under `@cloudflare/vitest-plugin` (the renamed
  `vitest-pool-workers`), against the REAL Workflows runtime, local D1 and the
  generated wasm engine.
  - **Files.** `scenarios_spec.tera` renders the steps as JSON data, one
    `describe` per case version. `scenario_runtime.tera` (a static interpreter
    mirroring `scenarios.tera`), `vitest_config.tera`, `test_setup.tera` (D1:
    `applyD1Migrations`; `postgres`: point the local Hyperdrive at the app's
    band) and `test_tsconfig.tera`.
  - **Pinned devDeps** (each at least two weeks old): `@cloudflare/vitest-plugin
    1.8.2`, `vitest 5.1.0`, `vite 8.3.8`.
  - **`.npmrc`** sets `legacy-peer-deps=true`, because npm 10's resolver crashes
    on vitest's optional peer set ("reading 'edgesOut'").
  - **How a scenario drives.** Commands are the `case-command` events the API
    sends (`instance.sendEvent`), applied and authorized by the instance's own
    apply step. State is the authoritative snapshot of the last engine step
    (`introspectWorkflowInstance(...).waitForStepResult` over `start`,
    `apply:{seq}:{cmd}`, `prepare:`/`settle:{pii}`, following the run loop).
  - **Two new pure core probes.** `blockers` (`CompleteCase` applied to a copy)
    and `planningOptions` (`engine/probes.tera`, wasm + TS + `CaseCore`) serve
    `assert_blocks` / `assert_offered` / `plan`.
  - **Stubbed, deliberately:**
    - The principal is a bypass-mode API key. A scenario checks case logic,
      not the gate; the in-host drive bypasses it too.
    - Every automated task settles as completed: its `prepare:`/`decide:` steps
      are `mockStepResult`-ed, using ids from a deterministic dry `core.start`,
      as the in-host drive completes it by fiat. The real call and decision are
      the live gate's job.
  - **Gates.**
    - The live gate runs `npm test` after the dry run and holds the JSON report
      to the spec's own `it(...)` count (12/12 for RefundDesk, about 5 s).
    - Node-free pins: `cases::workflows::tests::scenario_specs_carry_the_c8_witnesses_verbatim`,
      `the_scenario_runner_is_the_pinned_vitest_plugin_over_the_worker` and
      `the_runner_stubs_every_domain_worker_binding`.
    - The probe KAT (`cases_core_kat.rs`).
    - The typecheck pins, now also `tsc -p test/tsconfig.json`.
  - **Teeth.** A no-op `start` in the interpreter fails 9 of 12 scenarios.
  - **Recorded.**
    - workerd logs `Instance dispose` when a test disposes a still-waiting
      instance (harmless).
    - A repetition successor's automated task is not pre-mocked.
    - The `postgres` store's specs need a real local Hyperdrive.

- **W7a (#934): versioning on the edge (the Workflows leg of #881).**
  - **The lock.** The edge now writes the committed `cases.lock.json` beside
    `domains.toml`; before this, the workflows branch returned before
    `versioned_files`. Retired versions stay deployed while their instances
    run.
  - **Entries.** `versions::deployed_entries` turns the plan into one
    `CaseEntry` per (case, hash), oldest first. Each becomes its own Workflow
    class, binding and definition.
  - **Registry.** `registry.ts` groups the versions per case. New instances
    start on `latest`, and commands route by the projection's
    `definitionVersion`; that routing was already in place.
  - **Scenario specs** drive the latest version only.
  - **Surface keys.** `cases-core` embeds every version, and each version
    keeps its own gate surface: an older version is keyed `{case}:{hash}`
    (the in-host H2 rule, `versions::entry_surface`). The edge gate is
    planned over `versioned_models(keyed)`. `engine::surface(case, version)`
    selects the surface for every lookup by the instance's version:
    `authz::item_spec`/`authorize`/`authorize_system`, `TASK_BINDINGS`,
    `ROUTES`, `EMISSIONS` and the timer permits. A start authorizes on the
    latest version.
  - **Gates.**
    - Unit: `cases::workflows::tests::every_deployed_version_is_its_own_workflow_and_new_instances_start_on_the_latest`
      and `cases::versions::tests::deployed_entries_keep_every_version_oldest_first_with_its_surface`.
    - Node-free: `case_workflows_tests::every_locked_version_stays_a_workflow_class`
      (two generations: 0.9.0, where `ReviewTicket` is performed by
      `escalation`, then 1.0.0 with a declared migration).
    - The compile pin `generated_cases_core_compiles_and_runs` runs the same
      two generations. Its KAT
      `a_retired_version_runs_and_is_gated_by_its_own_definition` refuses the
      Agent on the 0.9.0 instance and admits them on 1.0.0.
  - **Recorded.**
    - Migration hooks re-pinning a stored edge instance: the in-host hook
      route has no edge twin yet.
    - Retiring a version, which is pruning its lock entry, stays manual.

- **W7b (#934): lifecycle and events on the edge (the Workflows leg of
  #876).** Transport: the pgmq outbox, drained by a cron. A Cloudflare
  Queue send cannot join the command's transaction (the #543 R12 reason),
  so the outbox stays in pgmq.
  - **Producer: the domain workers.** Under the workers topology the
    cornucopia command plane enqueues the same `case_runtime_events`
    message as in-host, inside the write transaction:
    - on update, for an aggregate a case holds by identity;
    - on create (with `created: true`), for an aggregate a case
      `start on`s.

    The statement is `events::render_worker_trigger_block`. Its parameters
    are bound, and it needs no `crate::cases` module in the worker.
  - **Drain: the cases worker** (`src/runtime/drain.ts`, the `scheduled`
    handler, a `* * * * *` cron emitted only when an aggregate is observed).
    The run loop's half (the row re-read, the emission publisher) stays in
    `src/runtime/events.ts`: the drain imports the registry and the loop,
    so one module would close an import cycle.
    It reads the queue over Hyperdrive and handles each message:
    - **Create:** start every case that starts on the aggregate, as the
      System principal (`system:event:<Aggregate>`). The seed is re-read
      under the tenant's RLS bundle. The instance id is deterministic
      (`startInstanceId`, the in-host FNV rule), so a re-delivery finds the
      instance already there.
    - **Update:** find the ACTIVE instances holding the aggregate through
      the projection (`CaseProjection.holding`, both stores), and send each
      a `caseFileRefresh` command.
    - **Failure:** a message that can never succeed (unreadable, unobserved,
      nil tenant, a pin no deployed version carries) is dead-lettered to
      `case_runtime_events_dlq` at once. A transient failure is
      dead-lettered once `read_ct` reaches `MAX_ATTEMPTS` (5).
  - **Apply: inside the instance.** A `caseFileRefresh` re-reads the row in
    its own step (`refresh:{seq}:{commandId}`) and applies it as a
    `caseFileUpdate`.
    - The core admits the System principal only through the generated
      permits: `case_file_update` on by-identity items, `start_case` on the
      start item. Every other verb is refused (403).
    - An unchanged value is skipped. The row is the truth, so there is no
      ledger or version marker: a stale or re-delivered message converges
      on the current row.
  - **Emissions.** A milestone's or the case's `emits` publish inside a
    step (`emit:{name}`), after every projected engine result: the start,
    each command or timer, and each settle. They go to the `.evt` channel
    queues or `case_emissions`, in the in-host envelope (native or
    CloudEvents). The core's emit payload gained `occurredAt`.
  - **Schema.** `024600_case_workflows_events.sql`, emitted whatever the
    projection store: the queues and `app_user` grants on the app's
    Postgres.
  - **Gates.**
    - Unit: `cases::events::worker_trigger_tests`, plus the loop pin (the
      `refresh:`/`emit:` steps, and the re-read before the apply).
    - Node-free: `case_workflows_tests::a_workflows_hosting_emits_…`. The
      ticket command plane carries both enqueues on `&tx`; the drain module,
      the cron, the `scheduled` handler and the 024600 band are emitted.
    - Ignored: the TS typecheck pins, where the Postgres pin renders a real
      trigger, start and emission.
    - The compile pin's KAT
      `the_events_drain_writes_only_observed_items_and_skips_an_unchanged_row`.
      Removing the skip fails it.
  - **Recorded.**
    - No compile pin covers the worker crate's cornucopia enqueue: the
      worker gate's fixture carries no case. It is pinned by string only,
      and mirrors the existing cornucopia `execute` calls.
    - The drain's live leg is not covered (the live gate does not run the
      cron). Emissions ARE live-gated: `case_workflows_live_gate` applies
      the 024600 band (pgmq: the real extension, else the shared stand-in)
      to its scratch Postgres, points the `wrangler dev` drive's Hyperdrive
      at it, and asserts the `RefundApproved` outbox envelope in
      `pgmq.q_case_emissions`. The scenario specs mock the `emit:` steps
      (`emit:start`, `emit:project:settle:{pii}`, `emit:{sequence}:0`) the
      way they mock automated tasks, so `npm test` needs no database.
    - CF-Queues transport for emissions is not implemented.

- **W7c (#934): doctor parity for the Workflows predicates.**
  - **Mapping and case store.** #921 already covered both: doctor runs the
    run path's `case_deployment_refusals`, whose projection carries the
    Workflows mapping refusal, the superseded Durable Objects one and the
    `caseStore ∈ {postgres, d1}` refusal.
  - **Decision-task support** joins it. A decision binds from the case
    models alone: its gathered `.dmn` model and its case-file
    inputs/outputs. So `executor::case_decision_refusals` runs the SAME
    `plan_decision` over the scratch doctor graph, and doctor prints the
    run path's own text as `FAIL case executor — …`.
  - **Service-task bindings stay run-path-only.** They resolve generated
    routes, which need the schema graph doctor does not hold.
  - **Gate.** `cases::executor::tests::decision_refusals_match_the_run_path`
    holds that the doctor list equals the run path's refusals, text
    included.

- **#971: the compiled runtime (Workflows *or* cmmn-rs, never both).** Decision record:
  `docs/tdd/971-compiled-case-workflows.tdd.md`.
  - **Selection.** `case_workflows_runtime = "compiled" | "interpreted"` under
    `[features]` (strict string, default `compiled`; `profile::CaseWorkflowsRuntime` →
    `CodegenConfig.case_workflows_runtime` → `ValidationOptions`; read only with
    `case_workflows_preview`). `interpreted` emits the #917 plane above, unchanged.
  - **The compiler.** `cases/compile/` turns each version's lowered definition into a TS
    plan module whose stages, human tasks, milestones and timers are named Workflow
    steps, waits and sleeps; if-parts compile from FEEL to TS. `CompiledPlan.manifest`
    (tasks with paths and roles, planning tables, milestones, automated items, case-file
    keys) is appended as `export const MANIFEST`.
  - **Runtime.** `compile/runtime.ts` is hand-written and emitted verbatim as
    `src/runtime/compiled.ts`; the spike fixture holds a golden copy
    (`CASES_COMPILE_BLESS=1`).
  - **Emission** (`cases/workflows_compiled.rs`, entered from
    `render_workflows_plane` when compiled):
    - per version, `src/plans/<v>.ts` and a Workflow class (`workflow_class_compiled.tera`
      → `runtime/compiled_case.ts`);
    - the task index `src/index/` (`task_index*.tera`): `024700_case_task_index.sql` on
      Postgres, the worker's `migrations/0001_case_task_index.sql` on D1;
    - the case API `index_compiled.tera`: Cedar over `gateView(instance, tasks)`, then
      the typed event, answering 202;
    - `runtime/tasks.ts` from `compiled_tasks.tera`;
    - the drain's compiled branch (`casefile-<item>-update` events).
    - No loop, no projection, no `024000`/`024500`.
  - **The wasm core** keeps Cedar and gains the snapshot-free `compiledTask` /
    `compiledVerdict` / `compiledDecision` (`core/engine/compiled.tera`, rendered only
    when compiled; interpreted output is byte-identical).
  - **Refusals.** A case outside the compiler's subset is a named hard error under
    `compiled`: `cases::compiled_refusal`, run by `case_deployment_refusals` (validation
    + doctor `FAIL case deployment`). The message names the `interpreted` escape. The
    verbatim support case refuses (an if-part on a plan-item on-part, a host-raised
    listener); tests that exercise it pin `interpreted`.
  - **The oracle.** `scenario_runtime_compiled.tera` runs each C8 witness on the cmmn-rs
    engine in process (it answers every assertion) and mirrors each command onto the
    compiled Workflow as its typed event. Each task the engine completes must close
    there (`<path>:closed`), and each milestone must occur (`<path>`).
  - **Gates.**
    - Unit: `cargo test -p codegraph-generate --lib -- cases::compile cases::workflows_compiled`.
    - Node-free: `case_workflows_tests::{the_compiled_runtime_emits_the_plan_as_the_workflow,
      the_compiled_runtime_refuses_a_case_outside_its_subset_by_name}` (the support
      fixture with its `when` guards stripped).
    - Ignored: `generated_compiled_cases_worker_typechecks`;
      `generated_compiled_cases_core_compiles` (`live-a`, native + wasm32);
      `compiled_scenario_specs_conform_to_the_cmmn_oracle` (`live-b`). The last one has
      teeth: skipping milestone steps fails 7 of 9 witnesses by name.

**Gates.**
- `cargo test -p codegraph-generate --lib -- cases::deploy`
- `cargo test -p codegraph-generate --lib -- cases::workflows`
- `cargo test -p codegraph --test case_deployment_tests`
- `cargo test -p codegraph --test case_workflows_tests`
  - Add `-- --ignored` for the TypeScript compile pin: `npm install` plus `tsc --noEmit
    --strict` over the D1 run and the Postgres renderer.

### Generated case scenario tests (issue #880, epic #872 C8)

Every app that carries cases also ships `tests/case_scenarios.rs` at the app
root, so the app's own `cargo test` runs it (auto-discovered; it names the
library crate once, `use {lib_name} as app;`). The scenarios are DERIVED from
each case's definition graph (the embedded engine `CaseDefinition` JSON, the
ONE reference lowering) by `codegraph_generate::cases::scenarios`
(`definition.rs` reads the plan items/sentries/planning tables,
`witness.rs` computes drives, `templates/cases/scenarios.tera` renders) and
run over an in-memory `CaseRepository` through the generated
`CaseRuntime::service_with` (the validated engines with their task
executors).

- **Kinds**: one test per `required` task or milestone, observed WAITING
  (`Available` — never an open Enabled/Active item, which blocks whatever
  its required-ness): `CompleteCase` names it AND does not name a
  non-required item waiting beside it under the same drive (a sibling in
  the same stage preferred), so the test sees required-ness, not the
  open-item rule; its witness drive then settles it (a milestone occurs) and
  it no longer blocks. It waits either in its entered stage with no entry
  criterion fired, or — criterion-less — in a stage not yet entered (the
  engine instantiates the whole containment tree at case start). Then one
  test per milestone entry criterion (waits while only its stages are
  entered, occurs once the criterion's witness fires), one pair per entry
  criterion carrying a recognised if-part (`_when_holds` / `_when_fails` —
  the issue's "completing `ReviewTicket` enables `AssessRefund` only while
  `decision == null`"; both legs assert the case-file VALUE the condition
  read, the failing leg a PRESENT violating value: a written `decision`, an
  empty list, a changed field), and one per discretionary item (offered
  only once its context is active, planned, then entered/completed; the
  not-yet-offered leg only when the context waits on an entry criterion
  that does not fire at start).
- **Witness drives** (`witness.rs`): backwards over the criteria graph — the
  target's containing stages, ONE entry criterion (the first unless named),
  a task's `complete` / a milestone's `occur` on-part reached recursively, a
  case-file `create`/`update` on-part seeded with watchers (the seed lands
  once its watchers are `Available`, before any action). Payloads satisfy
  every recognised if-part: `x = {}` (uncreated — the lowering of
  `x == null`), `count(x) > 0` (one-element list), `x.f = "lit"`; an
  if-part over an item NO on-part writes is seeded too (watched by the
  criterion's owner — the engine re-evaluates a false if-part on later
  passes). A drive that fires ANOTHER item's sentry whose recognised
  if-part reads an item the drive never writes seeds that item too (an
  evaluable, false value) — the engine fails the whole apply on an
  unevaluable if-part such as `flags.mode` over an uncreated `flags`; an
  unrecognised if-part a drive fires omits the scenario. Because the whole
  tree exists at case start and a drive applies armed writes before any
  action, a falsifying write always precedes the on-parts it guards. The
  emitted driver activates/completes ONLY the witness items (the target is
  withheld from the blocking leg), never completes a stage, and drives each
  definition at most once. The engine replays the whole history into its
  sentries on every apply, so an on-part that fired before its owner existed
  still counts (lending's `CreditAssessment` watches `ApplicationReady`,
  which occurs while its stage is being entered — `AssessmentComplete` is
  witnessed); a waiting leg is omitted only when the drive that
  instantiates the item already fires one of its on-parts.
- **Named omissions, never guesses**: an on-part other than task `complete` /
  milestone `occur` / case-file `create`/`update`, an if-part outside the
  three forms, a conditional required rule, a required stage, a required
  item that can never be observed waiting (a criterion-less item at the
  root) or with no waiting non-required item to contrast, contradictory
  writes, a falsified if-part item another criterion of the drive also
  constrains, a criterion with no on-part (an if-part alone — the engine
  fires it neither at start nor on a later drive, so no write can be shown
  to precede it), a milestone with no entry criterion (it never occurs in
  the engine), an if-part pair whose item another (OR-ed) entry
  criterion would enter anyway, a planning table with applicability rules
  or a task context. Each omission is listed (one line — line breaks are
  folded) in the emitted file's header and printed as
  `Warning: case scenarios — …`; generation never fails on one. Emitted
  identifiers (test fns, stage consts) are made unique across the file with
  a deterministic `_N` suffix.
- **Presence-gated**: emitted only beside the case plane (no cases or the
  workers topology ⇒ no file — the canaries hold); no migration, no shared
  template moved (the `templates_render_the_pre_split_bytes` pins hold). A
  later run that does NOT emit it removes a stale generated copy
  (`sweep_unemitted_case_scenarios`, post-generation in `pipeline.rs`;
  unconditional because the case runtime generator runs on every plan; a
  file without the generated header is never touched).
- **`.intent` traceability (deferred)**: upstream `verifiedBy` links name
  only CHECK kinds (`invariant`, `decision` — `IntentLinkKind::CHECK_KINDS`);
  a case or plan item is an ELEMENT kind (`expresses`), so no `verifiedBy`
  link can name one (E0453 upstream), and codegraph ingests no `.intent`
  artifact yet. Tagging the tests waits on both.
- **Gates**: `cargo test -p codegraph-generate --lib -- cases::scenarios`
  (derivation KATs over both upstream goldens AND the hand-built
  `tests/fixtures/case_scenarios/synthetic.case.json`, which carries every
  review shape; the omission classes, the condition parser, identifier
  disambiguation, comment folding, the sweep) + `cargo test -p codegraph --test
  case_scenario_tests` (node-free emission pins over the real driver: the
  file at the app root naming the `[lib]` crate, the issue's example, the
  listed omission; a case-free app emits none; a case-free regeneration
  into the same tree sweeps it) + `--test case_runtime_compile_tests` (the
  #551 pin: the emitted file AND the synthetic definition's rendered
  scenarios — run through a `CaseRuntime` shim over the real engine — are
  compiled into the scratch crate and EVERY declared scenario must run and
  pass, with every scenario kind present). Mutation-checked: an engine whose
  `is_required` always answers false fails every required scenario.

### Case audit + OpenTelemetry (issue #879, epic #872 C7)

- **Spans**: one `case.plan_item.transition` span (fields: case, instance,
  item, transition, sequence, actor) per `PlanItem*` /
  `DiscretionaryItemPlanned` record a COMMITTED save appended
  (`repository_trace.tera::trace_transitions`) — over the app's existing
  `tracing` → `tracing-opentelemetry` layer. The dispatcher runs each task
  under a `case.operation` or `case.decision` span (`dispatch_audit.tera::
  task_span`, `.instrument`), and every blocking engine call (`settle_task`,
  `start_case`, `apply_case`, the routes' `blocking`) enters the caller's
  span, so a transition is the CHILD of the op/decision span (or the request
  span) that caused it. A cross-run OTel span LINK (the launching request →
  the later dispatch) is deferred.
- **History rows**: `platform.case_audit` (024400) records what the engine
  history does not carry — `decision_outcome` (the evaluated outputs or the
  failure), `task_outcome` (an operation task's settled completion/fault;
  a fault message is truncated to 200 chars and is the operation's own
  envelope message) and `error` (retry / unknown outcome / settle retry /
  abandoned) as a CLASSIFIED `code` plus a FIXED message — the raw reason (a
  store error can carry SQL detail) goes to the logs only, never to a
  ReadHistory reader. Each row carries its plan item and the attributed
  principal (launcher, else `system`); written best-effort by the dispatcher
  (`outbox::record_audit`, tenant-scoped, RLS). Sentry evaluations that FIRE
  are engine history (`SentrySatisfied`). The C2 history route answers
  `{ data: [...], audit: [...] }` (`case_audit_on`, the same gate).
  **Retention is a recorded deferral** (the table grows with the
  dispatcher's activity; no sweep yet).
- **Admin endpoints**: `GET /cases/admin/stuck?idle_secs=N` (Active
  instances idle ≥ N s — default 3600, `0..=31536000` else 400 — or carrying
  a faulted dispatch, with their pinned version and dispatch counts) and
  `GET /cases/admin/{case}/{id}/sentries/{sentry}` (the sentry of the
  instance's PINNED definition — the id must be an identifier, it is a
  JSON-pointer segment; on-parts, `if` part, guarded items + states, watched
  items + states, every `SentrySatisfied` row; unknown sentry 404). Design
  decisions, deliberate:
  - **The gate** is the `CaseAdmin` capability through B5's Cedar seam
    (`authz::authorize_admin`, a `Cases::Action::"admin"` permit on
    `Cases::Admin::"case-runtime"` in `case_policies.cedar`): held through an
    actor-policy grant of `CaseAdmin`, OR by the organization `owner` role —
    the owner default is a HARDCODED `context.role == "owner"` condition in
    the generated permit (not a generated actor grant; overriding it means a
    template override of `cedar.rs::admin_policy`'s output). Recorded as a
    follow-up: express the owner default as an overridable default grant.
  - **Bypass-mode API keys pass** the admin gate, like every case gate
    (`api_key_mode = "bypass"`; RLS still scopes the reads).
  - **Sentry inspection overrides per-instance ReadHistory**: a `CaseAdmin`
    holder inspects any instance of the organization, including its fired
    sentry history, without taking part in the case. Intended.
  - Registered in both OpenAPI documents; the hurl contract gains admin legs
    (200 when API keys hold `CaseAdmin`, the deterministic 403 in agent mode
    without a grant, omitted with a note for a conditional grant).

### Case versioning (issue #881, epic #872 C9)

- **The lock lives beside `domains.toml`** (the init scaffold's project
  root), NOT in the generated tree: `cases.lock.json` survives a fresh
  clone, `testkit clean` and the gates' tree wipes, and must be COMMITTED.
  Per case it records every deployed definition — `version` as written, the
  definition `hash`, the phero-ir `case_def`, the engine `definition`, the
  graph `node` mirror and a `checksum` over definition + case_def + node (a
  hand edit of any of them is refused). **Lifecycle**: one entry is appended
  per NEWLY deployed hash; a regeneration that lands on a hash the lock
  already holds is a REVERT (no new entry — that entry becomes the latest
  again); pruning an entry is a manual edit, safe ONLY once no instance pins
  it (`SELECT DISTINCT definition_version FROM platform.case_instance`).
  Removing a case (even every case) while the lock pins it is refused (CV1).
  The run path WARNs when the output already carries a case plane but no
  lock is found; `codegraph doctor --ddd-files` WARNs on owned cases with no
  lock while `generated/` holds a case plane (INFO before the first
  generation).
- **Every surface is pinned, not only the engine** (review H2): each OLDER
  deployed definition's static surfaces — authz specs, Cedar resources and
  performer permits, executor `TASK_BINDINGS` — are planned by the SAME
  planners from its locked `CaseNode`, under the surface key
  `{case}:{hash}` (`versions::versioned_models`); aggregate `TRIGGERS` and
  emissions are the UNION over the versions (real names, deduplicated).
  `EmbeddedDefinition` carries `release`/`latest`/`surface`; engines are
  keyed (case, hash) and each version's task executors register its own
  bindings. Routes (read/history/item actions/discretionary/worklist/audit),
  the dispatcher (`DispatchRow.surface` from the pin), the settles and the
  events consumer all select by the instance's pin. Pins resolve STRICTLY
  (`pinned_definition`): a store recording no pin for a case with several
  deployed versions is `Unpinned`, a pin no embedded version carries is
  `UnknownVersion` — both a named 409 at the routes, a permanent fault of the
  dispatch row (never retried), a dead-letter in the events consumer (a
  FAILED pin read or any other store/DB error stays transient — retried
  within `CASE_EVENTS_MAX_ATTEMPTS`; `case_events_runtime_tests` pins both
  legs; an older pod in a rolling deploy dead-letters a NEWER pin's event, so
  cycle pods before new versions start instances). Stores
  record pins at start (`CaseStore::record_pin`; Postgres pins at insert).
  An older version whose operation or decision no longer binds is a named
  pre-generation refusal (`cases::versioned_refusals`, run by the driver).
  **The B6 timer worker is pinned too**: `TIMERS` and the System
  principal's `timer_fired` permits are collected over EVERY deployed
  version (`timers::collect_versioned_timers` — an older version's under
  its surface key); the in-save due index reads the instance's pin inside
  the save transaction and computes the deadline on that version's engine
  (an unresolvable pin deletes the due row — never indexed on the latest);
  `fire_due_timers_on` resolves `pinned_version` → `pinned_definition` →
  `executing_engine_at` and authorizes on the pinned surface. A worker that
  leases a row whose pin it can never serve (`UnknownVersion`/`Unpinned`)
  DROPS that due row with a named WARN instead of re-claiming it every lease
  period (`CaseRuntime::drop_due_timer`); the instance's next save
  re-indexes it. Pinned by the compile pin's
  `a_pinned_v1_instance_fires_its_timer_on_v1` (the lock's v1 entry gains a
  timer between the two generations; v2 has none), the `cases::timers`
  surface KAT, and LIVE by `case_timers_runtime_tests` (the lock gains an
  older `RefundDesk` 0.9.0 whose only timer is PT3S: a pinned instance is
  indexed through real Postgres at THAT deadline, skipped by the first poll,
  and fires `OldReminder` on its own engine). `collect_timers` (latest-only)
  is test-only; generation reads `collect_versioned_timers`.
  **Hurl contracts are one per case**, from its LATEST definition, paired
  with its spec by case NAME — the older `{case}:{hash}` surfaces get none
  (`case_versioning_tests` pins exactly one contract per case with an older
  version on the first of two designs).
- **Schema**: `024400_case_versioning_audit.sql` (024000 frozen; B6 owns
  024300) re-keys `platform.case_definition` by `(name, version, hash)`
  ONCE (a `pg_constraint` guard keeps a re-apply from dropping and re-adding
  the key under ACCESS EXCLUSIVE); a pre-B7 row is backfilled `hash = <its
  hash>, version = ''` — a new insert's shape for a definition with no known
  release. **Rolling deploys**: a pre-B7 binary upserts `ON CONFLICT (name)`,
  which matches no unique index any more, so its `start_case` fails until its
  pods cycle (existing instances keep working) — cycle every pod before
  starting cases.
- **Classification** (`cases/versions.rs`): a changed case runs the
  upstream `phero_backend_cmmn::compat::{classify, check_versions}` against
  the lock's latest. CV6/CV7 version-rule violations, a BREAKING change with
  no `[[cases.migrations]] case/from/to` declaration in `domains.toml`
  (`codegraph_config::CasesConfig`), a declaration naming no deployed
  version, and two DIFFERENT declarations colliding on one hook stem are
  named refusals (identical declarations collapse); several deployed hashes
  under one release label WARN (a migration from/to it binds the LATEST of
  them). The report glue is copied from the upstream CLI
  (`phero-cli/src/commands/artifact.rs::report_compatibility` @ 4168a7a,
  private there).
- **Migration hooks**: each declared migration's hook SOURCE lives beside
  the lock (`case_migrations/{case}_{from}_{to}.rs`, scaffolded ONCE: an
  `ITEM_MAP` of kept → itself / removed → dropped, the classified changes in
  its doc, `migrate` over `remap_plan_items`) and is copied verbatim into
  `src/cases/migrations/` on every run (the `[events] handlers` precedent);
  the regenerated `migrations/mod.rs` registry (`MIGRATIONS`,
  `hook(case, from_version)`) is declared only when a migration exists.
  `GRAPH_FORMAT_VERSION` 22 → 23 (`CaseNode.case_def_json`; master took
  21 → 22 for #896 first).
- **Gates**: `cargo test -p codegraph-generate --lib -- cases::` (versions
  KATs incl. revert, tamper over case_def, dedupe/collision, label warning;
  the admin Cedar policy; hurl admin legs; the re-pinned B1 hashes + the
  024400 pin) · `--test case_versioning_tests` (driver: CV6 refusal writes
  nothing, undeclared major refused naming the declaration, declared → both
  versions + lock beside domains.toml + hook source; a WIPED output tree
  regenerates with the lock and the hand-edited hook intact; the doctor lock
  check) · `--test case_runtime_compile_tests` (scratch crate: two
  generations over one output, v2 a BREAKING rename; `tests/case_versions.rs`
  — v1/v2 side by side, the declared hook, the admin endpoints, and a pinned
  v1 instance completing its v2-removed human task through the route + the
  worklist and its v2-renamed service task through the v1 binding + launch +
  settle; an unpinned multi-version instance is a 409) · `--test
  case_versioning_runtime_tests -- --ignored` (live Postgres: 024400 over the
  pre-B7 band + re-apply, the key + backfill + run-once guard, two versions
  coexisting, pins surviving the CAS update, `case_audit` tenant RLS, the
  EMITTED stuck-cases read; CI `ops (cases)` shard + `just
  ops-case-versioning`) · `--test artifact_kit_tests`.
- **Upstream gaps**: make the `artifact check --against` glue public in
  `phero_backend_cmmn::compat`; cmmn-rs exposes no trace of UNSATISFIED
  sentry evaluations (only `SentrySatisfied` history), so "every sentry
  evaluation" is the fired subset. **Deferred**: an admin route that applies
  a migration hook and re-pins a stored instance; audit retention; an OTel
  span link across the outbox hop.
- **Template fragments** (the 500-line template budget): the grown case
  templates include `cases/runtime/settle_dispatch.tera` (mod.tera's settle
  + outbox methods), `cases/repository_trace.tera`, `cases/dispatch_audit.tera`
  + `cases/dispatch_settle.tera`, and `cases/router/admin.tera` — split at
  line boundaries, byte-identical render (the B1 hash pins hold).

## Namespaces as first-class citizens (issue #267)

Namespace = where a type lives + what it can see (hierarchical, dotted,
import-based); domain stays the bounded-context/deploy boundary. Core-only
slice — producers (mox/rosetta/JSON-`$id`) connect in #268.

- **Node + edge**: `NamespaceNode { fqn, parent, source }`
  (`types/namespace.rs`), `:Namespace` label,
  `ingest_namespace`/`list_namespaces`; `EdgeType::InNamespace` links a
  Schema to its Namespace.
- **Model**: `SchemaNode.namespace`/`SchemaClassificationData.namespace`
  (`#[serde(default)]`, read-compat with old payloads); schema_id contract =
  `<ns>::<Name>` when namespaced, legacy id verbatim otherwise
  (`qualified_schema_id`); title uniqueness is scoped per namespace with
  collision policy first-plain → namespace-qualified → numeric suffix
  (`disambiguate_schema_ids`).
- **Edges**: `InNamespace` (Schema → Namespace, shared),
  `NamespaceParent` (child → parent; also persisted flat on the node),
  `NamespaceImports` (`EdgeProperties.import_wildcard`/`import_alias`),
  `NamespaceDepends` (derived via `derive_namespace_depends` through the
  domain `depends_on` plane; enum + DDL exist, nothing ingests it).
- **Graph plumbing**: GraphIngestor `ingest_namespace`/`ingest_namespace_import`;
  GraphQuerier `list_namespaces`, `list_schemas_by_namespace(fqn, recursive)`,
  `get_namespace_imports`, `namespace_generation_order` (deterministic Kahn:
  imported-before-importer, lexicographic fqn tie-break, cycle = error naming
  members — `topological_namespace_order`). Mock + Grafeo + CachingQuerier
  all implement them.
- **Config** (`domains.toml`): `[namespaces."cdm.base.datetime"]` with
  optional `domain = "…"`. BOTH TOML spellings normalize to the same FQN
  (quoted flat key or nested unquoted tables — nested intermediates are path
  segments, not declarations; a level is declared when it has `domain` or is
  a leaf). `domain` is reserved at every level; unknown scalar keys and
  malformed fqns are parse errors. Discovered-but-undeclared namespaces are
  allowed — the declared set is only the validation baseline.
- **Validation** (`validate.rs`, no-op when the graph has no namespaces):
  `namespace_import_undeclared` (Error — target not in graph/allowlist),
  `namespace_import_undeclared_dependency` (Error — cross-domain import
  without `depends_on`, mirrors `fk_target_undeclared_dependency`;
  namespace→domain resolution: config `domain` (own or nearest declared
  ancestor) wins, else unique member-schema domain),
  `namespace_domain_conflict` (Warning — declared domain vs observed DIRECT
  member-schema domains disagree), `namespace_domain_unknown` (Error — a
  declared `domain` names no `[domains]` key; issue #281).
- Back-compat is pinned: namespace-less graphs trigger zero namespace checks,
  `SchemaNode.namespace` stays `None`, and generated output is unchanged.
  Gate: `cargo test -p codegraph --test namespace_tests`.
- **Declared domains drive the producers (issue #281)**: the mox and
  rosetta bridges resolve a package/namespace's domain through ONE function,
  `mox_ingest::resolve_domain` — the declared `[namespaces."fqn"].domain`
  (own entry, else the NEAREST DECLARED ANCESTOR, via
  `DomainConfig::declared_namespace_domain[_known]`) wins, then an exact
  domain key, then the last segment. `[namespaces."cdm"] domain = "cdm"`
  therefore folds every `cdm.*` namespace into one domain (and makes their
  mutual imports same-domain, so no `depends_on` edges). A declaration naming
  no `[domains]` key is NOT honored by producers (last-segment fallback) and
  is a hard `namespace_domain_unknown` validation Error. Validation reads the
  same ancestor-aware assignment; `namespace_domain_conflict` judges DIRECT
  member schemas only (an intermediate parent like `cdm.base`, whose children
  legitimately live in several domains, no longer warns); and
  `namespace_import_undeclared_dependency` reports ONCE per undeclared domain
  pair, listing every import the one `depends_on` edge would cover. Doctor's
  rosetta "no domains.toml entry" WARN consults the same resolver. Gates:
  `namespace_tests` (the four #281 pins), `rosetta_bridge_tests ::
  declared_namespace_domain_wins_over_the_last_segment`, and the in-crate
  `mox_ingest` `resolve_domain` KATs.

### Source bridging + namespace-aware generation (issue #268)

Producers now populate the #267 plane; generation consumes it behind the
`namespace_layout` gate.

- **mox** (`ingest/mox_ingest.rs`): `package <dotted.name>` → NamespaceNode
  (source `"mox"`) + dotted `NamespaceParent` chains + `SchemaNode.namespace`
  + `InNamespace` edges for every bridged class/enum schema. The pherolang grammar
  REQUIRES a package, so every compilable mox model is namespaced; the mox
  equivalence gate pins that this changes NO generated output (flat layout is
  namespace-inert). New `MoxIngestStats::namespaces` counter (displayed only
  when non-zero).
- **rosetta** (`ingest/rosetta_ingest/`): `namespace a.b` → NamespaceNode
  (source `"rosetta"`); `import a.b.*` / `import a.b as x` → NamespaceImports
  edges (wildcard/alias payload; the lowered `imported_namespace` string
  embeds `.*` — strip it). Import-only targets (e.g. the sigil builtins'
  `com.rosetta.model`) land as `"discovered"` nodes so import edges resolve
  and #267 validation sees them — a cross-domain import without
  `depends_on` is a hard validation error (the rosetta_bridge fixture's
  domains.toml declares one). Schemas carry `namespace` + `InNamespace`.
  `RosettaIngestStats::{namespaces, namespace_imports}` now count ingested
  nodes/edges.
- **JSON** (`ingest/async_ingest.rs`): a schema joins a namespace ONLY when
  it declares one — `$namespace` verbatim, else `$id` path-derived
  (`https://cdm.example/cdm/base/datetime/Foo.json` → `cdm.base.datetime`;
  host skipped, filename dropped; bare-host/filename-only/`urn:` ids → None).
  No declaration ⇒ namespace-less ⇒ byte-identical back-compat (NOT a
  domain-name default). Source `"json"`; inline `#/$defs` children inherit
  the parent's treatment (they generate as its children). Classification
  scoring is unchanged — `classify_domain` operates over domain-assigned
  schemas that may span namespaces (`SchemaClassificationData.namespace`
  rides through).
- **Generation order** (`codegraph-generate` `compute_generation_order`):
  when the graph has namespaces, per-domain emission order ranks titles by
  `namespace_generation_order` (imported-before-importer, namespace-less
  last, title tie-break) and the title-claim key becomes `(namespace, title)`
  — same title in two namespaces are two types. Namespace-less graphs take
  the exact pre-#268 path (byte-identical). An import cycle is a hard
  `Error::Config`.
- **`namespace_layout` gate** (profiles.toml `[features]`, default OFF =
  flat/byte-identical): helpers `namespace_module_path`/`namespace_module_rust`
  in codegraph-core (`cdm.base.datetime` → `cdm/base/datetime` /
  `cdm::base::datetime`), threaded via `BuildPlan.namespace_layout` →
  `ProjectConfig.codegen.namespace_layout`. When ON and the schema carries a
  namespace: `sea_orm_entity` emits `src/entity/{ns}/{module}.rs`, `dto` +
  `dto_included` + `repository` emit under `src/domain/{ns}/{module}/`, the
  repository emitter references `crate::entity::{ns}::{module}` and
  registers/imports DTO types on namespace-derived module paths
  (type_registry keeps handler imports coherent). SvelteKit/API URL
  segments stay title/api_path_segment-based — namespaces are NOT URLs.
  Deferred (audit list): handler/app_state/query/command template-level
  `crate::domain::{domain}::…` strings, child entity file paths, include
  TARGET namespace resolution, cornucopia/grpc/openapi paths.
  Gates: `cargo test -p codegraph --test namespace_bridge_tests`,
  `namespace_graph_parity_between_equivalent_json_and_mox_models` in
  `mox_equivalence_tests.rs`.

## IFML Integration

### Overview

IFML (Interaction Flow Modeling Language) DSL integrated alongside JSON Schema as a
**complementary primary input**. JSON Schema defines the data model (entities/fields),
the IFML DSL defines the interaction model (views/navigation/events). Both feed into
the same Grafeo graph, linked by data binding edges. The authoring loop:
`codegraph ifml-scaffold` emits a starter `.ifml` from the model (`--mox-files` / `--rosetta-files`, or legacy `--schemas`) → user edits it
(LSP validates `data:`/`fields:`/navigate targets/modules) → `codegraph ifml-generate`
renders behavior-wired SvelteKit pages + Playwright tests. Component quality parity is
achieved by mapping IFML elements to handcrafted components via `ifml-components.toml`.

### Architecture layers

Note: the IFML generators live in `codegraph-generate` (moved out of the `codegraph`
crate); older docs referencing `crates/codegraph/src/generate/ifml/` are stale.

| Layer | Location | Technology |
|-------|----------|------------|
| **DSL Parser** | pherolang `crates/phero-ifml` (git dep, rev-pinned) | logos lexer + chumsky parser (Pest left the graph with pherolang 0.3), consumed via `use phero_ifml::*` |
| **AST types** | pherolang `crates/phero-ir/src/ifml.rs` (re-exported by `phero-ifml`) | Serde-serializable AST + `render_expression()` (camelCase, type-tagged wire format) |
| **Grammar** | pherolang `crates/phero-ifml/src/parser/mod.rs` | Normative EBNF in the parser module docs (the `.pest` file is gone; `docs/IFML.md` stays non-normative) |
| **Tree-sitter grammar** | `codegraph-vscode/grammar/grammar.js` → `crates/tree-sitter-ifml/src/parser.c` | LSP/editor parsing; regenerate with `npx tree-sitter-cli generate --abi 14` |
| **Graph model** | `crates/codegraph-core/src/types/ifml.rs` | 7 node types, 16 edge types, `NavigationFlowRecord`, `ModuleUseRecord` |
| **Grafeo DDL** | `crates/codegraph-grafeo/src/schema_ddl.rs` | GQL CREATE statements |
| **Grafeo ingestor** | `crates/codegraph-grafeo/src/ingestor/` | GQL INSERT for IFML nodes (extra node props like `conditional_expression`/`module_uses`/`roles` persist without DDL changes) |
| **Grafeo querier** | `crates/codegraph-grafeo/src/querier/` | GQL MATCH queries for IFML (nav flows resolve component → owning ViewContainer) |
| **GraphIngestor trait** | `crates/codegraph-core/src/traits/ingestor.rs` | 6 IFML ingest methods |
| **GraphQuerier trait** | `crates/codegraph-core/src/traits/querier.rs` | 9 IFML query methods (incl. `get_ifml_action_triggers`, `get_parameters_for_view`) |
| **CachingQuerier** | `crates/codegraph-core/src/caching_querier.rs` | Delegates IFML queries |
| **Ingestion bridge** | `crates/codegraph/src/ingest/ifml_ingest.rs` | AST → GraphIngestor (`IfmlIngestStats` incl. module_uses/actors) |
| **Scaffold CLI** | `crates/codegraph/src/ifml_scaffold.rs` | model (.mox / .rosetta / legacy JSON) → starter `.ifml` via `driver::ingest_classified_model` — the run's own ingest + classification, issue #285 (parse-verifies its own output) |
| **IfmlQuerier** | `crates/codegraph-generate/src/ifml/querier.rs` | Lossless model assembly (real event actions, params, bindings) |
| **Dependency sort** | `crates/codegraph-generate/src/ifml/dependency_graph.rs` | Kahn's algorithm (drives emit order) |
| **Route generator** | `crates/codegraph-generate/src/ifml/route_generator/` | Behavior-wired SvelteKit pages (events → goto/submit handlers, testids) |
| **Nav generator** | `crates/codegraph-generate/src/ifml/navigation_generator.rs` | Route map + type helpers |
| **API path resolution** | `crates/codegraph-generate/src/ifml/api_paths.rs` | Entity → real endpoint (API model > ApiResource > legacy guess) |
| **E2E generator** | `crates/codegraph-generate/src/ifml/e2e_test/` (module split: `assembly`/`fixtures`/`render`/`spec_payload`/`ux_plans`/`pom`/`pom_render`/`kernel`) | Playwright specs (render/click-through/validation/CRUD) + the POM (kernel + per-view page classes) |
| **Component mappings** | `crates/codegraph-config/src/ifml_components.rs` | `ifml-components.toml`: IFML element → handcrafted component |
| **Templates** | `crates/codegraph-generate/templates/ifml/` | Per-framework `page.tera`/`page_load.tera`/`navigation_map.tera` |
| **Profile caps** | `crates/codegraph-generate/src/ifml/profiles.rs` | `ifml_backend` + `ifml_route_{fw}`/`ifml_navigation_{fw}`/`ifml_e2e_test_{fw}` |
| **LSP server** | `crates/codegraph/src/lsp/` | lsp-server crate; diagnostics (unknown entity/field/navigate target/module), completions |
| **CLI** | `crates/codegraph/src/cli.rs`, `main.rs` | `ifml-scaffold`, `ifml-generate`, `--ifml-files`, `--ifml-components` |

The `ast-ifml` AST (`crates/ast-ifml/src/generated/mod.rs`) is committed and is the
source of truth; plain builds never regenerate it. Codegen is opt-in: run
`AST_GEN=1 cargo build -p ast-ifml` only after changing the IFML grammar
(`crates/tree-sitter-ifml`), then commit the regenerated file (issue #221).

### IFML DSL syntax (C-like)

```ifml
domain "sales" { schema "sales"; }

actor "Admin" { role: admin; }

view "CustomerList" {
    label "Customer Management";
    landmark: true;
    roles: [admin, manager];

    component "grid" {
        type: list;
        data: Customer;
        fields: [name, email, phone, status];

        on select(row) if row.active == true -> navigate("CustomerDetail", { customerId: row.id });
    }
}

view "CustomerForm" {
    params { id: Uuid, slug: String = "home" };

    component "editor" {
        type: form;
        data: Customer;
        field title -> input text {
            required: true;
            validations: [len(title) > 2];
            messages: ["Title too short"];
        }

        on save -> navigate("CustomerList");
    }
}

view "Dashboard" {
    use "Pagination" as pager { page_size: 25 };
}
```

Guards (`if <expr>` on views/components/events), validation messages (positionally
paired with `validations`), param defaults, module instantiation and actors all parse,
persist to the graph, and flow into generation (messages → `data-validate-message`,
defaults → load-fn fallbacks). Actor declarations are parsed/counted only — no node
type yet; role-based route-guard codegen is deferred.

Module composition (pherolang grammar, carried through the pin moves): `ModuleDeclaration.module_uses`
(`use "Other" as alias { overrides };` inside a module body) ingest as
`ModuleDefinitionNode`s (`ingest_module_definition` — trait + Grafeo +
Mock; internal uses ride the node prop AND module→module
`HasModuleDefinition` edges, view-level uses gain resolvable view→module
edges), counted in `IfmlIngestStats.module_uses`; `get_ifml_modules` reads
them back (trait + Grafeo + Mock + CachingQuerier). Deep navigation
(`a.b.c` folded `FieldAccess` chains) parses and composite `filter:`
expressions persist in canonical DSL source (`render_value_expression` —
identifiers stay verbatim).

### IFML node types (Grafeo graph)

| Node | Purpose |
|------|---------|
| `ViewContainer` | A screen/page with views, params, components |
| `ViewComponent` | A UI element (list, form, details) with data binding |
| `Event` | User or system event triggering navigation/actions |
| `Action` | Business logic invocation |
| `ParameterDefinition` | In/out/inout params on views |
| `DataBinding` | Connection to JSON Schema entities |
| `ModuleDefinition` | Reusable interaction pattern |

### IFML edge types

`ContainsViewContainer`, `ContainsViewComponent`, `HasEvent`, `NavigationFlow`,
`DataFlow`, `HasParameter`, `HasDataBinding`, `BindsToEntity`, `BindsToProperty`,
`TriggersAction`, `ActionEvent`, `HasModuleDefinition`, `HasConditionalExpr`

### IFML DSL to graph flow

```
JSON Schema → ifml-scaffold (CLI) → starter .ifml → user edits (LSP)
.ifml file → Pest parser → AST → GraphIngestor (GQL INSERT) → Grafeo graph
                                                                    ↓
JSON Schema → SchemaLoader → GraphIngestor (GQL INSERT) → Grafeo graph
                                                                    ↓
                    IfmlGraphQuerier (lossless: actions/params/bindings)
                                                                    ↓
              route_generator (behavior-wired pages) + e2e_test (Playwright)
```

### Component mappings (`ifml-components.toml`)

`--ifml-components <file>` (on `generate`/`run`/`ifml-generate`) maps IFML elements to
handcrafted components so generated pages reach parity with the entity-scoped UI
pipeline. Resolution priority: **component name → type → semantic role → kind**
(`table`/`form`/`details`/`chart`), optionally scoped with `view = "Name"`:

```toml
[[component]]
kind = "table"
path = "$lib/components/DataTable.svelte"
export = "DataTable"
testids = { root = "data-table", row = "data-row" }
```

Mapped components render as import + invocation with conventional props (`data`,
`fields`, testids); unmapped components fall back to built-in templates. Fallback
markup carries stable selectors: `{component}-{table,row,form,submit,error,details}`
— the e2e generator's contract.

### Semantic UI layer (issue #196)

The mapping ontology includes a closed `SemanticRole` enum (strict TOML validation):
`action-control`, `navigation-control`, `field`, `selection-field`, `collection`,
`modal-view`, `presentation-container`, `display`, `shell`, `pagination`. The route
generator computes a role per slot (form save/cancel buttons → `action-control`,
dropdown/radio inputs → `selection-field`, `modal: true` views → `modal-view`, xor
containers → `presentation-container`, landmark views → `shell`, paginated lists →
`pagination`), and mappings match on it between the name and kind tiers.

Design-system packs: `--ifml-design-system shadcn-svelte` (or
`ifml_design_system = "shadcn-svelte"` in profiles features; CLI > profile > none)
loads a built-in pack (`crates/codegraph-config/src/packs/shadcn-svelte.toml`,
embedded via `include_str!`) covering all 10 roles. Project `--ifml-components`
entries are merged BEFORE pack entries, so they shadow pack entries per tier; pack
entries fill gaps. Unknown pack names error strictly. No-pack output is byte-identical
to pre-ontology output (all role-driven rendering is mapping-gated).

Mapping-gated generation beyond whole components: mapped `action-control` buttons
(`<Button onclick={submit_editor}>`), `modal-view` wrappers (`<Dialog bind:open>` +
`&dialog=open` nav params + close handler), `presentation-container` wrappers around
xor containers, and a `+layout.svelte` nav shell emitted from landmark views when a
`shell` mapping resolves. Control inference from domain types lives in
`crates/codegraph/src/ifml_control_inference.rs` (codelist → dropdown + selection-field
with values, entity-ref → dropdown + options note, email/password/number/datetime/uuid
heuristics) — used by `ifml-scaffold`; route-generator unification is a follow-up
(generate crate lacks classifier deps). Known limitations: nested containers flatten
into separate view containers (no Tabs grouping), layout nav hrefs keep event-scoped
binding expressions verbatim.

### Workflow + authorization-driven UI (phase 4)

View `roles: [...]` thread from the graph into the load context; views with roles
emit a SvelteKit `redirect(303, '/')` guard in `+page.ts` checking `currentRoles()`
against `viewRoles`, plus a one-time `src/lib/roles.ts` helper (never overwritten)
reading `globalThis.__USER_ROLES__` (real auth sets this, e.g. from `+layout.ts`
server data). Components bound to entities with a `domains.toml` workflow
(`WorkflowConfig`) render `data-workflow-state`/`data-workflow-terminal` badges
(`{component}-state` testid) across list/details/form markup, and the e2e generator
emits `{view}.workflow.spec.ts` (API fixture → initial-state assertion), mirroring
the entity pipeline's workflow test convention. Both are presence-gated: no roles /
no workflow → byte-identical output. Deferred: transition buttons, mapped-component
badge parity, DSL-level state guards.

### pherolang authorization integration (issue #199)

The IFML DSL supports `import "<path>.actor";` (top-level, `.ifml`-relative) and
view `requires: [Capability, ...];`. codegraph depends on the pherolang crates
(`phero-ir`, `phero-driver` as workspace path deps — git-pin at release): policy
parsing/typechecking stays in pherolang, codegraph consumes the typechecked
`ActorModel`. `crates/codegraph/src/ifml_actor_import.rs` resolves `.json`
artifacts (`ActorModel::from_json`) or `.actor` sources
(`phero_driver::compile_actors_str` with transitively collected `.mox` domains),
merges+dedups imports, and ingests via `ingest_actor_policy` (diagnostics warn,
never fail generation; `imported_policies` stat).

Graph model (`crates/codegraph-core/src/types/authorization.rs`): `ActorNode`
(`kind: human|agent`, `extends`), `CapabilityNode` (class bound), `GrantEdge`
(permit/forbid + `when_expr` + obligations JSON), `ActorPolicy` singleton
(blocks + never_both); DDL in schema_ddl.rs (`when` is reserved → `when_expr`).
`resolve_effective_permits` walks `extends` chains — forbid wins over permit,
duplicates collapse, deterministic order.

Guards (capability primary, roles compat): views with `requires`/`roles` emit a
two-check `+page.ts` guard — `can(c)` from `ROLE_CAPABILITIES` (policy-derived,
generation-time effective permits) ∪ `globalThis.__USER_CAPABILITIES__`, plus the
roles check — denial redirects to the first unguarded view. `src/lib/roles.ts`
(one-time) carries `currentRoles()` + `can()`. Controls in guarded views gate
behind `{#if}` matching the load guard exactly (whole-component invocations never
wrapped; unguarded views byte-identical). LSP warns on unknown capabilities/actors
when the document's imports resolve to a policy. E2E emits persona tests per human
actor (`addInitScript __USER_ROLES__`). Deferred: react/vue/flutter guard parity,
role-conditional per-control capabilities, delegation/purpose persistence
(currently dropped in conversion).

### Actor policy sources + role mapping (epic #227: #235–#239)

An actor policy no longer needs an `.ifml` file. Four sources reach ONE
divergence-checked writer (`crates/codegraph/src/policy_sources.rs` →
`ifml_actor_import::ingest_actor_policy_merged`):

- **Sources.**
  - `--actor-files <x.actor|x.json>` (repeatable) on `run`, `ifml-generate`,
    `doctor`, `lsp` and the scaffolded wrapper (`RunArgs.actor_files`, driver
    Pass actors).
  - Inline `actors { … }` blocks in a `.mox` model (upstream
    `phero_ir::Package::actors`; the mox stats line gains `, N actor blocks`).
  - The legacy `.ifml` `import "x.actor"`.
  - An owned case's `.actor` imports (#874).
- **Explicit inputs are hard errors.** A missing or uncompilable
  `--actor-files` input is `Error::ActorModel`; policy imports keep
  warn-and-continue.
- **Overlap rule (#238).** The SAME declaration collapses: the same file
  through two sources, or an identical redeclaration. A DIVERGENT one is a hard
  `Error::PolicyConflict` naming both declaring files. Divergent means:
  - an actor's `kind`/`extends` differs;
  - a capability's class differs;
  - a grant key's (actor, capability, `when`, session kind) permit/forbid set
    differs.
- **Provenance.** Each `ActorNode`/`CapabilityNode` carries `source` (its
  declaring file, a Grafeo nullable prop). It is diagnostic only, so
  `GRAPH_FORMAT_VERSION` is not bumped: a warm cache never re-runs the check.
- **No duplicate nodes.** Grafeo `insert_actor_policy` skips an
  already-registered actor/capability. Before, a policy reached twice inserted
  duplicate nodes; the mock keyed by name and hid it.
- **Cache inputs.** `artifact::collect_policy_inputs` hashes `--actor-files`
  and every `.ifml` `.actor`/`.json` import into the graph-cache inputs.
- **Doctor.**
  - `--actor-files` compile and merge-check ("PASS actor policies — …"; a
    conflict is a hard FAIL).
  - The files join `gather_cross_surface`, so union integrity and graph
    analytics see them.
  - The LSP uses `--actor-files` as the fallback policy for `.ifml` documents
    without imports.

**Role → actor mapping (#239).** `[rbac.role_actors]` in domains.toml maps an
org role to the actors a session holding it acts as:

```toml
[rbac]
roles_hierarchy = ["owner", "manager", "hr_admin", "member", "employee"]

[rbac.role_actors]
hr_admin = ["Finance"]
```

- **One resolver.** `codegraph_generate::authz::role_actors` is the only
  role→actor mapping. It is read by the service-op `PolicySurface`, the case
  gate, the Cedar case policies and the IFML hydration layouts. Unmapped roles
  keep the BaseJump convention: an actor whose snake_case name is the role,
  else `owner` → the first actor and `member` → the last.
- **Session roles.** `authz::session_roles` = the BaseJump four in their
  historical render order, plus every extra hierarchy role. Absent map ⇒
  byte-identical output.
- **Validation.**
  - A key outside the hierarchy, or an empty list, is a parse error.
  - An actor the policy does not declare is the run-path `rbac_role_actors`
    Error.
  - A human actor no session role reaches (no role maps to it and no
    reachable actor `extends` it) is the run-path `rbac_unreachable_actor`
    Warning, and a `WARN actor policies` line in doctor over `--actor-files`.
    Both print `authz::unreachable_actor_message` (crewbase#103: `actor
    Advisor` with no `advisor` role). Note the convention's `member` → last
    actor is the alphabetically LAST actor (Grafeo reads actors sorted).
- **HTTP guard.** `src/middleware/permission.rs` no longer hard-codes the
  matrix. `role_allows(role, resource, action)` ranks the role in the emitted
  `ROLES_HIERARCHY` against the operation's minimum:
  - the minimum is the `RESOURCE_MINIMA` entry (configured `min_roles`, keyed
    `{domain}:{path_segment}`), else `DEFAULT_MINIMA`;
  - `PermissionConfig::role_minima()` is the ONE minima derivation the DB
    `role_enforced_*` RLS policies read too;
  - with the defaults the guard is exactly the old matrix.
- **Recorded, not fixed.**
  - The DB `role_rank` still normalizes `member` → `employee`.
  - The workers permission module still accepts everything (pre-existing TODO).
- **Gates.** `cargo test -p codegraph --test policy_sources_tests` (7) and
  `--test rbac_permission_guard_tests` (4). The latter includes the #551
  compile pin: the generated guard is compiled in a scratch crate and its tests
  RUN. Plus the in-crate `authz::tests` and
  `ddd::service_ops::tests::role_actors_map_custom_roles_onto_policy_actors`.
- **Record.** `docs/tdd/227-policy-sources.tdd.md`.

### Reverse inference: `codegraph ifml-derive` (phase 5 spike)

`codegraph ifml-derive --from-svelte <dir> [--output app.ifml]` parses SvelteKit
`.svelte` pages (`tree-sitter-svelte-next` for markup; string scanning for script
handlers) and infers an IFML model: routes → views, `<form>`/inputs/selects → form
fields, `onclick`/`on:click` handlers → events (save/cancel/click heuristics),
`goto()` → `navigate()` with identifier bindings, confident single-segment `fetch()`
→ `data:`. Output is parse-verified like `ifml-scaffold`; skips (nested containers,
unnamed controls, non-confident fetches, non-page files) are reported on stderr.
Known spike limitations: `function NAME` handlers only (arrow consts fall back to
`action()`), flat one-level inference, best-effort target naming, naive
singularization, plain/dotted-identifier bindings only, no `type: list` inference
(row clicks become view-level `select(row)` events).

### IFML Playwright tests

`ifml_e2e_test` (profiles.toml ui section, expanded per framework) emits
`{fw}/tests/ifml/{view}.spec.ts`: render tests always; click-through (per
NavigationFlow, API-created fixtures, `waitForURL` with bound params), validation
negatives and CRUD round-trips only when the bound entity is schema-backed (runs
without schemas degrade to render tests). Emitted `playwright.config.ts`/`package.json`
never overwrite existing files; the config gains env-gated Bearer auth
(`API_KEY` → `extraHTTPHeaders`, issue #574 S1) for runs against an
authenticated API.

### IFML remote-functions data plane (issue #557, `ifml_remote_functions`)

Master's first #557 slice resolved `PUBLIC_API_URL` and attached a
`PUBLIC_API_KEY` Bearer on CLIENT-side fetches — the key is baked into the
browser bundle. The `ifml_remote_functions` feature (default/fullstack ON;
absent = the client plane, byte-identical) replaces it with SvelteKit
**remote functions** (kit ≥ 2.27, now the SvelteKit 3 line; `experimental.remoteFunctions` +
`compilerOptions.experimental.async`): per-view colocated
`src/routes/[{group}/]{view}/data.remote.ts` modules whose
`query('unchecked', …)` / `command('unchecked', …)` exports execute on the
SvelteKit server and post through an if-absent `$lib/server/api` helper
(`apiFetch`) against the origin with `Authorization` forwarded from the
incoming RPC request's header (per-persona test keys arrive via
`extraHTTPHeaders` — RLS isolation stays real). The browser only calls kit's generated
same-origin RPC endpoints — the origin and credentials never reach the
client, and the split-topology 404/401 class (the issue's failure mode)
disappears with no CORS/proxy dependence. `+page.ts` loads keep their
`result.items/item/formData/params` contract (guards/POM untouched) and
await the queries; submit/transition/#559-action posts call commands
returning `{ ok, message? }` (the formError UX is preserved). The skeleton
emits TWO variants gated on the flag (base: kit `^2.20` + plain vite
config; remote: kit `^2.27` + the experimental options) — files are
if-absent, so flipping the flag on an existing tree needs
`svelte/package.json` + `svelte/vite.config.ts` removed to pick the new
toolchain up. The gate fixture carries the flag and the gate harness now
threads `plan.codegen` flags (`ifml_e2e_auth` was silently dropped there
forever); the #572-era `EXPECTED_FAILURES` ledger in `assert_gate_specs`
is RETIRED — S5 fixed its root causes (POM `data-view` scoping roots for
the denial-presentation collision; `params.*` → `viewParams.*` navigate
binding lowering + created-id-preferring submit navigation with
`{ ok, id }` command returns; load-level 401/403 → denial-target
redirect) and the T3/T4 spec runs assert zero failures. The POM fill
methods and journey hops are hydration-robust (expect-refill/toPass
retry — the #562 re-render-race lesson applied to the pre-hydration fill
race), which re-blessed the IFML flag-off canaries
(`ux_rules_pre_feature_ifml_tree` + `forms_pre_feature_ifml_tree`).
Related surfaced-and-fixed: fixture POST bodies stripped the
workflow-managed `status` key (create DTOs `deny_unknown_fields`, #539
voided the "inert key" premise) and follow the DTO wire-key casing
(`Fixture.casing` / `form_payload_block(casing)`); journey fills quote
typed literals and use valid emails. Deferred: component-level awaits
(retire `+page.ts`, #571); the #572 denial-presentation/journey-arrival
fixes.

### Plane upgrades (issue #574 S4, `ui_live_queries`)

Three upgrades over the remote-functions plane, all riding the existing
flags except the last:

- **S4a — single-flight refreshes**: every mutating command's server
  handler refreshes the PAIRED query so the fresh data rides the command
  response (kit single-flight semantics — verified against kit's client
  runtime: command responses apply `data.q` payloads to the matching
  instances keyed by serialized args; loads re-run via `invalidateAll`
  hitting the fresh instance cache, no second data fetch). IFML
  (`route_generator/remote.rs`): Transition/Op refresh the module's
  by-id query; Update refreshes by-id + the plain (arg-less) collection;
  Create refreshes the plain collection only; PAGINATED collections are
  never refreshed blind (the command cannot know the load's page args —
  kit keys instances by args). The Create/Update merged args type carries
  `id: string | null`, so their refresh guards `if (args.id)`. Entity
  (`ui/remote.rs`): `transitionItem`/`updateItem` refresh `getItem`;
  `delete{E}Child` now takes `(childId, parentId)` (the page passes
  `item.id`) and refreshes the children query; the webhook settings
  commands refresh `getEndpointData` (`deleteSubscription` takes
  `(endpointId, subscriptionId)`).
- **S4b — the FetchState lift**: `FetchState::next` (route_generator/
  context.rs) no longer first-wins per kind — EVERY api-backed component
  claims its fetch; the SECOND claimant of a kind gets a js_name-prefixed
  load key (`result.sidebar_items` / `data.sidebar_items`, also
  `_item`/`_formData`) carried on both component contexts, with the
  mapped-component props + workflow badge html rebound when prefixed.
  First claimants keep the bare keys — every pre-S4 view renders
  byte-identically. `query.batch` was evaluated and REJECTED: kit dedupes
  identical-arg invocations within a page (same-instance sharing), and
  generated multi-component views either bind the same collection with
  identical args (already deduped) or different collections (different
  query ids — batch is per-query-function), so batch adds nothing; the
  record lives in the PR.
- **S4c — `query.live`** (new `ui_live_queries` feature, parse default
  OFF / shipped profiles + init scaffold ON; requires
  `entity_remote_functions` — emission gates on BOTH): the entity detail
  module gains `getWorkflowLive` (a 5s poll of the `/workflow` read) and
  the webhook detail module gains `getDeliveriesLive`; the pages consume
  the instances REACTIVELY browser-side (`browser ? live(id) : null` —
  kit does not start streams during SSR) with the load payload as the
  SSR fallback (`wfLive?.current ?? item.workflow_state`). **IFML parity
  (the #574 ledger)**: workflow-bound by-id components under the remote
  plane gain `get{Pascal}WorkflowLive` in `data.remote.ts` and the badge
  + transition buttons read the derived live state
  (`{js_name}_workflow_state`) with the fetched path as the fallback —
  the gate fixture carries the flag and the nightly workflow category
  exercises it. Flag off ⇒ byte-identical (entity-tree ux/forms canaries
  re-blessed for the scaffold-seeding diff, enumerated: the live exports
  + the page consumption blocks; the IFML route_generator pins pin the
  flag-off shape).
- **The #582 deferral retired — IFML 422 per-field mapping**: the
  Create/Update fail legs parse `error.details` into `fieldErrors` (the
  entity-plane leg verbatim) and EVERY IFML fail leg now reads the error
  OBJECT level (`created?.error?.message ?? created?.message` — the API
  body is `{ error: { code, message, details } }`; the old
  `created?.error ?? created?.message` read the object itself, a latent
  `[object Object]` bug). The TanStack submit leg maps
  `result.fieldErrors` onto the fields. Still deferred from #582:
  shadcn-pack field-component variants (the prop-contract design pass —
  DOM-event vs value-callback conventions across kits — needs its own
  slice; shipping it blind risks svelte-check breakage in consumer
  trees).

### Field-component variants (issue #582 deferral, mapping-gated)

The shadcn pack's `field` entry now carries **`field_props`** — a
prop-name → TS-expression table evaluated inside the TanStack
`AppField` children snippet (`value = "field.state.value"`,
`oninput = "(e) => field.handleChange(e.currentTarget.value)"`). The
route generator resolves the `field` role ONCE per typed form and
replaces the built-in TEXT slots with the mapped component; the
generator owns `name`/`data-testid`/`type`/`required` around the
declared wiring, so the POM fill/testid contract holds on the mapped
input. The prop-contract problem (the S4-era design blocker) is solved
by the wiring being DECLARED: the pack carries the exact expressions its
component accepts (shadcn Input spreads rest onto the native input), so
svelte-check arbitrates the real contract instead of a convention.
**Selection-field parity (the #574 ledger)**: the pack's
`selection-field` entry maps the dropdown slots to the generator-emitted
NativeSelect wrapper (`$lib/forms/fields/select-variant.svelte`,
if-absent emitted only when the entry is wired — it imports the
project's NativeSelect barrel): a REAL shadcn Select is not
slot-compatible (snippet-rendered items) AND would break the POM's
`selectOption` fill, so the wrapper composes NativeSelect — a native
`<select>` with the generator-owned name/testid/required/options (from
the field's closed value set) around the declared value/onchange wiring.
Radio slots keep their built-ins.
Declared-once details: a `field` mapping WITHOUT `field_props` is
skipped (never an un-wired slot); select slots WITHOUT a wired entry
keep their built-ins; the `AppField` children snippet is always
`{#snippet children(field)}` (the self-binding built-ins ignore the
param). No-pack / project-ahead-of-pack rules unchanged — mapping-gated,
so the byte-identity canaries (no-pack fixtures) are untouched. The
gate's `Input` stub mirrors the real component's rest-spread; the
nightly gate (shadcn fixture) compiles the wiring and the specs fill the
mapped inputs by name. Gate: the in-crate
`shadcn_field_variant_maps_the_text_slots` pin +
`form_plane_emits_the_select_variant_only_when_wired` +
`ifml_codegen_gate`
5/5 (33/33 specs). Still deferred from #582: ~~ResetButton~~ (landed,
#601); bits-ui Select composition (a real shadcn Select needs POM
selectOption surgery — the NativeSelect wrapper is the v1 contract).
- Swept en route: the gate-owned sweep spec's inner waitForURL window
  widened 2s→5s (parallel gate runs contend for the vite dev server; the
  toPass retry chain needs the headroom).
- Gates: in-crate `route_generator::tests` (single-flight pairing, 422
  fieldErrors, the multi-component lift) + `ui::remote::tests` (entity
  refreshes, the child parent arg, the live stream) +
  `entity_remote_functions_tests` (the live + refresh pins over the full
  pipeline) + the two nightly gates (`ifml_codegen_gate` 5/5 with
  33/33 specs, `entity_codegen_gate` — svelte-check + vite build over
  the query.live tree, the arbiter that caught the raw-block Tera leak
  and the `%`-into-svelte typo).

### Component-level awaits (issue #571, `ifml_remote_functions`)

The #571 endgame: under the remote plane the IFML components await their
queries DIRECTLY (`const grid_data = $derived(await getGrid(…))` — Svelte
experimental async), and the `+page.ts` data plane retires.

- **Guard-only loads**: views carrying `requires`/`roles` keep a THIN
  `+page.ts` (`guard_only` on the load context) — the integrated
  server-decided gating resolves the session's role tokens through the
  load `parent()` chain, which is load-only machinery; the guard-only
  load carries the guards + `result.params` and NO data awaits.
  Unguarded views emit no `+page.ts` at all. Flag-off keeps the client
  plane's full load (byte-identical — the IFML canaries are untouched).
- **viewParams from the page url**: the prebuilt `viewParams` const reads
  `page.url.searchParams` (`$app/state`) with the DSL defaults — the
  load's `result.params` is not on the component plane.
- **The await must sit on the QUERY PROXY directly.** Awaiting inside an
  async loader `function` detaches kit's reactive promise tracking (the
  wrapper's own promise never changes) — the nightly gate caught it as
  stale post-transition badges. The auth-surface denial (#572) rides
  `.catch(on_denied)` (one helper per page): it reads the proxy's promise
  synchronously so the tracking survives; a 401/403 redirects to the
  denial target.
- **The S4a endgame — invalidateAll retires**: the server-side
  single-flight `set()` updates the instance's raw value WITHOUT
  replacing its promise, so the await form does not re-fire on it alone.
  The transition/action handlers therefore refresh the PAIRED CLIENT
  instance (`void getInfo(viewParams.id).refresh()` — targeted, replacing
  the whole-page `invalidateAll()`), which replaces the promise and
  re-fires the deriveds. Pinned by
  `remote_transition_refreshes_the_paired_instance` and the nightly
  workflow specs.
- **Non-claimant components** (a details without an id param): their
  mapped props/badges still bind `data.*` — under the component plane
  there is no load payload, so those bindings become `undefined` (the
  runtime shape they always had).
- Gates: the in-crate `remote_component_awaits_replace_the_load_data_plane`
  + `remote_transition_refreshes_the_paired_instance` pins,
  `ifml_remote_functions_tests` (+page.ts retirement/thin-load pins over
  the full pipeline), and `ifml_codegen_gate` 5/5 with 33/33 specs (the
  arbiter for the proxy-tracking and redirect-from-derived semantics).
  The entity plane is a recorded non-goal (issue #571): its
  `+page.server.ts` loads carry the session leg and its gates typecheck
  without a live app run.

### Neutral server contract (issue #574 S1, `server_api`)


One env/auth story for EVERY server-side fetch in generated SvelteKit
trees — the IFML plane's remote functions AND the entity plane's
`+page.server.ts` loads. The helper source lives ONCE in
`codegraph-generate/src/server_api.rs` (`server_api_helper_ts()`);
`ui::scaffold` (entity, if-absent) and `ifml::route_generator` (when a
remote module needs it) emit the identical `src/lib/server/api.ts` — the
planes cannot drift.

- **Env names**: `API_ORIGIN` + `API_KEY`; the `IFML_API_ORIGIN`/
  `IFML_API_KEY` spellings read as DEPRECATED fallbacks (crewbase
  configured them days ago). The vite dev/preview proxy
  (`process.env.API_ORIGIN`) and the generated playwright config
  (`process.env.API_KEY` Bearer) renamed to match; the gate harness
  (`test_framework/playwright.rs` + `extras.rs`) sets the new names
  (`API_ORIGIN`/`API_KEY`/`GATE_API_KEY` — the last is the proxy's
  key-injection env).
- **Auth precedence** in `apiFetch`: (1) an explicit caller header — the
  entity loads pass the session's `locals.apiKey` this way; (2) the
  incoming request's `Authorization` header (persona keys on remote RPCs);
  (3) the session leg — `getRequestEvent().locals.apiKey` (hooks.server.ts
  parks the Supabase cookie session there); (4) `API_KEY ?? IFML_API_KEY`
  env. The `locals` read is cast (`as { apiKey?: string }`) because the
  IFML standalone `App.Locals` is empty while the entity one declares
  `apiKey`.
- **Entity loads** (`list_load`/`detail_load`/`edit_load` + the migrated
  `orgchart_load` template) fetch through `apiFetch` with
  origin-relative paths (`/api/{version}/…`) — `PUBLIC_API_URL`,
  `BASE_URL` consts, and `skFetch` are gone from the loads; the
  `PUBLIC_API_KEY` client plane (stores/api_client) is S2's retirement.
  This changed flag-off output UNCONDITIONALLY: the ux canaries
  (`ux_rules_pre_feature{,_ifml}_tree.sha256`) and the `policy_rls`
  full-tree hash snapshot are re-blessed in the same PR, and the review
  fixture regenerated — enumerated diff: every `+page.server.ts` (fetch
  through the helper), the new `ui/src/lib/server/api.ts`, and the two
  env names in the IFML tree's vite/playwright configs.
- Known gap (pre-existing, not S1): `UiOrgchartGenerator` has NO registry
  construction site — the `ui_orgchart` capability exists but no run path
  builds the generator, so the org-chart load is asserted against only at
  the template level.
- Gates: `cargo test -p codegraph --test server_contract_tests` (2,
  node-free) + the updated `ifml_remote_functions_tests` env pins +
  `server_api.rs` unit tests.

### Entity remote-functions data plane (issue #574 S2, `entity_remote_functions`)

The entity plane carried the #557 disease one plane over: browser-side
`#lib/stores/*` doing `apiGet/Post/Put/Delete` (including workflow
transitions) backed by `PUBLIC_API_KEY`, institutionalized in
`env_ts.tera`'s `defineEnvVars`. The `entity_remote_functions` feature
(default/fullstack ON, init scaffold ON; absent = byte-identical) applies
the proven #573 IFML pattern:

- **Per-route colocated `data.remote.ts`** (`ui/remote.rs`, Rust emitter
  mirroring `ifml::route_generator::remote`): list route `getList` (+ ux
  `deleteItem`), detail route `getItem` (+ `transitionItem`/`deleteItem` +
  per-child `get{E}Children` queries and `delete{E}Child` commands), edit
  route `getItem`/`updateItem`, create route `createItem`. Hierarchy-aware
  paths interpolate `args.parentId`/`args.grandparentId` — the LOAD passes
  route params to the server-side function. Commands return discriminated
  `{ ok } as const` unions (`{ ok, id }` from create — the created id
  navigates; `{ ok, state }` from transition — the panel updates).
- **Loads stay, slimmed**: `+page.server.ts` keeps the
  `items`/`item`/`children` contracts (POM/e2e hold) but awaits the remote
  queries — no `apiFetch`, no per-page 401 throw (the `(app)` layout guard
  owns the session redirect). Variant templates (`*_remote.tera`) are
  selected in Rust — flag-off templates are byte-untouched.
- **Pages call commands**: form/edit submit → `{ ok, message? }` error
  UX + `goto(result.id)`; detail transition/delete through commands; list
  ux-delete through `deleteItem`; child sections hydrate from the detail
  load and delete through the `onDelete` callback prop
  (`child_section_component.tera` under the flag — the apiDelete plane is gone).
- **Retirements under the flag**: the entity store generator emits
  nothing (`ui/store.rs` early-return); `api_client.tera` loses the
  public-key import/fallback (the shell plane's `apiClient.baseUrl` keeps
  it alive, session-auth only); `env_ts.tera` drops the `PUBLIC_API_KEY`
  `defineEnvVars` entry; the ui scaffold's `vite_config.tera` opts into
  `experimental.remoteFunctions` + `compilerOptions.experimental.async`.
- **Webhook settings pages migrate likewise** (one template per
  page, plus per-route loads/remotes): endpoints list/delete, detail
  (endpoint + subscriptions + deliveries via one `getEndpointData` query),
  `toggleActive`, **`rotateSecret`**, `deleteSubscription`, form
  create/update — all server-side.
- **`entity_codegen_gate`** (ignored, nightly lane): regenerates the
  review fixture in place (the regen is SHARED with `review_api_suite` by
  path inclusion — `review_api_suite_regen.rs`; it now threads the plan's
  codegen flags into ProjectConfig), installs the `codegraph init`-vendored
  UI packages as `file:` deps (`@app/*`, issue #18 — formerly hand-written
  `@crewbase/*` stubs) and stubs the remaining consumer surface
  (`@community-os/ui`, `src/lib/api/index.ts`,
  the `#lib/components/ui/*` barrels from the actual member surface,
  `cookie@^1` override, gate tsconfig), sweeps the retired stores, then
  **vite build** + **svelte-check** — asserting ZERO diagnostics on
  GENERATED paths (consumer-authored fixture files — `ui/forms/*` — are
  reported, not asserted). Its first runs caught and fixed: a `{% raw %}`
  balance bug in `detail_page.tera` (structured-wrapper branch — literal
  Tera syntax shipped in every such page, never compiled anywhere),
  `shell.rs`/`descriptor.rs` emitting pre-`(app)` routes (kit-3 conflicts)
  and the kit-3 `cookie@0.7`-vs-`parseCookie` hoist conflict (fixed by a
  `cookie@^1` npm override in the scaffold).
- **The entity e2e lane (issue #575)**: the emitted `playwright.config.ts`
  carries an `auth` project matching `tests/e2e/auth.test.ts` — the file
  sits at the `e2e/` ROOT, which the `e2e` project's negative lookahead
  explicitly excludes, so the suite matched NO project and never ran in
  the repo's own lane. The probe is a REAL route now (context-threaded:
  the first entity's collection via `auth_probe_path` on
  `UiScaffoldContext`) — axum layers run only for MATCHED requests, so
  the old synthetic `__auth_probe__` path 404'd under the fallback
  without the middleware ever seeing it (the premise had never been
  tested). The gate's `entity_specs_run_green` (ignored, nightly) holds
  two legs: the **coverage invariant** — every emitted `tests/**`
  `.test.ts`/`.spec.ts` file matches ≥1 project, evaluated by running the
  EMITTED config's own `testMatch` regex sources over `tests/`-relative
  paths (NOT playwright's `--list`, which matches against the absolute
  checkout path and is checkout-dependent — a repo cloned into a
  directory containing an `e2e/` segment leaks into the `e2e` project's
  lookahead and makes orphans match); and the **live sessionless slice**
  — the `auth` project over a booted API (`GateDb` migrations + key +
  axum) serving a `vite preview` of the built tree (the emitted config
  has no webServer block; the gate owns the process and points
  `PUBLIC_SVELTEKIT_URL` at it; the json reporter rides
  `PLAYWRIGHT_JSON_OUTPUT_NAME` via `--reporter=json` since the emitted
  config carries no reporter). The preview bind is PINNED to
  `127.0.0.1` (`--host 127.0.0.1`, issue #740: bare `vite preview` binds
  `localhost`, and a runner resolving that to `::1` first leaves an
  IPv6-only listener the IPv4 readiness probe can never reach) and the
  readiness probe's own `curl` stderr rides the "not ready within 60s"
  error, so a refused connection reads differently from a hang — which is
  why the probe is `curl -sSf` and not `-sf`: `-s` alone suppresses curl's
  error text too, leaving the splice empty for every failure mode. The
  UI-driven families (`generated/**`,
  `webhooks`, journeys) need the Supabase persona stack (GoTrue + BaseJump
  orgs in the global-setup) and stay the consumer `testkit e2e` lane's
  job — their file paths are still held to the coverage invariant.
- Gates: `cargo test -p codegraph --test entity_remote_functions_tests`
  (6, node-free) + `cargo test -p codegraph --test entity_codegen_gate --
  --ignored` (node; the nightly lane, wired as
  `.github/workflows/entity-gate.yml` — issue #634; the gate self-serializes
  under the review-fixture lock, so no `--test-threads` flag — #694) + the updated
  `ifml_remote_functions_tests`/`ux_rules_tests`/`server_contract_tests`
  pins. Byte-identity: flag-off templates byte-untouched (variant
  selection in Rust); the ux canaries + `policy_rls` full-tree snapshot
  re-blessed for the default-profile flag-ON diff (enumerated: every
  `+page.server.ts`/`+page.svelte`, new `data.remote.ts` per route, stores
  deleted, `api/client.ts`+`env.ts` key loss, vite experimental options)
  + the review fixture regenerated (incl. the S1-era shell `descriptor.ts`
  moves).

#### The #634 kit sweep: entity plane parity + a gate that can fail

The ws6 fixes lived on the IFML plane (kit 2.x); the entity plane targets
kit `3.0.0-next.24` and kept its own shapes — the same failure class, and
worse: the gate that was meant to catch it **could not fail**.

- **The gate was vacuous.** svelte-check prints `path:line:col` on the line
  BEFORE `Error:`; the old filter looked for lines CONTAINING `Error:` and
  matched them against a path prefix — always empty. The check's exit
  status was discarded (`let _ = check_ok;`), `src/lib/forms/**` was not in
  the asserted set, and no workflow ran it. Repaired: path-attributed
  diagnostics parsed into (path, line, column, severity), the parsed error
  count RECONCILED against svelte-check's own summary + exit status (shape
  drift is a hard failure, never a silent zero), attribution is fail-CLOSED
  (everything under `ui/src` unless listed consumer/gate-owned), consumer
  diagnostics are printed + written to
  `target/entity-gate/consumer-diagnostics.txt`, and a shrink-only
  `KNOWN_DEFECTS` ledger makes pre-existing debt enumerable (an entry
  matching nothing FAILS, so the ledger cannot rot). Nightly workflow
  `.github/workflows/entity-gate.yml` (04:00 UTC, supabase postgres,
  chromium; both tests regenerate the same fixture and take its cross-process
  lock — #694). **Unfixed tree: 190 generated-path errors** it had been hiding;
  **after the sweep: 1 documented** (gap G1 below).
- **The parser reads svelte-check's MACHINE format (issue #728).** The
  #634 parser still stripped the human shape (`path:line:col`,
  `Error:`/`Warn:`, the `svelte-check found N errors …` summary) — and CI
  colourises all of it, so every `strip_prefix` missed: the attribution set
  came back empty, the summary `None`, and the gate died on its own
  reconciliation check while reporting the summary was missing (it had been
  printed as `\x1b[31msvelte-check found 10 errors and 254 warnings …`),
  masking ten real diagnostics. `NodeProject::run_check_machine` now runs
  `--output machine-verbose` (ndjson, no colour) and
  `parse_svelte_check_machine` consumes it: `START "<workspace>"`
  (diagnostic filenames are workspace-RELATIVE and are resolved against it
  before `ui_relative`/`consumer_owned` — skipping that silently degrades
  attribution to "everything is consumer-owned"), `{"type":"ERROR"|
  "WARNING","filename"|"fn",start,end,message,code,source}` ndjson records
  (positions are LSP-zero-based; emitted one-based like the human print),
  `COMPLETED <n> FILES <n> ERRORS <n> WARNINGS <n> FILES_WITH_PROBLEMS`
  (counts read BY LABEL, never by index), and `FAILURE "<message>"`. A
  `FAILURE` record, a missing `COMPLETED`, an unrecognised record type, a
  truncated record, and a diagnostic with no resolvable filename are each a
  HARD parser error — the silent-zero class must not come back. Because
  attribution is a lexical `strip_prefix(ui_dir())` while `START` is the
  svelte-check process CWD (physical) and `ui_dir()` is
  `CARGO_MANIFEST_DIR`-derived (logical), the gate also canonicalizes both
  and HARD-errors when the workspace does not contain the ui dir — a
  symlinked checkout would otherwise bucket every diagnostic as
  consumer-owned while the counts still reconciled (fail-open, the same
  blindness one level out). `run_check` stays the human entry point (the
  IFML gate's two call sites are exit-status-only; its T1 still carries a
  legacy `contains("Error:")` count, marked `TODO(#728)` as dead weight —
  the `panic!` on exit status precedes it). Pins (node-free, PR CI):
  `machine_report_attributes_each_record_to_the_start_workspace`,
  `reconciliation_fires_when_the_records_disagree_with_the_completed_summary`,
  `parser_refuses_{a_failure_record_and_names_its_message,
  a_report_without_a_completed_record, a_truncated_record_line,
  an_unrecognised_record_type, a_diagnostic_without_a_filename,
  a_diagnostic_that_precedes_the_start_record}`,
  `parser_accepts_the_filename_and_the_legacy_fn_key`,
  `completed_counts_are_read_by_label_not_by_position`,
  `zero_diagnostic_report_parses_as_empty`,
  `workspace_guard_{requires_the_start_root_to_contain_the_ui_dir,
  reads_the_start_record_it_checks}`, and the pre-existing
  `generated_paths_are_fail_closed_and_consumer_paths_are_recorded`.
- **Class 1 (`imported-but-unemitted export`)**: `list_page.tera` imported
  `deleteItem` whenever ux was on; the module emits it only for
  `ux_delete && has_delete` — an entity with list/read/update and no delete
  imported a non-existent export (Rollup `MISSING_EXPORT`). Import gates
  now follow the emission rule; `invalidateAll`/`AlertDialog`/`DropdownMenu`
  follow their real use sites, and the remote detail page gates `AlertDialog`
  on `has_delete`.
- **Class 2 (`kit 3 arity`) — wider than `query.live`**: `query.live`
  needs the `'unchecked'` first argument for an input-taking stream; a
  ZERO-arg query must be `query(fn)` (the `'unchecked'` overload's callable
  requires an argument → `getEndpoints()` was a TS2554); and a remote
  command/query takes exactly ONE input, so `toggleActive(id, on)`,
  `deleteSubscription(a, b)`, `updateEndpoint(id, body)` and
  `delete{X}Child(childId, parentId)` were "No overload matches this call"
  — all take one object now (`updateEndpoint` strips `id` from the JSON
  body: the update DTO is `deny_unknown_fields`).
- **Class 3 (refresh target)**: the detail module's `transitionItem`
  refreshes `getItem`; it is now emitted whenever something refreshes it
  (`has_read || has_workflow`).
- **Class 4 (undeclared prop)**: the webhook form read `data` with NO
  `$props()` (runes-mode contract break + runtime `ReferenceError`); it
  declares `Props { data?: { endpoint?: WebhookEndpoint } }`.
- **Class 5 (error OBJECT)**: all six fail legs read `body?.error ?? …`
  while the API body is `{ error: { code, message, details? } }` →
  `[object Object]` in toasts; they read `error?.message`.
- **Class 6 (built-but-never-registered)**: two instances. (a)
  `lib/forms/form.ts` is emitted IF-ABSENT (consumer extension point), so a
  pre-#601 tree keeps a creator without `ResetButton` and
  `<form.ResetButton>` resolves to undefined — the generated form now
  renders the reset affordance INLINE against its own form instance (same
  markup/testid); the registration stays for consumer code. (b)
  a remote component template existed but `page.rs` ALWAYS
  emitted the non-remote component while the remote page passes
  `onDelete` — every remote details page with child sections was a type
  error; selected under the flag now.
- **Gate-surfaced, fixed here** (enumeration in the PR /
  `docs/tdd/entity-kit-sweep.tdd.md`): `required=false` / `hasChildren=false`
  / `openEnd=false` / `isArray=false` were STRING attributes in Svelte
  markup (every boolean form prop truthy → every field required);
  TanStack structured fields wired `onvaluechange` while
  `StructuredWrapperField` declares `onchange`; details pages called
  `fmt.format{SchemaTitle}(…)` while `format.ts` exported the
  scoped-name spelling (+ a doubled `…ResponseResponse` type import) — the
  formatter identity is now the SCHEMA TITLE on both sides; `$app/environment`
  → `$app/env` (kit 3); `Reroute` from `@sveltejs/kit/hooks` and
  `resolve({ …event, request })` (kit 3 makes `request` readonly);
  `m.common_actions()`/`m.common_open()` are always inventoried (the
  child-section menu used them under `has_ux_rules = false`); the
  array-of-VO cast names no unimported scoped type.
- **Gate fidelity (fixed, not skipped)**: the `@crewbase/*` stubs typed
  components as plain functions (55+5 false diagnostics), and
  `stub_api_types` scanned only `src/` with one specifier (20 unresolved
  request-DTO imports in the emitted Playwright suites).
- Gates: `cargo test -p codegraph --test entity_remote_functions_tests`
  (6 — incl. the structural **parity pin**: every emitted
  `./data.remote` named import must be a sibling-module export AND every
  `.refresh()` target must be a module export) + `cargo test -p codegraph
  --test entity_codegen_gate` (14 node-free pins: the machine-format
  parser + reconciliation cases, the `START`/ui-dir containment guard,
  and the pre-existing `generated_paths_are_fail_closed_…` attribution
  pin) +
  `-- --ignored` (nightly, both lane tests; self-serialized by the fixture
  lock — #694) +
  `entity_form_tests` (3) + `cargo test -p codegraph-generate --lib -- ui::remote ui::page`.
- Deferred / gaps (`docs/tdd/entity-kit-sweep.tdd.md`): G1 (CLOSED by the
  SvelteKit 3 GA move — the shared helper now reads the server's runtime env
  on both planes and the gate's `KNOWN_DEFECTS` ledger is empty; the text
  below is the historical record)
  `$env/dynamic/private` in the SHARED `server_api.rs` helper (kit 3 moved
  it to `$app/env/private`; the IFML plane is still kit 2 — a
  version-aware emit is a two-plane decision), G2 the review fixture's ux
  plane is OFF although the default profile sets `ux_rules = true` (the
  regen recipe does not thread the ux plan), G3 the flag-off twin defects
  in `detail_page.tera`/`child_section_component.tera` (fixing them
  changes flag-off bytes → own blessed diff).

### TanStack Form layer + zod validation lowering (issue #580, S3 of #574)

The form layer itself — the last hand-rolled UI surface — is replaced by
TanStack Form (`@tanstack/svelte-form`) with zod consumed directly as a
Standard Schema. Two flags (default/fullstack ON, init scaffold ON;
absent = byte-identical, variant selection in Rust):

- **`entity_form`** (entity plane): `{Entity}Form.svelte` renders
  `<form.AppField>`s (one per control kind from `classify_input_type`) with a
  zod schema lowered in RUST (`ui/form.rs::tanstack_form_plan` over the
  shared `forms::` IR) from DTO required/optionality + #261 min/max bounds +
  codelist `z.enum([...])`; `form.Subscribe` drives the submit button
  (`canSubmit`/`isSubmitting` — no hand-rolled `$state` machines); junction
  `refers T[]` features render `mode="array"` `pushValue`/`removeValue` rows
  (the capability upgrade — generated forms could not edit them at all
  before). Page wrappers wire `onsubmit` to the #579 `createItem`/`updateItem`
  and map the API's 422 `VALIDATION_ERROR` `details: [{field,message}]` onto
  the matching fields (`ui/remote.rs` flag-gated `fieldErrors` fail legs —
  the UI finally consumes per-field server errors).
- **`ifml_tanstack_forms`** (IFML plane): `page.tera` with the `_tanstack_submit.tera` / `_tanstack_form.tera` includes, over
  whatever transport the #573 flag selects (remote command or client fetch);
  `ifml/zod_glue.rs` lowers the DSL `validations` Expression subset
  (`len(x)`/numeric comparisons/`minItems`/`maxItems` — unsupported forms
  SKIP, never emit invalid zod) with positionally-paired `messages` →
  `.message`; schema-backed entities win required/optionality from the graph
  (`ux_props_for_entity`). The `data-validate-message` POM contract is
  RETAINED (populated from field error state); the validation spec family
  asserts per-field message visibility.
- **Shared**: `codegraph-generate/src/forms/` owns the zod SHAPE
  (`ZodObject/ZodField/ZodKind/ZodCheck`), `ts_string_literal` (the #560
  lesson — all prose reaching emitted TS), the npm version pins
  (`@tanstack/svelte-form ^1.33.5`, `zod ^4.6.7` — Emitted-contract majors:
  changes ship with fixture regen + enumerated diff), and `forms::library`
  — BOTH planes' `$lib/forms` scaffold sources colocated in one module
  (the "cannot drift" contract made physical; the invariant test pins the
  shared createFormCreator surface). The entity actions row renders the
  REGISTERED `<form.ResetButton>` library component (`{module}-reset-btn`
  testid, `common_reset` i18n key) inside the `AppForm` wrapper.
  Datetime fields keep native validity +
  server 422 (zod's `z.iso.datetime()` rejects `datetime-local` values);
  untyped fallback forms stay hand-rolled under the IFML flag.
- Gates: `cargo test -p codegraph --test entity_form_tests` (3) +
  `--test ifml_tanstack_forms_tests` (5) + `--test forms_byte_identity_tests`
  (4 — the #580 canaries, `FORMS_BLESS=1` rebless) all node-free; the
  flag-ON trees compile via `entity_codegen_gate` (its first flag-ON run
  caught an unclosed `{#if}` and a `values=[...]`-without-`={}` in the
  template — the gate is the arbiter) and the IFML gate (fixture carries
  the flag; validation category asserts the message visibility).
  Byte-identity: the ux entity canary re-blessed for the scaffold-seeding
  diff (enumerated: form components → TanStack variants, wrappers,
  `data.remote.ts` fieldErrors legs, `ui/src/lib/forms/`, package.json pins);
  flag-off templates byte-untouched.

### IFML app skeleton (`ifml-skeleton` generator)

`IfmlSkeletonGenerator` (Global, `ifml_skeleton`/`ifml_skeleton_{fw}` capabilities;
runs first via `GlobalGenerator::sequential_first()` so the e2e generator's
if-absent stubs never clobber it) emits a buildable SvelteKit app skeleton
never-overwrite: `package.json` (svelte ^5.56, kit, vite, adapter-auto,
svelte-check, typescript, @playwright/test; dev/build/preview/check/test:e2e
scripts), `vite.config.ts` (`sveltekit()` + `/api` proxy → `API_ORIGIN`
env (issue #574 S1), default `http://127.0.0.1:3000`; under SvelteKit 3 the
vite plugin also carries the adapter, preprocess and the `$lib` compat alias —
kit 3 rejects a `svelte.config.js`, so none is emitted),
`tsconfig.json`,
`src/app.html`, `src/app.d.ts`. Svelte-only; other frameworks keep the
e2e-generator stubs. Forms branch at runtime: id-param views emit
`const isEdit = !!viewParams[<param>]` → POST collection (create) vs PUT item
(update); details fallback reads `data.item.<field>`.

### IFML validation gate (full-stack)

`crates/codegraph/tests/ifml_codegen_gate.rs` — TDD acceptance gate that runs the
FULL pipeline over the kitchen-sink fixture (`tests/fixtures/ifml_gate/`: shadcn
pack, modal view, requires/roles + pherolang `policy.actor`, workflow, codelists)
into `target/ifml-gate/` and asserts the generated app works against a real
backend: T0 migrations apply + axum boots (`/health`), T1 `svelte-check` zero
errors, T2 `vite build`, T3 Playwright specs pass (render/click-through/
validation/CRUD round-trip/create-POST-persists/details values/persona
allow+deny/workflow/ux — every category driving the app through the POM
page classes, zero raw testids in spec bodies) against the API through a
vite `/api` proxy, T4 view-removal + regen stays green (including the
stale-POM pin: the removed view's `tests/pages/{view}-page.ts` must be
swept). Reusable harness lives in `tests/test_framework/`
(`NodeProject`, `postgres.rs` GateDb, `axum_server.rs`, `playwright.rs`,
`extras.rs` — ui stubs + gate playwright config + key-injecting proxy; the
SvelteKit skeleton itself is generator-provided). Run:

```bash
cargo test -p codegraph --test ifml_codegen_gate -- --ignored --nocapture
```

Requires node 22 + chromium (auto-installed) + Postgres (`DATABASE_URL`, default
`postgres://postgres:postgres@localhost:5432/postgres`; a `postgres:16` docker
container on 127.0.0.1:15432 is bootstrapped as fallback). Unique DB per run,
dropped on finish; warm run ~110s. Runs locally and on the nightly
`.github/workflows/ifml-gate.yml` (workflow_dispatch + 03:00 UTC cron, postgres:16
service, gate logs artifact on failure) — PR CI stays node-free.

### IFML doctor gate (issue #468 phase 1)

`--ifml-files` rides `codegraph doctor` (`check_ifml_files` in
`crates/codegraph/src/init/doctor/design_files.rs`): each file goes through the
front door (`ifml_compile::compile_and_check_ifml` — issue #591), the
SAME gather → compile → check path the ingest uses, so doctor and ingest
cannot drift. Parse and compile errors are hard failures, and so is every
checker diagnostic (E0104–E0108 — undeclared action/navigate/refresh
targets, `requires:`/`roles:` names no resolvable policy declares); the
PASS line reports the manifest counts (routes/controls/edges/commands).
`import "….actor"` statements resolve read-only through
`resolve_actor_policy`. The asymmetry is the point — the run path
warns-and-continues past an unresolvable policy import (the view guards
would silently lose their policy), so doctor makes that a hard failure
instead. `.mox` imports on `.ifml` files are checked for existence but are
not policy business.

### The IFML checker gate (issue #591)

The pherolang upgrade (#117 workspace-level resolution + #118 the
declaration-backed control/route manifest) moved the reference proof
upstream, and codegraph now ENFORCES it:

- **Front door** (`crates/codegraph/src/ifml_compile.rs::
  compile_and_check_ifml`): gather the import closure through
  `phero_driver::project::gather_ifml_project` (`.ifml` imports feed the
  resolver bundle; missing `.ifml` import = hard compile error),
  `phero_ifml::compile_ifml_str`, `phero_ifml::check_ifml_with_actors`
  (actors from the file's `.actor`/`.json` imports via
  `ifml_actor_import::resolve_actor_models` — per-import warn-and-continue,
  the run-path contract; an empty slice skips E0107/E0108), and
  `phero_ifml::manifest_ifml`. **The domain union (issue #636)**: the
  file's gathered `.mox` closure compiles through
  `phero_driver::project::compile_domain_union` (the pherolang CLI's own
  step) and feeds BOTH the checker and the manifest, so the E0100–E0103
  expression checks run beside E0104–E0109. A file with no `.mox` imports
  has no union and skips the expression pass (the CLI rule — the nightly
  gate's `app.ifml` binds JSON-schema entities and imports no `.mox`); a
  union that cannot be built is a NAMED `Error::IfmlModel` ("the domain
  union … cannot be built"), never a silent `None`. Upstream walks `if`
  guards, `filter:`/compound properties, table columns, event guards and
  bindings, module overrides and commands — NOT form-field `validations:`.
  Gate: `cargo test -p codegraph --test ifml_expression_check_tests` (5:
  valid filter, unknown field names the token + an E010x code, broken
  union named, doctor + run-path parity).
- **Run path** (driver Pass ifml): a compile or checker diagnostic is a
  HARD error (`Error::IfmlModel` — the EvtModel precedent; a broken flow
  never half-ingests). Pass ifml prints the manifest counts after the
  ingest stats. Crewbase-style models (invocations without declarations,
  `requires:` naming nothing) now fail with the exact token named — the
  fix, not a regression (codegraph#559).
- **Declaration-backed actions** (`ingest/ifml_ingest.rs`): ActionNodes
  are ingested ONLY from `model.actions` (moved BEFORE pass 2 so
  TriggersAction edges resolve — Grafeo no-ops edge INSERTs on missing
  targets), and `handle_event`'s invocation arm LINKS the edge instead of
  synthesizing a node; an undeclared invocation reaching the walker
  (direct test calls that bypass the gate) drops the edge with a warning.
  Pinned by `test_ifml_undeclared_action_invocation_is_dropped_not_synthesized`
  and `test_ifml_grafeo_round_trip_edges` (FULL_IFML now declares
  `UpdateCustomer`).
- **Consumed-surface**: the manifest rides `IfmlCompiled` (routes,
  EXPANDED controls — module `use` spliced inlined, proven edges, actions
  with resolved targets, commands) so the #559 service-op plane and any
  route-generation consumer can trust every edge without re-deriving
  resolution. Deferrals: generator-side consumption of
  `manifest.controls`/`edges` (the #559 fix), CLI-from-`commands`, LSP
  diagnostics through `compile_ifml_lenient`.

### #468 quality pass — integrated UI, structural gates, hydration guards

Residue-of-the-pass notes that postdate the sections above:

- **Integrated route-tree mode (W1b)**: when the SAME plan builds the
  entity ui app (`ui_scaffold` or `ui_page`) AND `ifml_route_svelte`,
  the IFML artifacts land INSIDE the entity tree — view pages under
  `ui/src/routes/(views)/{view}/+page.svelte`, e2e specs/journeys/
  bootstrap under `ui/tests/ifml/` (support under `ui/tests/ifml/support`)
  so one app and one Playwright run cover entity CRUD and the modeled
  views (`ifml_integrated` in `crates/codegraph-generate/src/registry.rs`).
  `(views)` is a SvelteKit route GROUP — filesystem organization only,
  never in URLs — chosen as a sibling of the entity `(app)`/`(auth)`
  groups so the entity auth-guard layout does not wrap the views; views
  gate themselves via their own `+page.ts` guards. Standalone plans
  (ifml-only profiles, plan-less runs, non-svelte frameworks) keep the
  disjoint `{fw}/` tree. Navigation map, POM routes, and the denial
  target are unaffected by the group (`ifml/output_paths.rs`).
- **Hydration layouts (W1b follow-up)**: integrated mode emits
  `(views)/+layout.server.ts` + `(views)/+layout.ts`
  (`ifml/route_generator/hydration.rs`). The server layout derives role
  tokens from the session's BaseJump account and returns them as `roles`
  (NO redirect — persona test contexts seed `__USER_ROLES__` via init
  scripts and must reach guarded pages); the universal layout publishes
  non-null roles onto `globalThis.__USER_ROLES__` before the child
  `+page.ts` guards run (SvelteKit resolves parent loads first, on
  hydration AND client navigations). BaseJump mapping convention:
  `'owner'` → the actor whose snake_case name is `owner` (else FIRST
  actor in sorted order); `'member'` → `member` (else LAST). No policy ⇒
  `roles: null`.
  **The sessionless defer (issue #598)**: the `+page.ts` guards decide
  during SSR only when the role set is KNOWN — `parentData.roles !== null`
  (a session resolved it) or the client is evaluating; a sessionless SSR
  pass (`rolesKnown` false) DEFERS — redirecting there denied every
  persona (allowed included, 88 crewbase gating specs) because persona
  init scripts seed the CLIENT-only surface. The client re-evaluates
  post-hydration (universal loads re-run), where the seeded
  `__USER_ROLES__`/`__USER_CAPABILITIES__` decide allow vs the denial
  redirect (`expectDenied`'s `waitForURL` keeps passing); the #572
  fetch-denial catch still denies on real 401/403s during SSR. The
  `requires` leg defers with the roles (`can()` derives from the same
  surface; requires-only views now read `parent()` too). Known
  limitation (pre-existing, deferred): a REAL logged-in user on a
  requires-ONLY view still denies during SSR — `can()` reads the
  client-only role surface, not `parentData.roles`.
- **`structural_gates` (W3)**: post-generation structural gate
  (`quality_gates.rs`, run from `pipeline.rs`) — scans the emitted tree
  and HARD-FAILS on retired vocabulary (`confirm-confirm` double-confirm;
  `${this.module}-` POM compositions when `testid_module` is on) and
  verifies `ui/src/lib/testids.js` exists when `testid_module` is on.
  Profile features under `[features]` in profiles.toml, default OFF =
  zero behavior (byte-identity discipline).
- **`testid_module` (W3)**: ONE testid vocabulary — POM locators resolve
  through `ui/src/lib/testids.js` instead of `${this.module}-…`
  compositions (`ui/testids.rs`, `ui/testids_gen.rs`).
- **Identity-PK dep payloads (#479)**: entities whose PRIMARY KEY is a
  required create-body member (e.g. `Worker.worker_id` — no serde
  default) 422'd whenever the e2e generator dep-created them, because
  `build_test_data_json` skipped every `*_id` field. Identity and
  plain-UUID `_id` columns now carry the same runtime UUID literal the
  JS testData path emits; true refs still dep-create, non-UUID `_id`
  columns keep the omission (`ui/e2e_test/fixtures.rs`, unit-testable
  via the pub fixtures export).

## Modeled CLI commands (epic #578)

IFML `command` declarations become generated CLI subcommands wired to the
generated REST API. The input is the ingested `IfmlManifest` (read through
`codegraph_generate::ifml::manifest::read_manifest`, v2 and v3); no
per-command graph nodes exist. Design: `docs/tdd/578-cli-from-ifml-commands.tdd.md`.

- **Plan and resolution (#992, landed)**: `codegraph-generate/src/cli/modeled/`.
  - `CliCommandPlan::from_manifest` rebuilds the tree from `commands[].path`
    (manifest order) and attaches each command's one `on run` edge
    (`Command { path }`, custom trigger `run`, kind `action`).
  - `ApiCatalog::from_graph` gathers the routes the server mounts: service
    ops via `ddd::service_ops::routes_for_entity` (address and method follow
    `templates/api/router.tera`: collection `POST …/actions/{op}` for
    create-shaped, collection projection and checked-SQL `QUERY` reads; item
    `…/{id}/actions/{op}` otherwise, `QUERY` for evaluations), mox ops
    (`POST …/{id}/op/{op}`), HTTP functions (`POST /api/{v}/{domain}/{fn}`).
    The base path is `ifml::api_paths::resolve_entity_api`. A nested
    (child-role) entity's ops, and aggregate child ops, are parent-mounted
    and refused. The issue's "reads are GET" row does not apply: every
    service-op route is `POST` (or `QUERY`) in the router.
  - `resolve_command_endpoint` binds an action to the ONE entity operation
    whose name equals the action's, ignoring case (pherolang
    `service_operations_named`). The record id comes from an explicit `id:`
    binding or the single argument typed as the entity; body fields from
    explicit bindings, then same-named arguments/options/prompts. A command
    input that feeds nothing is refused, except a `confirm` prompt (a gate,
    not data). A 501 seam still resolves and carries its reason.
  - Every failure is a `CommandRejection` (exhaustive `RejectionReason`)
    naming the command path, action, entity and the operations tried;
    `resolve_plan` collects them all, plus `check_collisions` (root names vs
    `login logout whoami profile keys config version completions` and the
    domain subcommands, compared in kebab case).
  - `CliValueType` maps `type_ref`: builtins, domain enums (`ValueEnum`,
    exact then `+type_suffix`), entities (`Uuid`), prompt kinds.
  - Gates: `cargo test -p codegraph-generate --lib -- cli::modeled` (32,
    over pherolang's own `examples/artifacts/cli.manifest.json`, every
    rejection message pinned verbatim) + `cargo test -p codegraph --test
    cli_command_catalog_tests` (the catalog over the ingested payroll
    service-ops fixture).
- **Identity + API-key routes (#993, landed)**: the generated monolith
  serves `GET /api/{v}/auth/whoami`, `GET`/`POST /api/{v}/api-keys` and
  `DELETE /api/{v}/api-keys/{id}` (`templates/api/auth_routes.tera`, merged
  into the authenticated `/api/{v}` stack).
  - **Flag.** `auth_api_routes` under `[features]`, default ON. It applies
    to a Postgres monolith
    (`ProjectConfig::auth_api_routes_enabled`), and to the workers gateway
    (issue #1094, below).
  - **SQL.** `migrations/0011_api_keys_admin.sql`
    (`db/api_key_admin_migration.tera`; 0002 itself is an applied file).
    `list_api_keys()`, `revoke_api_key(id)` and `mint_api_key(name, scopes,
    expires_at)` are `SECURITY DEFINER`, scoped by `get_current_org_id()`,
    and EXECUTE is granted to `app_user` only.
  - **Subset rule (SQL).** An API-key session mints only scopes its own
    scopes cover (the `enforce_api_key_scope` reading: `*` parts, `write`
    covers `create`/`update`) and no key that outlives it. Otherwise P0403
    `INSUFFICIENT_SCOPE`, answered 403.
  - **Route gate (handler).** A JWT role at or above `admin` in `[rbac]
    roles_hierarchy` (the top role when there is no `admin`). An API key
    needs `*`, `platform.api_keys.*` or `platform.api_keys.<read|create|delete>`.
  - **Responses.** `whoami` reports `auth_mode`, org, user, role and the
    authenticating key (id, name, prefix, scopes, expiry). The list never
    carries the hash, and the plaintext is returned once, by the mint.
  - **Gates.** `cargo test -p codegraph --test auth_api_routes_tests`
    (emission, the opt-out, the #551 compile pin with an OpenAPI probe),
    `hurl_contract_tests` (the `05_api_keys.hurl` contract: whoami, list,
    mint, a broader mint refused 403, revoke then 401), `cargo test -p
    codegraph-generate --lib -- api_key_admin_migration` (the fixture drift
    pin, re-bless `API_KEY_ADMIN_BLESS=1`), and `cargo test -p codegraph-ops
    --test authz_contract -- --ignored api_key_admin_functions_in_db` (live).
  - **Recorded.** Minting a `per_key` agent/human kind over REST.
- **The workers gateway serves them (issue #1094)**: `/auth/*` and
  `/api-keys` name no domain, so under the workers topology the gateway used
  to forward `/api/v1/auth/memberships` to a non-existent `AUTH` binding
  (404). The gateway now answers all five routes itself.
  - **Gate.** `ProjectConfig::workers_gateway_auth_routes_enabled` (the same
    flag, workers + cornucopia); `auth_api_routes_served` is
    either topology (the hurl contract reads it).
    `gateway_hosts_platform` (catalog OR auth routes) gates the gateway's
    platform surface: `PLATFORM_DB`, the cornucopia client, the shared
    worker auth middleware and the lean AppState (`gateway_platform` /
    `gateway_auth_routes` on the worker scaffold context).
  - **Files.** `workers/gateway/src/auth_routes.rs`
    (`scaffold/gateway_auth_routes.tera`: typed SQL over `TypedClient`, one
    session-bundle `set_config` round trip ending in `role = app_user`, its
    own SQLSTATE mapping — P0403/42501 → 403, 23505 → 409, class 22 and
    23503/23502/23514 → 422) and `src/openapi.rs`
    (`GatewayApiDoc`; see "OpenAPI on Workers" below). The worker scaffold emits
    `0011_api_keys_admin.sql` beside 0002/0016.
  - **No database, still a proxy.** Without `PLATFORM_DB`/`DATABASE_URL`
    (wasm) or `DATABASE_URL` (native) the gateway keeps forwarding and its
    own routes answer 503 `SERVICE_UNAVAILABLE` naming the setting
    (`app_state::unavailable_routes`); before, the catalog gateway failed
    every request (wasm) or refused to start (native). The ops workers
    suite now gives the gateway `DATABASE_URL` and `SUPABASE_JWT_SECRET`.
  - **Consumer note.** A regenerated workers gateway gains a `PLATFORM_DB`
    Hyperdrive binding (fill its id, or `localConnectionString` for
    `wrangler dev`); `auth_api_routes = false` restores the thin proxy.
  - **Gates.** `profile_smoke_tests :: workers_gateway_serves_the_auth_routes`
    (+ the both-flags-off `…keeps_gateway_clean` twin),
    `auth_api_routes_tests :: workers_gateway_serves_the_auth_routes` (the
    driver over `workers-cornucopia`: routes, 0011, `05_api_keys.hurl`),
    `workers_gateway_compile_tests -- --ignored` (native `cargo check`,
    warning-free, with and without extension points) and
    `worker_wasm_compile_tests -- --ignored` (the wasm32 gateway leg).
    The live hurl leg is `05_api_keys.hurl` in the workers suite.
- **OpenAPI on Workers (issue #1130)**: the gateway serves the whole API at
  `/api-docs/openapi.json` and one domain at `/api-docs/{domain}/openapi.json`,
  unauthenticated, as the monolith does.
  - **Where the parts come from.** Each worker crate carries its own document,
    `workers/{domain}/src/openapi.rs` (`api::openapi::worker_document`, built
    from the router's own `RouterContext`; native builds only). The dump crate
    `workers/openapi-dump` (package `{app}-openapi`) links every worker behind
    the gateway, merges the documents and writes `workers/gateway/openapi.json`,
    which the gateway embeds. `OpenApiGenerator` emits nothing on Workers, and
    `output::sweep_uncompiled_openapi` removes the root `src/api/openapi/` an
    older revision left.
  - **Build order.** Generation resets `openapi.json` to a placeholder, so a
    stale document is never served; until the dump runs the gateway answers 503
    naming the command. The gateway's `wrangler.toml` build command and
    `testkit workers` run it first. By hand: `cargo run -p {app}-openapi` in
    `workers/`, then build the gateway. The dump builds every worker natively
    and needs `CORNUCOPIA_DATABASE_URL`, like the workers' own builds.
  - **Merging** (`scaffold/openapi/merge.rs`, emitted verbatim). A schema or tag
    two sources define alike is listed once; one they define differently gets
    each domain's prefix (`LeaveNote`). A repeated `operationId` gets its
    domain's prefix, and one that is still repeated fails the dump. So does a
    prefixed schema or tag name that is already taken.
  - **Undeployed domains.** At request time the gateway drops the paths of the
    domains this deployment does not bind (`scaffold/openapi/select.rs`).
  - **`/cases`**: that worker is TypeScript, so `cases/openapi.rs` writes its
    document as JSON (`openapi-dump/cases.json`) and the dump merges it. Change a
    route or an answer in `cases/workflows/index*.tera` and change it there too.
    Every 202 of the worker goes through `accepted()`, which sends `Location`
    and `Retry-After`. The compiled runtime points at the case, the interpreted
    one at the command's outcome.
  - **Left out, and named in `info.description`**: the hand-written routes of a
    `custom_routes` domain. Also not listed: health and version probes, the webhook `/_dispatch` test pump, and
    the `/api/{v}/{domain}/webhook-*` aliases of `/api/{v}/webhooks/*`.
  - **A route is documented or a test fails.** `openapi_mounted_routes_tests`
    compares each document with the routes read out of the emitted routers, on
    both topologies. A new mounted handler goes into
    `api::openapi::unlisted_handlers`, which both topologies read (issue #1135).
    The monolith's webhook, identity and API-key routes belong to no domain, so
    only its combined document lists them. The `-- --ignored` leg (ops
    `ops-core` shard, `just ops-openapi-document`) builds the monolith and checks
    the JSON it serves.
  - **The document says what a handler sends and reads.** A response is
    documented with its envelope: doc-only structs beside the handlers
    (`api/handler/envelopes.tera`: `{E}Envelope`, `{E}ListEnvelope`; shared ones
    in `api/meta`). They are concrete because utoipa inlines a generic's `T`. A
    service operation's summary, body and responses come from
    `service_ops::operation_doc`, an exhaustive match over `ExecutionKind`: a new
    lowering does not compile until it is documented. A pure 501 seam lists no
    200. Generator notes go in `//` comments, never in `///`.
  - **Errors.** `api/openapi_errors.tera` gives every 4xx and 5xx without a body
    the `ErrorResponse` schema and every operation a 401. The exceptions have
    their own body on the wire: the webhook API (`WebhookError`) and a modeled
    function's 501 (`FunctionNotImplemented`).
  - Gates: `test_framework/openapi_rules.rs` (`violations`: no empty schema, the
    shared error, no issue number, no `crate::` tag; exceptions are named with a
    reason) over both topologies' documents; `statement_count_runtime_tests`
    checks every answer of a running app against the document it serves
    (`Conformance`, both topologies); `worker_wasm_compile_tests` type-checks a
    TypeScript client generated from the document.
  - **One schema name, one shape.** utoipa silently keeps one of two schemas
    with the same name. A type whose shape differs between entities takes its
    own name (`#[schema(as = WorkflowApprovalStateResponse)]`), and the
    monolith's webhook types are `Webhook…` so an entity named `Subscription`
    keeps `SubscriptionResponse`.
  - **Every operation has a unique `operation_id`**:
    `{domain}_{module}_action_{op}` for service ops,
    `{domain}_{module}_workflow_{transition|approve|…}`, `…_machine`.
  - **A decision preview** (`ExecutionKind::Evaluate`) lists 422 and the plain
    text 400/413/415 its body extractor answers. Each override field has the type
    it is read as: the read model's parameter, or the decision input
    (`DecisionCall.input_types`). A body member without a type fails
    `openapi_rules` (issue #1138).
  - **A single read takes `ReadParams`** (`include`, `include_deleted`, only
    where they apply), never the list's `ListParams`. Unknown query parameters
    are ignored, so an old `?page=1` still answers 200.
  - **Ops suites** (`codegraph-ops/src/suites/openapi.rs`): `api`, `workers`
    and `smoke` check the document's contents (every domain, the smoke entity,
    unique ids) and call each listed path without credentials: one no router
    mounts fails.
  - Gates: `openapi_mounted_routes_tests`, `codegraph-generate --lib --
    scaffold::openapi`, `worker_wasm_compile_tests -- --ignored
    generated_worker_wasm_check_is_in_ci` (runs the dump, compares the JSON
    with the routers, and boots the gateway) and `workers_live_gate`.
- **Connect lifecycle (#994, landed)**: the generated CLI (`cli_scaffold`,
  `templates/cli/`) signs in like `gh`/`wrangler`.
  - **Profiles.** `config.toml` holds `{ current_profile, profiles: { name:
    { api_url, key_ref } } }`, written owner-only (0600). A pre-profile
    file (`api_url`/`api_token`) migrates on load into `default`, and its
    token moves to the credential store.
  - **Keys.** `credentials.tera` stores keys in the OS keychain (`keyring`
    4: Keychain, Credential Manager, Secret Service over pure-Rust zbus,
    service = app, account = profile). It falls back to an owner-only
    `credentials.toml` when the keychain refuses, or with
    `--insecure-storage` / `{APP}_NO_KEYRING`. Key material is held in
    `Zeroizing`.
  - **Precedence.** Key: `--api-key` / `{APP}_API_KEY` (hidden alias
    `--token` / `API_TOKEN`), then the stored key. URL: `--url` /
    `{APP}_API_URL` (legacy `API_URL`), then the profile, then
    `http://localhost:3000`. Profile: `--profile` / `{APP}_PROFILE`.
    `{APP}` is the app name in upper snake case
    (`cli::scaffold::env_prefix`).
  - **Commands** (`session.tera`).
    - `login` reads the key with hidden input on a TTY, else from stdin. It
      checks `sk_`, calls `GET /auth/whoami`, and stores the key only on a 200.
    - `logout`, `whoami`, and `profile list|use|show|remove`.
    - `keys list|create|revoke`. `create` prints the plaintext key alone on
      stdout.
    - `completions <shell>`, `#[command(version)]`, and the kept
      `config set-url|set-token|show`.
  - **Exit codes.** `client::ApiError` maps 401 → 3, 403 → 4, 404 → 5,
    other 4xx → 6, 5xx/network → 7, refused items of a bulk create → 8. Its
    text names each field of the API's `error.details`. Usage errors exit 2
    and anything else exits 1. They are listed in `--help`.
  - **Gates.** `cargo test -p codegraph --test cli_connect_lifecycle_tests
    -- --ignored` (the `ops-core` shard) builds the review fixture's CLI and
    drives it against a stub API: migration, login/whoami/logout, the
    malformed (2), revoked (3), forbidden (4) and missing (5) exits, keys and
    completions. Plus `cli_generator_tests` and the review-fixture drift pin.
- **Modeled commands (#995, landed)**: the `cli_commands` global generator
  (`cli/modeled/generator.rs` + `emit.rs`, in the default/cli/ci profiles and
  the init scaffold) emits `cli/src/modeled/{mod,<root>}.rs` from the
  resolved plan.
  - **Shape.** Every command node is a clap `Args` struct. A node with
    children also gets a `Subcommand` enum (optional when the node runs
    itself, with `args_conflicts_with_subcommands`). The tree is emitted in
    Rust because it nests to any depth; `modeled_mod.tera` holds the shared
    runtime.
  - **Inputs.** Arguments are typed positionals. Options are `--kebab` flags
    with their declared default. Prompts are flags too: when one is missing,
    a TTY asks (hidden input for `secret`), else the default applies, else
    exit 2 (`missing --x`). `--no-input` forces the non-interactive path. An
    unbound `confirm` prompt gates the call ("not confirmed (pass
    --confirm)", exit 2). Enum values are a `value_parser` list. Dates
    travel as strings.
  - **Run.** The call uses the resolved method (`POST` or `QUERY`) on the
    route, with `{id}` taken from the id source. The body holds the bound
    fields (literals rendered as JSON).
  - **Output.** `table`, `details` (key/value) or raw JSON per the declared
    `output:`. A non-table `--output` always prints JSON.
  - **Help.** `long_about` carries `Requires:` and `Only when:` (the guard),
    on the variant, since clap ignores it on an `Args` struct.
  - **Mounting.** `main.rs` mounts the roots
    (`CliScaffoldGenerator::with_modeled_commands`, set when the plan runs
    `cli_commands`) and adds `--no-input`. Without commands the CLI is
    byte-identical.
  - **Failure.** An unresolvable command fails generation once, listing
    every rejection. A dropped root or command set is swept
    (`sweep_unemitted_modules`; generated files only).
  - **Gates.** `cargo test -p codegraph --test cli_modeled_commands_tests`
    (mount and emission pins, the named rejection, the no-IFML twin, the
    sweep) and `-- --ignored` (the `ops-core` shard: builds the CLI, checks
    `--help` for the prompt flags and the guard, the `--no-input` and
    unconfirmed exits, and the exact request sent to a stub API).
- **Docs and completions (#735, landed)**: `cli_commands` also writes
  `cli/docs/{commands.md,help.txt,completions.bash,completions.zsh}`
  (`cli/modeled/docs.rs::render_docs`) from the same resolved plan, so they
  describe the generated binary (program = `app_name`; prompts are flags).
  - Deterministic: manifest order, no timestamps or paths, `\n` only, one
    trailing newline.
  - Completions offer declared words only: subcommand names and flags
    (`--x` and `--x=` for a value flag, `--x` for a confirm switch). The
    path walk skips the word after a value flag. zsh uses `cmd_path`, since
    `path` is tied to `$PATH`. They never enumerate values. `app
    completions <shell>` (clap) still completes the whole CLI.
  - The sweep removes the four files (they carry `Generated by codegraph`)
    once a model has no commands.
  - Gates: `cargo test -p codegraph-generate --lib -- cli::modeled::docs`
    (goldens under `cli/modeled/testdata/docs/`, re-bless
    `CLI_DOCS_BLESS=1`; `bash -n`/`zsh -n`, a missing shell skips loudly;
    the bash function driven for real), and `cli_modeled_commands_tests`
    (emission, sweep, and — ignored — every flag a completion offers is in
    the built binary's `--help`).
- **Entity commands (#1147–#1160)**: `cli/surface.rs` resolves what the CLI
  offers for one entity, and `command.rs`, `domain.rs` and `scaffold.rs` all
  read it. Never decide a menu entry, route or field anywhere else.
  - **Offered**: an entity the router mounts that has at least one operation.
    A nested record takes `--{parent}-id` and calls the nested route; that id
    also fills the reference in the `create` body.
  - **Input.** Flags come from `build_dto_context`. A field's type decides the
    JSON (`Field::parse` in `cli/util.tera`), never its text. `--set-json`
    takes `null` and nested values. A flag another flag already has becomes
    `--field-{name}`. Refusals exit 2 and send nothing. The record's own
    UUID business id (`business_id_property`) is optional: `create` makes one.
  - **Either id (#1161).** An entity command takes `id` or the business id.
    `lookup.tera` calls with the value as given and, on a 404 only, finds the
    record with `?filter[<business id>]=` and calls again. Never retry on
    another status, and keep modeled commands out: they run business operations.
  - **Output.** A table shows `data`; `json` keeps the envelope; `jsonl` is one
    record per line. List columns: `id`, then the first `.ifml` list over the
    entity, else the UI's list columns. Cells are measured in terminal columns.
    `_links` shows in the JSON formats only.
  - **JSON for scripts.** With a JSON `--output`, every command prints JSON on
    stdout (one without a result through `OutputFormat::done`) and a failure is
    JSON on stderr (`main.rs::error_json`). Never `println!` words in a command.
  - **Lists.** `--all` and `--limit` read pages of the `.ddd` search's `max`
    (else 100). `--sort` offers the API's allow-list, narrowed to the search's
    `sort { … }` (`cli/listing.tera`). A list or nested record is never
    sortable (`ColumnResolution::single_value`), in the API and the UI too.
  - **Help.** `SchemaNode::summary()`, else `Manage {plural}`
    (`codegraph_naming::plural`); a flag's is `SchemaNode::field_summary()`. Do
    not widen `sanitize_description` for this: descriptions are column comments
    in applied migrations.
  - **Settings.** `[profiles.<name>.cli]` takes `default_url` (default: port
    8787 on Workers, 3000 on the monolith) and `domains`. Commands of a domain
    left out are swept; its modeled commands are dropped with a warning.
  - **`/version`** of the gateway and workers carries `git_commit` and
    `build_time` from their `build.rs` (`scaffold/worker_build_rs.tera`).
  - An unused helper in the CLI is a dead-code warning: gate it on `CliUses`.
  - **Gates.** `cargo test -p codegraph --test cli_entity_commands_tests`, and
    `-- --ignored` (`ops-core`: the built CLI against a stub API).
- **Input help (#1157)**: `CliCommandNode.input_help`: the input's own
  `description:`, else the text of the record field it feeds.
- **testkit `cli` (#996, landed)**: `codegraph-ops/src/suites/cli.rs`
  drives the generated CLI in an isolated home (`{APP}_NO_KEYRING=1`, the
  CLI env variables removed): help/version, the connect lifecycle (login
  `--with-key-stdin`, whoami, profile list, a malformed key exits 2, keys
  create/list/revoke, the revoked key exits 3), CRUD on the stored key
  (`list --page-size`, a missing id exits 5, a partial `bulk-create` exits
  8), the JSON of every command it runs, every modeled command's
  `--help` plus the `--no-input` refusal (commands read back from
  `cli/docs/help.txt`), and logout (whoami then exits 3). Gate:
  `cli_modeled_commands_tests -- --ignored
  testkit_cli_suite_drives_the_connect_lifecycle` runs `run_cli` over the
  built CLI and a stateful stub API (ops-core shard); a stub that stops
  revoking fails it.

## Generated UI: split sessions, request-shaped forms, Tailwind (issue #1102)

Three faults a real first tenant hit (crewbase staging):

- **Split session cookie.** `@supabase/ssr` stores a session longer than
  3180 characters as `sb-<ref>-auth-token.0`, `.1`, …. The server hook
  (`ui/scaffold/hooks_server.tera`) reads the unsplit cookie or joins the
  chunks in order (`readSessionCookie`, the `combineChunks` rule) before
  decoding, so `locals.apiKey` is set either way. The e2e global setup
  (`global_setup.tera`) writes the storage-state cookie chunked exactly as
  the browser client would (`sessionCookieChunks`), and gives every ACME
  owner persona `LARGE_SESSION_METADATA` so its session is always split;
  `tests/e2e/session/split-session.test.ts` (`ui/test/split_session.test.tera`,
  the `e2e` project) asserts the chunks and loads the first root entity's
  list page as that owner (200, no `/login`). Recorded: under the remote
  plane a missing `locals.apiKey` can still fall back to the server's
  `API_KEY` env, which this test cannot tell apart.
- **Forms follow the request DTO.** `ddd::array_ref_carries_dto_field` is
  the ONE rule for a many-valued entity reference: a field of the DTOs only
  when its target resolves and carries no back-reference column (an inverse
  list such as `refers Worker[] workers opposite person` has none).
  `resolve_dto_fields` and `ui::common::collect_ui_fields` both ask it, so
  the hand-rolled and TanStack forms, the TS entity types and the e2e test
  data never render or send a key the request refuses (`deny_unknown_fields`
  → 422).
- **Tailwind is wired.** `vite_config.tera` loads `tailwindcss()`; the
  scaffold emits a root `src/routes/+layout.svelte`
  (`ui/scaffold/root_layout.tera`) that imports `../app.css` for the
  `(app)`, `(auth)` and `(views)` groups; `app.css` names
  `../node_modules/@<scope>/{ui,entities}` with `@source` (Tailwind skips
  `node_modules`). The nightly `fresh_init_ui_gate` fails when the built CSS
  lacks the theme (`--background:`), a generated-route utility (`.text-6xl`)
  or a UI-package utility (`lg:grid-cols-3`).
- Gates: `cargo test -p codegraph --test generated_ui_customer_faults_tests`
  (node-free: the form/request comparison over an `opposite` fixture for
  both form planes, the hook/setup/spec and Tailwind wiring pins) +
  `fresh_init_ui_gate -- --ignored` (the built CSS). The ux/forms canaries
  and the review fixture were re-blessed for exactly the six scaffold files
  (`app.css`, `hooks.server.ts`, `global-setup.ts`, `vite.config.ts`, the new
  root layout and split-session spec).

## Generated integration testing (#463)

Every generated app ships its integration tests: hurl API contracts +
a generated authn/authz suite (API), and IFML Playwright specs whose POM
carries real test-side auth (UI). Locked decisions: hurl only (the
cosmos-layout `playwright-ts` generator is retired), test-side IFML auth
(per-persona API keys via `public.create_api_key` — no login UI), in-app
Rust integration tests deferred.

### `hurl_contract` domain generator

`crates/codegraph-generate/src/api/hurl_contract.rs` +
`templates/hurl/{entity,auth,rls_isolation}.tera`; capability
`hurl_contract` ON in default/fullstack (+enterprise, + the init scaffold
template). Per-entity `20_{domain}_{entity}.hurl` — a CONSTANT prefix, never
positional (issue #899: a generation-order number shifted every later file
when an entity was added and silently re-targeted `[hurl].skip` entries;
each contract is self-contained, so lexical order is cosmetic; `20` stays
clear of the 10–17 band consumers' hand-authored files use) — for every
entity (codelists are seed tables, not contract surface — they get no
contract and can't anchor): LIST envelope, CREATE 201 + `data.id`
capture (required FK parents created first via preceding POSTs with their
own captures), GET field echo, zero-uuid 404, PUT roundtrip, DELETE 204 +
GET 404 — `{{api_key}}` everywhere, minimal required-field bodies
(codelist/inline-enum fields use the ref target's EnumValues via
`codelist_enum_name_from_ref`, keeping JSON and mox runs byte-identical).
Required FK parents include **value-object refs that resolve to an entity**
(the `RsvpType.event -> EventBaseType` shape): the column is the DTO's
`{name}_id`, the resolver falls back to the filename stem for path-style
JSON `$ref`s (ingestion stores the raw path), and the preamble POST targets
the PARENT's own domain when the reference crosses bounded contexts (#764 —
the child-domain URL 404s). A required `EntityReference`/VO→entity with no
resolvable entity target is omitted (the DTO cannot accept it).
Once per run (the domain owning the FIRST entity) the authn/authz suite:
`01_auth.hurl` (401s), `03_scope_denial_403.hurl` (read-only key write →
403 `INSUFFICIENT_SCOPE`), `04_cross_tenant_404.hurl`, and
`08_rls_isolation.hurl` — the ops stage-8 file, named in the manifest
`[hurl].skip`. The ops generator emits the `[hurl]` manifest section
exactly when the plan carries the generator (`with_hurl_contracts`);
org ids MUST stay aligned with `OpsHurl::default()`. The api suite warns
when a hurl dir yields zero runnable files. Hurl variables never appear
as Tera literals — URLs/headers/bodies/asserts are precomputed context.
Gates: `cargo test -p codegraph --test hurl_contract_tests` (byte-golden +
the `[hurl]` OpsManifest parse coupling, node-free);
`--test review_api_suite -- --ignored` is the live acceptance gate
(shape B: a Supabase-compatible base target, no stack spawn → suite-owned
migration band → `testkit api` → app_user pool mode + `boot-migrations: 0
applied` over `platform._migrations` + 403/404/RLS over real HTTP; the
fixture manifest carries `[hurl]`, and the xfail tolerance for the
500-mapping gap is GONE — any failure is hard).

### IFML test-side auth + journeys

Feature `ifml_e2e_auth` (default/fullstack ON, BuildPlan →
`ProjectConfig.codegen.ifml_e2e_auth`; presence-gated — flag off ⇒
byte-identical, inline `addInitScript` persona stubs stay). New
`crates/codegraph-generate/src/ifml/e2e_test/auth.rs`: `tests/e2e/auth.setup.ts`
(globalSetup provisioning one API key per human-actor persona, writing
`.auth/{persona}.json` with apiKey/roles/capabilities; view-`roles`
personas are the no-policy fallback), `tests/e2e/personas.ts`
(`test.use` storage-state + Bearer + the single
`__USER_ROLES__`/`__USER_CAPABILITIES__` seeding place),
`{view}.auth.spec.ts` (denial = redirect AND presentation, capability
control-gating), and `tests/journeys/*.journey.spec.ts` (workflow handoff
across personas via the POM transition map + shell-nav link clicks).
POM extensions: `{comp}DeleteViaMenu()`/`{comp}Cancel()` page-class
methods; the emitted `playwright.config.ts` carries `globalSetup` when
auth exists. **Fixture correctness (P1)**: journey/select/create/
round-trip/workflow fixtures now seed the required-FK closure — each
required entity-ref's parent is POSTed first (leaf-first, depth 4, cycle
broken at the repeated title) and its created id is wired into the child
body (`Fixture.deps`, `add_required_refs`); required structured-wrapper
fields synthesize a nested object from their required members. Detail/
edit auth specs are no longer omitted: the view's first schema-backed
component seeds a record and every auth test opens with that id. A
guarded id view with no seedable component is listed explicitly in the
generated `tests/ifml/omitted-specs.md` instead of silently disappearing.
Gate: `ifml_auth_setup_tests` + the in-crate
`required_refs_seed_the_parent_and_wire_the_fk` /
`detail_auth_specs_are_seeded_or_explicitly_omitted`. Driver note:
profile-driven `run` injects CLI
`--ifml-framework` targets when the profile declares none (the
`ifml_generate` fallback) — without it no IFML artifacts are emitted at
all. Nightly gate: `auth` + `journeys` T3 categories in
`ifml_codegen_gate.rs`. Gate: `cargo test -p codegraph --test
ifml_auth_setup_tests` (5 pins, node-free).

**The seeded auth-spec emission contract (#808)**: a guarded id route's
`beforeAll` seeding renders `request.post(apiUrl(...))` — it MUST also emit
the `../pages/support/api` import and the seeding persona's key
(`const seedKey = apiKeyFor({first permitted persona}); const seedHeaders =
…; headers: seedHeaders`), because an unauthenticated seed 401s (a
`seededId` of `undefined` 400s every seeded view) and a row created under
another identity/org is invisible to the persona under test. The
un-seeded auth surface carries neither (byte-identical). Pin:
`seeded_auth_specs_import_api_url_and_carry_seed_headers`
(`ifml_auth_setup_tests`). The `ifml_gate` fixture's
`GuardedRefundDetail` (requires + id param) exercises the same seeding
path live in the nightly auth category.

**The fresh row starts at `machine.initial` (issue #752)**: the hurl
contract's CREATE **and** PUT bodies seed a machine-bound codelist field
with the graph machine's declared initial
(`machines::machine_surface_for_entity`, the same resolver the action
planner uses), never the codelist's first declared value. Upstream
validates only `initial ∈ members`, so `values[0]` mis-seeded both the
create (a non-initial row) and the PUT (a `.ddd` machine field is not
DTO-excluded, so the CRUD roundtrip moved the row off the initial before
the action legs simulated from it — the consumer's 409-pinned/403-answered
class). Non-machine codelists keep `values[0]`/`values[1]`
byte-identically; no machine exists in any canaried tree, so nothing
re-blesses. Pins: the `api::hurl_contract::tests` KAT (an initial that is
NOT the first enum value seeds create/echo/update/update-echo) +
`hurl_contract_tests::machine_initial_seeds_the_create_body_not_the_first_enum_value`
(a real `.mox` + `.ddd` through `driver::run`). Own-record op-level `when`
guards are the recorded follow-up (the #663 three-verdict contract is the
pattern; a mis-verdicting planner is worse than an omitted leg). Full
record: `docs/tdd/752-hurl-fresh-row-machine-initial.tdd.md`.

**The emitted e2e surface describes the emitted app (issue #835, the #808
re-triage)**: the #808 header fix stuck (all 14 seeded consumer auth specs
carry `seedHeaders`), but the 14 tests stayed red for two other reasons,
both "the test asserts a shape the app does not have":

- **Seed bodies use the model field spelling.** `fixture_entries()` yields
  the `.ifml`/`.mox` names and the render-time helper applied CASING only,
  while the generated `Create/Update{Entity}Request` DTOs are
  `deny_unknown_fields` over **projected** Rust field names — a `…Code`
  codelist strips `_code` (`channelCode` → `channel`), a scalar `refers`
  appends `_id` (`vendor` → `vendor_id`), an array `refers` keeps the
  modeled name. One body carried `approval_status` *and*
  `approval_status_code`; a near-miss key 422'd and the spec then bound
  `seededId = "undefined"`. ONE projection now runs at the head of
  `with_required_entries` (every construction path funnels through it):
  `fixtures.rs::project_fixture_keys` matches the snake-cased entry against
  the schema property's `name`/`rust_field_name` and projects through
  `codegraph_core::types::resolve_field` — the DTO plane's own rule, never
  a second copy. Duplicates keep the first position and the later value
  wins (the required-entry value beats a DSL spelling).
- **`heading()` pointed at a page with no `<h1>`.** The page template emits
  `<h1>` only in the mapped / timeline / typed-table / fallback-list
  branches; `details`, `form` and `chart` render none — but the route
  context handed the single `show_heading` slot to the FIRST top-level
  component of ANY type. A `details`+`table` view therefore rendered no
  heading while the render/persona specs asserted one. ONE predicate now
  owns the decision (`ifml/page_heading.rs`: `component_mapping` — the
  render context's own `resolve_slot` walk, so "mapped" cannot drift —
  `component_renders_heading`, `page_heading_owner`,
  `page_renders_heading`): the route context sets `show_heading` on the
  owner only (exactly one `<h1>` per page, on the first component that can
  carry it), and the e2e `assert_heading` legs (render, persona, journey
  arrival, POM fallback) are gated on the same predicate — a heading-less
  page asserts its primary root, which the specs already assert.
- **A seed failure is named, never silent.** Every seeded parse reads the
  body ONCE, asserts `ok()` naming the SAME URL expression the POST used
  plus the status and the body, then parses (`auth.rs::
  push_seed_body_assert`, `Fixture::setup_js_json`, and the
  `setup_js_with_headers` dependency seeds — the last two used to parse
  silently or assert only a bare message).

Byte identity: both canaries (`ux_rules_pre_feature_ifml_tree`,
`forms_pre_feature_ifml_tree`) hold with NO re-bless — the canary model is
single-component (`list`, `details`), and a single `details` view already
asserted no heading. The enumerated movement is confined to views whose
first top-level component is not heading-capable while a later one is
(they gain the `<h1>`), the specs of a heading-less collection primary
(they assert `primaryRoot()` instead), and every seeded spec (the assert
triple). Pins: `cargo test -p codegraph-generate --lib -- ifml::e2e_test`
(projection KATs incl. the `_code`/scalar-ref/array-ref/dupe cases; the
heading KATs; the seed-shape KAT), the route-context pins
(details+table moves the `<h1>` to the table; details-only renders none),
`ifml_auth_setup_tests` (11), and the nightly `ifml_codegen_gate` over
`RefundFindings` (a no-label details+`list` view whose guarded id seed
carries `channelCode` → the DTO's `channel`) + `GuardedRefundDetail`.
Full record: `docs/tdd/835-ifml-e2e-app-contract.tdd.md`.

**The seed body IS the create DTO's body (issue #806 residual, #809)**:
#836 fixed the field SPELLING; the next bump showed the body can still be
wrong in four ways, and all four 422 the seed (`missing field` /
`unknown field`) or FK-fail it. `ifml/e2e_test/body.rs::plan_seed` derives
the body from `ddd::dto::build_dto_context` (the DTO plane's OWN create
surface — never a second copy), projecting the DSL entries onto it:
required members are sampled (identity / natural-key parts included — a
composite `id` key's parts have no serde default, the entity-plane #479
rule), a composite wrapper expands to its collapsed columns
(`amount_cents`/`amount_currency`), keys the DTO does not declare are
dropped, and every reference is dep-seeded rather than posted as a literal
— the DTO's own kind, or the name-convention shape (`vendor_id` with no
`$ref`/edge) resolved by ONE shared resolver (`src/fk_convention.rs`, also
read by the entity plane's `testData()` deps and by the hurl contract's FK
preamble, which previously scaffolded a literal uuid). A required reference
that cannot be seeded (no API surface / no create / a cycle) is a
`SeedGap`: the spec that would open the record is omitted, one
`warning: ifml e2e: seed gap — …` prints, and the gap lands in
`tests/ifml/omitted-specs.md` — never a seed the plane knows will 4xx. The
prop-driven passes stay as the fallback (no schema/domain) and were patched
where reachable (`with_required_entries` now skips only the surrogate
`id`; `plan_required_refs_inner` consults the convention resolver). #809's
detach class is the same picture from the other side: the IFML
skeleton now emits an if-absent root `+layout.svelte` (and the shell
layouts carry it) that sets `body.hydrated`, and the POM action method
soft-waits for it (10 s) before clicking, so a click never lands in a DOM
the framework is replacing. Gates: `cargo test -p codegraph-generate --lib
-- ifml::e2e_test` (9 body KATs + the POM wait pin), `--test
ifml_auth_setup_tests` (12, incl. the composite-key + convention-FK seed
end to end), the in-crate `fk_convention` + hurl convention pins,
`ifml::skeleton::tests` (root layout marker), and the standing canaries
(re-blessed for exactly `+svelte/src/routes/+layout.svelte`). Full
record: `docs/tdd/806-ifml-seed-body-projection.tdd.md`.

### Testing layers

Two layers per the TDD discipline: (a) node-free PR-CI pins
(`hurl_contract_tests`, `ifml_auth_setup_tests` — byte-goldens/contains
over generated artifacts); (b) the nightly live-app layer
(`review_api_suite` over real Postgres + hurl + axum; the `auth`/
`journeys` gate categories over a real browser through the POM). PR CI
stays node-free/DB-free. The playwright-ts retirement removed
`playwright_ts_*` capabilities/generators and the review fixture's stale
`e2e-tests/`; the wired `playwright-entity`/`playwright-global` (Rust
fixture crate) are untouched.

### Media test surface (issue #633)

The media plane's test surface is POM-driven on both planes (zero raw
testids in spec bodies). Entity: the kernel `BasePage` carries
`uploadMedia(field, filePath)` (setInputFiles → busy clears → throw on the
control's error → wait for the display), `removeMedia` and `mediaDisplay`
(emitted only when the project declares `[media]`), the per-entity page
class carries `upload{Field}`/`remove{Field}`, and `{seg}.media.test.ts`
(upload → reference round-trip across a reload → display → remove, plus the
wrong-mime/oversize rejections) is emitted only for entities with media
route fields — the emitted playwright `crud` project matches `media`
(presence-gated) so the family is never an orphan under
`entity_specs_run_green`'s coverage invariant. The detail page renders the
control and the media field never enters `collect_ui_fields` — it is not a
generic form input, it has its own upload control/route, and in
`through-app` domains the reference is now **upload-handler-owned**
(issue #707): the create/update DTOs omit it entirely, so a client can never
name the object key; the response DTO keeps it. `presigned` (whose route only
mints a PUT URL, so the client persists the reference through the normal
update path (#701)) and client-direct (no app-plane route) keep the reference
in the DTO — stripping it there would make the field unwritable — so in those
two modes **the stored reference stays client-writable**, and the read-path
guard is the control. That guard is derived from the domain's own
`key_template` (a user-facing config field; `{org}` is optional and may sit
anywhere — the shared `media/keys.rs::key_template_is_org_first` predicate,
the same one the bucket-RLS migration uses): an org-first template
(`{org}/…`) checks that the stored key starts with the session org's rendered
first segment; any other shape has no checkable prefix, so `display`/`remove`
require `key == render_key(org, id)`. Both answer 404 (never 403) before any
storage call. The pre-#707 claim that `deny_unknown_fields` rejects a leaked
key was false — the DTO nested `{ mime_type, url }` verbatim, which is
exactly the writable-key defect #707 closed.
IFML: a modeled `field x -> input file` lowers onto the entity's media route
— a non-value-bound control plus a page-script handler calling a
server-side `upload{Field}` multipart command (`$lib/server/api`; the submit
payload never carries the File), `PomFieldKind::File` filling via
`uploadMedia`, and the render spec asserting the control is real
(`media file control renders for {view}`). Gates:
`cargo test -p codegraph --test media_e2e_upload_tests`, `--test
ifml_media_upload_tests`, and the nightly
`cargo test -p codegraph --test ifml_codegen_gate -- --ignored` (the `media`
category; the live upload leg needs a configured provider, so the gate
asserts the wired shape).

**The media data-plane handler compiles as a real app** (found by that
nightly boot after the gate fixture gained `[media]`): `media_route.tera`
imports `sea_orm::ConnectionTrait` and issues raw SQL through
`execute_raw`/`query_one_raw` (sea-orm 2's generic `execute`/`query_one` take
`&S: StatementBuilder`, a bound `Statement` does not satisfy — the raw-SQL
methods are the correct pair), and `scaffold/main.tera` declares
`mod media;` beside `lib.rs`'s declaration (the binary re-declares the module
tree, so a lib-only declaration left `crate::media` unresolved from
`app_state.rs`/`server.rs`). Both are presence-gated on `has_media`;
flag-off output is unchanged. A PR-CI #551 compile pin now covers the handler
(`media_compile_tests::emitted_media_route_handler_compiles_in_isolation`,
landed in PR #697 as #683 part (b)) beside the nightly gate's T0 boot; #683
stays open for part (a) alone — the tracked `crates/codegraph/target/**`
cleanup — so nothing about the handler is outstanding.

### Media plane session scoping (#690)

Every media handler rides ONE scoped transaction (`upload`: two short ones)
carrying the #169 bundle — the five `app.*` GUCs + `SET LOCAL ROLE app_user` —
via `templates/media/session.tera` → `src/media/session.rs` (`begin_scoped`,
`parent_exists`); emitted only when `[media]` exists and declared
`#[cfg(not(target_arch = "wasm32"))]` (SeaORM cannot link wasm32 — the wasm32
leg of `media_compile_tests` proves the plane stays sea-orm-free). The parent
gate — `SELECT 1 FROM {schema}.{parent} WHERE id = $1 AND {tenant} = $2`, BOUND
parameters — runs BEFORE the storage-slot 503; a miss is **404, never 403**
(the cross-tenant convention) and a nil session org is 404. Child statements
carry `parent_fk = $1 AND tenant = $2` — the exact session organization, with
no legacy-zero tolerance: **#700 retired it** by fixing the writers instead
(every child table now carries the parent's `set_org_id_from_session` trigger,
and each child's RLS migration backfills the rows written before it existed
and then drops the zero branch — so the tolerance had nothing left to cover;
see "Child-table tenancy (#700)" below). DB errors classify through the
`from_repo_err` markers → **403** (INSUFFICIENT_SCOPE / ROLE_FORBIDDEN /
row-level-security violation). Tables are schema-qualified because `app_user`'s
search_path is `public, extensions` (the unqualified SQL the plane shipped
500'd on every non-public schema); the schema is the DOMAIN key since #702
(the media session SQL qualifies with the domain key, never the declared
`postgres_schema` — see "Postgres schema source of truth (#702)" below).
Gates: `media_pipeline_tests`
(bundle/predicate/ordering/exact-org/doc pins), `media_plan_tests`
(`parent_tenant_column` via `is_global_entity`), `media_compile_tests` (native
route + session, presigned leg, wasm32 sea-orm-free), nightly
`ifml_codegen_gate` T0 boot.

### Media overwrite-in-place is enforced (#701)

"One reference row per (parent, field)" used to be a comment: the upload ran
`DELETE … WHERE {parent_fk} = $1 …` then `INSERT` in one transaction, which
two concurrent uploads could interleave into TWO rows (`display` hid it with
`ORDER BY id DESC LIMIT 1`; a direct reader of the child table did not). It is
now a constraint plus an atomic upsert:

- **DDL**: a MEDIA child table (`ChildTableDef.media_reference`, set by the
  DDL generator from the media plan's own `MediaFieldPlan.child_table` — one
  derivation, so the DDL and the handler cannot disagree about which tables
  are media references) carries `CREATE UNIQUE INDEX IF NOT EXISTS
  uq_{child_table}_{parent_fk}` on the parent FK alone (#700 already
  guarantees the tenant equals the parent's). It is emitted in the child's
  `_rls.sql`, inside the #700 NO FORCE window after the tenant backfill, and
  is preceded by an idempotent **dedup that keeps the newest row per parent**
  (`id DESC`, the display rule) — an existing deployment can already hold the
  duplicates the race produced, and the index build would fail on them; under
  FORCE the policies hide every row from the migration owner, so the dedup
  must ride the same window. A GLOBAL parent (no RLS file) carries both in the
  table migration (defensive: `is_global_entity` is constant `false` today).
- **Upload**: `INSERT … ON CONFLICT ({parent_fk}) DO UPDATE SET {url} =
  EXCLUDED.{url}, {mime} = EXCLUDED.{mime}` on the same scoped transaction,
  tenant column still bound, parent gate still first; no DELETE on the upload
  path. The object key is the deterministic overwrite-in-place key, so there
  is no old-key cleanup to preserve.
- **Consumer-visible upgrade**: on the next migrate, duplicate reference rows
  are collapsed to the newest (`id DESC`) per parent. The child `_rls.sql`
  checksum changes (the #700 precedent — a tracked-file change).
- **Scope**: media children use the upsert. Non-media single-valued children
  carry the same invariant since #852 (below), with a DELETE + INSERT writer.
- Gates: `media_pipeline_tests` (`media_child_ddl_dedups_then_makes_the_parent_fk_unique`,
  `non_media_child_ddl_does_not_move_with_media`, `media_upload_upserts_on_the_parent_fk`),
  the in-crate `db::ddl::tests` render KATs (incl. the global-parent branch),
  `media_compile_tests`, and `media_runtime_tests -- --ignored` (concurrent
  uploads → one row; a pre-#701 duplicate collapses on re-migrate and the
  index exists).

### Single-valued child tables are one row per parent (#852)

A single-valued `contains VO` / `contains VO[0..1]` projects as a
`{parent}_{feature}` child table that the update path replaces with DELETE +
INSERT. Before #852 nothing enforced one row per parent, so two concurrent
updates could interleave (both DELETEs match the old row, both INSERTs land)
and the response hydrated an arbitrary row. #852 extends the #701 media
invariant to every single-valued child:

- **DDL**: `ChildTableDef.single_row` (`!CompositionNode.is_collection`,
  set in `db/ddl/query/children.rs`) — EXCEPT a projection whose table is also
  emitted as a standalone entity table (`GeneratedTables::emits_table`, the
  composition-conflict shape: that table may carry rows of its own). The
  child's `_rls.sql` (`DdlContext.unique_parent_fk`, beside the media-only
  `media_unique_parent_fk`) collapses existing duplicates to the newest row
  per parent — `(created_at, id)` DESC (child ids are random v4, so `id` alone
  is not "newest"; media keeps its `id DESC` display rule) — and then builds
  `CREATE UNIQUE INDEX IF NOT EXISTS uq_{child}_{parent_fk}`, both inside the
  #700 NO FORCE window. A GLOBAL parent's table migration carries the same
  block (`table.tera`, the #701 branch). A media child that is also
  single-valued renders the media block only (never both).
- **Writers**: DELETE + INSERT stays (an upsert would keep the old child id,
  which nested grandchildren hang off; DELETE cascades them). The SeaORM
  update locks the parent row (`SELECT id … FOR UPDATE`) before the first
  child DELETE whenever the request carries a single-valued child field
  (`repository_emitter/child.rs::single_row_replaced_children` — the replace
  loop's own skip rules minus collections), because the ActiveModel update may
  issue no SQL and so take no lock. The cornucopia adapter needs no new query:
  its unconditional `update_{entity}` UPDATE (a no-op touch when nothing is
  updatable) already takes the row lock before `emit_child_replace`. The
  UNIQUE index is the invariant either way (a writer that skips the lock gets
  23505 → 409 via #828, never a second row).
- **Consumer-visible upgrade**: on the next migrate, duplicate rows in
  single-valued child tables collapse to the newest by `created_at`, and those
  child `_rls.sql` checksums change. A hand-written seed inserting two rows
  for one parent into such a table now fails.
- Gates: the in-crate `db::ddl::tests` (`single_row_child_*` — RLS order +
  byte-identity of collection children, media precedence, global branch) +
  `repository_emitter::tests` (lock precedes the DELETE, collections/media
  take none) + the cornucopia twins `ddd::cornucopia_repo::update_lock_tests`
  (the parent `update_{entity}` precedes every child DELETE, also for a
  scalar-less request) and `db::cornucopia_queries::update_lock_tests` (the
  no-op touch statement always exists; append-only emits none) +
  `repository_compile_tests :: single_child_replace_lock_compiles` (#551) +
  `child_tenant_contract_tests -- --ignored` (live, in the nightly
  `ifml-gate.yml` lane: the index exists, a second row is refused 23505,
  pre-#852 duplicates collapse to the newest on re-applying the child
  migration, and two CONCURRENT lock-then-replace transactions both commit
  leaving one row — while the unlocked twin loses one writer to 23505).

### Postgres schema source of truth (#702)

The domains.toml DOMAIN KEY is the single source of truth for every
Postgres-qualified plane — the DDL, the entity/repository SQL, the RLS and
public-operations policies, `policy_rls`, the app_user grants (monolith AND
workers — both are projections of `ScaffoldDomain.postgres_schema`, which now
carries the domain key), the media session SQL, and the sql-function schemas.
Before #702 several planes read `DomainEntry.postgres_schema` instead, so a
divergence scattered tables and their policies across two schemas silently.
`postgres_schema` stays a REQUIRED domains.toml field (parsing unchanged —
codegraph-config untouched; the init scaffold emits it equal to the domain
key), but a divergence is now a named hard config error:
`consistency::postgres_schema_alignments` runs UNCONDITIONALLY and FIRST in
`run_generators_with_opts` (config-only, no graph access — before any tree is
written) and doctor carries the same predicate (`check_domain_schemas`-shaped
loop in `cmd_doctor` over the shared function), so doctor and generation
cannot drift. Consumers switched: `db/policy_rls.rs`,
`db/public_operations_rls.rs`, `ddd/functions_sql.rs` + `ddd/functions.rs`
(sql migration + `SqlFnImpls` call plane), `api/media.rs`, and — found by the
grep sweep, same divergence class — `domain_model.rs`
(`{schema}_{table}` module prefix) and
`ifml_scaffold.rs` (starter `.ifml` schema headers). All committed fixtures
keep the two equal, so generated output is byte-identical (the ux/forms
canaries and the `policy_rls` full-output baseline hold; the media doc pin in
`media_pipeline_tests` was updated deliberately to the resolution text).
Gates: `cargo test -p codegraph --test postgres_schema_alignment_tests` (the
driver-level red/green pair) + the divergent-fixture pins per plane
(`policy_rls_snapshot_tests`, `media_pipeline_tests`, the in-crate
`consistency`/`public_operations_rls`/`functions_sql`/`functions`/
`scaffold` test modules) + `init_tests` doctor pair.

**The media contract addresses the route the router serves (issue #691)**:
the emitted utoipa path and `hurl/09_media.hurl` derive the entity segment
from the ROUTER's own resolver (`resolve_path_segment`: config
`path_segment` → `api_path_segment` → lowercased title), never
`pg_table_name` — a title-derived segment drops the underscores
(`refundrequest` vs `refund_request`), so both planes used to document a
path axum never mounted, and the hurl builder additionally repeated the
field segment where the id belongs — it also emitted a SCHEME-LESS path
(hurl: `Invalid URL … Missing scheme`) and a literal `{id}` placeholder
that cannot parse as `Path<Uuid>`. The contract is now
`{{base_url}}/api/{defaults.api_version}/…` (the sibling
`hurl_contract.rs` shape), carries a concrete sentinel id
(`MEDIA_CONTRACT_MISSING_ID`) and two PROVIDER-FREE legs: no credentials →
401, valid key + a missing parent → 404 (never 403, and addressed through
the GET display route so no multipart extractor answers first). The utoipa
`path` uses `project.api_version` too, and **#704 registers the handlers in
the served documents**: `OpenApiEntity.media_fields` +
`media_mode_presigned` are filled at BOTH construction sites (the
config-`entities` loop and the unlisted generation-order loop) from the
ROUTER's own `media_route_surface` + `media_upload_mode`, and
`api/openapi_domain.tera` + `api/openapi_all.tera` register
`media_{module}_{field}::{presign|upload, display, remove}` per field —
presign for `presigned`, the multipart upload for `through-app` (which
documents NO `request_body`: there is deliberately no `ToSchema` for a
`Multipart` body), plus `::PresignRequest` in `components(schemas(...))`
for presigned only. `client-direct` registers nothing (the surface is
empty). Nested children register too — the path nests via the annotation,
not via a root-only gate. Pins:
`openapi_registers_the_through_app_media_paths`,
`openapi_registers_the_presigned_media_paths_and_request_schema`,
`openapi_documents_no_media_path_for_client_direct`,
`openapi_registers_a_nested_child_media_module`, and the DRIFT pin
`openapi_media_registration_tracks_the_emitted_media_modules` (the
expected list is derived from the emitted `media_*.rs` modules' own
`pub async fn` surface, so a module/handler rename cannot desync the two
planes). The registration SHAPE is also COMPILED: `media_compile_tests`'s
route-handler legs carry a `src/openapi_probe.rs` — a
`#[derive(utoipa::OpenApi)]` over the REAL emitted module — with the
module stem and handler names derived from that module (see the #551
table row). That probe mirrors the templates' registration rather than
consuming their output, so the two halves are split on purpose: the
DRIFT pin holds the text contract (a template that names the wrong
handler fails there — proved by mutation), the probe holds
resolvability, and the document the templates actually emit is compiled
by `media_runtime_tests`, which builds and boots the generated app.
Rejections answer the statuses the utoipa block already published —
413 (`AppError::payload_too_large`) and 415
(`AppError::unsupported_media_type`); a malformed multipart body stays 400.
Pins: `media_hurl_contract_url_matches_the_router_route` /
`presigned_hurl_contract_url_matches_the_router_route` (hurl == utoipa ==
router, over a fixture whose config segment differs from the table),
`media_rejections_answer_413_and_415_not_400`, and
`media_child_sql_rides_the_scoped_transaction_and_the_gate_gets_the_session_org`
(the two runtime properties #690 depends on: every child statement on the
bundle transaction, and `parent_exists(id, session_org)` in that order).
Rejections cover both lazy `DefaultBodyLimit` read sites (`next_field()` and
`field.bytes()`): the upload route layers `DefaultBodyLimit::max(max_bytes +
64 KiB)` (issue #710) so the configured ceiling is reachable while the
handler's `data.len() > max_bytes` check stays the FILE boundary — the layer
carries envelope slack precisely so a file of exactly `max_bytes` still
uploads — and any residue past that slack answers the same generated 413
envelope rather than a 400.
Byte identity: the two `AppError` constructors are the ONLY non-media
output change — THREE whole-tree canaries were re-blessed
(`ux_rules_pre_feature_tree.sha256`, `forms_pre_feature_tree.sha256`, and
`policy_rls_tests__flag_off_full_output_hashes.snap`), and each diff is
exactly one `src/error.rs` hash: the monolith app, each worker, and the
gateway crate (`scaffold/worker/` renders it too). No other file moves.

**The media contract is NESTING-aware (issue #713)**: the path data is
resolved ONCE at plan-build time onto `MediaFieldPlan`
(`entity_path_segment` + `route_parents: Vec<MediaRouteParent>` —
`path_segment`/`param_name` per ancestor, resolved with the router's own
`resolve_path_segment_with_config` + `param_name_from_path_segment`), and
`MediaFieldPlan::{route_prefix, route_prefix_with_ids}` is the one assembly
BOTH planes read — the hurl builder and `api/media.rs` no longer re-resolve
the schema (the old `get_schema_in_domain` + hard `Error::Config` shape is
gone). The hop resolver (`media/plan.rs::resolve_parent_hop`) is an exact
mirror of `api/router.rs`, INCLUDING its fall-throughs:

- **Source 1** — a `role = "child"` entity's configured `parent`, but only
  when it is a ROUTABLE entity of this domain (`title_to_entity_idx`
  membership: `is_entity`, a `pg_table_name`, not `handler_only`/`ddd_only`).
  A `parent` naming a renamed/absent class (the realistic upgrade shape)
  therefore FALLS THROUGH to Source 2 instead of aborting — as the router
  does, and as the pre-#713 flat contract degraded non-fatally.
- **Source 2** — every explicit NON-ROOT role (the router's gate is
  `role != "root"`: `role = "value_object"` nests too), using the graph parent
  candidates (`get_parent_candidates`, loaded lazily and only for this shape)
  TRIED IN ORDER with unmountable parents skipped — a candidate in another
  domain loses to a local routable one.
- **`role = "root"`** (or no role) mounts at the domain level.

A non-root entity that resolves through NEITHER source is a HARD
`Error::Config` (the router mounts no route for it — nor for anything nested
in it), naming the configured parent and/or the candidate considered — never
a silent flat contract, and never a nested path under a parent the router
never mounted. A child media field emits
`/api/{version}/{domain}/{parent_segment}/{parent_id}/{child_segment}/{id}/{field}`
and the utoipa `params(...)` documents the ancestor ids. A nested contract is
LIVE since #722 — the handlers extract the ancestor tuple and gate ownership
(see "#722: nested media handlers" below). Pins:
`child_media_field_contract_nests_under_the_parent_route` (ROOT + CHILD, the
CHILD's title sorting FIRST so the contract anchors on it; hurl == router ==
utoipa, including the concrete parent sentinel),
`media_fields_carry_the_route_path_they_are_mounted_under` (the plan field +
both prefix renderings), `graph_parent_candidate_is_the_nesting_fallback`,
`unresolvable_config_parent_falls_through_to_the_graph_candidate`,
`value_object_role_still_nests_like_the_router` (end-to-end hurl == router),
`a_non_routable_parent_never_yields_a_nested_path`,
`graph_parent_candidates_skip_unmountable_parents`,
`child_media_field_without_a_parent_is_config_error`. Existing root pins stay
green; no `[media]` ⇒ byte-identical (ux/forms canaries, no re-bless).

### #722: nested media handlers (the extractor + the ownership predicate)

The #713 contract fix left the **extractor** flat: `router.tera` has always
mounted a child's media routes nested
(`.nest("/{person_id}/contacts", contact_routes())`, whose `contact_routes()`
mounts `/{id}/avatar`), but every handler in `api/media_route.tera` extracted
`Path(id): Path<Uuid>`. axum 0.8's `PathDeserializer` rejects a single value
when `url_params.len() != 1` (`parse_single_value!`), so **every child media
route answered 400** — no gate covered it because `media_runtime_tests` drove
a root entity only. #722 fixes both halves:

- **Extractor mirrors CRUD** (`templates/api/handler.tera`'s
  `ancestor_path_params` rule, computed from `route_parents.len()`):
  depth 1 → `Path((parent_id, id)): Path<(Uuid, Uuid)>`; depth 2 →
  `Path((_grandparent_id, parent_id, id)): Path<(Uuid, Uuid, Uuid)>`.
  `route_parents` is outermost-first, so the IMMEDIATE parent is the LAST hop
  and earlier hops are `_`-prefixed (unused). Ancestors bind as extractors,
  i.e. before the handler body/gate; the utoipa `params(...)` block stays in
  the same order (grandparent → parent → `id`).
- **Ownership predicate (an extractor without it is an IDOR)**: the nested
  gate proves the row `id` exists AND its link column equals the URL
  `parent_id` AND it belongs to the session org.
  `templates/media/session.tera` gains a SECOND function,
  `parent_exists_linked(conn, table, tenant_column, link_column, id,
  parent_id, organization_id)` (`WHERE id = $1 AND {link_column} = $2 [AND
  tenant = $3] LIMIT 1`; `table`/`tenant_column`/`link_column` are generator
  constants, only the ids/org are BOUND parameters). The root-only session
  module stays byte-identical: the function is emitted only when SOME field
  has a non-empty `route_parents` (`has_nested_media` on the
  `MediaStorageGenerator` context), and the existing `parent_exists` keeps its
  `(id, organization_id)` ordering. **Depth 2 checks the IMMEDIATE parent
  only** (mirrors `find_by_id_scoped(id, parent_id)` — the grandparent id
  addresses the route and is not re-verified), said so in the emitted
  comment.
- **Link column from the canonical resolver, never a new rule**:
  `MediaFieldPlan.parent_link_column` (`codegraph-core/src/types/media.rs`,
  `#[serde(default)]` — plan IR, NOT a graph node, so NO
  `GRAPH_FORMAT_VERSION` bump) is resolved in `media/plan.rs` through
  `fk::resolve_parent_fk_column_same_domain` (config `parent_ref` → config
  child+parent (`{parent}_id`) → graph parent candidate). A non-empty
  `route_parents` with no resolvable column is a HARD `Error::Config` naming
  the entity, the domain and the fix (`parent_ref`) — fail closed, never a
  wider gate. The branch is defensive (the nesting resolver's parent
  predicate is narrower than the FK resolver's), so it is pinned by a
  direct unit test (`media::plan` tests) plus the
  `media_pipeline_tests::nested_media_field_without_a_link_column_is_config_error`
  pin over the same resolver.
- **Depth cap (review)**: the emitted extractor binds at most
  grandparent → parent → id — the CRUD plane's `ancestor_path_params` limit.
  `router.tera` nests recursively, so a depth-3 media entity would be mounted
  with four url params and every request would 400; it is a HARD
  `Error::Config` at plan build instead (naming the entity, the depth and the
  chain), never an advertised dead route. Depth 2 itself compiles: the
  `media_compile_tests` depth-2 leg renders `AddressType` and checks the
  three-id tuple against the nested `session.rs`.
- **hurl**: the `#722` "not live" paragraph is gone; the emitted
  `09_media.hurl` describes nested contracts as live (the handlers they
  address now exist).
- **Gates**: `media_pipeline_tests` (depth-1 extractor tuple + position
  before the gate; the gate carrying `parent_id`/`PARENT_LINK_COLUMN`;
  depth-2 `(Uuid, Uuid, Uuid)` with `_grandparent_id` + the recursive
  `.nest` router pin; the hard link-column error; the depth-3 config error;
  `nested_session_pins_the_linked_gate_sql_and_bind_order` — the SQL body
  and the `(id, parent_id, organization_id)` bind order, because the call-site
  pins alone left the predicate unpinned; the root module's flat shape;
  utoipa params order == extractor order) + `media_compile_tests`
  (`nested_media_route_handler_compiles_in_isolation` AND
  `depth_two_media_route_handler_compiles_in_isolation` — the #551 policy:
  both branches COMPILED with the nested `session.rs`, not just
  string-pinned) + `media_plan_tests` (`parent_link_column`) +
  `media_runtime_tests` (nested upload/display/remove, cross-tenant 404s,
  and the link-mismatch 404 — see the runtime gate section).
- **Byte-identity**: a root-only media app is unchanged (the new session
  function is gated on `has_nested_media`; the extractor/gate are
  pre-rendered from `nesting_depth == 0`). No `[media]` in the review fixture
  ⇒ zero movement (the media e2e/runtime fixtures carry media and are
  regenerated, not byte-goldened).

### #699: a soft-deleted parent serves no media

A parent soft-deleted through the normal CRUD path (the auditable default)
keeps its row, so the media gate's `id` + tenant lookup still matched it: the
CRUD routes 404'd while `display` served the reference and `remove`
destructively deleted it. `MediaFieldPlan.parent_soft_delete` carries the
DDL's own auditable decision (`db/ddl/query/`: the domain's `auditable`
flag — default ON — and NOT append-only, i.e. the explicit entity flag OR the
operations inference), resolved LAZILY per media field in `media/plan.rs`
(never per entity: `resolve_entity_operations` is uncached and the builder
runs once per entity handler too). The route module emits it as
`PARENT_SOFT_DELETE` — a generation-time constant, never request data — and
`session.tera`'s `parent_exists` / `parent_exists_linked` take it as
`soft_delete: Option<&str>` — the table's live predicate (`"deleted_at" IS
NULL`, or a `.ddd` lifecycle's own marker since #1064) — appending
`AND {predicate}` when set. One value,
because both disagreements are silent: a gate naming a column the table lacks
500s every media request, and one ignoring an existing column keeps serving a
deleted parent's media. Pins:
`media_plan_tests::parent_soft_delete_follows_the_ddl_auditable_decision`
asserts the plan flag AND the emitted `table.tera` DDL AGREE in all three legs
(default / `auditable = false` / append-only operations), the nested field's
flag is asserted per title (the shape a root-only resolver would miss — proved
by mutation), and `media_pipeline_tests` pins both session SQL bodies, the
emitted constant on BOTH branches, and both gate calls' argument order. Byte
identity: media-only output; the three whole-tree canaries hold with no
re-bless. #744 LANDED (PR #753 — the runtime gate drives a soft-deleted parent; the leg is enumerated there).

### Media runtime gate against a real S3 server (#695 Stage 1)

`media_runtime_tests` (`--ignored`, the PR `test-ops-integration` lane since #795 — it rode the nightly `ifml-gate.yml` before) is the media
plane's BEHAVIOURAL gate — the first one. It boots **RustFS**
(pinned by DIGEST in both the gate and the workflow — a mutable tag on a
nightly gate can shift under the validated lane — with an anonymous `/data`
volume so no `10001:10001` bind mount is needed, S3 API only, default
`rustfsadmin`/`rustfsadmin`, region `us-east-1`), creates the bucket with a
signed `curl --aws-sigv4 "aws:amz:us-east-1:s3"` `PUT` (the app has no
bucket-create path by design — #625 OQ2; that signed request is also the
preflight: a 403 there means credentials/region, not a broken store), then
generates a `[media]` app with the CURRENT generators (`driver::run`, the
`tests/fixtures/media_runtime/` mox fixture: `class Asset` +
`contains MediaReference[0..1] photo`, plus — since #722 — a root `Person`
and a CHILD `Contact` (`refers Person person`,
`contains MediaReference[0..1] avatar`, `role = "child"`, `parent_ref =
"person_id"`, `path_segment = "contacts"`), `provider = "r2"`,
`upload_mode = "through-app"`, `max_bytes = 1024` so the 413 leg stays under
axum's 2 MiB `DefaultBodyLimit`), builds + boots it
(`test_framework::axum_server`, app `CARGO_TARGET_DIR` isolated under
`/tmp/opencode/ws695-target`) and drives every leg against Postgres AND the
bucket: upload (child row carries the session org; bytes in the bucket),
display (307 → the signed URL really serves the bytes), overwrite in place
(one row, new bytes; since #701 also N concurrent uploads → one row, and a
pre-#701 duplicate collapses on re-migrate), remove (row + object gone), the cross-tenant denials
(a foreign/other-org parent id answers 404 on upload/display/remove and
leaves the owner's row + object untouched; org B's own upload lands under
its own key and cannot touch org A's), and 413/415 with the generated error
envelope. Since #795 the gate runs every leg TWICE over the same RustFS
server: as `provider = "r2"` (the committed fixture; `R2_S3_ENDPOINT` +
`R2_S3_REGION` env) and as the generic `provider = "s3"` (the fixture patched
to `[media.s3] endpoint + region` pointing at RustFS, its own bucket, only the
`S3_*` credentials in the environment — so the generation-baked store is what
is proven).

The findings the gate produced, all worth remembering:

- **`R2_S3_REGION` is mandatory against a store that verifies the scope**
  (Stage 0 made it configurable). Without `us-east-1` every request is a
  `SignatureDoesNotMatch`, which reads as "the store is broken".
- **The SigV4 canonical URI must keep object-key `/` literal.** The adapter
  built it with `uri_encode(key, true)` (`%2F`), which R2 tolerates and a
  scope-verifying server rejects — every put/get/presign failed 403. Fixed in
  `media/r2.tera` to `crate::media::encode_key(key)` (both the header-signed
  and the presigned path), pinned node-free by
  `media_compile_tests::r2_adapter_keeps_object_key_separators_in_the_canonical_uri`
  (the SigV4 KAT's single-segment path cannot see this class; the runtime gate
  owns the behaviour).
- **A template-level tenant-predicate break is NOT observable through the
  app**: with `SET LOCAL ROLE app_user` the parent table's FORCE-RLS policies
  already filter to the session org, so removing `AND tenant = $2` from
  `parent_exists` changes no answer for a normal parent (verified by teeth
  run). Two caveats worth knowing: the parent policies still tolerate the
  zero tenant (a legacy zero-tenant parent row is fenced ONLY by the explicit
  predicate), and the migration owner has `BYPASSRLS` — so RLS is a fence
  only while `begin_scoped` installs the bundle. The gate's scope-denial leg
  (an API key whose scopes exclude the entity must answer 403) is what fails
  if that bundle is dropped; the other teeth are the app-visible guards
  (dropping the `max_bytes` check fails the 413 leg; the pre-fix `%2F`
  canonical URI failed leg 1). Coverage boundaries, stated so nobody reads
  more into a green run than it proves: the gate drives
  `upload_mode = "through-app"`, the default org-first key template and the
  legacy connection pool — the presign-upload route, non-org-first templates
  and `APP_DATABASE_URL` pool mode are compile-/string-pinned only.

### The generic `provider = "s3"` adapter (#795, Stage 2 of #695)

`provider = "s3"` emits `src/media/s3.rs` (`S3Storage`) instead of the
pre-#795 hard error. **The adapter is generic, the provider row is not**: `r2`
and `s3` share ONE path-style SigV4 core (`templates/media/_s3_core.tera`,
included by `r2.tera` and `s3.tera` with `storage_struct` / `provider_label`
from the generator context), and differ only in the provider row — r2 keeps
its wrangler `[[r2_buckets]]` binding and R2's `auto` region; s3 is a config
endpoint. A new S3-compatible store (AWS S3, RustFS, MinIO, Ceph, Garage) is a
`[media.s3] endpoint`, never a fourth enum variant.

- **Config** (`codegraph-config/src/config/media.rs`, parse-time — doctor and
  run both fail): `provider = "s3"` REQUIRES `[media.s3].endpoint`, an
  absolute `http(s)://` authority with no path/query (it is baked into a Rust
  string constant, so only the authority alphabet is accepted); `region` is an
  optional token. `plan::validate_media_provider_consistency` also requires
  every s3 domain to declare the SAME endpoint + region (one store per app,
  v1 — the provider rule one level down).
- **Emitted contract**: `CONFIGURED_ENDPOINT` = the baked endpoint (trailing
  slash normalized), `SIGV4_REGION` = the baked region or `us-east-1`.
  Runtime: `S3_ENDPOINT` / `S3_REGION` override the baked values (one
  generated app, several stores); credentials `S3_ACCESS_KEY_ID` /
  `S3_SECRET_ACCESS_KEY` (missing ⇒ the slot stays `None`, the plane 503s);
  optional `S3_PUBLIC_BASE` for public-read display. Same
  `from_env(http, bucket, public_read, display_ttl)` constructor as r2, so
  `scaffold/server.tera` needed no change. Presign TTL is the
  `DEFAULT_PRESIGN_TTL_SECS` fallback (900).
- **Doctor**: a plain `http://` endpoint on a NON-loopback host WARNs
  (`plan::insecure_s3_endpoint`; `localhost`, `*.localhost`, `127.*`, `[::1]`
  are the local-development allowance).
- **Hurl**: `09_media.hurl` is unchanged (the static 401/404 legs ride every
  provider); the happy path stays in the runtime lane.
- **Gates**: `media_pipeline_tests` (s3 emits + the baked store + the server
  wiring; `r2_adapter_output_is_byte_identical` — a sha256 pin captured on the
  pre-#795 template, proving the shared core left r2 unmoved),
  `media_compile_tests` (s3 native + wasm32 legs; the SigV4 KAT runs over BOTH
  adapters with the AWS-published vector AND a path-style vector computed by an
  independent Python implementation; the separator-literal pin covers both),
  the `codegraph-config` + `media::plan` unit tests, and the runtime gate's s3
  leg above.

### Media reference metadata + orphan cleanup (issue #884)

Seven gaps filed from the #795 review; six are fixed here, one is recorded.

- **The route's object delete is never silent (gap 1)**: the remove route's
  best-effort byte delete logs WARN with the key and the error —
  `media object delete failed (gc sweep will retry)`, the CRUD cleanup
  block's wording (`media/keys.rs` `CLEANUP_WARN_MESSAGE` is the one
  spelling) — instead of `let _ = …`.
- **`testkit storage --gc` sweeps r2/s3 (gap 2)**: the ops manifest carries
  an optional `[[media]]` section (`OpsMediaDomain` — domain, provider,
  bucket, endpoint/region for s3) seeded by the ops generator from the run's
  `[media]` config (empty ⇒ key omitted ⇒ legacy manifests byte-identical).
  Dispatch (`storage_dispatch`): supabase (or no `[[media]]`) keeps the
  psql `storage.objects` path byte-for-byte; r2/s3 sweep each deduped
  `(endpoint, bucket)` store over path-style ListObjectsV2 signed with
  `curl --aws-sigv4` (no new dependencies — #426; long spawns through
  `run_streaming_quiet`), diffed against the SAME SQL discovery of
  referenced keys (provider-blind, a SUPERSET per store — the sweep may
  miss an orphan, never delete a referenced object). The listing is a
  deliberate tag scan: keys are `[A-Za-z0-9/_-.]`; a key carrying XML
  entities is SKIPPED with a warning, never mis-parsed into a delete.
  Dry-run default; `--gc` deletes per orphan with per-object outcomes — any
  failed delete is `TestFailure` (exit 1). Endpoint/region validation
  mirrors the media config; credentials ALWAYS from
  `S3_ACCESS_KEY_ID`/`S3_SECRET_ACCESS_KEY` (the media 503 convention —
  never unsigned); CLI overrides `--s3-endpoint`/`--s3-region`; r2 resolves
  its endpoint from `R2_S3_ENDPOINT` like the generated adapter.
- **Parent cleanup reads the stored key (gap 3)**: the #631 cleanup block
  is SPLIT into two pre-rendered slots — `media_key_read_block` (the
  generated `session.rs::read_stored_keys`: bound-param SELECT of the url
  column from the child table under the #690 bundle, BEFORE the delete) and
  the post-delete block (each STORED key deleted after the commit). The
  #707 guards hold: org-first templates skip keys without the session
  org's `{org}/` prefix; any other template additionally requires strict
  equality with the recomputed `render_key(org, id)`.
- **Soft-deleted parents keep their bytes (gap 4, decision)**: the cleanup
  is a HARD-delete surface keyed on `!is_auditable` — the same
  `resolve_is_auditable` decision the repository's delete arm uses.
  Auditable media entities emit no key read and a comment-only block
  documenting that media is not part of a soft-delete restore and is
  collected at hard delete / retention (the gc sweep keeps the objects —
  the soft-deleted row still holds the key, so it stays referenced). The
  DDL twins pin the decision cannot drift across planes
  (`media_cleanup_tests`).
- **Optional reference metadata (gap 5)**: `[media]` gains
  `size_field`/`etag_field`/`original_name_field` (undeclared by default ⇒
  byte-identical output). Declared keys resolve against the media class's
  own properties through the SAME `find_column` as url/mime (declared but
  missing = named config error; collision validation is snake-normalized).
  The columns are the class's own properties — the child-table projection
  needed no change; declare `long` for size (the route binds a bigint; a
  TEXT column 42804s every upload). `StoredRef` gains
  `etag: Option<String>` — the shared `_s3_core.tera` captures the ETag
  response header (case-insensitive, quotes stripped; r2 AND s3 inherit;
  supabase returns None), `MediaHttpResponse` gained a lowercased header
  map. The through-app upload INSERT rides the same upsert (size = byte
  length, etag, original_name = the multipart `file_name()` captured
  BEFORE the byte read; NULL when absent) and the response gains
  `size`/`etag`/`originalName`. Presigned/client-direct never populate the
  columns app-side (documented on the presign handler); they follow the
  model's nullability like url/mime today. The r2 sha pin was re-blessed
  for exactly the 9-line etag capture (reverting it reproduces the old
  hash).
- **The key column is named `url` (gap 6, documented)**: it holds the
  OBJECT KEY — display mints the URL per request. Documented at the INSERT
  site (`media_route.tera`) and here; renaming the default is a recorded
  alternative, not taken.
- **Workers topology has no cleanup (gap 7, recorded)**: matches the #703
  posture — the media slot lives in the monolith AppState; the CRUD
  cleanup blocks are monolith-only and the gap is visible, not silent.
- **Gates**: `media_pipeline_tests` (the remove-route WARN pin; the
  metadata INSERT/response + byte-identity twin + DDL + DTO-hydration
  pins; the updated stored-key cleanup pin), `media_plan_tests`,
  `media_cleanup_tests` (4 driver-level pins over
  `tests/fixtures/media_cleanup/`: read→delete ordering, the non-org-first
  equality twin, the auditable comment-only twin + DDL twins, the
  no-`[media]` byte-identity pair), `media_compile_tests` (the metadata
  through-app leg; its first run caught a real E0433 in the emitted
  session module), the `codegraph-config` media + ops-manifest tests,
  `ops_generator_tests` (the `[[media]]` seeding + absence pins),
  `codegraph-ops` storage unit tests (20), `handler_matrix_tests` (no-media
  trees unmoved), and `media_runtime_tests -- --ignored` (the s3 pass
  gains the orphan-gc leg: upload → reference row deleted over psql →
  dry run reports EXACTLY the orphan → `--gc` deletes it (404) → re-run
  clean, referenced survivors untouched). The runtime fixture's
  MediaReference carries the three metadata fields, so the gate exercises a
  metadata-declared model.
- **Deferred**: a hard-delete/retention plane for auditable rows (when it
  lands it should reuse `read_stored_keys` + the same #707 guards); live
  multi-page listing in the gc leg (RustFS fixtures hold <10 keys —
  pagination is unit-pinned with injected pages); an r2-pass orphan-gc leg
  (the machinery is proven by the s3 pass); depth-2 cleanup emission pin.

### Child-table tenancy (#700 — the zero-tenant hole)

`platform_organization_id` defaults to zeros and **no writer of a child row
bound it**: the SeaORM `child_insert_sql`
(`ddd/repository_emitter/child.rs`), the cornucopia
`insert_{entity}_{child}` / `link_{junction}` queries
(`db/cornucopia_queries.rs`) and the media handler (before #690) all omitted
the column, so the DDL default was persisted. Every child policy then
tolerated zeros, which made those rows readable AND writable by **every**
organization at the DB tier — and any consumer that added a tenant predicate
to a child statement stopped seeing them.

Three parts, all in `templates/db/{trigger,rls}.tera` + the DDL context
(`DdlContext.tenant_backfill: Option<TenantBackfill>`, `Some` only for a
child via `child_table_rls_context`):

1. **The writers**: the trigger template emits the parent's
   `set_org_id_from_session` BEFORE INSERT trigger for every child, keyed on
   `is_tenant_scoped` (NOT on `has_updated_at` — an append-only parent has no
   timestamp column and its children still need stamping). This is the only
   writer-agnostic fix; it covers SeaORM, cornucopia and junction links at
   once, so no writer changed.
2. **The backfill**: each child's `_rls.sql` re-applies an idempotent
   `UPDATE child SET tenant = parent.tenant FROM parent WHERE child.fk =
   parent.id AND child.tenant = '000…'` between `NO FORCE` and `FORCE`. `NO
   FORCE` is load-bearing on ANY run where the table is already FORCE-enabled
   — the upgrade run included, not just the second one — because the previous
   (zero-tolerant) policy's WITH CHECK rejects the rewritten non-zero tenant
   when no session org is set. The backfill is unguarded and unindexed on
   purpose: it matches nothing after the first run, and a permanent index on
   the tenant column to serve a one-time repair is the worse trade. Because
   `migrate` re-applies every file on every run, that file **is** the upgrade
   migration — no new file, no renumbering, and the backfill necessarily runs
   before the policy that depends on it.
3. **The policy**: child policies drop the `OR tenant = '000…'` branch.
   Parent policies KEEP it, deliberately: parents have always been stamped by
   their own trigger, so the branch is vestigial for them — flipping it would
   be a SECOND behavioural change riding a security fix, and it would hide any
   pre-trigger legacy parent row in an existing deployment. The child branch
   is the hole; the parent branch is not.

Media's #690 workaround (`LEGACY_ZERO_TENANT`) is retired in the same change;
its parent gate stays. Gates:
`cargo test -p codegraph --test child_tenant_contract_tests -- --ignored`
(the live lane — generates a migration set with the current generators, never
a committed fixture, then proves at the DB tier that the child trigger exists
in `pg_trigger`, that a legacy zero row is repaired by re-applying the child
migration, that `pg_policy` records no zero tolerance, and that org B reads
none of org A's child rows) + the in-crate `db::ddl::tests` pins (child
trigger, backfill ordering, exact-org predicates, and the parent
characterization) + `media_pipeline_tests` +
`media_child_statements_filter_on_the_exact_session_tenant`. Consumer-visible
migration note: a hand-written `seed_sql`/`reset_sql` that inserts CHILD rows
must now set `app.organization_id` (or bind the tenant) — the stamp is the
session org and the column is NOT NULL. Parents already behaved this way; no
generated in-tree seed inserts child rows. Byte identity:
the childless-parent trigger render is unchanged (proven by the fixture A/B
and the `policy_rls` snapshot), so the re-bless is confined to child
`_rls.sql` files and the parents that own children.

## Compile-pin policy (issue #551)

**Every generator that emits Rust ships a test that COMPILES its output.**
String-assert suites ("the generated source contains X") passed through
both silent-emission incidents that motivated the policy — #517's
unresolvable `mox_types` mirror and #536's wasm break. Template shape:
`mox_plane_compile_tests` — emit the fixture plane into a scratch crate
carrying ONLY the plane's dependency set and `cargo check` it (native +
`wasm32-unknown-unknown` where the generator claims both). Pins that
cannot compile (need a live DB at build time) must document why and name
their runtime substitute.

| Plane | Pin | Notes |
|-------|-----|-------|
| mox plane (`mox_types` + ops) | `mox_plane_compile_tests` | native + wasm32, sea_orm-free (#517) |
| SeaORM repository impl (trait + emitter + DTO shims; child tables, junctions, includes, **design finders**, **media child exclusion (#719)**) | `repository_compile_tests` | native, scratch crate (caught the #551 design-finder double-close — never compiled anywhere); the `media_repository_plane_compiles` leg carries a `[media]` through-app fixture pinning the #707 shape — request DTO pair omits the reference, response DTO keeps it, the child insert/replace loops skip the media child while reads hydrate it — and no wasm32 leg (SeaORM; cornucopia/wasm rides #550) |
| cornucopia include plane (adapter include methods + `query.rs` wrappers + handler include blocks; DEFAULT ON since #781 P1 — the preview flag is deleted; every unimplemented SHAPE still fails closed per path with a named 501) | `cornucopia_include_compile_tests` | native, scratch crate over the stubbed `cornucopia-queries` (the `hooks_cornucopia_runtime_tests` harness pattern); the stub query surface is pinned EXACTLY to the emitted SQL `--! include_*` names and the handler's call set (a renamed query fails before compiling); teeth validated by row-shape (E0609) and bind-arity (E0061) mutations; wasm32 rides the #550 worker gate |
| command + query (hooks-gated + ext-points-gated), push dispatcher (monolith leg), hooks SPI types | `command_compile_tests` | native, scratch crate; the cornucopia command/repo legs ride #550's wasm gate + the runtime pin |
| worker crate (cornucopia command + repository impl + dispatcher wasm leg; the #813 contained-child repository leg) | `worker_wasm_compile_tests -- --ignored` | native + wasm32 whole-worker (#550); the fixture root carries a contained value-object collection, so `find_by_id` / `list` / the design finder await a child read INSIDE the scope that holds a `?` temporary — mutation C re-introduces the non-`Send` error box and the native check must reject it (see the repository-plane error contract below) |
| gateway crate (integration catalog) | `workers_gateway_compile_tests -- --ignored` | #521 |
| media storage adapters (`media/{supabase,r2,s3}.tera` + the shared `_s3_core.tera`) | `media_compile_tests` | native + wasm32 per adapter (sea_orm-free on wasm32); the SigV4 core is EXECUTED (the AWS-published vector + an independently computed path-style vector) over both S3-backed adapters (#795) |
| media route handler + session module (`api/media_route.tera`, `media/session.tera`) | `media_compile_tests` | native + wasm32 for the storage plane; the route handler and `session.rs` native-only (scratch crate stubs AppState/ApiKeyInfo, compiles the REAL storage trait + `scaffold/error.tera`; the presigned branch has its own leg). The #704 OpenAPI registration rides the same scratch tree as `src/openapi_probe.rs` — a `#[derive(utoipa::OpenApi)]` probe carrying the registration SHAPE (the paths `presign` \| `upload`, `display`, `remove`, and the presigned `PresignRequest` schema entry) with the module stem and handler names derived from the emitted media module — so that shape is COMPILED against the real handlers (the `*_media_route_handler_compiles_in_isolation` legs, through-app + presigned + depth-2 + nested). The probe MIRRORS the templates rather than consuming their output: the emitted registrations' text is held by the `media_pipeline_tests` drift pin, and the document the templates actually emit is compiled by `media_runtime_tests` (builds and boots the generated through-app app, root + nested child). The full per-domain document is not compiled here (it needs the whole app crate: every handler + DTO). Teeth: a probe registering `::bogus`, or `::presign` in through-app mode, fails E0433/E0425 (`__path_*` not found); a schema entry naming a type the module lacks fails E0425. Dropping `PresignRequest` from `components(schemas(...))` does NOT fail compilation (utoipa resolves `request_body` from the annotation) — that half is caught by the probe's derived-shape assertion + the `media_pipeline_tests` text pin |
| full app (every generator the default plan emits) | `grafeo_e2e_tests -- grafeo_generated_code_compiles` | the whole-tree backstop; failures are not plane-attributable |
| embedded case runtime (`cases/mod.rs` + `repository.rs` + definitions, #873; the executor/dispatch/outbox/decisions plane, #875) | `case_runtime_compile_tests` + `service_ops_compile_gate -- --ignored generated_app_with_case_executors_compiles` | native, scratch crate over the emitted plane (the app-side `operations.rs` stubbed) + an in-memory `CaseRepository`; it also EXECUTES the generated-project "cases load and start" contract (lending + support) and the executor contract (launch → settle, declared-error fault, real dsntk decision outcome). The ignored leg compiles the whole app so `operations.rs` meets the real `{op}_exec` handlers. The Postgres repository/outbox SQL is emission-pinned; a live round-trip gate is a recorded follow-up |
| cornucopia `.ddd` lifecycle plane (modeled-marker SQL, restore/purge, propagation, command) | `cornucopia_lifecycle_compile_tests -- --ignored` | the real `cornucopia-queries` build over a migrated scratch database (#1049) — no stub |
| wrapper binary | `wrapper_compile_tests -- --ignored` | #348 |
| runtime substitutes for live-DB planes | `hooks_cornucopia_runtime_tests` (cornucopia hooks over real Postgres, #518), `events_producer_workers_runtime_tests` (the worker crate's cornucopia command path + publish seam over real Postgres, #842 — its node-free pin is the assembly-readiness/shape check), `review_api_suite` (real HTTP), `media_runtime_tests` (the media data path over RustFS, #695) | compile pins for these shapes ride the stubs above |

Adding a new Rust-emitting generator: add its compile pin in the SAME PR
(follow `crates/codegraph/tests/README.md`); the full-app gate is a
backstop, never the pin. Teeth are validated à la #550 — break the
emission, the pin must fail, revert.

**Generated code compiles warning-free, without lint suppressions.** A
consumer's `cargo build` of the generated tree prints no warning, and the
templates carry no `#[allow(dead_code | unused_* | non_snake_case …)]`
(clippy-only allows aside) — emit only what is used, or spell an
intentionally unread binding `_x`. The rules that keep it true:

- **One module tree.** The monolith, worker and gateway `main.rs` call into
  their library crate (`{lib_name}::server::run_server()`) instead of
  re-declaring every module; a re-declared tree compiled each module twice
  and made library-public items dead in the bin.
- **Imports follow the body.** The SeaORM repository emitter writes the body
  first and derives its `use sea_orm::{…}` list from it; Tera-rendered
  handlers, routers, query services, repository traits and CLI commands go
  through `codegraph_generate::rust_usage::prune_imports_by` (scope-aware: a
  fn-local `use` is checked against its block). `generated_import_used`
  knows the traits the generators import (`IntoResponse` ⇐
  `.into_response()`, `TransactionTrait` ⇐ `.begin()`, …) and never prunes
  any other `…Trait`/`…Ext` on a guess.
- **Unread bindings.** `rust_usage::underscore_unused_bindings` spells a
  parameter or `let` local its scope never names `_x` (handler + CLI
  output); only a textual absence renames, so it cannot break a build.
- **Op-less entities** render no route helpers, a method-less
  `{Entity}QueryHandler` (`ddd/query_empty.tera`, same constructor), and an
  empty CLI command `match`; the repository impl carries only the include
  fetches the handler calls (one include gate,
  `resolve_include_paths_for_entity`).
- **Gates.** `service_ops_compile_gate` (via
  `driver::check_generated_output_warning_free`) and the default-suite
  `grafeo_e2e_tests :: grafeo_generated_code_compiles` FAIL on any
  `warning: \`pkg\` (…) generated N warning(s)` summary of a local package
  (manifest lints included). A new Rust-emitting generator's compile pin
  should use the warning-free check.
- **Recorded, not yet swept:** the cases-core (`cases/workflows/core/lib.tera`)
  `executor` module allow, the standalone
  `e2e/` Playwright crate's crate-level allow (#871 — the crate cannot build),
  and the remaining gates that still call the plain `check_generated_output`.

**Repository-plane error contract (issue #813).** The `{Entity}Repository<C>`
trait is provider-neutral, so its error type is ONE spelling shared by the
SeaORM impl and the cornucopia adapter:
`Box<dyn std::error::Error + Send + Sync>` — every trait signature, impl
signature and closure ascription in the plane. Both impls are
`#[async_trait]` (every method future `Send`), and a `?` in an `if let`
scrutinee or a `for` head holds its `Result` temporary to the end of the
whole statement, so a non-`Send` box is live across whatever the success
block / loop body awaits. The shape that turns a repository future `!Send`
is a cornucopia entity with a CONTAINED child collection (`contains VO[]`):
`find_by_id` reads the child rows inside the load's success block, `list`
and the design finders inside their row loops. PR #811's `db_err` returned
the non-`Send` box and every native check stayed green on a childless
fixture; a consumer's workers workspace failed `cargo check`. Two teeth:
`ddd::repository_error_type_tests` (node-free — every `dyn std::error::Error`
in the seven plane sources (`include_str!`) and anywhere under the plane's
directories (a run-time walk, so a split-off module cannot join unlisted)
is followed by ` + Send + Sync`; `db_err` maps
query results only; the as-json `find_tree` serialization error has its own
`SERIALIZATION_ERROR_MAP`) and the `worker_wasm_compile_tests` #813 leg
(above). Consumer note: a HAND-WRITTEN impl of a generated `*Repository<C>`
trait must spell the Send + Sync box in every method signature or it stops
implementing the trait — generated code only needs a regenerate. Known gap:
no compile pin reaches the cornucopia as-json `find_tree` arm
(`hierarchy_field` + `tree_include`); it is string-pinned only.

## UX Rules (#286 ux-rules branch)

Codified UX rules for generated UIs ("form follows data"): a ux-rules TOML
document (built-in `ux-default` pack, optionally shadowed by a project
file via `--ux-rules <file>`) plus Pass-1 dimension inference resolve into
a per-entity `UxPlan`; the entity UI pipeline and the IFML pipeline both
render it. Four passes: dimension inference → rules/ordering → action
tiering → invisible-UI visuals, plus a sort plane (`?sort=` allow-list)
and advisory diagnostics (money hints, timeline suggestions, overflow
accounting — printed as `warning: ux-rules: …`, never fatal). Timeline
rendering is strictly opt-in via `[[collection]] display = "timeline"`.
Full reference, the 34-row #286 traceability table, testid contract, and
the deferred ledger: `docs/ux-rules.md`.

| Module | Role |
|---------|------|
| `crates/codegraph-config/src/ux/` | Config plane: `dimension.rs` (8 kebab dimensions), `presentation.rs` (Display/Align/FormatConfig/ToneMap), `rule.rs` (ColumnRule/CollectionRule/ActionRules + `glob_match`), `mod.rs` (strict parse with `[[column]] #N`-attributed errors + hint lines, `BUILT_IN_UX_PACK`, `merge`), `packs/ux_default.toml` (en-NZ/NZD pack, doubles as the key reference) |
| `crates/codegraph-generate/src/ux/` | `dimension.rs` (Pass 1 ordered decision list), `plan.rs` (`build_ux_plan`, `column_order`, `ids` testid consts), `diagnostics.rs`, `sort.rs` (`resolve_ux_sort_plan`) |
| `crates/codegraph-generate/src/ui/page.rs` | `resolve_ux_context` — plan → list-page context; `crates/codegraph-generate/templates/ui/{list_page,_ux_cell,list_timeline,child_section}.tera` render it |
| `crates/codegraph-generate/src/ifml/route_generator/` | `resolve_column_ux` (lookup tier > rules > pack > inference), `resolve_generation_ux`, `TableLayout::Timeline`, event tiering; `crates/codegraph-generate/templates/ifml/svelte/page.tera` |
| `crates/codegraph-generate/src/api/handler.rs` + `ddd/repository_emitter/query_search.rs` | `?sort=`/`?order=` validation (allow-list 400s) + quoted ORDER BY with `, id ASC` tiebreaker |
| `crates/codegraph-generate/src/ui/e2e_test/` (11 families + `pom_ctx.rs`), `crates/codegraph-generate/src/ifml/e2e_test/` (`ux_plans.rs`, spec assembly, `pom.rs`/`pom_render.rs`/`kernel.rs`) | `{seg}.ux.test.ts` / `{view}.ux.spec.ts` emitters (per-feature gated blocks) + the POM emitters (below) |

Flag plumbing: `ux_rules = true` under `[features]` in profiles.toml
(default/ui/fullstack/ci ON; non-bool is a hard error) →
`BuildPlan.ux_rules`; `--ux-rules <file>` CLI on generate/run/ifml-generate
wins over the profile flag (missing file = hard error; plan-less runs
still honor it); resolved into `GeneratorOpts.ux_rules` +
`ProjectConfig.ux` (templates read `project.ux.*`). `codegraph init`
scaffolds `ux_rules = true`. Selector semantics: first-match-wins,
project-ahead-of-pack; `dimension` is payload (not selector) on rules
carrying a classification/pg_type/name_pattern selector, and an override
cancels the column's money hint.

Byte-identity contract: flag off ⇒ no plan, no ux context keys, no sort
surface, no ux spec files — pinned by committed pre-feature tree snapshots
(`UX_RULES_BLESS=1` rebless, rev/path/hex normalization). Since the POM
(#316/#317) the snapshots INCLUDE the test-infra files (kernel + page
classes) — flag-off output is unchanged *modulo* those reviewed files;
every rebless carries an enumerated diff. Gates:

```bash
cargo test -p codegraph --test ux_rules_tests                 # 18, node-free PR-CI net
cargo test -p codegraph --test ux_rules_byte_identity_tests   # 4, the canary
cargo test -p codegraph --test ui_e2e_test_tests              # 23, ux spec gating
cargo test -p codegraph --test ifml_codegen_gate -- --ignored --nocapture  # nightly, ux-ON fixture + `ux` category
```

POM (Playwright Object Model, #315–#318): every generated spec drives the
UI through an emitted page-object layer — zero raw testids in spec
bodies. Entity side (`ui-e2e-test` generator): kernel
`ui/tests/generated/_support/pom.ts` (from `templates/ui/test/_pom_kernel.tera`,
emitted once per run by the first spec-emitting entity) + per-entity
`ui/tests/generated/{domain}/{seg}.page.ts` (from `templates/ui/test/page.tera`),
imported by all 11 `{seg}.{family}.test.ts` families. IFML side
(`ifml-e2e-test` generator): Rust-built kernel
`tests/pages/support/{base-page,ux-table}.ts` (`ifml/e2e_test/kernel.rs`,
surface parity with the entity kernel pinned by a unit test) + per-view
`tests/pages/{view-kebab}-page.ts` (`ifml/e2e_test/pom.rs` plan →
`pom_render.rs`), imported by every `{view}.spec.ts`/`.workflow.spec.ts`/
`.ux.spec.ts`. Emission is **spec-infra gated, never ux-flag gated**
(entity: any-op entities; IFML: any view with payloads); removed
views'/entities' page classes are swept by the next regeneration (T4 pin).
The kernel contract (`BasePage`/`UxTable`: chips/sort/overflow
menu/copy/timeline/Intl mirrors/zebra-inactive) is the test-object
lowering of the ux plane; IFML page classes build from the same
resolution the route generator renders from (`ComponentSelectors`,
`workflow_for_entity`, `html_input_for_dsl` typed fills). IFML POM specs
run live in the nightly gate (T3); the entity POM is pin/snapshot-verified
plus a typecheck over the regenerated review fixture
(`grafeo_e2e_tests -- grafeo_candidate_inspect_output`, then tsc over
`ui/tests/generated/`) — live entity-app e2e runs belong to consumer
projects. Canonical testid table + POM surface map: `docs/ux-rules.md`
§5–§6.

Adding a new rule: (1) dimension/display vocabulary if needed
(`codegraph-config/src/ux/`, closed kebab set), (2) pack default in
`ux_default.toml`, (3) Pass-1 inference branch or rule selector/payload in
`codegraph-generate/src/ux/`, (4) BOTH emitters (entity templates + IFML
`page.tera`), every new block ux-gated so flag-off stays byte-identical,
(5) `{seg}.ux.test.ts` assertion + Rust pin in `ux_rules_tests.rs`,
(6) new ux capability ⇒ consider its POM surface + spec assertion (a
`UxTable` kernel method and/or a page-class section — specs assert
through the page objects, never raw testids),
(7) gate category in `ifml_codegen_gate.rs`.

## gRPC Code Generation

### Overview

Four gRPC generators produce `.proto` files and tonic-based Rust server code alongside the existing REST API. JSON Schema drives the data model; gRPC generators read the same Grafeo graph as the REST generators.

### Generators

| Generator | Kind | Output |
|-----------|------|--------|
| `grpc_proto` | Entity | `proto/{domain}/{module}.proto` — messages + service definition |
| `grpc_service` | Entity | `src/api/grpc/{module}_grpc.rs` — tonic server impl + `From` conversions |
| `grpc_router` | Domain | `src/api/grpc/{domain}_router.rs` — service registration |
| `grpc_scaffold` | Global | `proto/shared.proto`, `src/api/grpc/mod.rs`, shared conversion helpers |

### Architecture layers

| Layer | Location | Notes |
|-------|----------|-------|
| **Type mapping** | `crates/codegraph-generate/src/grpc/proto_type.rs` | Maps `RefClassificationKind` → proto/tonic types. 34 unit tests |
| **Proto context** | `crates/codegraph-generate/src/grpc/proto_context.rs` | Queries graph, builds messages (entity + CRUD + search + tree + transition) |
| **Proto generator** | `crates/codegraph-generate/src/grpc/proto.rs` | `GrpcProtoGenerator` — renders `proto_message.tera` + `proto_service.tera` |
| **Service generator** | `crates/codegraph-generate/src/grpc/service.rs` | `GrpcServiceGenerator` — renders `server_impl.tera` + `conversions.tera` |
| **Router generator** | `crates/codegraph-generate/src/grpc/router.rs` | `GrpcRouterGenerator` — renders `domain_router.tera` |
| **Scaffold generator** | `crates/codegraph-generate/src/grpc/scaffold.rs` | `GrpcScaffoldGenerator` — shared proto + `mod.rs` + conversion helpers |
| **Templates** | `crates/codegraph-generate/templates/grpc/` | 6 Tera templates (proto, service, shared, conversions, server impl, router) |
| **Build integration** | `crates/codegraph-generate/templates/scaffold/build_rs.tera` | Conditional proto compilation via `tonic_build`. Generates both server AND client code |
| **Profile control** | `profiles.toml` | `grpc_backend = true` feature gates the 4 generators |

### Field numbering strategy

- `id` = field number 1
- Entity properties = sequential field numbers starting at 2
- `created_at` = 998, `updated_at` = 999 (synthetic timestamps)

### Codelist enum threshold

- `InlineEnum` → proto `enum`
- `CodelistReference` with ≤20 values → proto `enum`
- `CodelistReference` with >20 values → proto `string`

### Proto compilation

The generated `build.rs` walks the `proto/` directory tree and compiles all `.proto` files via `tonic_build`:

```rust
tonic_build::configure()
    .build_server(true)
    .build_client(true)
    .compile(&protos, &includes)   // includes = ["proto", <well-known-types include>]
```

Setting `build_client(true)` causes tonic to auto-generate typed client structs (`{Entity}ServiceClient<T>`) — zero additional codegen needed.

### Well-known types + cross-package references (issue #793)

Two emission rules keep the generated protos **compilable** under a distro
protobuf (`libprotoc 3.21.12`) — the first real execution of
`grpc_compile_tests` found both:

- **Cross-package references are package-qualified.** `shared.proto` declares
  `package shared;`, so a domain proto must spell `shared.FilterClause`
  (ListRequest `filters`) and `shared.SearchResult` (the semantic-search
  method's return), never the bare names. Bare names only resolve inside the
  *current* package.
- **Every well-known-type slot emits its import.** Message fields collect
  theirs through `proto_type_from_field` (`google/protobuf/timestamp.proto`,
  `struct.proto`), but SERVICE method input/output slots are assembled
  independently: `push_well_known_imports` (proto_context.rs) maps
  `google.protobuf.X` → `google/protobuf/{snake(X)}.proto` and pushes it, so
  the `Delete` method's `google.protobuf.Empty` return always carries
  `import "google/protobuf/empty.proto";`. A missing import is NOT an
  include-path problem — `-I` cannot fix it.

**Consumer include-path contract.** The emitted `build.rs` must put the
protobuf well-known-types include dir on `tonic_build`'s include slice beside
`proto`: `PROTOC_INCLUDE` wins, then `/usr/include`, then
`/usr/local/include` — the first candidate containing
`google/protobuf/empty.proto`. A distro protoc ships the WKTs only under that
dir, so without it a consumer app fails with
`"google.protobuf.Timestamp" is not defined`. (`scaffold/build_rs.tera`,
pinned by `scaffold::generator::tests::
grpc_build_rs_puts_the_well_known_types_include_on_the_compile_path`.)

**The compile gate's skip is LOUD and RECORDED.** `grpc_compile_tests`
renders the REAL `shared.proto` (the `proto_shared.tera` template — a
hand-written stub was the same source-of-truth drift the bug was) and passes
the discovered WKT include as a second `-I`. It skips only when `protoc` is
absent or no WKT include is found, and each path prints
`SKIPPING grpc_compile_tests: <reason>` on stderr. The old silent `return`
counted as `ok` and masked both defects on every machine without protoc —
including CI's `test` job, which installs no protobuf-compiler
(`grep -rn protoc .github/workflows/` is empty). Wiring protoc into CI is a
recorded follow-up; until then a green CI run of this test means "skipped",
not "compiled".

**tonic 0.14 codegen (fixed in the dependency sweep).** The emitted
`build.rs` uses `tonic_prost_build::configure()…compile_protos(&protos,
&includes)` with `tonic-prost-build = "0.14"` as the build dependency, and
the app depends on `tonic-prost` + `prost`/`prost-types` 0.14 (the `grpc`
feature enables all four). The gRPC plane still has no compile pin (no
`cargo check` of emitted grpc Rust — the build needs protoc); the unit pin
is `scaffold::generator::tests::grpc_build_rs_puts_the_well_known_types_include_on_the_compile_path`.

### Dependency graph

```
ProtoContext (context builder)
    │
    ▼
proto_type_from_field() (type mapping)
    │
    ▼
GrpcProtoGenerator → .proto files (messages + service)
    │
    ▼
GrpcServiceGenerator → .rs files (server impl + conversions)
    │
    ▼
GrpcRouterGenerator → domain router (service registration)
    │
    ▼
GrpcScaffoldGenerator → shared.proto + mod.rs + convert.rs
    │
    ▼
ScaffoldGenerator integration → build.rs + Cargo.toml (has_grpc flag)
```

## Test Framework

A composable, output-type-agnostic test harness lives at `crates/codegraph/tests/test_framework/`.

### OutputValidator trait

```rust
pub trait OutputValidator: Send + Sync {
    fn name(&self) -> &str;
    fn validate(&self, files: &[GeneratedFile], work_dir: &Path) -> Result<(), Vec<String>>;
}
```

### Built-in validators

| Validator | Checks | Reusable for |
|-----------|--------|-------------|
| `SnapshotCollector` | Collects files into a map for manual assertion | All generators |
| `FilePresenceValidator` | Required files exist | All generators |
| `StringPatternValidator` | Content contains/avoids patterns | All generators |
| `ProtoCompileValidator` | `protoc` compilation (skipped if absent) | Proto output |

### Usage

```rust
#[path = "test_framework/mod.rs"]
mod test_framework;

let test = GeneratorTest {
    db: &engine,
    config: &config,
    tera: &tera,
    output_dir: temp_dir.path(),
    validators: vec![
        Box::new(FilePresenceValidator::new("proto_check", vec!["proto/recruiting/candidate.proto".into()])),
    ],
};
let files = test.run().expect("generation failed");
```

## VS Code Extension

### Location & Structure

```
codegraph-vscode/
├── package.json                    # Extension manifest
├── src/
│   ├── extension.ts                # Activation entry point
│   ├── commands/register.ts        # 4 commands
│   ├── lsp/client.ts               # LSP client (dynamic import)
│   ├── server-manager.ts           # Process lifecycle
│   ├── completion/providers.ts     # Completion provider
│   ├── status-bar.ts               # LSP status indicator
│   └── webview/
│       ├── panel.ts                # WebView panel manager
│       ├── parser.ts               # Lightweight JS IFML parser
│       └── sync.ts                 # Model types + sync protocol
├── webview/                        # SvelteFlow diagram app
│   ├── package.json                # Svelte, @xyflow/svelte, Vite
│   ├── vite.config.ts              # IIFE build → dist/webview/
│   └── src/
│       ├── App.svelte              # Main SvelteFlow canvas
│       ├── main.ts                 # mount(App, #root)
│       ├── types.ts                # IFML model types
│       ├── sync.ts                 # SyncClient (acquireVsCodeApi)
│       ├── nodes/                  # Custom node components
│       │   ├── ViewContainerNode.svelte
│       │   ├── ViewComponentNode.svelte
│       │   ├── EventNode.svelte
│       │   └── ActionNode.svelte
│       ├── edges/
│       │   ├── NavigationFlowEdge.svelte
│       │   └── DataFlowEdge.svelte
│       ├── palette/Palette.svelte  # Element toolbox
│       └── property-sheet/PropertySheet.svelte
├── grammar/                        # Tree-sitter grammar for IFML
│   ├── grammar.js                  # 54 grammar rules
│   └── queries/                    # SCSS queries
├── syntaxes/                       # TextMate grammar fallback
├── test/                           # VS Code extension tests
└── dist/webview/                   # Built SvelteFlow bundle
```

### Key VS Code extension facts

- **Import caveat**: `vscode-languageclient` uses dynamic `import()` to avoid
  `require()` failure in the packaged VSIX (which excludes `node_modules/`).
  `LspClient` is imported via `await import('./lsp/client')` in `extension.ts`.
- **CSP**: The WebView HTML uses `default-src 'none'; style-src <cspSource> 'unsafe-inline';
  script-src 'nonce-<nonce>' 'unsafe-eval'; img-src <cspSource> data:;`
- **Mount target**: `main.ts` mounts to `document.getElementById('root')!`.
- **Message flow**: WebView sends `sync/ready` on load → extension sends
  `sync/modelUpdate` with parsed IFML model.
- **SvelteFlow**: v1.5 uses named exports (`{ SvelteFlow }` not default).
  Requires `bind:nodes` / `bind:edges` for Svelte 5 two-way binding.
- **Vite build**: Uses `define: { 'process.env': {} }` to fix `process is not defined`
  error from `@xyflow/svelte` dependencies.
- **@xyflow/svelte**: ^1.5.2, Svelte 5.56.0, Vite 6

### Build & install

```bash
cd codegraph-vscode
npm run build:webview      # builds SvelteFlow → dist/webview/
npm run compile             # compiles TypeScript → out/
npx vsce package            # creates .vsix
code --install-extension codegraph-ifml-0.1.0.vsix --force
# Reload VS Code completely
```

### Testing

```bash
npm run test:compile        # compiles test files → out/test/
npx tsx test/run.ts         # runs VS Code extension tests
# Or from development path:
npx tsx test/run-vsix.ts    # tests against installed VSIX
```

Tests verify: extension activation, command registration, ifml language ID,
`.ifml` file recognition. 4 tests, all passing.

## VS Code Commands

| Keybinding | Command | When |
|------------|---------|------|
| `Ctrl+Shift+I` | `ifml.openDiagram` | Any editor (shows error if not .ifml) |

Commands: `ifml.openDiagram`, `ifml.validate`, `ifml.generate`, `ifml.refreshLsp`

## LSP Server

### Location

`crates/codegraph/src/lsp/` — Rust binary `codegraph lsp`

```bash
cargo run -- lsp --schemas schemas/ --classifier classifier.toml --config domains.toml
```

### Test coverage

- 5 LSP server tests (initialize, diagnostics, completions, notification)
- Tests use `lsp_server::Connection::memory()` + `tokio::spawn`

## Testing

Template mutation experiments need a fresh embed — on a pre-#718 checkout run
`touch crates/codegraph-generate/build.rs` before trusting a red or green
result (see "Template Overrides → Embedding watch").

A gate that keeps a persistent output directory must, at run start, sweep the
files the previous generation produced (keep the build cache) or key discovery
on content (#694) — never `--test-threads=1`. The build/install cache must live
OUTSIDE the swept tree or be stash-renamed around the wipe, and a hand-authored
artifact riding a swept tree must be re-seeded by the gate after regeneration (a
`post_generate` hook), never snapshot-restored — restoring the pre-wipe
directory resurrects an older generation's numbered contracts. Two paths sharing
one tree share a serialized provision (a cross-process lock), not a thread
count. Shared helpers + their pins: `tests/gate_reset.rs`,
`tests/review_fixture_gate.rs`. **The other half of the cache rule is CI**:
the events-producer gates reclaim their OWN build cache once their result
is determined — `gate_reset::reclaim_build_cache_on_ci` (a no-op locally,
so a warm re-run stays warm): the runner is ephemeral, `rust-cache` would
only ship the gigabytes, and the lane's LATER gates need the disk (#842 —
the ops lane's design-invariant gate died of `No space left on device`
behind two more app-building gates). The helper is there for any
app-building gate; the ops lane's other gates have not adopted it yet (a
recorded follow-up). That job also runs `free-disk-space` like the `test`
job, keeping the docker images its Supabase service container and the
media gate's RustFS pull need.

```bash
# Rust tests
cargo test --workspace                    # all tests (969+)
cargo test -p codegraph -- lsp            # 26 LSP server tests
cargo test -p codegraph --test ifml_e2e_tests  # 8 E2E tests
cargo test -p codegraph-generate --lib -- ifml  # 34 IFML generator tests
cargo test -p codegraph --test init_tests # project lifecycle integration tests

# Dialect tests
cargo test -p codegraph-generate --lib -- db::dialect  # 12 dialect unit tests

# gRPC tests (all levels)
cargo test -p codegraph-generate --lib -- grpc     # 34+ unit tests
cargo test -p codegraph --test grpc_snapshot_tests  # Level 2: Insta snapshots
cargo test -p codegraph --test grpc_compile_tests   # Level 3: protoc compilation

# Profile smoke tests (includes gRPC profile validation)
cargo test -p codegraph --test profile_smoke_tests

# Generated integration testing (#463) — node-free PR-CI pins
cargo test -p codegraph --test hurl_contract_tests    # 2, hurl golden + [hurl] manifest coupling
cargo test -p codegraph --test ifml_auth_setup_tests  # 5, auth.setup/personas/auth specs/journeys/POM

# Media plane runtime gate (#695 Stage 1, #795) — boots RustFS in docker + builds
# and boots the generated app for the r2 AND s3 provider rows; needs docker
# (image pulled), curl >= 8, psql, and the Supabase postgres image. CI's
# `test-ops-integration` job.
cargo test -p codegraph --test media_runtime_tests -- --ignored --nocapture

# pherolang pin migration gate (node-free, DB-free, <1s): every fixture
# compiles through the production front doors (`.mox` as one union per group,
# `.ddd`/`.evt` via read_and_compile_*, `.ifml` via compile_and_check_ifml).
# `ddd/invalid.ddd` is the one expected failure (the aggregate-boundary rule).
# Re-run this FIRST on any `phero-*` rev bump; goldens re-bless with
# DDD_GOLDEN_BLESS=1 / EVT_GOLDEN_BLESS=1.
cargo test -p codegraph --test pherolang_fixture_sweep

# Compile-pin policy (#551) — node-free PR-CI pins (scratch-crate cargo check)
cargo test -p codegraph --test mox_plane_compile_tests   # 3, mox plane native + wasm32 (#517)
cargo test -p codegraph --test repository_compile_tests  # 5, SeaORM repository impl + design finders + media DTO/repository (#719)
cargo test -p codegraph-generate --lib -- ddd::repository_emitter  # crud emitter goldens (22 trees, exact bytes) + KATs (#763)
cargo test -p codegraph --test cornucopia_include_compile_tests  # #781 P1 cornucopia include plane (#551 pin, stubbed cornucopia-queries)
cargo test -p codegraph --test command_compile_tests     # 1, command/query + dispatcher + hooks types
cargo test -p codegraph --test case_runtime_compile_tests  # 1, the emitted case plane compiles against cmmn-rs and STARTS both owned cases (#873, #872 B1)
cargo test -p codegraph --test case_core_wasm_compile_tests -- --ignored  # 1, the edge engine stack (cmmn-rs + phero-backend-dmn) builds for wasm32 on one dsntk (#936)

# Template-owned TypeScript type-check gate (#900) — ignored, needs node+npm:
# tsc --noEmit --strict over the emitted POM tree (testid_module on) and the
# IFML page's money declaration (`UX_MONEY_OPTS: Intl.NumberFormatOptions`;
# the POM narrows `field(name)` into the typed testids union).
cargo test -p codegraph --test ui_typecheck_gate -- --ignored --nocapture

# Committed review fixture drift pin (#747) — node-free PR-CI; holds the
# committed `crates/review/generated-candidate` bytes to the flag-OFF
# recipe's output. A stale tree, a wiped whitelisted tree, or a
# machine-path dep fails here instead of surfacing as an unexplained dirty
# tree in a later session. Refresh: `cargo test -p codegraph --test
# review_fixture_drift_tests -- --ignored --nocapture
# regenerate_committed_fixture_in_place`, review the diff, commit it
# enumerated.
cargo test -p codegraph --test review_fixture_drift_tests

# Ops harness tests (codegraph-ops + ops generator)
cargo test -p codegraph-ops            # 238 harness tests (suites, proc, db, migrate, ext, metrics, doctor, bundle, registry, freshness, results)
cargo test -p codegraph --test ops_generator_tests  # 7 tests + 1 ignored compile test (manifest + testkit emission, OpsConfig::load contract)
cargo clippy -p codegraph-ops --all-targets         # must be warning-free

# Ignored integration tests (run in CI's test-ops-integration job with the
# Supabase postgres image — issue #708)
cargo test -p codegraph-ops --test db_integration -- --ignored --nocapture   # needs DATABASE_URL (default postgres://postgres:postgres@localhost:5432/postgres)
cargo test -p codegraph --test ops_generator_tests -- --ignored --nocapture  # slow: compiles the emitted testkit crate
cargo test -p codegraph --test worker_wasm_compile_tests -- --ignored --nocapture  # #550: worker plane wasm32 gate (needs the wasm32-unknown-unknown target; DB-free — stubbed cornucopia-queries)
cargo test -p codegraph --test hooks_cornucopia_runtime_tests -- --ignored --nocapture  # #518: the generated cornucopia create path fires hooks + Abort rolls back over real Postgres
cargo test -p codegraph --test events_producer_live_gate -- --ignored --nocapture  # #820b: the SeaORM monolith publishing leg over real HTTP (publish / rollback / replay); needs hurl
cargo test -p codegraph --test events_producer_workers_runtime_tests -- --ignored --nocapture  # #842: the worker crate's cornucopia command path publishes, rolls back and replays over real Postgres (node-free pin: same binary, no flags)
cargo test -p codegraph --test error_mapping_runtime_tests -- --ignored --nocapture  # #828: the emitted error plane classifies by SQLSTATE (P0403/42501 → 403, 23505 → 409, 23503/23502/23514 → 422, 42P01 → 500) over real Postgres
cargo test -p codegraph --test cornucopia_include_runtime_tests -- --ignored --nocapture  # #781 P1: the generated include SQL as app_user under the RLS session bundle (tenancy + soft delete)
cargo test -p codegraph --test review_api_suite -- --ignored --nocapture     # live acceptance gate: fixture regen + testkit api + pool mode + authz over HTTP

# Full pipeline integration (requires protoc)
cargo test -p codegraph --test grafeo_e2e_tests -- grafeo_all_entity_generators_produce_output_for_candidate

# VS Code extension tests
cd codegraph-vscode
npm run test:compile
npx tsx test/run.ts

# E2E pipeline
cargo run -- run --schemas /tmp/ifml-e2e/schemas \
  --classifier /tmp/ifml-e2e/classifier.toml \
  --config /tmp/ifml-e2e/domains.toml \
  --ifml-files /tmp/ifml-e2e/app.ifml \
  --output /tmp/ifml-e2e/output
```

Local full-suite runs MUST mirror CI's `RUSTFLAGS: -C debuginfo=0`
(set at workflow level in `.github/workflows/ci.yml`):
`RUSTFLAGS="-C debuginfo=0" cargo test --workspace`. Without it every
test binary links with full debuginfo (~3.6 GB each across ~200 test
targets — a 294 GB target dir and hours of linking). Per-crate runs
(e.g. `cargo test -p codegraph-generate --lib mox_expr`) are cheap
either way; the flag matters for workspace-wide builds.

## Driver layout (issue #780)

`crates/codegraph/src/driver.rs` is a public FACADE only (`pub use` of
`RunArgs`, `IfmlGenerateArgs`, `RunOutcome`, `ClassifyFormat`, `run`,
`run_with_graph_cache`, `ifml_generate`, `generate`, `classify`,
`check_generated_output`, `run_args_fields`/`RunArgsField`, the group
structs `SourceArgs`/`GenerationArgs`/`ExecutionArgs`, the model-source
notices).
Implementation lives in `driver/`: `workflows/{run,ifml,generate,classify}.rs`
orchestrate; each stage has one home — `config_files` (domains.toml,
classifier.toml, sibling config, ext-points/manifests), `graph_cache`,
`profile` (run + IFML-only plan/ProjectConfig resolution, the rev chain),
`ingestion/{models,designs,ifml,classification}`, `generation`,
`validation`, `post_generation`, `diagnostics`. Shared-behaviour rule: IFML
ingestion (`ingestion::ifml::ingest_ifml_files`) and entity classification
(`ingestion::classification::{classify_domains,
apply_entity_classification}`) have exactly ONE implementation each — `run`,
`ifml_generate` and the `classify` report all call them (`classify` runs the
same domain-plane passes as `run`, with `PassLog::Quiet` so its stdout stays
the report). A new DSL adds its pass to the right `ingestion` module and its
files to `SourceArgs` (which the graph-cache hash and the ingest passes take
as it is); it never re-implements a stage in a workflow.

**`RunArgs` is grouped by stage (issue #885, BREAKING for wrappers)**: the
required `config_path` + `output` stay top-level, and every optional input
lives in the group of the stage that reads it — `sources: SourceArgs` (model
and design files; it replaced the internal `ModelSources`),
`generation: GenerationArgs` (templates, IFML targets/mappings, ux rules,
extension points, integration manifests; `prepare_generation` takes it
whole) and `execution: ExecutionArgs` (profile, variant, profiles path,
rev, `no_post_gen`, `check`). Each group has a `Default`
(`ExecutionArgs` selects the `default` profile) and `RunArgs::new(config,
output)` fills all three, so callers write `SourceArgs { mox_files: &m,
..Default::default() }`. One `macro_rules! run_args` in `driver/args.rs`
declares the structs AND `run_args_fields()` (`RunArgsField { group,
name }`, declaration order, names unique across groups) — no `Debug`
parsing. **Consumer migration**: a wrapper rendered before #885 no longer
compiles; re-render it with `codegraph init --force` (or move each field
into its group by hand); `run_args_field_names()` became
`run_args_fields()`. Pinned by `driver::args` tests and `wrapper_drift_tests`.
Explicit pipeline-context types (#885 item 3) are parked: revisit when a
new DSL forces the same backend + domain config + classifier config + build
plan through three or more stage signatures.

## Pipeline commands

```bash
# Full pipeline: ingest + classify + generate
cargo run -- run --schemas <dir> --classifier classifier.toml \
  --config domains.toml --output <dir>

# With IFML DSL files
cargo run -- run --schemas <dir> --classifier classifier.toml \
  --config domains.toml --ifml-files app.ifml --output <dir>

# Classify only (show entity/VO decisions)
cargo run -- classify --schemas <dir> --classifier classifier.toml \
  --config domains.toml

# Scaffold a new consumer project (interactive when NAME omitted)
cargo run -- init my-app --codegraph-path ~/git/codegraph

# Validate an existing consumer project
cargo run -- doctor --config domains.toml --schemas schemas \
  --classifier classifier.toml --profiles-config profiles.toml

# Grow an existing project with a new domain
cargo run -- add domain billing
```

## Project Initialization (init / doctor / add domain)

### Overview

`codegraph init [NAME]` scaffolds a consumer monorepo. `codegraph doctor`
validates the result, and `codegraph add domain <name>` grows it. Init is
**mox-first**: the scaffold emits `model/<domain>.mox` per domain and NO
`schemas/` directory or `classifier.toml` (JSON interop is documented via
`import schema` / `codegraph migrate`). The scaffold is generated from the
Tera templates in `crates/codegraph-generate/templates/project/` (see
"Templates & context" below).

### Scaffolded file tree

38 outputs by default (`--domains common`): 37 fixed files (14 project
files + the pnpm workspace + the 22 vendored UI package files) + one
`model/<domain>.mox` per domain.

| File | Purpose |
|------|---------|
| `Cargo.toml` | Workspace: members `{name}-graph` + `ops/testkit`; codegraph crates as `git+rev` deps (or `path` deps with `--codegraph-path`); `exclude = ["generated"]` |
| `{name}-graph/Cargo.toml`, `{name}-graph/src/main.rs` | Wrapper binary: clap `Run`/`Classify`/`Generate`/`Doctor` calling `codegraph::driver`; `Run`/`Classify` take repeatable `--mox-files`, `--schemas`/`--classifier` are optional with no defaults |
| `model/{domain}.mox` | Starter mox model per domain (`{Domain}TodoListType` + `{Domain}TodoItemType`, `refers`-linked — the capitalized domain prefix keeps class names unique across packages, since multi-package models compile against ONE union namespace where bare names must be unambiguous); the primary model source. With `--rosetta`: `model/{domain}.rosetta` starters (namespace `{app_name}.{domain}`, one `<Pascal>Type` + `<Pascal>Status` enum) instead — no `.mox` |
| `domains.toml` | One entry per domain (label, schema_dir, postgres_schema); no `entities` key — mox is author-declarative |
| `profiles.toml` | Profile meta (`name`/`version`/`app_name`, `domain_types_base`) + feature flags (`ops_backend`, `grpc_backend`, `ifml_backend`, `has_admin_cli`, `database_target`, `persistence_provider`, `deployment_topology`) |
| `extension-points.toml` | Extension points config |
| `codegraph-ops.toml` | Seeded ops manifest with `mox_files = ["model/<d>.mox", ...]` (no `schemas_dir`/`classifier` keys; see "Ops Harness" section). With `--rosetta`: `rosetta_files = ["model/<d>.rosetta", ...]` instead |
| `ops/testkit/Cargo.toml`, `ops/testkit/src/main.rs` | Testkit workspace member |
| `hurl/health.hurl` | Health-check hurl file |
| `justfile` | Recipes: `generate`/`classify`/`doctor` (all `cargo run --release -p {graph}` — a debug graph binary makes a cold ingest ~40-50× slower, issue #895; the CI workflow's generate step likewise; pinned by `init_tests :: assert_graph_invocations_are_release`) (all pass `--mox-files model/<d>.mox` per domain), `api`, `e2e`, `full`, `clean`. With `--rosetta`: recipes pass `--rosetta-files model/<d>.rosetta` instead |
| `.gitignore` | Ignores `generated/` |
| `README.md` | Getting-started readme (mox-first quickstart + layout) |
| `.github/workflows/ci.yml` | CI workflow (generate job runs mox-first) |
| `pnpm-workspace.yaml` | pnpm workspace: `packages/*` + `generated/ui` (issue #18) |
| `packages/{ui,entities,common}/` | The generated UI's component packages, vendored as consumer-owned starters (`@{scope}/ui`: LoginPage/SignupPage/Dashboard/TeamSettings/ApiKeySettings + the Button/Input/Select form primitives the `ui-form` generator imports (#860); `@{scope}/entities`: EntityDescriptor/createEntityApi/EntityList/EntityDetail/EntityForm/TimeAgo; `@{scope}/common`: CodelistData) — see "UI component packages" below |

### Layout decisions

- **Rev pinning**: `crates/codegraph/build.rs` embeds the checkout's git rev
  at build time (`cargo:rustc-env=CODEGRAPH_GIT_REV`, exposed via
  `codegraph::rev::codegraph_rev()`). `init` uses it as the default `rev` for
  the workspace's codegraph deps, so the scaffold pins the exact codegraph
  revision that generated it. `--rev <sha>` overrides.
- **`--codegraph-path <dir>`**: switches all codegraph deps to local path
  deps (`{dir}/crates/...`) instead of `git+rev`, for local development.
- **`generated/`**: all generator output lands there; it is excluded from the
  workspace and gitignored. The wrapper binary and config stay in the repo.
- **Safety**: init refuses to overwrite existing files unless `--force`, and
  a path containment guard keeps writes inside the project dir.

### UI component packages (issue #18)

The generated SvelteKit app imports its auth/dashboard/settings routes,
entity shells, descriptors, detail-page `TimeAgo` and codelist data from
`@{scope}/ui`, `@{scope}/entities` and `@{scope}/common` (`workspace:*`
deps). Before #18 the scope was the hardcoded private `@crewbase` — no
non-crewbase project could `pnpm install` the generated UI.

- **Scope**: profile `meta.ui_package_scope` (`IdentityConfig.ui_package_scope`,
  templates read `{{ project.ui_package_scope }}`); default = kebab-case of
  `app_name` (plan-less runs: `app`). `IdentityConfig` serializes by hand so
  the `project` map always carries the RESOLVED scope. An explicit value
  that is not an npm scope is a hard `Error::Config` before any tree is
  written (`validate_ui_package_scope`); doctor fails on it too.
- **Vendoring**: `codegraph init` writes the scope into profiles.toml and
  renders `project/packages/**` (+ `project/pnpm_workspace.tera`) — Svelte 5
  starters typed to what the templates actually pass (`EntityDescriptor` is
  the `descriptor.tera` shape). `context::ui_package_templates()` is the one
  list; the entity gate renders it too. Consumer-owned after init.
- **No private scope in templates (#860)**: the `ui-form` generator
  (`ui/cosmos_entity_form.tera`, in no shipped profile) imports
  `Button`/`Input`/`Select` from `@{{ project.ui_package_scope }}/ui`
  (vendored starters), never `@community-os/ui`. Pins:
  `ui_package_scope_tests::no_ui_template_hardcodes_a_private_package_scope`
  (scans `templates/**`; `emdash/` excluded — those templates build a
  plugin FOR the community-os host, whose `@community-os/sdk` /
  `emdash-common` are its published contract) +
  `ui_form_imports_only_what_the_vendored_ui_package_exports`.
- **Crewbase** (now its own consumer project) keeps its packages by setting
  `ui_package_scope = "crewbase"`.
- **Doctor**: one advisory WARN (`init/ui_packages.rs`) when the plan builds
  `ui_scaffold` and `packages/{ui,entities,common}/package.json` is missing
  or not named `@{scope}/…`.
- **Fresh-init UI build (#858, FIXED)**: the scaffold emits `ui/tsconfig.json`
  if-absent (kit-3 `$app/tsconfig` shape), the codegraph-owned
  `array-field`/`date-range-field` components (beside
  `structured-wrapper-field`; POM testid contract `{id}-row-{i}`/
  `{id}-add-btn`/`{id}-remove-{i}` and the sr-only `{id}-value` half-open
  range literal), and `SHADCN_PRIMITIVES` names every primitive the pages
  import (`alert`, `field`, `native-select`, `spinner`, `switch`, `tabs`,
  `textarea` were missing). The shadcn primitives stay the documented
  `PRIMITIVES.md` consumer step; `scaffold::tests::
  every_template_ui_import_is_a_primitive_or_codegraph_owned` scans
  `templates/ui/**` so an import can never ship without its install entry
  (`CODEGRAPH_OWNED_COMPONENTS` is the emitted half). The entity gate no
  longer stubs the two components. The stub-free nightly lane
  `fresh_init_ui_gate` (ignored, `entity-gate.yml`) runs init → generate →
  `pnpm install` → the PRIMITIVES.md shadcn-svelte install → `vite build`;
  it gates the BUILD, not svelte-check (a fresh tree still carries
  type-only findings: the G1 `$env` move, `Record` casts in list pages, a
  ux-spec `columnValues` call the page class lacks).
- The `ui-shell` plan-name mismatch is
  FIXED (#859), and since #897 `ui-shell` is RETIRED for good: its
  top-level route tree resolves to the same URLs as `(app)`, so SvelteKit
  refuses the project. No run constructs it (profiled or plan-less); a
  profile may still name it (`profile::RETIRED_GENERATORS` keeps old
  profiles parsing) but `BuildPlan` drops it with a warning and `codegraph
  doctor` WARNs naming it (`init/retired_generators.rs`). The pipeline also
  hard-errors when two emitted `+page.svelte` files map to one route once
  `(group)` segments are stripped (`quality_gates::check_route_uniqueness`)
  — a "0 errors" run can no longer hand SvelteKit a conflicting tree. Generator
  names compare `-`/`_`-insensitively in `BuildPlan::has_*_gen`
  (`profile::plan::same_generator`) — the mismatch had also silently dropped
  `playwright-entity`, `playwright-global` and `ui-domain-layout` from every
  profile run. `ui-domain-layout` now runs, and so does the
  `playwright-entity` / `playwright-global` pair (the Rust POM fixture crate,
  emitted as the standalone non-member `e2e/` crate) — re-enabled by #863
  once migration numbering stopped depending on non-migration output:
  `pipeline.rs::write_entity_results` advances the entity migration sequence
  for files under `migrations/` ONLY, so adding or removing any
  non-migration entity output can never renumber a migration (pin:
  `pipeline::migration_numbering_tests`). The fix renumbered every tree's
  entity band once; the boot runner's rename adoption (see "Migration
  tracking") keeps that from re-applying anything. Known follow-up: the
  emitted crate pins `playwright = "0.0.20"`, whose build script downloads
  its driver from the retired `playwright.azureedge.net` CDN, so no compile
  pin can run (#551 runtime substitute: none yet — tracked in #871).
  Pinned by `registry.rs::charts_capability_audit`
  (every Entity/Domain/Global capability, listed by its VERBATIM name, is
  built).
- Gates: `cargo test -p codegraph --test ui_package_scope_tests` (vendoring,
  the import→export parity pin over a real init+generate tree, the override,
  the invalid-scope refusal, the doctor WARN) + `entity_codegen_gate`
  (svelte-check/vite build against the REAL vendored packages).

### Subcommand reference

#### `codegraph init [NAME]`

`NAME` prompts interactively when omitted.

| Flag | Default | Meaning |
|------|---------|---------|
| `--output <dir>` | `./{name}` | Parent dir to create the project in |
| `--domains a,b` | `common` | Comma-separated domain names |
| `--database-target` | `postgres` | DB dialect (`postgres`/`sqlite`) |
| `--persistence-provider` | `sea_orm` | `sea_orm`/`cornucopia` |
| `--deployment-topology` | `monolith` | `monolith`/`workers` |
| `--grpc`, `--ifml` | off | Enable gRPC / IFML features in `profiles.toml` |
| `--rosetta` | off | Rosetta-first scaffold: `model/<domain>.rosetta` starters (sigil parse+lower+resolve-verified before write) instead of `.mox`, `rosetta_backend = true` in `profiles.toml`, `rosetta_files` in the ops manifest, `--rosetta-files` justfile recipes. Rosetta types are auto-scored (no `entities` key either) |
| `--no-ops` | off | Disable the ops generator/profile feature (testkit member still scaffolded) |
| `--rev <sha>` | embedded rev | Codegraph git rev to pin |
| `--codegraph-path <dir>` | none | Path deps to a local codegraph checkout |
| `--force` | off | Overwrite existing files |
| `--template-dir <dir>` | repeatable | Additional template dirs (later take precedence) |

#### `codegraph doctor`

| Flag | Default | Checks |
|------|---------|--------|
| `--config` | `domains.toml` | domains.toml parses |
| `--schemas` | optional | schemas dir contains JSON schema(s); absent + no `--mox-files` = hard failure, absent + mox files = info line (mox-first shape) |
| `--classifier` | optional | classifier.toml parses; absent + JSON schemas present = hard failure, absent + no JSON schemas = info line |
| `--profiles-config` | optional | profiles.toml parses + BuildPlan capability validation |
| `--rosetta-files <file>` | repeatable | Each file Rune-verified through `phero_driver::rune::compile_rune` (parse → lower → resolve; severity-Error diagnostics = hard failure). A namespace whose last segment matches no domains.toml key = WARN (generation silently drops it); `import <ns>.*` with no file among `--rosetta-files` and no matching domain key = WARN. Prints an INFO line with the embedded Rune toolchain rev (`rev::rune_rev()`, the pherolang rev of `phero-rune-model`; WARN when unpinned) |
| `--fail-on-findings` | off | Issue #673: every definite graph-analytics finding (separation-of-duty, monotonicity, dead capabilities, unreachable reachability targets) is a HARD failure; without it findings are `WARN` lines (+1 soft warning each) |
| `--emit-graph <path>` | none | Write the built semantic-graph artifact (`GraphModel` pretty JSON) to the path — the commit side of `--graph-artifact` |
| `--graph-artifact <path>` | none | Analyze a COMMITTED semantic-graph artifact instead of building from sources — the analysis runs from the artifact alone, no sources, no recompile; an unreadable/invalid artifact is a hard failure |
| `--graph-reachability <spec>` | repeatable | Upstream `reachability` query; spec `from-actor=<ref>` XOR `from-capability=<ref>` plus `to=<ref>`, comma-separated. Prints the upstream envelope JSON verbatim; an unreachable target is a finding (same severity contract as the sweeps), a malformed spec or an unresolvable reference is a hard error |

The graph-analytics plane (issue #673) rides the union-integrity gather: the
sweeps run only when policy artifacts exist (or `--graph-artifact` is given),
are silent otherwise, and consume the SERIALIZED artifact (`to_json` →
`from_json`) so analysis provably runs from the artifact alone. Coverage
matrix: `docs/pherolang-upgrade.md` §"P6 landed".

Doctor's model-source matrix (zero warnings is the intentional mox-first
new-project shape): schemas dir absent + mox files → INFO; schemas dir
present but empty + mox files → WARN (misconfiguration); schemas dir with
JSON → PASS; no mox files and no schemas → hard failure. `check_mox_files`
accepts multiple `--mox-files` (one per domain), validates `import schema`
targets per file (paths resolve relative to each file), and compiles the
WHOLE set as ONE union workspace — the `run` pipeline's semantics, where
every file lowers against the combined namespace of all packages. A
per-file compile cannot resolve cross-package type references (false
`unknown type` failures) and cannot see ambiguous bare names (silent
zero-class ingestion) — doctor must match generation. Diagnostics are
attributed per file: an Error-severity diagnostic fails that file; each
compiling file's package is line-scanned and checked against domains.toml.

Hard failures (non-zero exit): domains.toml, classifier.toml (when JSON
schemas are present), profiles.toml, schemas dir (when no mox files),
codegraph-ops.toml (`OpsConfig::load`). Warnings only: missing
profiles.toml / codegraph-ops.toml, empty schemas dir in mox mode,
Cargo.toml rev pins vs the binary's embedded rev (mismatch WARN; local
path deps PASS as development mode), missing `psql`/`npx`/`hurl` tools.

#### `codegraph add domain <name>`

Appends a `[domains.<name>]` entry (label, schema_dir, postgres_schema) to
`domains.toml` and creates a starter model from the shared starter
template (`init/model_starter.rs`), verified before write. Rosetta-first
projects (`model/*.rosetta` present or `--rosetta`) get
`model/<name>.rosetta` namespaced `{app_name}.{domain}`, sigil-verified
(parse → lower → resolve); everything else gets `model/<name>.mox`
compile-verified with the pherolang compiler. No `schemas/<name>/` directory is
created. Rejects duplicate domain names.

### Hello-world TODO example

The scaffold ships a working TODO example (two entities per domain:
`{Domain}TodoListType` + `{Domain}TodoItemType`, linked by `refers` —
single-domain projects render `CommonTodoListType`) instead of a
placeholder model. The
mox-first generate lifecycle is verified end-to-end by
`init_scaffold_runs_mox_first` (scaffold → `driver::run` with ONLY
`--mox-files` + config → DDL contains `todo_list` + `todo_item` with the
refers-derived FK):

```
codegraph init todo-app
cd todo-app
just generate          # 198 files, 0 errors, 0 warnings (mox-first)
cargo build --manifest-path generated/Cargo.toml
just api               # ops api suite gate: migrate, hurl CRUD smoke, RLS, graceful shutdown
```

`just generate` numbers verified with the real pipeline (198 files);
the `just api` gate is verified by the ops suite (needs a Postgres) rather
than a fixed spec count here. The generator stubs below remain load-bearing
for fresh projects: `errors` generator always emits per-domain
`errors.rs` (InternalError-only when no definitions), codelist generators
emit empty `src/codelist/mod.rs` (both app and domain-types crates),
`domain_types_scaffold` emits generic `context.rs`/`query.rs`/`codelist`,
scaffold Cargo.toml declares `thiserror`, the pid file name uses the app
name (not hardcoded `hr-app`), and `0000_extensions.sql` installs pgcrypto.

### Lifecycle walkthrough

```bash
codegraph init my-app                       # scaffold (add --codegraph-path ~/git/codegraph for local dev)
cd my-app
just doctor                                 # validates config + toolchain
just generate                               # wrapper run -> generated/ (excluded from workspace)
just api                                    # ops testkit api suite (preflight, migrate, hurl, curl, RLS)
just e2e                                    # ops testkit e2e (Supabase -> generate -> migrate -> build -> Playwright)
just full                                   # api then e2e
```

### Templates & context

Project templates live in `crates/codegraph-generate/templates/project/`
(15 templates, embedded via that crate's build.rs, shadowable via
`--template-dir`). The render context is `ProjectTemplateContext` in
`crates/codegraph/src/init/context.rs`, and the canonical (template,
output-path) list is `PROJECT_TEMPLATES` in the same file; output paths
support `{graph}` and `{domain}` placeholders. `project/model_mox.tera` is
special-cased: it renders once per domain with `domain`/`domain_label`
inserted into the context (one `model/<domain>.mox` per domain).
`crates/codegraph/src/init/model_starter.rs` renders the same template for
`add domain`.

Adding a new template:

1. Add `project/<name>.tera` under `crates/codegraph-generate/templates/project/`.
2. Append its `(template, output)` pair to `PROJECT_TEMPLATES` in
   `crates/codegraph/src/init/context.rs`.
3. Add any new fields to `ProjectTemplateContext` (it serializes into the
   Tera context).
4. Update the `init` tests / `file_tree()` expectations if the layout changed.

### Wrapper drift detection (issue #348)

The scaffolded `{name}-graph` wrapper is rendered ONCE by `codegraph init`
and compiles against the codegraph rev its workspace pins — when the
driver's API moves, stale wrappers stop compiling or silently lose new
CLI flags. Four layers keep the wrapper in lockstep (the crewbase case:
six `RunArgs` fields hardcoded with no flags, plus a scaffold that didn't
compile for `ddd/evt/deploy_files`):

- **Single source of truth**: `driver::run_args_fields()`
  (`crates/codegraph/src/driver/args.rs`) — `(group, name)` pairs
  generated by the same `macro_rules!` invocation that declares `RunArgs`
  and its groups (issue #885), so no second list exists to rot.
- **Contract test** (`wrapper_drift_tests` — node-free PR-CI): every
  `RunArgs` field must appear in the RENDERED wrapper's `RunArgs`
  construction, inside its own group's literal (full `field:` form or
  field-init shorthand). Adding a driver field without updating
  `wrapper_main.tera` fails this test naming the missing `group.field`
  paths; a field placed in the wrong group counts as missing.
- **Doctor drift check** (`init/wrapper_drift.rs`, wired into
  `cmd_doctor`): scans `{config parent}/*-graph/src/main.rs` one level
  deep and warns per drifted wrapper (+1 soft warning) naming each
  field's CLI flag — missing fields (would not compile), hardcoded
  `&[]`/`None` values (compiles, no flag reaches them), and template-rev
  mismatches. Quiet when no wrapper exists. The hint is mechanical:
  `re-render the wrapper: codegraph init --force`. A wrapper still
  constructing the pre-#885 flat `RunArgs` is ONE line
  (`WrapperDrift::legacy_flat`), not 25 missing fields.
- **Template rev**: `codegraph-generate/build.rs` hashes
  `templates/project/*.tera` (FNV-1a, 16 hex) into
  `CODEGRAPH_TEMPLATE_REV` (exposed via
  `codegraph_generate::template_engine::project_template_rev()`); init
  stamps it as a const in the wrapper main.rs; doctor flags scaffolds
  rendered by different templates. Hard refusal stays init's existing
  `--force` overwrite gate.
- **Compile gate** (`wrapper_compile_tests -- --ignored`, the CI
  `test-ops-integration` lane): scaffolds with `--codegraph-path` and
  `cargo check`s the wrapper — the only guard against positional
  `generate()`/`classify()` signature drift, which the mention-contract
  cannot see. It caught the wrapper `Doctor` arm missing five `DoctorArgs`
  fields on its first run.

Wrapper flag parity rule: when the binary's `Run`/`Doctor`/`Classify`
clap surface gains a flag that maps to a driver-args field, update
`project/wrapper_main.tera` in the same PR — the contract test + doctor
check + compile gate then hold the line.

## Consumer Performance & Persisted-Graph Cache (issue #275)

Measured on the crewbase consumer loop (9 mox packages, ~38 entities,
~170 properties — the largest known consumer model):

- **Cold generate** (no cache): ingestion dominates — ~44 min. Ingest
  fans out one MATCH-per-edge with no label/property index, so edge
  inserts scan the whole node store: O(nodes × edges) in Grafeo. The
  in-memory engine carries no query timeout; the PERSISTENT path
  (`Config::persistent`) defaults to a 30s per-query timeout that
  mid-size edge inserts cross — `GrafeoEngine::persistent` therefore
  calls `.without_query_timeout()`. Revisit when Grafeo grows indexes;
  the real fix is batching edge inserts or indexing the MATCH.
- **Warm generate** (`run_with_graph_cache(args, Some(cache_dir))`, the
  consumer-wrapper pattern): an inputs hash over every model/config
  input + the graph format version + the grafeo storage generation
  (`GRAFEO_STORAGE_GENERATION`) is stored beside the checkpoint; on
  a match the persisted graph reopens and ingestion is SKIPPED —
  generation alone runs in ~1 min. The storage generation term exists
  so a grafeo file-format change (0.6 replaced 0.5.x's) cold-re-ingests
  instead of migrating the cache in place — the upgrade's one-time cost
  is the full cold ingest.
- **Poisoned-cache gotcha — FIXED (issue #538)**: the miss path (changed
  inputs, or no/poisoned marker) now calls `artifact::reset_cache_graph`
  FIRST, deleting `graph.grafeo` (and WAL sidecars) before the persistent
  engine is created — `Config::persistent` REOPENS an existing single-file
  DB, so re-ingesting onto the old file appended every node a second time
  (the corruption surfaced as E0428 in codelist mod.rs, or not at all when
  a generator deduped). An aborted re-ingest leaves the cache absent (the
  marker is only written after the successful checkpoint), so the next run
  misses and wipes again — self-healing, `rm -rf .graph-cache` is no longer
  part of the loop. Defense-in-depth: the marker records the graph's node
  count (`{hash} {node_count}`) and `open_reusable_engine` verifies it on
  reopen — a mismatch is a named hard error
  (`cache_node_count_mismatch`), never silently consumed. Legacy
  hash-only markers are accepted unverified (the next successful ingest
  upgrades the format). Note the trait queries (`list_schemas` etc.) do
  NOT expose duplication — they dedupe by title; the artifact export is
  the honest count (its content-keyed identity also fails on duplicates).
- **Design-application companions are inputs (issue #975)**: through each
  root `.ddd`, `collect_run_inputs` hashes its `.ddd` FRAGMENTS
  (`phero_driver::project::gather_ddd_fragments`, parse-only) and, for the
  root AND every fragment (each resolved against its own declaring file),
  every `ddd_machine_ref_paths` companion — the DD10 `sql "<path>"` query
  files and the `machine … from "<path>"` references — plus the owned-case
  and design-decision inputs (`cmmn_ingest::design_application_input_files`).
  Editing only a `.sql` file busts a warm cache. Gates:
  `ddd_sql_query_tests :: checked_sql_query_file_is_a_graph_cache_input`
  + `fragment_and_its_query_files_are_graph_cache_inputs`.
- **Generator-only changes don't invalidate the hash** (inputs are the
  model/config files): when iterating on generators against a consumer
  model, a warm cache makes each edit→generate→check cycle ~1 min.
- **Format bump discipline + doctor signal (P2) — the canonical
  "what is it now" lookup**: `GRAPH_FORMAT_VERSION` (codegraph-grafeo
  `schema_ddl.rs`) versions codegraph's graph artifact schema. **It is
  `42` today**, and the committed artifact-kit conformance fixture is
  `crates/codegraph/tests/fixtures/artifact_kit/graph_document_v42.md`.
  Bump it whenever the node/edge/property shape changes. The constant and
  the fixture move TOGETHER in ONE change: bump the constant, rename the
  fixture, update its canonical + `accepted` bodies, and move its
  `format_version_too_new` rejection value. The fixture FILENAME is spelled
  LITERALLY in five Rust sites — two compile-coupled `include_str!`
  (`crates/codegraph/tests/artifact_kit_tests.rs:8`,
  `crates/codegraph/src/artifact/kit.rs:251`) and three doc comments
  (`crates/codegraph/src/artifact/kit.rs:10`,
  `crates/codegraph/src/artifact/mod.rs:16`,
  `crates/codegraph-grafeo/src/artifact.rs:9`) — nothing derives the name,
  so the bump checklist must list all five (a missed `include_str!` is a
  compile error; a missed doc comment goes stale silently). The
  `format_version_too_new` value is also a LITERAL in the fixture
  (`formatVersion 43` while the constant is 42), NOT derived from
  `GRAPH_FORMAT_VERSION`; so are the IN-CRATE kit KAT literals
  (`crates/codegraph/src/artifact/kit.rs`
  `tests::kit_case_rejects_canonical_drift` — a `#cfg(test)`
  `formatVersion` string that must equal the SUPPORTED constant there —
  and `crates/codegraph/tests/artifact_kit_tests.rs`
  `kit_runner_rejects_a_failing_case`, whose literal must stay
  too-NEW (supported + 1) or the diagnostic-mismatch case stops firing —
  the five fixture-name sites do not cover either — the #665 bump shipped
  one stale and CI's `test` job caught it; the #815, #872 B1, #875, #898, #877, #896, #881, #664, the pherolang ff6dd74, the #671 and the #1049 and the #1047 bumps moved both).
  Only `crates/codegraph/tests/artifact_tests.rs`
  derives its too-new value (`FORMAT_VERSION + 1`), so a constant bump that
  forgets the fixture turns that rejection case into an ACCEPTED document
  (and the kit case then fails).
  Every other `GRAPH_FORMAT_VERSION` mention in this file is HISTORICAL —
  the record of the bump at that moment (`X → Y`, or a bare "the bump that
  introduced …"), never the current value (the recorded lineage: 1→2
  op-level `when`, 3→4 WS6 manifest, 4→5 pherolang 0.3, 6→7 service
  bodies, 7→8 transition binding, 8→9 mox tables/register classes, 9→10
  aggregate child ops, 10→11 service-op condition paths (#663), 11→12
  DD4/DD5 authored aggregate boundaries + design invariants (#666), 12→13
  the DD7 declared error vocabulary (`errors_json` on the application +
  module nodes, #665), 13→14 the modeled DTO boundary family (`DddDtoShape`,
  #667), 14→15 the machine kernel mirror (`machine_ir_json` +
  `machine_provenance_json` on the design, #815), 15→16 grant session
  kinds (the `Grant` edge's `session_kind` prop, #635), 16→17 the case plane
  (the `:CaseModel` node carrying the whole `CaseModelGraph`, #873),
  17→18 artifact-owned cases (the `CaseModelGraph` keyed by the owning
  `.ddd` and its CM1–CM4/CM7 mirror fields, epic #872 B1), 18→19 the
  case executor's embedded `.dmn` decision models + decision-task
  inputs/outputs (#875), 19→20 the `.evt` payload datatype lowering
  (`EvtEventField.datatype`, #898), 20→21 the cases' Cedar policy sets
  (`cedar_policies` + `cedar_refusal` on the `CaseModelGraph`, #877),
  21→22 datatypes mapping by their wrapped base (#896),
  22→23 each case's verbatim phero-ir `CaseDef` (`case_def_json`, the
  case-versioning classification input, #881),
  23→24 the collection kind on a many-valued property (`collection`,
  issue #664),
  24→25 the pherolang ff6dd74 pin: every Rune `expr_json` is the wire
  `RuneExpr` (adjacently tagged) instead of the retired `Expr::to_json`
  shape, plus the case listener table (`CaseNode.listeners`) and profile
  `transports` (`DeployProfileNode.transports`),
  25→26 design decisions: the `.dmn` models a `.ddd` imports for its ops'
  `invokes` (`decision_models_json` on the application node) and each op's
  resolved `decision_refs` (#671),
  26→27 checked SQL repository queries (`DddRepositoryOperation.sql_json`,
  pherolang#505),
  27→28 IFML manifest v3 (pherolang#514, epic #578: the stored
  `:IfmlManifest` blob carries each command's typed `output` kind),
  28→29 the target-neutral property type (`Property.logical_type`, the
  JSON-encoded neutral `TypeExpr`, issue #1010 M1c),
  29→30 the neutral stored-key fact (`Property.stores_key`, the `.mox`
  owned key column, issue #1010 M2.3),
  30→31 `:Schema` drops its `pg_type` / `rust_type` / `sea_orm_type`
  target spellings (issue #1010 M3d),
  31→32 `:CodeList` drops the unused `check_expression`, and an evt
  payload field's datatype lowering stores the neutral `logical_type`
  instead of a Rust spelling (issue #1010 M3e),
  32→33 `:Property` gains `examples` (the `.mox` `example` values,
  issue #1043),
  33→34 `:Property` gains `open_end` and `:CompositeRange` drops it
  (range-wrapper open ends, issue #1055),
  34→35 `:DddDesign` gains `lifecycle_json` and `:Capability` gains
  `scope` (the `.ddd` persistence lifecycle, issue #1049),
  35→36 `DddServiceOperation.steps` (composite service operations,
  issue #1104, pherolang#525),
  36→37 `DddServiceOperation.emitted_refs` (the emitted-event payload
  bindings a composite publishes from, issue #1104),
  37→38 IFML `BindsToEntity`/`BindsToProperty` edges linking to the resolved
  schema title instead of an assumed `{Entity}Type`,
  38→39 the experimental AT Protocol plane is removed (four node and four
  edge types),
  39→40 `.mox` vocabularies also land as codelists, with an edge from every
  property typed with one (issue #1047),
  40→41 `:Schema` annotations carry the description's first sentence when it
  spans lines (`SchemaNode::summary`, issue #1154),
  41→42 the same for its fields (`SchemaNode::field_summary`, issue #1160) —
  the 2→3
  and 5→6 steps were never written up, so the lineage is only partially
  recorded). `GRAFEO_STORAGE_GENERATION`
  versions the engine's on-disk format; bump it on every grafeo minor
  that changes the file
  format. Both terms ride the inputs hash, so a bump forces a cold
  re-ingest instead of migrating `.graph-cache/` in place. `codegraph
  doctor` prints the cache state explicitly: `PASS graph-cache — warm
  (inputs hash …, N nodes; graph format v28 / storage gen 3)` when the
  marker matches the current inputs (the numbers are the live constants,
  not prose), or `INFO graph-cache — cold: inputs changed …` / `absent …`
  when the next run will re-ingest.

## Hyperdrive wire protocol (issue #964)

Hyperdrive sometimes answers `Parse` without `ParseComplete`, which breaks
tokio-postgres's named prepare. Rules for worker templates (details in
`docs/multi-worker-architecture.md`):

- **No untyped string SQL.** Hand-written SQL calls the `TypedClient` methods
  (`query_typed`, `query_typed_one`, `query_typed_opt`, `execute_typed`) with
  an explicit `tokio_postgres::types::Type` per parameter; statements with
  none pass `&[]` (not `simple_query`, which changes row and count shapes).
  `worker_templates_send_hand_written_sql_typed` in `scaffold/worker/`
  lints the templates.
- **cornucopia SQL** goes typed through `generic_client.tera`
  (`typed::plan` + `PARAM_TYPES`). The table comes from the
  `cornucopia-queries` build script (`db/cornucopia_build/param_types.rs`);
  calls it cannot type fall back to the named path and are counted in the
  wire trace.
- **`HyperdriveStream`** (`db_client/pg_wire.tera`) inserts a missing
  `ParseComplete` and still drops statement `Close` (#958). `pg_wire.tera`
  and `db_client/typed.tera` are plain Rust: no Tera syntax, because the
  tests `include!` them.
- Tests: `hyperdrive_wire_tests` (fake server that leaves `ParseComplete`
  out; no DB), `cornucopia_param_types_runtime_tests` (real cornucopia and
  Postgres, ops `runtime` shard), and `worker_wasm_compile_tests`.
- The test stub `test_framework/cornucopia_queries_stub.rs` carries a
  `param_types` module that returns `None`.

## Statements per request on the wire (issue #1091, Phase 0)

#1091 cuts each operation to one or two generated Postgres statements
(Hyperdrive costs a round trip per statement, #1090). Phase 0 is the gauge:

- **`test_framework/statement_counter.rs`**: a TCP proxy that forwards the
  wire protocol and counts statements (`Query`, `Execute`) and flights (round
  trips: a flight closes when every `Query`/`Sync` sent in it has its
  `ReadyForQuery`; pipelined messages join it, a named prepare is its own).
  The proxied URL forces `sslmode=disable`; a TLS connection or an operation
  with no statement fails the measurement instead of reading as zero.
- **`statement_count_runtime_tests`** (ignored; ops `runtime` shard, `just
  ops-statement-counts`): one model (root + child + grandchild collections +
  a `refers[]` junction) as the SeaORM monolith and a native cornucopia
  worker (real cornucopia build), driven through create/get/list/update.
  Counts must stay within `tests/fixtures/statement_counts/baseline.txt`
  (re-record with `STATEMENT_COUNT_BLESS=1`, review the diff); a lower count
  prints a note to tighten the ceiling. Drain polls are filtered
  (`is_background`), the API-key usage log is counted.
- Node-free KATs over the parser run in PR CI (same binary, no flags).
- Baseline and findings (the cornucopia client does pipeline `BEGIN` + the
  bundle locally; the SeaORM monolith reads children per parent row):
  `docs/tdd/1091-statement-functions.tdd.md`.

## One-statement reads and updates (issue #1091, Phase 1 + Phase 2 slice 1)

`db_statement_functions = true` (strict `[features]` bool, default off,
byte-identical when off) turns a GET into ONE statement, on both providers:

- **Function** (`db/statement_fns.rs`): `cg_get_{e}_v{hash}(p_session jsonb,
  p_id uuid, p_include_deleted boolean) RETURNS jsonb`, plpgsql, SECURITY
  INVOKER. It sets the `app.*` keys of `p_session` + the `app_user` role, then
  runs the bodies of the entity's own generated `get_{e}` and
  `list_{e}_{child}_batch` queries (read back from the queries file — one
  derivation). Emitted as `migrations/9{12-digit hash}_statement_fns_{d}_{e}.sql`
  (versioned by content; `pipeline` never renumbers it) plus a `cg_get_{e}`
  cornucopia query.
- **Adapter** (`ddd/cornucopia_repo_aggregate.rs`): `find_aggregate_by_id`
  decodes the JSON into cornucopia's row structs and hydrates through the
  shared emitter (`cornucopia_repo_hydrate::Source::Aggregate`).
- **Lazy unit** (`uow.tera`/`db_client.tera`): `DbTx::Unit(&DbClient,
  Option<&LazyBegin>)` — `BEGIN` + bundle go out before the first ordinary
  statement only; `Tx::fn_conn()` never begins; `Tx::session_json()` is the
  bundle's pairs (`session_pairs`, one list).
- **One predicate**: `statement_fns::serves_get(project, loaders)` (flag,
  Postgres target, the query handler's `find_by_id` loader).
- **List** (slice 2): `cg_list_{e}_v{hash}(p_session, p_filters jsonb,
  p_page_size, p_offset, p_include_deleted, p_children jsonb)` returns
  `{total, rows, <batches>}` from the generated `count_{e}`/`list_{e}`
  bodies, with each `:f_x` read as `(p_filters->>'f_x')`
  (`list_filter_params`, one derivation) and top-level child reads gated by
  the sparse fieldset. Adapter `list_aggregate`; predicate
  `serves_list(project, has_list)`. Worker list 11/7 → 3/3.
- **Scoped GET and search** (slice 3): `cg_get_scoped_{e}` (the GET builder
  over the `get_{e}_scoped` bodies, `p_parent_id`) and `cg_search_{e}`
  (`search_{e}` ids in rank order, each hit's `get_{e}` row, children read
  once over all hits; search is the list endpoint's `?q=`, 1-based pages as
  `search_ids`). Adapters `find_aggregate_by_id_scoped` / `search_aggregate`;
  predicates `serves_get_scoped(project, loaders)` / `serves_search(project,
  has_fts)`, gathered by `ServedReads::for_tree`. Worker scoped GET 8/5 →
  3/3, search over three hits 22/14 → 3/3. Semantic search stays N+1.
- **SeaORM monolith** (slice 4): the same functions and migration
  (`statement_fns::statement_functions_for`, built from the same rendered
  cornucopia queries; the SeaORM repository generator writes the file). The
  predicates need the flag and a Postgres target, not cornucopia. The SeaORM
  unit is lazy (`Tx::conn()` is async and begins on first use;
  `Tx::fn_conn()` is `FnConn::Tx` once begun, else `FnConn::Pool`), and every
  SeaORM `conn()` site awaits it (`statement_fns::unit_conn`). The impl
  decodes into local row structs of the cornucopia rows' shape and reuses the
  cornucopia hydration (`cornucopia_repo_aggregate::Plane::SeaOrm`). A
  `?sort=` list keeps the expanded query; SeaORM search keeps its 0-based
  paging (cornucopia's is 1-based — a pre-existing difference). Monolith get /
  list / scoped GET / search → 3 statements each.
- **The one-statement update** (Phase 2 slice 1,
  `db/statement_fns_write.rs`): `cg_update_{e}_v{hash}(p_session, p_id,
  p_patch jsonb)` installs the session, runs the entity's own
  `update_{e}`, each child's `delete_…` + `insert_…` (only when the patch
  carries the field; child ids `gen_random_uuid()`) and each junction's
  `unlink_…` + `link_…`, then returns the GET function's aggregate (NULL
  when no row was updated: missing, deleted, another tenant's). Parameters
  bind from the query headers (`query_params`).
  - **The patch** (`ddd/update_patch.rs`, `{e}_update_patch(&cmd)`) is
    keyed by the queries' parameters and built from the cornucopia
    adapter's own bind expressions (`update_bind_entries`,
    `child_bind_expr`), so both paths send a column the same text. Both
    repository planes emit `update_aggregate`.
  - **Served** (`serves_update`): the GET is served and the update's shape
    fits the text transport (`update_shape_supported`: no array, structured
    wrapper or composite-range column, no contained entity or range/array
    child column, not append-only). Otherwise the expanded path.
  - **Command + PUT**: `update_returning[_in]` returns the updated row;
    the PUT calls it and drops its re-read. An update with in-transaction
    work (hooks, an #820 producer, a case trigger) runs the expanded update
    and reads back through the GET function (`update_extras`).
  - **Never through the query cache**: `Tx::fn_write_conn` (cornucopia)
    runs a write in a begun unit's transaction, else on the unit's fresh
    source (`UowClient::with_fresh_source`; workers pass the `_NOCACHE`
    binding), else begins the unit. Every flagged worker carries the
    cache-disabled binding (`WorkerDomain.fresh_writes`, the
    `[workers.environments]` refusal). On wasm32 a missing `_NOCACHE`
    binding falls back to the transaction, not the cached source.
  - Worker and monolith PUT: 7 statements → 3 (the key check, the call,
    the usage log).
- **The one-statement create and delete** (Phase 2 slice 3,
  `statement_fns_write::{create_function, delete_function}`):
  - `cg_create_{e}_v{hash}(p_session, p_body jsonb[, p_parent_id uuid])`
    runs the entity's own `create_{e}` body (`RETURNING "id" INTO v_id`),
    every child table's inserts and every junction's links, and returns the
    GET aggregate. `p_body` comes from `{e}_create_body(&cmd)`
    (`update_patch::emit_create_body`), built from the adapter's own
    `create_bind_expr`s.
  - `cg_delete_{e}_v{hash}(p_session, p_id)` runs `delete_{e}` (soft or
    hard) and returns `true` when a row was deleted.
  - **Served** (`serves_create` / `serves_delete`, gathered for the command
    and handler generators by `served_writes_for`): create needs the served
    GET and `create_shape_supported` (the update's text-transport rule);
    delete needs `delete_shape_supported` (no lifecycle propagation step).
  - **Command**: `create_returning[_in]` (a hook or case start runs the
    expanded create, then reads back through the GET function); `delete_in`
    calls `delete_aggregate` when there are no hooks (`false` → 404). The
    single-item POST calls `create_returning`. A hard delete of a missing row is now 404 on the SeaORM
    monolith too (the expanded SeaORM hard delete answered 204).
  - Worker and monolith POST: 14 statements → 3; DELETE: 6/7 → 3.
- **The one-statement bulk create**
  (`statement_fns_write::bulk_create_function`):
  - `cg_bulk_create_{e}_v{hash}(p_session, p_items jsonb[, p_parent_id])`
    installs the session once, then runs the single create's steps
    (`create_steps`) for each item inside its own `BEGIN … EXCEPTION`
    block, a subtransaction. A failing item rolls back alone, as its own
    transaction did on the expanded path. The result is one entry per item:
    `{"ok": <GET aggregate>}`, or
    `{"err": {"code", "message", "constraint"}}` from
    `GET STACKED DIAGNOSTICS`.
  - It is emitted beside the create (`served.create`) on both providers.
    The repository method is `bulk_create_aggregate`.
  - The command is `bulk_create_returning[_in]` (`ddd/command_bulk_returning.tera`).
    1. Garde validation and the machine/lifecycle guards (`bulk_prepare`)
       run per item. Refused items are not sent.
    2. One call runs on `fn_write_conn`.
    3. Each item error goes through
       `crate::error::classify_sqlstate`, the SQLSTATE table
       `classify_db_error` uses. It is rendered only with the flag on, so
       flag-off `error.rs` is byte-identical. The item text therefore
       equals the expanded path's.
  - With hooks or a case start, it runs `bulk_create` and reads the rows
    back through the GET function.
  - The bulk POST (207) calls it, with no per-item `find_by_id`.
  - Every item in a batch shares one transaction timestamp (`created_at`).
  - Bulk POST of 3 items: 33 statements → 3 (key check, the call, usage
    log).
- **Service-op writes** (Phase 2 slice 4): with the flag on, a `.ddd`
  service op's write calls the command plane's `update_returning` /
  `create_returning` and drops its separate `find_by_id` re-read: the `save`
  arm (`render/update.rs`), the statement-body save (`body_lower.rs`
  `returning_write`), the child `add`/`save` (`render/child_op.rs`) and the
  collection create (`render/create.rs`, `let id = response.id;` only when a
  guard or invariant block follows). The facts ride `ExecutionRenderFacts`
  (`update_returning`, `create_returning`, `optimistic_lock` — an action
  passes `None` for the expected version) and come from
  `statement_fns::ReturningWrites::decide`, the rule the command generator
  uses to emit those methods (`entity_facts.rs::returning_writes`, gated on
  `BodyRenderContext.statement_functions`). Publishing ops (#820) call
  `update_with_events_returning`: the same function call, but on the unit's
  own transaction (`Tx::fn_tx_conn`, cornucopia — never the fresh source;
  SeaORM begins with `unit.conn()`), then the publishes on that transaction
  built from the returned row (`render_publish_block_bound`, no re-read), so
  a failed publish still rolls the write back. A `previousState` binding
  asks the same call for the pre-write aggregate (`cg_update_…`'s
  `p_previous`, returned under `previous`; repository
  `update_aggregate_with_previous`), so no separate pre-read; hooks or case
  triggers keep the expanded write.
  Gates: `events_producer_live_gate` runs both flag settings (teeth: the
  write off the transaction fails the rollback leg) and
  `worker_wasm_compile_tests :: generated_worker_with_statement_functions_checks`
  (the fixture's `annotate` publishes). Service-op
  deletes already rode `delete_in` (slice 3). Action save: 9 statements → 4
  (key check, record load, the write, usage log) on both function legs.
- **Decision-op gather** (Phase 3 part A, `db/statement_fns_gather.rs`): a
  decision op (`invokes`) whose DMN inputs read checked-SQL read models
  loads the record AND every read model in ONE function,
  `cg_gather_{e}_{op}_v{hash}(p_session, p_id, p_include_deleted)` = the GET
  body plus `'rm_<method>'` per read model, each placeholder bound to the
  stored column (`(SELECT cg_rec."col" FROM s.t AS cg_rec WHERE cg_rec."id" =
  p_id)`). The SELECT is `repository_sql::cornucopia_select`, the cornucopia
  query's own statement.
  - **Where**: cornucopia only (SeaORM refuses DD10 read models), flag on,
    no hooks crate, no mox derived fields, the GET served, not a nested
    record load, every read-model argument a plain stored column. One plan:
    `plan_for_route` fills `ServiceOpRoute.gather` in the route plane;
    `gather_plans` reads it back for the query file, repository trait
    (`gather_{op}` + `{E}{Op}Gathered`), cornucopia adapter
    (`ddd/cornucopia_repo_gather.rs`) and query handler.
  - **Handler**: `let (response, mut gathered) = …gather_{op}(…)` replaces
    the record load; `decisions::render_decision_block(…, gathered)` snapshots
    `stored` before the body overlay and takes `gathered.<rm>.take()` while
    every read-model argument in the decision context equals the stored
    record, else runs the read model as before (a body override or an earlier
    `invokes` output). The query method runs on `Tx::fn_write_conn` (never the
    Hyperdrive query cache: a write follows).
  - Worker decision op: 10 statements → 4 (key check, gather, write, usage
    log). Chained `invokes` share the one gather, however many read models.
- Gates: `statement_count_runtime_tests` `worker-fns` and `monolith-fns` legs
  (bodies equal to the expanded leg of the same provider; cross-tenant 404;
  deleted-row reads; creates with children and links; another org's and a
  repeated DELETE 404; PUTs replacing every child level, keeping children,
  clearing an optional, unknown and foreign ids; `rename`/`discard` service-op
  actions and another org's action 404; the workers' `grade` decision op with
  its read model — the gathered row, a body that changes its argument, and
  another org's 404; no new warning), `ddd_decision_chain_tests ::
  decision_ops_gather_their_read_models_with_statement_functions`, `service_ops_compile_gate --
  --ignored generated_service_op_writes_with_statement_functions_compile`, `worker_wasm_compile_tests ::
  generated_worker_with_statement_functions_checks` (native + wasm32; its
  `grade` op over the `peersFor` read model compiles the gather plane) and
  `repository_compile_tests :: statement_function_repository_plane_compiles`.
  Record: `docs/tdd/1091-statement-functions.tdd.md`.

## Optimistic locking: the lock version and `If-Match` (issue #1091)

Every `.ddd` ENTITY design is versioned by default (`optimisticLocking`, the
Sculptor default; `!optimisticLocking` opts out). Not behind a flag: a
contract change for models with designs. Entities without a design, value
designs, append-only entities and entities without an `update` op are never
versioned. Byte-identical for trees without designs.

- **One decision**: `EntityLifecycle::optimistic_lock_for(append_only,
  operations, design)` (`lifecycle.rs`), filled by `EntityLifecycle::resolve`
  and by the repository tree (`EntityTree.optimistic_lock`). Column
  `LOCK_VERSION_COLUMN = "lock_version"` (not `version`: a modeled `version`
  is common); a modeled feature that snake-cases to it is the validation
  refusal `optimistic_lock` (`lock_version_refusals`).
- **Schema**: the column rides its OWN content-versioned migration,
  `migrations/8{12 digits}_lock_version_{schema}_{table}.sql`
  (`db/lock_version.rs`): `ALTER TABLE … ADD COLUMN IF NOT EXISTS
  "lock_version" BIGINT NOT NULL DEFAULT 1`. The table file never changes (a
  changed applied file is a hard boot-runner error); `pipeline.rs` never
  renumbers the file (`is_lock_version_migration`); the ops harness counts it
  as an `ADD COLUMN`, so the drift check never calls it stale.
- **Reads**: `{E}Response.lock_version: i64` (`#[serde(default)]`, DTO
  casing `lockVersion` under camel); every construction of the entity's own
  response sets it (`repository_emitter::dto::emit_lock_version_field`,
  include targets via `include_target_versioned`; cornucopia SELECT lists
  through `cornucopia_row_cols::RowTail`). GET-by-id, create and PUT answer
  `ETag: "<lock_version>"`.
- **Writes**: the repository's `bump_version(tx, id) -> Option<i64>` is ONE
  statement (`lock_version::bump_sql`: `UPDATE … SET lock_version =
  lock_version + 1 WHERE id = $1 AND <live> RETURNING lock_version - 1`) that
  also takes the row lock (the SeaORM #852 single-child lock is not emitted
  for versioned entities). The command runs it before every update and
  refuses a stale expected version with `{Domain}Error::PreconditionFailed`
  (the unit rolls the bump back); no live row falls through to the existing
  404. `update_if_match[_in](…, expected_version, …)`; `update[_in]` passes
  `None`, so service ops and hand-written callers keep their signatures and
  still bump. The domain error variant exists only in domains holding a
  versioned entity.
- **HTTP**: the PUT reads `If-Match` (`if_match_version`: absent or `*` ⇒ no
  check, `"N"`/`N` ⇒ version N, anything else ⇒ 400) and maps
  `PreconditionFailed` to 412 `PRECONDITION_FAILED` (a struct literal; the
  app error plane does not move). OpenAPI documents the header, 400 and 412.
- **Statement function** (`db_statement_functions`): `cg_update_…` gains
  `p_expected bigint`; it reads the live row's version under `FOR UPDATE`,
  returns `{"stale_version": v}` (writing nothing) when stale, then runs the
  bump query's body and the update. The adapter turns that into
  `repository::StaleVersion`, which `update_returning_in` maps to 412.
- **UIs**: the entity edit pages (remote plane) pass `version:
  data.item.<lock key>` to `updateItem`, which sends `If-Match`; the IFML
  form's edit-mode submit sends the loaded row's version
  (`RenderSubmit.if_match`, `ResolvedApi.optimistic_lock`) on both the remote
  command and the client fetch. A 412 surfaces through the existing fail
  leg. The legacy entity client-plane stores send no header (still valid:
  `If-Match` is optional).
- **hurl**: after the PUT roundtrip, a stale `If-Match: "0"` PUT pins 412,
  then the captured `ETag` PUT pins 200 with a new `ETag`
  (`api/hurl_contract/version.rs`; only when the roundtrip pins 200).
- **Workflow transitions bump it**: the workflow engine's write-both
  status UPDATE (`codegraph-workflow` `engine.rs::write_entity_status` —
  user transitions, approve/reject, timers) also sets
  `"lock_version" = "lock_version" + 1` when the entity's table has the
  column. The definition load asks the catalog in the same statement
  (`pg_attribute` over `to_regclass(domain.table)`, `AS versioned`), so no
  extra round trip and no seed change. The workflow routes take no
  `If-Match`. Gate: `cargo test -p codegraph-workflow --test
  write_both_tests` (+ `-- --ignored`, the live pin's `pay_slip` leg).
- **Not bumped**: child-entity writes, soft delete and restore.
- **Consumer migration**: regenerate; existing rows get `lock_version = 1`. A
  hand-written `*Repository` impl for a versioned entity adds `bump_version`;
  a struct-literal `{E}Response` without `..Default::default()` sets
  `lock_version`. Clients may start sending `If-Match` (optional).
- **Gates**: `cargo test -p codegraph --test optimistic_lock_tests` (both
  providers' planes over `tests/fixtures/optimistic_lock/`, plus the
  `!optimisticLocking` twin), the `lifecycle`/`lock_version`/
  `statement_fns_write`/`version_sections`/remote KATs, and
  `statement_count_runtime_tests -- --ignored` (the versioned
  `DocumentType`: ETag on create/GET/PUT, a stale `If-Match` 412 that writes
  nothing, the current one 200, malformed 400, unknown 404, bodies equal per
  provider pair; `locked-update` is 3 statements on both function legs).
  The versioned cornucopia plane compiles for real in that gate and in
  `cornucopia_lifecycle_compile_tests` (its designs default to versioned).

## One transaction per request (issue #1086)

Every generated HTTP request runs in ONE database transaction (a unit of
work): one connection, one `BEGIN`, one RLS session bundle, one `COMMIT`.
Before, every query/command handler method opened its own transaction, so a
decision op over five read models ran about 8 transactions and 32 round trips,
and its inputs and its write were not one snapshot or one rollback scope.

- **`crate::uow`** (`templates/scaffold/uow.tera` → `src/uow.rs`, monolith and
  every worker). `UowClient::open(&state)` / `from_source` / `from_db`,
  `begin(Session) -> Tx`, `Tx::{conn, session, after_commit, commit, release}`.
  A dropped `Tx` rolls back. The session bundle (all `app.*` GUCs incl.
  `app.correlation_id`, plus the role flip) is installed once per unit.
  - cornucopia: `Tx` wraps `DbTx::Unit(&DbClient)` (new variant, statements go
    to the client, which is in the transaction). `BEGIN` is a plain statement
    so it can be pipelined with the bundle. Rollback is sent without waiting
    (the connection orders it before the next borrower's `BEGIN`).
  - SeaORM: `Tx` wraps `DatabaseTransaction`.
- **Handlers**: every query/command method has a `*_in(&self, tx, …)` twin
  that runs on the caller's unit; the old method is a wrapper that opens its
  own unit, so hand-written callers keep compiling. Commands queue post-commit
  effects (`after_*_commit` hooks, extension-point `notify`, the
  created/updated/deleted log line) with `after_commit`. `bulk_create` keeps
  per-item transactions.
- **The HTTP plane**: templates and Rust-rendered blocks call
  `state.{d}_{m}_{queries|commands}.x_in(&unit, …)` themselves, without the
  principal or `correlation_id`. `api/unit_of_work.rs::thread_unit`, a
  post-pass over the rendered handler, workflow-action and machine-read
  modules, gives each handler that names `unit` the code around it: in a fn
  returning `Result<_, AppError>` that binds `let correlation_id = …;`, the
  rest of the body runs inside an `async` block: `Ok` commits (the body calls
  a command) or releases (a read); `Err` and early returns roll back. A new
  handler call must use the `_in` form; the wrapper form opens a second
  transaction. SeaORM include fetches and the SeaORM tree handler use
  `unit.conn()`. The async injected-guard `authorize` has no unit and keeps
  the wrappers, as does `bulk_create`.
- **Behaviour changes**: a failure after a write now rolls the write back
  (statement bodies — the #844 "a raise after the save leaves the write
  committed" note no longer holds; create guards' compensating delete is
  redundant but harmless). `after_*_commit` hooks, the case domain-event
  signal and the media byte delete (#884) run once the request commits.
- **Pipelining** (`[features] db_pipelining`, strict bool, default ON;
  cornucopia only, sqlx cannot pipeline): `BEGIN` + bundle in one round trip;
  each child level of a cornucopia hydration (and the root junctions) read
  with one `futures::try_join!` (`EntityTree.pipelined_reads`,
  `cornucopia_repo_hydrate::emit_pipelined_level`); a run of checked-SQL read
  models in one `invokes` entry joined (`decisions::render_sql_providers_joined`,
  `ExecutionRenderFacts.pipelined_reads`). `COMMIT` is never pipelined with
  the request's statements: a statement issued after a queued `COMMIT` would
  run outside the transaction and without the RLS session.
- **Consumer migration**: hand-written code keeps compiling (wrappers). A test
  stub or hand impl of a generated command/query handler is unaffected; code
  matching `DbTx` exhaustively must handle `DbTx::Unit`. The generated
  `HookTxAdapter` is unchanged.
- Gates: `cargo test -p codegraph-generate --lib -- unit_of_work
  a_child_level_reads_in_one_round_trip` and the compile pins
  (`worker_wasm_compile_tests -- --ignored`, the #536 teeth leg now refused at
  `after_commit`'s `Send` bound; `grafeo_e2e_tests ::
  grafeo_generated_code_compiles`). Record:
  `docs/tdd/1086-unit-of-work.tdd.md`. Recorded follow-ups: a live
  round-trip-counting gate, hosted-Hyperdrive pipelining verification (the
  `db_pipelining = false` escape hatch exists for it), and grandchild levels
  of sibling children joined across siblings.

## Sorted lists on cornucopia (issue #1153)

`?sort=` runs its own query, `list_{e}_sorted`
(`cornucopia_queries.rs::write_sorted_list_query`), so the default list and the
statement function built from it keep their text. Each sortable column is a pair
of `CASE` terms and `id` ends the order, as on SeaORM. Both providers sort by
`sort_columns_for_tree`. With `db_statement_functions` a sorted request takes
the expanded path. Gate: `cornucopia_list_filter_tests` (`-- --ignored`
compares the pages with Postgres).

## Batched child hydration on cornucopia (issue #997)

On Workers + Hyperdrive every statement is a remote round trip, so the
cornucopia repository plane must issue a number of statements that does NOT
grow with the row count.

- **SQL** (`db/cornucopia_queries.rs::write_child_queries`): every child
  table, at any depth, emits `list_{e}_{child}_batch (parent_ids) : (id,
  batch_parent_id, …)` with `WHERE "{fk}" = ANY(:parent_ids::uuid[])`,
  beside the unchanged per-parent `list_{e}_{child}`. Junctions emit
  `list_{e}_{junction}_batch` the same way (`ORDER BY "created_at"`).
- **Adapter** (`ddd/cornucopia_repo_hydrate.rs`): `emit_rows_prefetch` loads
  each child level ONCE for a page (`hydrate_ids`, then `child_ids` for the
  next level) into `{field}_by_parent` maps, and
  `emit_response_expr_prefetched` takes each row's slice out of them.
  `emit_response_expr` (single row) does the same with `[row.id]`, so a get
  costs one statement per child table, not one per child row. Row loops
  (list, design finders, lineage, tree, include batches) hoist the prefetch
  above `for row in rows {`.
- **Cost**: a list page is count + page + one statement per child table at
  any depth + one per junction.
- Tests: `ddd/cornucopia_repo_batch_hydration_tests.rs` (no statement in a
  row loop), `db/cornucopia_batch_queries_tests.rs`,
  `cornucopia_batch_hydration_tests` (generated two-level model; the
  `#[ignore]` leg checks against Postgres that the batched reads equal the
  per-parent reads, 200 × 5 × 3, ops `runtime` shard). Any test stub of
  `cornucopia-queries` that compiles an adapter with child tables must
  declare the `_batch` functions (see `worker_wasm_compile_tests`).

### List filters run in SQL (issue #999)

- **SQL** (`db/cornucopia_list_filters.rs::list_filter_params`, the single
  source for both the statements and the adapter binds): every direct
  filter field, the `parent_ref` FK (child-role lists are scoped by it), and
  every nested filter is a nullable parameter `f_{key}?` (`.` → `__`) of
  `list_{e}`, `count_{e}` and both `_including_deleted` variants:
  `(:f_x::text IS NULL OR "col" = :f_x::text::{cast})`, nested filters as
  `EXISTS` (grandchildren through the intermediate table). There are no
  `filter_{key}` statements and no in-memory filtering, so `total` is the
  filtered count and pages are full.
- **Bind order**: cornucopia numbers `$n` by FIRST OCCURRENCE of `:name` in
  the body, not by the annotation order. The adapter binds the filters in
  predicate order, then `&page_size_i, &offset`
  (`cornucopia_repo_list_filter_tests::adapter_binds_follow_the_placeholder_order`).
- **Pages are 0-based** on both providers: `OFFSET page * page_size`.
- **A paged order ends with `id`** on both providers (issue #1144): rows of one
  transaction share `created_at`, so without it tied rows repeat on or vanish
  from pages. The semantic search has no tiebreaker: it takes no page, and
  before PostgreSQL 17 a second sort key disables its HNSW index.
- **Handler**: a non-text filter value that does not parse as its type
  (uuid, integer, float, bool, decimal, date, datetime) is a 400
  (`invalid_filter_value`, `api/handler/mod.rs::filter_value_checks`), never
  a 500 or a silent miss.
- Tests: `ddd/cornucopia_repo_list_filter_tests.rs`, and
  `cornucopia_list_filter_tests` (the `#[ignore]` leg checks against
  Postgres that for every filter combination `count` is the filtered count
  and 0-based pages partition it; ops `runtime` shard). Test stubs of
  `list_{e}` / `count_{e}` take one `&Option<String>` per filter parameter.

### Range filters (issue #1001)

- **Syntax**: `?filter[x][gte|lte|gt|lt]=v` on every ORDERABLE direct filter
  field (`filter_value_kind` i32/i64/f32/f64/decimal/date/datetime,
  `db/cornucopia_list_filters.rs::is_orderable_kind`). uuid, bool, text and
  nested `a.b` keys are equality-only. No config: numeric/date fields only
  become filters through an explicit `filter_fields` list.
- **Handler**: `ListParams.filter` is `HashMap<String, qs_query::FilterParam>`
  (`Eq(String)` | `Ops(HashMap)`, serde untagged over serde_qs). Operators are
  flattened into the repository filter map as the key `x[op]`; an operator
  on a non-orderable key (`ORDERABLE_FILTER_KEYS`), an unknown operator, or
  an unparseable operand (`invalid_filter_value`) is a 400.
- **Cornucopia**: `list_filter_params` appends `f_{x}__{op}` after each
  orderable field's equality parameter, `(:f_x__gte::text IS NULL OR "col"
  >= :f_x__gte::text::{cast})`, so the SQL and the binds stay in lockstep.
  Orderable filters therefore add 4 parameters each to list/count (and the
  test stubs).
- **SeaORM**: `query_search.rs::emit_typed_filter_parse` (shared by direct,
  range and nested filters) parses every value to its column type, then
  `.eq/.gte/.lte/.gt/.lt(parsed)`.

### Sparse fieldsets on list (issue #1002)

- `?fields[{module_name}]=a,b` (JSON:API sparse fieldset) on list endpoints:
  only those members plus `id` are returned, and child collections not named
  are NOT read. Absent = today's output. An unknown type or member is a 400.
  The allow-lists are `{E}Response::FIELD_NAMES` / `CHILD_FIELDS`
  (`domain_types/dto_response.tera`, JSON member names honour
  `dto_key_casing`).
- The repository `list` takes a trailing `children:
  Option<&HashSet<String>>` (`None` = hydrate all; query service
  `list_filtered_sparse`, `list_filtered` passes `None`). Cornucopia
  (`cornucopia_repo_hydrate.rs::emit_rows_prefetch_gated`) and SeaORM
  (`query_search.rs::emit_gated_list_reads`) gate each top-level child and
  junction read on it; a skipped child's grandchildren are skipped with it.
  Get, design finders, lineage and include stay ungated.
- We follow JSON:API parameter NAMES only; responses keep the plain
  `{data, total, page, page_size, meta}` shape (no JSON:API crate).

## Template Overrides

### The `--template-dir` flag

Available on `generate`, `run`, and `init` commands. May be specified multiple times; later directories take precedence.

```
Paths to additional template directories. Templates in these directories
shadow codegraph's built-in templates by name. May be specified multiple
times; later directories take precedence.
```

### How template shadowing works

Implemented in `crates/codegraph-generate/src/template_engine.rs`:

1. **`create_tera_with_overrides()`** loads the built-in templates embedded via that crate's build.rs first
2. It then iterates override directories in order, calling `merge_tera_dir()` for each
3. **`merge_tera_dir()`** walks each directory, reading `.tera` files and registering them by their relative path name
4. A template with the same relative path from a later directory **shadows** the earlier one — no merging, full replacement

**Embedding watch (issue #718).** `build.rs` embeds every `templates/**/*.tera`
and emits one `cargo:rerun-if-changed` directive **per file**, from the same
walk that produces the embed list, plus one for the `templates/` directory
(which is what catches added/removed files). The per-file set is pinned by
`template_engine::tests::every_embedded_template_is_watched_for_content_changes`
(manifest `CODEGRAPH_TEMPLATE_WATCH` vs the on-disk tree, naming any unwatched
template) and `the_build_script_emits_the_watch_manifest_it_publishes` (the
directive loop itself, which a manifest-only check cannot see). On a
**pre-#718 checkout** only the directory was watched, and a false green after
an in-place `.tera` edit was reported twice (#718) — the exact cause is
toolchain/filesystem dependent (cargo ≥ 1.100 also re-embeds through rustc
dep-info, so it did NOT reproduce on the machine that landed the fix). Force
the re-embed before trusting a mutation result:
`touch crates/codegraph-generate/build.rs`.

### Available Tera custom filters

| Filter | Description |
|--------|-------------|
| `snake_case` | Converts a string to `snake_case` |
| `upper_camel` | Converts to UpperCamelCase (strips trailing `Type` suffix first) |
| `lower_camel` | Converts to lowerCamelCase (serde `rename_all = "camelCase"` semantics, issue #554) |
| `pascal_case` | Converts to PascalCase |
| `kebab_case` | Converts to `kebab-case` |
| `pluralize` | Pluralizes a word (simple rules: `s`/`es`/`ies`) |
| `truncate_pg` | Truncates to PostgreSQL max identifier length (63 chars) |
| `dollar_quote` | Wraps a string in single quotes with proper escaping |
| `strip_pg_quotes` | Removes double-quote characters from PostgreSQL identifiers |
| `quote_pg` | Double-quotes a PostgreSQL identifier if it is a reserved word |
| `js_template_literal` | Escapes prose (backslash, backtick, `${`) for interpolation into a JS/TS template literal (issue #560) |
| `rust_doc` | Keeps multi-line prose inside a line comment: `/// {{ x | rust_doc(prefix="/// ") }}` writes `prefix` before every continuation line (single-line values unchanged; issue #604). Rust generators use `CodeWriter::push_doc_lines` for the same rule |

### Example: overriding SQLite templates

```bash
# Override the SQLite table template with a custom version
cargo run -- run --schemas schemas/ --classifier classifier.toml \
  --config domains.toml --output out/ \
  --template-dir ./my-overrides/

# Multiple override directories; later ones win
cargo run -- generate --config domains.toml --output out/ \
  --template-dir ./team-templates/ --template-dir ./local-tweaks/
```

Place a `.tera` file at the matching relative path to shadow it. For example, `my-overrides/db/sqlite/table.tera` shadows `crates/codegraph-generate/templates/db/sqlite/table.tera`.

## Database Dialect Support (feat/sqlite-support)

### Overview

Codegraph supports configurable database target dialects via the `SqlDialect`
trait. Currently two dialects are implemented:

| Dialect | `database_target` value | Key features |
|---------|------------------------|--------------|
| PostgreSQL | `"postgres"` (default) | UUID, JSONB, TIMESTAMPTZ, RLS, extensions, PL/pgSQL, schemas |
| SQLite | `"sqlite"` | TEXT, INTEGER, no RLS, inline triggers, FTS5, STRICT tables |

### Architecture

```
profiles.toml                           database_target from features
    │                                           │
    ▼                                           ▼
BuildPlan                             ───►   ProjectConfig.database.database_target
    │                                           │
    ▼                                           ▼
DB Generators (ddl, entity, etc.)     ───►   SqlDialect trait
    │                                           │
    ▼                                           ▼
Tera templates                              {{ project.database_target }}
templates/db/sqlite/*.tera               (available in all template contexts)
```

### SqlDialect trait

Defined at `crates/codegraph-generate/src/db/dialect.rs`:

- **30+ methods** covering: type mapping, default expressions, feature flags,
  identifier handling, trigger syntax, FTS engine selection, plus
  `validate_column_type` (per-dialect column-type legality)
- `DatabaseTarget` enum: `Postgres`, `Sqlite` (default: `Postgres`)
- Factory: `dialect_for_target(DatabaseTarget)` returns `Box<dyn SqlDialect>`
- 14 unit tests

### SQLite STRICT validation + parse gate

Two generation-time gates keep invalid SQLite DDL from ever reaching a
migration file (previously `DATE`, `NUMERIC(10,2)`, and `BYTEA` columns
passed through raw into STRICT tables and failed at `sqlite3` apply time):

1. **Semantic type check** (`dialect.rs` `SqliteDialect::validate_column_type`,
   wired into `apply_dialect_type_mapping` in `db/ddl/mod.rs`): every column type
   must either map via `map_pg_type` or be a native STRICT type
   (`INT`/`INTEGER`/`REAL`/`TEXT`/`BLOB`/`ANY`). `DATE` → `TEXT` (ISO-8601,
   lossless), `BYTEA` → `BLOB`, precision-suffixed numerics → `REAL`. Range
   types (`DATERANGE`, ...) and array types (`TEXT[]`, ...) are deliberately
   unmapped and REFUSED — coercing them to TEXT would silently lose their
   operators. Unrepresentable types are a hard generation error naming the
   table and column.
2. **Parse gate** (`db/sqlite_gate.rs`, sqlglot-rust `=0.13.2`): every
   generated SQLite statement must parse under the SQLite dialect before the
   file is emitted. Trigger bodies (`CREATE TRIGGER ... BEGIN ... END;`) are
   skipped textually (sqlglot-rust has no trigger grammar); everything else
   (tables, indexes, FTS5 virtual tables, views) must parse. Postgres output
   is NOT gated — it contains PL/pgSQL the generic parser rejects. Known
   limitation: a template regression inside a trigger body is not caught.

### Profile configuration

```toml
[profiles.default.features]
database_target = "sqlite"     # default is "postgres"
```

The `database_target` value is parsed from the `[features]` table in
`profiles.toml` and stored in `BuildPlan.database_target`. It's propagated
to all templates via `ProjectConfig.database.database_target`.

### SQLite templates

Located at `crates/codegraph-generate/templates/db/sqlite/`:

| Template | Purpose |
|----------|---------|
| `table.tera` | CREATE TABLE with STRICT mode, TEXT types |
| `entity.tera` | SeaORM entity without `schema_name` attribute |
| `trigger.tera` | Inline CREATE TRIGGER (no PL/pgSQL) |
| `fts.tera` | FTS5 virtual table with sync triggers |
| `codelist.tera` | INSERT OR IGNORE for idempotent seed |
| `rls.tera` | Placeholder (SQLite has no RLS) |
| `domain_event_trigger.tera` | Simple event table insert (replaces pgmq) |

Generators select the template directory based on the dialect. The existing
`templates/db/` templates remain the PostgreSQL originals and are untouched.

### Adding a new dialect

1. Add a variant to `DatabaseTarget` in `dialect.rs`
2. Implement `SqlDialect` for the new target
3. Add templates under `templates/db/<target>/`
4. Register the dialect in `dialect_for_target()`
5. Unit tests in `dialect.rs` `#[cfg(test)]` block

## Ops Harness (codegraph-ops + `ops` generator)

### Overview

`crates/codegraph-ops` is a Rust test & deploy harness for codegraph-generated
apps — a re-imagining of the hand-written bash suite (`test.sh`,
`lib/common.sh`, `lib/migrate.sh`, `deploy/smoke-test.sh`,
`scripts/quality-check.sh`) that hr-specs used to maintain (hr-specs has been
ported onto the harness; its bash suite is deleted). It is
configuration-driven and extension-pluggable so every codegraph consumer
shares the same harness while keeping their project-specifics (Xero/Stripe/IRD
integrations, UI-sync rsync steps, integration migrations) as manifest hooks
and extensions.

### Architecture layers

| Layer | Location | Notes |
|-------|----------|-------|
| **Manifest types** | `crates/codegraph-config/src/ops_manifest.rs` | `OpsManifest` (serde TOML): app name, servers/ports, db targets, supabase, capabilities, hurl, hooks, extensions, smoke entity, api version |
| **Harness crate** | `crates/codegraph-ops/` | Runtime: `cli.rs` (clap), `config.rs` (`OpsConfig` resolution), `proc.rs` (SIGTERM→SIGKILL supervision, `Supervisor`, `run_streaming` labeled streaming), `db.rs` (psql wrapper, extension validation), `migrate.rs` (phased migrations, supabase symlinks), `supabase.rs` (the pinned Supabase CLI spec + postgres image, issues #743/#708; the shared `compatibility_gate` probe — one predicate for the `db_integration` band tests, the idempotency twin, and the api suite's shape-B already-up check), `suites/*` (api, cli, ui, e2e, workers, smoke, quality), `ext.rs` (extension protocol + hooks + `HookPolicy`), `metrics.rs` (stage TSV/JSON export), `doctor.rs` (state report + stage-0 fast-doctor subsets), `registry.rs` (`.testkit/services.json` advisory services registry), `freshness.rs` (generator-rev check), `results.rs` (`--results` JSON writers), `bundle.rs` (failure artifact bundles), `pwcache.rs` (Playwright transpile-cache hygiene), `wait.rs`, `env.rs`, `pg.rs` (`PgTarget`) |
| **Generator** | `crates/codegraph-generate/src/ops.rs` | Global generator `ops` — emits `codegraph-ops.toml` + `testkit/` crate into generated output |
| **Templates** | `crates/codegraph-generate/templates/ops/` | `testkit_cargo.tera`, `testkit_main.tera` (shadowable via `--template-dir`) |
| **Profile gating** | `profiles.toml` + `profile/capabilities.rs` | `ops_backend` feature; `cap("ops", Global, Common, &["ops_backend"], &[])` |
| **Contract test** | `crates/codegraph/tests/ops_generator_tests.rs` | Emitted manifest must parse via `OpsConfig::load` (cross-crate) |

### Subcommands (run via the generated testkit binary)

```
cargo run -p testkit -- api        # preflight, migrate, hurl, curl smoke, RLS, shutdown
                                   # shape B (issue #709): a target that already serves the Supabase band
                                   # (compatibility_gate == Run) is used as-is — no `supabase start` spawn,
                                   # no manifest [[supabase]] needed in that mode
cargo run -p testkit -- cli        # CLI e2e (starts API first)
cargo run -p testkit -- e2e        # Supabase → generate → migrate → build → Playwright
cargo run -p testkit -- ui         # Playwright only (API must be running)
cargo run -p testkit -- full       # api then e2e (always both; worse exit code wins)
cargo run -p testkit -- workers    # workers topology: regenerate → migrate → build → boot → smoke + hurl
cargo run -p testkit -- smoke      # remote deployment smoke test
cargo run -p testkit -- quality    # cargo test/clippy/fmt + generate + check
cargo run -p testkit -- clean      # stop services, remove generated output (keeps test-results/)
cargo run -p testkit -- clean --deep # also remove test-results/ triage artifacts
cargo run -p testkit -- doctor     # one-shot state report (tree, binaries, DBs, ports, tools, disk)
cargo run -p testkit -- bundle     # assemble a failure artifact bundle on demand
cargo run -p testkit -- ext <name> # run a test extension
cargo run -p testkit -- ext --list # list registered extensions
```

Subcommand flags: `api --no-migrate` / `--rebuild` / `--regen` (stage 11
regeneration validation), `e2e --skip-ui-build` (degrade a failed SvelteKit
production build to a warning; the preview may serve a stale bundle) and
`e2e --retry-failed` (in-session `--last-failed` rerun; a green retry counts
as transient), `clean --deep`, `smoke` flags below. `e2e`/`ui` pass trailing
args through to Playwright (`testkit e2e -- --last-failed`).

Global flags: `--config FILE` (manifest path), `--keep`, `--skip-build`,
`--skip-generate`, `--release` (steers BOTH builds — the generated app AND
the graph-binary regen `cargo run --release -p <graph> -- run`, #307; e2e/
workers regen is always release), `--verbose` (unmutes quiet stages —
dependency installs, browser downloads — and echoes each stage's full
captured output; failure tails print regardless), `--metrics FILE` (stage
timings; TSV or JSON via `--metrics-format tsv|json`, default tsv),
`--metrics-format`, `--results FILE` (machine-readable JSON report; api,
e2e, workers), `--retry N` (retry failed hurl files in the api suite up to
N times, default 0), `--pw-retries N` (Playwright `--retries=N` for e2e/ui),
`--allow-gen-errors` (tolerate generation errors instead of failing),
`--allow-gen-rev-mismatch` (downgrade the generator-rev check to a warning),
`--clear-cache` (clear the Playwright transform cache at run start),
`--reuse` (reuse a registry-known service on a needed port instead of
taking it over), `--no-bundle` (skip the automatic failure artifact
bundle), `--codegraph-root PATH` (exported as `CODEGRAPH_ROOT` for hooks
and generated path-dep normalization), `--headed`, `--grep PATTERN`
(repeatable).

When `--config` is absent the manifest is auto-discovered: walk UP from the
cwd looking for `codegraph-ops.toml`, then walk UP from the testkit
executable's directory (cli.rs `find_manifest()`).

Failures print a `hint:` line when the error type has one (missing tools,
config mistakes, port conflicts — `error::hint()` in `cli.rs`).

Manifest values support `{env:VAR}` indirection for `database.*.password`
and `supabase.anon_key`/`service_key`/`jwt_secret` (`config.rs`
`resolve_env()`): unset variables expand to empty; plain strings pass
through unchanged.

`smoke` flags: `--api-url`, `--web-url`, `--expected-commit`,
`--auth-health-url`, `--worker URL` (repeatable for worker pings).

`quality` accepts extra cargo gate names (e.g. `doc`) as trailing args.

Exit codes: 0 success; 1 any harness-reported failure (config error, missing
tool, failed checks or tests); 2 timeout. Usage errors (unknown flags) exit
2 via clap before the harness runs.

### Runbook (`docs/ops-testing.md`)

The full runbook — per-suite stage maps with expected durations at consumer
scale, freshness model, artifact-triage guide, env-var reference, and the
failure-signature → cause → fix playbook (every row from a real hr-specs
validation-run incident) — lives in `docs/ops-testing.md`. Subsystem map
(all shipped on the ops-reliability branch):

- **Streaming/timing** (`proc.rs` `run_streaming`): every long spawn streams
  labeled per-line output (`[build] Compiling …`), stage durations print on
  completion, failure tails (last 50 lines) ALWAYS show, hooks are timed as
  separate `hook <name>` metrics rows; `--metrics` JSON gains per-stage rows
  plus a TOTAL row.
- **Services registry** (`registry.rs`, `--keep`/`--reuse`): every service a
  `--keep` run leaves is recorded in `.testkit/services.json` (advisory —
  corrupt/missing never breaks a run). Port preflight takes over a
  registry-known prior server by default (SIGTERM→SIGKILL on the recorded
  pid) or reuses it with `--reuse` (caveat: it may serve a stale build);
  unknown occupants keep the `fuser -k` error. `clean` kills by registry pid,
  sweeps api/ui + workers ports (gateway 8787 + worker range), removes
  sveltekit logs, and KEEPS `test-results/` unless `--deep`.
- **Freshness** (`freshness.rs`, `preflight.rs`): binary-vs-src mtime check,
  e2e stage-0 pre-check under `--skip-build`, and the generator-rev check —
  `.codegraph-manifest.json` `codegraphCommit` vs the testkit's embedded
  `CODEGRAPH_OPS_REV`; mismatch is a hard error (`--allow-gen-rev-mismatch`
  downgrades; missing manifest warns).
- **Playwright cache hygiene** (`pwcache.rs`, `--clear-cache`): the
  content-hash-addressed transform cache (`/tmp/playwright-transform-cache-*`)
  is cleared wholesale before Playwright (e2e/ui automatically; the flag
  forces it for other suites).
- **Failure bundles** (`bundle.rs`): suites assemble
  `{root}/test-results/artifacts-<ts>/` on failure (`--no-bundle` skips;
  `testkit bundle` on demand) with `logs/`, `hurl/`, Playwright summary
  files, the run's results/metrics, and a `bundle.json` manifest; 200 MB
  soft cap (tail-copy) + keep-3 pruning (`[doctor]`/`[bundle]` manifest
  sections tune doctor disk thresholds and bundle caps).
- **Doctor** (`doctor.rs`): 8 sections (manifest, output tree, binaries,
  databases, ports, extras, tools, disk & caches); stage-0 `run_fast_doctor`
  subsets ("Fast doctor" marker) gate api/e2e before long stages.
- **Results** (`results.rs`): `--results FILE` carries the completed-run
  `ResultsReport` (passed/failed/failures/stages/`hook_failures`/exit);
  failures before the summary stage write the flat `EarlyFailureReport`
  (`suite`/`manifest`/`stage`/`error`/`exit`) instead.

### Extension protocol

- `ext::TestExtension` trait: `name()`, `requires_api_running()`,
  `run(&OpsContext)` — consumers register via `register_extension()` in the
  generated testkit `main.rs` (see `templates/ops/testkit_main.tera`).
- Manifest `[[extensions]]` entries with `exec` run out-of-process via `sh -c`
  (language-agnostic; how hr-specs' Xero/Stripe/IRD-style integrations plug in).
- Manifest `[[hooks]]` entries run at pipeline points: `pre_generate`,
  `post_generate`, `post_migrate`, `pre_e2e`, `post_e2e`, `pre_api`,
  `post_api`, `pre_playwright`.

### Manifest (`codegraph-ops.toml`)

Seeded by the generator from `ProjectConfig`/`BuildPlan` (app name, ports,
db targets, capabilities, api version). Consumers extend:
`database.*.reset_sql`/`seed_sql`, `database.api.grant_role` (default
`app_user`) / `database.api.grant_strict` (default `false`; when `true` the
api suite hard-fails if the grant role is missing DML on any domain table
after migration instead of warning), `database.api.allow_schema_drift`
(default `false`; when `true` the migrate's final drift check warns instead
of failing — issue #990), `supabase` dir + keys,
`hurl.dir`/`skip`/org ids, `smoke.entity` (entity used for the api suite's
curl CRUD checks) + `api_version` (route prefix, default `v1`), `ui_dir`
override (for monorepo sync setups), `[doctor]` (`min_free_gb`, default 2 /
`warn_free_gb`, default 10 — disk headroom gates), `[bundle]` (`max_mb`,
default 200 / `keep`, default 3 — failure-bundle cap and pruning), hooks
(each `[[hooks]]` entry takes `fatal` — missing means fatal, see below),
extensions. The `ops` generator also seeds an optional `[workers]` plan
(`profile`, `output_dir`, sorted `domains`, `binary_prefix`,
`gateway_port`, `worker_base_port`) from the run's profile + topology, so
`testkit api --workers` is portable: a consumer with a profile named
`default`, output `.` (manifest-relative, i.e. the generated root),
gateway 8787 and worker base 8791 needs no manifest edits. Absent
`[workers]` keeps the historical hr-specs fallbacks
(`workers-cornucopia`, `generated-workers`, the known domain list). Gate:
`ops_generator_tests::workers_plan_seeds_the_run_profile_and_manifest_relative_output`
+ `codegraph-ops` `worker_plan_supports_a_ten_domain_default_profile_consumer`.
The live 10-domain boot gate is a recorded follow-up (it needs a full
workers fixture + Postgres).

### Migrations evolve an existing database (issue #990)

`codegraph-ops/src/migrate.rs::run_api_migrations*` (the `testkit api`
migrate) builds a fresh database AND evolves one migrated by an older
release. `CREATE TABLE IF NOT EXISTS` alone never changes an existing table,
so the phases are: 0 schemas → 1 tables (FK lines stripped) → **1b evolve** →
2 FKs → 3 FTS/embeddings/views → 4 RLS/triggers → grant sweep → **5 drift
check** → `platform._migrations` record.

- **Declared shape without type normalisation** (`schema_drift.rs`): every
  `CREATE TABLE` block of a GENERATED table file (one carrying the
  `table.tera` `-- Table: ` marker; hand-maintained platform files evolve
  themselves with explicit `ADD COLUMN IF NOT EXISTS`) is replayed in ONE
  psql session as `CREATE TEMP TABLE pg_temp.<same name> (<body>)` (inline
  `REFERENCES` / table FKs stripped), and the catalog rows of the temp and
  live tables are compared (`format_type`, `attnotnull`, `pg_get_expr`,
  `pg_get_constraintdef`; same table name ⇒ same automatic constraint
  names). Columns added by any `ALTER TABLE … ADD COLUMN` in the set (FTS
  `search_vector`, embeddings, RLS user scope) are never stale.
- **1b evolve** applies only ADDITIVE differences, one statement each: new
  columns (`ADD COLUMN IF NOT EXISTS` with the declared type, default and
  nullability), new CHECK/UNIQUE/PK constraints, a changed same-name
  constraint (`DROP CONSTRAINT …, ADD CONSTRAINT …` in one ALTER), relaxed
  or tightened nullability, defaults. A new NOT NULL column without a
  default fails on a populated table and is reported naming the column
  ("declare a default, or backfill it in a hand-written migration").
- **Destructive differences are never applied**: a live column the model no
  longer declares, a type change, a generation change. They are reported
  with the SQL to review and hand-write (`ALTER TABLE … DROP COLUMN …;`, or
  `RENAME COLUMN` — a rename is indistinguishable from drop+add), e.g. as a
  `9xxxxx_*.sql` file in the migration set.
- **2 FKs**: every `ALTER TABLE … ADD CONSTRAINT … FOREIGN KEY` line runs in
  its own `DO` block, skipped when `pg_constraint` already has it, with a
  per-constraint `WARNING` (`codegraph_fk_failed|<table> <name>|<error>`) on
  failure — no more 200-line batches failing as a whole on a re-run.
- **5 drift check**: the comparison is repeated plus every declared FK's
  existence; any difference fails the run with a per-table diff (plus the
  statements that failed earlier) and records nothing. `MigrateOptions {
  grant, drift: DriftPolicy::{Fail (default), Warn} }` via
  `run_api_migrations_with`; manifest `database.api.allow_schema_drift = true`
  selects `Warn`.
- Gates: `codegraph-ops` `schema_drift::tests` (scanner, diff, FK script) +
  `db_integration -- --ignored migrations_evolve_an_existing_database` (v1 →
  rows → v2 with new optional/required-with-default/FK/CHECK/widened CHECK
  and a dropped field → refused → hand-written drop → clean → re-run no-op
  → NOT NULL without default refused).
- Follow-ups: versioned per-release forward migrations (issue item 5); the
  generated app's boot runner (`boot_migrate.rs`) still applies files
  whole-file and does not evolve tables.

### `[hurl].skip` matches the unnumbered contract (issue #899)

A `[hurl].skip` entry matches a file by exact basename OR by the same
unnumbered key (`codegraph_config::ops_manifest::hurl_skip_key` strips
`.hurl` and a leading `NN_`/`NNx_` ordering prefix), so
`28_leave_leave_request_actions.hurl`, `leave_leave_request_actions.hurl`
and `leave_leave_request_actions` all name the same contract — an entry
written against a pre-#899 positional number keeps naming its contract.
Both runners (`api`, `workers`) and `testkit doctor` WARN once per entry
that matches no file (`OpsHurl::unmatched_skips` — always a stale entry).
The workers `DEFAULT_HURL_SKIPS` stay EXACT (they name consumers'
hand-authored files; an unnumbered match could swallow a generated
contract). Stage 8 picks the skip entry whose key is `rls_isolation`, never
`skip.first()`. Gates: `cargo test -p codegraph-config --lib hurl_skip`,
`cargo test -p codegraph-ops --lib skip`, and `hurl_contract_tests ::
adding_an_entity_never_renames_an_existing_contract`.

### The api suite regenerates from clean (issue #796)

`testkit api` regenerates in place (manifest `graph_binary` + `schemas_dir`)
and then discovers contracts by listing `hurl.dir`, so a contract (or
migration) the PREVIOUS generation wrote and this one no longer writes used
to be hurl'd against the new app unless the consumer authored a
`pre_generate` wipe hook. `suites/api/stale_sweep.rs` closes it without ever
deleting a file the harness cannot prove was generated: after the
`pre_generate` hooks it snapshots `{app_dir}/.codegraph-manifest.json` (the
generator's ownership record) and removes it so the generator writes a FRESH
one instead of merging; after a successful regeneration it deletes exactly
`prior − regenerated` and logs `regen sweep: removed N stale file(s) a
previous generation wrote (roots: …)` (or `no prior … nothing removed`). A
failed regeneration restores the prior manifest byte-for-byte; a regeneration
that wrote no manifest refuses to sweep. Never swept: the ops manifest the
suite was loaded from, `testkit/`, and absolute/escaping entries.
Hand-authored contracts are never in a manifest, so `output_dir = "."` and a
shared `hurl.dir` stay safe. Boundary: only the `app_dir` root's manifest is
consulted (separate `domain_types_base`/`hooks_api_base` roots are not swept),
and output another profile's run accumulated into the same root counts as
"not regenerated" and is removed. The review fixture is unaffected (no
`graph_binary`; its gates regenerate through the swept, locked recipe).
Gates: `cargo test -p codegraph-ops --lib -- stale_sweep` (5).

### Migration tracking (issue #756 — ONE table for boot + band)

Every migration plane shares ONE tracking table, so a generated app boots over
an already-migrated database (ops-harness band, admin-CLI run, boot, or a
`sea-orm-cli` hand-run) and applies NOTHING:

- **Postgres**: `platform._migrations (name TEXT PRIMARY KEY, checksum TEXT
  NOT NULL, applied_at TIMESTAMPTZ NOT NULL DEFAULT now())`. **sqlite** (boot
  side only — the ops harness is Postgres-only): a top-level `_migrations` with
  sqlite types. `name` is the full migration filename (the SeaORM
  `MigrationName` convention); `checksum` is FNV-1a 64-bit lowercase hex over
  the ORIGINAL file bytes, implemented inline in the generated code and in
  `codegraph-ops` (no new dependency; the `codegraph-ext-points` helper
  pattern).
- **The three writers**: the ops band (`codegraph-ops/src/migrate.rs::
  run_api_migrations_with_options`, records after every phase, the app-role
  grant sweep AND the schema drift check (issue #990) succeed — a partial or
  drifted band records nothing), the admin-CLI engine
  (`templates/scaffold/migration.tera` → `src/migration.rs`), and the CLI-less
  boot runner (`templates/scaffold/boot_migrate.tera` →
  `src/boot_migrate.rs`, emitted only when `has_admin_cli = false`;
  `templates/scaffold/boot_migrate/probe.tera` is its raw-band probe
  fragment). `server.tera`'s CLI-less boot branch calls
  `crate::boot_migrate::run_boot_migrations(&db)`; the SeaORM
  `migration::Migrator` is no longer the boot path. The standalone `migration`
  crate stays emitted and UNCHANGED (it is the sea-orm-cli-compatible hand-off
  surface).
- **Boot**: resolves `migrations/` with the retired fallback's order
  (`MIGRATIONS_DIR` → manifest-relative `<repo>/migrations` → `./migrations`),
  takes the harness advisory lock (`pg_advisory_lock(73287328)`; sqlite none),
  skips a tracked file whose checksum matches, applies + records the rest
  whole-file in a per-file transaction (record inside it), and treats a
  CHANGED tracked file as a HARD, NAMED error naming the file, the recorded
  checksum and the current one — never a silent re-apply over an existing band.
- **Rename adoption** (issue #863, every boot): an untracked file whose name
  minus its numeric prefix AND checksum match a tracked row whose own file is
  gone is the same migration renumbered — recorded, never re-applied
  (`boot-migrations: adopted N renamed file(s)`). Changed bytes never match,
  so changed SQL still applies. Gates:
  `boot_migration_tests::boot_runner_adopts_renumbered_migrations_by_base_name_and_checksum`
  + `-- --ignored renumbered_migrations_are_adopted_and_changed_ones_still_apply`.
- **Adoption** (only when `platform._migrations` is absent or empty, BEFORE
  anything is applied): tier 1 `seaql_migrations` rows (version = full
  filename — the SeaORM migration crate / `sea-orm-cli` band; this keeps the
  `review_api_suite` bookkeeping shim green), tier 2 legacy
  `schema_migrations` rows (the pre-#756 CLI engine records the filename
  WITHOUT `.sql`; both spellings are accepted), tier 3 a per-file
  object-existence probe for raw old harness bands — a file is adopted when
  the object it creates (or the table a seed/`INSERT INTO`/`ALTER TABLE`/
  `CREATE INDEX`/`CREATE TRIGGER`/`CREATE POLICY`/`GRANT … ON` targets) already
  exists (`pg_class`/`pg_type`/`pg_proc`/`pg_namespace`/`pg_extension`, one
  catalog read for the whole band). A `CREATE EXTENSION` anchor is weak
  evidence (images preinstall pgcrypto/uuid-ossp/pg_tle/pgmq), so it is used
  only when the file defines no other probed object; a `CREATE SCHEMA platform`
  anchor is distrusted when the tracking table pre-existed (the runner created
  that schema). Unrecognized files are NOT adopted — they apply, and a
  genuinely incompatible raw band fails loudly. Adopted rows record the
  CURRENT checksum, so drift is detectable from then on.
- **Interop direction**: a `sea-orm-cli` / hand-run band writes
  `seaql_migrations`; the next boot adopts it into `platform._migrations` and
  re-applies nothing. `GRAPH_FORMAT_VERSION` did NOT move in #756 (no
  graph/schema change).
- Gates: `cargo test -p codegraph --test boot_migration_tests` (node-free pins:
  sqlite branch, the named drift error, the CLI engine's shared table +
  legacy-adoption read, the server boot wiring) and `-- --ignored` (the live
  lane: ops-band→boot applies nothing, fresh double boot, seaql adoption, raw
  probe adoption, checksum drift named + DB untouched; builds the generated app
  once and `cargo check`s the admin-CLI variant as the #551 compile pin) —
  wired into CI's `test-ops-integration` job and `just ops-boot-migration`.
  Deferred to a later wave: #427's fail-on-error semantics, a `--replay-all`
  escape hatch, the full speed acceptance, and the `testkit api` CI-lane
  wiring (`ops_ci_lane_contract` stays ignore-marked).

### Consumer integration guide

1. Add `codegraph-ops` to the consumer workspace deps:
   ```toml
   codegraph-ops = { git = "https://github.com/magick93/codegraph.git", rev = "<pinned>" }
   ```
   Pin the same rev as the other codegraph crates. During development use
   `branch = "<branch>"` plus a `[patch."https://github.com/magick93/codegraph.git"]`
   entry pointing `codegraph-ops` at a local path.
2. Enable the generator: `ops_backend = true` under `[features]` in the
   consumer's `profiles.toml` plus `"ops"` in the profile's generator list;
   regenerate. This emits `codegraph-ops.toml` + a `testkit/` crate.
   `smoke.entity` is auto-seeded from the first entity in generation order
   (codegraph-generate `ops.rs`); the codegraph binary stamps `project.codegraph_rev`
   from its own git rev (`main.rs`) so the testkit `Cargo.toml` pins the same
   rev (see `templates/scaffold/cargo_toml.tera`, `templates/ops/testkit_cargo.tera`).
   Consumers on local path deps (no git rev) keep generated pins working with
   a `post_generate` hook that rewrites the generated path-dep lines
   (hr-specs' `repin-codegraph-path-deps` hook is the reference).
3. Edit the manifest: `database.api`/`database.e2e`/`database.e2e_app` targets
   (+ `reset_sql`/`seed_sql`), `supabase` dir + keys, `hurl.dir`/`skip`/org
   ids, `ui_dir` override (monorepo sync setups), and — for e2e generation —
   `graph_binary` + `schemas_dir` + `classifier` + `domain_config`.
4. Run: `cargo run -p testkit -- api` / `e2e` / `full` / `workers` / `smoke` /
   `quality` / `doctor` / `bundle` / `clean` / `ext <name>`. Add `--results`
   and `--metrics` for machine-readable output in CI.
5. Add project-specifics as `[[hooks]]` and `[[extensions]]` (exec-based
   out-of-process entries) or trait-based extensions (register in the
   `testkit_main.tera` registration hook — `register_extension()` before the
   tokio runtime starts). hr-specs dogfooding: pgmq patch as `pre_e2e`,
   crewbase rsync as `pre_playwright`, hr-reports views as `post_migrate`; an
   extensions crate implements `TestExtension` for ird/stripe/xero and the
   testkit workspace member registers them; a justfile delegates to the
   harness; the bash suite is deleted.

   Hook points, suites that fire them, and fatality (#357 — each hook's
   manifest `fatal` flag decides; MISSING means fatal):

   | Hook | Suite(s) | Fires | Fatality |
   |------|----------|-------|----------|
   | `pre_generate` | api + e2e + workers | Before generation (graph binary build may precede) | per-hook `fatal` |
   | `post_generate` | api + e2e + workers | After generation (before the app build) | per-hook `fatal`; workers: warn-only |
   | `pre_e2e` | e2e | After Supabase start, BEFORE migration symlink + `supabase db reset` | per-hook `fatal` |
   | `post_migrate` | api + e2e | After DB reset/migration (api only when migrate=true) | per-hook `fatal` |
   | `pre_playwright` | e2e | After the API is up, BEFORE the SvelteKit production build | per-hook `fatal` |
   | `post_e2e` | e2e | Every e2e path (success and failure) | ALWAYS warn-only (`fatal = true` cannot escalate) |
   | `pre_api` / `post_api` | api | Around the api suite | per-hook `fatal` |

   Each hook is `sh -c "{exec} {args...}"` in the repo root. A failing fatal
   hook aborts the suite with the hook's output tail; a failing non-fatal
   hook warns and its name lands in the results JSON's `hook_failures`.
   Consumers upgrading from pre-#357 manifests: hooks that previously failed
   without aborting (blanket warn-only) now need explicit `fatal = false`.
   Hooks stream under `[hook:<name>]` and are timed as separate metrics rows.
6. CI wiring: run `cargo run -p testkit -- api --metrics ci.tsv` in a job whose
   Postgres service IS the Supabase postgres image
   (`public.ecr.aws/supabase/postgres:17.6.1.132` — a plain `postgres:<n>`
   cannot serve the band; issue #640/#708). The suite is shape-B (issue
   #709): a target that already serves the band is used as-is, no stack
   startup, no `[[supabase]]` manifest section needed. GoTrue/PostgREST are
   NOT exercised — the persona/auth legs stay the `testkit e2e` lane's job.
   The codegraph repo's own `test-ops-integration` job (Supabase-image
   service + the fail-closed `CODEGRAPH_REQUIRE_SUPABASE` gate) is the
   reference pattern for the DB tier; the api-suite CI lane itself is
   still unwired — its boot blocker (issue #756: CLI-less generated apps
   could not boot over an already-applied band) is FIXED by the shared
   `platform._migrations` table above; the lane wiring is a later wave —
   see `docs/ops-testing.md` §7.

### Platform support & prerequisites

Unix-first (Linux/macOS): process supervision is SIGTERM → grace → SIGKILL
(`proc.rs`), `clean` kills ports via `fuser -k`, and consumer hooks commonly
use rsync. Windows is not supported by the process-supervision/port-kill
paths.

Tool prerequisites (validated per-suite; missing tools error or skip):

- `psql` (db access + extension checks), `curl` (health probes, api suite)
- `hurl` (api contract tests — skipped if absent)
- `npx` + Supabase CLI + Docker (e2e Supabase stack)
- `pnpm` + Playwright chromium (ui/e2e; installed via `playwright install chromium`)

### Adding a feature to the harness

1. Module in `crates/codegraph-ops/src/` (or a new suite in `suites/`).
2. Wire the subcommand in `cli.rs` + flag plumbing.
3. Unit tests alongside; `cargo test -p codegraph-ops`.
4. New long-running stages MUST spawn through `proc::run_streaming` /
   `run_streaming_quiet` (never a bare `Command::output()`) so output
   streams under `[label]` and failures carry a tail.
5. Record stage timings with `config.metrics.begin(name)` / `.end()` (hooks
   and nested work: `pause()`/`resume()`).
6. Route failures through the results writers: suites write their
   `ResultsReport` at the summary stage (success AND failure); anything that
   can fail before the summary is covered by the CLI-level early-failure
   writer, which records the current `output::section()` as the stage — so
   keep `output::section` titles meaningful.
7. If the generated manifest needs new seed values, extend
   `OpsManifest` in `codegraph-config` + the generator in codegraph-generate `ops.rs`.

## `.mox` examples in OpenAPI and form placeholders (issue #1048)

`PropertyNode.examples` (the `.mox` `example` constraint, pherolang#519) seeds
the hurl fixtures (#1043). The same values now reach two more planes, from
ONE helper, `codegraph_generate::examples`:

- **OpenAPI**: `DtoField.example_args` (`schema_examples_arg`) renders
  `#[schema(examples(json!(a), json!(b)))]` on the create, update and response
  DTO fields and the child-row DTOs. On a merge-patch update field (#1056) it
  merges into the existing `#[schema(value_type = Option<T>, …)]` — one
  attribute. utoipa 6 parses the bare `json!` itself. Strings are rebuilt as
  Rust literals (`rust_json_tokens`), never pasted as JSON text (`\u0001` is
  not a Rust escape). Entity references and structured wrappers carry none.
- **Form placeholders** (text-like inputs only — text, textarea, email, url,
  tel, number; never select, checkbox, date, range or arrays): the first
  scalar example (`placeholder_text`) as a TS string literal, rendered
  `placeholder={"…"}` on the hand-rolled entity form (`UiField.placeholder_ts`),
  the TanStack entity form (`TanstackFieldPlan.placeholder_ts`, passed to the
  field component) and both IFML form planes (`RenderInputField.placeholder_ts`,
  filled from the bound entity's properties; the TanStack slot invocation).
  The text/email/number/textarea field components of both planes gained an
  optional `placeholder` prop. **Consumer note**: the entity field components
  are emitted if-absent, so an existing tree adopting examples regenerates
  them (or adds the prop by hand).
- Byte identity: everything is gated on a non-empty example list. The one
  canary movement is the `ux_rules_pre_feature_tree.sha256` re-bless for the
  four TanStack field components' new optional prop (proved by reverting
  exactly those templates).
- Gates: `cargo test -p codegraph --test mox_examples_tests` (driver: DTO
  attributes incl. the merged update attribute, placeholders, no attribute on
  refs/unexemplified fields) + `cargo test -p codegraph-generate --lib --
  examples:: mox_examples_compile_into_the_openapi_schema` (the #551 pin: the
  emitted DTOs compile against utoipa 6 and `ApiDoc::openapi()` carries the
  `examples` arrays).

## DTO ref-name ergonomics (issues #539 + #554)

The generated create/update request DTOs are a strict, self-describing
surface:

- **One ref-naming convention** (per entity, request == response ==
  repository bind): scalar `refers` → `x_id: uuid::Uuid`
  (`resolve_field` appends `_id`), array `refers` (junction) → the modeled
  feature name `x: Vec<uuid::Uuid>`. Pinned by
  `ref_field_names_agree_across_create_response_and_repository` and swept
  across every fixture entity by `request_and_response_ref_names_match`
  (`codegraph-generate/src/ddd/refers_junction_tests.rs`).
- **Unknown/near-miss field names are rejected, never ignored**:
  `#[serde(deny_unknown_fields)]` on `Create`/`Update` requests (responses
  stay lax), surfaced as a 422 by the #479 `serde_path_to_error` →
  `FieldError` chain — serde's message names every accepted spelling, so a
  wrong-named ref can never silently land as NULL.
- **Junction alias (#554)**: junction Vec fields carry
  `#[serde(alias = "{name}_id")]` (camel: `#[serde(alias = "{Name}Id")]`
  via the `lower_camel` filter), so the scalar `_id` spelling — the
  near-miss callers actually send (crewbase `pay_run` vs `pay_run_id`) —
  lands on the same canonical field, on create AND update. Scalar `_id`
  fields stay alias-free: their bare near-miss is rejected (naming
  `x_id`) rather than silently aliased.
- The optionality contract (plain feature = required, `T[0..1]` = Option)
  is documented in the init scaffold README's "Modeling contract" section.
- **Type adaptation + unified entity-ref DTO type (#459)**: the MAIN
  repository row→Response hydrator (`repository_emitter::dto::
  emit_entity_to_dto_field`) adapts uuid↔String mismatches exactly like
  the include-fetch emitter's `emit_field_assignments_typed` — Uuid
  column → String DTO emits `.to_string()` (nullable:
  `.map(|v| v.to_string())`), String column → non-String DTO keeps
  `.parse()` (nullable: `.and_then(|v| v.parse().ok())`), matching types
  keep the byte-identical plain assignment — and `ddd/dto_fields.rs`'s
  `resolve_dto_fields` (split from `dto.rs`, #751 budget) resolves a
  scalar entity-reference's DTO type to `uuid::Uuid` UNCONDITIONALLY
  (matching `dot_field_type` and the child-DTO plane), so a stale graph
  can never drift the FK's DTO type off the Uuid column. Both producers
  already set `uuid::Uuid` — no reachable fixture output moved (mox↔JSON
  equivalence + the ux/hurl canaries hold). Gates: the four
  `entity_to_dto_{converts,parses}_*` hydrator KATs +
  `entity_to_dto_keeps_plain_assignment_for_matching_types`
  (`cargo test -p codegraph-generate --lib -- repository_emitter`) + the
  `scalar_entity_ref_resolves_uuid_even_when_the_graph_says_string` pin
  (`-- ddd::dto_fields`) + the `mixed_datatype_repository_plane_compiles`
  compile gate (`cargo test -p codegraph --test repository_compile_tests`
  — an unformatted `type Identifier wraps String` beside a scalar
  `refers` FK and a `refers[]` junction over the TRIO's plane;
  `cargo check` green).
- Gates: `cargo test -p codegraph-generate --lib -- refers_junction` (10;
  the two serde-behavior KATs compile the emitted DTOs verbatim into a
  scratch crate — cargo-only, node-free/DB-free).

## Persistence Provider System

### Overview

Codegraph supports swappable persistence backends via the `PersistenceProvider`
enum. The DDL generator is always provider-agnostic (it generates SQL, not
ORM code). The entity model and repository implementation are provider-specific
and selected by the `persistence_provider` feature flag.

### Three-layer architecture

```
                         JSON Schema + Policies
                                 │
                                 ▼
                     GraphQuerier (Grafeo graph)
                                 │
                                 ▼
                     build_persistence_entity()
                                 │
                                 ▼
                     PersistenceEntity (IR)        ← ORM-agnostic
                                 │
                    ┌────────────┼────────────┐
                    ▼            ▼            ▼
              SeaOrmBackend  Cornucopia    (future:
              (entity.tera,  Backend       Diesel,
               repo emitter) (.sql files,  SQLx, ...)
                              cornucopia.toml)
```

### PersistenceProvider enum

Defined at `crates/codegraph-generate/src/profile/types.rs`:

| Variant | Config value | Entity model | Repository | Query layer |
|---------|-------------|--------------|------------|-------------|
| `SeaOrm` | `"sea_orm"` (default) | `sea_orm_entity` generator → `#[derive(DeriveEntityModel)]` structs | `repository` + `repository_emitter` → SeaORM ActiveModel/QueryBuilder | `query` generator → SeaORM `EntityTrait::find()` |
| `Cornucopia` | `"cornucopia"` | `cornucopia_queries` generator → `queries/{domain}/{entity}.sql` annotated SQL files | `cornucopia_repo` generator → wrapper around Cornucopia query functions | Cornucopia-generated typed query structs via `bind()/all()/one()/opt()` |

### Profile configuration

```toml
[profiles.default.features]
persistence_provider = "sea_orm"   # "sea_orm" (default) | "cornucopia"

# SeaORM profile — existing generators
[profiles.default.api]
generators = ["ddl", "sea_orm_entity", "dto", "repository", "command", "query", ...]

# Cornucopia profile — alternative generators
[profiles.cornucopia.api]
generators = ["ddl", "cornucopia_queries", "cornucopia_repo", "cornucopia_config", "dto", ...]
```

The `persistence_provider` value is parsed from `[features]` into
`BuildPlan.persistence_provider` and propagated to generators via
`ProjectConfig.database.persistence_provider` (available in all Tera templates).

### PersistenceEntity IR

Defined at `crates/codegraph-core/src/types/persistence.rs`:

| Type | Purpose |
|------|---------|
| `PersistenceEntity` | Top-level ORM-agnostic model: title, table_name, schema_name, rust_type_name, columns, child_tables, relations, policies |
| `PersistenceColumn` | Column descriptor: field_name, column_name, rust_type, pg_type, is_primary_key, is_nullable, is_jsonb, is_range, pg_cast, role |
| `PersistenceColumnRole` | Semantic role: Data, PrimaryKey, TenantScope, SoftDeleteMarker, AuditTimestamp, AuditUser, AuditFlag, ForeignKey, HierarchyParent |
| `PersistenceChildTable` | Child table from a ValueObject property: table_name, struct_name, parent_fk, columns |
| `PersistenceEntityRelation` | Relationship: name, relation_type, related_entity, from/to_column, is_self_ref |

### build_persistence_entity() builder

Defined at `crates/codegraph-generate/src/persistence.rs` — the single source
of truth for extracting entity structure + policies from the graph. Both
`SeaOrmEntityGenerator` and `CornucopiaQueryGenerator` call it.

### Key files

| File | Role |
|------|------|
| `crates/codegraph-core/src/types/persistence.rs` | IR types: PersistenceEntity, PersistenceColumn, policy effects |
| `crates/codegraph-generate/src/profile/types.rs` | `PersistenceProvider` enum + `from_config()` + `BuildPlan` field |
| `crates/codegraph-generate/src/persistence.rs` | `build_persistence_entity()` — graph → IR builder |
| `crates/codegraph-generate/src/db/entity.rs` | `SeaOrmEntityGenerator` — SeaORM model emission (existing, unchanged) |
| `crates/codegraph-generate/src/ddd/repository_emitter/` | SeaORM repository impl emitter (existing, unchanged) |
| `crates/codegraph-generate/src/db/cornucopia_queries.rs` | `CornucopiaQueryGenerator` — annotated SQL file generation |
| `crates/codegraph-generate/src/db/cornucopia_config.rs` | `CornucopiaConfigGenerator` — `cornucopia.toml` with type mappings |
| `crates/codegraph-generate/src/ddd/cornucopia_repo.rs` | `CornucopiaRepoGenerator` — repository adapter wrapper |
| `crates/codegraph-generate/src/project_config.rs` | `ProjectConfig` — Rust fields composed from `#[serde(flatten)]` sub-configs (`identity`/`paths`/`database`/`deployment`/`codegen`/`cargo`/`integration`/`ux`); the serialized Tera map stays flat + generator dispatch in `registry.rs` |
| `profiles.toml` | `persistence_provider` feature flag |

### Persistence lifecycle: one source (issue #786)

The policy plane (`PolicyNode`: SoftDelete / TenantIsolation / Audit /
RowSecurity / Retention) had no production producer since #415, so it was
retired. That covers the trait methods, the Grafeo/Mock/Caching impls,
`PersistencePolicies`, and the dead `EntityTree.soft_delete_*`/`track_*`
fields. ONE resolver now decides an entity's lifecycle:
`codegraph_generate::lifecycle::EntityLifecycle`.

- **append-only** = the explicit `append_only` flag, or effective operations
  (design override included) with neither `update` nor `delete` (#284).
- **auditable** = the `.ddd` design's `flags.auditable` when a design exists,
  else the domain's `auditable` (default ON), AND NOT append-only.
- **`soft_delete_marker()`** = `deleted_at` exactly when auditable.
- **`is_global_entity`** = the ONE tenancy stub. Every table is tenant-scoped
  today.

Every plane reads it. The DDL, the SeaORM entity, the cornucopia persistence
IR, the repository trait and impl, the query plane, the handler
(`resolve_is_auditable`), `workflow_action`, `ux/sort`, the media gate (#699),
and `include_soft_delete_marker` (#784/#788) all agree by construction. The
design flag now reaches the DDL. Decision record + consumer map:
`docs/tdd/786-persistence-lifecycle-single-source.tdd.md`. Gate:
`cargo test -p codegraph --test lifecycle_agreement_tests`, plus the
`lifecycle::tests` KATs. Upstream lifecycle DSL (pherolang#371) would become
an INPUT of the same resolver.

### The `.ddd` persistence lifecycle (issue #1049)

pherolang#517 lets an entity design declare `lifecycle { deletion Soft|Hard;
marker Timestamp(f)|Boolean(f)|Status(f, Literal); visibility
ExcludeByDefault|IncludeByDefault|ExplicitOnly; propagation
Restrict|Cascade|SoftCascade|Ignore; }` and an `.actor` capability `scope
CollectionVisibility|Restore|Purge`. Both are now lowered; the pre-#1049
refusal (`unlowered_lifecycles`) is gone.

- **Graph**: `DddDesignNode.lifecycle: Option<DddLifecycle>` (Grafeo
  `lifecycle_json`) and `CapabilityNode.scope: Option<CapabilityScope>`
  (Grafeo `scope`, written only when set; part of the policy divergence
  check). `GRAPH_FORMAT_VERSION` 34 → 35.
- **One resolver**: `EntityLifecycle::decide_with(.., lifecycle)` splits the
  old `auditable` bool in two. `audit_band` (the DDL band, the scope RLS
  policies, the demo flag) is unchanged by a lifecycle block — a Hard
  lifecycle keeps the band and its scope enforcement. `auditable` now means
  "soft-deletes" and equals `soft_delete.is_some()`. `soft_delete:
  Option<SoftDeleteMarker>` is the synthetic `deleted_at` timestamp with no
  block (byte-identical output), the modeled feature's column with one,
  `None` for `deletion Hard`.
- **`SoftDeleteMarker`** is the one spelling of the marker on every plane:
  `sql_live` (`IS NULL` / `IS NOT TRUE` / `IS DISTINCT FROM 'Lit'`),
  `sql_deleted`, `sql_mark(col, rust_type)` (`NOW()`, `CURRENT_DATE` for a
  date column, `TRUE`, `'Lit'`), `seaorm_live`, `seaorm_mark`. `marks_date`
  is the one date test both providers' writers use. Consumers: the DDL
  (`soft_delete_synthetic` gates the band's `deleted_at`; a Boolean marker
  column gets `DEFAULT false`), the SeaORM entity and persistence IR, the
  SeaORM repository (`EntityTree::{soft_delete, seaorm_live_filter,
  seaorm_mark_statement, sql_live_predicate, marker_rust_type}`), the
  cornucopia CRUD + include SQL, `include_soft_delete_marker`, `ux/sort`
  (Timestamp markers only), and the checked-SQL physical schema.
- **Writes**: a Timestamp/Boolean marker field leaves the Create/Update DTOs
  (the delete operation owns it). A Status marker field stays writable, but
  the command refuses the deleted literal with 422 on create and update
  (`CommandContext.lifecycle_status_guard`).
- **Visibility** (`api/handler/include_deleted.rs::DeletedReadPolicy`):
  `ExcludeByDefault` is the #792 behaviour; `IncludeByDefault` defaults
  `include_deleted` to `true` and drops the gate (narrowing is free);
  `ExplicitOnly` answers 400 when `?include_deleted=` is missing. Includes
  follow the default (an include-by-default entity's includes do not filter
  deleted rows; ExplicitOnly includes exclude them — includes stay
  request-free).
- **The gate**: a `scope CollectionVisibility` capability on the class
  (resolved like a service-op capability, `schema_title_for_class`) makes
  `?include_deleted=true` a capability check — the roles whose effective
  permits hold it unconditionally (`PolicySurface`), with API keys per
  `api_key_mode`. No such capability ⇒ the #792 manager role gate plus a
  `warning: lifecycle: …` line.
- **Restore + purge** (slice B, `lifecycle_ops.rs` — the ONE derivation):
  a `scope Restore` / `scope Purge` capability whose class resolves to a
  soft-deleting entity exposes `restore` (clear the marker; a Status marker
  takes the target state, refused 422 when missing or the deleted literal)
  and `purge` (hard-delete a soft-deleted row; child tables cascade by FK).
  Both refuse an unknown row (404) and a live one (409). Planes: the
  repository trait (`RepositoryContext.lifecycle_ops`/`restore_state`), the
  SeaORM impl (`repository_emitter/lifecycle_ops.rs`: `find_by_id`, then
  `SoftDeleteMarker::seaorm_is_deleted`, then `seaorm_restore` or
  `delete_by_id`), cornucopia (`db/cornucopia_lifecycle_ops.rs`: a
  `lifecycle_state_{e}` probe returning `deleted`, then `restore_{e}` /
  `purge_{e}` limited to deleted rows; adapter
  `ddd/cornucopia_repo_lifecycle_ops.rs`), the command plane
  (`ddd/command_lifecycle.tera`, one transaction under the session bundle;
  `lifecycle_op_error` maps the two refusals), the handlers
  (`api/handler/lifecycle_ops.rs`, pre-rendered: `POST …/{id}/restore`,
  `DELETE …/{id}/purge`, 204, each gated on the capability through
  `lifecycle_ops::capability_holders` — the holder roles plus the API-key
  bypass per `api_key_mode`, the same resolver as the CollectionVisibility
  gate), the router and both OpenAPI documents. A nested child (issue
  #1063) mounts them under its parent like its CRUD item routes:
  `Path((parent_id, id))` (the depth-2 tuple for a grandchild), the utoipa
  path through the immediate parent hop, and an ownership proof before the
  command — the query plane's `find_by_id_scoped(id, parent_id, true, …)`,
  deleted rows included, so another parent's row is 404. One predicate,
  `lifecycle_ops::mounted_lifecycle_ops`, feeds the handler, router and
  OpenAPI: a nested child with no scoped loader (no read/update/delete)
  mounts nothing, with a warning. Pin: `ddd_lifecycle_tests ::
  a_nested_childs_restore_and_purge_mount_under_its_parent` (fixture:
  `Dispute`, `role = "child"` under `Invoice`).
- **A required parent FK on a SeaORM child create** binds `Set(parent_id)`
  (it was always `Set(Some(parent_id))`, which does not compile for a `NOT
  NULL` FK); found by the lifecycle compile gate's `Dispute`.
- **Propagation** (slice C, `lifecycle_propagation.rs` — the ONE plan,
  `EntityTree.propagation`): the lifecycle's `propagation` over the
  contained records the tree knows — value-object child rows and
  refers-wins contained ENTITIES (`ChildTableInfo.is_back_ref`) — lowered
  to steps the repository runs inside the delete transaction before the
  parent row moves, on both providers, with no DDL change. `Restrict`
  refuses while a (live, for a soft delete) contained ENTITY exists
  ("Entity has contained records" → Conflict, 409, through
  `CommandContext.contained_refusal` and the handler's delete arm);
  `Cascade` soft-deletes contained entities that soft-delete and deletes
  the rest (value rows stay with the soft-deleted parent; a hard delete
  keeps the FK cascade); `SoftCascade` marks every contained entity;
  `Ignore` detaches contained entities on a hard delete/purge. Value rows
  never take a step: they are part of the aggregate and go with the
  parent under every propagation, `Restrict` included (issue #1062 — the
  upstream wording "contained records" read as contained entities); media
  references are skipped. The members of an authored aggregate boundary
  (`entity X aggregate Root`, `AuthoredBoundaryIndex::members_of`, one
  routed level) linked by a config/refers FK
  (`fk::resolve_parent_fk_column_same_domain`) take the same steps as a
  contained entity (issue #1065). SeaORM runs the
  steps as raw statements (`repository_emitter/lifecycle_ops.rs::
  emit_propagation_steps`); cornucopia gets `propagate_{e}_{soft|hard}_{n}`
  queries (a `Restrict` step returns `found`). Upstream's default is
  `Restrict`, so a lifecycle block without `propagation` refuses deleting
  a record that still contains live entities.
- **Contained entities soft-delete**: a declared soft `deletion` is never
  INFERRED append-only from an empty operation set (upstream lets only
  roots declare a repository, so a contained entity has none and is
  deleted through its root's propagation); the explicit `append_only` flag
  still wins.
- **`entity_lifecycle`** (validation, Error): `SoftCascade` over a contained
  entity that deletes hard is a named refusal before any tree is written.
- **hurl**: under a non-default visibility every item and list read in the
  entity contract states `include_deleted=false`
  (`hurl_contract/lifecycle.rs::read_query`). After the contract's DELETE:
  restore 204, read-back 200, restore again 409; purge on a live row 409,
  re-delete, purge 204, purge again 404. A Status restore posts the create
  body's value of the marker field. When the contract's key cannot hold
  the capability (agent mode without an agent grant) the leg pins 403.
- **Contained entities in the root's reads (issue #1059)**: a back-ref
  child whose entity soft-deletes (a modeled marker or the synthetic
  `deleted_at`) carries `ChildTableInfo.live_filter`
  (`lifecycle_propagation::contained_entity_read_filter`) and every read of
  it ANDs the CHILD's live predicate — the SeaORM child read and the
  cornucopia `list_{e}_{child}[_batch]` (the update's replace DELETE stays
  unfiltered). An `IncludeByDefault` child reads unfiltered, like its
  includes. The parent's `include_deleted` does not widen it (design
  finders, tree and include hydration carry no such parameter); a deleted
  contained record is read through its own entity.
- **`?include=` contract legs (issue #1060)**: the GET-by-id include legs
  and the #784 exclusion leg's read carry the SOURCE's
  `include_deleted=false` (the list URL already did), and an
  `IncludeByDefault` TARGET gets no exclusion leg (its include hydrates
  deleted rows; `SoftDeleteLegFacts::OmittedVisibleByDefault`). Fixture:
  `Invoice` (ExplicitOnly) with reverse-FK includes over `Comment`
  (IncludeByDefault) and `Reminder` (auditable default).
- **Media and case events read the modeled marker (issue #1064)**: the
  media parent gate takes the owning table's live predicate as a
  generation-time constant (`MediaFieldPlan.parent_soft_delete:
  Option<String>` → `PARENT_SOFT_DELETE: Option<&str>` → the session's
  `parent_exists[_linked](…, soft_delete: Option<&str>)`), whatever the
  visibility — a deleted parent's media is neither served nor removed. The
  case-event consumer's row re-read filters in SQL by
  `AggregateTrigger.live` (`t."col" …`; both the in-host consumer and the
  Workflows drain). The two #1049 refusals are gone. Pins:
  `ddd_lifecycle_tests :: a_media_gate_reads_the_modeled_marker`,
  `case_events_tests :: aggregate_triggers_and_emissions_are_generated`.
- **Upstream gap**: pherolang's union integrity check (X0002) reports a
  `scope`d capability as "granted but no operation carries it" (still true
  at `292acea`; filed as yestechgroup/pherolang#522). Doctor drops that
  X0002 for a capability declaring a `scope`
  (`doctor_graph::drop_scoped_capability_x0002`, issue #1068); every other
  X0002 stands, and a union block holding only warnings prints `WARN`, not
  `FAIL`. Delete the filter once upstream exempts scoped capabilities.
  Pins: `init_tests :: doctor_union_integrity_ignores_scoped_capabilities`,
  `ddd_lifecycle_tests ::
  doctor_does_not_flag_scoped_capabilities_as_uncarried`.
- **Cornucopia compile pin**: `cornucopia_lifecycle_compile_tests --
  --ignored` (ops `runtime` shard, `just ops-cornucopia-lifecycle`)
  generates the fixture with `workers-cornucopia`, migrates a scratch
  database and `cargo check`s the shop worker against the REAL
  `cornucopia-queries` build (cornucopia over the generated `queries/`).
  Its first run caught the restore bind order: cornucopia numbers
  parameters by first occurrence, so `SET "status" = :state WHERE "id" =
  :id` binds `(state, id)`.
- **Runtime pin (issue #1061)**: `ddd_lifecycle_runtime_tests --
  --ignored` (ops `runtime` shard, `just ops-ddd-lifecycle-runtime`)
  applies the full emitted band to a scratch database and EXECUTES the
  emitted cornucopia `queries/shop/*.sql` as `app_user` under the session
  bundle with a real wildcard API key: soft delete hides the row from the
  default reads per marker kind (Timestamp/date, Status, Boolean), the
  lifecycle probe, restore (Status takes the state) and purge touch only
  deleted rows, `Restrict` finds a live contained entity, `SoftCascade`
  stamps the contained shipment `CURRENT_DATE` and voids the authored
  member, the root's shipment read skips the cancelled one, and another
  organization sees nothing. SeaORM's statements live inside the generated
  Rust, so that provider stays covered by the whole-app compile gate. The
  `--!` parser is shared with the include runtime pin
  (`test_framework::cornucopia_sql`). The functional pgmq stand-in needs
  `app_user` granted its sequences (the test does it as admin).
- **Gates**: `cargo test -p codegraph --test ddd_lifecycle_tests` (DDL,
  both providers' SQL, the Status guard, the visibility handlers, the media
  refusal) + `repository_compile_tests :: ddd_lifecycle_repository_plane_compiles`
  (#551; restore/purge included) + `service_ops_compile_gate --
  --ignored generated_app_with_ddd_lifecycle_compiles` (the whole SeaORM
  app: command, handlers, routes) + the `lifecycle::tests` and
  `lifecycle_ops` KATs + `ddd_ingest_tests` + the Grafeo deep round-trip
  (both new fields) + `artifact_kit_tests`. Every lifecycle-free tree stays
  byte-identical (CRUD goldens, handler matrix, the canaries, the review
  fixture). The fixture's policy is an inline `actors` block in
  `shop.mox`.
- **Doctor parity (issue #1067)**: `codegraph doctor --ddd-files`
  ingests the same `.mox` + `.ddd` into a scratch graph
  (`doctor_lifecycle.rs`, sharing `doctor_events::ingest_scratch_model`)
  and runs the run path's `propagation_refusals`, printing each as a hard
  `FAIL ddd lifecycle — …`. Silent unless a design declares `propagation
  SoftCascade`. Gate: `ddd_lifecycle_tests ::
  doctor_reports_the_soft_cascade_refusal`.
- A soft-cascade stamps a contained date marker `CURRENT_DATE`, like the
  entity's own delete (issue #1066).

### Cornucopia CRUD soft-delete parity (issue #788)

The cornucopia CRUD plane derives its soft-delete marker from the SAME
predicate the include plane does (#784) —
`db/cornucopia_queries.rs::render_entity_sql` reads
`include_soft_delete_marker(tree)` (`Some("deleted_at")` iff
`EntityTree.is_auditable`, the read plane's decision), not the
policy-derived `soft_delete_column` the mox-first path never populates. One
local feeds every writer, so for auditable tables `list/count/get/scoped/
search/semantic` filter `deleted_at IS NULL` on the default arms,
`UPDATE` refuses deleted rows, design-finder SQL keeps its "deleted rows
invisible" contract, and **DELETE is a SOFT delete**
(`UPDATE SET "deleted_at" = NOW()`) — it was a hard `DELETE FROM` before
#788 (the SeaORM twin always soft-deleted). The `_including_deleted` query
variants and the repository plane's `include_deleted: bool` parameter are
the escape hatch, and they now branch real statements. Non-auditable and
append-only trees stay byte-identical (marker `None`; the stale-policy-field
negative is pinned). **Consumer migration**: cornucopia consumers' DELETE
becomes soft and reads hide deleted rows — hr-specs is the external
acceptance gate. Record: `docs/tdd/784b-cornucopia-crud-soft-delete.tdd.md`;
KATs: `db::cornucopia_queries::crud_soft_delete_tests`; live gate:
`cornucopia_include_runtime_tests` section 10.

### Append-only entities + lineage (issue #284)

An entity is append-only when its `entity_config` sets `append_only = true`
OR its effective operations exclude BOTH `update` and `delete` (the scaffold
inference; update/delete left in the operations of a flagged entity is a
parse-time error). Slice A: insert-only DDL (no `updated_at`/audit band/
BEFORE UPDATE trigger, SELECT/INSERT-only grants incl. children, INSERT-only
event trigger). Slice B part 2 (lineage): every plane spells ONE synthetic
column, `crate::lineage::PREDECESSOR_COLUMN` (`predecessor_id`):

- **DDL** (`db/ddl/query/artifacts.rs::add_lineage_artifacts`): nullable
  `predecessor_id UUID` + self FK (`ON DELETE SET NULL`) + table-prefixed
  index on every append-only table (both dialects).
- **SeaORM entity**: the same column (`Option<Uuid>`). It is NOT a graph
  property and never reaches the DTO plane (`..Default::default()` hides it on
  reads).
- **Repository** — the method set is `EntityTree::lineage()` (append-only AND
  creatable), read by the trait (`RepositoryContext.lineage`) and both impls,
  so the three cannot disagree: `create_successor(predecessor_id, cmd[,
  parent_id])` (the create body verbatim — children, junctions, range casts —
  plus the pointer; append-only tables have no UPDATE grant, so the pointer
  is set at insert), `successors_of(predecessor_id)` (oldest first — a fan-out
  reads as several rows), and, when the entity has a scalar entity-ref root
  (the FIRST one, a child's parent FK excluded — CDM `TradeState` → `trade_id`),
  `latest_for_root(root)` / `as_of(root, at)` (newest by `created_at`,
  identity tiebreak; v1 "current" = latest, not successor-absence).
  Cornucopia: `create_successor_{e}` / `successors_of_{e}` /
  `latest_for_root_{e}` / `as_of_{e}` SQL (`as_of` binds as text,
  `::text::timestamptz`) + the adapter in `ddd/cornucopia_repo_lineage.rs`.
  Handlers expose none of it (no API surface in v1).
- **Gates**: `append_only_tests` (DDL column/FK/index + the mutable negative),
  `rosetta_trade_state_tests :: trade_state_operations_config…` (all planes
  over the real-CDM fixture), `repository_compile_tests ::
  append_only_lineage_plane_compiles` (the #551 pin — trait + SeaORM impl +
  entity column compile together), and `append_only_lineage_tests` (cornucopia
  parity: every lineage query the adapter calls is a declared `--!` query
  called with the header's parameter count; the adapter parses). Known gap:
  the cornucopia lineage adapter is not yet COMPILED (the cornucopia CRUD
  plane's compile coverage is `worker_wasm_compile_tests`, whose hand-stubbed
  fixture carries no append-only entity) — recorded follow-up.

### CRUD emitter structure (issue #763)

`ddd/repository_emitter/crud.rs` — the SeaORM impl's create / read /
update / delete — is a thin module over a few one-home predicates, and its
output is byte-frozen (a structure refactor, never an output change):

- **Dispatch**: `EntityTree::crud_actions` is the ONE list of methods a
  tree implies (the reads are the trait's own loader gate, #869). The
  emitter and the lineage plane both call `emit_crud_operations(tree,
  code, &actions)`, whose exhaustive match over `CrudAction { Create,
  CreateSuccessor, Read { scoped }, Update, Delete }` makes an action
  added later impossible to drop silently. Each method owns its leading
  blank line and doc comment — the dispatcher adds no spacing.
- **Predicates**: `ChildTableInfo::is_written` (the one child skip rule:
  media references and content-free children; create's inserts, update's
  replace loop and the #852 lock selection all read it),
  `EntityTree::has_range_columns` (the create dispatch AND the header's
  raw-SQL import decision), `CrudOp::columns` (one `writes` predicate per
  operation — `has_updatable_cols` derives from it, no hand copy). The
  update's `range_update_columns` is DELIBERATELY a separate, stricter
  predicate (it also skips workflow-managed and media cast columns):
  unifying the two changes which create path an entity takes, and a KAT
  pins the difference.
- **Values**: `TreeColumn::dto_value_kind` is the ONE classification
  (structured wrapper → differing DTO type → plain) behind both the
  create's and the update's assignments; `helpers::emit_raw_bind` is the
  ONE raw-SQL bind (the entity INSERT and every child-row INSERT, on
  create and on update — `child.rs`'s copy was a line-for-line duplicate).
- **Request parameter**: `cmd` vs `_cmd` is derived from the emitters' own
  filters (`create_reads_cmd` / `update_reads_cmd`). The pre-#763 text
  scan (`contains("cmd.")`) survives as a `debug_assert!` tripwire: a
  block that starts reading the request without being reflected in the
  predicate fails in tests (E0425 in the generated app otherwise).
- **Safety net — the goldens are this file's byte oracle**:
  `crud_golden_tests` runs 22 synthetic trees through the whole battery
  and pins the EXACT bytes per emitter function in
  `repository_emitter/goldens/*.txt`. They were blessed from the
  PRE-refactor emitter (the first commit of #763 touches no emitter) and
  reach 636/638 lines of the original file (the two misses were the
  unreachable `_item` arms). The committed review fixture reaches NONE of
  the raw-SQL insert, `find_by_id_scoped`, `create_successor`, junction
  replace, range `UPDATE`, array structured wrapper, enum array or
  geometry cast branches — a change to those is invisible to the fixture
  canaries and fatal to a consumer. Re-bless ONLY for a deliberate output
  change, with an enumerated diff: `CRUD_GOLDEN_BLESS=1 cargo test -p
  codegraph-generate --lib -- crud_golden`.
- **Shape rules**: helper functions, not macros — every input is a runtime
  string (a function name chosen by a flag), so a macro would only wrap a
  function and step worse in a debugger. `CrudAction` and the dispatcher
  methods are `pub(super)`: `EntityTree` is public, so nothing may widen
  them. `crud.rs` stays ONE file — `ddd::repository_error_type_tests`
  (#813) lists it by `include_str!` path.
- **Gates**: `cargo test -p codegraph-generate --lib --
  ddd::repository_emitter` (goldens + KATs). Research record (the
  `prettyplease` + ast-grep question, measured):
  `docs/tdd/763-crud-emitter-refactor.tdd.md`.

### Adding a new persistence provider

1. Add a variant to `PersistenceProvider` in `profile/types.rs`
2. Create generators that consume `build_persistence_entity()` and emit
   provider-specific output (e.g. `diesel_entity.rs`, `sqlx_repo.rs`)
3. Register generators in `registry.rs` entity/generator vecs
4. Add capability entries in `profile/capabilities.rs` `base_capabilities()`
5. Add `persistence_provider` entry in `profiles.toml` features
6. Unit tests + snapshot tests for the new output format

## Deployment Topology System

### Overview

`DeploymentTopology` selects the shape of the generated backend: today's
single-crate axum server (`Monolith`, default) or one Cloudflare Worker per
bounded-context domain behind a gateway (`Workers`). Configuration plumbing
only for now — generator output behavior is unchanged.

### DeploymentTopology enum

Defined at `crates/codegraph-generate/src/profile/types.rs` (next to `PersistenceProvider`):

| Variant | Config value | Backend shape |
|---------|-------------|---------------|
| `Monolith` | `"monolith"` (default) | Single-crate axum server (today's behavior) |
| `Workers` | `"workers"` | One Cloudflare Worker per domain + gateway |

### Profile configuration

```toml
[profiles.default.features]
deployment_topology = "monolith"   # "monolith" (default) | "workers"
```

Unlike `persistence_provider` (which silently defaults on unknown values),
unknown `deployment_topology` values are a hard configuration error in
`BuildPlan::from_profile()`. The value is stored on `BuildPlan` and propagated
to generators via `ProjectConfig.deployment.deployment_topology` (available in Tera
templates as `project.deployment_topology`).

## Push integration plane (issue #503)

`--extension-points` now generates a plane that FIRES: the command layer
calls `dispatcher.notify(organization_id, "<domain>.<table>", "<event>",
id, correlation_id)` after each successful create/update/delete, and the
workflow transition handler (`workflow_action.tera`) emits
`state_changed` after a successful `workflow_service.transition`. The
event vocabulary is CLOSED (`created`/`updated`/`deleted`/
`state_changed`) and `entity_type` is the full `domain.table` ref the
installations SQL matches against `ep.allowed_entities` (POSTed event =
`"{entity_type}.{event}"` — pinned by the payload snapshot in
`extension_points_tests`). **Wasm gate (issue #536)**: the wasm32 leg of
`post_event` (bindgen fetch, `!Send`) is `spawn_local`-ed instead of
awaited — covered entities' handler futures stay `Send` — and
`worker_main.tera` declares `mod integration_dispatch;` alongside
`worker_lib.tera` (the bin target compiles the command modules too).
**The gate is in CI (issue #550)**: `worker_wasm_compile_tests` (the
`test-ops-integration` lane) generates a workers-topology fixture with
extension points, stubs `cornucopia-queries` (shared
`test_framework/cornucopia_queries_stub` + fixture query modules pinned
to the emitted SQL's `--!` names by a tripwire), and compile-checks the
emitted plane — the domain worker whole-package natively, then the
worker lib AND gateway lib for `wasm32-unknown-unknown` with the
`worker-build` feature set (`--no-default-features --features
cloudflare-worker`). Teeth are encoded: reverting the `spawn_local` fix
must be REJECTED on wasm (the axum `Handler` Send bound), and deleting
`mod integration_dispatch;` from the emitted `main.rs` must be REJECTED
natively (E0433). Consumers must still wasm-check their workers for
surfaces the fixture does not carry (media fields, events/webhooks);
native `cargo check` cannot see this class.

- **Coverage**: `build_entity_generators` computes the push-covered set
  (entities of points whose `directions` contain `push`) from the parsed
  config and injects it via `CommandGenerator::with_extension_points` /
  `WorkflowActionGenerator::with_extension_points` (constructor
  injection, no trait change). Absent config ⇒ no call sites ⇒
  byte-identical output.
- **Project flag**: `IntegrationFlags.has_extension_points` (driver sets
  it from the parsed config on both run paths; plan-less runs pass an
  explicit ProjectConfig when config is present). Gates the MONOLITH
  AppState `integration_dispatcher: Option<Arc<..>>` field and the
  `CommandHandler::new` dispatcher param (project-level — signatures stay
  uniform across entities; per-entity call sites gate on the covered
  set).
- **Per-domain gating (issue #553)**: the workers topology gates the
  dispatch surface on the DOMAIN's push coverage, not the project flag —
  a multi-domain consumer with one covered domain no longer gets 9 E0583s
  or 9 dead dispatchers. `WorkerDomain.has_integration_dispatch`
  (mirrors `has_webhooks`, injected from the same covered-domain set the
  dispatcher emission uses — `WorkerScaffoldGenerator::
  with_push_covered_domains`) gates the `mod integration_dispatch;`
  declarations (`worker_lib.tera`/`worker_main.tera`) and the AppState
  field/construction (`worker_app_state.tera`), and
  `CommandContext.worker_has_dispatch` (monolith ⇒ project flag,
  workers ⇒ domain coverage) drops the dispatcher field/param TYPE in
  uncovered workers' command handlers (the type references
  `crate::integration_dispatch` — keeping it E0433s). The notify call
  sites stay per-entity. Consumer workarounds (the crewbase post-gen
  copy of the dispatcher into every worker) become deletable. Gate:
  `uncovered_domain_worker_has_no_dispatch_surface`
  (`profile_smoke_tests` — multi-domain fixture, one covered) +
  `integration_dispatch_flag_rides_push_covered_domains`
  (`scaffold/worker/` unit tests).
- **Dispatcher legs** (`integration/dispatcher.tera`): SeaORM
  `DatabaseConnection` (monolith) vs cornucopia `ClientSource` +
  `GenericClient` raw SQL (cornucopia); reqwest native vs `worker::Fetch`
  wasm32 HTTP legs. Under workers topology the generator emits
  `workers/{domain}/src/integration_dispatch.rs` per covered domain and
  `worker_app_state.tera` constructs the dispatcher from the
  `ClientSource` (both emission and construction per-domain since #553 —
  uncovered workers carry no dispatch surface at all) — the monolith
  (SeaORM) constructs from `app_db`; a cornucopia MONOLITH carries
  `None` (cornucopia is de-facto workers-only). Every push is AWAITED
  before `notify` returns, with a 10s timeout on both legs, and every
  outcome is logged; nothing is retried (#340 is the queue-backed path).
  **Issue #1087**: the wasm32 leg used to detach the push with a bare
  `spawn_local`, so a request that returned first cancelled the
  subrequest and the event vanished with no log. The fetch still runs in
  the worker event loop (its future is `!Send`, #536), but the handler
  awaits a oneshot completion; the subrequest carries an
  `AbortController` + `worker::Delay` 10s timeout; outcomes go to
  `worker::console_log!`/`console_warn!` (visible in `wrangler tail`
  without a tracing subscriber). Gates:
  `extension_points_tests::workers_integration_push_is_awaited_not_detached`
  + `worker_wasm_compile_tests -- --ignored` (mutation A now targets the
  awaited bridge).
- **Profile lists**: the four integration generators are
  `plan_has_global`-gated but were listed in NO profile — profiled runs
  never emitted the plane at all (only plan-less did). They now ride the
  default `[api]` list; `ctx.ext_points.is_some()` remains the
  presence gate.
- **Doctor**: `--extension-points` parse-validates (unknown
  cardinality/direction are parse errors) and cross-checks entity refs —
  domain segment vs domains.toml (hard), entity segment vs model-derived
  tables when a model source is available (hard). `.deploy` compilation
  is hoisted into `cmd_doctor` so both checks share one parse; a
  push-covered domain with no api/worker deploy component in the resolved
  `DeployShape` WARNs (soft, issue #510 — the #503 deferral retired), and
  the signing advisory warns once per run (issue #511).
- **Signing (issue #511)**: `platform_integrations.installations`
  carries a nullable `signing_secret`; when set, `dispatcher.tera`
  HMAC-SHA256-signs `"{timestamp}.{body}"` (timestamp INSIDE the MAC) and
  sends `X-Webhook-Signature: sha256=<hex>` + `X-Webhook-Timestamp` on
  BOTH HTTP legs (the `dispatch_worker.tera` `outbound_headers`
  factoring — compute once as data, cfg-gate only the transport). NULL ⇒
  unsigned delivery (documented back-compat). Receivers verify with the
  emitted `integration_dispatch::verify_event_signature` (constant-time
  MAC check + 5-minute replay window, `EVENT_SIGNATURE_MAX_AGE_SECS`).
  Deliberately exceeds the webhook plane's precedent, whose timestamp
  header is unsigned; the webhook plane is untouched. Doctor's
  unsigned-delivery advisory (it cannot see the database) is ON by default
  and goes quiet only when the consumer asserts provisioning in
  extension-points.toml (issue #566): `[push_plane]
  signing_secret_provisioned = true` (a strict, reserved table — so
  `push_plane` is not a usable extension-point id; a misspelled key is a
  parse error). Gate: `init_tests ::
  doctor_signing_advisory_is_silenced_only_by_an_explicit_provisioning_signal`.
- Gate: `cargo test -p codegraph --test extension_points_tests` (7,
  node-free) + `doctor_validates_extension_points` in `init_tests`. The
  signing construction carries a computed known-answer vector (#518):
  `event_signature_computed_vector_and_verify_round_trip` extracts the
  rendered `event_signature`/`verify_event_signature` into a scratch
  crate and executes them against a python-pinned HMAC hex plus the
  verify round-trip and the replay-window rejections (stale > 300s,
  future > 60s, tampered body, wrong timestamp, missing `sha256=` prefix,
  malformed hex).

### Catalog/installations API mounting (issue #521)

The catalog/installations API is MOUNTED, not just emitted:

- **Workers topology — the gateway is the host**: `integration_catalog` /
  `integration_config` emit into `workers/gateway/src/` (the cornucopia
  handler variant `integration/catalog_handler_cornucopia.tera` — raw SQL
  over the per-request `GenericClient`, `set_config('app.organization_id')`
  RLS scoping so the `platform_integrations` policies bind; workers topology
  compiles no root `src/` tree, so root-only emission was dead output). The
  gateway router (`gateway.tera` wasm + `gateway_main.tera` native) merges
  `integration_router()` behind the shared worker auth middleware — static
  segments win over the `/api/v1/{domain}/{*path}` catch-all, so
  `/api/v1/{version}/integrations/*` resolves locally, everything else still
  forwards. The gateway gains a LEAN AppState (`client_source`, `db_params`,
  `jwt_secret`, `supabase_url` — `gateway_app_state.tera`) plus the shared
  `middleware.rs`/`error.rs`/`db_client.rs` compile closure; it NEVER
  depends on the hooks-api crate (shared templates render with
  `hooks_api_crate` stripped). Cargo: cornucopia/auth deps gated on
  ext-points + cornucopia provider, `native` enables
  `cornucopia-queries/deadpool`, `cloudflare-worker` enables
  `worker/tokio-postgres` + `cornucopia-queries/wasm-async`. wrangler: a
  `[[hyperdrive]] binding = "PLATFORM_DB"` block + monolith-parity auth
  `[vars]` (`SUPABASE_JWT_SECRET`/`JWT_SECRET`/`SUPABASE_URL`/`DATABASE_URL`).
- **Monolith — mounted likewise**: `main.tera` declares
  `mod integration_{dispatch,catalog,router,config};` (both admin-CLI and
  plain branches — `mod integration_dispatch;` was missing entirely, an
  E0433 with extension points on), `server.tera` merges
  `crate::integration_router::integration_router()` at the ROOT (the router
  declares full `/api/{version}/integrations/…` paths, so it cannot nest
  under `/api/{version}`) behind the monolith auth middleware, and `lib.tera`
  re-exports the modules. The inert `/integrations` status stub stays.
  `InstallRequest` carries `#[derive(utoipa::ToSchema)]` so the
  `#[utoipa::path(request_body = …)]` attrs compile now that the modules
  actually do.
- **Presence gating**: no `--extension-points` ⇒ no catalog files anywhere,
  gateway stays the byte-identical thin proxy (no platform modules, no DB
  deps, no hyperdrive block). The registry constructs the four integration
  generators only when the parsed config is present — flag-off is inert even
  with them plan-listed.

### Integration catalog manifests (issue #552)

`tables.tera`'s "populated from manifests at deploy time" promise is now
kept at GENERATE time: repeatable `--integration-manifests <file>` (on
`generate` and `run`; rides `RunArgs.integration_manifests` — the wrapper
template carries it) parses `[integration.<id>]` catalog entries +
`[[installation]]` demo installs (singular TOML key spellings: `integration`,
`installation`) into `codegraph_ext_points::IntegrationManifestSet`
(parse/merge/validate/`render_worker_url`/fnv1a `manifest_hash` live in
codegraph-ext-points). The `IntegrationTablesGenerator` (`.with_manifests`)
then emits `migrations/0010_integration_catalog_seed.sql` after the
extension-point seed: one idempotent `ON CONFLICT (id) DO UPDATE` upsert
per catalog row (worker_url `{app_name}` templated against
`project.identity.app_name` at context build — unknown placeholders pass
through verbatim; `manifest_hash` = fnv1a-64 hex over the canonical field
list, so a manifest edit changes the row hash) plus the optional demo
installations (`ON CONFLICT (platform_organization_id, catalog_id)
DO NOTHING`, status default `active`) — the declarative retirement of
consumers' hand-written `900000_push_plane_bootstrap.sql`.

Validation is a generation-time config error (never half-generation, run
from `run_generators_with_opts` BEFORE any generation): manifests without
`--extension-points` (the rows reference extension point ids only the
plane defines), unknown `extension_point` refs, demo installs referencing
undeclared catalogs, malformed organization UUIDs, and statuses outside
the DDL CHECK set. Absent manifests ⇒ no 0010 file, byte-identical
migration set (presence gating).

**Signing-secret provisioning (the #511 rider)**: `InstallRequest` gains
`signing_secret: Option<String>` (persisted by the install INSERT), and
both handler variants (monolith SeaORM + gateway cornucopia) grow
`set_signing_secret` — `PUT /integrations/installations/{id}/signing-secret`
with `{signing_secret: string | null}` (null = clear, back to unsigned
delivery), mounted by `catalog_router.tera`. The endpoint UPDATEs
`platform_integrations.installations.signing_secret` — the column the
dispatcher SELECTs fresh on EVERY dispatch, so the next dispatch picks the
value up with no restart; the secret is never echoed back.

- Gates: `cargo test -p codegraph --test integration_manifest_tests` (5:
  `manifest_seeds_catalog_row` with worker_url templating +
  demo-installation pins, `absent_manifests_emits_no_catalog_seed`,
  unknown-point + missing-ext-points config errors,
  `installation_settings_accepts_signing_secret` over BOTH provider legs
  + router), plus `cargo test -p codegraph-ext-points` (manifest parse/
  merge/validate/templating unit tests) — all node-free.
- **Deferred**: `doctor --integration-manifests` (the generate path
  validates; doctor parity would mirror `check_extension_points`);
  openapi/hurl coverage of the signing-secret route; a live-API hurl
  leg in the ops api suite.

- **Deferred (pre-#552)**: settings validation of `installation_settings` against the
  typed `{Point}Config` structs (both handler variants take raw JSON);
  openapi/hurl coverage of the mounted routes. The wasm32 compile leg of the gateway
  catalog is GATED by `worker_wasm_compile_tests` (issue #550) — the gate's
  first run exposed that the gateway's `tokio-postgres` dep lived in the
  native-only target table while the wasm `DbClient::Direct` variant
  references it; the dep is now unconditional under the ext-points gate
  (mirroring the worker crates).
- Gates: `workers_topology_mounts_integration_catalog_router`,
  `workers_topology_without_extension_points_keeps_gateway_clean`,
  `monolith_declares_and_mounts_integration_catalog`
  (`--test profile_smoke_tests`, node-free) + `--test
  workers_gateway_compile_tests -- --ignored` (cargo-checks the generated
  gateway crate against a stub `cornucopia-queries` — no live DB needed;
  ops-integration/nightly lane).

### Hooks parity under workers (issue #509 — the #502 refusal retired)

`hooks_api_crate` under `deployment_topology = "workers"` is **supported**:
the lifecycle-hooks surface is persistence-agnostic since issue #509.
The context types (`TxContext`, `PostCommitContext`, `HookControl`,
`HookResult`) live in the hooks crate's generated module
(`{hooks_base}/src/generated/types.tera` output) and erase the provider
handle behind two SPIs — `HookTx` (the OPEN transaction) and
`HookConnSource` (a fresh-connection source) — with `native()`
downcast hatches. Each generated crate carries `hook_adapters.rs`
(`templates/scaffold/hook_adapters.tera`; monolith `src/`, per-worker
under workers): sea_orm adapts `DatabaseTransaction`/`DatabaseConnection`,
cornucopia adapts `DbTx`/`ClientSource` — both targets (deadpool native,
Hyperdrive wasm32).

- **Transactional hooks** (`before_*`, `after_*_tx`) run on the open
  transaction on BOTH providers — the cornucopia command path's
  `client.transaction()` `DbTx` is real; `HookControl::Abort { reason }`
  ⇒ `tx.rollback()` + conflict error is preserved (the per-provider
  rollback error mapping is the only branch left in `command.tera`).
- **Post-commit / `on_query`** hooks ride the `HookConnSource` adapter —
  no `#[cfg(not(target_arch = "wasm32"))]` gates remain; they compile and
  fire from the wasm32 worker slice. `worker_app_state.tera` passes the
  registered `Option<Arc<dyn XLifecycle>>` into command/query handlers
  (was `None` — the "compiles but never fires" half of #502 is gone).
- **Consumer migration** (hr-specs and friends): hooks impls import the
  context types from `crate::generated::types` instead of a consumer-owned
  `src/types.rs`; `HookError`/`BulkCreateResults` stay consumer-owned
  (`crate::error`). The `Abort { reason }` shape is unchanged.
- The #502 plan refusal is deleted from `BuildPlan::from_profile`; the
  topology×provider rule (workers ⇒ cornucopia) is untouched. Pinned by
  `build_plan_hooks_api_crate_under_workers_topology_is_supported`,
  `doctor_hooks_api_crate_under_workers_topology_is_supported`, and the
  template pins in `template_harness/command_query.rs`
  (`cornucopia_command_keeps_all_hooks_without_wasm_gates` — tx + post-commit
  sites present, adapter construction, zero wasm gates; `sea_orm_command_keeps_transactional_hooks`).
- **Runtime pins + the never-compiled fix (issue #518)**: the #518 hooks
  runtime test exposed that the #509 command.tera rework NEVER COMPILED —
  `TxContext::new(&HookTxAdapter(&tx), …)` drops the adapter temporary at
  the statement end while the context still borrows it (E0716), and
  `native(&self) -> &dyn Any` cannot return a borrowed-generic `self`
  (object default is `+ 'static`). Fixed: command.tera binds
  `let tx_adapter = HookTxAdapter(&tx);` before every `TxContext::new`
  (all six sites, both providers), and the `HookTx`/`HookConnSource`
  traits plus their adapters/forwarders return `&(dyn Any + '_)` —
  every touched block is hooks-gated, so flag-off output is byte-identical
  (canaries re-verified). The runtime pin
  (`hooks_cornucopia_runtime_tests -- --ignored`, Postgres via
  `DATABASE_URL`) assembles the generated command path VERBATIM
  (`command.rs`, `hook_adapters.rs`, `db_client.rs`, hooks `generated`
  tree, repository trait/DTOs) over the runtime-capable cornucopia-queries
  stub (now shared as `tests/test_framework/cornucopia_queries_stub.rs`)
  plus ONE hand-written repository stand-in (same type/method shape, real
  INSERT via `GenericClient` — the repo plane has its own pins; its method
  signatures spell the trait's `Box<dyn std::error::Error + Send + Sync>`
  (issue #813), so a change to the plane's error type must move the
  stand-in in lockstep or it stops implementing the generated trait), then
  runs against real Postgres: `hook_fires_on_create_under_cornucopia` (hook
  observes + SQL on the OPEN tx, post-commit marker on a fresh connection,
  row lands) and `abort_rolls_back_under_cornucopia` (Conflict + row AND
  marker absent). Wired into the `test-ops-integration` CI job.

### Per-domain worker config (domains.toml)

All keys on `DomainEntry` in `crates/codegraph-config/src/config/domain.rs` are
optional (`#[serde(default)]`), so existing domains.toml files parse unchanged:

| Key | Type | Default | Semantics |
|-----|------|---------|-----------|
| `worker_name` | `Option<String>` | `{app_name}-{domain}` (via `worker_name_or()`) | Cloudflare Worker name for this domain |
| `custom_domain` | `Option<String>` | None (gateway default route `/{domain}/*`) | Custom domain / route pattern |
| `service_bindings` | `Option<Vec<String>>` | `depends_on` (via `service_bindings_or_depends()`) | Other domain workers this worker can call |
| `hyperdrive_binding` | `Option<String>` | `"HYPERDRIVE"` (via `hyperdrive_binding_or()`) | Hyperdrive binding name |
| `cron_triggers` | `Option<Vec<String>>` | None | Cron expressions for scheduled handlers |
| `remote_include_mode` | `Option<String>` | `"sql"` (via `remote_include_mode_or()`) | `"sql"` or `"http"` — how cross-domain `include` queries are satisfied |
| `webhooks` | `Option<bool>` | `false` (via `webhooks_or(default)`) | Enable webhook endpoint/subscription CRUD + dispatch/delivery on this domain's worker |
| `queue_name` | `Option<String>` | `{app_name}-{domain}-webhooks` (via `queue_name_or()`) | Cloudflare Queue name for webhook delivery jobs (producer + consumer) |
| `queue_binding` | `Option<String>` | `"WEBHOOK_QUEUE"` (via `queue_binding_or()`) | Cloudflare Queue binding name used in `env.queue(binding)` + wrangler |
| `queue_max_retries` | `Option<u32>` | `5` (via `queue_max_retries_or()`) | Tries a delivery gets; after the last one its endpoint is switched off, unless another delivery got through meanwhile |
| `queue_max_concurrency` | `Option<u32>` | None (omitted from wrangler) | Cloudflare Queues consumer `max_concurrency` |
| `observability` | `Option<bool>` | `false` (via `observability_or(default)`) | Workers native observability: emits an `[observability]` wrangler block, installs a console panic hook + wasm tracing subscriber, and logs per-request metrics to the console |

Convenience accessors on `DomainEntry`: `worker_name_or(default)`,
`service_bindings_or_depends()`, `hyperdrive_binding_or(default)`,
`remote_include_mode_or(default)`, `webhooks_or(default)`,
`queue_binding_or(default)`, `queue_name_or(default)`,
`queue_max_retries_or(default)`, `observability_or(default)`.

### Per-domain webhooks (workers topology)

When a domain sets `webhooks = true`, the worker scaffold emits
`webhook_api.rs` + `webhook_router.rs` + `webhook_dispatch.rs` into
`workers/{domain}/src/` and wires them into the worker's axum router. These
use the **cornucopia** provider templates
(`templates/webhook/{api_endpoints_cornucopia,api_router_cornucopia,dispatch_worker}.tera`)
— separate from the monolith's SeaORM `webhook/{api_endpoints,api_router,dispatch}.tera`
which stay byte-identical (the monolith templates are untouched). The worker
templates render with the per-domain `WorkerDomain` context.

- **wasm32**: a `#[event(scheduled)]` cron (`*/1 * * * *`, auto-added) drains
  `events_{domain}` from pgmq → INSERTs `platform.webhook_delivery` → enqueues a
  `DeliveryJob` onto the domain's Cloudflare Queue; a `#[event(queue)]` consumer
  performs the HMAC-signed HTTP POST and records the outcome. Transient failures
  return an error so the queue retries (plus `next_retry_at` scan).
- **native**: a tokio interval loop (`WebhookDispatcher`) drains + delivers
  inline via `reqwest` (no Cloudflare Queue available offline).
- **test pump**: `POST /_dispatch` (in `webhook_router.rs`) synchronously drains
  `events_{domain}` and enqueues (wasm, via a `Send`-safe `run_in_worker_loop`
  bridge) or delivers (native) immediately, so tests don't wait for cron.
- **wrangler**: `worker_wrangler.tera` emits `[[queues.producers]]` +
  `[[queues.consumers]]` (`max_retries`/`max_concurrency`) plus the drain cron.

Cloudflare Queues are **not** available in local `wrangler dev` (non-remote)
mode — use the native loop for offline testing, or `wrangler dev --remote` / a
real deployment for the queue path.

### Workers native observability (workers topology)

When a domain sets `observability = true`, the worker scaffold emits native
Cloudflare Workers Observability (decision #111) — no hand-rolled OTLP:

- **wrangler**: `worker_wrangler.tera` (and `gateway_wrangler.tera`, when any
  domain enables it) emit a minimal `[observability]` block (`enabled = true`,
  `head_sampling_rate`, from `[workers] head_sampling_rate`, default 1). Off by default, so unconfigured domains stay
  byte-identical to pre-observability output.
- **console logging**: the wasm32 slice installs `console_error_panic_hook`
  (crates.io `0.1`, `[target.'cfg(target_arch = "wasm32")'.dependencies]`) and a
  minimal hand-rolled `tracing::Subscriber` (`worker.tera`) that forwards
  `tracing::info!/warn!/error!` to `worker::console_log!/warn!/error!`. A
  third-party `tracing-wasm` dep was deliberately avoided — it pins a stale
  `wasm-bindgen`, while worker-rs 0.8 ships the console macros unconditionally.
  The native path keeps `tracing_subscriber::fmt::init()`.
- **metrics**: `worker_middleware.tera`'s `metrics_middleware::track_metrics`
  emits a structured `http_request method=… path=… status=… duration_ms=…`
  console line per request (wasm32 only) when observability is enabled. The
   monolith's Prometheus `metrics` recorder (`metrics_middleware.tera`) is
   untouched. Analytics-Engine ingestion remains a future TODO.
- **gateway**: when any domain enables observability, `gateway.tera` installs
  the same subscriber and panic hook (the shared partial
  `scaffold/wasm_observability.tera`) on every fetch, and
  `gateway_cargo_toml.tera` adds `console_error_panic_hook`.

### Deploy environments and the gateway footprint (crewbase#111, #116)

The top level of each generated `wrangler.toml` is the local-development
config (`wrangler dev`). `[workers]` in `domains.toml`
(`crates/codegraph-config/src/config/workers.rs`) adds deploy settings:

```toml
[workers]
compatibility_date = "2026-11-01"   # the default
head_sampling_rate = 0.1            # [observability]; default 1

[workers.environments.staging]
domains = ["core", "payroll"]       # absent: every domain
hyperdrive_id = "<id>"              # every worker + the gateway's PLATFORM_DB
hyperdrive_nocache_id = "<id>"      # the <binding>_NOCACHE config of draining workers (#1082)
hyperdrive_ids = { payroll = "<id>", gateway = "<id>" }  # overrides
gateway_custom_domain = "staging-api.example.com"
custom_domains = { payroll = "staging-payroll.example.com" }
crons = false                       # default true
name_suffix = "-staging"            # the default; "" keeps the top-level names
[workers.environments.staging.vars]
SUPABASE_URL = "https://..."
[workers.environments.staging.gateway_vars]
CORS_ALLOWED_ORIGINS = "https://..."
```

Each environment renders an `[env.<env>]` section
(`src/scaffold/worker_env.rs`) into every worker it deploys and into the
gateway. `wrangler deploy --env <env>` deploys that section. Wrangler does not
inherit bindings into an environment, so each section repeats them:
- Hyperdrive;
- service bindings, retargeted to the suffixed names;
- queues and R2 buckets, under suffixed names;
- vars.

`routes` is always set, because a top-level route would otherwise be claimed
by every environment. The gateway binds only the domains the environment
deploys.

Generation refuses the following, naming the environment and the fix:
- an unknown domain;
- a secret (`SUPABASE_JWT_SECRET`, `JWT_SECRET`, `DATABASE_URL`) set as a var;
- a deployed worker with no Hyperdrive id;
- a worker bound to a domain the environment does not deploy.

**Secrets are never `[vars]`.** The templates list them in a comment only. An
empty deployed var shadows the secret and defeats the `SUPABASE_JWT_SECRET` →
`JWT_SECRET` fallback. Set secrets with `wrangler secret put <NAME> --env <env>`.

**Gateway footprint:** `UPSTREAMS` lists only `in_gateway` domains. At runtime,
`/version` and `/health/all` report only the bindings the deployment actually
has: the `env.service()` binding on wasm, or `GATEWAY_UPSTREAM_*` natively.
`/health/all` answers 503 `degraded` when any bound upstream is not 200. The
`workers` ops suite asserts that the reported set equals the booted workers.

## DB-Level Authorization (#169 db-authz branch)

### Overview

Authorization for generated apps is enforced **in the database** — RLS
policies in the same SQL round trip that touches the data — replacing the
per-request middleware authz chain (issue #169). Per request the generated
stack now spends: 1 auth round trip + 1 context bundle + the statements
(down from 3 authz-related wire trips + 2 context trips). HTTP semantics
are preserved: out-of-scope API-key operations still return **403** (via a
custom Postgres error), cross-tenant access still filters silently
(404/`[]`).

### Trip accounting (monolith, per request)

| Stage | Before | After |
|-------|--------|-------|
| Auth (API key) | 2 (`verify_api_key` + usage log) | 1 (+ async usage log) |
| Auth (JWT) | 2 (`resolve_user_org` + `get_current_user_role`) | 1 (`resolve_jwt_context`) |
| Scope check | 0 in-process + 1 (`check_api_key_scope_by_id` in permission middleware) | 0 (RLS in the data statement) |
| Session context | 2 (`set_config` batch + `SET LOCAL ROLE`) | 1 (single bundled payload) |

### app_user pool (`APP_DATABASE_URL`)

The generated server builds a serving pool from `APP_DATABASE_URL` — the
NOBYPASSRLS `app_user` role created by migration `0002`. When set, no
per-transaction `SET LOCAL ROLE` is needed; without it the pool falls back
to the owner `DATABASE_URL` (**legacy mode**) and the bundle carries the
role flip (a no-op when already `app_user`). Boot migrations always run on
the owner connection. `AppState.pool_mode` (`DbPoolMode::AppUser`/`Legacy`)
records the mode; both generated `doctor` and `codegraph doctor` warn in
legacy mode. The ops api suite pins the `app_user` password
(`app_user_pass`, migration default) and exports `APP_DATABASE_URL`.
Workers topology needs no code change: point the Hyperdrive/`DATABASE_URL`
binding at `app_user` credentials to get pool mode.

### Request context bundle

`set_rls_session_vars` (generated `command.rs`/`query.rs`) and the tree
handler deliver ALL session context — `app.current_api_key`,
`app.current_api_key_id`, `app.organization_id`, `app.correlation_id`,
`app.user_id`, `app.role` — plus the `app_user` role flip in ONE round
trip per operation, on BOTH providers. SeaORM sends one simple-query
payload (`execute_unprepared`, `…; SET LOCAL ROLE app_user`) with the typed
UUIDs inlined and quotes escaped (the simple protocol takes no bind
parameters). Cornucopia's `GenericClient` is extended-protocol only (no
multi-statement payloads, no `batch_execute`), so its bundle is ONE
parameterised `SELECT set_config($1,$2,true), …` whose LAST entry is
`set_config('role', 'app_user', true)` — the `role` GUC is exactly
`SET LOCAL ROLE` (transaction-local, reverts at commit, a no-op in app_user
pool mode), issue #215. Both arms live once in
`templates/ddd/_session_context.tera` (included by `command.tera` with
`session_correlation = true` and `query.tera` with `false`). Pins:
`template_harness :: cornucopia_context_bundle_is_one_round_trip` +
`cornucopia_include_runtime_tests -- --ignored` (asserts `current_user` is
`app_user` inside the transaction and reverts after commit). The workflow
engine's `set_rls_org` is already one statement with no role flip.

### Scope enforcement in RLS (`enforce_api_key_scope`)

`public.enforce_api_key_scope(entity_type, entity_id, action)` resolves the
key from `app.current_api_key_id` (**no bcrypt re-verification per row** —
the old `check_api_key_scope` path re-ran `verify_api_key`'s bcrypt inside
policy evaluation). RESTRICTIVE `scope_enforced_*` policies (AND-combined
with org isolation, `TO app_user, api_key`) are emitted for auditable
tenant tables. API-key sessions without a matching scope raise **P0403**
with an `INSUFFICIENT_SCOPE` JSON payload; row-level filtering continues
below the capability check. Both scope vocabularies are accepted: legacy
objects `{"entity_type","entity_id","action"}` and strings
`{domain}.{entity}.{action}`; `write` covers `create`+`update`. `INSERT ..
RETURNING` also applies the SELECT policy — create-capable keys need
`read` to get the response body.

### Role enforcement in RLS (`enforce_role_action`)

Entities with `permissions.scope` configured in `domains.toml` (the same
gate that used to add the router permission layers) emit RESTRICTIVE
`role_enforced_*` policies calling `public.enforce_role_action(action)` —
the owner/manager/member/employee matrix from the retired
`role_allows()`. The org role rides the bundle (`app.role`, resolved once
at auth time); denial raises **P0403** with a `ROLE_FORBIDDEN` payload.
Entities without permission config keep tenancy-only behaviour.
**Handler-side analogue (issue #792)**: the `?include_deleted=` toggle
(see Include Path System) renders a `manager`-or-better role gate in
the handler — JWT roles rank by `[rbac] roles_hierarchy` (unknown
roles and hierarchies without `manager` fail closed), API-key sessions
bypass it (their authority is the key's RLS scopes — the
`permission_middleware` precedent).

### 403 mapping

Generated domain errors gain `Forbidden(String)` and `from_repo_err()`,
which classifies repo errors by marker: `INSUFFICIENT_SCOPE` /
`ROLE_FORBIDDEN` (the P0403 payloads) and Postgres' canonical
`violates row-level security policy` (org-isolation writes) → HTTP 403;
everything else stays `InternalError`. The tree handler classifies into
`AppError::forbidden`.

**DB errors classify by SQLSTATE and keep their source detail (#810 → #828)**:
the generated app error plane (`src/error.rs`) carries ONE classifier,
`classify_db_error(&impl Display + Debug + 'static) -> DbErrorClass`, and
`from_repo_err` / every `From<…>` conversion delegate to it:

- **Recovery** — downcast to `tokio_postgres::Error` (`as_db_error()`:
  code/message/detail/hint/constraint), to `sea_orm::DbErr`
  (`RuntimeErr::SqlxError(Arc<sqlx::Error>)` → `as_database_error()`;
  `sea_orm::sqlx` is a re-export, no new dependency), and to the
  repository plane's `Box<dyn Error + Send + Sync>` (issue #813), whose
  `source()` chain is walked for `deadpool` wrappers. `Display` is
  consulted only when NO SQLSTATE is recoverable (hand-built sentinels,
  non-Postgres). The domain `errors.rs`'s `from_repo_err` delegates to it;
  the gateway crate renders the same template with `is_gateway` and omits
  the classifier (no tokio-postgres/deadpool/sea-orm deps there).
- **Mapping** — `P0403 | 42501 → Forbidden` (403), `23505 → Conflict`
  (409), `23503 | 23502 | 23514 → Unprocessable` (422; the FK arm names
  the constraint), every other code → `InternalError` (500). The
  `Unprocessable(String)` variant is generic (`UNPROCESSABLE_ENTITY`) and
  `AppError::from_domain_error` already maps 422 → validation.
- **Why** — `tokio-postgres` >= 0.7.15 renders a server error as the bare
  string `db error`; the typed `DbError` lives in `source()`. Every
  `Display`-based classifier on the workers slice was therefore dead: a
  scope-denied INSERT (the `enforce_api_key_scope` policy's P0403
  `INSUFFICIENT_SCOPE`) answered `500 "Failed to create …: db error"`,
  and a unique/FK refusal was an opaque 500. codegraph#810 spent a
  multi-day investigation on a machine/kernel path because of it; the
  consumer's forensics closed that diagnosis (a `scopes = []` probe key,
  `P0403` in the Postgres log, the same body with a wildcard key → 201).
  The create path (`templates/ddd/command.tera`) has no machine seed and
  no kernel call — the race hypothesis is structurally impossible.
- **Delete handlers (issue #1111)** — the CRUD delete maps a refusal through
  `AppError::from_domain_error` like update (keeping the not-found 404 and
  the #1049 Restrict 409), so a `42501`/`P0403` refusal is 403 and a `23503`
  is 422, not a 500. Pin: `error_mapping_runtime_tests ::
  generated_error_plane_is_assembly_ready`.
- **Call sites** — `command.tera`'s inline `contains("duplicate key")`
  check is retired (only the repository plane's typed not-found sentinel
  is matched, by EXACT string); `tree.tera` (both provider arms — the
  cornucopia arm previously downgraded a `Forbidden` to 500) and
  `media_route.tera`'s `db_err` call the one classifier.
- **Logging** — `sqlstate` / `db_message` / `db_detail` / `db_hint` /
  `db_constraint` at ERROR level (visible at the default filter, no
  `RUST_LOG` needed) plus the Debug form. The HTTP envelope stays generic
  for 5xx.

Pins: `cargo test -p codegraph --test error_mapping_runtime_tests`
(node-free emission pin, PR CI) and `-- --ignored` (the runtime lane:
P0403/42501 → 403, 23505 → 409, 23503/23502/23514 → 422, 42P01 → 500,
the boxed repository shape, and the SeaORM/sqlx path — the emitted
`errors.rs` compiled verbatim into a scratch crate) +
`template_harness::database_errors_keep_their_source_detail` (extended) +
the emitted code compiles through `cornucopia_include_compile_tests`,
`command_compile_tests` and the workers wasm gate. **Teeth**: with the
pre-#828 `Display` classifier patched back into the scratch tree, 8 of 9
runtime legs fail (`"db error"` → 500). The live half:
`workers_live_gate` no longer skips `03_scope_denial_403.hurl` /
`04_cross_tenant_404.hurl` — the workers suite provisions
`api_key_limited` (opt-in `hurl.limited_key`) and `api_key_b`, the
fixture's skip list is EMPTY, and the smoke section repeat-creates 50×
failing on any 5xx (the #810 intermittency class). Full record:
`docs/tdd/828-sqlstate-error-mapping.tdd.md`.

### What was removed

`api/scope.tera` (per-route scope guard, both topologies) and the
permission middleware's per-request `check_api_key_scope_by_id` DB lookup.
The permission middleware remains for JWT role checks in-process until
consumers adopt the role policies; its `RequiredPermission` is a
**named-field** struct (`resource`, `action`) — construct accordingly.

### Tests

```bash
# DB-level authorization contract (needs Postgres; pgmq shim makes it
# portable to plain postgres):
cargo test -p codegraph-ops --test authz_contract -- --ignored --nocapture
# Generated app compile gate (needs protoc):
cargo test -p codegraph --test grafeo_e2e_tests -- grafeo_generated_code_compiles
```

### Known limitations / follow-ups

- `public_operations` remains graph-only config; route-level public
  mounting + PUBLIC RLS policies are a follow-up (issue #169 Q3).
- ActiveModel/SeaORM statement payloads cannot carry the context CTE, so
  the context bundle is 1 trip per operation rather than 0; zero-trip CTE
  bundling applies only if repos move off ActiveModel.
- hr-specs' full e2e (~4,062 specs) is the external acceptance gate;
  403 semantics are preserved by design (custom P0403 errors), so specs
  should pass without updates.

## Policy-Driven RLS (`rls_from_policy`, issue #219)

### Overview

The `policy_rls` global generator turns the pherolang actor policy graph
(`ActorNode` / `CapabilityNode` / `GrantEdge`, ingested from `.actor`
imports — see the pherolang authorization section) into ONE Postgres
migration, `020000_policy_rls.sql` (after the per-entity RLS band). Opt-in
via `rls_from_policy = true` under `[features]` in profiles.toml plus
`"policy_rls"` in an `[api]` generators list; the capability requires the
feature (gRPC/ops precedent) and is skipped on plan-less runs. Flag off ⇒
byte-identical output (enforced by a full-pipeline hash snapshot captured
from pre-feature master).

### Mapping table

| Policy element | SQL effect |
|----------------|-----------|
| human actor (`kind: human` or unspecified) | Postgres group role, snake_case via `codegraph-naming`, created `NOLOGIN` (attach with `GRANT <role> TO <user>`) |
| agent actor | existing gateway role `app_user` (never holds DB credentials) |
| `permit` on capability bound to class C | permissive `CREATE POLICY ... FOR ALL TO <roles> USING (p) WITH CHECK (p)` on C's table + `GRANT SELECT, INSERT, UPDATE, DELETE` |
| multiple permit grants with different `when`s | predicates OR-combined; any unconditional grant ⇒ `true` |
| `forbid` | `REVOKE ALL ON C's table FROM <roles>` (auditable; conditional forbids are refused) |
| class `pkg::Name` | last `::` segment, matched against schema titles exactly, then with the configured `Type` suffix |

### `when` → SQL closed subset

`db/expr_sql.rs` parses the stored expression source with `phero-expr` (parse
only, no model) and lowers: own-table field refs (→ quoted column, resolved
through the class's schema properties), string/number/boolean literals,
`date("YYYY-MM-DD")` literals (→ `DATE '...'`, format-validated; the compared
field is guaranteed date-typed by the upstream phero-driver typecheck),
`==`/`=`/`!=`/`<`/`<=`/`>`/`>=`, `&&`/`||`/`!`, parentheses, and `field ==
null` / `field != null` → `IS NULL` / `IS NOT NULL`. EVERYTHING else —
arithmetic, `?.`, `?:`, `let`, lambdas, collection algebra, date calendar
algebra (`plus_days` etc.), `if`, calls, list literals, dotted navigation,
unknown fields — is a HARD generation error naming the capability (pherolang
Cedar-backend philosophy). Postgres only; sqlite is a documented no-op.
Policy-derived RLS is ADDITIVE with the domains.toml-driven RLS: permissive
policies OR-combine (only widening); RESTRICTIVE policies from `rls.tera`
still AND on top.

## API-key authorization modes (issue #635)

API-key sessions used to bypass the actor-policy gates unconditionally
(documented v1 semantics). The #635 decision brief asked "what is an API
key?"; instead of carving one answer into every generated app, each open
question is a strict `profiles.toml` `[features]` key, every accepted value
is a complete generated mode with its own gates, and the defaults are
byte-identical to the pre-#635 output:

```toml
api_key_mode = "bypass"            # "bypass" (default) | "agent" | "delegated" | "per_key"
unmodified_grants = "any"          # "any" (default) | "human" | "agent"
session_kind_planes = ["handler"]  # "handler" [, "rls"]
```

- **Config** (`codegraph-generate/src/profile/api_key_authz.rs`,
  `ApiKeyAuthz` on `BuildPlan.api_key_authz` → `CodegenConfig.api_key_mode`
  / `.unmodified_grants`; templates read `project.api_key_mode`). Unknown
  values and non-strings are hard config errors (the `deployment_topology`
  precedent). `delegated` / `per_key` and the `rls` plane landed with
  issue #857 (see "API-key kinds + the RLS session-kind plane" below).
- **The model owns the grant's kind**: pherolang `GrantEntry.sessionKind`
  (`permit human X` / `permit agent X`, default `any`) ingests as
  `GrantEdge.session_kind: GrantSessionKind` (serde-defaulted,
  skip-if-`Any`; Grafeo `Grant.session_kind` prop written only when
  authored) and rides `Permit.session_kind` out of
  `resolve_effective_permits`. **A kind-scoped `forbid` is kind-blind**
  (forbids every kind — fail-closed; kinds on `forbid` stay a sign-off
  item). **`GRAPH_FORMAT_VERSION` 15 → 16** (a warm cache would read every
  grant as `any` and fail open).
- **One admission rule**: `ApiKeyAuthz::admits(authored, session)` applies
  `unmodified_grants` to kind-less grants only (an authored modifier always
  wins). Every consumer reads it: the handler's human role arms
  (`PolicySurface::from_graph` filters to human-admitting permits), the
  agent arm, the IFML client-side `ROLE_CAPABILITIES` map
  (`IfmlGraphQuerier::with_unmodified_grants`). With all-`any` models and
  the default config every surface is unchanged.
- **`bypass`**: the rendered authorize fn keeps
  `if role == "api_key" { return Ok(()) }` (handler matrix unmoved).
- **`agent`** (`ddd/service_ops/policy.rs`): `PolicySurface` gains an
  `API_KEY_ROLE` (`"api_key"`) entry — the union of every actor's
  effective permits whose grant admits agent sessions — and `agent_mode`
  drops the bypass, so the key arm is rendered by the SAME role-arm
  renderer: capability membership (an unheld capability renders
  `"api_key" => Err("capability `X` is not granted to agent sessions …")`),
  `never_both` (the one deliberate tightening — a key arm holding both
  sides denies — a static check on the key arm, not keyed on the key id),
  grant `when`s over the loaded record. Note `unmodified_grants = "agent"`
  also removes unmodified grants from the HUMAN arms and the IFML client
  map, not only from keys. A policy-less graph
  still yields an (empty) agent surface: agent mode never re-opens the
  bypass. The op-level `when` stays first in both modes. The request
  bundle (`ddd/command.tera` + `ddd/query.tera`, both providers) gains
  `app.session_kind` (`agent` for the middleware's `role = "api_key"` arm,
  `human` otherwise) and `db/rbac_roles.tera`'s `role_at_least` passes key
  sessions on `app.session_kind = 'agent'`, never on the `app.role`
  literal — all gated on `project.api_key_mode == "agent"`.
- **Contracts** — `ServiceOpRoute.api_key: ApiKeyGate` (`Unaffected` /
  `Admitted` / `Denied { reason }` / `Conditional`, from
  `policy::api_key_gate` over the same surface, mirroring the renderer):
  the hurl actions contract pins `Denied` as 403 (row + machine stream
  unmoved) and OMITS `Conditional` (when-only permits — the three-verdict
  rule); the IFML action planner plans `Denied` as one 403 leg
  (`ActionActKind::AgentNotGranted` / `AgentSeparationOfDuty`, asserting
  the handler's own message fragments) and leaves `Conditional` unbuilt.
  Persona keys ARE API keys, so persona view specs are unaffected (views and
  entity CRUD are scope/RLS-gated, not actor-policy-gated); only action legs
  move.
- **Diagnostics**: run-path `ValidationPass` check `api_key_authz`
  (Warning, `ValidationOptions.api_key_authz`) — bypass lists the service
  ops whose grant `when` / `never_both` gates keys skip; agent lists the
  capabilities no agent-admitting grant holds. `codegraph doctor` prints an
  `INFO api-key authorization — …` line naming the resolved mode (doctor
  holds no graph; the policy-aware list is run-path-only).
- **Gates**: `cargo test -p codegraph-generate --lib -- profile
  ddd::service_ops rbac_role ifml::e2e_test::api_key_tests` (parse KATs,
  the mode × grant-kind × `unmodified_grants` surface/render matrix, the
  role-gate template pins + the committed
  `codegraph-ops/tests/fixtures/role_at_least_agent.sql` drift pin —
  re-bless `ROLE_GATE_BLESS=1`), `cargo test -p codegraph-core --lib
  authorization` (kind-blind forbid, wire omission), `cargo test -p
  codegraph --test service_ops_tests -- api_key` (incl. **`api_key_mode_matrix`**:
  every accepted `(api_key_mode × unmodified_grants)` row generated end to
  end over a `.actor` policy with authored `permit human` / `permit agent`
  modifiers, asserting the handler arms, the hurl 403 set, the bundle, the
  role gate and the warning per row — a new accepted value adds its rows
  there; its first run caught the bypass warning over-reporting a
  `never_both` no arm held) + `--test init_tests ::
  doctor_resolves_api_key_modes_and_refuses_unknown_ones`, the compile
  pins `service_ops_compile_gate :: generated_app_compiles_in_every_api_key_mode`
  (ignored, SeaORM monolith, table-driven: bypass / agent × any / agent ×
  human over the kind policy — the policy rides an `.ifml` import shim, so
  the role and key arms compile from REAL grants; the older legs in that
  binary run policy-less) and `worker_wasm_compile_tests ::
  generated_worker_in_api_key_agent_mode_checks` (ignored, cornucopia
  native + wasm32), and `cargo test -p codegraph-ops --test authz_contract
  -- --ignored :: role_gate_follows_the_api_key_mode_in_db` (live: bypass
  passes the role literal; agent passes `app.session_kind = 'agent'` only;
  the literal alone and a human member are denied).
- **Deferred**: a JWT human leg + per-mode run in the live
  `service_ops_hurl_gate` (needs the Supabase stack), `init` scaffolding a
  non-bypass default (the next emitted-contract major), and session kinds
  on `forbid`/delegation grants (sign-off).

### API-key kinds + the RLS session-kind plane (issue #857, #635 slices 2–3)

- **`api_key_mode = "delegated"`**: a key acts as the user who minted it.
  - The session gets the creator's CURRENT org role and `user_id`, and is a
    `human` session.
  - A key with no member creator answers 401, never a downgrade.
  - No bypass and no agent arm: the creator role's arm gates it, and the DB
    role gate ranks it by `app.role`.
- **`api_key_mode = "per_key"`**: each key is stamped at mint time
  (`create_api_key_with_kind(…, 'agent' | 'human')`).
  - `agent` keys are agent principals: the `agent` arm, and
    `app.session_kind = agent`.
  - `human` keys are delegated.
- **One new migration, `0012_api_key_kinds.sql`**
  (`db/api_key_kinds_migration.tera`), emitted ONLY for those two modes.
  `0002` is an applied file and is never edited. The migration adds:
  - the `api_keys.session_kind` column;
  - `created_by` stamped from `request.jwt.claim.sub` / `app.user_id` (this
    also feeds #877's per-principal SoD);
  - `verify_api_key_context` — key, kind, creator and creator role in ONE
    round trip.
- **The middleware** (`scaffold/middleware.tera` + `worker_middleware.tera`)
  verifies through `verify_api_key_context` in those modes.
- **The request bundle** sets `app.session_kind` in every non-bypass mode,
  or when the `rls` plane is on (`project.session_kind_rls`).
- **`session_kind_planes = ["handler", "rls"]`** requires
  `rls_from_policy = true`.
  - `policy_rls` emits ONE policy per (capability, kind):
    `policy_{cap}_{kind}`, with
    `… AND current_setting('app.session_kind', true) = '<kind>'`. An unset
    kind fails closed.
  - Kind-less grants are byte-identical, and forbids stay kind-blind.
- **Run-path `api_key_authz` warnings.**
  - Delegated modes: keys minted with no user (hurl contracts, IFML persona
    keys, seeds) answer 401.
  - The `rls` plane: a `never_both` pair sharing a session kind (RLS scopes by
    kind; SoD is the handler's).
- **Gates.**
  - The profile KATs.
  - `service_ops_tests::api_key_mode_matrix`, which now has the `delegated`
    and `per_key` rows.
  - `policy_rls_snapshot_tests::rls_plane_emits_one_policy_per_capability_and_kind`.
  - The migration fixture KAT (`api_key_kinds_migration_mints_per_mode_and_matches_the_live_fixture`,
    re-bless `API_KEY_KINDS_BLESS=1`) and its live leg
    `authz_contract -- --ignored :: api_key_kinds_stamp_the_creator_in_db`.
  - The compile pins: the `delegated`/`per_key` rows of
    `service_ops_compile_gate::generated_app_compiles_in_every_api_key_mode`,
    and `worker_wasm_compile_tests::generated_worker_in_api_key_per_key_mode_checks`.
- **Record.** `docs/tdd/857-api-key-kinds.tdd.md`.

### Active organization for JWT sessions (issue #1092, part A of #956)

One login can belong to several team organizations (one BaseJump membership
per org). A request names the organization it acts for with the
`X-Organization-Id` header.

- **SQL**: `migrations/0016_active_org.sql` (`db/active_org_migration.tera`,
  `crate::db::ACTIVE_ORG_MIGRATION`), emitted wherever
  `0002_api_key_management.sql` is (monolith scaffold and the workers
  scaffold). 0002 is an applied file, so the changes ride their own file.
  - `resolve_user_org(user)`, the default org: team accounts first, then the
    oldest account, then `a.id`. The `'member'`-first rule is gone, because a
    role change in one org moved every request the user made. The `a.id` key
    settles accounts created in one transaction.
  - `resolve_jwt_context_for_org(user, org)`: `org` NULL is exactly the default
    resolution. With an org, the user must be a member of that TEAM account;
    the result is that org and the user's role in it, else
    `{"forbidden": true}`. It never falls back. Still one round trip. It is
    a separate name, not a `resolve_jwt_context` overload: `0002` grants that
    name with no argument list, which an overload makes ambiguous ("function
    name is not unique") whenever `0002` is re-applied.
  - `list_user_memberships()`: the team orgs of `app.user_id`, oldest first,
    `{organization_id, name, role}`. Personal accounts are left out.
  - EXECUTE on both new functions is revoked from PUBLIC and the Supabase
    roles and granted to `app_user`.
- **Middleware** (`scaffold/middleware.tera`, `worker_middleware.tera`):
  `ORGANIZATION_HEADER` = `x-organization-id`. A header that is not a UUID is
  400 `BAD_REQUEST`. JWT sessions call `resolve_jwt_context_for_org($1, $2)`; a
  non-member org is 403 `FORBIDDEN`. API keys keep their own org and answer
  403 to a header naming another one. The worker now resolves org and role in
  one round trip too (it made two before).
- **Case launcher** (`cases/outbox.tera`): a JWT launcher is re-verified
  against the task's org (`resolve_jwt_context_for_org(user, tenant)`), not the
  user's default org.
- **Gateway CORS** allows `x-organization-id`. The monolith allows any
  header.
- **UI server helper** (`server_api.rs`, `$lib/server/api`): beside a user's
  credentials (never the deployment `API_KEY`), it forwards the org from an
  explicit caller header, then the incoming request header, then
  `locals.organizationId`, then the `active_org` cookie. It exports
  `ORGANIZATION_HEADER` and `ACTIVE_ORG_COOKIE`. The helper is emitted
  if-absent, so an existing tree keeps its old copy until it is removed.
- **Route**: `GET /api/{v}/auth/memberships` (with the #993 auth routes;
  OpenAPI registered). An agent key has no user and lists `[]`. Under the
  workers topology the gateway serves it (issue #1094).
- **hurl** (`05_api_keys.hurl`): the key's own org 200, the zero UUID 403, a
  non-UUID 400, memberships 200.
- **Behaviour change**: a user with memberships in several team orgs may
  resolve to a different default org than before (oldest, not `member`-first).
- **Recorded, not changed**: `app.allow_personal_org` still defaults to
  `'true'` (issue item 4); the Workflows cases worker
  (`cases/workflows/auth.tera`) still resolves the default org only.
- Gates: `cargo test -p codegraph --test auth_api_routes_tests` (wiring +
  the compile pin), `cargo test -p codegraph-generate --lib --
  active_org_migration helper_forwards` (the fixture drift pin, re-bless
  `ACTIVE_ORG_BLESS=1`), and `cargo test -p codegraph-ops --test
  authz_contract -- --ignored active_organization_resolution_in_db` (live:
  the oldest org wins regardless of role, equal timestamps resolve by id, a
  named org resolves its role, another user's org / an unknown org / the
  user's personal account are refused, memberships list, privileges).

## Lifecycle hardening phase 2 (Nov 2026)

One integration branch, one PR; workstreams ws0–ws6, red-first TDD, all new
live gates **Supabase-flavoured Postgres only** by product decision (no
plain-Postgres portability paths added).

- **WS0 — `rex-*` @ 1fe0ca9** (historical; the live pin is `phero-*` @ 4f497e1): rev-only bump to the 0.2-era dedup
  sweep; see the dependency-policy pin for the fallout scan.
- **WS1 — live `service_ops_hurl_gate`**
  (`cargo test -p codegraph --test service_ops_hurl_gate -- --ignored
  --nocapture`, wired into `test-ops-integration` with a hurl `.deb` install
  step): generate the pay_run fixture → GateDb scratch DB (docker fallback) →
  migrations (pgmq shim) → boot the generated axum app → provision an API key
  → hurl the emitted state-aware actions contract (201 create / 200 wired
  transitions / 409 wrong-state + guaranteed replay / 501 seam) plus a
  hand-authored probe on its own row (create 201, submit 200, submit replay
  **403** — the op-level `when` guard lowers into authorize BEFORE the
  api-key bypass: business semantics apply to every session; approve replay
  409 machine CONFLICT; notify 501; unknown-id 404) and a psql state proof.
  Findings folded into the gates: `.actor` policies reach the driver graph
  only via `.ifml` imports (the gate shims a minimal `.ifml`); driver-path
  build gates must inject `type_contracts_base` into their profiles on
  unpushed revs (domain-types pins a git rev by default).
- **WS2 — Supabase-only workers live gate**
  (`cargo test -p codegraph --test workers_live_gate -- --ignored
  --nocapture` + nightly `.github/workflows/workers-gate.yml`, 03:30 UTC +
  dispatch, no secrets needed): 10-domain fixture
  `crates/codegraph/tests/fixtures/workers_gate/` (consumer-style workspace
  with its own `gate-graph` wrapper, 10 dash-free domains, branching leave
  machine via a domains.toml workflow with codelist-bound status,
  cross-package `refers`, a `.ddd` notify seam, cornucopia profile,
  `hurl_contract` in the plan, dedicated Supabase ports 54340+ away from
  resident stacks). **Product decision: the workers suite is Supabase-only by
  design** — plain-Postgres support is deliberately not implemented (faithful
  RLS needs the Supabase image's non-superuser `postgres` role; a plain
  docker superuser silently bypasses RLS). The gate drives regeneration
  itself (the harness's `discover_workspace_root` resolves to the outermost
  workspace by design) and passes `--skip-generate`; it pins migration
  failures == 0 (`apply_migrations` only warns) and asserts a GENUINE
  served-status mix (200/201/204/401/404/409/501 — never all-one-status)
  with the hand-authored `hurl/90_workflow_transition_409.hurl` surviving
  regen. `DEFAULT_HURL_SKIPS` left untouched (hr-specs consumer compat —
  moving its entries needs coordination on that repo's manifests);
  fixture-specific skips live in the fixture manifest. **The fixture's own
  skip list is now EMPTY (issue #828)**: the workers suite provisions the
  same two extra keys the monolith api suite does — `api_key_limited`
  (opt-in via `hurl.limited_key`, a read-only key) and `api_key_b` — and
  passes them as hurl variables, so `03_scope_denial_403.hurl` (P0403 →
  403) and `04_cross_tenant_404.hurl` run through the gateway. Before
  #828 they were skipped, which is exactly why a scope denial could read as
  an opaque 500 (codegraph#810) without any gate noticing. The smoke
  section also repeat-creates the smoke entity 50× and fails on ANY 5xx or
  transport error.
  **The machine-bearing create leg (#810)**: the leave entity's status is
  domains.toml workflow-managed (DTO-excluded, DDL-defaulted), so its create
  never carries the machine state. The `design/inventory.ddd` + inventory
  model carry a machine on an ordinary modeled codelist status instead, so
  the generated CRUD contract's create leg seeds the modeled initial state
  and the cornucopia create must persist it under the workers slice — the
  class a consumer's "machine-bearing create 500s" came from, with the DB
  detail now surfaced by the #810 logging (a failed create logs the
  SQLSTATE/message/detail/hint; the envelope stays generic).
  `gate-graph`'s default `--ddd-files` threads BOTH designs (the ops
  harness's regeneration passes no ddd flags).
- **WS3 — UX-spec required-FK seeding**: the IFML UX family was the last
  fixture family broken for required-FK entities (`createUxRow` posted an
  FK-less body → guaranteed 422). `build_view_ux_test` now rides
  `attach_required_refs` and `createUxRow` emits `dep_setup_js` seeding
  before the create (fresh function scope per call — repeated calls cannot
  collide; `static_data_literal()` keeps the describe-level `UX_DATA` const
  placeholder-free). No-dep path byte-identical; `ux_column_checks`/
  `ux_chip_checks` structurally skip `*_id`; flag-off canaries hold without
  rebless.
- **WS4 — child service-op routes + child delegation**: all five
  `role == "root"` gates relaxed (router ×2, handler, openapi, hurl) — a
  `refers`-linked child with its own repository emits nested action routes
  `POST /api/v1/{dom}/{parent}/{parent_id}/{child}/{child_id}/actions/{op}`
  with `find_by_id_scoped` loads (plain `find_by_id` is conditionally
  emitted), two-uuid `Path` tuples, grandparent-aware paths, nested utoipa
  documentation, mox-first OpenAPI registration (the loop now iterates
  generation-order titles — the config-`entities` loop registered NOTHING in
  mox-first runs), and nested hurl contracts via `resolve_nesting_chain`
  (parent preamble capture → nested create → nested action legs; the
  auth-suite anchor picks the first ROOT entity). Contained-VO ops stay 501
  fail-closed (pherolang Rule 6 — no standalone child repository); depth-2
  grandchild action routes render via the existing grandparent branch and
  now carry the compile pin (issue #629 — the v1 deferral retired: the
  fixture carries a grandchild entity + service ops, the gate asserts the
  depth-2 route/handler/authorize emission and the app `cargo check`s
  clean; the pin's first runs caught the depth-2 service-op utoipa path
  missing the grandparent hop — fixed in `handler.tera`; the CRUD,
  workflow and restore/purge paths followed with issue #1130). Two bug fixes: `bind_entity`'s
  class-typed-signature arm now reads the adjacently-tagged pherolang `TypeRef`
  JSON (`{"type":"class","value":{package,name}}` — it could never match
  before), and `hurl_contract::payload_fields` is workflow-aware
  (workflow/approval-status/immutable fields excluded from create/echo/
  update bodies — generated contracts no longer 422 for modeled status
  fields). `service_ops_compile_gate` carries the child plane AND the
  depth-2 grandchild surface (issue #629 — wired into CI's
  `test-ops-integration` job and the `just ci-local ops` recipe);
  `worker_wasm_compile_tests` compiles child handlers natively + wasm32.
- **WS5 — collision hard error + doctor unbound-op WARN**:
  `check_entity_module_collisions` (consistency.rs, the same ddl-gated site
  as the duplicate-FK gate, hoisted before `run_entity_phase`) hard-errors
  `Error::Config` when two ENTITY-producing titles in one domain strip to
  the same module or pg_table_name, naming both titles; entity +
  contained-VO sharing a module stays legal; the entity-blind
  `ordering.rs` WARN and the duplicate-FK gate are byte-untouched.
  `codegraph doctor --ddd-files` warns on entity-unbound service ops
  (compiled-model predicate mirroring `dead_surface_warnings` minus graph
  lookups). Documented limits: profiles without `ddl` and the workers
  topology keep WARN-only coverage.
- **WS6 — IFML action e2e via the #591 manifest**: the driver's folded manifest
  is PERSISTED, not dropped — `IfmlManifestNode` (singleton-per-run,
  `source_paths` + `model_json`) with `ingest_ifml_manifest`/`get_ifml_manifest`
  on the trait surface (Mock store; Grafeo parameterized `create_node_with_props`
  upsert — the blob carries quotes a GQL literal would corrupt; CachingQuerier
  first-read-wins INCLUDING absence); **`GRAPH_FORMAT_VERSION` 3→4** at
  that point in the lineage (a pre-WS6 cached graph would serve no manifest
  and silently drop the action surface, so it cold-re-ingests instead);
  both driver Pass-1b sites store.
  Consumers: `ViewPom.actions` + `render_actions_section` (POM action methods,
  `{comp}Action{Op}` + error-locator/expect helpers), `ActionTest` payloads
  with sound-by-construction leg planners (501 seam / 200 read+delete /
  200-then-409 update on all-terminal targets / 200-then-403 when-guarded —
  authorize precedes execution, so API-key sessions still hit the denial;
  unresolvable actions stay unbuilt), `render_action_spec` with zero raw
  testids and `.action.spec.ts` stale sweep. The nightly gate runs the FRONT
  DOOR (`compile_and_check_ifml`) + manifest/`.ddd` ingest instead of its
  hand-rolled pipeline; `assert_categories` gains
  `action ok/conflict/forbidden/seam`; the gate fixture gains `refunds.ddd`
  (builtins keep the op set byte-equal) + 4 action declarations. Nightly
  5/5, 37/37 specs. Load-bearing pre-existing fixes en route: the S4c live
  flag was dead (the page imported a live export the module never emitted;
  kit-2.x `query.live('unchecked', fn(id))` arity, `.current?.current_state`
  badge yield, form `data_var` use-before-declaration), the #582 mapped
  select was built but never imported (runtime ReferenceError), mapped
  components now render #559 action buttons, action fail legs read
  `error?.message` not the object (`[object Object]` bug), POM state
  assertions wait out the 5s live poll (12s). Kit-2.x-specific badge/arity
  changes are IFML-plane only — the entity plane (kit `3.0.0-next.24`) keeps
  its own shapes (same object-yield class likely lurks there; recorded,
  entity templates outside this plane's ownership).
  **Guarded views' action specs bind a persona (#809)**: a guarded view's
  client-side guard denies a sessionless spec context and redirects to the
  denial target — mid-click, which Playwright reports as "element was
  detached from the DOM, retrying" until the timeout (the PositionDetail
  detach loop). `ActionSpec.persona` is set for guarded views when
  `ifml_e2e_auth` is on (the first PERMITTED persona from the view's
  persona tests) and `render_action_spec` binds it at describe scope via
  `asPersona` — which also authenticates the spec's fixture seeds (the
  `request` fixture inherits the headers). Unguarded views and flag-off
  output are byte-identical. Pin:
  `ifml::e2e_test::tests::guarded_action_specs_seed_the_permitted_persona`
  + the gate's `GuardedRefundDetail` action category (nightly).

Upstream asks drafted under `docs/proposals/` (001 transition binding,
002 module/table uniqueness, 003 executable service bodies, 004 aggregate
child operations, 005 multi-machine `when` scoping, 006 register properties
+ session-kind grants). **All six shipped upstream in pherolang 0.3** — each
file now records the IR field it became and the codegraph consumer issue
(#660, #668, #662, #661, #663, #668/#670); Part B of 006 stays
decision-gated. 008 (composite service operations) shipped in pherolang#525;
009 (DTO members in statement bodies, for non-create composite steps) is
proposed.

## Workflow route errors (issue #1137)

The workflow actions (`transition`, `approve`, `reject`, `delegate`) answer
through ONE table, `WorkflowError::http()` in `codegraph-workflow`. Its match
has no `_` arm, so a new variant does not compile until someone picks a
status. The generated `workflow_error` (`workflow_action/support.tera`) turns
it into the shared error body with the correlation id.

| Status | When |
|---|---|
| 202 | the transition needs approval: it is accepted, the record keeps its status |
| 404 | no such record, or (approve, reject, delegate) no workflow instance yet |
| 409 | no such transition, terminal state, refused guard, nothing pending, reused idempotency key, lost race |
| 501 | the machine names a guard the app does not implement |
| 500 | machine drift, a pre-kernel definition, a failed write-both, a database fault |

- **Needing approval is not an error.** The engine answers `Ok` with the step
  in `WorkflowState.pending_approvals` (empty when the transition took
  effect). `state_changed` is not notified for a 202.
- `engine::awaited_approval` is the one lookup of the awaited step, for all
  three decisions. `delegate` used to take the first undecided step of the
  whole definition, whichever transition was pending.
- **Consumer migration**: `WorkflowError::ApprovalRequired` is gone; read
  `pending_approvals`. Clients that tested these routes for 500 get the
  statuses above.
- Gates: `cargo test -p codegraph-workflow`, `template_harness ::
  workflow_routes_share_one_error_mapping`, and the workflow legs of
  `statement_count_runtime_tests -- --ignored` (both topologies over HTTP,
  each answer checked against the served OpenAPI document).
  The gate drives them twice: as the owner, and with `app_user` serving.
- **Approval chains reach the engine through `0018_workflow_approvals.sql`**
  (`db/workflow_seed.rs`, emitted only when a workflow configures a step). It
  writes `approval_chains` into the definition and lets every organization
  read the shared `platform.approval_step` rows (a worker serving as
  `app_user` needs that; the monolith's workflow service runs as the owner). 0006 and 0015 are applied
  files and stay unchanged. **Consumer migration**: before it, a transition
  with a configured chain went straight through; now it answers 202 and waits.
- Only approvals of the current request count (`approval.rs`, `decided_at`
  against the instance's `updated_at`), so do not update a waiting instance.
- **Who may decide a step** is one function, `approval::authorize`, run in the
  decision's transaction before anything is written. A new way to decide or
  delegate must call it.
  - The step's `role` or a higher one in `[rbac] roles_hierarchy` may approve,
    reject and delegate. A step role outside the hierarchy is a config error.
  - Whoever was given the step (`delegate`) may do the same, whatever their
    role, for that step of the current request only.
  - The requester may always reject, which withdraws the request. They may
    approve or delegate it only when the chain sets `allow_own_approval =
    true` and their role allows it.
  - API keys follow `api_key_mode`: `bypass` decides any step, an agent key
    none, a delegated key what its creator may. Timers decide any step.
  - Refusals are 403; a delegate who asked for the approval, or is no member of
    the organization, is 422.
- The role order and `allow_own_approval` are compiled into the handler
  (`APPROVAL_POLICY` in `support.tera`), not seeded: an applied migration
  cannot change. The requester is stored in `workflow_instance.context`
  (`approval_requested_by`), so there is no migration either.
- The approve, reject and delegate routes need only the entity's `read`
  permission, because a delegate may hold any role.
- Workflow rows record the user as the actor, and the API key only when the
  session has no user.
- **Consumer migration**: approvals below the step's role, or by the requester,
  now answer 403. A request that was already waiting has no recorded
  requester, so only the role counts for it. `ApprovalContext` and
  `DelegationContext` carry an `Approver` instead of an actor id.
- Gates: `tx_tests` (`the_approval_rules`) and the `drive_roles` /
  `drive_delegation` legs of `statement_count_runtime_tests -- --ignored`.

### Timers, repeated requests and approval states

- **Each timer fires in one transaction of its own** (`timer::fire`), which
  locks the instance first, the order every transition takes. The sweep only
  lists timers. It used to hold a timer row while a second transaction made the
  transition, which cancels that row: the first due deadline hung the sweep, and
  every request for that record behind it.
- `timer::enter_state` runs on every way into a state (a transition, a
  completed approval): it cancels the old state's timers and starts the new
  one's. Do not write `workflow_timer` anywhere else.
- **`timeout_hours`** starts a timer when its step starts to wait
  (`timer::STEP_TIMEOUT`). A required step that times out is rejected, an
  optional one approved.
- A record waiting for approval is still in its old state, so that state's
  deadline runs on and ends the request when it fires.
- A timer the workflow refuses is dropped; one that met a server fault is tried
  again after 5 minutes.
- **`idempotency_key`** repeats an answer instead of failing: the current state,
  with `WorkflowState.replayed`. The same key for something else is 409. A
  repeated approve no longer decides the next step.
- **`dual_status_guards`**: a completed chain sets the instance's approval state
  to `Approved`, a rejection to `Rejected` unless it is already approved. It is
  cleared when the record returns to a state that asks for approval. A guard
  nothing can satisfy is the run-path warning `required_approval`.
- `GET …/workflow` shows the awaited step in `pending_approval` (`step`, `role`,
  `required`, `deadline`).
- A chain now brings the approve and reject routes even without an
  `approval_status_field` (`WorkflowConfig::has_approvals`).
- **`0019_workflow_timers.sql`** comes with timers or approval steps. A worker
  serving as `app_user` lists its due timers through
  `platform.due_workflow_timers`; before, row-level security hid them all.
- **Consumer migration**: regenerate and migrate together, because the engine
  writes the column 0019 adds. Deadlines that never fired are due at once on the
  first sweep. `WorkflowService` gains `fire_timer`, `WorkflowState` gains
  `replayed`.
- Gates: `cargo test -p codegraph-workflow --test timer_tests -- --ignored`
  (`just ops-workflow`; as the owner and as `app_user`) and the workflow legs
  above.
- **Recorded, not fixed**: timers of the initial state do not start, because a
  record gets its workflow instance with its first transition. The entity's own
  `approval_status_field` column is not written. A `reminder` only logs.

## Branch & PR Workflow

- **`master` is the single trunk.** All PRs target `master`; feature branches are
  short-lived (merge within ~2 weeks) and deleted after merge
  (`delete_branch_on_merge` is enabled on the repo).
- No long-lived integration branches: sync trunk into your feature branch with
  `git merge master` instead of maintaining a parallel line.
- CI (`lint`, `test`, `audit`, `ops-integration`) must be green before merging.
  The ops lane (`test-ops-integration`) runs as 7 parallel shards (`ops
  (<shard>)`) whose results the `ops-integration` job aggregates: that one
  check is the required status. On PRs the shards run only once the PR is
  out of draft (or labeled `run-ops`); a draft reports `ops-integration`
  green with the shards skipped, so iterate as a draft and mark ready for the
  full lane. Every push to master runs it. A new ops gate goes into the
  `gates: |` list of the least-loaded shard in ci.yml AND the justfile `ops`
  leg (`ci_local_contract` enforces the mirror). Both the ops shards and
  `test` compile through sccache (`RUSTC_WRAPPER`), which the gate harnesses
  inherit;
  lint runs `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings`.
- Pruning merged branches: `git branch --merged master | xargs -r git branch -d`
  locally; remote heads vanish automatically on merge. Stale/discontinued lines
  are tagged `archive/<name>` before deletion (see `archive/*` tags).
- Worktrees in use: `~/git/codegraph-ifml`
  (IFML line), `~/git/codegraph-samm` (SAMM spike).

## Code conventions

- No `unwrap()` in production code. Use `thiserror` + `?` propagation.
- Imports grouped: std → external → internal → current crate, separated by blank lines.
- Templates in `crates/codegraph-generate/templates/` use Tera syntax.
- 60+ generators in `crates/codegraph-generate/src/` organized by target (api, db, ddd, ui, cli, etc.).
- IFML-specific generators in `crates/codegraph-generate/src/ifml/`.
- gRPC-specific generators in `crates/codegraph-generate/src/grpc/`.
- Cornucopia-specific generators in `crates/codegraph-generate/src/db/cornucopia_*.rs` and `crates/codegraph-generate/src/ddd/cornucopia_repo.rs`.
- New node/edge types go in `crates/codegraph-core/src/types/` + `crates/codegraph-grafeo/src/schema_ddl.rs`.
- New GraphIngestor/GraphQuerier trait methods need implementations in Grafeo engine AND MockEngine AND CachingQuerier. In codegraph-grafeo both live as directory modules: `src/querier/` and `src/ingestor/` — family files hold inherent `query_*`/`insert_*` methods (one per domain family, `pub(super)`), and the single trait impl in each `mod.rs` is a thin delegation adapter (coherence forbids split trait impls). New trait methods: add the inherent method to the right family file + one adapter delegation.
- New gRPC generators need registration in `registry.rs`, a capability entry in `profile/capabilities.rs`, and an entry in `profiles.toml`.
- New persistence provider generators need a `PersistenceProvider` variant, generator capability entries, and registration in `registry.rs`.
- New DB generators (or modifications to existing ones) must use the `SqlDialect` trait (see `crates/codegraph-generate/src/db/dialect.rs`) for type mapping and feature gating instead of hardcoding PostgreSQL types.
- When adding new template files for a dialect, place them in `templates/db/<dialect>/` and the generator selects the right template path based on `database_target`.
- The `project.database_target` and `project.persistence_provider` variables are available in all Tera templates via `ProjectConfig`.

### Resolved entities

`codegraph_generate::resolved_entity::ResolvedEntity` answers, for one entity,
its `domains.toml` entry, URL segment, exposed operations, search surface and
`EntityLifecycle`. A generator that needs two or more of these resolves it once
and reads the answer; it does not combine config, graph and `.ddd` design
itself.

- A plane that needs one fact calls that fact's own resolver
  (`EntityLifecycle::resolve`, `ddd::query::effective_operations`), never the
  config or design behind it.
- `EntityLifecycle::of` is the decision over inputs already in hand;
  `decide_with` is its test seam.

### Route topology

`codegraph_generate::route_topology` is the one rule for where an entity's
routes mount: its role, its ancestors, their path segments and id parameters,
and the FK column to each parent.

- `NestingRules::parent_of` is the rule; `api/router.rs` applies it to the
  entities it mounts. Order: authored aggregate boundary, config `role =
  "child"` + `parent`, then (non-root roles only) the first mounted graph
  parent candidate. A parent the router does not mount falls through.
- `RouteTopology::resolve` gives every other plane the same answer (handler,
  workflow actions, machine read model, service ops, hurl, media, UI pages,
  stores and e2e specs, the IFML child-add form). Never re-derive a parent,
  its segment or the number of path ids from config or `parent_candidates`.
- `PathParams` names the record's own path parameter in the document: the
  conventional `{module}_id`, or `id` when the record has another field of that
  name (`PayRun.payRunId`, issue #1138). A parent's parameter keeps its name,
  because the child has an `id` of its own; its description says when the child
  has a field of that name too. Item routes use `RouterEntity.path_param`,
  `.nest(` prefixes keep `param_name`.
- A sibling's segment comes from `resolve_path_segment_with_config`; passing
  `None` to `resolve_path_segment` ignores a configured `path_segment`.
- It replaced `aggregate::apply_authored_nesting`,
  `workflow_action::resolve_route_role` and the per-plane parent resolvers
  that older sections name.
- Gates: `cargo test -p codegraph --test route_topology_tests` and the
  `route_topology::tests` unit tests.

### Enums without fields have no API (issue #1138)

`ordering.rs` lists every schema that has a table name and never reads
`is_codelist`, so a `.mox` enum of the domain `people` gets a table
`people.{enum}` beside the seeded `common.{enum}`. Databases have that table, so
it and its migrations stay. No API is generated over it.

- `plain_enum::is_plain_enum` is the rule: a codelist with no properties. A
  codelist with fields, and any codelist of the `common` domain (its table is the
  seeded one), keeps its API. `operations` does not matter.
- The pipeline skips the `EntityGeneratorKind::is_api` generators for them. A
  generator that walks entities for the API's sake (router, OpenAPI, CLI, gRPC,
  navigation, test ids) filters with `with_api` / `titles_with_api`.
- `exclude` in `domains.toml` removes the table and its migrations as well.
- Gate: `cargo test -p codegraph --test api_surface_tests`.

### UI template variants

A page has one template; a feature flag selects blocks inside it
(`{% if project.entity_remote_functions %}`, `comp.tanstack`), never a forked
copy of the file. Forks drift: `page_tanstack.tera` had lost the child-add
refresh and the validation-only submit. The `*_load_remote.tera` loads stay
separate files: a direct API fetch and a remote query share almost no lines.

- A consumer `--template-dir` override of a removed name
  (`ifml/svelte/page_tanstack.tera`, `ui/{detail,edit,form}_page_remote.tera`,
  `ui/child_section_component_remote.tera`, `ui/{form,edit}_page_tanstack.tera`,
  `ui/scaffold/settings_webhook{s,_form,_detail}_remote.tera`) no longer
  applies; override the unsuffixed template.

### Failed graph reads

A run whose graph cannot be read stops with a named error. It never generates
an incomplete tree and reports success.

- `CachingQuerier` remembers the first read that fails, even when the caller
  drops the error (`.unwrap_or_default()`, `let Ok(..) else`). `NotFound` is
  an answer, not a failure.
- `check_reads()` turns it into the error. The pipeline asks before it writes
  the entity files and again after the later phases; `ValidationPass` reports
  it as the Error `graph_read`.
- Read the graph through the querier you are handed. A new `GraphQuerier`
  method needs its `CachingQuerier` delegation, through `self.read(..)`: a
  missing one silently uses the trait's default, which had made every
  generator read `get_properties_in_domain` without its domain.
- Gates: `cargo test -p codegraph --test graph_read_failure_tests` and
  `caching_querier::read_failure_tests`.

### Class names and schema titles

`codegraph_core::class_title` is the one rule matching an authored class name
to a schema title: the last `::`/`.` segment, then the exact title, then the
title plus `defaults.type_suffix`.

- `schema_for_class` / `schema_by_name` read the graph and return its errors;
  `resolve_title` takes a set of known titles; `names_title` compares;
  `title_candidates` lists the spellings.
- Never write `format!("{name}Type")`. A `.mox` title is usually bare
  (`Vendor`), so a rebuilt title misses; use the title already in hand.
- Different on purpose: `ingest/chart_ingest.rs` tries the suffixed title
  before the bare one, the hurl contract also tries the `$ref` file stem, and
  `machines.rs` resolves codelists.
- Gate: `ddd_pipeline_tests ::
  bare_and_suffixed_titles_generate_the_same_backend`.

### Authored expressions and Rust literals

- `codegraph_generate::authored_expr` reads the expressions a model author
  wrote: `parse` (refuses text the parser only recovered from),
  `source_text`, `construct` (what a refusal calls a construct) and
  `parse_date_text`. Each target language keeps its own lowering, because
  each has its own typing rules.
- `codegraph_generate::rust_literal` writes Rust string and float literals.

### Size budgets (issue #751)

- **Files ≤ 2,000 lines.** Enforced by `crates/codegraph/tests/file_length_contract.rs` — a plain test in the CI `test` job (clippy has no file-length lint) walking `crates/*/src/**/*.rs`. The over-limit files are allow-listed in that test as tracked follow-ups; a stale allow entry (its file now under the limit) FAILS the test, so the list can only shrink. Integration-test directories (`crates/*/tests/`) and nested fixture src trees (`crates/review/generated-candidate/**`, `crates/*/tests/fixtures/**`) are out of scope (generator output, not hand-maintained source). When a file outgrows the limit, split it into a directory module — `ddd/service_ops/` and `db/ddl/query/` are the reference shapes (mod.rs re-exports preserve every public path).
- **Functions ≤ 250 lines.** `clippy::too_many_lines` is denied in the CI lint job (`too-many-lines-threshold` in the workspace `clippy.toml`). Over the limit a function must either **split by phase** (read, decide, render) or **state why its length is harmless**.
  - Why 250: above it about 4 in 10 functions are decision-heavy, where a missed case hides easily; below it about 1 in 7 are, and a lower limit would mostly force cosmetic splits of straight-line assembly.
  - Exceptions use `#[expect(clippy::too_many_lines, reason = "…")]`, never `#[allow]`: an expectation that no longer applies fails the build, so the list only shrinks. Valid lasting reasons are straight-line assembly, data written out, and a linear test scenario. A decision-heavy function is split instead (issue #1121 split the ones that were over).
  - A long `async fn` also has a runtime cost: its poll frame has overflowed the 2 MiB test-thread stack (`driver/workflows/run.rs`, `service_ops/routes.rs`).
  - `clippy::cognitive_complexity` is deliberately off (a nursery lint; clippy calls it unreliable).
  - The build-script-generated `embedded_templates.rs` carries its own allow (`crates/codegraph-generate/build.rs`).

### Type registry lifecycle (issue #746)

`crates/codegraph-generate/src/type_registry.rs` holds the cross-generator type registry **per run**: `run_generators_with_opts` creates one `TypeRegistryHandle` (`Arc<Mutex<InMemoryTypeRegistry>>`) in `build_generator_context`, stores it on `GeneratorContext`, and the registry injects it into the three registry-consuming generators — `DtoGenerator`, `HandlerGenerator`, and `RepositoryTraitGenerator` (the repository plane threads it through `RepositoryImplEmitter::emit_with_registry`). Parallel or sequential generations in one process are isolated; `RepositoryImplEmitter::emit` and the generators' `new()` default to the ambient handle only for direct construction.

Entity-type pre-registration follows `compute_generation_order`'s title claim: each configured title registers ONCE, under the domain that actually emits it (the order is computed in `build_generator_context` and reused by the pipeline), so a title carried by several domains cannot make imports flip run-to-run.

The process-ambient registry remains as a **compatibility surface only**: the free `register_framework_types`/`register_type`/`resolve_imports` shims read/write it, and `init_type_registry()` is a `#[deprecated]` no-op. **Ambient registrations do NOT affect pipeline runs** — a pipeline that starts with a non-empty ambient registry prints `warning: type-registry: N ambient registration(s) do not affect pipeline runs (issue #746)`. Registration conflicts are visible too: the first path wins, and a once-per-name `warning: type-registry: …` line on stderr names both module paths (`TypeRegistryHandle::conflict_messages` records the same diagnostics for tests — `tracing` is invisible without RUST_LOG, so generation diagnostics use the `eprintln!` convention).

## API handler generation plan (issue #778)

`api/handler.tera` is a 19-line assembler over `templates/api/handler/*.tera` fragments
(support, create, read, update, delete, list, search, semantic_search, tree,
extensibility, mox, service_op). Rust owns the decisions:

- `HandlerContext` (`api/handler/mod.rs`) is the plan IR: pre-rendered path extractors
  (five shapes + child-op-add), guard-presence flags, include default fields, and the
  guard/invariant/media blocks (#338/#666).
- `api/include_plan.rs` owns `?include=` hydration: `IncludeSupport::{SeaOrm,
  CornucopiaHydration, Unsupported}`. Both real providers hydrate (cornucopia is
  DEFAULT ON since #781 P1): SeaORM renders transaction-scoped repository fetches,
  cornucopia renders per-path query-handler calls (`CornucopiaIncludeShape::classify`
  accepts a single-segment scalar `refers`, a single-segment reverse-FK collection and
  one hop of dot notation). Every other SHAPE fails closed with a GUARDED 501 naming
  the requested alias (a request without `?include=` still succeeds) — never a
  provider-level 501, never a 200 with silently empty include data. `Unsupported` is
  retained for a provider that cannot hydrate at all (no production provider; reachable
  via `build_include_plan_with_support`). **Includes exclude soft-deleted related
  rows for auditable entities; soft-deleted sources still hydrate** (issue #784):
  one derivation — `ddd/repository_emitter/include_soft_delete.rs::
  include_soft_delete_marker`, returning `Some("deleted_at")` exactly when
  `EntityTree.is_auditable`, the read plane's own decision (NOT the policy-derived
  `soft_delete_column`, which the mox-first path never populates) — feeds the SeaORM
  filter (`.filter(Column::DeletedAt.is_null())` on the scalar/array/batch target
  loads AND both dot hops) and the cornucopia marker (`AND "deleted_at" IS NULL`),
  pinned by
  `both_providers_derive_the_include_marker_from_one_predicate`. Arrays yield
  `Some(vec![])` when every related row is excluded; a provable array include's
  hurl contract gains the deterministic POST→DELETE→GET-empty leg. Full record:
  `docs/tdd/784-soft-delete-includes.tdd.md`.
- `ddd/service_ops/render/` owns every service-op execution body, dispatched exhaustively
  on `ExecutionKind` (seam / read / delete / update / child_op / create / projection_read /
  body). The handler generator re-renders every route ONCE after its invariant/guard
  post-pass attaches `invariant_block` / `create_guard_block` / `create_invariant_block`.
  Blocks are whitespace-exact copies of the old template output (no trailing newline
  except the body arm, whose plan block already ends with one).
- The service-op header (doc comment, utoipa path/params/responses, signature,
  load/authorize prelude) stays in `service_op.tera` — presentation plus a data-driven
  call, not execution logic.

Gates: `cargo test -p codegraph --test handler_matrix_tests` is the byte-identity oracle
(20 permutations, sha256 fixture; re-bless ONLY with `HANDLER_MATRIX_BLESS=1` and an
enumerated, reviewed diff). Template size budget is 500 lines
(`file_length_contract`, shrink-only allow-list). Compile pins:
`service_ops_compile_gate`, `worker_wasm_compile_tests`, `media_compile_tests`,
`grafeo_e2e_tests::grafeo_generated_code_compiles`. Full record:
`docs/tdd/778-handler-refactor.tdd.md`.

## Dependency policy (#426)

- **Cadence**: monthly Tier-0 lockfile refresh (`cargo update`, lockfile-only PR — the #418 shape); quarterly review of Tier-3 majors against the #417 table. Majors are deliberate epic work — no drive-by major bumps.
- **Deliberate pins** (bump only with their stated gate green):
  - `sqlglot-rust =0.13.2` — exact pin for the SQLite parse gate (a sqlglot regression must never reach a migration file).
  - `grafeo`/`grafeo-*` exact `=x.y.z` pins — the graph engine moves as reviewed patch bumps (#420 shape); the #389 query-count pin must not move up. Currently `=0.6.4`: a file 0.6.4 has checkpointed opens in 0.6.4 or later only, so `GRAFEO_STORAGE_GENERATION` moved 3 → 4 (one cold re-ingest per consumer); 0.6.4 also refuses values where a pattern needs a node and stores no node/edge as a property value. 0.6.3 (#1070: unblocked once restingstate 3f57d52 moved to oxc 0.162, whose `oxc_allocator` no longer depends on bumpalo; 0.6.3 leaves `grafeo-storage`'s on-disk format untouched — only clippy-style rewrites in `file/manager.rs` and `wal/reader.rs` — so `GRAFEO_STORAGE_GENERATION` stayed 3). 0.6.2 changed query semantics (a string never equals a number, `{k: NULL}` matches nothing, wrong-kind operands raise 22G12), so `GRAFEO_STORAGE_GENERATION` moved 2 → 3 for a one-time cold re-ingest. 0.6 replaced the on-disk format; WAL durability moved from the default features into the opt-in `storage` feature, which codegraph-grafeo enables; `GRAFEO_STORAGE_GENERATION` in `schema_ddl.rs` versions the engine's on-disk format inside the persisted-graph cache inputs hash — bump it on every grafeo minor that changes the file format so consumers cold-re-ingest instead of migrating `.graph-cache/graph.grafeo` in place). MSRV moved to 1.99.0 with 0.6.0.
  - `phero-*` @ 759173c (yestechgroup/pherolang main, pherolang#539; was dc8d28a) — a command's arguments, options and prompts take `{ description: "…"; }` (pherolang#537), which the CLI prints as the input's help (issue #1157). A `.deploy` deployment may leave components out (`without a, b`, pherolang#538); codegraph refuses that by name (`deploy_ingest::left_out_components`). #536 carries `polyglot-sql =0.14.12` and salsa 0.29. No FORMAT_VERSION moved.
  - Previous pin: `phero-*` @ dc8d28a (yestechgroup/pherolang main, pherolang#535; was 1c341a7) — diagnostics only (#531–#534): every driver diagnostic carries a registered code, and unknown names suggest close ones. No IR, driver signature or FORMAT_VERSION moved.
  - Previous pin: `phero-*` @ 1c341a7 (yestechgroup/pherolang main, pherolang#530; was 292acea, by way of 0ecb0f8) — child operations take a `capability` clause and a `when` guard on the aggregate root (`root.<field>`, the new `ConditionScope::Root { class }`, mirrored as `DddConditionScope::Root`; issue #1107, see "Child operations guard on the parent's state"). Composite service operations (pherolang#525/#526): `ServiceOperation.steps` (`StepRef { service, serviceRef, operation, bindings: [StepBinding { member, fromStep }] }`), an ordered list of injected body operations run as one unit of work; `DDD_MODEL_FORMAT_VERSION` 5 → 6 (the DDD goldens re-blessed, the upstream `composites.{mox,ddd,evt,ddd.json}` fixture copied verbatim to `tests/fixtures/composites/`). Codegraph mirrors the steps (`DddServiceOperation.steps`, `GRAPH_FORMAT_VERSION` 35 → 36) and lowers each composite onto one unit of work (see "Composite service operations"). Statement bodies reading their DTO input (#529) carry no IR change. Data-backed delegations (pherolang#523: `tenant`, `member of`, `delegation … via <GrantRecord>`) ingest but grant nothing, with a named warning (`ifml_actor_import::data_backed_delegation_warnings`). The `.ddd` front door now skips a design's `.ddd`/`.dmn`/`.evt`/`.cmmn` imports when collecting `.mox` domains (`phero_imports::collect_ddd_domains`, the upstream `ddd_domain_imports` rule); before, an imported `.evt` contract was compiled as a `.mox` domain and failed. The `workers_gate` fixture lock moved with it.
  - Previous pin: `phero-*` @ 292acea (yestechgroup/pherolang main, pherolang#521; was ac3fb4a; still v0.5.0, no FORMAT_VERSION moved) — restingstate moves to 3f57d52 (oxc 0.162, the `xstate-core` → `restingstate-core` crate rename) and phero-driver pins `polyglot-sql =0.14.6`, which codegraph follows; 0.14.6 still types `date - date` as a date, so the #978 check-text rewrite stays, and its parser recurses deeper (the `repository_sql` teeth KAT now runs polyglot on the checker's 32 MiB stack). Closes #1070.
  - Previous pin: `phero-*` @ ac3fb4a (yestechgroup/pherolang main, pherolang#520; was 62545ce; still v0.5.0, no FORMAT_VERSION moved) — the CMMN `when` lowering accepts `?.`, `?:` and domain enum literals (pherolang#504), and `examples/support`'s `NewTicket` carries `refundCents` (pherolang#482), so the case-runtime fixture's `support.ddd` is verbatim again and `raise(NewTicket)` generates (#913 closed). `polyglot-sql` stays `=0.14.4`: phero-driver pins it exactly, so it moves only in lockstep with a pherolang bump. The cases worker `PHERO_REV`, the generated case-app Cargo templates and the workspace + workers_gate locks move with it.
  - Previous pin: `phero-*` @ 62545ce (yestechgroup/pherolang main, the pherolang#519 squash-merge adding the `example` constraint keyword, on top of pherolang#517; was 74369cc) — `FeatureConstraints.examples` (the `.mox` `example` values) flows into `PropertyNode.examples` (grafeo `:Property.examples`, `GRAPH_FORMAT_VERSION` 32 → 33) and drives the hurl contract fixtures (#1043). pherolang#517 moves `DDD_MODEL_FORMAT_VERSION` 4 → 5 for the entity-design persistence `lifecycle { … }` block: codegraph does not lower it yet, so each one is a named hard error on the run path and in `doctor --ddd-files` (`ingest::ddd_invokes::unlowered_lifecycles`, retired by #1049 — see "The `.ddd` persistence lifecycle"), and `tests/fixtures/ddd/*.ddd.json` were re-blessed for format 5. The generated case-app Cargo templates, the cases worker `PHERO_REV` and the workspace + workers_gate locks move with it.
  - Previous pin: `phero-*` @ 74369cc (yestechgroup/pherolang main, pherolang#515 closing pherolang#514; was 658997f; also carries #512/#513) — IFML commands gain a typed `output:` kind (`phero_ir::ifml::CommandOutput { Table, Details, Json, None, Custom }`; an unknown kind is checker error E0112, which the IFML front door treats as a hard error) and `ManifestCommand.output`; `IFML_MANIFEST_FORMAT_VERSION` 2 → 3. Upstream's `IfmlManifest::from_json` accepts only v3, so codegraph reads the stored blob through ONE reader, `codegraph_generate::ifml::manifest::read_manifest`, which accepts v2 (every `output = None`) and v3 and turns anything else into a named error (it replaced a silent `.ok()?` in the IFML action e2e plane). `GRAPH_FORMAT_VERSION` 27 → 28 so warm caches re-ingest the manifest. #512 adds per-call `mappings`, `refuse when` and `effective <field>` to an `invokes` entry (`DecisionRef`); codegraph does not mirror them yet (#987), so `ingest::ddd_invokes::unlowered_invokes_clauses` refuses each by name on the run path (`Error::DddModel`) and in `codegraph doctor --ddd-files` (`FAIL ddd invokes — …`). Gates: `pherolang_fixture_sweep`, `ifml_command_manifest_tests` (upstream `examples/support/cli.ifml` through compile → ingest → `get_ifml_manifest`, mock + Grafeo), the in-crate `ifml::manifest` + `ingest::ddd_invokes` KATs, `artifact_kit_tests`. Epic #578, issue #991.
  - Previous pin: `phero-*` @ 658997f (yestechgroup/pherolang main, pherolang#511 closing pherolang#498 — rule 13; was b0a84e2) — a `logic table` decision may read an information-required decision's result as an input column: `<decision>` for a single-output decision, `<decision>.<output>` for a multi-output one (optional columns; misreads are a precise E0211). The engine evaluates the whole requirement chain in ONE service call; the evaluation value carries only the SERVICE's declared outputs, so an intermediate decision reaches a record field only when the service lists it in `outputs`. No IR, driver signature or FORMAT_VERSION moved. Gate: `pherolang_fixture_sweep` + `ddd_decision_chain_tests` (#987 item 9).
  - Previous pin: `phero-*` @ b0a84e2 (yestechgroup/pherolang main, pherolang#509 closing pherolang#508; was 668f964) — `.dmn` decision-table cells are now checked at compile time: a FEEL name outside the decision's scope (information-required inputs/decisions, knowledge-required models, built-ins) is E0216 (table, rule, column), an unparsable cell is E0208; list-filter names (`orders[amount > 10]`) are not checked. Breaking for models carrying such cells (they used to evaluate to null). No IR, driver signature or FORMAT_VERSION moved. Gate: `pherolang_fixture_sweep` + the case/decision suites (every `.dmn` fixture still compiles).
  - Previous pin: `phero-*` @ 668f964 (yestechgroup/pherolang main, the pherolang#507 squash-merge for #505; was ff6dd74, then the PR branch head f6325e8) — DD10 checked SQL repository queries (`RepositoryOperation.sql`, `DDD_MODEL_FORMAT_VERSION` 3 → 4) plus the eight Studio/v0.5.0-prep commits past ff6dd74, whose one API move here is `DomainImports.vocab` (filled by `workspace_imports::collect_vocab_imports` at every compile site). `GRAPH_FORMAT_VERSION` 26 → 27 (`DddRepositoryOperation.sql_json`). Gate: `ddd_sql_query_tests` + the DDD golden re-bless (the format stamp).
  - Previous pin: `phero-*` @ ff6dd74 (yestechgroup/pherolang; was b5a14b1) — six commits: #452 external case on-parts lower to host-raised `User` listeners (`external_listeners_owned`; `GenerateError::EventOnPart`/`LifecycleOnPart` deleted — mirrored as `CaseNode.listeners`, each a named `case_events` refusal until the runtime raises it); #462 strict event versions (E0650), `publish X as Y` mappings (refused by name at evt ingest), `.deploy` imports `.evt` + profile `transports` (ingested; a binding the run's `events_transport` cannot honour is the `event_transport_binding` refusal); #478/#479 `cloudflare.workflows` hosts a case alone and postgres over Hyperdrive is admitted at the edge; Epic RN close-out — `import sigil` → `import rune` (alias kept), `SigilImports` → `RuneImports`, `DomainImports.sigil` → `.rune`, **`phero_rune_model` drops serde and `Expr::to_json`**: the rosetta ingest persists every expression as the wire `phero_ir::rune::RuneExpr` (`phero_rune_resolve::wire::expr`) and reads annotations/labels/rule and doc refs from the compilation's wire model (`rosetta_ingest/wire.rs::WireIndex`), and `rosetta_expr` (plus functions/functions_sql/rules/validations) consumes the typed `RuneExpr` with the historical PascalCase rejection kinds (no generated code moved). `sigil-diag`/`sigil-syntax` leave both locks. `GRAPH_FORMAT_VERSION` 24 → 25. Gates: `pherolang_fixture_sweep` + the rosetta/case/deploy/evt suites.
  - Previous pin: `phero-*` @ b5a14b1 (yestechgroup/pherolang; was 04dad98) — dsntk-rs moves to a7352b9 (pherolang#477): wasm32 support, a pure-Rust decimal128 `FeelNumber` backend on wasm32 (native keeps Intel's library), 32-bit-safe conversions, a pinnable clock for `now()`/`today()`, and no uuid/reqwest in dsntk. Also carried: #475 (site only). No IR, driver signature or FORMAT_VERSION moved. The workspace lock and the committed `workers_gate` fixture lock moved together. Gate: `case_core_wasm_compile_tests` (ignored; the `live-a` shard) + the case suites.
  - `cmmn-rs` @ 2e39d01 in the emitted `Cargo.toml` (was 30245e0): `restingstate-core`/`xstate-ir` @ 3f57d52 (the renamed crate), the same dsntk a7352b9 — one restingstate, one dsntk in the tree.
  - Previous pin: `cmmn-rs` @ 30245e0 in the emitted `Cargo.toml` (was 1abaa95; yestechgroup/cmmn-rs#9): cmmn-core depends on the same dsntk-rs a7352b9 fork instead of crates.io `dsntk 0.3.0`, and enables `uuid/js` on wasm32 only, so the engine stack (`cmmn-core`/`cmmn-json`/`cmmn-engine` + `phero-backend-dmn`) builds for `wasm32-unknown-unknown` on ONE dsntk (issue #936, the edge case backend #917). `case_core_wasm_compile_tests` reads both pins from `cargo_toml.tera`, asserts one `dsntk-feel` in the resolved lock, checks native + wasm32, and REJECTS crates.io `dsntk-feel 0.3.0` on wasm32 (teeth).
  - Previous pin: `phero-*` @ 04dad98 (yestechgroup/pherolang) — case-runtime gaps from codegraph#872 (pherolang#463–#474): CMMN timers (`PlanItemKind::Timer`, mirrored as `CASE_PLAN_ITEM_TIMER`), `start on <item>.create`, service/decision-task `inputs { … }` bindings lowered to engine parameter mappings, Cedar session-kind grants (`context.sessionKind`) and `never_both` lowered as `context.performed` forbids in the actor policy (the generated capability-hold request now supplies both — without them the fail-closed gate denied every hold), machine references across `.ddd` fragments (`DddAppImports::with_owned_cases` became `with_companions`), the Rune registry renumbering (unknown symbol E0101 → E0520) and schema-format validation against the builtin `SerializationFormat` enum. **sigil is RETIRED**: yestechgroup/sigil is archived (the Rune toolchain lives in pherolang), so codegraph depends on `phero-rune-model` + `phero-rune-resolve` (same rev) and parses/lowers/resolves through `phero_driver::rune::compile_rune` (`compiler_stack::compile_rune_workspace`, the one helper the rosetta ingest, `init --rosetta` and doctor share); the only sigil-named crates left in the lock are pherolang's own staged `sigil-diag`/`sigil-syntax`, transitively. Gate: `pherolang_fixture_sweep` + the case/rosetta suites.
  - Previous pin: `phero-*` @ 4168a7a (yestechgroup/pherolang) — Epic CM lands whole (9 commits past a0498bf8): CM1a/b — a `.ddd` application OWNS its `.cmmn` cases (`case "<path>";`, ADR 0014; `DddModel.modules[].cases: Vec<OwnedCase>`, `gather_ddd_app_imports` returns `cases`/`case_buckets`/`case_errors`, `with_owned_cases` feeds them, an unprovided member is E0417); CM2+CM4 aggregate lifecycle on-parts (`OnPart::{Transition, DomainEvent}`, by-identity case-file items, case `emits`/`emission`/`subscriptions`); CM3 `requires`/`requiresRef` + `Role.actorRef`; CM5 deploy awareness (`durableState`/`timers`, `caseStore`); CM7 case versioning (`CaseDef.version`, `phero_backend_cmmn::compat`); CM8 the lowering validated against the real cmmn-rs engine; and `phero_backend_cmmn::generate_owned`. No driver signature and no FORMAT_VERSION moved (`library.ddd.json` needed no re-bless). codegraph's case plane now ingests cases only through the owning `.ddd` (the `--cmmn-files` input is retired — see "Case plane"); `GRAPH_FORMAT_VERSION` 17 → 18 rides the bump. `phero-backend-dmn` (the dsntk-backed `DecisionEngine`) and `phero-backend-cedar` join the workspace pin set for epic #872's later batches; no crate links them yet (cargo reports them as unused workspace deps). The committed `workers_gate` fixture lock moved in the same change. Gate: `pherolang_fixture_sweep` + `case_runtime_tests` + `ddd_golden_tests`.
  - Previous pin: `phero-*` @ a0498bf8 (yestechgroup/pherolang) — the Rune + case-citizenship era (28 commits past the 958acd0b machine-reference pin). The Rune epic (pherolang#417–#441, RN8–RN17) makes `.rosetta` a first-class compiler Surface (`phero-rune-model`/`phero-rune-resolve`, the Rune parser in `phero_syntax::rune`, sigil-cli retired) and upstream now VENDORS its staged `sigil-diag`/`sigil-syntax` crates in-tree, so there is no shared sigil rev to lockstep with any more — our rosetta ingest keeps consuming the yestechgroup/sigil pin directly. CM6 (pherolang#436) lands `.cmmn` cross-layer citizenship: `compile_cmmn_str` with the five import buckets, `execute <alias>.Service.op` resolving against the design, criterion graph edges, and the `E0600`–`E0649` diagnostic band — the surface issue #873's C1 consumes (CM1's `DddModel.cases` is still open upstream). Epic EV (pherolang#435) adds `ServiceOperation.emitted_refs` + `emission` (the outbox producer contract) beside the unchanged `emits` string list, so the events-producer mirror (#820) is wire-compatible. Also carried: `E0416` (a repeated `emits` name in one clause is now a compile error — the R5 planner rule stays as the stale-artifact gate, unit-pinned on the planner). `DDD_MODEL_FORMAT_VERSION` stays 3, `phero_syntax::words` (the `migrate` escape tables) and the restingstate pin are unchanged. `phero-backend-cmmn` joins the pin set — the ONE reference lowering from `CmmnModel` to the cmmn-rs engine's `CaseDefinition` JSON. **Stack depth**: the pinned compiler resolves the Rune builtin models on every domain lowering and its Rune expression parser recurses per nesting level — on a 2 MiB thread (the tokio worker default, where the async driver and every consumer's `#[tokio::main]` run the ingest) a model with `import sigil` overflows. Every phero compile therefore runs on a dedicated 32 MiB thread (`ingest/compiler_stack.rs::with_compiler_stack`, with transparent `compile_*` wrappers; the ingest, doctor, LSP, migrate and IFML paths all route through it). Upstream should grow the parser stack (`stacker`) or parse iteratively; the helper can then go. Gate: `pherolang_fixture_sweep` + `ddd_pipeline_tests` (the library fixture imports sigil).
  - Previous pin: `cmmn-rs` @ 1abaa95 (yestechgroup/cmmn-rs; was 4482fed2 — engine fixes: criterion-free milestones, if-part-only sentries, null if-parts, the unsatisfied-sentry audit, and ENFORCED task input mappings: a task whose mapped case-file input is unavailable refuses to start, which the generated case scenarios now seed) — the CMMN 1.1 engine (`cmmn-core`/`cmmn-json`/`cmmn-engine`) generated case runtimes embed (#873), pinned by rev; its `xstate-core`/`xstate-ir` deps are git-pinned to the same restingstate rev codegraph carries (yestechgroup/cmmn-rs#3 made the crates git-consumable), so exactly ONE restingstate version exists in the tree.
  - Previous pin: `phero-*` @ 958acd0b (yestechgroup/pherolang) — the machine-reference era (pherolang#387/#388): `.ddd` machines may be authored in TypeScript/XState (`machine <field>: <Enum> from "path.machine.ts";`) and the compiled artifact embeds the canonical `xstate_ir::Machine` JSON (`machineIr`) + provenance (`machineProvenance`: path/machineId/contentSha256); `DDD_MODEL_FORMAT_VERSION` 2 → 3. Also carried: resolved event identities (`Design.emits` vs `.evt` contracts), intent traceability (`.intent`), DF1–DF4 design-contract hardening, and the `extend` child-op alias RETIRED (the grammar accepts only `children <Class>`). `phero-ir|driver|expr|ifml|syntax|backend-common` are the crates we consume; sigil stays on 69115a7 (upstream's own pin, so lockstep is a no-op). Gate: `pherolang_fixture_sweep` (+ `DDD_GOLDEN_BLESS=1` when the artifact stamps move). Previous pins: `phero-*` @ 4f497e1 (v0.4.0 + the shared surface kernel, epic pherolang#328 SK1–SK6 via PRs #336/#337), `phero-*` @ 298267e (the 0.3 rebrand + DDD epic DD1–DD9, `docs/pherolang-upgrade.md`), and `rex-*` @ 1fe0ca9 (the 0.2-era PR #174 dedup sweep — artifacts then carried `rexVersion` with `formatVersion` 1).
  - `cornucopia ~1.1` — the build dependency of every generated `cornucopia-queries` crate (`db/cornucopia_config.rs`, both the `cornucopia.toml` manifest and `initial_manifest`). A cornucopia minor can change the `GenericClient` trait it generates, which `db_client.rs` implements, so the pin stays on one minor (`~`) and moves deliberately. 1.1.0 (2026-12-17) did: `query_raw` takes a parameter slice, and the trait gained `execute_typed` and `query_typed_one`/`_opt`/`_raw`, which cornucopia now calls itself, passing each parameter's type when it can map it. The generated client (`templates/scaffold/db_client/generic_client.tera`, one `generic_client!` macro for `DbClient` and `DbTx`) forwards those typed calls to tokio-postgres's unnamed typed protocol and still plans untyped calls (including `query_raw`) against the `param_types` table (#964). `TypedClient`'s overlapping methods are called by path inside `db_client.rs` (method syntax is ambiguous once both traits apply to `DbClient`). A minor bump moves `db_client.tera`, `db_client/generic_client.tera` and the test stub (`test_framework/cornucopia_queries_stub.rs`) together. Gates: `cornucopia_lifecycle_compile_tests -- --ignored` (real cornucopia) and `worker_wasm_compile_tests -- --ignored` (wasm32 over the stub).
  - `restingstate-core` @ 3f57d52 (yestechgroup/restingstate; renamed from `xstate-core` @ da0c804d, same API — `Interpreter`, `Machine`, `StateValue`, `validate_machine_json`, the `xstate_ir` re-export) — the machine kernel (issue #815, Lane 1 of epic #812): re-exports `xstate_ir` (the `Machine` IR the pherolang artifact embeds as `machineIr`), the fail-closed `validate_machine_json` boundary, and the interpreter/snapshot surface Stages 2–3 build on. Pinned by rev; pherolang itself pins this same rev for its machine-reference work, so exactly ONE restingstate version exists in the tree — **move only in lockstep with a `phero-*` bump**. `default-features = false` (tokio-free, wasm32-safe). Gate: `machine_kernel_tests`.
  - `tree-sitter = "0.25"` and (no direct) `salsa` — **gated on an auto-lsp release > 0.6.2**: `links = "tree-sitter"` forbids version coexistence and auto-lsp re-exports 0.25 / pins salsa 0.22 internally (documented next to the workspace pins, #422/#423).
  - `deadpool-postgres 0.14` in the generated workers — cornucopia writes the `cornucopia-queries` manifest itself and 1.1 pins `deadpool-postgres 0.14.1`, so 0.15 beside it would be two incompatible `Object` types. Move it only with a cornucopia that generates 0.15.
  - `polyglot-sql =0.14.12` — phero-driver pins it exactly; it moves only with a `phero-*` bump.
  - `typescript ^6` in every generated and in-repo npm project — TypeScript 7 has no JavaScript compiler API: `openapi-typescript` needs one, and `svelte-check` then needs a `contentMappers` tsconfig entry.
  - `cookie ^2` is a direct devDependency of the generated `ui/package.json`, never an override: SvelteKit 3 requires `cookie ^2.0.1`, while `@supabase/ssr` calls `parse`/`serialize`, which v2 dropped. The direct entry puts v2 at the root and ssr nests its own v1.
  - `emdash ^0.34` / `@emdash-cms/plugin-cli 0.8.1` — the plugin runs inside the community-os host, whose emdash version is the peer. Move them with the host.
  - npm exact pins and range floors name versions at least two weeks old.
  - Rust toolchain: root `rust-toolchain.toml` pins the channel (currently `1.100.1` — issue #627). `dtolnay/rust-toolchain@stable` reads it, so local and CI compilers cannot drift (the PR #626 clippy-lint-drift class is structurally closed). The pin moves MONTHLY alongside the Tier-0 lockfile refresh, never silently: bump the channel AND the `PINNED_CHANNEL` literal in `crates/codegraph/tests/ci_toolchain_contract.rs` in the same commit (the contract test enforces the pairing and the file's presence/shape — components rustfmt+clippy, target wasm32-unknown-unknown for the #517/#550 gates). The generated case-app Dockerfile follows the pin (`cases::compose::RUST_IMAGE_VERSION`), so check that `rust:<version>-bookworm` is published first: 1.101.0 (2026-12-24) had no image on 2026-12-28, which is why the pin stayed on 1.100.1.
- **Committed fixture locks move with the pin**. Any PR that moves the `phero-*`/`restingstate-core` rev MUST refresh the committed fixture lock in the same PR — a fixture is its own workspace with its own lock, and cargo does not repair a locked package that conflicts with a newly required one (not even without `--locked`), so a stale lock fails at resolution rather than re-resolving (issue #841: after the pherolang 0.4 pin the `crates/codegraph/tests/fixtures/workers_gate/Cargo.lock` still pinned `phero-* @ 4f497e1`/`bumpalo 3.20.3`, the new `oxc_allocator 0.77` demands `bumpalo =3.19.0`, and `cargo metadata --locked` exited 101 — the nightly Workers Gate was red for days). Refresh with `cd crates/codegraph/tests/fixtures/workers_gate && cargo update` (targeted `-p <pkg> --precise <ver>` keeps the diff small). PR CI pins the class node-free: `cargo test -p codegraph --test workers_gate_fixture_lock_tests` asserts every git package present in both locks (paired by name + repository URL, never by the rev-carrying source string — the original pairing silently skipped exactly the stale revs it existed to catch, fixed in the dependency sweep) resolves to the same commit and that `bumpalo` agrees, so the drift fails on the pin-moving PR instead of in the nightly.
- **Emitted-contract majors** (sea-orm, utoipa, and friends pinned inside generated `Cargo.toml`s) ship with: review-fixture regeneration, re-blessed byte-identity baselines, an enumerated diff, and a consumer migration note in the PR (#424/#425 shape). Generated apps link `codegraph-workflow` — the workspace crate and the emitted app must stay on ONE sea-orm major.
- **Generated apps build offline (issue #1069)**: the emitted
  `utoipa-swagger-ui` dependency enables `vendored`, so its build script
  takes the Swagger UI assets from `utoipa-swagger-ui-vendored` instead of
  downloading a zip from GitHub (which failed in sandboxed and offline
  builds, the compile gates included). `SWAGGER_UI_DOWNLOAD_URL` is no
  longer needed.
- **Generated apps need system CA certificates (reqwest 0.13)**: the emitted `reqwest = { version = "0.13", features = ["rustls"] }` verifies TLS against the platform roots — 0.13 dropped the bundled `webpki-roots` option — and the app's HTTP client refuses to build when the host has none (`No CA certificates were loaded from the system`, a boot failure). The generated `Dockerfile` installs `ca-certificates`; a consumer running the binary in a bare image must do the same. `case_mvp_compose_gate`'s `ubuntu:24.04` override mounts the host bundle for the same reason.
- **Byte-identity discipline**: any template commit that changes generated output MUST re-bless the canaries (`ux_rules_pre_feature_tree.sha256`, `policy_rls` snapshot, review fixture) in the SAME PR with an enumerated diff. Master has shipped un-blessed template changes before (#433 catch-up) — don't repeat it.
- **cargo-audit**: runs in CI on every PR (the `audit` job). `audit.toml` carries NO ignores (the `RUSTSEC-2026-0459` libsqlite3-sys ignore cleared with the dependency sweep — the lock carries libsqlite3-sys 0.40). Known accepted warnings (non-fatal, watch list — delete the entry when cleared): `RUSTSEC-2025-0141` (bincode unmaintained — transitive via grafeo, #534), `RUSTSEC-2026-0543` (chrono unmaintained) and `RUSTSEC-2026-0555` (chrono-tz unmaintained) — both new with the dependency sweep's lockfile refresh. **Cleared** by that refresh: `RUSTSEC-2026-0386` (tokio, #533), `RUSTSEC-2026-0442` (arrow-data), `RUSTSEC-2026-0486` (rustix, #678); `RUSTSEC-2026-0308` (salsa 0.23) cleared earlier with the pherolang 0.3 pin (#535).
- **dependabot**: scoped to GitHub Actions only (`.github/dependabot.yml`); Cargo automation is consciously declined for the reasons above.

## Pherolang pin (machine-reference era, pherolang#387/#388)

The live pin is `phero-*` @ `958acd0b` (v0.4.0 line + the machine-reference
era, 28 commits past the 4f497e1 shared-surface-kernel pin). For our ingest
path the move is DATA-shaped, not API-shaped: no `compile_*_str` signature
moved, but the compiled `.ddd` artifact changed shape —

- `DDD_MODEL_FORMAT_VERSION` 2 → 3 and a new `domainFingerprint` provenance
  block, so the committed DDD golden re-blessed (`library.ddd.json`: exactly
  those two deltas — the fixture carries no machine references, so no
  `machineIr` moved).
- `Design.machine_ir: Option<serde_json::Value>` — the canonical
  (keys-sorted-recursive) `xstate_ir::Machine` JSON of a REFERENCED
  machine (`machine <field>: <Enum> from "…ts";`), absent on inline
  machines and machine-less designs.
- `Design.machine_provenance: Option<MachineProvenance>` — `{ path,
  machineId, contentSha256 }` (camelCase), the hash over the canonical IR,
  recomputable from the artifact alone.

codegraph mirrors both onto `DddDesignNode` (issue #815, `GRAPH_FORMAT_
VERSION` 14 → 15) and pins `restingstate-core` @ 3f57d52 (restingstate; `xstate-core` before #1070) for the
`Machine` type + `validate_machine_json`; see the dependency-policy entries
above. The `extend` child-op alias was RETIRED upstream in the same window
(DF4) — our sources already spell `children <Class>`, so no fixture moved.

The historical SK1–SK6 record (the 4f497e1 bump, PRs #336/#337):
- The public `compile_*_str` entry points take one inert
  `phero_driver::CompileInputs` instead of parallel `(path, payload)` slices.
  Build it with `CompileInputs::from_domains` plus
  `with_imports`/`with_designs`/`with_flows`/`with_actors`/`with_decisions`;
  `compile_str`/`compile_files`, the gatherers and every result type are
  unchanged.
- `.ifml` diagnostics are the workspace's shared `(path, Diagnostic<&'static
  str>)` record (SK2). `IfmlDiagnostic` is gone: the file is the tuple tag,
  and `severity`/`code`/`span` are record fields (code and span are
  `Option`s). `compile_ifml_str`, `check_ifml*` and `manifest_ifml`
  signatures are unchanged.
- One surface identity (`phero_parser::Surface`) and one import walker
  (SK3/SK5). No artifact shape moved.
- The one committed-fixture change is the provenance stamp:
  `tests/fixtures/ddd/library.ddd.json` re-blessed `pheroVersion` 0.3.0 →
  0.4.0 — the documented rev-canary re-bless in `ddd_golden_tests.rs`, not a
  shape change. `formatVersion` stayed 2 at that bump (the 958acd0b bump
  later moved it to 3 — see the section header above).

## Pherolang 0.3 upgrade (rebrand + the DDD/IR epic)

`yestechgroup/rexlang` is now **`yestechgroup/pherolang`**; every crate is
`phero-*`. We pin `298267e` (default-branch HEAD = `v0.3.0` + the DDD epic
DD1–DD9). Full review, break inventory and the feature roadmap:
`docs/pherolang-upgrade.md`; epic #654.

- **Wire break (0.3).** Provenance key `pheroVersion` (was `rexVersion`),
  instance `"$type":"phero.instance"`, `$id` `urn:phero:model:…`, artifact
  file convention `.phero.json`, and **every artifact `formatVersion`
  1 → 2** (`FORMAT_VERSION`, `ACTOR_/DDD_/IFML_/IFML_MANIFEST_/EVENT_/
  DEPLOY_/USE_CASE_/CMMN_/DMN_/INSTANCE_`). 0.2 artifacts are rejected —
  no dual-accept window. `GRAPH_MODEL_FORMAT_VERSION`, the `graph query`
  envelope and the receipt formats stay at 1. **0.3 does not read 0.2
  artifacts**, so a consumer's committed `.rex.json` must be regenerated.
- **`GRAPH_FORMAT_VERSION` 4 → 5** moved with the pin: the graph-cache
  inputs hash covers model/config contents + graph format + storage
  generation, **not** the compiler rev, so without the bump a warm
  `.graph-cache/` would silently serve the pre-upgrade graph. At that
  upgrade the artifact kit fixture was `graph_document_v5.md` (seven bumps
  older than the current `graph_document_v12.md` — see "Format bump
  discipline + doctor signal" for the live constant).
- **`.ifml` re-platformed** Pest → logos + chumsky (artifacts
  byte-identical). `IfmlParser`/`Rule` are gone; the entry points we use
  (`parse_ifml`, `parse_ifml_file`, `compile_ifml_str`,
  `check_ifml_with_actors`, `manifest_ifml`) are unchanged. The normative
  grammar is the EBNF in `phero-ifml`'s `parser/mod.rs`.
- **The DD epic, consumed incrementally.** DD1 resolved identities, DD2
  strict value semantics, DD3 DTO boundaries (`Design.class` became
  `Option<String>` — standalone DTOs; signatures became `DddTypeRef`:
  `Domain(TypeRef)` | `{"dto": "<Boundary>"}`), DD4 authored aggregate
  boundaries, DD5 `invariants`, DD6 collection sets, DD7 error vocabulary
  + `throws`, DD8 multi-file design applications, DD9 typed repository
  queries. Every consumer of a signature slot goes through
  `codegraph_generate::ddd::signature` so the split is interpreted once.
  Ingest skips standalone DTO boundaries with a WARN (they have no `.mox`
  source); a DTO-typed finder/op slot is a *named* rejection.
- **All six of our upstream proposals shipped** (transition binding,
  explicit `table "…"`, executable bodies, aggregate child operations,
  `condition_paths`, register classes + session-kind grants) — the P5
  workstreams delete the workarounds those asks existed to replace.
- **Dependency fallout**: salsa 0.23 → 0.28.5 (clears `RUSTSEC-2026-0308`,
  closing #535), pest/pest_derive leave the graph, tokio still rides the
  monthly lockfile refresh (#533). `cargo audit`'s watch list drops salsa.
- **Migration gate**: `cargo test -p codegraph --test
  pherolang_fixture_sweep` compiles every fixture through the production
  front doors (`.mox` as one union per group, `.ddd`/`.evt` via
  `read_and_compile_*`, `.ifml` via `compile_and_check_ifml`), pinning
  `ddd/invalid.ddd` as the one expected hard-error fixture. A new upstream
  compile rule surfaces there instead of as a consumer `run` failure.
  Goldens: `DDD_GOLDEN_BLESS=1` / `EVT_GOLDEN_BLESS=1`. The DDD golden
  carries `pheroVersion`, so it doubles as a rev canary.
- **Hardening that fell out of the bump (#675)**: a `.mox` set that
  compiles to **no model** is now `Error::MoxModel { reason }` with the
  rendered diagnostics, not a warning + an empty generation. pherolang 0.3
  rejects more models (E0300 duplicate stripped names, Rule 16, …), so the
  old warn-and-skip would have turned a compile rejection into a
  zero-entity app with zero errors. File-level problems that still leave a
  partial model keep warning.

**Landed from the epic's P5/P6 list** (each has its own section above and
its gates green): typed repository queries **#659**, the authored
`transition` binding **#660**, aggregate child operations **#661**,
executable statement bodies **#662**, injected-scope `when` guards
(**#663** — `condition_paths`, see the service-op section below), authored
aggregate boundaries + design invariants **#666** (slice 1 landed: the
ingest mirrors + the graph format bump — enforcement lands with the
#666 epic), and
explicit `table "…"` names +
`register` classes + the compiler word tables **#668**. The upgrade PR
itself carried none of them — they landed as their own slices, which is
what the "never ride the upgrade PR" rule was for.

**Still deferred** from that list: collection
sets (#664), the declared error vocabulary + `throws` (#665), modeled DTO
boundaries (#667), the
tree-sitter `.mox` grammar + LSP for the new syntax (#669), session-kind
grants in `policy_rls` (#670, decision-gated); plus the `.dmn` plane
(#671), the `.uc`/`.cmmn` assessment (#672), the upstream semantic-graph
analytics (#673) and the `artifact check`/`verify` receipts (#674).

## Machine kernel (issue #815, Lane 1 of epic #812)

pherolang#388 lets a `.ddd` machine be authored in TypeScript/XState —
`machine <field>: <Enum> from "machines/payrun.machine.ts";` — and the
compiled artifact embeds the canonical `xstate_ir::Machine` JSON
(`machine_ir`, keys sorted recursively) plus provenance
(`machine_provenance`: `{path, machineId, contentSha256}`). The machine
kernel makes that embed a first-class generated artifact. Stages 2
(MachineRuntime/actor interpretation) and 3 (drift checks) build ON this
plane; nothing here interprets machines yet.

- **Ingest front door**: `read_and_compile_ddd` gathers every machine
  reference's TypeScript through
  `phero_driver::project::gather_ddd_machines` (resolved relative to the
  declaring file) and feeds `.with_machines(...)` — the driver is
  filesystem-free and hard-errors `referenced machine file '<path>' was
  not provided` otherwise. Both mirrors ride `DddDesignNode.machine_ir_
  json` + `.machine_provenance_json` (`GRAPH_FORMAT_VERSION` 15; see the
  bump lineage).
- **Validation (fail-closed, twice)**: `machines::machine_kernel_refusals`
  is BOTH the pre-generation pass (`ValidationPass::check_machine_kernel`,
  check `machine_kernel`, Error severity — a refusal never half-writes a
  tree) AND the emitter's own gate. It refuses, naming the machine +
  diagnostic: (a) an IR that is not an `xstate_ir::Machine`, or fails
  `restingstate_core::validate_machine_json` (the restingstate fail-closed
  boundary — unknown initial/child/targets); (b) provenance machineId ≠
  the IR's own id (stale/tampered embed); (c) a machine id that is not a
  safe file stem; (d) duplicate application-wide machine ids or registry-
  const collisions; (e) a machine declared in a module named `machines`
  (the kernel's own directory); (f) **the enum correspondence — OURS**:
  every machine state must be a literal of the bound codelist enum (the
  bound enum comes from the DSL mirror `machine_json`'s `enumType`; the
  codelist resolves exact → suffix-stripped → suffixed; a design with no
  mirror skips the arm — never guessed).
- **Emitter** (`MachineKernelGenerator`, Global, `machine_kernel`; the
  `media_storage`/`functions_sql` precedent — registers unconditionally,
  presence-gated inside): one
  `{domain_types}/src/machines/{domain}/{machine_id}.ir.json` per machine
  (canonical bytes via `machines::canonical_ir_json`) +
  `src/machines/mod.rs` — a static registry (`include_str!` embeds, a
  `LazyLock<BTreeMap<&'static str, &'static str>>`, parse-once accessors
  `machine_ids`/`machine_json`/`machine`/`machine_provenance`/
  `validate_machine`) with provenance consts (`{NAME}_SOURCE_PATH`,
  `{NAME}_CONTENT_SHA256`) as the Stage 2/3 drift-detection seam.
  Placement is the domain-types crate (the mox_ops precedent:
  sea_orm-free, wasm32-safe, worker crates depend on it — one home serves
  both topologies). The scaffold declares `pub mod machines;` only when
  the graph carries machine IRs, and the domain-types Cargo.toml template
  gates the `restingstate-core` pin (git @ 3f57d52, `default-features = false`
  — tokio-free) the same way, so a machine-less crate is byte-identical.
  Stale kernel files (mod.rs + `*.ir.json` only) are swept on regen; a
  real domain directory named `machines` is refused before it could
  collide.
- **Determinism**: the emitted JSON is the canonical serialization —
  `machines::canonical_ir_json` (phero_ir's sorted-keys-recursive form).
  The artifact IR arrives canonical already, so embeds are byte-stable
  despite the IR's `HashMap`-borne `SetupConfig` maps. Stage 2 drift
  checks MUST project through this helper, never raw `serde_json`
  serialization.
- **Gates**: `cargo test -p codegraph --test machine_kernel_tests` (15,
  node-free: the xstate KATs — artifact IR → `restingstate_core::xstate_ir::
  Machine`, `validate_machine_json`, the persisted-snapshot round-trip;
  the refusal classes; the TS-authored front door over
  `tests/fixtures/machine_kernel/` (also compiled forever by
  `pherolang_fixture_sweep`); the emitter contract + canonical-bytes KAT;
  the scratch-crate `cargo check` compile pin native) + the standing
  byte-identity canaries (no machine ⇒ zero files) +
  `worker_wasm_compile_tests -- --ignored` (the domain-types plane stays
  wasm-clean).
- **Deferred (Stages 2–4)**: MachineRuntime (an interpreter surface over
  the registry), content_sha256 recomputation/verification (upstream
  `artifact check` owns the hash; codegraph only surfaces it), machine →
  workflow-plane consumption, IFML transition buttons reading the IR,
  hurl legs, doctor `--ddd-files` machine parity (the run path + the
  validation pass own the checks).

### The machine owns its status field (crewbase#134)

A `.ddd` machine's status field stays in the plain CRUD request DTOs: the
service-op transition arms patch it through the update command, so it
cannot simply leave the Update DTO. Before this, that let any caller with
create or update rights skip every transition, its `when` guard and its
capability (`POST` a Timecard straight into `Approved`). Two server-side
guards close it, both resolved by `ddd::machine_field::MachineField`
(the bound field, the initial state's wire value via
`boundary_map::machine_initial_wire`, and whether each request DTO
carries the field):

- **Create** (`ddd/command.tera` `create_single_in_tx`, before the
  transaction): the command accepts only the machine's declared initial
  state. An optional field left out is filled with it, and any other value
  is `{Domain}Error::Unprocessable` (422). The command is the write path
  the CRUD create, the bulk create and the create-shaped service ops
  share, so one guard covers all of them.
- **Update** (`api/handler/update.tera`, after request validation): when
  the PUT body names the field, the handler loads the record and refuses
  any value other than its current state with `AppError::validation`
  (422). Resending the current state (a form that posts the whole record)
  is accepted. Transition ops call the command directly, so the machine
  kernel still decides those moves.

A field the DTOs already exclude (a `domains.toml` workflow
`status_field`, or a configured immutable field on update) gets no guard:
there is nothing to write. The hurl contract pins both refusals
(`api/hurl_contract/machine.rs`): a create in a non-initial state and a
PUT moving the state, each `HTTP 422`, rendered before the DELETE. The
non-initial value is another member of the bound codelist (or, for a
string field, another state name). Fixtures that need a row in a later
state walk the machine through its transition ops, or seed it with SQL.
Gates: `cargo test -p codegraph-generate --lib machine_field` and
`cargo test -p codegraph --test hurl_contract_tests`.

### Machine read models exist only where they have a loader (issues #817 + #824)

The #817 read model (`api/machine_read.tera`, monolith-only) makes the
entity column + the kernel registry ONE projection both planes serve:
`GET …/machine` for machine-only entities, and the merged `/workflow`
payload's `machine` object for dual entities. PR #819 rendered it for
EVERY machine-bearing design and left two ordinary shapes uncompilable —
a consumer's workers workspace failed `cargo check` with `E0599` (a
design without a repository has no `find_by_id`) and `E0609` (a `…Code`
status field: the DTO strips the suffix, the read model named the model
spelling).

- **ONE loader rule** (`machines::machine_read_model_has_loader`): the
  read model reads the row the query handler's UNSCOPED `find_by_id`
  returns, which `ddd/query.tera` emits exactly for `has_read AND
  parent_ref is none`. `machine_read_model_surface_for_entity` = the
  kernel surface ∧ that loader; the op set comes from
  `ddd::query::effective_operations` (extracted from the query
  generator), the parent reference from
  `resolve_parent_fk_column_same_domain` — the facts cannot drift from
  the emitted handler. (`machine_read_model_surface_for_title` /
  `machine_read_model_titles` serve callers that know titles, not
  domains.)
- **Every consumer asks the one function**: the route module emission AND
  the `machine` context the `/workflow` merge uses (`workflow_action.rs`);
  the router (×2 — the API contract follows via
  `RouterEntity.has_machine`); OpenAPI (×2 — now the router's own
  expression, topology gate included: under workers the document no longer
  lists an unmounted `/machine` path); the IFML route generator; the IFML
  e2e spec/POM set.
- **Topology is not the loader's business**: `/machine` stays
  monolith-only (the #703 posture), but the module is emitted on BOTH
  topologies — `workflow_action/state.tera` merges the sibling derivation
  into `/workflow`, which workers serve; skipping it there would silently
  drop a dual entity's `machine` object.
- **The kernel is untouched** (registry embed, seed, guards). The
  withholding is VISIBLE: `ValidationPass::check_machine_read_model`
  (check `machine_read_model`, Warning) names the class and the reason,
  and decides through the SAME predicate the emitters withhold by.
- **The sweep (follow-up)**: a withheld read model is removed from an
  EXISTING tree before the filesystem-scanning mod pass —
  `output::sweep_unemitted_machine_modules` runs post-generation and
  deletes `src/api/{domain}/*_machine.rs` files this run did not emit,
  plan-gated on `workflow_action` (the `StaleSurfaceGates` contract). The
  pre-generation sweep keys per ENTITY and cannot see a per-generator
  artifact that stops being emitted, so without this the leftover was
  re-declared and compiled again (`E0599`) on the first regeneration after
  the fix — a consumer-only failure, because every upstream gate builds a
  fresh tree. Pinned on both topologies
  (`machine_read_shape_tests::stale_read_model_module_is_swept_on_regeneration`).
- **`…Code` status fields**: the accessor is the graph property's
  `rust_field_name` — the DTO emitter's own field name — with
  `strip_code_suffix_safe(to_snake_case(..))` as the fallback for graphs
  carrying no property.
- **Gates**: `cargo test -p codegraph --test machine_read_shape_tests` (6
  node-free pins over the real driver on
  `tests/fixtures/machine_read_shapes`, monolith + workers, plus the
  loader truth table and the Warning) + `service_ops_compile_gate::
  generated_app_with_machine_read_shapes_compiles` (the whole-app
  `cargo check`; on the pre-fix generator the emitted app fails with
  exactly `E0599 application_machine.rs:61` +
  `E0609 position_opening_machine.rs:66`) + `machine_read_model_tests`
  (10, unchanged) + the standing canaries.
- **The scoped loader (issue #827)**: a parent-scoped member whose route
  is NESTED under its parent (the workflow plane's
  `api::workflow_action::resolve_route_role` resolves `"child"` — the ONE
  role function the route shape and the loader decision share) now has a
  read model: `machine_read.tera` loads through
  `find_by_id_scoped(id, parent_id)` (also the ownership check — a member
  of another parent is a 404), the `/machine` handler binds the parent id
  it already extracts, and the `/workflow` merge passes it
  (`WorkflowActionContext.machine_scoped_load`).
  `machine_read_model_has_loader(has_read, has_parent_ref, nested_route)`
  = `has_read && (!has_parent_ref || nested_route)`;
  `machines::machine_read_model_loader` answers `Unscoped`/`Scoped`. A
  parent-scoped member on a FLAT route stays withheld with a Warning naming
  the fix (`role = "child"` + `parent`/`parent_ref`). Roots are
  byte-identical. Fixture: `InterviewType` (served, scoped) +
  `InterviewNoteType` (no `read`, withheld) in
  `tests/fixtures/machine_read_shapes`.
- **The query loaders follow the handlers, not `read` (issue #869, found
  by the #827 compile pin)**: the create and update re-reads, the child
  update/delete ownership checks and the guarded root delete all call the
  query handler's `find_by_id` / `find_by_id_scoped`, so the loaders are
  NOT a `read`-op surface. ONE derivation —
  `ddd::loaders::QueryLoaders::for_ops` (`find_by_id = create || update ||
  (!parent_ref && (read || delete))`, `find_by_id_scoped = parent_ref &&
  (read || update || delete)`; `repository_find_by_id` adds the FTS /
  embedding hydration) — feeds `query.tera` (`has_find_by_id` /
  `has_find_by_id_scoped`, incl. the hooks field), the repository trait
  (`repository.tera`), both impls (`EntityTree::query_loaders`), the
  scaffold's `QueryHandler::new` arity (`has_query_hooks`, now from the
  graph-resolved parent ref) and `child_parent_load`. A design that saves
  or deletes without `findById` used to emit handlers calling loaders that
  did not exist (E0599) and a trait-less scoped impl (E0407). The list
  handler likewise renders only with `list` (it sat under `has_list or
  is_auditable` while its filter allow-list sat under `has_list`). Every
  `read`-bearing tree is byte-identical (the wrapper tags keep their
  lines). Fixture: `InterviewNoteType` (`{ findAll; save; }` child) +
  `ReferralType` (`{ save; delete; }` root); pin
  `machine_read_shape_tests::query_loaders_exist_wherever_a_handler_calls_them`
  + the `generated_app_with_machine_read_shapes_compiles` compile gate.
  Recorded: `workflow_action/transition.tera` and `handler/mox.tera` call
  `find_by_id` with no op gate (both need `read` in practice).
- **Deferred**: mounting `/machine` under the workers topology (the UI
  emits the read-model contract while the route is monolith-only — the
  #703 posture, unchanged here).

## Include Path System (`?include=`)

Generated list/GET handlers support `?include=` eager loading. Paths are
resolved at generation time by
`crates/codegraph-generate/src/api/include_path.rs`: `allow_include`
entries in `domains.toml` are explicit paths; everything else comes from
auto-discovery (config children with `parent`/`parent_ref`, graph
entity-refs, parent candidates). Heaviest consumer: hr-specs (its
~4,000-test e2e suite is the acceptance gate for include changes).

**The read toggle (issue #792)**: auditable entities' GET/LIST/SEARCH
expose `?include_deleted=` (`ListParams`/`SearchParams`
`Option<bool>`, strict serde_qs parse — garbage 400s), forwarded into
the query plane's `include_deleted` slot where handlers used to
hardcode `false`; an under-privileged session answers 403 (see the
role gate in the DB-Level Authorization section), non-auditable
entities accept-and-ignore, and `?include=` hydration does NOT honor
the toggle (the #784 marker stays request-free).

**Soft delete (issue #784)**: includes exclude soft-deleted related rows for
auditable entities; soft-deleted sources still hydrate. One derivation —
`include_soft_delete_marker` over `EntityTree.is_auditable` — feeds both the
SeaORM include fetches and the cornucopia include SQL (both dot hops
included); arrays yield `Some(vec![])`, never `None`.

### Resolution gates (evaluation order)

- Junction arrays (array-of-entity-ref) are skipped — they materialize as
  junction tables with neither a source FK nor a target back-ref, so fetch
  helpers would reference nonexistent columns (the original #82 bug).
- **Config-declared children are authoritative**: when the target is
  `role = "child"` with `parent` + `parent_ref` matching the current
  source, the parent_ref column (e.g. `worker_type_id`) is the reverse FK
  and is exempt from the schema-property gate — the child's schema JSON
  carries no such property (#143).
- Force-VO, codelist, and non-entity targets are skipped.
- A path whose segments were all skipped emits nothing; requesting it at
  runtime is a 400 `Unknown include path` (the allow-list is exactly the
  resolved paths).

### Emitted code (repository_emitter + handler.tera)

- One single fetch (GET-by-id) + one batch fetch (list) per single-segment
  path; `emit_dot_fetch_method` (combined intermediate+leaf response) per
  dot path — the intermediate is addressed through the SOURCE's FK
  (source-by-PK → FK read → intermediate-by-FK, issue #789; the earlier
  `Id.eq(source_id)` addressing keyed the intermediate on the source's PK
  and answered empty on every dot include), pinned by the
  `dot_include_fetch_compiles` compile leg.
- LIST endpoints wire dot paths through `emit_dot_batch_fetch_method`
  (per-source-id loop over the dot fetch) and merge each leaf field into
  `included.<segments[0]>[<source_id]>` so sibling dot paths accumulate
  (#155). Before #155, dot paths validated but were never fetched.
- Target child tables hydrate when the include response type is
  entity-native (`{Target}Response`); scoped responses (e.g.
  `WorkerPersonLegalResponse` for `worker.person`) keep all-None children
  — tree struct names don't align with scoped prefixes (#161).
- Nested child response structs are imported from the target entity's
  dto_response module (`use crate::domain::{dom}::{tbl}::dto_response::
  {Struct}Response;`, #156–#160). Target trees are built before the import
  block so these names reach `resolve_imports`' siblings.

### Tests

- `include_junction_tests` — junction skip (explicit + auto), parent_ref
  gate, config-child fetchability.
- `template_harness::dot_include_list_handler_wires_batch_and_merge` and
  `template_harness::person_include_hydrates_target_child_tables`.

Regenerating a real consumer (hr-specs: `cargo build -p hr-graph
--release` then `hr-graph run ...`) is the compile gate for template
changes — include-template errors only surface when the generated app
builds.

## Cross-Domain Schema Deduplication

### Problem

When a JSON schema type exists in multiple domains via `allOf` extension
(e.g., `PositionType` in `common/` and `screening/`), the ingestion step
flattens allOf properties onto the extension schema. Both Schema nodes
then share copies of the same properties. The graph querier's
`get_properties(title)` returns properties from ALL Schema nodes with that
title, producing duplicates.

This causes:
- Duplicate FK constraints and COMMENT blocks in DDL migrations (3×+)
- Duplicate migration files (one per domain for the same entity)
- Missing child tables when the allOf chain involves entity-like VO types

### Fixed in commits `3305f8b` → `3e82ec6`

Three fixes work together:

1. **`querier/composition.rs`** — Call `root.dedup_fields()` on the composition tree
   root in `get_composition_tree()`. Removes duplicate columns and children
   at the source.

2. **`db/ddl/query/`** — ForeignKey and ColumnComment deduplication in
   `query_ddl_context()`. FKs deduped by `column_name`, comments by `column`.

3. **`ordering.rs`** — `seen_titles` HashSet in `compute_generation_order()`
   tracks entity titles across domains. A title assigned to a higher-priority
   domain is skipped in subsequent domains.

### `dedup_fields()` — Critical regression risk

**File**: `crates/codegraph-core/src/types/composition.rs`

The `dedup_fields()` method MUST use **independent HashSets** per category
(columns, jsonb_columns, children). A shared set would silently remove child
`CompositionNode`s when a column and child share the same `field_name`.

This happens with VO→entity allOf patterns (commit `33240aa`), where
`build_composition_node()` pushes both an FK column and a child node for
the same property. With a shared HashSet, the column (processed first)
blocks the child from being retained.

Fixed in commit `3e82ec6` (independent HashSets per category).

### Composition recursion query budget (issue #389)

`get_composition_tree` (grafeo `querier/composition.rs`) runs per-node graph
reads through `CompositionLoadout`, a per-tree memo so each distinct lookup
(schema, properties, codelist/composite/ref-target/array-item, consumed
fields, allOf edges) executes at most once per tree build — sibling VOs of
the same type and allOf revisits replay cached results. `dedup_fields` and
visited/depth semantics are untouched. The query-count pin test
(`query_count_tests` in composition.rs, AtomicU64 at the `query_gql`/
`query_gql_params` choke point) asserts 47 GQL executions on its
representative fixture (was 58 pre-memo) — if you change the recursion,
re-measure and update the pin; the count must only go down.

### Duplicate-FK class (`fk_deployment_job_id`) — root cause P2

The generation-time duplicate-constraint gate in `consistency.rs` refuses
to emit one FK name twice on the same `(schema, table)`. The observed
consumer shape is a MODEL COLLISION, not a DDL template bug: two titles in
one domain strip to the same module/table (`compute_generation_order`'s
module-collision warning), so both DDL contexts emit the table and its
FKs. `dedup_ddl_artifacts` already dedupes within one context by
`column_name` and comments by column; it cannot see across contexts, and
silently dropping one of two entities would hide a real modeling
conflict. The fix is the model rename the warning names (all but one
title); the gate is defense-in-depth and names both owners. Codelist/FK
application order is deterministic: codelists are sorted by name at the
migration-number allocation boundary and always use the `common` schema
(a non-`common` mox enum is resolved by title and emitted into `common`).

## Webhook tenancy and administration (issue #1076)

The webhook plane is tenant-scoped and admin-gated in both topologies.

- **Subscription lookup.** `migrations/0013_platform_webhook_tenancy_rls.sql`
  (`db/webhook_tenancy_migration.tera`, emitted with the platform schema;
  `db::platform_schema::WEBHOOK_TENANCY_MIGRATION`) replaces
  `platform.find_webhook_subscriptions` with `s.tenant_id = p_tenant_id AND
  e.tenant_id = p_tenant_id`. The function is `SECURITY DEFINER` and the
  table owner bypasses RLS, so before the fix one organization's event
  reached every organization's matching webhook. 0005 is an applied file, so
  the fix is its own file (first shipped as `0005_…`, a duplicate version
  Supabase refuses — renumbered to `0013` by issue #1080); the `_rls` suffix
  puts it in the ops harness's policy phase and its name sorts after the
  platform schema for the boot runner. EXECUTE is
  revoked from PUBLIC and granted to `app_user`.
- **Management API** (`webhook/api_endpoints.tera`, monolith;
  `webhook/api_endpoints_cornucopia.tera` + its `support.tera` fragment,
  workers). Every handler:
  1. calls `authorize(info, "read" | "write")`: a JWT role in the
     `authz::admin_roles` floor (the `[rbac] roles_hierarchy` down to `admin`,
     else the top role; the same floor as the #993 API-key routes), or an API
     key holding `*`, `platform.webhooks.*` or `platform.webhooks.<action>`;
  2. runs in one transaction carrying the organization AND the `app_user`
     role (`SET LOCAL ROLE` / `set_config('role', …)`), so RLS applies in
     legacy pool mode;
  3. names `tenant_id` in every statement. Unknown or foreign ids answer 404
     (update, delete, rotate, retry, subscription create/list/delete,
     deliveries). Deleting an endpoint or subscription removes its delivery
     log first (the FKs do not cascade; the delete used to fail). Database
     errors are logged, not echoed.
- **Workers parity.** The gateway forwards `/api/v1/webhooks/*` (the UI's
  path) to the first gateway-bound domain with `webhooks = true`
  (`scaffold::worker::webhook_host_binding`; `None` keeps the gateway
  byte-identical). Endpoint responses carry `last_delivery`. A failed POST is
  recorded with its backoff and acked; only an unprocessable job is retried,
  after 30 s (`retry_with_options`), so the queue no longer bypasses the
  backoff. The native HTTP client has a 30 s timeout and deliveries carry
  `traceparent`. The settings loaders use `project.api_version`.
- **Consumer migration.** Webhook administration now needs an admin role or
  a scoped key (wildcard keys keep working). Generated trees gain the new
  migration file.
- **Gates.** `cargo test -p codegraph --test webhook_tenancy_tests` (node-free
  template pins + the monolith API compile pin) and `-- --ignored` (the live
  leg on the Supabase image, ops-core shard: the lookup returns only the
  event tenant's endpoint; the API's delete statements as `app_user` cannot
  touch another tenant and clear a delivery log). The Workers webhook API,
  router, queue consumer and gateway forward compile in
  `worker_wasm_compile_tests` (its fixture sets `webhooks = true`).
- **Recorded, not fixed.** The fail-open RLS branch (`app.organization_id`
  unset ⇒ every row) stays while the dispatchers read without an
  organization; the subscription `filter` is not evaluated; the timestamp is
  unsigned; no SSRF guard or response-body cap; deliveries are not leased.

## Webhook console + contract (issue #1080)

- **Secret once.** `WebhookEndpointResponse.secret` is set only on the
  create response (both providers; `skip_serializing_if` omits it from every
  read). The settings form shows it in a copyable panel
  (`webhook-secret-value` / `-copy` / `-continue`) before navigating; a
  rotation shows the new one in the same in-page panel, never `alert()`.
- **Console.** The endpoint detail page (client and remote variants) has a
  subscribe form (domain required; entity and event type blank = null
  wildcard; `webhook-subscription-*` testids) and a Retry button on failed
  deliveries (`webhook-delivery-retry`). A delivery is Failed only once an
  attempt recorded a response (`response_status` or `response_body`);
  dispatched-but-unsent reads `Pending (attempt n)`.
- **Contract.** `hurl/06_webhooks.hurl` (`templates/hurl/webhooks.tera`,
  `hurl_contract::WEBHOOKS_FILE`) is emitted once per run, at the auth
  anchor, when the webhook API is mounted (`registry::webhook_api_mounted`:
  monolith with the webhook plane; workers with a `webhooks = true` domain):
  create 201 with the secret → read without it → list → update → rotate
  (a new secret) → subscribe 201 → list subscriptions and deliveries →
  unknown delivery retry 404 → unknown endpoint 404 → another org's key 404
  → a key without `platform.webhooks.*` 403 →
  delete subscription 204 → delete endpoint 204 → 404. Live delivery,
  signature verification and backoff stay the consumer e2e's job.

## Webhook drains bypass the Hyperdrive query cache (issue #1082)

Hyperdrive caches every read it does not recognise as a write (default
`max_age` 60 s), detects uncacheable functions by text matching, and never
invalidates on a write. On hosted Workers the drain's
`SELECT … FROM pgmq.read(..)` was served from cache: one event became many
delivery rows and POSTs, later events stayed hidden, and the consumer wrote
back a stale `attempt`. (`wrangler dev` has no cache, so it passed locally.)

- **Second binding.** A worker that drains webhooks or events
  (`WorkerDomain::needs_fresh_reads`) declares `<hyperdrive_binding>_NOCACHE`
  beside the cached binding in `wrangler.toml`, created with
  `wrangler hyperdrive create … --caching-disabled`.
  `AppState.fresh_client_source` holds it (`with_fresh_client_source`, set in
  `worker.tera`'s `app_state_from_env`; fallback `DATABASE_URL`, else the
  cached source with a `console_warn!`). Natively it is the same pool. The
  cached binding keeps serving the API.
- **Every statement in `webhook/dispatch_worker.tera`** (drain, consumer,
  dead-letter, archive, typed consumer dispatch) and in the Workers webhook
  admin API (`webhook/api_endpoints_cornucopia.tera`: the console's delivery
  log and endpoint reads) runs on the fresh source.
- **Lease.** A dispatched row's `next_retry_at` is
  `now() + DISPATCH_LEASE_SECS` (300 s; was 10 s, shorter than hosted Queues'
  enqueue-to-consumer latency). The re-dispatch (`ready_deliveries`) is one
  claiming `UPDATE … WHERE id IN (… FOR UPDATE OF r SKIP LOCKED) RETURNING`,
  so a row is dispatched once per lease and concurrent drains never share
  one. A failed attempt replaces the lease with its backoff. The consumer
  reads only an undelivered row (`delivered_at IS NULL`).
- **`X-Webhook-Id: <delivery id>`** on every POST, both topologies, stable
  across retries, so receivers can dedupe.
- **Deploy environments.** `[workers.environments.<env>]` takes
  `hyperdrive_nocache_id` / `hyperdrive_nocache_ids.<domain>`; a draining
  worker without one is refused by name.
- **Consumer migration.** Create the cache-disabled config and fill the
  generated `<binding>_NOCACHE` id (and the environment key).
- Gates: `cargo test -p codegraph --test webhook_hyperdrive_cache_tests`
  (node-free pins) and `-- --ignored` (live: the emitted SQL replayed
  through a stand-in that caches reads like Hyperdrive reproduces the
  duplicate rows and hidden events; routed as generated, three events give
  three rows and three POSTs), plus `worker_env_tests`.
- **Recorded, not fixed.** A queue send
  that fails after the insert still re-inserts on the next drain; the
  `.deploy` model does not name the second binding; no gate runs against a
  real hosted Hyperdrive.

## Auth checks bypass the Hyperdrive query cache (issue #1106)

The workers auth middleware ran `SELECT public.verify_api_key($1)`,
`SELECT public.resolve_jwt_context_for_org($1, $2)` and
`SELECT public.log_api_key_usage(..)` on the cached `HYPERDRIVE` binding:
a revoked key or a changed membership stayed valid for up to a minute, and
an identical repeat of the usage log was answered without running (one row
for many requests).

- **Cache-disabled source**: `WorkerDomain.fresh_auth` (true for every
  worker — the topology is cornucopia-only) joins `needs_fresh_reads()`, so
  every worker binds `{binding}_NOCACHE` and carries `fresh_client_source`;
  `worker_middleware.tera` runs all three calls on it. The gateway's platform
  surface reads `PLATFORM_DB_NOCACHE` (fallback `PLATFORM_DB` with a
  `console_warn!`; `gateway_app_state.tera::with_fresh_client_source`).
- **Usage log off the response path**: the middleware attaches a
  `PendingUsageLog` to the response (wasm32) and the worker and gateway
  fetch handlers write it in `ctx.wait_until`; natively it is
  `tokio::spawn`ed. A failure is logged, never surfaced.
- **Fast key check** (`migrations/0017_api_key_digest.sql`,
  `db/api_key_digest_migration.tera`, `crate::db::API_KEY_DIGEST_MIGRATION`,
  both scaffolds): `api_keys.key_digest` (SHA-256, unique partial index).
  `verify_api_key` looks the digest up first; a key without one (every key
  minted before, and each new key until its first use) is checked once with
  bcrypt and then gets its digest. Keys are 32 random bytes, so an unkeyed
  digest is safe. `verify_api_key_context` calls it, so every mode benefits.
- **Other `SELECT fn(..)` writes**: the gateway's `mint_api_key` /
  `revoke_api_key` run inside a transaction (never cached); the drains and
  write functions already ride the fresh source (#1082, #1091).
- **Deploy environments**: a deployed worker without
  `hyperdrive_nocache_id` (or `hyperdrive_nocache_ids.<domain>`) is refused
  by name; `hyperdrive_nocache_ids.gateway` sets the gateway's binding.
- **Consumer migration**: create a cache-disabled Hyperdrive config
  (`wrangler hyperdrive create <name> --caching-disabled`) for every worker
  and the gateway, fill the generated `_NOCACHE` ids, and add
  `hyperdrive_nocache_id` to each `[workers.environments.<env>]`.
- **Gates**: `cargo test -p codegraph --test auth_hyperdrive_cache_tests`
  (node-free: every auth statement on the fresh source, the stand-in caches
  all three, the hand-off, the digest-first lookup) and `-- --ignored` (live:
  the emitted statements through the caching stand-in reproduce one usage
  row for five requests and a revoked key that still verifies; uncached,
  five rows and the key refused), `auth_api_routes_tests ::
  workers_auth_reads_the_cache_disabled_source` (the generated tree),
  `codegraph-ops --test authz_contract -- --ignored
  api_key_digest_verification_in_db` (first use records the digest; the
  fast path refuses revoked, expired and wrong keys), the
  `api_key_digest_migration_matches_the_live_fixture` drift pin (re-bless
  `API_KEY_DIGEST_BLESS=1`), `worker_env_tests`, and the worker/gateway
  compile gates (native + wasm32). The caching stand-in is shared with the
  #1082 test (`test_framework/hyperdrive_cache.rs`).
- **Recorded**: a membership change is pinned by routing only (the live leg
  measures the API-key calls); the monolith awaits its usage log inline (it
  has no query cache).

## Migration versions are unique (issue #1080)

A migration's version is its numeric filename prefix, and Supabase refuses a
duplicate. Four collided: `0002`, `0004`, `0005`, `0007`. The later file of
each moved to the free `0011`–`0015` band: `0011_api_keys_admin`,
`0012_api_key_kinds`, `0013_platform_webhook_tenancy_rls`,
`0014_platform_grants`, `0015_workflow_machine_seed` (each depends only on
earlier files; all are idempotent, so Supabase re-applying one under its new
version is a no-op and the boot runner adopts the rename by base name and
checksum). `quality_gates::check_migration_versions` (run from
`pipeline.rs`, always on) hard-fails a run whose emitted `migrations/`
files share a version, naming both. Versions compare as written (`0010` and
`000010` are distinct, as they are to Supabase). A tree generated before the
renumbering keeps the old file; `output::sweep_renumbered_migrations`
removes it once the run emits its replacement (`RENUMBERED_MIGRATIONS`).

## Tenant indexes (issue #1166)

`rls.tera` filters every tenant table by `platform_organization_id`, so each
one needs an index that starts with that column. Without it, a read with no
other selective predicate scans every tenant's rows.

- `db/tenant_index.rs` emits one file per table,
  `migrations/7{12 digits}_tenant_index_{schema}_{table}.sql`, next to each
  `_rls.sql`: entity, child and junction tables. A table whose own index
  already starts with the column (the #821 business id index) gets none.
- The table and RLS files are applied files and must not change, so the index
  rides its own. Its bytes depend only on the table name, so its version never
  moves. Postgres only.
- `0021_webhook_delivery_tenant_index.sql` does the same for
  `platform.webhook_delivery`: `(tenant_id, endpoint_id, created_at DESC)`, the
  order the delivery log reads in.
- **Consumer migration**: `CREATE INDEX` blocks writes to a table while it
  builds. A project that added such indexes itself can drop its own.
- Gates: `child_tenant_contract_tests` (every org-isolated table is covered;
  `-- --ignored` checks the catalog) and the `db::ddl::tests` and
  `pipeline::migration_numbering_tests` KATs.

## Actor capabilities gate CRUD writes (issue #1080)

A class-bound actor capability (`capability ExecuteCheck on ComplianceCheck`)
now gates the entity's CRUD writes in the database, not only its service
ops. `db/capability_write_rls.rs` (`capability_write_rls`, a Global
generator that runs on every plan carrying `ddl`, presence-gated inside)
emits `migrations/020100_capability_write_rls.sql`:

- `public.capability_write_check(allowed, table, capabilities)` returns true
  or raises P0403 `CAPABILITY_FORBIDDEN` (→ HTTP 403 via the SQLSTATE
  classifier). The decision is its argument, so no OR short-circuit order
  is relied on.
- Per gated ENTITY table: RESTRICTIVE `capability_write_{insert,update,
  delete}` `TO app_user, api_key` (UPDATE covers soft delete; reads are not
  gated). A write passes when `app.role` holds ANY of the class's
  capabilities — resolved by the service-op `PolicySurface` (BaseJump role →
  actors via `[rbac.role_actors]`, `extends`, forbid wins, session kinds,
  `api_key_mode`), so CRUD and service ops agree. A grant `when` lowers onto
  the row through `db/expr_sql.rs`; one outside that subset is a warning and
  does NOT admit (fail closed). Bypass-mode API keys and role-less (system)
  sessions pass.
- Not write capabilities: `scope`d ones (#1049) and READ capabilities — a
  name starting with a `READ_VERBS` prefix (`ReadTicket`, `ViewPayslip`,
  `ListWorkers`, …). A class with only those is not gated.
- `PolicySurface`'s human arms now skip `forbid` entries (they were counted
  as held).
- hurl: under an agent arm that lacks the gate, the entity's contract pins
  the create 403 and keeps only the LIST (`hurl_contract::deny_writes`), and
  the auth suite anchors on an ungated entity when one exists.
- **Consumer migration (breaking):** an entity whose class carries a write
  capability is now writable only by its holders. Child VO tables ride the
  parent's write.
- Gates: `cargo test -p codegraph --test capability_write_gate_tests` + the
  `db::capability_write_rls` unit KATs.

## SeaORM JSONB INSERT Workaround

### Problem

`Statement::from_sql_and_values()` with parameterized binding silently drops
JSONB column values on INSERT. Returns `Ok(rows_affected=1)` but the row
either isn't persisted or has NULL/empty JSONB columns. UUID and TEXT
columns are unaffected.

### Workaround

Use `Statement::from_string()` with inline formatted SQL. The pattern:

```rust
let json_val = serde_json::to_string(&value)
    .unwrap_or_default()
    .replace('\'', "''");
let sql = format!(
    "INSERT INTO platform.webhook_endpoint (..., headers) VALUES (..., '{}'::jsonb, ...)",
    json_val
);
db.execute(Statement::from_string(DatabaseBackend::Postgres, sql)).await?;
```

### Affected templates

| Template | INSERTs needing workaround |
|----------|---------------------------|
| `templates/webhook/api_endpoints.tera` | `create_endpoint`, `create_subscription` |
| `templates/webhook/dispatch.tera` | Delivery creation (already has workaround) |

### Known issue

`issue-01.md` in the hr-specs repo documents this as a general sea_orm bug.
The workaround is SQL-injection-prone (string values must manually escape
single quotes). A proper fix would replace sea_orm's `DatabaseConnection`
with a direct `sqlx::PgPool` for dispatch workers.

## Webhook E2E Test Patterns

### Playwright selector best practices

Generated E2E tests use Playwright locators. Several patterns cause flaky
failures due to substring matching:

| Problem | Bad | Good |
|---------|-----|------|
| Text matches URLs and nav | `getByText('Webhooks')` | `getByRole('heading', { name: 'Webhooks' })` |
| Text matches description text | `click('text=Edit')` | `click('text="Edit"')` (exact match) |
| Multi-element strict mode | `getByText('Failed')` | `getByText('Failed').first()` |

`getByText()` and `text=` are **substring** matchers. They match nav links,
endpoint URLs containing the search string, and description text. Use
`getByRole()` for unique elements, exact text quotes for buttons, and
`.first()` for delivery logs that accumulate entries from parallel tests.

### Webhook delivery test flakiness

The "retries failed delivery" test was flaky for two reasons:

1. **Broad subscription** (`event_entity: null, event_type: null`) matched
   all timecard events from ALL parallel tests, accumulating 42+ delivery
   records. Fixed by narrowing to `event_entity: 'timecard', event_type: 'created'`.

2. **Multi-element strict mode** — 42 delivery log badges all matched
   `getByText('Failed')`. Fixed with `.first()`.

### Template files

| Template | Purpose |
|----------|---------|
| `templates/ui/test/webhooks_crud.test.tera` | CRUD E2E tests |
| `templates/ui/test/webhooks_delivery.test.tera` | Delivery E2E tests |
| `templates/ui/test/webhooks_advanced.test.tera` | Advanced E2E tests (not wired into generator) |
| `templates/ui/scaffold/settings_webhooks.tera` | SvelteKit list page |
| `templates/ui/scaffold/settings_webhook_detail.tera` | SvelteKit detail page |
| `templates/ui/scaffold/settings_webhook_form.tera` | SvelteKit create/edit form |

### Svelte page `data-testid` requirement

The webhook form template MUST include `data-testid="webhook-endpoint-submit-btn"`
on the submit button. Tests wait for hydration of this selector before
interacting with the form. If the attribute is missing (from an outdated
template), all form-submit tests fail with `waitForURL` timeouts.

## DDL Code Generation Architecture

### Composition tree flow

```
JSON Schema → Classifier → Graph Nodes → CompositionTree → DDL Context → Templates → SQL
```

Key files:

| File | Role |
|------|------|
| `crates/codegraph-classifier/src/classify.rs` | Classification: ValueObject vs StructuredWrapper vs Entity vs Codelist |
| `crates/codegraph-core/src/types/composition.rs` | `CompositionNode`, `CompositionTree`, `dedup_fields()` |
| `crates/codegraph-grafeo/src/querier/` | `build_composition_node()`, `get_composition_tree()`, `get_properties()` |
| `crates/codegraph-generate/src/db/ddl/query/` | `query_ddl_context()` (context.rs), `column_info_to_ddl()` (columns.rs), `composition_node_to_child_table()` (children.rs), keywords/artifacts/enrich splits, FK/Comment dedup |
| `crates/codegraph-generate/src/ordering.rs` | `compute_generation_order()`, domain-level entity dedup |
| `crates/codegraph-generate/templates/db/table.tera` | PostgreSQL DDL template with child table rendering |

### How structured fields become child tables

1. Classifier assigns `ValueObject` classification (or explicit `force_value_objects`)
2. `build_composition_node()` creates a `CompositionNode` child for the VO property
3. `composition_node_to_child_table()` converts child → `ChildTableDef`
   with table name `{parent_table}_{field_name}`
4. `flatten_child_tables()` recursively flattens tree, skipping duplicates by name
5. `table.tera` renders `{% for child in child_tables %}` creating separate DDL tables

### AllOf → VO→entity extender pattern

When a ValueObject type extends an entity via allOf (e.g., `RemoteWorkType` allOf
→ `RemoteWork` entity), `build_composition_node()` pushes BOTH an FK column
(`remote_work_id UUID`) AND a child CompositionNode. The entity generator
correctly produces both outputs. The DDL generator must also produce both
(FK column + child table). `dedup_fields()` with independent HashSets
preserves both.

### FK targets + ON DELETE (issues #322, #57)

- **FK target schema (#322)**: an FK names the schema its target table is
  EMITTED in, not the domain the target was declared in. `GeneratedTables`
  (`db/ddl/query/artifacts.rs`, built from `compute_generation_order`) carries
  the emitted `(schema, table)` universe plus each table's single emitted
  schema; `retain_generated_fks` (the ONE filter — `children.rs` calls it too)
  re-points an FK whose declared schema is not emitted when exactly one schema
  emits the table, and drops it otherwise (an ambiguous table name is never
  guessed). Pre-#322 a title re-claimed by another domain's explicit
  `entities` entry lost its FK silently. Codelist FKs stay `common`.
- **ON DELETE (#57)**: a scalar entity reference's action comes from ONE
  function, `codegraph_core::types::entity_ref_on_delete(required)` — required
  (`NOT NULL`) ⇒ `RESTRICT`, optional ⇒ `SET NULL` (Grafeo composition + the
  mock engine both read it). A parent delete with live required children is
  refused by the FK (`23503` → 422 since #828) instead of failing on the NOT
  NULL violation SET NULL caused. VO→entity synthetic FKs (always nullable),
  parent/junction CASCADE and hierarchy SET NULL are unchanged.
- **One representation per many-valued reference (issue #1046)**: `contains`
  and `refers` arrays share the `ItemsOf` edge, so the parent-candidate scan
  asks the composition tree's own rule
  (`querier/composition.rs::is_junction_array`). A `refers X[]` stored as a
  junction table is NO parent candidate: no `{parent}_id` column on `X`, no
  CASCADE, no graph-derived nesting. The injected column belongs to
  `contains X[]` over an entity (CASCADE) and to a configured child. A target
  that declares the back-reference column itself has no junction, and its FK
  follows `entity_ref_on_delete`. **Consumer migration**: `X` loses the
  injected (always NULL unless hand-written) column. The ops harness reports
  the drop as schema drift for a hand-written migration, and ownership that
  relied on it needs `contains`, a single `refers` on the child, or
  `role = "child"` + `parent`. Gate: `cargo test -p codegraph --test
  refers_array_representation_tests`.
- Gates: `cargo test -p codegraph --test ddl_fk_target_tests` + the in-crate
  `db::ddl::tests` remap KATs.

### Entity e2e fixture/route consistency (issues #324, #323)

- **#324 — the fixture body covers the create DTO**: every family's
  `testData()` is rendered from the ui field set, which can miss create-DTO
  members (a required `immutable_fields` entry is the in-repo reproduction —
  `dto_create.tera` keeps it, `create_fields` drops it). `ui/e2e_test/
  ux_guards.rs::fixture_supplement_for` runs the IFML see