//! Shared runtime-capable stub for the generated `cornucopia-queries`
//! crate (test scaffold).
//!
//! The real `cornucopia-queries` is produced by the cornucopia CLI from
//! the emitted annotated SQL against a live migrated Postgres, which no
//! CI lane owes compile/runtime harnesses. The stub carries the
//! `client::GenericClient` trait with the exact signature set the
//! generated `db_client.rs` implements, and — unlike a compile-only fake
//! — its deadpool impls genuinely delegate to tokio-postgres, so queries
//! EXECUTE against a real database. Consumers:
//!
//! - `workers_gateway_compile_tests` (compile gate for the gateway crate)
//! - `hooks_cornucopia_runtime_tests` (the #509/#518 hook runtime pins)
//! - `worker_wasm_compile_tests` (the #550 worker-plane wasm32 gate — the
//!   only consumer that also compiles the query-module stubs)
//!
//! If `templates/scaffold/db_client.tera` changes its `GenericClient`
//! surface (or its use of the build-script-written `param_types` table,
//! issue #964), this stub must move with it — all consumers fail loudly if
//! the signature set drifts.

/// No-op build.rs for the stub crate (the real build.rs runs cornucopia
/// codegen).
pub const BUILD_RS: &str = "fn main() {}\n";

pub const CARGO_TOML: &str = r#"[package]
name = "cornucopia-queries"
version = "0.1.0"
edition = "2021"
publish = false

[features]
# The generated worker crates enable `deadpool` (native) / `wasm-async`
# (wasm) for their builds; the stub carries the features for resolution.
# `wasm-async` mirrors the real crate's feature (tokio-postgres js runtime +
# chrono wasmbind) so the wasm32 feature unification matches production.
deadpool = ["dep:deadpool-postgres"]
wasm-async = ["tokio-postgres/js", "chrono/wasmbind"]

[dependencies]
tokio-postgres = { version = "0.7.18", default-features = false, features = ["with-chrono-0_4", "with-uuid-1", "with-serde_json-1"] }
deadpool-postgres = { version = "0.14", optional = true }
# Row/param shapes name uuid + chrono types (the real crate generates them too).
uuid = { version = "1", features = ["serde"] }
chrono = { version = "0.4", features = ["serde"] }
"#;

pub const LIB_RS: &str = r#"//! Check-time stub (test scaffold): `client::GenericClient` with the exact
//! signature set the generated `db_client.rs` implements (cornucopia 1.1).

pub mod client {
    use std::future::Future;

    use tokio_postgres::types::{ToSql, Type};
    use tokio_postgres::{Error, Row, RowStream, Statement, ToStatement};

    pub trait GenericClient: Send + Sync {
        fn stmt_cache() -> bool
        where
            Self: Sized,
        {
            false
        }

        fn prepare(&self, query: &str)
        -> impl Future<Output = Result<Statement, Error>> + Send;

        fn execute<T>(
            &self,
            query: &T,
            params: &[&(dyn ToSql + Sync)],
        ) -> impl Future<Output = Result<u64, Error>> + Send
        where
            T: ?Sized + ToStatement + Sync + Send;

        fn execute_typed(
            &self,
            statement: &str,
            typed_params: &[(&(dyn ToSql + Sync), Type)],
        ) -> impl Future<Output = Result<u64, Error>> + Send;

        fn query_one<T>(
            &self,
            statement: &T,
            params: &[&(dyn ToSql + Sync)],
        ) -> impl Future<Output = Result<Row, Error>> + Send
        where
            T: ?Sized + ToStatement + Sync + Send;

        fn query_typed_one(
            &self,
            statement: &str,
            typed_params: &[(&(dyn ToSql + Sync), Type)],
        ) -> impl Future<Output = Result<Row, Error>> + Send;

        fn query_opt<T>(
            &self,
            statement: &T,
            params: &[&(dyn ToSql + Sync)],
        ) -> impl Future<Output = Result<Option<Row>, Error>> + Send
        where
            T: ?Sized + ToStatement + Sync + Send;

        fn query_typed_opt(
            &self,
            statement: &str,
            typed_params: &[(&(dyn ToSql + Sync), Type)],
        ) -> impl Future<Output = Result<Option<Row>, Error>> + Send;

        fn query<T>(
            &self,
            query: &T,
            params: &[&(dyn ToSql + Sync)],
        ) -> impl Future<Output = Result<Vec<Row>, Error>> + Send
        where
            T: ?Sized + ToStatement + Sync + Send;

        fn query_raw<T>(
            &self,
            statement: &T,
            params: &[&(dyn ToSql + Sync)],
        ) -> impl Future<Output = Result<RowStream, Error>> + Send
        where
            T: ?Sized + ToStatement + Sync + Send;

        fn query_typed_raw(
            &self,
            statement: &str,
            typed_params: &[(&(dyn ToSql + Sync), Type)],
        ) -> impl Future<Output = Result<RowStream, Error>> + Send;
    }

    // The real cornucopia provides GenericClient impls for the raw
    // tokio-postgres and deadpool clients and transactions; each forwards to
    // the tokio-postgres method of the same name. `$target` is the
    // tokio-postgres type the receiver derefs to.
    macro_rules! forward {
        ($ty:ty, $target:ty) => {
            impl GenericClient for $ty {
                async fn prepare(&self, query: &str) -> Result<Statement, Error> {
                    <$target>::prepare(self, query).await
                }

                async fn execute<T>(&self, query: &T, params: &[&(dyn ToSql + Sync)]) -> Result<u64, Error>
                where
                    T: ?Sized + ToStatement + Sync + Send,
                {
                    <$target>::execute(self, query, params).await
                }

                async fn execute_typed(
                    &self,
                    statement: &str,
                    typed_params: &[(&(dyn ToSql + Sync), Type)],
                ) -> Result<u64, Error> {
                    <$target>::execute_typed(self, statement, typed_params).await
                }

                async fn query_one<T>(&self, statement: &T, params: &[&(dyn ToSql + Sync)]) -> Result<Row, Error>
                where
                    T: ?Sized + ToStatement + Sync + Send,
                {
                    <$target>::query_one(self, statement, params).await
                }

                async fn query_typed_one(
                    &self,
                    statement: &str,
                    typed_params: &[(&(dyn ToSql + Sync), Type)],
                ) -> Result<Row, Error> {
                    <$target>::query_typed_one(self, statement, typed_params).await
                }

                async fn query_opt<T>(
                    &self,
                    statement: &T,
                    params: &[&(dyn ToSql + Sync)],
                ) -> Result<Option<Row>, Error>
                where
                    T: ?Sized + ToStatement + Sync + Send,
                {
                    <$target>::query_opt(self, statement, params).await
                }

                async fn query_typed_opt(
                    &self,
                    statement: &str,
                    typed_params: &[(&(dyn ToSql + Sync), Type)],
                ) -> Result<Option<Row>, Error> {
                    <$target>::query_typed_opt(self, statement, typed_params).await
                }

                async fn query<T>(&self, query: &T, params: &[&(dyn ToSql + Sync)]) -> Result<Vec<Row>, Error>
                where
                    T: ?Sized + ToStatement + Sync + Send,
                {
                    <$target>::query(self, query, params).await
                }

                async fn query_raw<T>(
                    &self,
                    statement: &T,
                    params: &[&(dyn ToSql + Sync)],
                ) -> Result<RowStream, Error>
                where
                    T: ?Sized + ToStatement + Sync + Send,
                {
                    <$target>::query_raw(self, statement, params.iter().copied()).await
                }

                async fn query_typed_raw(
                    &self,
                    statement: &str,
                    typed_params: &[(&(dyn ToSql + Sync), Type)],
                ) -> Result<RowStream, Error> {
                    <$target>::query_typed_raw(self, statement, typed_params.iter().cloned()).await
                }
            }
        };
    }

    forward!(tokio_postgres::Client, tokio_postgres::Client);
    forward!(tokio_postgres::Transaction<'_>, tokio_postgres::Transaction<'_>);
    #[cfg(all(not(target_arch = "wasm32"), feature = "deadpool"))]
    forward!(deadpool_postgres::Object, tokio_postgres::Client);
    #[cfg(all(not(target_arch = "wasm32"), feature = "deadpool"))]
    forward!(deadpool_postgres::Transaction<'_>, tokio_postgres::Transaction<'_>);
}

/// Stub of the parameter-type table the real crate's build script writes
/// (issue #964). It knows no statements, so every call with parameters takes
/// the generated client's named-prepare fallback.
pub mod param_types {
    pub fn param_types(_sql: &str) -> Option<&'static [tokio_postgres::types::Type]> {
        None
    }
}
"#;
