# TDD evidence report: DD10 checked SQL repository queries (pherolang#505)

**Branch:** `claude/trusting-cray-qvqptw`. The pherolang half is on the same
branch name in yestechgroup/pherolang. The `phero-*` pin points at that
branch's head (`f6325e8`) and must be re-pinned to the merge commit.

**Issue:** yestechgroup/pherolang#505 asks for a SQL escape hatch for read
models that the DD9 `where`/`sort`/`page` subset cannot express, such as
history, cross-aggregate joins and aggregates. This branch makes that SQL
**checked**, not arbitrary text.

## The split

| Check | Where | Why there |
|---|---|---|
| One statement, PostgreSQL syntax | pherolang (E0421) | No schema needed |
| Read-only: no DML, data-modifying CTE, `SELECT … INTO`, row locks, or session/admin functions | pherolang (E0422) | No schema needed. These are the shapes that could get around RLS or tenant isolation |
| Each `:name` matches a declared parameter (E0423); unused parameters warn (E0424) | pherolang | No schema needed |
| Return type is a DTO (E0425); explicit projection, no `*` (E0426) | pherolang | No schema needed |
| Each projected column binds a DTO member, and every member is produced (E0427) | pherolang | Names only |
| Tables and columns exist; expressions type-check | **codegraph**: `repository_sql::check_against_schema` with polyglot `validate_with_schema` | Codegraph owns the class-to-table mapping. pherolang#506 moves it upstream |
| Each column's type can fill its member | **codegraph**: `analyze_query` type hints | Same |
| A NULL-able column is not bound to a required member | **codegraph**: `analyze_query` nullability | Same |
| The statement prepares against the real database | cornucopia `gen_live`, when the generated app is built | Final authority |

## Coverage

| Acceptance criterion | Where it is proven |
|---|---|
| A fitting read model generates a cornucopia query, an adapter and a trait method returning the DTO | `ddd_sql_query_tests::a_read_model_that_fits_the_schema_lowers_onto_cornucopia` |
| A misspelled column or table fails generation with a named refusal | `a_misspelled_column_is_refused_by_name` (E201, with line and column), `a_misspelled_table_is_refused_by_name` (E200) |
| A column type that cannot fill its member is refused | `a_column_type_that_cannot_fill_its_member_is_refused` (`TEXT` into `f64`) |
| A nullable column bound to a required member is refused | `a_nullable_column_into_a_required_member_is_refused` |
| A refused read model writes no tree | `a_refused_read_model_fails_the_run_before_any_tree_is_written` |
| SeaORM refuses by name | `the_sea_orm_provider_refuses_a_checked_sql_read_model` (seam and full run) |
| Placeholder scanning skips literals, quoted identifiers, comments, dollar-quoted bodies and `::` casts | `repository_sql::tests::scan_finds_placeholders_in_order_and_skips_literals`, `terminator_inside_a_literal_is_not_the_end` |
| The emitted statement is pinned byte for byte | `repository_sql::tests::renders_a_wrapped_typed_cornucopia_query` |
| Schema refusal shapes, without the pipeline | the remaining `repository_sql::tests` |

## Live verification (manual, at session close)

This used a throwaway local PostgreSQL 16. It is not a CI gate, because
there is no Postgres service in the node-free suite.

1. Generated the `tests/fixtures/ddd/sql` app with the cornucopia profile,
   then applied the table and FTS migrations.
2. **Schema drift.** `physical_schema` was diffed against
   `information_schema.columns`, comparing table, column and nullability.
   The result was **identical**. This took two fixes along the way:
   - child tables have an implicit `id`, parent FK, `created_at` and
     `updated_at` that `ChildTableDef.columns` does not list;
   - entity tables have an audit band and FTS column that are not in
     `DdlContext.columns`.
3. `PREPARE` on the emitted `history_for_employment` statement succeeded.
   Postgres inferred parameters `{uuid, date, date}`, in first-occurrence
   order `worker_id, period_end, period_start`, and results
   `{date, date, double precision}`. These are exactly the types the
   generated adapter binds and the row hints declare.
4. `EXECUTE` over seeded rows returned the overlapping terms in order. The
   NULL `effective_to` came back as NULL, which is the optional member.

## Known limits

- **Ordering.** The authored `ORDER BY` sits inside the wrapping subquery.
  PostgreSQL preserves it through a plain projection, and that was observed
  above, but the SQL standard does not promise it.
- **Unjudgeable columns.** A column whose type or nullability polyglot
  cannot infer (for example `max(…)` over a nullable column) gets no verdict
  here. cornucopia's live check decides it.
- **Member types.** Collection members, nested-DTO members and interface
  members are refused. One row fills scalar members only.
- **Studio.** The browser Studio does not run pherolang's SQL text analysis,
  to stay within ADR 0015's WASM budget. The CLI, the native LSP and
  codegraph all do.
