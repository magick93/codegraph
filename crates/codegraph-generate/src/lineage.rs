//! Append-only lineage (issue #284 slice B part 2).
//!
//! An append-only (snapshot) entity never updates a row: a state change
//! inserts a SUCCESSOR row that points at the row it supersedes. Every
//! plane spells that pointer with the one column name below — the DDL
//! (`db/ddl`), the SeaORM entity (`db/entity`), the repository trait and
//! both repository impls (SeaORM + cornucopia). The column is synthetic:
//! it is not a graph property, so it never reaches the DTO plane (reads
//! leave it out of `{Entity}Response`; `create_successor` takes it as a
//! method parameter, not a request field).
//!
//! The ROOT scope of a lineage (`latest_for_root` / `as_of`) is the
//! entity's FIRST scalar entity-reference column (the parent FK of a child
//! entity excluded) — for CDM `TradeState` that is `trade_id`. v1 reads
//! "current" as latest-by-`created_at` within the root (identity breaks
//! ties), not as "the row nothing succeeds"; the novation 1→2 fan-out is
//! read with `successors_of`.

/// The synthetic self-referencing column every append-only table carries.
pub const PREDECESSOR_COLUMN: &str = "predecessor_id";
