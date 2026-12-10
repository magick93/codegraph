# Codegraph Views and the module ABI (draft)

> **Status: draft**, accompanying
> [ADR 0001](../adr/0001-generator-modules-via-extism.md). The schemas fix
> the *shape* of the contract so that it can be reviewed. Field names may
> still change before `codegraph-module/1` is published.
>
> The `codegraph.types/1`, `codegraph.persistence/1` and `codegraph.ui/1`
> views are built by `codegraph_core::views` from the neutral core model
> (issue #1010, M4).
> `crates/codegraph-core/tests/view_schema_tests.rs` validates them against
> these schemas. A storage type the neutral model cannot express, such as a
> `classifier.toml` PostGIS composite column, appears as a dialect-tagged
> `{"kind": "native"}` type.

## Files

| File | What it is |
|---|---|
| [`types.v1.schema.json`](types.v1.schema.json) | `codegraph.types/1`: logical `TypeExpr`, neutral `Name`, stable `Id`, codelists. Every other view references it. |
| [`persistence.v1.schema.json`](persistence.v1.schema.json) | `codegraph.persistence/1`: tables, columns, keys, column roles, relations. |
| [`ui.v1.schema.json`](ui.v1.schema.json) | `codegraph.ui/1`: IFML containers, components, events, actions, flows, data bindings. |
| [`module-descriptor.schema.json`](module-descriptor.schema.json) | What a module's `describe` export returns. |
| [`generate-request.schema.json`](generate-request.schema.json) | What the host passes to `generate`. |
| [`generate-response.schema.json`](generate-response.schema.json) | What `generate` returns. |
| [`examples/`](examples/) | A worked MSSQL DDL module: descriptor, request, response. |

The `domain`, `api`, `events` and `workflow` views follow the same pattern.
They are drafted once the `types` and `persistence` cut has been reviewed.

## What a module author sees

A module asks only for the views it needs:

| Module | Views |
|---|---|
| MSSQL DDL | `codegraph.types`, `codegraph.persistence` |
| Flutter UI | `codegraph.types`, `codegraph.domain`, `codegraph.ui` |
| C# domain + EF Core | `codegraph.types`, `codegraph.domain`, `codegraph.persistence` |
| C# ASP.NET API | `codegraph.types`, `codegraph.domain`, `codegraph.api` |

Everything in a view is already resolved: names, keys, references,
codelists and data bindings. Nothing in a view is target-specific. The
module owns the mapping to its target.

## Worked example: one property, four targets

This shows ADR 0001 D5. The **same neutral input** is realised by the native
Postgres, Rust and SeaORM realisations, which reproduce today's stored
fields, and by an MSSQL module. Native and WASM targets use the same
mechanism.

Neutral input: the column `total` of `sales/Order`, from
[`examples/mssql-ddl.generate-request.json`](examples/mssql-ddl.generate-request.json).

```json
{
  "name": { "tokens": ["total"] },
  "type": { "kind": "decimal", "precision": 19, "scale": 4 },
  "nullable": false,
  "role": { "kind": "data" }
}
```

| Realisation | `map_type` | `name(Column)` / `name(Field)` | Today, this value is… |
|---|---|---|---|
| `PostgresRealization` (native) | `NUMERIC(19,4)` | `total` | stored as `pg_type` / `pg_column_type` and `pg_column_name` |
| `RustRealization` (native) | `rust_decimal::Decimal` | `total` | stored as `rust_type` / `rust_field_type` and `rust_field_name` |
| `SeaOrmRealization` (native) | `Decimal(Some((19, 4)))` | `total` | stored as `sea_orm_type` |
| `SqlServerRealization` (WASM module) | `DECIMAL(19, 4)` | `[Total]` | not possible today |

Today the precision and scale `(19, 4)` are not in the model at all: they
are the hard-coded Postgres default for the `decimal` primitive in
`crates/codegraph-type-contracts/src/type_expr.rs`. Under D5 they are
explicit in `TypeExpr`, so a model can say `decimal(10, 2)` and every target
honours it.

The same applies to names. `["created", "at"]` becomes:
- `created_at` for the Postgres column and the Rust field
- `CreatedAt` for a C# property or an MSSQL column
- `createdAt` for a Dart field

Each target applies its own identifier policy: Postgres truncates at 63
bytes (`truncate_pg_identifier`), Rust escapes keywords
(`escape_rust_keyword`), and MSSQL brackets identifiers.

## Worked example: an MSSQL module end to end

1. [`examples/mssql-ddl.descriptor.json`](examples/mssql-ddl.descriptor.json):
   the module provides target `db.mssql`. It consumes `types ^1` and
   `persistence ^1`, and writes only under `generated/db/mssql/`.
2. [`examples/mssql-ddl.generate-request.json`](examples/mssql-ddl.generate-request.json):
   the host projects the two views for the `sales` namespace and adds the
   module's config.
3. [`examples/mssql-ddl.generate-response.json`](examples/mssql-ddl.generate-response.json):
   one SQL file plus an info diagnostic. The host checks that
   `db/mssql/sales/001_order.sql` is inside the declared root, checks that
   no other module claims it, writes it with `write_output`, and records it
   in `.codegraph-manifest.json`.

Enabling the module in a project:

```toml
# codegraph.toml
[modules.mssql]
path   = "modules/mssql_ddl.wasm"
sha256 = "<sha256 of the wasm>"
config = { defaultSchema = "dbo" }
```

```toml
# profiles.toml
[profiles.enterprise.api]
generators = [
    "dto", "repository", "handler",   # native generators (snake_case names)
    "db.mssql",                       # module target (dotted name), replaces native "ddl"
]
```

## Validating the drafts

From the repository root:

```bash
python3 -m pip install --quiet jsonschema referencing
```

```bash
python3 docs/module-views/validate.py
```
