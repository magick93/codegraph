# ADR 0001: Generator modules run as sandboxed Extism plugins over target-neutral views

* Status: accepted
* Date: 2026-12-10
* Tracking: #1038 (epic)
* Related: [pherolang ADR 0017](https://github.com/yestechgroup/pherolang/blob/main/docs/adr/0017-generator-modules-are-package-resources.md)
  (generator modules as package resources), pherolang#338 (package and module
  management epic), [docs/systems-and-generators.md](../systems-and-generators.md),
  [docs/ifml-multi-output-codegen-plan.md](../ifml-multi-output-codegen-plan.md)
* Schemas: [docs/module-views/](../module-views/README.md)

## Context

Codegraph turns pherolang models into a Rust/Axum/SeaORM/SvelteKit stack
through about 90 generators. Every generator is compiled in:

- Identity is three closed enums: `EntityGeneratorKind`, `DomainGeneratorKind`
  and `GlobalGeneratorKind` in `crates/codegraph-generate/src/traits.rs`.
- Construction is a hard-coded registry:
  `crates/codegraph-generate/src/registry.rs`.
- Selection is `BuildPlan` (`crates/codegraph-generate/src/profile/plan.rs`),
  driven by `profiles.toml`.

Adding a target therefore means changing codegraph itself. The targets people
are asking for are not variations of the current stack: C#/.NET services,
Flutter and SwiftUI clients, Microsoft SQL Server DDL, and others. Each one
is a different *subset* of the model rendered for a different ecosystem. A
Flutter author cares about IFML views, flows and the domain types they bind
to. An MSSQL author cares about tables, columns and keys. Neither cares about
the rest.

The shape of the existing code is favourable:

- Generators are already pure functions returning `Vec<GeneratedFile>`.
- All disk I/O is centralised in `write_output`
  (`crates/codegraph-generate/src/output.rs`) and the manifest writer
  (`crates/codegraph-generate/src/manifest.rs`).

The model the generators read is the obstacle. There are three candidates
for a plugin input, and none of them fits as is:

1. **pherolang artifacts** (`phero-ir` JSON, `formatVersion`-gated) are
   *source* models. Table naming, schema classification, composition
   flattening, codelist resolution and IFML data-binding resolution all
   happen later, in codegraph ingest. A module given phero-ir would have to
   re-implement codegraph.
2. **GraphDocument** (`crates/codegraph-grafeo/src/artifact.rs`) is a
   canonical dump of labelled nodes and edges with flat property bags. It is
   untyped, it exposes codegraph's internal graph schema, and it has already
   reached format v28. Freezing it for third parties would freeze codegraph's
   internals.
3. **The core types** (`crates/codegraph-core/src/types/`) have the right
   *shape* but are not target-neutral. They carry the Rust/Postgres/SeaORM
   stack inside the model, and today Postgres is the root of the type system:
   - `ColumnType::from_pg` derives the Rust type *from* the Postgres type
     (`crates/codegraph-type-contracts/src/column_type.rs`,
     `PgType::canonical_rust_type`).
   - `TypeExpr::from_frozen` recovers the neutral type *from* the frozen Rust
     string (`crates/codegraph-type-contracts/src/type_expr.rs`).
   - The primitive table pairs every primitive with exactly one `PgType` and
     one `RustType`, and `decimal` is fixed at `Numeric(19, 4)`.

Target leakage in `codegraph-core` today:

| File | Target-specific fields |
|---|---|
| `types/schema.rs` | `pg_type`, `rust_type`, `sea_orm_type`, `rust_type_name`, `pg_table_name` |
| `types/property.rs` | `pg_column_name`, `pg_column_type`, `rust_field_name`, `rust_field_type`, `sea_orm_type` |
| `types/persistence.rs` | `rust_type_name`, `rust_type`, `pg_type`, `pg_cast` |
| `types/composite.rs` | `pg_type`, `rust_type`, `sea_orm_type`, `dto_rust_type`, `pg_column_name` |
| `types/codelist.rs` | `pg_table_name` |
| `types/composition.rs`, `types/events.rs` | `rust_type` |
| `types/field_def.rs` | `rust_field_name` |
| `types/ddd.rs` | `sql_json` |

These values are computed in ingest (`crates/codegraph/src/ingest/`) and
persisted as graph node properties. About 218 source files read them, 128 of
them in `codegraph-generate`. Naming has the same problem:
`codegraph-naming` mixes neutral casing (`to_snake_case`, `to_pascal_case`)
with Postgres policy (`truncate_pg_identifier`, `is_pg_reserved`,
`quote_pg_column`) and Rust policy (`escape_rust_keyword`).

## Decision

### D1 — Generator modules are Extism WASM plugins

A **generator module** is a WebAssembly plugin loaded with Extism. A module
can be written in any language with an Extism PDK (Rust, JavaScript, Go,
C#/.NET, Zig, AssemblyScript, C, Haskell). It is distributed as one `.wasm`
file plus a descriptor, and it is identified by a pherolang package PURL
(`pkg:phero/<namespace>/<name>@<version>`, pherolang ADR 0017).

Built-in generators stay native Rust. Modules are additive: they provide new
targets and do not replace existing ones.

### D2 — Modules consume Codegraph Views, not the graph and not phero-ir

The module contract is a new, deliberately small layer called **Codegraph
Views**: typed, target-neutral projections of the resolved model, one per
concern, each with a published JSON Schema and an independent semver.

| View | Content | Projected from |
|---|---|---|
| `codegraph.types/1` | Logical type vocabulary and codelists | `TypeExpr`, `types/codelist.rs` |
| `codegraph.domain/1` | Contexts, aggregates, entities, value objects, invariants, state machines | `types/ddd.rs`, `types/schema.rs`, `types/composition.rs` |
| `codegraph.persistence/1` | Logical tables, columns, keys, column roles, relations, child tables | `types/persistence.rs` |
| `codegraph.api/1` | Resources, operations, endpoints, errors, permissions | `types/api.rs`, `types/security.rs`, `types/authorization.rs` |
| `codegraph.ui/1` | IFML containers, components, flows, actions, parameters, bindings, charts | `types/ifml.rs`, `types/chart.rs` |
| `codegraph.events/1`, `codegraph.workflow/1` | Events, CMMN cases, DMN decisions (later) | `types/events.rs`, `types/case.rs`, `types/rule.rs` |

Rules:

1. **Resolved, not raw.** A view contains everything codegraph has worked
   out: names, keys, classification, flattened composition, resolved
   references and generation order. A module never re-derives codegraph
   semantics.
2. **Target-neutral.** A view contains no Rust, Postgres, SeaORM, TypeScript
   or Svelte spelling. Names are *name tokens* (`["order", "line"]`) with an
   optional pinned `physicalName`. Types are logical (`D5`). **Mapping to a
   target is the module's job.**
3. **Stable ids.** Every element has an `id` that is stable across runs and
   shared across views, so a UI binding can point at a domain entity and a
   persistence table can point at the entity it stores.
4. **Per-view versioning.** A view's major version changes only on a breaking
   change to that view. A module declares a semver range per view, and the
   host refuses a module whose ranges it cannot satisfy.
5. **Escape hatches are explicitly unstable.** `codegraph.graph/raw` (the
   GraphDocument) and `phero.ir.<surface>/<formatVersion>` (pass-through
   pherolang artifacts, e.g. for a DMN-to-C# rules engine) can be requested.
   They carry no compatibility promise, and the host prints a warning when a
   module uses them.

This matches how a module author thinks. The Flutter author asks for
`ui`, `domain` and `types`. The MSSQL author asks for `persistence` and
`types`. Neither needs to learn the rest of codegraph.

### D3 — The ABI is a pure function: views and config in, files and diagnostics out

A module exports two functions, plus one optional one. ABI id
`codegraph-module/1`. All payloads are UTF-8 JSON in v1.

| Export | Input | Output |
|---|---|---|
| `describe` | none | `ModuleDescriptor`: id, version, `abi`, the targets it provides (e.g. `ui.flutter`, `db.mssql`), the views it consumes with semver ranges, a JSON Schema for its config, and its declared output roots |
| `generate` | `GenerateRequest`: `views`, `config`, `project` (name, namespaces), `outputRoot` | `GenerateResponse`: `files[]` (`path`, `content`) and `diagnostics[]` (`severity`, `code`, `message`, `elementId`) |
| `validate` (optional) | `config` | `diagnostics[]` |

The schemas are in [docs/module-views/](../module-views/README.md).

Views are **pushed** into the module, not queried back through host
functions. `GraphQuerier` has about 60 async methods. Exposing that as an ABI
would freeze codegraph's query surface and make every call a cross-boundary
round trip. A module is called once per project and iterates the view
internally. If view size becomes a problem, the request can be sharded by
domain later without changing the function shape.

### D4 — Modules run with no ambient authority

The host builds the Extism `Manifest` as follows:

- `wasm[0]` is pinned by `hash` (the sha256 from configuration or
  `phero.lock`). A mismatch is a hard error.
- WASI is **disabled**, `allowed_hosts` is empty and `allowed_paths` is empty.
- `memory.max_pages`, `timeout_ms` and a fuel limit come from codegraph
  configuration, with conservative defaults.
- The only host function is Extism's logging.

Consequences of that sandbox:

- A module cannot read files, open sockets, read the clock or draw entropy,
  so its output is a function of its input. Output is cached under
  `(module digest, view digests, config digest)`.
- Running a module grants no capability that the person who added it to the
  project did not already see. This is what lets pherolang ADR 0017 keep
  pherolang#338's "no arbitrary code execution" principle.

The **host** applies an output policy to every returned file:

1. The path must be relative, normalised and inside one of the module's
   declared output roots under the project's `generated/` directory.
   Absolute paths, `..` components and paths outside a declared root are
   rejected.
2. Two modules, or a module and a native generator, may not claim the same
   path. That is a build error, not last-writer-wins.
3. Files are written by the existing `write_output`, and are recorded in
   `.codegraph-manifest.json` with the module PURL and digest, so the
   existing stale-file sweeps clean up after a module just as they do after
   a native generator.

### D5 — The core model becomes target-neutral; Rust, Postgres and SeaORM become realisations

Views must not merely *hide* target leakage. If the core stays
Postgres-rooted, every view is a second model that must be kept in sync by
hand. The core is therefore made neutral, and the native stack is re-expressed
as **target realisations**, through the same mechanism a WASM module uses.

1. **Logical types.** `TypeExpr` becomes the single type of every typed field.
   Its primitives gain the parameters that were hidden in Postgres defaults:
   - `decimal { precision, scale }` (today fixed at 19, 4)
   - `string { maxLength }`
   - `int { bits }`
   - `timestamp { withTimeZone }`
   - `range<T>` (replacing `is_range`)
   - `document` (replacing `is_jsonb`: "stored as a document", not "stored
     as JSONB")
2. **Name tokens.** Every named element carries neutral word tokens plus an
   optional `physicalName` override where a model pins a name. Casing,
   pluralisation, length limits, reserved words and quoting are target
   policy.
3. **A `TargetRealization` trait** in `codegraph-type-contracts` maps the
   neutral model to a target. Sketch:

   ```rust
   pub trait TargetRealization {
       /// Stable id, e.g. "postgres", "rust", "sea-orm", "mssql".
       fn id(&self) -> &'static str;
       fn map_type(&self, ty: &TypeExpr) -> Result<TargetType, TypeExprError>;
       fn name(&self, tokens: &NameTokens, kind: NameKind) -> String;
       fn identifier_policy(&self) -> IdentifierPolicy; // max length, reserved words, quoting
   }
   pub enum NameKind { Table, Column, Type, Field, Variant, Module, Route }
   ```

4. **Native realisations.** `PostgresRealization`, `RustRealization` and
   `SeaOrmRealization` take over the logic now spread across:
   - `PgType` and `RustType`
   - the primitive table and `lower_pg`/`lower_rust` in
     `codegraph-type-contracts`
   - the Postgres- and Rust-specific half of `codegraph-naming`
   - ingest

   Native generators ask the realisation for `rust_type` or `pg_type` at
   generation time instead of reading a stored field. `ColumnType` becomes
   the pair `(postgres.map_type(t), rust.map_type(t))`, not a Rust type
   derived from a Postgres type.
5. **WASM modules use the same pattern in their own code.** An MSSQL module
   is effectively a `SqlServerRealization` plus templates. The Rust SDK
   (`D7`) ships the trait and the neutral casing helpers.

### D6 — Host integration

A new crate, `codegraph-modules`, holds:

- **`GeneratorModule`**, a trait implemented both by `NativeModule` (an
  adapter over the existing generator traits, unchanged) and by
  `ExtismModule`.
- **`ViewProjector`**, which builds each view from `GraphQuerier`. After D5
  lands it serialises neutral core types directly.
- **The sandbox and output policy** from D4.

Targets are selected by name in the `generators` lists of `profiles.toml`,
as today:

- Native generator names stay `snake_case` (`ddl`, `sea_orm_entity`).
- Module targets are dotted (`db.mssql`, `ui.flutter`), so the two namespaces
  cannot collide. A dotted name resolves through the module registry, and an
  unknown dotted name is a build error naming the modules that are
  configured.
- Profile `features` stay native-only. A module receives its settings
  through its own `config` block, validated against its `configSchema`.

This follows the existing IFML framework selection
(`crates/codegraph-generate/src/ifml/profiles.rs`, `output_paths.rs`).

Module sources are configured independently of the pherolang package manager,
so codegraph is not blocked on pherolang#338:

```toml
# codegraph.toml
[modules.mssql]
path   = "modules/mssql_ddl.wasm"          # or url = "https://…"
sha256 = "9f2c…"
config = { schema = "dbo", collation = "Latin1_General_100_CI_AS_SC_UTF8" }

[modules.flutter]
package = "pkg:phero/nz.co.yestech/flutter-ui@0.3.0"   # once pherolang#338 lands
```

With `package =`, the path and digest come from `phero.lock`.

### D7 — Author experience

- **`codegraph-module-sdk`** (Rust) provides:
  - typed view structs generated from the view schemas
  - `#[describe]`/`#[generate]` macros over `extism-pdk`
  - the `TargetRealization` trait and neutral casing and pluralisation
    helpers (lifted from the `template_engine.rs` filters)
  - `minijinja` for template-based modules
- **Other languages** generate bindings from the published JSON Schemas.
- **`codegraph module test <module.wasm> --fixture <dir>`** runs a module
  against golden view fixtures exported from the artifact kit, and diffs
  the output.
- **`codegraph module views --export <dir>`** writes a project's views to
  disk, so an author can develop against real input.

## Migration

The core refactor (D5) is staged so that codegraph is green at every step and
generated output stays byte-identical until a target deliberately changes.

| Stage | Change | Gate |
|---|---|---|
| **M1 Additive neutral fields** | Add `logical_type` and `name` tokens beside every leaked field. Ingest fills both. | A parity test asserts `realisation(neutral) == legacy field` for every property in the artifact kit fixtures. |
| **M2 Realisations** | Build `PostgresRealization`, `RustRealization` and `SeaOrmRealization`. Move generators onto them area by area: db, api, ddd, ui, then the rest. | The regenerated `crates/review/` app and all goldens are byte-identical. |
| **M3 Removal** | Delete the legacy fields from `codegraph-core` types and from graph node properties. Bump GraphDocument (v30–v32 as landed). Update `docs/pherolang-upgrade.md` and the artifact-kit notes. | `grep` for `pg_type`, `rust_type` and the other leaked field names in `codegraph-core` returns nothing. |
| **M4 Views as serialisation** | Views serialise the neutral core types. There is no second model. | The view schemas validate against core-type serialisation in a test. |

### Implementation record (issue #1010)

The stages landed as one pull request each, every one byte-identical in
generated output with no snapshot, golden or canary re-blessed:

| Stage | What landed | GraphDocument |
|---|---|---|
| M1a–M1c | `TypeExpr` v2 (`ScalarType`, `Range`), `NameTokens`; ingest computes `logical_type` and name tokens first; both persisted | v29 (additive) |
| M2.0–M2.3 | `codegraph-targets` (`Postgres`, `Rust`, `SeaOrm` realisations, `property::realise`); leaked fields behind same-named accessors; ingest paths converged on the realisation; `stores_key` replaces the `_id` key-column inference | v30 |
| M3a–M3b | `PropertyNode` type and name spellings realised on demand; stored fields deleted | — |
| M3c–M3e | `SchemaNode` name realised (a declared table name is pinned); `SchemaNode` drops `pg_type` / `rust_type` / `sea_orm_type`; `CodeList` keeps only a declared table pin and drops the unused `check_expression`; evt payload datatypes store `logical_type` | v31, v32 |
| M4a | `PersistenceColumn` carries a neutral `PersistenceColumnType` instead of `rust_type` / `pg_type` / `pg_cast` / `is_jsonb` | — |
| M4b–M4c | `codegraph_core::views`: `codegraph.types/1`, `codegraph.persistence/1` and `codegraph.ui/1`, validated against `docs/module-views/*.schema.json` in `view_schema_tests` | — |

What deliberately stays target-bound:

- **`classifier.toml` composite columns and ranges** (`CompositeColumn`,
  `CompositeRange`) keep their configured Postgres / Rust / SeaORM
  spellings: they include PostGIS geometry and vectors the neutral model
  does not express. In views they appear as a dialect-tagged
  `{"kind": "native"}` type.
- **`DddRepositoryOperation.sql_json`** is the model's own checked
  PostgreSQL (pherolang ADR 0016): target-bound input, not leakage. A
  non-Postgres module reports it unsupported.
- **Query-time generator structs** (`FieldDefinition`, `ColumnInfo`) are
  Rust-target realisations built on demand inside `codegraph-generate`;
  they are not stored and not part of any view.
- Raw graph queries still match on the realised Postgres name columns
  where they filter by table or column; those properties stay written.

Module rollout runs alongside:

| Phase | Deliverable |
|---|---|
| **P1** | `codegraph-modules` crate, ABI v1, sandbox and output policy. `codegraph.ui/1` first: IFML types barely leak (only the opaque `inputs_json`/`outputs_json`, which become typed). |
| **P2** | A Flutter UI module built as an Extism plugin. It replaces the `crates/codegraph-generate/templates/ifml/flutter/` stubs and proves the UI cut. |
| **P3** | `codegraph.types/1` and `codegraph.persistence/1`, once M2 is done. An MSSQL DDL module proves the persistence cut and the realisation pattern. |
| **P4** | Package sources through pherolang#338 (`package = "pkg:phero/…"`). |

## Costs

- **D5 is a large refactor.** It touches about 218 files and the GraphDocument
  format. The additive M1 and the byte-identical gate in M2 keep each step
  reviewable, but it is the bulk of the work.
- **Views are a public contract.** Every field added is a field codegraph
  must keep. The view families start small and grow by additive minor
  versions.
- **Serialisation cost.** JSON in and out of WASM costs time proportional
  to view size. For current fixture sizes this is negligible next to
  rendering. MessagePack is the planned fallback if it is not.
- **Two kinds of generator coexist.** Native generators keep their
  `GraphQuerier` access. Moving a native generator onto views is optional.
- **Sandbox limits are policy.** A module that exceeds memory, time or fuel
  fails the build. The defaults must be generous enough for real models,
  and they need tuning with real modules.

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| Raw GraphDocument as the contract | Untyped, exposes internal graph schema, churns (v28). Freezing it would freeze codegraph's internals. Kept only as an unstable escape hatch. |
| phero-ir artifacts as the contract | Source models without codegraph's resolution. Every module would re-implement ingest and classification. Kept only as an unstable escape hatch. |
| Current `codegraph-core` types as is | Right shape, but Postgres-rooted and full of Rust/SeaORM fields (Context). This would publish the leakage as a contract. |
| Views projected over a still-leaky core (D2 without D5) | Hides the leakage at the boundary but leaves two models to maintain by hand. The native stack would remain privileged in a way modules can never match. |
| Host-function queries (`GraphQuerier` over the ABI) | A chatty, roughly 60-method surface to freeze. Each call crosses the sandbox. Harder to cache and to run in a browser. |
| Native dynamic libraries (`dlopen`) | No sandbox, an unstable Rust ABI, and one build per host platform. |
| A separate process per module | Needs filesystem and process permissions. Not portable to a browser host. Weaker isolation than WASM without WASI. |
| Template-only packs (Tera directories) | Fine for restyling, but a new language needs type mapping, naming policy and logic that templates cannot express. Template packs remain for shadowing native templates. |
| Wasmtime or the component model directly | Viable, but Extism gives manifest hashing, limits and PDKs in many languages today. The ABI is plain JSON functions, so moving to the component model later is a host change, not a module rewrite. |

## Consequences

- New targets (C#, Flutter, SwiftUI, MSSQL, …) can be built, versioned and
  shipped outside this repository.
- The native Rust/Postgres stack loses its privileged position in the model.
  It becomes three realisations, and the same mechanism serves third-party
  targets.
- `codegraph-type-contracts` becomes the home of the logical type system.
  Postgres-specific defaults (such as `decimal` being `Numeric(19, 4)`) become
  explicit realisation choices.
- `codegraph-naming` splits into neutral casing (shared with the SDK) and
  per-target identifier policy.
- GraphDocument moved through v29 (additive neutral fields) to v32 (legacy
  fields removed) as the stages landed. Downstream consumers of the raw
  graph must update, which is why it is not the module contract.
- Generation becomes cacheable per module, and runs that use modules are
  reproducible given `phero.lock` and the module digests.
- Because the sandbox has no WASI, the same modules can later run in the
  browser (Extism's JS host), for example in Phero Lang Studio.
