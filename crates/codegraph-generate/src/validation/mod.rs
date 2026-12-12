//! One constraint model for every layer that enforces a `.mox` constraint
//! (issues #1043, #1044): the request DTOs' garde rules, the table's CHECK
//! constraints, and the hurl contract's fixture values.
//!
//! - [`pattern`] translates an ECMA-flavoured `.mox` pattern into the Rust
//!   `regex` dialect garde runs and the PostgreSQL ARE dialect a CHECK runs.
//! - [`garde`] builds a request-DTO field's `#[garde(...)]` attribute.
//! - [`sample`] produces deterministic create/update values that satisfy a
//!   field's pattern, length, and numeric bounds (or its `.mox` examples).

pub mod garde;
pub mod pattern;
pub mod sample;
