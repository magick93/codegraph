# Rosetta integration guide

Rosetta (the Rune DSL, `.rosetta` files) is a **primary model source** in
codegraph, alongside `.mox` and JSON Schema. This guide covers the
integration surface: CLI usage, what bridges into the graph, namespaces,
classification, code generation, and the supported/deferred construct
boundary. The full construct-by-construct disposition table lives in
[docs/rosetta-gap-analysis.md](rosetta-gap-analysis.md) (issue #254) —
linked, not duplicated, here.

## Overview

codegraph does not parse Rune DSL itself. The parse → lower → resolve
pipeline lives in pherolang (`phero_driver::rune::compile_rune` over
`phero-rune-model` + `phero-rune-resolve`; the yestechgroup/sigil crates are
retired), rev-pinned git dependencies consumed by `crates/codegraph` only —
`codegraph-generate` reads only the stored wire payloads, through
`phero-ir`, and `codegraph-core` depends on no Rune crate. The bridge
(`crates/codegraph/src/ingest/rosetta_ingest/`) resolves ALL user files
in ONE resolve call (builtins automatic), then walks the resolved
`SemanticElement`s into the same graph shapes the JSON Schema path
produces: `SchemaNode`, `PropertyNode`, `CodeList`, plus the Rosetta-specific
families (`ConditionNode`, `FunctionNode`, `RuleNode`, `RegulatoryNode`).

Provenance: every bridged node carries `custom_annotations["origin"] =
"rosetta"` — deliberately distinct from the mox bridge's `source` key, so
the classifier's priority-0 mox bypass never fires on rosetta schemas
(rosetta types stay auto-scored; see
[Classification](#classification-interplay)).

## Quickstart

```bash
# Scaffold a rosetta-first project (one model/<domain>.rosetta per domain)
codegraph init my-app --rosetta
cd my-app

just doctor            # config + sigil verification of the starters
just generate          # run --rosetta-files model/<d>.rosetta ... -> generated/
just classify          # entity/VO decisions for the rosetta model
```

What `init --rosetta` produces, versus the default mox-first scaffold:

| Aspect | `--rosetta` behavior |
|--------|----------------------|
| Model files | `model/<domain>.rosetta` starters (type + status enum), **sigil-verified (parse → lower → resolve) before anything is written** |
| `schemas/` + `classifier.toml` | Not scaffolded — JSON interop is optional |
| `domains.toml` | One entry per domain, no `entities` key (types are auto-scored) |
| `profiles.toml` | `rosetta_backend = true` |
| `codegraph-ops.toml` | `rosetta_files = ["model/<d>.rosetta", ...]` |
| `justfile` | `generate`/`classify`/`doctor` recipes pass `--rosetta-files model/<d>.rosetta` per domain |

Growing the project: `codegraph add domain <name>` auto-detects
rosetta-first projects (any `model/*.rosetta` present; `--rosetta` forces
it) and renders a `model/<name>.rosetta` starter namespaced
`{app_name}.{domain}`, sigil-verified before write.

Running an existing model without scaffolding:

```bash
cargo run -- run --rosetta-files model/store.rosetta \
  --config domains.toml --output generated
cargo run -- classify --rosetta-files model/store.rosetta --config domains.toml
```

`--rosetta-files` is repeatable. `--schemas` is optional when it is
provided (`--classifier` is only required when `--schemas` is present).
A broken model is a hard error: syntax or resolution failures abort the
run with sigil diagnostic codes/spans (`Error::RosettaModel`).

### Doctor

`codegraph doctor --rosetta-files <file>...` verifies each file through
the sigil pipeline and checks namespace/domain wiring:

| Check | Severity |
|-------|----------|
| File unreadable | **Hard failure** |
| Sigil diagnostic with severity Error (syntax/resolution) | **Hard failure** |
| File namespace whose last segment matches no `domains.toml` key | Warning (its schemas would be silently dropped from generation) |
| `import <ns>.*` resolving to neither a `--rosetta-files` entry nor a domains.toml key | Warning |
| Sigil rev pin missing from `Cargo.lock` | Warning |

Doctor prints `INFO rune — phero-rune-model rev <sha>` so verification
results are reproducible evidence (see [Rev-pinning](#rev-pinning)).

## Model-source semantics

The bridge maps sigil elements onto graph node families. Per-file facts
(domain assignment, namespaces) come from the `namespace` declaration at
the top of each file.

```rosetta
namespace rosetta.fixture.store
version "1.0.0"

import rosetta.fixture.partners.*

type PriorityOrderType extends OrderType:
	priorityLevel int (0..1)
	override label string (1..1)

enum Urgency extends OrderStatus:
	Rush

choice OrderKind:
	OrderType
	CustomerType

func OrderScore: <"...">
	[enrich]
	inputs:
		order OrderType (1..1)
	output:
		result number (1..1)
	alias base: order -> total
	set result:
		base + order -> total
	post-condition ResultPresent: <"the result is present">
		result exists

reporting rule HighValueTotal from OrderType: <"...">
	total > 100.0

eligibility rule EligibleOrder from OrderType: <"...">
	total > 0.0 and label exists

rule source StoreSource {
	OrderType:
		+ total [ruleReference HighValueTotal]
}
```

| Sigil element | Graph landing |
|---------------|---------------|
| `type` (Data) | `SchemaNode` + `PropertyNode`s |
| `extends` | Ingest-time attribute merge (ancestors first, each group name-sorted, first occurrence wins; `override` attributes REPLACE the inherited slot in place) + `ExtendsSchema` edges |
| attributes | `PropertyNode` with `ReferencesSchema`/`ItemsOf` edges; builtins (`int`, `number`, `string`, `date`, `dateTime`, `time`, `boolean`) map onto the JSON path's primitive mappings |
| `enum` (Enumeration) | `CodeList` + `EnumValue`s + the codelist `SchemaNode` the DDL/FK machinery keys on; `enum extends` merges the parent's values first |
| `choice` | Option titles as `(0..1)` attributes + a `rosetta_choice` annotation, plus ONE bridge-derived `kind: OneOf` condition node whose options are the referenced titles |
| conditions | `ConditionNode` (`kind: Condition`) carrying the wire `RuneExpr` payload, linked to its schema via `HasCondition` |
| `func` (Function) | `FunctionNode`: dispatch head (`(attr: Enum->VALUE)`), typed inputs/output, aliases, `set`/`add` operations, post-conditions, `[transform]` annotations; `extends` resolves within the run (`FunctionExtends` edge; a cycle is a hard error naming the cycle) |
| `rule` (reporting/eligibility) | `RuleNode` (`kind` from the `eligibility` flag, `input_type` from the `from TypeCall` clause, wire `RuneExpr` body); a resolvable input type becomes a `RuleAppliesTo` edge |
| `rule source` attributes carrying `[ruleReference R]` | Promoted to `RuleReference` edges (Schema → Rule) when R names a rule of this run; unresolvable references are documented skips, never silent drops |
| `report`/`body`/`corpus`/`segment`/`rule source` (class form)/rule `schema`/`metaType` | `RegulatoryNode` — ONE parameterized, kind-tagged family; associations become edges (`RegulatoryReference` for doc references and report regulatory refs, `HasRuleSource` for `with source S`, `CorpusInBody`, `DerivesFrom` for rule-source `extends`) |
| `[metadata]` / labels / `[docReference]` | `custom_annotations` payloads — schema-level on the `SchemaNode`, attribute-level under a property-keyed `rosetta_attribute_annotations` map on the owning SchemaNode |
| TypeAlias / BasicType / annotation declarations / library functions | Bridge-side lowering or counted as `needs_review` — named in the run stats, never silently dropped |

Every expression (conditions, function operations, rule bodies) is
persisted as the wire `phero_ir::rune::RuneExpr` (pherolang RN19 —
adjacently tagged `{"type": …, "value": …}`, camelCase; rendered by
`phero_rune_resolve::wire::expr`) — deterministic, serialization-stable,
write-once provenance; `[metadata]`/labels/`[docReference]`/rule-reference
payloads are the wire shapes of the compilation's `RuneModel` (graph format
25; the pre-ff6dd74 `Expr::to_json` shape is retired and a stale cache
re-ingests). The resolver resolves names but never types expressions; typing is the transpiler's burden at generation
time (see [Codegen surface](#codegen-surface)).

## Namespaces

Rosetta models are namespace-first-class sources (issues #267/#268):

- `namespace a.b` in a `.rosetta` file creates a `NamespaceNode`
  (provenance `source: "rosetta"`) with the dotted `NamespaceParent`
  chain, and every bridged schema in the file gets `SchemaNode.namespace`
  + an `InNamespace` edge.
- `import a.b.*` / `import a.b as x` become `NamespaceImports` edges
  (wildcard/alias payload recorded).
- Import-only targets — namespaces referenced by an import but declared
  by no provided file, such as the sigil builtins' `com.rosetta.model` —
  land as `discovered` namespace nodes so import edges resolve and
  validation sees them.

**Namespaces are NOT domains.** A file's domain comes from resolving its
namespace against `domains.toml`: an exact domain-key match wins, then
the last dotted segment. A namespace whose last segment matches nothing
generates nothing — doctor warns about exactly this.

### Assignment config

`domains.toml` can declare namespaces and optionally pin them to domains:

```toml
[namespaces."com.example.store"]
domain = "store"

[namespaces."com.example.shared"]   # declared, no domain pin
```

Both TOML spellings (quoted flat key and nested unquoted tables) normalize
to the same FQN; `domain` is reserved at every level; unknown scalar keys
and malformed FQNs are parse errors. Declared-but-undiscovered namespaces
are allowed — the declared set is only the validation baseline
(`namespace_import_undeclared`, `namespace_import_undeclared_dependency`,
`namespace_domain_conflict`, `namespace_domain_unknown`).

A declared `domain` also places the namespace's types (issue #281): the
bridge resolves a namespace's domain as its own `[namespaces."fqn"].domain`,
else the nearest declared ancestor's, else an exact domain key, else the
last segment. `[namespaces."cdm"] domain = "cdm"` therefore lands every
`cdm.*` namespace in one `cdm` domain, and their mutual imports need no
`depends_on`.

### The `namespace_layout` gate

`namespace_layout = true` under `[features]` in `profiles.toml` (default
OFF = flat, byte-identical output) moves namespace-carrying schemas under
namespace-derived module paths:

```
namespace cdm.base.datetime, entity module foo:

OFF:  src/entity/foo.rs              src/domain/foo/…
ON:   src/entity/cdm/base/datetime/foo.rs
      src/domain/cdm/base/datetime/foo/…
```

Only schemas that carry a namespace move; namespace-less schemas stay
flat. API URL segments stay title/`api_path_segment`-based — namespaces
are not URLs. When the graph has namespaces, generation order also ranks
titles imported-before-importer (an import cycle is a hard error), and
the title-claim key becomes `(namespace, title)` — the same title in two
namespaces generates as two types.

## Classification interplay

Rosetta types are **auto-scored** by the classifier, exactly like JSON
schemas — provenance is not authoritative. This is the deliberate
contrast with mox, where entity-vs-VO is author-declarative and bypasses
the scorer: rosetta bridged nodes carry `origin` (not mox's `source`
key), so the priority-0 mox bypass never fires.

Pinned behaviors (rosetta_classification_tests):

- Scoring parity: an equivalent model scores identically whether authored
  as `.rosetta` or JSON Schema.
- `force_entities` / `force_value_objects` / legacy `entities` lists in
  `domains.toml` are honored for rosetta titles (observable end-to-end:
  FK columns are only emitted to entity targets).
- Choices (all-`(0..1)` attributes) score as value objects.
- `SchemaClassificationData.source` stays unset for rosetta nodes —
  the `override:source=mox` report line never appears for them.

`classify --rosetta-files ...` shows the decisions; rosetta types appear
in the report normally (not as overrides).

## Codegen surface

`rosetta_backend = true` under `[features]` gates four Domain
generators. Each must ALSO be listed in an `[api]` generators list
(the scaffolded profiles set the flag but leave the generators opt-in):

| Generator | Emits |
|-----------|-------|
| `condition_validations` | `src/domain/<domain>/validations.rs` — one `validate_{entity}_items` per array-bounded entity, one `validate_{condition}` per transpilable `ConditionNode`, a `// TODO(#262)` marker per condition that cannot transpile yet (naming the unsupported kind), plus the bridge-derived one_of option sets |
| `functions` | `src/domain/<domain>/functions.rs` — one Rust free function per `FunctionNode`: `set` → assignment, `add` → `push`/`+=`, aliases → `let`-bindings (declaration order), dispatch heads → `match` over extending children, `[transform]` annotations as doc-comment metadata |
| `rules` | `src/domain/<domain>/rules.rs` — reporting rules as computed-field functions attached to their input entity; eligibility rules as boolean endpoint guards typed over the entity's real `{Entity}Response` record, whose doc comments name the `ApiOperation`s they gate. Handler-site insertion (issue #338) is DONE: the handler generator evaluates every resolved guard before the entity's create/read/update/delete operations (load-or-404 → evaluate → 403; an ineligible create is compensated with a delete) and `list`/`search` row-filtering stays a documented follow-up |
| `regulatory_reports` | `src/domain/<domain>/regulatory_reports.rs` — one module per corpus with an API endpoint stub and a rule-dispatch table seeded from the corpus' reports (rules bound via rule-source `RuleReference` edges), plus rule-source and `[transform]` hook stubs; deliberately inert (match arms return `None`) so it compiles standalone |

With all four enabled the generated crate still compiles: untranspilable
constructs degrade to `// TODO(#262)`/`TODO(#263)`/`TODO(#264)` marker
comments — the module is the record, never a guess.

`function_postconditions = true` (separate flag, default OFF) makes the
`functions` generator emit each post-condition as
`debug_assert!(<expr>, "P");`.

All of these are OFF ⇒ byte-identical output.

## Function bindings (issues #450 B0 + #337 B1)

Where a modeled `func` body lives and how it is invoked is an **author
decision**, configured in `domains.toml` under a top-level `[functions]`
table (no DSL annotation surface; function names are namespace-unique in
Rosetta, so the bare name is the key):

```toml
[functions."PlaceBid"]
implementation = "manual"   # dsl (default) | manual | sql | external
exposure = "http"           # internal (default) | http | event
```

- **`implementation`** — where the body lives:
  - `dsl` — transpile `set`/`add` ops into generated Rust (today's
    behavior).
  - `manual` — hand-owned; never transpiled, even when fully transpilable
    (kills the duplicate-impl trap of a later model edit).
  - `sql` — a Postgres function lowered from the modeled body, in
    `migrations/022000_functions.sql`. Not on SQLite, not on Workers.
  - `external` — a typed HTTP call to `{DOMAIN}_SERVICE_BASE_URL`, with a
    write-once client in `manual.rs`. Not on Workers.
- **`exposure`** — how it is invoked:
  - `internal` — library call only (today's behavior).
  - `http` — authenticated `POST /api/v1/{domain}/{snake_fn}` + OpenAPI
    (B1). Complete `dsl` functions dispatch into the generated body;
    partial ones (any `todo!`/`TODO(#263)` in the emitted body) answer
    **501** naming the function and the gap; `manual` ones dispatch
    through the `ManualImpls` provider registered by the write-once
    `functions/provide.rs` (`manual_impls()`).
  - `event` — runs when an event named after the function arrives. Skipped
    with a warning on Workers.

**On Workers (issue #1131)**: `dsl` and `manual` functions, internal or
HTTP-exposed, run in their domain's worker, and the gateway forwards to them.
`sql` and `external` ones are refused by name, at generation and by
`codegraph doctor`: a worker has neither the SeaORM connection nor the client
slots their generated code calls. Event-triggered functions are skipped with a
warning.

**Strict validation** (hard errors naming the offender): unknown function
name, unknown enum value, a binding the target cannot run, and —
for HTTP-exposed functions — input/output types that resolve to no
generated Rust type (value objects, unknown titles). Exposed signatures
resolve through the API plane: primitives stay builtin, codelists become
`crate::codelist::{Enum}`, entities become `{Title}Response` DTOs.

**Split layout**: a domain carrying a non-default binding emits
`functions/{mod,generated,manual}.rs` instead of the single
`functions.rs` — `generated.rs` carries the transpiled bodies,
`mod.rs` the `ManualImpls` trait (one method per manual function), and
`manual.rs` the write-once `DefaultManualImpls` stubs.

**Manual functions are async with data access (codegraph#671, breaking).**
Each method is `async fn f(&self, ctx: &FunctionContext, ..) ->
Result<T, String>`. `FunctionContext` carries the domain's persistence
handle: `client_source` (cornucopia, workers topology) or `db`
(SeaORM). A hand `manual.rs` written against the old sync signatures stops
compiling and needs `async`, the `ctx` parameter and a `Result` return.

**Scope your queries (codegraph#976).** The raw handle is *unscoped*: a
query through `ctx.db` / `ctx.client_source` runs as the pool's login role,
outside row-level security, and sees every organization's rows. The
generated call sites build the context from the authenticated request
(`FunctionContext::from_request` — `ctx.identity` carries the API key or
JWT session's `api_key_id`, `organization_id`, `user_id` and `role`), and
`ctx.scope(&tx)` installs the same RLS session on a transaction you opened
that the generated query plane installs. SeaORM layouts also get
`ctx.scoped()`, which opens and scopes the transaction in one call:

```rust
// SeaORM
let tx = ctx.scoped().await?;
let row = tx.query_one_raw(/* … */).await.map_err(|e| e.to_string())?;
tx.commit().await.map_err(|e| e.to_string())?;

// cornucopia (workers)
let mut client = ctx.client().await?;
let tx = client.transaction().await.map_err(|e| e.to_string())?;
ctx.scope(&tx).await?;
```

Read through a scoped transaction unless the function deliberately needs a
cross-tenant view. A context built with `from_state` carries no identity,
and `scope` refuses on it.

**Refusing a request (issue #1131).** `return Err(ctx.refuse(status, code,
message));` answers that 4xx in the app's error body. Any other error answers
500 and its text only reaches the log. See
[custom-endpoints.md](custom-endpoints.md#refusing-a-request).

**Feeding decisions.** When a `.ddd` op `invokes` a `.dmn` service, an
input that matches no record or body field binds to the manual function
of the same name. The function's own parameters bind by name from the
record and body, so a Rune signature such as
`func gross_earnings_12_months: inputs: worker_id string (1..1) as_of date
(1..1) output: amount number (1..1)` lets a hand-written SQL aggregate
feed history into a decision table. The handler awaits it before
`decisions::apply`; a failure answers 422 `DECISION_INPUT_FAILED` naming
the function. `crates/codegraph/tests/ddd_decisions_live_gate.rs` proves
this against Postgres.

An input can also read a checked SQL read model directly (codegraph#980):
when the entity's repository declares a same-named `sql "<path>"` operation
that returns one row of a one-member DTO, and each of its parameters names
a field of the entity, the handler runs that query inside the request's RLS
session and feeds the member's value to the decision. It wins over a manual
function of the same name. An op that only wants the answer — no `save` —
can be declared abstract and return a DTO:
`WorkerRating rate(Worker worker) invokes RateWorker;` becomes
`QUERY …/worker/{id}/actions/rate`, which evaluates over the loaded record
and writes nothing.
**manual.rs is write-once**: the generator emits it only when absent, so
hand edits survive regeneration; the trait is re-emitted every run, so a
model change that alters a signature fails to compile in the hand file
instead of drifting. *Versioning decision (issue #450 rider)*: manual.rs
lives under the gitignored `generated/` tree — consumers who want hand
implementations versioned add the documented unignore block to their root
`.gitignore` (new `codegraph init` scaffolds seed it; it also covers
`provide.rs` and `handwritten_routes.rs`, issue #1030);
a `#[path]` module outside `generated/` was rejected as fragile.

**Migration: `external` functions generated before issue #1134.** The first
`manual.rs` imported names that do not exist, and regeneration never
overwrites the file. Correct the import by hand, once per external function:

```rust
use super::{PlaceBidRequestRequest, PlaceBidResponseResponse}; // before
use super::{PlaceBidRequest, PlaceBidResponse};                // after
```

Two more edits apply to some files. Remove a `use crate::codelist::…` line
that the compiler reports as unused. For a function without an output, end the
method with `Ok({Fn}Response {})` instead of `Ok(())`. If the file holds no
code of your own yet, delete it and regenerate.

Absent `[functions]` table (or only all-default entries) ⇒ byte-identical
output: the single-file layout, no routes, no OpenAPI entries, no
AppState slots.

A non-default binding implies the `functions` generator (issue #1030):
the router, OpenAPI, AppState and CLI planes read the bindings directly,
so a plan that omitted it used to emit references to files it never
wrote. Endpoint recipes: [custom-endpoints.md](custom-endpoints.md).

Deferred: VO-typed signatures for exposed functions (VO projection), and
`sql`, `external` and event-triggered functions on Workers.
Handler-site eligibility-rule guards (B2 #338) have LANDED: the handler
plane gates create/read/update/delete behind the modeled rule booleans
(monolith topology, `rules` generator in the plan; list/search
row-filtering is the recorded follow-up).

## Mixed JSON + rosetta runs

`--rosetta-files` and `--schemas` can be combined; the driver
(`crates/codegraph/src/driver.rs`) orders ingestion:

```
Pass mox      mox files     (if provided)
Pass rosetta  rosetta files (if provided)
Pass schemas  JSON schemas  (skips every title already bridged)
```

Bridged titles from both mox and rosetta join the JSON pass's skip-set,
so a same-titled JSON schema never duplicates a bridged node — **mox
wins over rosetta; rosetta wins over JSON** (each by passing first).
With `--schemas` + `--rosetta-files` the run prints:
`INFO: .rosetta files are a primary model source; --schemas fills gaps
for types not authored in .rosetta`. `--schemas` alone remains a
deprecated primary source (deprecation WARN points at `codegraph
migrate`).

The `classify` command applies the same ordering, so the report shows
the same model the run sees.

## Supported and deferred constructs

Two documents define the boundary; neither is duplicated here:

- **[docs/rosetta-gap-analysis.md](rosetta-gap-analysis.md)** — the
  disposition table covering all 16 `SemanticElement` kinds, all 51
  `Expr` variants, and the annotation surface, each backed by a
  characterization probe; plus the defects ledger and upstream issue map
  (#254–#268).
- **The transpiler's documented unsupported list**
  (`crates/codegraph-generate/src/rosetta_expr.rs` module header) —
  currently: `Reduce`, `Sort`, `Min`/`Max` with a lambda, `ToEnum`, the
  date-time casts (`ToDate`/`ToDateTime`/`ToZonedDateTime`/`ToTime` —
  chrono is deliberately absent from codegraph-generate), `Switch` with
  `Reference` guards, and `As`/`AsKey`/`OneOf`/`Choice`/`Constructor`
  stubs; `OnlyExists` exclusivity is not enforced; parameterized
  then-functions are refused. Known emission caveats (verbatim number
  literals, `exists`/`absent` on required fields, `OnlyElement` →
  `.first()` uniqueness gap, scalar comparisons inside lambda bodies) are
  documented in the same header.

Known model-level gaps with a disposition: Rosetta attribute cardinality
`(min..max)` is not yet representable (`min_items`/`max_items` uplift);
property-level oneOf needs the variant representation decision (#261);
`as-key` is rejected by the sigil parser itself (upstream defect). See
the gap doc's defects ledger for the current status of each.

## Rev-pinning

The Rune toolchain is pinned with the other pherolang crates in
`[workspace.dependencies]` of the root `Cargo.toml`:

```toml
phero-rune-model = { git = "https://github.com/yestechgroup/pherolang.git", rev = "ff6dd74f..." }
phero-rune-resolve = { git = "https://github.com/yestechgroup/pherolang.git", rev = "ff6dd74f..." }
```

At build time, `crates/codegraph/build.rs` parses the pinned rev out of
`Cargo.lock` and embeds it, exposed by `codegraph::rev::rune_rev()`.
`doctor --rosetta-files` prints it (`INFO rune — phero-rune-model rev
<sha>`), so any parse/lower/resolve behavior is attributable to an exact
upstream revision; a binary built without the pin WARNs with a hint.

Upgrading: move the `phero-*` pin (see the AGENTS.md dependency policy —
the committed fixture lock moves with it), rebuild, and re-run
`cargo test -p codegraph --test pherolang_fixture_sweep` plus the
`rosetta_*` suites; `codegraph doctor --rosetta-files ...` reports the new
rev.

## Editor story

Language support for `.rosetta` lives upstream with sigil: the
**sigil-lsp** server and the **sigil VS Code extension**. They coexist
with codegraph cleanly because codegraph never parses `.rosetta` text —
it consumes resolved models through the bridge. There is no codegraph-side
tree-sitter grammar, no bundled LSP, and `codegraph lsp` accepts no
rosetta flags. This is the deliberate contrast with IFML and mox, where
codegraph maintains editor grammars (`crates/tree-sitter-ifml/`,
`crates/tree-sitter-mox/`) and serves diagnostics/completions itself.
