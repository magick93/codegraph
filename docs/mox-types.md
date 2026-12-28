# How `.mox` types become columns and fields

This page explains how codegraph turns the type of a `.mox` feature into a
Postgres column type and a Rust field type. It covers primitives, datatypes
(`type X wraps …`), and interfaces. Enums and class references are described
with the classifier.

The rules live in `crates/codegraph/src/ingest/mox_ingest/mod.rs`
(`primitive_scalar`, `DatatypeFacts`, `datatype_scalar`, `feature_property`).
They produce a target-neutral `ScalarType`, which
`crates/codegraph-type-contracts/src/type_expr.rs` lowers to Postgres
(`scalar_pg`) and Rust (`scalar_rust_str`).

## The short version

- **Target bindings are ignored.** `rust "chrono::NaiveDate"` inside a
  datatype block has no effect on codegraph output. pherolang keeps bindings in
  the IR as hints, and neither codegraph nor pherolang's own Rust backend
  generates from them.
- **The `format` hint decides first**, then the primitive the datatype
  `wraps`, and if neither applies the result is `TEXT` / `String` with a
  warning.
- **Vocabularies are stored like enums**: a seeded reference table and a
  foreign key to it.
- **Interface-typed features are dropped**: no column is generated, and a
  warning is printed.

## Primitives

| `.mox` primitive | Postgres | Rust |
|---|---|---|
| `String`, `char` | `TEXT` | `String` |
| `int` | `INTEGER` | `i32` |
| `long` | `BIGINT` | `i64` |
| `short`, `byte` | `SMALLINT` | `i16` |
| `float` | `REAL` | `f32` |
| `double` | `DOUBLE PRECISION` | `f64` |
| `boolean` | `BOOLEAN` | `bool` |
| `date` (lowercase, built-in) | `DATE` | `chrono::NaiveDate` |

## Datatypes

A datatype-typed feature is resolved in this order:

1. **A declared `format`** wins:

   | `format` | Postgres | Rust |
   |---|---|---|
   | `"uuid"` | `UUID` | `Uuid` |
   | `"date"` | `DATE` | `chrono::NaiveDate` |
   | `"date-time"` | `TIMESTAMPTZ` | `chrono::DateTime<chrono::Utc>` |
   | `"decimal"` | `NUMERIC(19,4)` | `rust_decimal::Decimal` |
   | `"json"` | `JSONB` | `serde_json::Value` |
   | `"email"`, `"uri"` | `TEXT` | `String` |
   | anything else | `TEXT` | `String`, with the warning *unknown format '…' — mapping to TEXT* |

2. **Otherwise, a primitive `wraps`** maps exactly like that primitive in the
   table above. `type AmountCents wraps int` gives an `INTEGER` column and an
   `i32` field.

3. **Otherwise** (`wraps opaque`, or a `wraps` that names something other
   than a pherolang primitive) the result is `TEXT` / `String`, with the warning
   *declares no format and wraps no known primitive — mapping to TEXT*.

The same mapping types `.evt` event payload fields, so a datatype cannot type a
column one way and an event field another.

**The identity override.** When a class has exactly one `id` feature, that
feature is forced to `UUID` / `Uuid`, whatever its declared type. A
composite key (several `id` features) keeps each part's declared mapping.

### Examples

```mox
package billing

type Date        wraps opaque { rust "chrono::NaiveDate" }  // TEXT / String (binding ignored)
type IssueDate   wraps String { format "date" }             // DATE / chrono::NaiveDate
type CreatedAt   wraps String { format "date-time" }        // TIMESTAMPTZ / DateTime<Utc>
type Amount      wraps String { format "decimal" }          // NUMERIC(19,4) / Decimal
type AmountCents wraps int                                  // INTEGER / i32

class Invoice {
    date      dueOn       // DATE / chrono::NaiveDate (built-in primitive)
    IssueDate issuedOn
    Amount    total
}
```

If you want a real date, write the built-in `date`, or a datatype with
`format "date"`. Don't rely on `wraps opaque { rust "…" }`.

### The shared standard library

`codegraph migrate` writes a `codegraph_stdlib` package
(`crates/codegraph/src/migrate/stdlib.mox`) that every migrated domain can
refer to by qualified name:

| Type | Declaration | Maps to |
|---|---|---|
| `codegraph_stdlib.Uuid` | `wraps String { format "uuid" }` | `UUID` / `Uuid` |
| `codegraph_stdlib.DateTime` | `wraps String { format "date-time" }` | `TIMESTAMPTZ` / `DateTime<Utc>` |
| `codegraph_stdlib.Date` | `wraps String { format "date" }` | `DATE` / `NaiveDate` |
| `codegraph_stdlib.Email` | `wraps String { format "email" }` | `TEXT` / `String` |
| `codegraph_stdlib.Uri` | `wraps String { format "uri" }` | `TEXT` / `String` |
| `codegraph_stdlib.Json` | `wraps String { format "json" }` | `JSONB` / `serde_json::Value` |
| `codegraph_stdlib.Decimal` | `wraps String { format "decimal" }` | `NUMERIC(19,4)` / `Decimal` |

### DDD signatures: the name-based shortcut

In `.ddd` service and repository signatures (`codegraph-generate/src/ddd/design.rs`,
`phero_type_to_rust`), a named type whose leaf name is `Uuid`, `DateTime`,
`Instant`, `Timestamp`, `Decimal` or `Date` maps to the matching Rust type
**by name**, whatever its declaration says. So in a signature, an opaque `Date`
becomes `NaiveDate` even though the same datatype is a `TEXT` column in the
entity. Prefer `format "date"` so both places agree.

## Vocabularies

```mox
vocabulary Country from "iso:3166" {
    version "2024-01-01"
    key code
    facet String name
}

class Firm {
    Country country
}
```

A vocabulary generates what an enum does: a `common.country` table seeded with
one row per snapshot entry, a `Country` Rust enum, and a
`REFERENCES common.country(code)` foreign key on `firm.country`. The entry key
is the stored code. The display name is the entry's `name` or `label` facet if
it has one, otherwise the key. Other facets stay in the graph and reach no
table.

- The entries come from the snapshot vendored beside the model
  (`vocab/iso-3166@2024-01-01.json`). A missing or empty snapshot is a compile
  error.
- Two keys that become the same Rust variant, such as `Pa` and `PA`, are
  refused on `run` and by `codegraph doctor`.

## Interfaces

```mox
interface Named { rust "std::fmt::Display" }
```

An interface compiles, and its bindings are kept in the IR, but codegraph
generates nothing from it: no trait, no `impl`, and a feature typed with an
interface gets no column (the warning is *targets interface '…' — no stored
column is produced*). A class that `extends` an interface is bridged as if
the interface weren't there: the ancestor walk follows class parents only.

## What would change this

Using `target_bindings["rust"]` as the field type would need three things
codegraph doesn't have yet: a way to declare the crate dependency in the
generated `Cargo.toml`, a SeaORM/Postgres column mapping for the foreign type,
and serde support for it. Until those are designed, `format` is the supported
way to choose a dedicated type.
