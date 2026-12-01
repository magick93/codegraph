# TDD — restructure the SeaORM CRUD emitter without moving a byte (issue #763)

Status: **LANDED** on `refactor/763-crud-emitter`.

`crates/codegraph-generate/src/ddd/repository_emitter/crud.rs` emits the
SeaORM repository impl's create / read / update / delete. Issue #763 asks
for it to be restructured (deduplicate the two `find_by_id`s, consolidate
the column filter, stop deciding the request parameter's name by scanning
text, split the update body, centralize the value mapping, polish), plus
two owner comments: an enum/macro architecture, and a research question
about `prettyplease` + ast-grep.

It is a structure refactor under the repo's byte-identity rule. This
record is about how that was made provable, what each step did, and what
the research spike measured.

## 0. The problem with "just refactor it"

The repo's byte-identity oracles cannot see most of this file. Measured
over the committed review fixture (`crates/review/generated-candidate`,
the tree `review_fixture_drift_tests` pins):

| emitter branch                                   | fixture files that reach it |
| ------------------------------------------------ | -------------------------- |
| ActiveModel insert (`model.insert(tx)`)          | 21                         |
| raw-SQL insert (range columns)                   | **0**                      |
| `find_by_id_scoped`                              | **0**                      |
| `create_successor`                               | **0**                      |
| junction replace                                 | **0**                      |
| range `UPDATE` block                             | **0**                      |
| array structured wrapper                         | **0**                      |
| enum array (`map(\|x\| x.to_string())`)          | **0**                      |
| geometry cast (`ST_GeomFromGeoJSON`)             | **0**                      |

What pinned them elsewhere in the workspace, before this work:

- five of the nine — the raw-SQL insert, the junction replace, the range
  `UPDATE`, the enum array and the geometry cast — were referenced by no
  test at all (no `.rs` assertion, no `.snap` byte): nothing but their own
  source text;
- the other three had one narrow pin each: `find_by_id_scoped` as one
  single-entity snapshot (`repo_with_parent_ref.snap`) plus a `contains`
  check, `create_successor` as `contains` checks in three files, the array
  structured wrapper as one line inside one entity's snapshot.

A refactor verified only by the existing pins could corrupt any of the
five, or any shape of the other three beyond the one pinned, and stay
green until a consumer generated such an entity.

## 1. The order of work: freeze first

The first commit of the branch adds `crud_golden_tests` and the goldens
and touches no emitter:

- 22 synthetic `EntityTree`s, one per branch shape (flat, every scalar
  spelling, every `Vec<…>` element type, codelists, structured wrappers,
  skipped kinds, three parent-FK spellings, child/append-only, raw-SQL
  with every column shape riding along, array/optional/nested/skipped/
  back-ref children, junctions, an everything-at-once tree, keyword
  fields).
- Each runs the whole battery; the EXACT bytes are pinned per emitter
  function in `repository_emitter/goldens/*.txt` (4,376 lines), with a
  case marker per tree so a failure names the case and the first line
  that moved.
- A reach table (`MUST_REACH`) names 46 fragments only fixture-unreached
  branches write, so a deleted or hollowed-out case fails instead of
  silently shrinking what the goldens see.

Because commit 1 contains no emitter change, the goldens are by
construction a record of the pre-refactor behaviour. Every later commit
must leave `goldens/` untouched; the per-step gate below fails on any
change there.

**Reach, measured.** `cargo llvm-cov` over the matrix against the
ORIGINAL file: 636/638 lines (99.7%). The two misses were the `_item`
literals behind the child skip rules — unreachable by any input. (Branch
coverage needs nightly; the toolchain pin rules that out, so line coverage
is the measured statement.)

## 2. The steps

Each step is one commit; each kept the goldens, the #813 error-type pins,
clippy (`--all-targets -D warnings -D clippy::too_many_lines`) and
`cargo fmt --check` green.

1. **Predicates** — `ChildTableInfo::is_written` is the one child skip
   rule (create's inserts, update's replace loop, the #852 lock selection).
   `EntityTree::has_range_columns` replaces two identical computations.
   `CrudOp::columns` runs every operation through one `writes` predicate;
   `has_updatable_cols` derives from it instead of a hand copy. The
   unreachable `_item` binding is gone.
2. **Read + dispatch** — one `emit_find_by_id_fn(tree, scoped, code)`
   replaces the ~90%-identical pair. `CrudAction { Create,
   CreateSuccessor, Read { scoped }, Update, Delete }` behind
   `emit_crud_operations`, an exhaustive match; `EntityTree::crud_actions`
   is the one list of methods a tree implies.
3. **Request parameter** — `create_reads_cmd` / `update_reads_cmd` decide
   `cmd` vs `_cmd` from the emitters' own filters. The old text scan
   survives as a `debug_assert!` tripwire.
4. **Update body** — the ~300-line `emit_update_body` is a four-line order
   (column assignments, junction replaces, range `UPDATE`, child
   replaces); the #852 lock is a named stage; the array and optional child
   replace arms share one row emitter.
5. **Values** — `TreeColumn::dto_value_kind` is the one classification;
   `helpers::emit_raw_bind` is the one raw-SQL bind, now shared with
   `child.rs` (whose copy was a line-for-line duplicate the issue did not
   mention); the two `Display` snippets are named once.
6. **Polish** — one `emit_instrument` helper for the four copies of the
   `tracing::instrument` attribute in `crud.rs`; the `cmd` / `_cmd`
   identifiers are constants.

Result: `crud.rs` 946 → 879 lines while gaining doc comments; the longest
function is 98 lines (the merged read — it replaces two of 68 and 81); the
update body's largest stage is 79 lines. Emission sites (`wln!` + `w!`),
inventoried with ast-grep: 255 → 196 across `crud.rs` / `child.rs` /
`helpers.rs` (210 → 148 in `crud.rs`). Every removed site was a second
copy of one that remains — that is what the unchanged goldens prove.

## 3. The teeth (validated, not assumed)

- **The goldens bite in a branch the fixture cannot reach.** While writing
  step 4 the update's required structured-wrapper arm was transcribed with
  a `Some(..)` wrapper the original does not have. The `update` golden
  failed naming `case structured, golden line 185`. No fixture canary
  would have moved.
- **The tripwire bites.** With the children clause removed from
  `create_reads_cmd`, the `debug_assert!` fires:
  `the create body's use of the request disagrees with the predicate for
  common.child_optional`.
- **KATs** (in `repository_emitter/tests.rs`): the per-operation column
  filter, the deliberate difference between `has_range_columns` and
  `range_update_columns`, the three parent-FK rules, `is_written` and the
  #852 selection, `crud_actions`, the dispatcher's order and "exactly the
  requested methods", the request-identifier predicates over the tricky
  trees (media-only child, skipped-cast-only tree, range-only tree,
  junction-only tree), the value classification's precedence, and the raw
  bind's identity for request and child columns across 12 column shapes.
- **Matrix-wide invariant** (in `crud_golden_tests`): the parameter is
  `_cmd` exactly when nothing in the body reads the request, over all 22
  trees and both methods.

## 4. Byte identity

No canary, snapshot or fixture was re-blessed. `git diff master -- \
'*.sha256' '*.snap'` is empty for this branch and `goldens/` is unchanged
after commit 1. The one intended behaviour difference is pathological and
an improvement: a schema literally named `cmd` used to make the text scan
name an unread parameter `cmd` (an unused-variable warning in every
generated method); it is now `_cmd`, the correct name.

## 5. Research: `prettyplease` + ast-grep (measured)

The question (issue comment): *can we use `prettyplease` and have it
rapidly applied with the help of ast-grep?*

**Method.** An out-of-tree scratch crate (not committed, no dependency
added to the workspace): `syn::parse_file` + `prettyplease::unparse`
over the review fixture's 419 generated `.rs` files, with `similar` for
the line diff. Run twice — as an ordinary program, and with
`proc-macro2`'s `span-locations` feature on (the state a proc macro runs
in), because comment recovery is span-based in principle.

| measurement                          | ordinary program | + `span-locations` |
| ------------------------------------ | ---------------- | ------------------ |
| files parsed by `syn`                 | 419 / 419        | 419 / 419          |
| byte-identical after `unparse`       | 42 / 419         | 42 / 419           |
| input lines touched                  | 43.2 %           | 43.2 %             |
| lines in → out                       | 47,775 → 43,706  | same               |
| comment lines in → out               | **4,538 → 2,888**| **same**           |
| files that lost comments             | 190              | 190                |
| round-trip unstable files            | 0                | 0                  |
| format time                          | 38 ms / 1.56 MB  | 60 ms / 1.56 MB    |

**Findings.**

1. **It cannot ride a byte-identity change.** It is a formatter: 377 of
   419 files change, 43 % of lines. Its own docs say the same — it
   re-decides line breaks, is not configurable, and is not intended for
   hand-maintained source. Adopting it is a wholesale re-bless of every
   canary, the review fixture and every consumer's generated diff: an
   emitted-contract change and its own decision, not a refactor.
2. **It drops the comments this emitter writes.** `syn`'s AST carries
   `//!` and `///` (they are attributes) but no `//` comments, and
   `prettyplease` 0.3.0 does not recover the latter — with or without
   span locations, the function-body comment is gone. Verified on one
   file: `// Collect column headers from first object` — 1 occurrence in,
   0 out. The CRUD emitter's output is full of exactly that kind
   (`// Insert into common.task (direct columns)`, `// Range columns need
   explicit casts — build a single UPDATE`, `// Serialize single-valued
   child replaces on the parent row (issue #852).`, `// CASCADE handles
   child cleanup …`). An opt-in formatting feature would either lose them
   or need the emitters to stop writing them.
3. **Performance and stability are not the obstacle.** ~40 MB/s, and
   `unparse ∘ parse ∘ unparse` is a fixed point on every file.
4. **The useful half of the idea is the parser, not the printer.** All
   419 generated files parse with `syn::parse_file` today. A
   parse-validity gate over emitted Rust (a test, not a generator change;
   `syn` is already in the lockfile as a dev-only addition) would catch
   the "emitted text that is not Rust" class at zero byte cost.
5. **ast-grep** (0.51.3, installed here) parses Rust in this checkout
   and was used as the before/after inventory of emission sites for this
   refactor (§2). It is a good development-time structural tool —
   inventories, codemods of generator source, pattern rules over emitted
   code. It cannot make a formatter's output equal the current bytes;
   nothing can except not reformatting. It is not a runtime-dependency
   candidate.

**Verdict.** Not adopted. If the project ever wants rustfmt-clean
generated output, that is a separate epic: opt-in profile feature (default
off = byte-identical, the repo's flag discipline), a comment-retention
answer first, and a coordinated re-bless. The cheap, independent win is
the parse-validity gate.

## 6. Observed, pre-existing, deliberately unchanged

Recorded by the goldens and the KATs; each is a behaviour change and so
out of scope for this branch.

- **Geometry child columns bind differently on create and update.** The
  update's child replace builds placeholders without the geometry branch
  the create's child insert has: the same column is
  `ST_GeomFromGeoJSON($18)` on create and `$18::geometry` on update. A
  GeoJSON payload that inserts would then fail the update's cast.
- **The update writes parent-FK columns.** Only the create excludes them
  (`parent_id` is a parameter there); a child's update DTO can re-parent
  the row.
- **`emit_header`'s raw-SQL import decision counts a media-only child**
  (`has_meaningful_children` does not read `is_written`), so such an
  entity imports `Statement`/`DatabaseBackend` it does not use.
- **The create takes the raw-SQL path for a tree whose only cast columns
  are all skipped** (`has_range_columns` counts them; the INSERT then
  drops them) — a degenerate `(id)`-only INSERT. Kept, because changing
  it changes output; the two predicates' difference is pinned instead.
- Seven hand copies of the `tracing::instrument` attribute remain on the
  plane (`tree.rs`, `finders.rs` ×2, `query_search.rs` ×3, `lineage.rs`);
  the cornucopia adapter carries its own bind mapping. Both are the same
  consolidation one plane over.

## 7. Deliberately not done

- **`ColumnStrategy` enum** (owner comment): nothing consumes the
  `Insert`/`Update` distinction — each loop knows its own operation — so
  `CrudOp::columns` is the whole of it.
- **`macro_rules!` for the headers and the child replace** (owner
  comment): every input is a runtime string (a function name chosen by a
  flag), so a macro would only wrap a function and step worse in a
  debugger — the comment's own danger-zone criteria. Helper functions.
- **A single `emit_seaorm_value_expr(.., ValueContext)`** (issue body):
  the three sites render different shapes (`Set(..)`, `sea_orm::Value`
  binds, `if let Some(v)` assignments); that function would relocate the
  branches, not remove any. The classification and the bind are shared
  instead.
- **An `anyhow::Error` / domain-error generator flag** (issue body, task
  6): an emitted-contract change across the trait, both impls and every
  caller. #813 pinned `Box<dyn std::error::Error + Send + Sync>` with its
  own gates days before this work; the generated `errors.rs` already
  carries the `From` impls consumers need. Its own issue, if wanted.

## 8. Re-running it

```bash
# the goldens + KATs
cargo test -p codegraph-generate --lib -- ddd::repository_emitter
# the #813 pins that list crud.rs by path
cargo test -p codegraph-generate --lib -- ddd::repository_error_type_tests
# reach of the matrix (one-off; needs its own target dir)
cargo llvm-cov test -p codegraph-generate --lib --lcov \
  --output-path /tmp/cov.lcov -- crud_golden
# re-bless, ONLY for a deliberate output change, with an enumerated diff
CRUD_GOLDEN_BLESS=1 cargo test -p codegraph-generate --lib -- crud_golden
```
