//! Compile gate for the generated worker plane on `wasm32-unknown-unknown`
//! (issue #550) — the CI half of the "#536 class" contract.
//!
//! Twice now (issue #536's `!Send` dispatch leg, and the `worker_main`
//! module gap in the same round) a workers-topology consumer's wasm32
//! build failed while every native check passed: `cargo check` is
//! native-only and CI never built a worker wasm target, so the failures
//! only surfaced at `wrangler dev`'s `worker-build` on the consumer's
//! machine. This gate closes that window: it generates a workers-topology
//! fixture with extension points and compile-checks the emitted plane —
//! the domain worker crate (lib + bin) natively, then the worker lib AND
//! the gateway lib for `wasm32-unknown-unknown` with the exact feature
//! set `worker-build` uses (`--no-default-features --features
//! cloudflare-worker`).
//!
//! The generated `cornucopia-queries` crate is replaced by a check stub
//! (the shared `test_framework::cornucopia_queries_stub` plus query
//! modules for the fixture's one entity): its real build.rs runs
//! cornucopia codegen against a live migrated Postgres, which no CI lane
//! owes this test. The stub carries the `GenericClient` trait with the
//! exact signature set the generated `db_client.rs` implements, and
//! per-query stub functions matching the shapes the generated
//! `cornucopia_repository_impl.rs` calls. A tripwire parses the emitted
//! `queries/**/*.sql` `--!` names and pins the stub's function set to
//! them, so a fixture or emitter change fails loudly instead of checking
//! against a stale surface.
//!
//! Teeth (the issue's "wasm-broken mutation then rejected"): after the
//! green checks, the test surgically reverts the #537 `spawn_local` fix
//! in the emitted `integration_dispatch.rs` (the wasm fetch leg awaited
//! directly, poisoning `notify`'s `Send`) and asserts the wasm check
//! REJECTS the tree; then removes `mod integration_dispatch;` from the
//! emitted `main.rs` (the #537 module-gap class) and asserts the native
//! whole-package check REJECTS it; then re-introduces the #813 non-`Send`
//! repository error box and asserts the native check REJECTS it. All three
//! mutations are restored.
//!
//! Ignored by default: downloads crates.io deps and compiles the worker
//! workspace for two targets (~3–6 min cold, ~1–2 min warm). Wired into
//! the `test-ops-integration` CI lane (which installs the wasm32 target):
//!
//! ```bash
//! cargo test -p codegraph --test worker_wasm_compile_tests -- --ignored --nocapture
//! ```
//!
//! The fixture is a cornucopia project, and the `?include=` plane is DEFAULT
//! ON (issue #781 P1 landed), so the include plane — the include SQL,
//! the adapter fetch methods, the session-owning query wrappers and the
//! handler hydration call sites — compiles natively AND on wasm32. This is
//! the gate the design record delegates the wasm question to: the wrappers are
//! async and ride `GenericClient`/`Transaction`, and the worker `AppState`
//! owns the query slots, so a `!Send` or object-safety regression in the
//! include emission surfaces here rather than at a consumer's
//! `wrangler dev`.
//!
//! The root entity also carries a CONTAINED value-object collection
//! (issue #813: `PayRunType.annotations`, a class targeted only by
//! `contains`). That is the shape that makes a repository future `!Send`
//! when a non-`Send` value crosses an `.await`: `find_by_id` loads the row in
//! an `if let` scrutinee, so the load's `?` temporary lives to the end of the
//! statement and is held across the child read the success block awaits
//! (`list` and the design finders await it inside their row loops the same
//! way). PR #811 mapped the adapter's errors to a non-`Send`
//! `Box<dyn std::error::Error>` and this gate stayed green, because the
//! fixture's root entity had no contained child — only a scalar include and
//! a config back-ref child, neither of which is read inside the load block.
//! A consumer's ten-domain workers workspace failed `cargo check` with the
//! `#[async_trait]` `Send` bound (issue #813). The leg is now three-fold:
//! the emitted-shape pin
//! (`assert_contained_child_read_crosses_the_find_by_id_load`) so a fixture
//! edit cannot silently drop the shape, the compile phases, and mutation C
//! (the non-`Send` box re-introduced — the check must REJECT it).
//!
//! Known gaps (documented deferrals, not regressions this fixture
//! exercises): the events/webhook worker surfaces ride separate fixtures;
//! `api/media_route.tera`'s sea_orm usage is unguarded and only bites
//! worker models with media fields (the fixture has none — a template fix
//! would change emitted bytes and owes the byte-identity re-bless); the
//! worker bin is native-only by design (`worker-build` compiles the lib),
//! so the wasm check is `--lib` and the bin's module list is covered by
//! the native whole-package check instead.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use codegraph::generate::template_engine;
use codegraph::profile::BuildPlan;

#[path = "test_framework/mod.rs"]
mod test_framework;

use test_framework::{cornucopia_queries_stub, mounted_routes, openapi_client, openapi_rules};

/// The fixture's entity: one covered root entity with a required and a
/// nullable text column. Deliberately minimal — the gate targets the
/// worker plane's module surface (integration_dispatch, app_state, the
/// command modules), not the full query-family matrix.
const ENTITY_TITLE: &str = "PayRunType";
const DOMAIN: &str = "compensation";
const TABLE: &str = "pay_run";
/// The scalar `refers` target (issue #781 P1): a SAME-DOMAIN entity, because
/// the include resolver drops cross-domain paths under the workers topology.
/// `PayRunType.compensation` is the scalar include; `PayRunLineType.pay_run_id`
/// (config `parent_ref`) is the reverse-FK collection.
const SCALAR_TARGET_TITLE: &str = "CompensationType";
const SCALAR_TARGET_TABLE: &str = "compensation";
/// Issue #813: the contained value-object collection on the root entity.
/// `AnnotationType` is a class targeted ONLY by `contains` — no table and no
/// entity module of its own; it projects onto the child table
/// `pay_run_annotations`, which `find_by_id` reads inside its load block
/// (see the module doc).
const CONTAINED_VO_TITLE: &str = "AnnotationType";
/// The collection's feature name on `PayRunType` (the child table is
/// `{TABLE}_{CONTAINED_CHILD_FIELD}`).
const CONTAINED_CHILD_FIELD: &str = "annotations";
/// Every fixture table whose emitted SQL feeds the stub tripwire. The
/// contained child's queries are written into its PARENT's SQL file (there is
/// no `pay_run_annotations.sql`), so the child table is not listed here.
const FIXTURE_TABLES: &[&str] = &[TABLE, "pay_run_line", SCALAR_TARGET_TABLE];
const APP_NAME: &str = "compilecheck";
const WORKER_CRATE: &str = "compilecheck-compensation";
const GATEWAY_CRATE: &str = "compilecheck-gateway";
const OPENAPI_CRATE: &str = "compilecheck-openapi";

/// Stub surface for the fixture's query module (appended to the shared
/// stub's `lib.rs` as `pub mod queries;`). Shapes mirror cornucopia's
/// generated per-query modules: a `Stmt` holder + constructor, a sync
/// `bind` returning a row-query builder (`one`/`all`/`opt`) for queries
/// with a return annotation, and an async `bind` returning rows-affected
/// for exec queries. Bind arity/order/optionality match the shapes the
/// generated `cornucopia_repository_impl.rs` calls (which follow the
/// emitted SQL's first-occurrence order, not the header order — e.g.
/// `update` binds the SET params before the trailing `&id`). Bodies never
/// execute — the gate is compile-only.
const QUERIES_RS: &str = r#"//! Check-time stub (test scaffold): the fixture's query modules.
//! (This file IS the crate's `queries` module.)

pub mod compensation {
    pub mod pay_run {
        use crate::client::GenericClient;
        use std::marker::PhantomData;

        type Error = tokio_postgres::Error;

        /// Row shape: field-for-field what the generated
        /// `cornucopia_repository_impl.rs` reads off `.opt()`/`.all()`
        /// rows — the direct-copy fields must equal the DTO field types.
        #[derive(Debug)]
        pub struct GetPayRun {
            pub id: uuid::Uuid,
            pub name: String,
            pub notes: Option<String>,
            /// Issue #781 P1: the scalar include FK (nullable `refers`).
            pub compensation_id: Option<uuid::Uuid>,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub type ListPayRun = GetPayRun;

        // --! create_pay_run (name, notes?, compensation_id?) : (id)
        pub struct CreatePayRunStmt;

        pub fn create_pay_run() -> CreatePayRunStmt {
            CreatePayRunStmt
        }

        pub struct CreatePayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a (), &'s ())>,
        }

        impl CreatePayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _name: &'a String,
                _notes: &'a Option<String>,
                _compensation_id: &'a Option<String>,
            ) -> CreatePayRunQuery<'c, 'a, 's, C> {
                CreatePayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> CreatePayRunQuery<'c, 'a, 's, C> {
            pub async fn one(&self) -> Result<uuid::Uuid, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! get_pay_run (id) : (id, name, notes?, created_at, updated_at)
        pub struct GetPayRunStmt;

        pub fn get_pay_run() -> GetPayRunStmt {
            GetPayRunStmt
        }

        pub fn get_pay_run_including_deleted() -> GetPayRunStmt {
            GetPayRunStmt
        }

        pub struct GetPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a uuid::Uuid, &'s ())>,
        }

        impl GetPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
            ) -> GetPayRunQuery<'c, 'a, 's, C> {
                GetPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> GetPayRunQuery<'c, 'a, 's, C> {
            pub async fn opt(&self) -> Result<Option<GetPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! list_pay_run (f_compensation_id?, offset, page_size) : (id, name, notes?, ...)
        // Issue #999: the list filters run in SQL as nullable params, bound
        // in first-occurrence order ahead of `page_size` / `offset`.
        pub struct ListPayRunStmt;

        pub fn list_pay_run() -> ListPayRunStmt {
            ListPayRunStmt
        }

        pub fn list_pay_run_including_deleted() -> ListPayRunStmt {
            ListPayRunStmt
        }

        pub struct ListPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a i64, &'s ())>,
        }

        impl ListPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _f_compensation_id: &'a Option<String>,
                _page_size: &'a i64,
                _offset: &'a i64,
            ) -> ListPayRunQuery<'c, 'a, 's, C> {
                ListPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> ListPayRunQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<ListPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! recent_by_name_pay_run (target_name, page_size, offset) : (id, name, notes?, created_at, updated_at)
        pub struct RecentByNamePayRunStmt;

        pub fn recent_by_name_pay_run() -> RecentByNamePayRunStmt {
            RecentByNamePayRunStmt
        }

        pub struct RecentByNamePayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a String, &'s ())>,
        }

        impl RecentByNamePayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _target_name: &'a String,
                _page_size: &'a i64,
                _offset: &'a i64,
            ) -> RecentByNamePayRunQuery<'c, 'a, 's, C> {
                RecentByNamePayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> RecentByNamePayRunQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<GetPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! labels_for_pay_run (prefix) : (label)
        // Issue #977: the DD10 checked-SQL read model the `labels` service op
        // delegates to. A one-column statement returns the bare scalar (real
        // cornucopia's single-column rule, issue #984), so `all()` yields
        // `Vec<String>` and the adapter builds `label: row`.
        pub struct LabelsForPayRunStmt;

        pub fn labels_for_pay_run() -> LabelsForPayRunStmt {
            LabelsForPayRunStmt
        }

        pub struct LabelsForPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a String, &'s ())>,
        }

        impl LabelsForPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _prefix: &'a String,
            ) -> LabelsForPayRunQuery<'c, 'a, 's, C> {
                LabelsForPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> LabelsForPayRunQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<String>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! peers_for_pay_run (name) : (peers)
        // Issue #1091 Phase 3: the single-row checked-SQL read model the
        // `grade` decision op reads; one column, so the row is the scalar.
        pub struct PeersForPayRunStmt;

        pub fn peers_for_pay_run() -> PeersForPayRunStmt {
            PeersForPayRunStmt
        }

        pub struct PeersForPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a String, &'s ())>,
        }

        impl PeersForPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _name: &'a String,
            ) -> PeersForPayRunQuery<'c, 'a, 's, C> {
                PeersForPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> PeersForPayRunQuery<'c, 'a, 's, C> {
            pub async fn opt(&self) -> Result<Option<i32>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! count_pay_run (f_compensation_id?) : (count)
        pub struct CountPayRunStmt;

        pub fn count_pay_run() -> CountPayRunStmt {
            CountPayRunStmt
        }

        pub fn count_pay_run_including_deleted() -> CountPayRunStmt {
            CountPayRunStmt
        }

        pub struct CountPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a (), &'s ())>,
        }

        impl CountPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _f_compensation_id: &'a Option<String>,
            ) -> CountPayRunQuery<'c, 'a, 's, C> {
                CountPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> CountPayRunQuery<'c, 'a, 's, C> {
            pub async fn one(&self) -> Result<i64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! update_pay_run (id, name?, notes?, notes_clear, compensation_id?,
        // compensation_id_clear) — exec: SET params bind in SQL first-occurrence
        // order, the trailing `&id` last. A clearable (optional) field binds its
        // `_clear` flag right after its value (issue #1056).
        pub struct UpdatePayRunStmt;

        pub fn update_pay_run() -> UpdatePayRunStmt {
            UpdatePayRunStmt
        }

        impl UpdatePayRunStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _name: &'a Option<String>,
                _notes: &'a Option<String>,
                _notes_clear: &'a bool,
                _compensation_id: &'a Option<String>,
                _compensation_id_clear: &'a bool,
                _id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! delete_pay_run (id) — exec
        pub struct DeletePayRunStmt;

        pub fn delete_pay_run() -> DeletePayRunStmt {
            DeletePayRunStmt
        }

        impl DeletePayRunStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // ── Issue #781 P1: the `?include=` hydration surface ──
        //
        // Both implemented shapes, each as the GET + LIST pair the emitted
        // adapter calls. Row fields follow the emitted `--!` hints exactly:
        // the reverse FK's `source_id` alias is OPTIONAL here because the
        // child's FK column comes from the config `parent_ref`, not a schema
        // property, so `fk_column_is_required` cannot prove it non-null.

        // --! include_pay_run_line_for_pay_run (source_id) : (id, line_id, notes?, created_at, updated_at)
        #[derive(Debug)]
        pub struct IncludePayRunLineForPayRun {
            pub id: uuid::Uuid,
            pub line_id: String,
            pub notes: Option<String>,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub struct IncludePayRunLineForPayRunStmt;

        pub fn include_pay_run_line_for_pay_run() -> IncludePayRunLineForPayRunStmt {
            IncludePayRunLineForPayRunStmt
        }

        pub struct IncludePayRunLineForPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a uuid::Uuid, &'s ())>,
        }

        impl IncludePayRunLineForPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _source_id: &'a uuid::Uuid,
            ) -> IncludePayRunLineForPayRunQuery<'c, 'a, 's, C> {
                IncludePayRunLineForPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> IncludePayRunLineForPayRunQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<IncludePayRunLineForPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! include_pay_run_line_batch_for_pay_run (source_ids) : (source_id?, id, line_id, notes?, created_at, updated_at)
        #[derive(Debug)]
        pub struct IncludePayRunLineBatchForPayRun {
            pub source_id: Option<uuid::Uuid>,
            pub id: uuid::Uuid,
            pub line_id: String,
            pub notes: Option<String>,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub struct IncludePayRunLineBatchForPayRunStmt;

        pub fn include_pay_run_line_batch_for_pay_run() -> IncludePayRunLineBatchForPayRunStmt {
            IncludePayRunLineBatchForPayRunStmt
        }

        pub struct IncludePayRunLineBatchForPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a [uuid::Uuid], &'s ())>,
        }

        impl IncludePayRunLineBatchForPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _source_ids: &'a [uuid::Uuid],
            ) -> IncludePayRunLineBatchForPayRunQuery<'c, 'a, 's, C> {
                IncludePayRunLineBatchForPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient>
            IncludePayRunLineBatchForPayRunQuery<'c, 'a, 's, C>
        {
            pub async fn all(&self) -> Result<Vec<IncludePayRunLineBatchForPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! include_compensation_for_pay_run (source_id) : (id, name, created_at, updated_at)
        #[derive(Debug)]
        pub struct IncludeCompensationForPayRun {
            pub id: uuid::Uuid,
            pub name: String,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub struct IncludeCompensationForPayRunStmt;

        pub fn include_compensation_for_pay_run() -> IncludeCompensationForPayRunStmt {
            IncludeCompensationForPayRunStmt
        }

        pub struct IncludeCompensationForPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a uuid::Uuid, &'s ())>,
        }

        impl IncludeCompensationForPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _source_id: &'a uuid::Uuid,
            ) -> IncludeCompensationForPayRunQuery<'c, 'a, 's, C> {
                IncludeCompensationForPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> IncludeCompensationForPayRunQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<IncludeCompensationForPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! include_compensation_batch_for_pay_run (source_ids) : (source_id, id, name, created_at, updated_at)
        #[derive(Debug)]
        pub struct IncludeCompensationBatchForPayRun {
            pub source_id: uuid::Uuid,
            pub id: uuid::Uuid,
            pub name: String,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub struct IncludeCompensationBatchForPayRunStmt;

        pub fn include_compensation_batch_for_pay_run() -> IncludeCompensationBatchForPayRunStmt {
            IncludeCompensationBatchForPayRunStmt
        }

        pub struct IncludeCompensationBatchForPayRunQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a [uuid::Uuid], &'s ())>,
        }

        impl IncludeCompensationBatchForPayRunStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _source_ids: &'a [uuid::Uuid],
            ) -> IncludeCompensationBatchForPayRunQuery<'c, 'a, 's, C> {
                IncludeCompensationBatchForPayRunQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient>
            IncludeCompensationBatchForPayRunQuery<'c, 'a, 's, C>
        {
            pub async fn all(&self) -> Result<Vec<IncludeCompensationBatchForPayRun>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // ── Issue #813: the contained value-object collection ──
        //
        // `PayRunType.annotations` (`contains AnnotationType[1..*]`) projects
        // onto the child table `pay_run_annotations`. The LIST read is what
        // `find_by_id` awaits INSIDE the load's `if let` success block — the
        // shape that holds the load's `?` temporary across a second `.await`.

        // --! list_pay_run_pay_run_annotations (pay_run_id) : (id, text)
        #[derive(Debug)]
        pub struct ListPayRunPayRunAnnotations {
            pub id: uuid::Uuid,
            pub text: String,
        }

        pub struct ListPayRunPayRunAnnotationsStmt;

        pub fn list_pay_run_pay_run_annotations() -> ListPayRunPayRunAnnotationsStmt {
            ListPayRunPayRunAnnotationsStmt
        }

        pub struct ListPayRunPayRunAnnotationsQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a uuid::Uuid, &'s ())>,
        }

        impl ListPayRunPayRunAnnotationsStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _pay_run_id: &'a uuid::Uuid,
            ) -> ListPayRunPayRunAnnotationsQuery<'c, 'a, 's, C> {
                ListPayRunPayRunAnnotationsQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> ListPayRunPayRunAnnotationsQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<ListPayRunPayRunAnnotations>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! list_pay_run_pay_run_annotations_batch (parent_ids) : (id, batch_parent_id, text)
        // Issue #997: the adapter reads a contained collection for EVERY
        // parent of a page (or the one parent of a get) in one statement.
        #[derive(Debug)]
        pub struct ListPayRunPayRunAnnotationsBatch {
            pub id: uuid::Uuid,
            pub batch_parent_id: uuid::Uuid,
            pub text: String,
        }

        pub struct ListPayRunPayRunAnnotationsBatchStmt;

        pub fn list_pay_run_pay_run_annotations_batch() -> ListPayRunPayRunAnnotationsBatchStmt {
            ListPayRunPayRunAnnotationsBatchStmt
        }

        pub struct ListPayRunPayRunAnnotationsBatchQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a [uuid::Uuid], &'s ())>,
        }

        impl ListPayRunPayRunAnnotationsBatchStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _parent_ids: &'a [uuid::Uuid],
            ) -> ListPayRunPayRunAnnotationsBatchQuery<'c, 'a, 's, C> {
                ListPayRunPayRunAnnotationsBatchQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> ListPayRunPayRunAnnotationsBatchQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<ListPayRunPayRunAnnotationsBatch>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! insert_pay_run_pay_run_annotations (id, pay_run_id, text) — exec:
        // the adapter generates the child id and binds the parent id, then
        // the column (text columns stringify — the SQL casts `::text`).
        pub struct InsertPayRunPayRunAnnotationsStmt;

        pub fn insert_pay_run_pay_run_annotations() -> InsertPayRunPayRunAnnotationsStmt {
            InsertPayRunPayRunAnnotationsStmt
        }

        impl InsertPayRunPayRunAnnotationsStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
                _pay_run_id: &'a uuid::Uuid,
                _text: &'a String,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! delete_pay_run_pay_run_annotations (pay_run_id) — exec (the
        // update path's delete-then-reinsert)
        pub struct DeletePayRunPayRunAnnotationsStmt;

        pub fn delete_pay_run_pay_run_annotations() -> DeletePayRunPayRunAnnotationsStmt {
            DeletePayRunPayRunAnnotationsStmt
        }

        impl DeletePayRunPayRunAnnotationsStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _pay_run_id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }
    }

    /// WS4: the child entity's query module — mirrors the emitted
    /// `queries/compensation/pay_run_line.sql` annotation set, including
    /// the parent-scoped reads the child service-op handlers call.
    pub mod pay_run_line {
        use crate::client::GenericClient;
        use std::marker::PhantomData;

        type Error = tokio_postgres::Error;

        /// Row shape: field-for-field what the generated
        /// `cornucopia_repository_impl.rs` reads off `.opt()`/`.all()` rows.
        #[derive(Debug)]
        pub struct GetPayRunLine {
            pub id: uuid::Uuid,
            pub line_id: String,
            pub notes: Option<String>,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub type ListPayRunLine = GetPayRunLine;

        // --! create_pay_run_line (line_id, notes?, parent_id) : (id)
        pub struct CreatePayRunLineStmt;

        pub fn create_pay_run_line() -> CreatePayRunLineStmt {
            CreatePayRunLineStmt
        }

        pub struct CreatePayRunLineQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a (), &'s ())>,
        }

        impl CreatePayRunLineStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _line_id: &'a String,
                _notes: &'a Option<String>,
                _parent_id: &'a uuid::Uuid,
            ) -> CreatePayRunLineQuery<'c, 'a, 's, C> {
                CreatePayRunLineQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> CreatePayRunLineQuery<'c, 'a, 's, C> {
            pub async fn one(&self) -> Result<uuid::Uuid, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! get_pay_run_line (id) : (id, line_id, notes?, created_at, updated_at)
        pub struct GetPayRunLineStmt;

        pub fn get_pay_run_line() -> GetPayRunLineStmt {
            GetPayRunLineStmt
        }

        pub fn get_pay_run_line_including_deleted() -> GetPayRunLineStmt {
            GetPayRunLineStmt
        }

        pub struct GetPayRunLineQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a uuid::Uuid, &'s ())>,
        }

        impl GetPayRunLineStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
            ) -> GetPayRunLineQuery<'c, 'a, 's, C> {
                GetPayRunLineQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> GetPayRunLineQuery<'c, 'a, 's, C> {
            pub async fn opt(&self) -> Result<Option<GetPayRunLine>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! get_pay_run_line_scoped (id, parent_id) : (…same row…)
        pub struct GetPayRunLineScopedStmt;

        pub fn get_pay_run_line_scoped() -> GetPayRunLineScopedStmt {
            GetPayRunLineScopedStmt
        }

        pub fn get_pay_run_line_scoped_including_deleted() -> GetPayRunLineScopedStmt {
            GetPayRunLineScopedStmt
        }

        pub struct GetPayRunLineScopedQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a (uuid::Uuid, uuid::Uuid), &'s ())>,
        }

        impl GetPayRunLineScopedStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
                _parent_id: &'a uuid::Uuid,
            ) -> GetPayRunLineScopedQuery<'c, 'a, 's, C> {
                GetPayRunLineScopedQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> GetPayRunLineScopedQuery<'c, 'a, 's, C> {
            pub async fn opt(&self) -> Result<Option<GetPayRunLine>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! list_pay_run_line (f_line_id?, f_pay_run_id?, offset, page_size) : (…same row…)
        pub struct ListPayRunLineStmt;

        pub fn list_pay_run_line() -> ListPayRunLineStmt {
            ListPayRunLineStmt
        }

        pub fn list_pay_run_line_including_deleted() -> ListPayRunLineStmt {
            ListPayRunLineStmt
        }

        pub struct ListPayRunLineQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a i64, &'s ())>,
        }

        impl ListPayRunLineStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _f_line_id: &'a Option<String>,
                _f_pay_run_id: &'a Option<String>,
                _page_size: &'a i64,
                _offset: &'a i64,
            ) -> ListPayRunLineQuery<'c, 'a, 's, C> {
                ListPayRunLineQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> ListPayRunLineQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<ListPayRunLine>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! count_pay_run_line (f_line_id?, f_pay_run_id?) : (count)
        pub struct CountPayRunLineStmt;

        pub fn count_pay_run_line() -> CountPayRunLineStmt {
            CountPayRunLineStmt
        }

        pub fn count_pay_run_line_including_deleted() -> CountPayRunLineStmt {
            CountPayRunLineStmt
        }

        pub struct CountPayRunLineQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a (), &'s ())>,
        }

        impl CountPayRunLineStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _f_line_id: &'a Option<String>,
                _f_pay_run_id: &'a Option<String>,
            ) -> CountPayRunLineQuery<'c, 'a, 's, C> {
                CountPayRunLineQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> CountPayRunLineQuery<'c, 'a, 's, C> {
            pub async fn one(&self) -> Result<i64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! update_pay_run_line (id, line_id?, notes?, notes_clear) — exec:
        // SET params bind in SQL first-occurrence order, the trailing `&id`
        // last (issue #1056: the clearable `notes` binds its flag next).
        pub struct UpdatePayRunLineStmt;

        pub fn update_pay_run_line() -> UpdatePayRunLineStmt {
            UpdatePayRunLineStmt
        }

        impl UpdatePayRunLineStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _line_id: &'a Option<String>,
                _notes: &'a Option<String>,
                _notes_clear: &'a bool,
                _id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! delete_pay_run_line (id) — exec
        pub struct DeletePayRunLineStmt;

        pub fn delete_pay_run_line() -> DeletePayRunLineStmt {
            DeletePayRunLineStmt
        }

        impl DeletePayRunLineStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }
    }

    /// Issue #781 P1: the SCALAR include target's own query module —
    /// `PayRunType.compensation`'s target. Its CRUD surface is stubbed too
    /// because the entity plane generates its repository (folding it into
    /// the tripwire's exact-coverage contract).
    pub mod compensation {
        use crate::client::GenericClient;
        use std::marker::PhantomData;

        type Error = tokio_postgres::Error;

        #[derive(Debug)]
        pub struct GetCompensation {
            pub id: uuid::Uuid,
            pub name: String,
            pub created_at: chrono::DateTime<chrono::Utc>,
            pub updated_at: chrono::DateTime<chrono::Utc>,
        }

        pub type ListCompensation = GetCompensation;

        // --! create_compensation (name) : (id)
        pub struct CreateCompensationStmt;

        pub fn create_compensation() -> CreateCompensationStmt {
            CreateCompensationStmt
        }

        pub struct CreateCompensationQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a String, &'s ())>,
        }

        impl CreateCompensationStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _name: &'a String,
            ) -> CreateCompensationQuery<'c, 'a, 's, C> {
                CreateCompensationQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> CreateCompensationQuery<'c, 'a, 's, C> {
            pub async fn one(&self) -> Result<uuid::Uuid, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! get_compensation (id) : (id, name, created_at, updated_at)
        pub struct GetCompensationStmt;

        pub fn get_compensation() -> GetCompensationStmt {
            GetCompensationStmt
        }

        pub fn get_compensation_including_deleted() -> GetCompensationStmt {
            GetCompensationStmt
        }

        pub struct GetCompensationQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a uuid::Uuid, &'s ())>,
        }

        impl GetCompensationStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
            ) -> GetCompensationQuery<'c, 'a, 's, C> {
                GetCompensationQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> GetCompensationQuery<'c, 'a, 's, C> {
            pub async fn opt(&self) -> Result<Option<GetCompensation>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! list_compensation (offset, page_size) : (id, name, created_at, updated_at)
        pub struct ListCompensationStmt;

        pub fn list_compensation() -> ListCompensationStmt {
            ListCompensationStmt
        }

        pub fn list_compensation_including_deleted() -> ListCompensationStmt {
            ListCompensationStmt
        }

        pub struct ListCompensationQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a i64, &'s ())>,
        }

        impl ListCompensationStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _page_size: &'a i64,
                _offset: &'a i64,
            ) -> ListCompensationQuery<'c, 'a, 's, C> {
                ListCompensationQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> ListCompensationQuery<'c, 'a, 's, C> {
            pub async fn all(&self) -> Result<Vec<ListCompensation>, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! count_compensation : (count)
        pub struct CountCompensationStmt;

        pub fn count_compensation() -> CountCompensationStmt {
            CountCompensationStmt
        }

        pub fn count_compensation_including_deleted() -> CountCompensationStmt {
            CountCompensationStmt
        }

        pub struct CountCompensationQuery<'c, 'a, 's, C: GenericClient> {
            _marker: PhantomData<(&'c C, &'a (), &'s ())>,
        }

        impl CountCompensationStmt {
            pub fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
            ) -> CountCompensationQuery<'c, 'a, 's, C> {
                CountCompensationQuery {
                    _marker: PhantomData,
                }
            }
        }

        impl<'c, 'a, 's, C: GenericClient> CountCompensationQuery<'c, 'a, 's, C> {
            pub async fn one(&self) -> Result<i64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! update_compensation (id, name?) — exec: SET params bind in SQL
        // first-occurrence order, the trailing `&id` last.
        pub struct UpdateCompensationStmt;

        pub fn update_compensation() -> UpdateCompensationStmt {
            UpdateCompensationStmt
        }

        impl UpdateCompensationStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _name: &'a Option<String>,
                _id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }

        // --! delete_compensation (id) — exec
        pub struct DeleteCompensationStmt;

        pub fn delete_compensation() -> DeleteCompensationStmt {
            DeleteCompensationStmt
        }

        impl DeleteCompensationStmt {
            pub async fn bind<'c, 'a, 's, C: GenericClient>(
                &'s self,
                _client: &'c C,
                _id: &'a uuid::Uuid,
            ) -> Result<u64, Error> {
                unreachable!("check stub never executes")
            }
        }
    }
}
"#;

/// The two gate legs share [`tree_root`] (and its build cache), so they
/// serialize on this lock — a parallel run would regenerate one tree under
/// the other's cargo check.
static TREE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Fixed materialization root (same convention as the hooks runtime
/// harness): survives a failed run so the generated tree can be inspected.
fn tree_root() -> PathBuf {
    std::env::temp_dir().join("worker-wasm-gate-tree")
}

/// Build cache shared across runs (and warmed by CI's rust-cache): a
/// subdir of the workspace `target/` so it never collides with the
/// workspace build's lock.
fn gate_target_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("WORKER_WASM_GATE_TARGET_DIR") {
        return PathBuf::from(dir);
    }
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/worker-wasm-gate")
}

struct CheckOutcome {
    success: bool,
    stdout: String,
    stderr: String,
}

fn cargo_check(args: &[&str]) -> CheckOutcome {
    let output = Command::new("cargo")
        .args(args)
        .arg("--manifest-path")
        .arg(tree_root().join("app").join("workers").join("Cargo.toml"))
        .env("CARGO_TERM_COLOR", "never")
        .env("CARGO_TARGET_DIR", gate_target_dir())
        .output()
        .expect("failed to spawn cargo check");
    CheckOutcome {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

fn assert_check_green(label: &str, outcome: &CheckOutcome) {
    assert!(
        outcome.success,
        "cargo check ({label}) was expected to pass:\n--- stdout ---\n{}\n--- stderr ---\n{}",
        outcome.stdout, outcome.stderr
    );
}

fn assert_check_red(label: &str, expected_marker: &str, outcome: &CheckOutcome) {
    assert!(
        !outcome.success,
        "cargo check ({label}) was expected to FAIL — the mutation must be rejected:\n--- stdout ---\n{}\n--- stderr ---\n{}",
        outcome.stdout, outcome.stderr
    );
    assert!(
        outcome.stderr.contains(expected_marker) || outcome.stdout.contains(expected_marker),
        "cargo check ({label}) failed, but not with the expected `{expected_marker}` failure class:\n--- stdout ---\n{}\n--- stderr ---\n{}",
        outcome.stdout,
        outcome.stderr
    );
}

/// The annotation names in the emitted SQL — the stub function set is
/// pinned to exactly this list (both directions). Every fixture entity's
/// SQL file feeds the union (the stub carries a module per entity).
fn emitted_query_fns(output: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for table in FIXTURE_TABLES {
        let sql_path = output
            .join("queries")
            .join(DOMAIN)
            .join(format!("{table}.sql"));
        let sql = fs::read_to_string(&sql_path).unwrap_or_else(|e| {
            panic!(
                "emitted query SQL must exist at {}: {e}",
                sql_path.display()
            )
        });
        names.extend(sql.lines().filter_map(|line| {
            let trimmed = line.trim_start();
            trimmed
                .strip_prefix("--! ")?
                .split_whitespace()
                .next()
                .map(|name| name.trim_end_matches('(').to_string())
        }));
    }
    names.sort();
    assert!(
        !names.is_empty(),
        "emitted query SQL must carry `--!` annotations"
    );
    names
}

fn stub_query_fns() -> Vec<String> {
    let mut names: Vec<String> = QUERIES_RS
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            let rest = trimmed.strip_prefix("pub fn ")?;
            // Constructor signature only (`pub fn name() -> XStmt`) — skips
            // the `impl` blocks' `bind` methods (generic or `&self`-led).
            let name_end = rest.find('(')?;
            let after = &rest[name_end..];
            if !after.starts_with("() ->") {
                return None;
            }
            Some(rest[..name_end].to_string())
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The fixture's root entity schema (`pay_run`) — the push-covered entity
/// with a required and a nullable text column plus the scalar include FK.
fn pay_run_schema() -> codegraph_core::types::SchemaNode {
    codegraph_core::types::SchemaNode {
        namespace: None,
        schema_id: "compensation/json/PayRunType.json".to_string(),
        title: ENTITY_TITLE.to_string(),
        description: Some("A pay run".to_string()),
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some(DOMAIN.to_string()),
        rel_path: "compensation/json/PayRunType.json".to_string(),
        name: "PayRun".to_string(),
        table_name: Some(TABLE.to_string()),
        api_path_segment: "pay-runs".to_string(),
        parent_schema: None,
        is_entity: true,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: true,
        has_one_of: false,
        has_any_of: false,
        has_definitions: true,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    }
}

/// The fixture's text-property constructor (the former `text_prop` closure).
fn fixture_text_prop(name: &str, nullable: bool) -> codegraph_core::types::PropertyNode {
    codegraph_core::types::PropertyNode {
        is_id: false,
        name: name.to_string(),
        prop_type: "string".to_string(),
        description: Some(name.to_string()),
        format: None,
        is_required: !nullable,
        is_nullable: nullable,
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        render_strategy: "direct_column".to_string(),
        ref_target: None,
        classification: Some("primitive_wrapper".to_string()),
        projection: None,
        classification_kind: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling("TEXT", "String"),
        stores_key: false,
        open_end: false,
    }
}

/// A nullable scalar entity reference (`refers X[0..1]`) — the include
/// plane's SingleScalar shape (issue #781 P1).
fn fixture_ref_prop(
    name: &str,
    column: &str,
    ref_target: &str,
) -> codegraph_core::types::PropertyNode {
    codegraph_core::types::PropertyNode {
        is_id: false,
        name: name.to_string(),
        prop_type: "string".to_string(),
        description: Some(name.to_string()),
        format: Some("uuid".to_string()),
        is_required: false,
        is_nullable: true,
        is_array: false,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        render_strategy: "entity_reference".to_string(),
        ref_target: Some(ref_target.to_string()),
        classification: Some("entity_reference".to_string()),
        classification_kind: None,
        projection: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling("UUID", "Uuid"),
        // A `<name>_id` column is a stored key.
        stores_key: column == format!("{}_id", codegraph_naming::to_snake_case(name)),
        open_end: false,
    }
}

/// The scalar include target (same domain — the workers topology drops
/// cross-domain include paths, so this must live in `compensation`).
fn compensation_schema() -> codegraph_core::types::SchemaNode {
    codegraph_core::types::SchemaNode {
        namespace: None,
        schema_id: "compensation/json/CompensationType.json".to_string(),
        title: SCALAR_TARGET_TITLE.to_string(),
        description: Some("A compensation record".to_string()),
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some(DOMAIN.to_string()),
        rel_path: "compensation/json/CompensationType.json".to_string(),
        name: "Compensation".to_string(),
        table_name: Some(SCALAR_TARGET_TABLE.to_string()),
        api_path_segment: "compensations".to_string(),
        parent_schema: None,
        is_entity: true,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: true,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    }
}

/// Issue #813: the contained value object (`contains AnnotationType[1..*]`).
/// `is_entity: false` + `classification: "value_object"` is what makes the
/// repository tree project the feature onto a child table instead of an FK
/// or a junction. The table name is deliberately EMPTY:
/// `ordering::compute_generation_order` runs the entity phase for every
/// schema that carries one (the mox bridge gives each class a table name, so
/// real models also emit a module for the value object) — that module is the
/// value object's own CRUD, orthogonal to this leg, and a hand-built fixture
/// keeps the stub query surface to what the leg needs.
fn annotation_schema() -> codegraph_core::types::SchemaNode {
    codegraph_core::types::SchemaNode {
        namespace: None,
        schema_id: "compensation/json/AnnotationType.json".to_string(),
        title: CONTAINED_VO_TITLE.to_string(),
        description: Some("A pay run annotation".to_string()),
        schema_type: "object".to_string(),
        classification: "value_object".to_string(),
        domain: Some(DOMAIN.to_string()),
        rel_path: "compensation/json/AnnotationType.json".to_string(),
        name: "Annotation".to_string(),
        // No table of its own: the child table is derived from the PARENT
        // (`pay_run_annotations`).
        table_name: Some(String::new()),
        api_path_segment: "annotation".to_string(),
        parent_schema: None,
        is_entity: false,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: true,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    }
}

/// Issue #813: a contained value-object COLLECTION (`contains T[1..*]`) —
/// required (non-nullable) so the create DTO carries `Vec<..>` and the
/// response DTO the hydrated rows. The target resolves through the mock's
/// `with_ref_target` registry (the array-item lookup the tree builder uses).
fn fixture_vo_array_prop(name: &str, ref_target: &str) -> codegraph_core::types::PropertyNode {
    codegraph_core::types::PropertyNode {
        is_id: false,
        name: name.to_string(),
        prop_type: "array".to_string(),
        description: Some(name.to_string()),
        format: None,
        is_required: true,
        is_nullable: false,
        is_array: true,
        min_items: None,
        max_items: None,
        pattern: None,
        min_length: None,
        max_length: None,
        minimum: None,
        maximum: None,
        examples: vec![],
        // A child-table feature has no column type of its own.
        render_strategy: "child_table".to_string(),
        ref_target: Some(ref_target.to_string()),
        classification: Some("value_object".to_string()),
        classification_kind: None,
        projection: None,
        ui_override_detail: None,
        ui_override_list_cell: None,
        ui_override_form: None,
        ui_override_inline: None,
        collection: Default::default(),
        type_expr: None,
        logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling("", ref_target),
        stores_key: false,
        open_end: false,
    }
}

// WS4: the refers-linked CHILD entity — `role = "child"` config with a
// synthetic parent FK (`parent_ref`), exercising the child service-op
// plane's scoped load + nested routes under the workers topology.
fn pay_run_line_schema() -> codegraph_core::types::SchemaNode {
    codegraph_core::types::SchemaNode {
        namespace: None,
        schema_id: "compensation/json/PayRunLineType.json".to_string(),
        title: "PayRunLineType".to_string(),
        description: Some("A pay run line".to_string()),
        schema_type: "object".to_string(),
        classification: "entity_reference".to_string(),
        domain: Some(DOMAIN.to_string()),
        rel_path: "compensation/json/PayRunLineType.json".to_string(),
        name: "PayRunLine".to_string(),
        table_name: None,
        api_path_segment: "pay-run-line".to_string(),
        parent_schema: None,
        is_entity: true,
        is_codelist: false,
        is_primitive_wrapper: false,
        has_all_of: false,
        has_one_of: false,
        has_any_of: false,
        has_definitions: true,
        custom_annotations: Default::default(),
        access: None,
        annotations: None,
    }
}

fn fixture_mock() -> codegraph_core::mock::MockEngine {
    let compensation = compensation_schema();
    let props = vec![
        fixture_text_prop("name", false),
        fixture_text_prop("notes", true),
        // Issue #781 P1: the scalar include arm — `pay_run?include=compensation`.
        fixture_ref_prop(
            "compensation",
            "compensation_id",
            "compensation/json/CompensationType.json",
        ),
        // Issue #813: the contained value-object collection. Its child read
        // is awaited INSIDE `find_by_id`'s load block — the shape that holds
        // a `?` temporary across an `.await`.
        fixture_vo_array_prop(CONTAINED_CHILD_FIELD, CONTAINED_VO_TITLE),
    ];
    let line_props = vec![
        fixture_text_prop("line_id", false),
        fixture_text_prop("notes", true),
    ];
    let scalar_props = vec![fixture_text_prop("name", false)];
    codegraph_core::mock::MockEngine::builder()
        .with_schema(pay_run_schema())
        .with_properties(ENTITY_TITLE, props)
        .with_ref_target("compensation", ENTITY_TITLE, compensation.clone())
        .with_schema(pay_run_line_schema())
        .with_properties("PayRunLineType", line_props)
        // The reverse-FK include arm — `pay_run?include=pay_run_line`. The
        // FK column comes from the config `parent_ref` (the child schema
        // carries no property for it), so the candidate is what makes the
        // reverse relationship discoverable.
        .with_parent_candidate(codegraph_core::types::ParentCandidate {
            parent_title: ENTITY_TITLE.to_string(),
            child_title: "PayRunLineType".to_string(),
            field_name: "pay_run_id".to_string(),
            source: codegraph_core::types::DetectionSource::ScalarRef,
        })
        .with_schema(compensation)
        .with_properties(SCALAR_TARGET_TITLE, scalar_props)
        // Issue #813: the contained value-object collection's target. One
        // text column, so the child table has a column to read and the
        // adapter emits the `list_pay_run_pay_run_annotations_batch` read.
        .with_schema(annotation_schema())
        .with_ref_target(CONTAINED_CHILD_FIELD, ENTITY_TITLE, annotation_schema())
        .with_properties(CONTAINED_VO_TITLE, vec![fixture_text_prop("text", false)])
        .build()
}

fn fixture_child_operations() -> Vec<codegraph_core::types::DddServiceOperation> {
    vec![
        codegraph_core::types::DddServiceOperation {
            name: "addLine".to_string(),
            return_type: None,
            return_multiplicity: None,
            params: vec![codegraph_core::types::DddParam {
                name: "line".to_string(),
                type_json: serde_json::json!({"dto": "PayRunLineDraft"}),
                multiplicity: None,
            }],
            delegation_target: None,
            delegation_operation: None,
            capabilities: Vec::new(),
            is_protected: false,
            // Issue #1107: a guard on the aggregate ROOT — the parent row is
            // locked on the unit's cornucopia connection (the typed client)
            // and loaded before the write; it must compile on wasm32.
            condition: Some("root.name != \"locked\"".to_string()),
            emits: Vec::new(),
            invokes: Vec::new(),
            decision_refs: Vec::new(),
            throws: Vec::new(),
            bodies: Default::default(),
            body_receiver: None,
            transition: None,
            child_scope: Some(codegraph_core::types::DddChildRef {
                feature: "lines".to_string(),
                class: "compilecheck.PayRunLine".to_string(),
                action: "add".to_string(),
            }),
            condition_paths: vec![codegraph_core::types::DddConditionPath {
                scope: codegraph_core::types::DddConditionScope::Root {
                    class: "compilecheck.PayRun".to_string(),
                },
                field: "name".to_string(),
                field_type: serde_json::json!({"type": "primitive", "value": "string"}),
            }],
            steps: Vec::new(),
            emitted_refs: Vec::new(),
            ordinal: 0,
        },
        codegraph_core::types::DddServiceOperation {
            name: "saveLine".to_string(),
            return_type: None,
            return_multiplicity: None,
            params: Vec::new(),
            delegation_target: None,
            delegation_operation: None,
            capabilities: Vec::new(),
            is_protected: false,
            // Issue #1107: a guard on the aggregate ROOT — the parent row is
            // locked on the unit's cornucopia connection (the typed client)
            // and loaded before the write; it must compile on wasm32.
            condition: Some("root.name != \"locked\"".to_string()),
            emits: Vec::new(),
            invokes: Vec::new(),
            decision_refs: Vec::new(),
            throws: Vec::new(),
            bodies: Default::default(),
            body_receiver: None,
            transition: None,
            child_scope: Some(codegraph_core::types::DddChildRef {
                feature: "lines".to_string(),
                class: "compilecheck.PayRunLine".to_string(),
                action: "save".to_string(),
            }),
            condition_paths: vec![codegraph_core::types::DddConditionPath {
                scope: codegraph_core::types::DddConditionScope::Root {
                    class: "compilecheck.PayRun".to_string(),
                },
                field: "name".to_string(),
                field_type: serde_json::json!({"type": "primitive", "value": "string"}),
            }],
            steps: Vec::new(),
            emitted_refs: Vec::new(),
            ordinal: 1,
        },
        codegraph_core::types::DddServiceOperation {
            name: "removeLine".to_string(),
            return_type: None,
            return_multiplicity: None,
            params: Vec::new(),
            delegation_target: None,
            delegation_operation: None,
            capabilities: Vec::new(),
            is_protected: false,
            condition: None,
            emits: Vec::new(),
            invokes: Vec::new(),
            decision_refs: Vec::new(),
            throws: Vec::new(),
            bodies: Default::default(),
            body_receiver: None,
            transition: None,
            child_scope: Some(codegraph_core::types::DddChildRef {
                feature: "lines".to_string(),
                class: "compilecheck.PayRunLine".to_string(),
                action: "remove".to_string(),
            }),
            condition_paths: Vec::new(),
            steps: Vec::new(),
            emitted_refs: Vec::new(),
            ordinal: 2,
        },
        // Issue #1109: an `add` over the CONTAINED `annotations` collection —
        // one row inserted into the root's own child table through the
        // root's cornucopia adapter, behind the #1107 root guard.
        codegraph_core::types::DddServiceOperation {
            name: "addAnnotation".to_string(),
            return_type: None,
            return_multiplicity: None,
            params: Vec::new(),
            delegation_target: None,
            delegation_operation: None,
            capabilities: Vec::new(),
            is_protected: false,
            condition: Some("root.name != \"locked\"".to_string()),
            emits: Vec::new(),
            invokes: Vec::new(),
            decision_refs: Vec::new(),
            throws: Vec::new(),
            bodies: Default::default(),
            body_receiver: None,
            transition: None,
            child_scope: Some(codegraph_core::types::DddChildRef {
                feature: CONTAINED_CHILD_FIELD.to_string(),
                class: "compilecheck.Annotation".to_string(),
                action: "add".to_string(),
            }),
            condition_paths: vec![codegraph_core::types::DddConditionPath {
                scope: codegraph_core::types::DddConditionScope::Root {
                    class: "compilecheck.PayRun".to_string(),
                },
                field: "name".to_string(),
                field_type: serde_json::json!({"type": "primitive", "value": "string"}),
            }],
            steps: Vec::new(),
            emitted_refs: Vec::new(),
            ordinal: 3,
        },
    ]
}

fn fixture_pay_run_repository() -> codegraph_core::types::DddRepositoryNode {
    codegraph_core::types::DddRepositoryNode {
        application: "Compilecheck".to_string(),
        name: "PayRunRepository".to_string(),
        design_class: "PayRun".to_string(),
        operations: vec![
            codegraph_core::types::DddRepositoryOperation {
                name: "findById".to_string(),
                builtin: Some("findById".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 0,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            // Issue #977: a DD10 checked-SQL read model; the `labels`
            // service op delegates to it and lowers to a QUERY route.
            codegraph_core::types::DddRepositoryOperation {
                name: "labelsFor".to_string(),
                builtin: None,
                return_type: Some(serde_json::json!({"dto": "PayRunLabel"})),
                return_multiplicity: Some(serde_json::to_value(phero_ir::Multiplicity::MANY).unwrap()),
                params: vec![codegraph_core::types::DddParam {
                    name: "prefix".to_string(),
                    type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                    multiplicity: None,
                }],
                ordinal: 0,
                is_protected: false,
                query_json: None,
                sql_json: Some(
                    serde_json::to_value(phero_ir::ddd::SqlQuerySpec::new(
                        "queries/labels.sql",
                        "SELECT p.name AS label FROM compensation.pay_run p WHERE p.name LIKE :prefix",
                        vec!["prefix".to_string()],
                        vec!["label".to_string()],
                    ))
                    .unwrap(),
                ),
                capabilities: Vec::new(),
            },
            // Issue #1091 Phase 3: a single-row checked-SQL read model the
            // `grade` decision op reads; with statement functions it rides
            // the op's one gather call.
            codegraph_core::types::DddRepositoryOperation {
                name: "peersFor".to_string(),
                builtin: None,
                return_type: Some(serde_json::json!({"dto": "PayRunPeers"})),
                return_multiplicity: None,
                params: vec![codegraph_core::types::DddParam {
                    name: "name".to_string(),
                    type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                    multiplicity: None,
                }],
                ordinal: 0,
                is_protected: false,
                query_json: None,
                sql_json: Some(
                    serde_json::to_value(phero_ir::ddd::SqlQuerySpec::new(
                        "queries/peers.sql",
                        "SELECT count(*)::int AS peers FROM compensation.pay_run p WHERE p.name = :name",
                        vec!["name".to_string()],
                        vec!["peers".to_string()],
                    ))
                    .unwrap(),
                ),
                capabilities: Vec::new(),
            },
            codegraph_core::types::DddRepositoryOperation {
                name: "findAll".to_string(),
                builtin: Some("findAll".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 1,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            codegraph_core::types::DddRepositoryOperation {
                name: "save".to_string(),
                builtin: Some("save".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 2,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            codegraph_core::types::DddRepositoryOperation {
                name: "delete".to_string(),
                builtin: Some("delete".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 3,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            // DD9 (issue #659): a typed query on the worker fixture —
            // the cornucopia SQL + adapter it emits must compile on
            // native AND wasm32 (the #550 gate's whole point).
            codegraph_core::types::DddRepositoryOperation {
                name: "recentByName".to_string(),
                builtin: None,
                return_type: Some(serde_json::json!({
                    "type": "class",
                    "value": {"package": "compilecheck", "name": "PayRun"}
                })),
                return_multiplicity: Some(serde_json::json!({
                    "lower": 0,
                    "upper": "unbounded"
                })),
                params: vec![codegraph_core::types::DddParam {
                    name: "targetName".to_string(),
                    type_json: serde_json::json!({
                        "type": "primitive",
                        "value": "string"
                    }),
                    multiplicity: None,
                }],
                ordinal: 4,
                is_protected: false,
                query_json: Some(serde_json::json!({
                    "predicate": "self.name == targetName && self.notes != null",
                    "sort": [{
                        "field": "name",
                        "fieldType": {"type": "primitive", "value": "string"},
                        "direction": "asc",
                    }],
                    "pagination": {"limit": 20, "max": 100, "cursor": false},
                    "readOnly": true,
                })),
                sql_json: None,
                capabilities: vec!["ReadPayRuns".to_string()],
            },
        ],
    }
}

fn fixture_pay_run_line_repository() -> codegraph_core::types::DddRepositoryNode {
    codegraph_core::types::DddRepositoryNode {
        application: "Compilecheck".to_string(),
        name: "PayRunLineRepository".to_string(),
        design_class: "PayRunLine".to_string(),
        operations: vec![
            codegraph_core::types::DddRepositoryOperation {
                name: "findById".to_string(),
                builtin: Some("findById".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 0,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            codegraph_core::types::DddRepositoryOperation {
                name: "findAll".to_string(),
                builtin: Some("findAll".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 1,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            codegraph_core::types::DddRepositoryOperation {
                name: "save".to_string(),
                builtin: Some("save".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 2,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
            codegraph_core::types::DddRepositoryOperation {
                name: "delete".to_string(),
                builtin: Some("delete".to_string()),
                return_type: None,
                return_multiplicity: None,
                params: Vec::new(),
                ordinal: 3,
                is_protected: false,
                query_json: None,
                sql_json: None,
                capabilities: Vec::new(),
            },
        ],
    }
}

/// Issue #1113: the injected repository the `review` guard reads through —
/// the compensation record the pay run refers to.
fn fixture_compensation_repository() -> codegraph_core::types::DddRepositoryNode {
    let mut repository = fixture_pay_run_line_repository();
    repository.name = "CompensationRepository".to_string();
    repository.design_class = "Compensation".to_string();
    repository
}

/// Issue #1091 Phase 3: a decision op whose DMN input reads a checked-SQL read
/// model — gathered with the record in one statement-function call.
fn fixture_grade_operation() -> codegraph_core::types::DddServiceOperation {
    codegraph_core::types::DddServiceOperation {
        name: "grade".to_string(),
        return_type: None,
        return_multiplicity: None,
        params: Vec::new(),
        delegation_target: Some("PayRunRepository".to_string()),
        delegation_operation: Some("save".to_string()),
        capabilities: vec!["ApprovePayRun".to_string()],
        is_protected: false,
        condition: None,
        emits: Vec::new(),
        invokes: vec!["PeerNote".to_string()],
        decision_refs: vec![codegraph_core::types::DddDecisionRef {
            service: "PeerNote".to_string(),
            contract: Some("peers.dmn".to_string()),
            version: None,
        }],
        throws: Vec::new(),
        bodies: Default::default(),
        body_receiver: None,
        transition: None,
        child_scope: None,
        condition_paths: Vec::new(),
        steps: Vec::new(),
        emitted_refs: Vec::new(),
        ordinal: 2,
    }
}

/// Issue #1138: the same decision previewed, nothing saved.
fn fixture_preview_operation() -> codegraph_core::types::DddServiceOperation {
    codegraph_core::types::DddServiceOperation {
        name: "previewGrade".to_string(),
        return_type: Some(serde_json::json!({"dto": "PayRunGrade"})),
        delegation_target: None,
        delegation_operation: None,
        ordinal: 3,
        ..fixture_grade_operation()
    }
}

fn fixture_services() -> Vec<codegraph_core::types::DddServiceNode> {
    vec![
        codegraph_core::types::DddServiceNode {
            application: "Compilecheck".to_string(),
            module: "compensation".to_string(),
            name: "PayRunService".to_string(),
            description: None,
            dependencies: vec![
                "PayRunRepository".to_string(),
                "CompensationRepository".to_string(),
            ],
            decision_dependencies: Vec::new(),
            operations: vec![
                // Issue #1113: an injected-scope guard under workers (the
                // compensation row is read on the request's unit) and a
                // `[service_ops]` caller guard through the same reference.
                codegraph_core::types::DddServiceOperation {
                    name: "review".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunRepository".to_string()),
                    delegation_operation: Some("save".to_string()),
                    capabilities: vec!["ApprovePayRun".to_string()],
                    is_protected: false,
                    condition: Some(
                        "CompensationRepository.name != \"closed\" && name != \"x\"".to_string(),
                    ),
                    emits: Vec::new(),
                    invokes: Vec::new(),
                    decision_refs: Vec::new(),
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: vec![
                        codegraph_core::types::DddConditionPath {
                            scope: codegraph_core::types::DddConditionScope::Injected {
                                repository: "CompensationRepository".to_string(),
                                class: "Compensation".to_string(),
                            },
                            field: "name".to_string(),
                            field_type: serde_json::json!({"type": "primitive", "value": "string"}),
                        },
                        codegraph_core::types::DddConditionPath {
                            scope: codegraph_core::types::DddConditionScope::OwnRecord,
                            field: "name".to_string(),
                            field_type: serde_json::json!({"type": "primitive", "value": "string"}),
                        },
                    ],
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 0,
                },
                // Issue #1115: a hand-written body (`[service_ops]
                // implemented = "manual"`), behind the capability gate. Its
                // `invokes` names the service the body evaluates in process.
                codegraph_core::types::DddServiceOperation {
                    name: "calculate".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunRepository".to_string()),
                    delegation_operation: Some("save".to_string()),
                    capabilities: vec!["ApprovePayRun".to_string()],
                    is_protected: false,
                    condition: None,
                    emits: Vec::new(),
                    invokes: vec!["NoteForName".to_string()],
                    decision_refs: vec![codegraph_core::types::DddDecisionRef {
                        service: "NoteForName".to_string(),
                        contract: Some("notes.dmn".to_string()),
                        version: None,
                    }],
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: Vec::new(),
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 0,
                },
                // Issue #977: a delegation to the checked-SQL `labelsFor` —
                // a collection-level QUERY route over the query plane.
                codegraph_core::types::DddServiceOperation {
                    name: "labels".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunRepository".to_string()),
                    delegation_operation: Some("labelsFor".to_string()),
                    capabilities: vec!["ApprovePayRun".to_string()],
                    is_protected: false,
                    condition: None,
                    emits: Vec::new(),
                    invokes: Vec::new(),
                    decision_refs: Vec::new(),
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: Vec::new(),
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 0,
                },
                // Issue #671: a `save` op invoking a decision service — the
                // update arm splices `decisions::apply`.
                codegraph_core::types::DddServiceOperation {
                    name: "annotate".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunRepository".to_string()),
                    delegation_operation: Some("save".to_string()),
                    capabilities: vec!["ApprovePayRun".to_string()],
                    is_protected: false,
                    condition: None,
                    // Issue #1091: with `events_producer` on (the statement
                    // functions leg) the save publishes `PayRunAnnotated`
                    // through `update_with_events_returning`. Inert otherwise.
                    emits: vec!["PayRunAnnotated".to_string()],
                    invokes: vec!["NoteForName".to_string()],
                    decision_refs: vec![codegraph_core::types::DddDecisionRef {
                        service: "NoteForName".to_string(),
                        contract: Some("notes.dmn".to_string()),
                        version: None,
                    }],
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: Vec::new(),
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 1,
                },
                fixture_grade_operation(),
                fixture_preview_operation(),
                codegraph_core::types::DddServiceOperation {
                    name: "approve".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunRepository".to_string()),
                    delegation_operation: Some("delete".to_string()),
                    capabilities: vec!["ApprovePayRun".to_string()],
                    is_protected: false,
                    condition: None,
                    emits: Vec::new(),
                    invokes: Vec::new(),
                    decision_refs: Vec::new(),
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: Vec::new(),
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 0,
                },
            ],
            ordinal: 0,
        },
        // WS4: the child service — save + delete delegations lower via
        // the child command plane over the parent-scoped load.
        codegraph_core::types::DddServiceNode {
            application: "Compilecheck".to_string(),
            module: "compensation".to_string(),
            name: "PayRunLineService".to_string(),
            description: None,
            dependencies: vec!["PayRunLineRepository".to_string()],
            decision_dependencies: Vec::new(),
            operations: vec![
                codegraph_core::types::DddServiceOperation {
                    name: "adjust".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunLineRepository".to_string()),
                    delegation_operation: Some("save".to_string()),
                    capabilities: Vec::new(),
                    is_protected: false,
                    condition: None,
                    emits: Vec::new(),
                    invokes: Vec::new(),
                    decision_refs: Vec::new(),
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: Vec::new(),
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 0,
                },
                codegraph_core::types::DddServiceOperation {
                    name: "remove".to_string(),
                    return_type: None,
                    return_multiplicity: None,
                    params: Vec::new(),
                    delegation_target: Some("PayRunLineRepository".to_string()),
                    delegation_operation: Some("delete".to_string()),
                    capabilities: Vec::new(),
                    is_protected: false,
                    condition: None,
                    emits: Vec::new(),
                    invokes: Vec::new(),
                    decision_refs: Vec::new(),
                    throws: Vec::new(),
                    bodies: Default::default(),
                    body_receiver: None,
                    transition: None,
                    child_scope: None,
                    condition_paths: Vec::new(),
                    steps: Vec::new(),
                    emitted_refs: Vec::new(),
                    ordinal: 1,
                },
            ],
            ordinal: 1,
        },
    ]
}

/// The decision model the fixture's `annotate` op invokes (issue #671),
/// compiled through the same host path the ingest uses: a `name` input, a
/// `notes` output — both fields of the fixture entity.
fn fixture_decision_model() -> codegraph_core::types::CaseDecisionModelNode {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("notes.dmn"),
        r#"
decision_model Notes {
    inputs {
        name: string;
        line_count: int;
    }
    decisions {
        decision notes {
            output string;
            logic expression "if line_count > 1 then \"runs \" + name else \"run \" + name"
        }
    }
    requirements {
        information {
            notes requires name;
            notes requires line_count;
        }
    }
    services {
        service NoteForName {
            inputs { name line_count }
            outputs { notes }
            encapsulates { notes }
        }
    }
}
"#,
    )
    .unwrap();
    let root = dir.path().join("fixture.ddd");
    let decisions = codegraph::ingest::compiler_stack::gather_design_decisions(
        &root.display().to_string(),
        "import \"notes.dmn\";\n",
        &[],
    )
    .expect("the fixture decision model compiles");
    let decision = decisions.into_iter().next().unwrap();
    codegraph_core::types::CaseDecisionModelNode {
        key: decision.written,
        model_json: decision.model.to_json().expect("the model serializes"),
        tables: Vec::new(),
    }
}

/// The decision model the `grade` op invokes (issue #1091 Phase 3): its
/// `peers` input is supplied by the single-row `peersFor` read model.
fn fixture_peers_decision_model() -> codegraph_core::types::CaseDecisionModelNode {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("peers.dmn"),
        r#"
decision_model Peers {
    inputs {
        name: string;
        peers: int;
    }
    decisions {
        decision notes {
            output string;
            logic expression "if peers > 1 then \"busy \" + name else \"quiet \" + name"
        }
    }
    requirements {
        information {
            notes requires name;
            notes requires peers;
        }
    }
    services {
        service PeerNote {
            inputs { name peers }
            outputs { notes }
            encapsulates { notes }
        }
    }
}
"#,
    )
    .unwrap();
    let root = dir.path().join("fixture.ddd");
    let decisions = codegraph::ingest::compiler_stack::gather_design_decisions(
        &root.display().to_string(),
        "import \"peers.dmn\";\n",
        &[],
    )
    .expect("the fixture peers decision model compiles");
    let decision = decisions.into_iter().next().unwrap();
    codegraph_core::types::CaseDecisionModelNode {
        key: decision.written,
        model_json: decision.model.to_json().expect("the model serializes"),
        tables: Vec::new(),
    }
}

fn fixture_ddd_graph() -> codegraph_core::types::DddModelGraph {
    // The service-op plane (issue #590): one capability-gated delegation op
    // on the fixture entity. The worker handlers + routes must compile on
    // native AND wasm32 with the rest of the crate — the same
    // provider-agnostic queries/commands API the mox-ops plane rides.
    codegraph_core::types::DddModelGraph {
        source_path: "fixture.ddd".to_string(),
        application: codegraph_core::types::DddApplicationNode {
            name: "Compilecheck".to_string(),
            base: None,
            source_path: "fixture.ddd".to_string(),
            errors: Vec::new(),
            // Issue #671: the `.dmn` the `annotate` op invokes — its
            // decision plane (`src/domain/compensation/decisions.rs` +
            // `phero-backend-dmn`) compiles natively AND on wasm32.
            decision_models: vec![fixture_decision_model(), fixture_peers_decision_model()],
        },
        modules: Vec::new(),
        designs: vec![
            codegraph_core::types::DddDesignNode {
                application: "Compilecheck".to_string(),
                module: "compensation".to_string(),
                class: "PayRun".to_string(),
                resolved_title: Some(ENTITY_TITLE.to_string()),
                stereotype: "entity".to_string(),
                is_abstract: false,
                flags: codegraph_core::types::DddDesignFlags::default(),
                machine_json: None,
                machine_ir_json: None,
                machine_provenance_json: None,
                // Issue #661: the aggregate's `children PayRun` block — the
                // child action handlers (create/update/delete through the
                // child's plane) must compile natively AND on wasm32.
                child_operations: fixture_child_operations(),
                aggregate_boundary: None,
                // Issue #1074: a design invariant — the rules plane (the
                // predicate fn + the create/update enforcement call sites)
                // is emitted into the domain worker and must compile
                // natively AND on wasm32.
                invariants: vec![codegraph_core::types::DddInvariant {
                    expression: "name != \"forbidden\"".to_string(),
                }],
                ordinal: 0,
                lifecycle: None,
            },
            // WS4: the child entity's own design + repository — the child
            // service ops delegate to it (never to the parent's).
            codegraph_core::types::DddDesignNode {
                application: "Compilecheck".to_string(),
                module: "compensation".to_string(),
                class: "PayRunLine".to_string(),
                resolved_title: Some("PayRunLineType".to_string()),
                stereotype: "entity".to_string(),
                is_abstract: false,
                flags: codegraph_core::types::DddDesignFlags::default(),
                machine_json: None,
                machine_ir_json: None,
                machine_provenance_json: None,
                child_operations: Vec::new(),
                aggregate_boundary: None,
                invariants: Vec::new(),
                ordinal: 1,
                lifecycle: None,
            },
            // Issue #1113: the injected class's design — the `review`
            // guard reads its `name` on the request's unit.
            codegraph_core::types::DddDesignNode {
                application: "Compilecheck".to_string(),
                module: "compensation".to_string(),
                class: "Compensation".to_string(),
                resolved_title: Some(SCALAR_TARGET_TITLE.to_string()),
                stereotype: "entity".to_string(),
                is_abstract: false,
                flags: codegraph_core::types::DddDesignFlags::default(),
                machine_json: None,
                machine_ir_json: None,
                machine_provenance_json: None,
                child_operations: Vec::new(),
                aggregate_boundary: None,
                invariants: Vec::new(),
                ordinal: 2,
                lifecycle: None,
            },
        ],
        repositories: vec![
            fixture_pay_run_repository(),
            fixture_pay_run_line_repository(),
            fixture_compensation_repository(),
        ],
        services: fixture_services(),
        searches: Vec::new(),
        // Issue #977: the checked-SQL read model's returned DTO.
        dto_shapes: vec![
            codegraph_core::types::DddDtoShapeNode {
                application: "Compilecheck".to_string(),
                module: "compensation".to_string(),
                name: "PayRunLabel".to_string(),
                source_json: None,
                direction: "output".to_string(),
                members: vec![codegraph_core::types::DddDtoMember {
                    name: "label".to_string(),
                    kind: "declared".to_string(),
                    type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                    multiplicity_json: None,
                    path: Vec::new(),
                    expression: None,
                }],
                ordinal: 0,
            },
            codegraph_core::types::DddDtoShapeNode {
                application: "Compilecheck".to_string(),
                module: "compensation".to_string(),
                name: "PayRunGrade".to_string(),
                source_json: None,
                direction: "output".to_string(),
                members: vec![
                    codegraph_core::types::DddDtoMember {
                        name: "name".to_string(),
                        kind: "declared".to_string(),
                        type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                        multiplicity_json: None,
                        path: Vec::new(),
                        expression: None,
                    },
                    codegraph_core::types::DddDtoMember {
                        name: "notes".to_string(),
                        kind: "declared".to_string(),
                        type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                        multiplicity_json: None,
                        path: Vec::new(),
                        expression: None,
                    },
                ],
                ordinal: 2,
            },
            codegraph_core::types::DddDtoShapeNode {
                application: "Compilecheck".to_string(),
                module: "compensation".to_string(),
                name: "PayRunPeers".to_string(),
                source_json: None,
                direction: "output".to_string(),
                members: vec![codegraph_core::types::DddDtoMember {
                    name: "peers".to_string(),
                    kind: "declared".to_string(),
                    type_json: serde_json::json!({"type": "primitive", "value": "int"}),
                    multiplicity_json: None,
                    path: Vec::new(),
                    expression: None,
                }],
                ordinal: 1,
            },
        ],
    }
}

/// The full ingested fixture: schemas + properties, the DDD design surface
/// (service ops, repositories, child operations), and the actor policy.
async fn build_worker_fixture() -> codegraph_core::mock::MockEngine {
    let mock = fixture_mock();
    let ddd_graph = fixture_ddd_graph();
    use codegraph_core::traits::GraphIngestor;
    mock.ingest_ddd_model(&ddd_graph).await.unwrap();
    // codegraph#671: `line_count` matches no PayRun field, so it binds to
    // the same-named manual Rune function — async, reading through the
    // worker's cornucopia `ClientSource` — which must compile on wasm32.
    mock.ingest_function(&line_count_function()).await.unwrap();
    mock.ingest_function(&same_label_function()).await.unwrap();
    mock.ingest_actor_policy(&codegraph_core::types::ActorPolicyModel {
        actors: vec![codegraph_core::types::ActorNode {
            name: "Owner".to_string(),
            kind: None,
            extends: None,
            block: None,
            source: None,
        }],
        capabilities: vec![codegraph_core::types::CapabilityNode {
            name: "ApprovePayRun".to_string(),
            class: "PayRun".to_string(),
            block: None,
            source: None,
            scope: None,
        }],
        grants: vec![codegraph_core::types::GrantEdge {
            actor: "Owner".to_string(),
            capability: "ApprovePayRun".to_string(),
            effect: "permit".to_string(),
            when: None,
            obligations: Vec::new(),
            session_kind: Default::default(),
            expr_json: None,
        }],
        policy: codegraph_core::types::ActorPolicyNode {
            blocks: Vec::new(),
            never_both: Vec::new(),
            purposes: Vec::new(),
            delegations: Vec::new(),
        },
    })
    .await
    .unwrap();
    mock
}

fn codegraph_files_containing(root: &Path, needle: &str) -> Vec<PathBuf> {
    let mut hits = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if fs::read_to_string(&path).is_ok_and(|t| t.contains(needle)) {
                hits.push(path);
            }
        }
    }
    hits
}

fn line_count_function() -> codegraph_core::types::FunctionNode {
    let input = |name: &str, ty: &str| codegraph_core::types::FunctionInput {
        name: name.to_string(),
        type_ref: ty.to_string(),
        is_array: false,
        is_optional: false,
    };
    codegraph_core::types::FunctionNode {
        name: "LineCount".to_string(),
        domain: Some(DOMAIN.to_string()),
        definition: Some("lines on the pay run, read from the database".to_string()),
        dispatch: None,
        inputs: vec![input("name", "string")],
        output: Some(input("count", "int")),
        aliases: Vec::new(),
        operations: Vec::new(),
        post_conditions: Vec::new(),
        extends: None,
        transform_annotations: Vec::new(),
        properties: serde_json::json!({ "origin": "rosetta" }),
    }
}

/// A plainly modeled HTTP function (issue #1131): the generated body runs in
/// the worker beside the hand-written one.
fn same_label_function() -> codegraph_core::types::FunctionNode {
    let mut function = line_count_function();
    function.name = "SameLabel".to_string();
    function.definition = Some("the label it is given".to_string());
    function.output = Some(codegraph_core::types::FunctionInput {
        name: "label".to_string(),
        type_ref: "string".to_string(),
        is_array: false,
        is_optional: false,
    });
    function.operations = vec![codegraph_core::types::FunctionOperation {
        is_add: false,
        assign_root: "label".to_string(),
        path: Vec::new(),
        expr_json: r#"{"type":"symbolReference","value":{"symbol":"name"}}"#.to_string(),
    }];
    function
}

fn worker_domain_config() -> codegraph_config::config::DomainConfig {
    let manual_ops_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/manual_ops")
        .display()
        .to_string();
    codegraph_config::config::parse_domain_config_str(
        &r#"
[defaults]
operations = ["create", "read", "update", "delete", "list"]

[domains.compensation]
label = "Compensation"
schema_dir = "compensation"
postgres_schema = "compensation"
entities = ["PayRunType", "PayRunLineType", "CompensationType"]
# The gateway compiles its console subscriber + panic hook (issue #960).
observability = true
# Issue #1076: the worker compiles its webhook API, router, queue consumer
# and dispatcher, and the gateway its `/api/v1/webhooks/*` forward.
webhooks = true

# Issue #781 P1: `root` + NO explicit `allow_include` ⇒ auto-discovery
# resolves both include shapes (the scalar `compensation` ref and the
# reverse-FK `pay_run_line` child). The resolver renders NO include surface
# for an entity with no config entry, so the root entry is load-bearing.
[domains.compensation.entity_config.PayRunType]
role = "root"

# Issue #968: the separation-of-duties gate on the ApprovePayRun operations,
# and the gateway's settings routes.
[rbac.separation_of_duties]
approval = { pair = ["PreparePayRun", "ApprovePayRun"], tenant_configurable = true }

# Issue #1115: a hand-written body, copied from the committed fixture dir.
[service_ops."PayRunService.calculate"]
implemented = "manual"

[manual_ops]
dir = "{manual_ops_dir}"

# Issue #1113: the caller guard through the `compensation` reference.
[service_ops."PayRunService.review"]
forbid_self = "compensation.name"
unless_roles = ["owner"]

# codegraph#671: the decision input provider (hand-owned body), also an HTTP
# endpoint of the worker (issue #1131).
[functions."LineCount"]
implementation = "manual"
exposure = "http"

[functions."SameLabel"]
exposure = "http"

[domains.compensation.entity_config.PayRunLineType]
role = "child"
parent = "PayRunType"
parent_ref = "pay_run_id"

# crewbase#111: a deploy environment renders `[env.staging]` sections.
[workers.environments.staging]
hyperdrive_id = "hd-staging"
hyperdrive_nocache_id = "hd-staging-nocache"

[workers.environments.staging.vars]
SUPABASE_URL = "https://staging.example.com"
"#
        .replace("{manual_ops_dir}", &manual_ops_dir),
    )
    .unwrap()
}

/// Every generated `wrangler.toml` parses and carries an `[env.staging]`
/// section with the environment's Hyperdrive id (crewbase#111).
fn assert_staging_wrangler(output_dir: &Path) {
    let workers = output_dir.join("workers");
    let mut seen = 0;
    for entry in fs::read_dir(&workers).unwrap() {
        let wrangler = entry.unwrap().path().join("wrangler.toml");
        if !wrangler.is_file() {
            continue;
        }
        let text = fs::read_to_string(&wrangler).unwrap();
        let parsed: toml::Value = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("{} must parse: {e}\n{text}", wrangler.display()));
        let staging = &parsed["env"]["staging"];
        assert!(
            staging["name"].as_str().unwrap().ends_with("-staging"),
            "{text}"
        );
        assert!(
            parsed
                .get("vars")
                .is_none_or(|v| v.get("SUPABASE_JWT_SECRET").is_none()),
            "{text}"
        );
        seen += 1;
    }
    assert!(seen >= 2, "a domain worker and the gateway wrangler.toml");
}

fn worker_extension_points() -> codegraph_ext_points::ExtensionPointsConfig {
    codegraph_ext_points::parse_extension_points_str(
        r#"
[payroll-sync]
name = "Payroll Sync"
description = "Synchronise pay data"
cardinality = "exclusive"
entities = ["compensation.pay_run"]
directions = ["push"]
"#,
    )
    .unwrap()
}

// The workers workspace manifest path-depends on the repo's
// codegraph-workflow / codegraph-type-contracts crates; Cargo resolves
// the whole workspace when writing its lockfile, so point them at the
// real checkout (absolute paths pass through `resolve_path` unchanged).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn worker_project_config(repo: &Path) -> codegraph::generate::ProjectConfig {
    codegraph::generate::ProjectConfig {
        identity: codegraph::generate::IdentityConfig {
            app_name: APP_NAME.to_string(),
            domain_types_crate: "domain_types".to_string(),
            api_info: codegraph::generate::ApiInfo {
                description: Some("Staff and \"pay\".\nFor developers.".into()),
                contact: Some(codegraph::generate::ApiContact {
                    email: Some("help@example.com".into()),
                    ..Default::default()
                }),
                license: Some(codegraph::generate::ApiLicense {
                    name: "Proprietary".into(),
                    url: Some("https://example.com/terms".into()),
                }),
                servers: vec![codegraph::generate::ApiServer {
                    url: "https://api.example.com".into(),
                    description: None,
                }],
            },
            ..Default::default()
        },
        database: codegraph::generate::DatabaseConfig {
            database_target: codegraph::generate::db::dialect::DatabaseTarget::Postgres,
            persistence_provider: codegraph::profile::PersistenceProvider::Cornucopia,
        },
        deployment: codegraph::generate::DeploymentConfig {
            deployment_topology: codegraph::profile::DeploymentTopology::Workers,
        },
        // Issue #781 P1: the cornucopia `?include=` hydration plane is
        // DEFAULT ON, so its SQL / adapter / query wrappers / handler call
        // sites compile on native AND wasm32 with no switch to set.
        codegen: codegraph::generate::CodegenConfig::default(),
        integration: codegraph::generate::IntegrationFlags {
            has_extension_points: true,
            ..Default::default()
        },
        paths: codegraph::generate::PathsConfig {
            // Output-anchored: the domain-types crate is scaffolded INSIDE
            // the generated tree and the worker manifests path-depend on it,
            // so the gate's wasm check compiles it for wasm32 as a dep.
            domain_types_base: "domain-types".to_string(),
            codegraph_workflow_base: repo
                .join("crates/codegraph-workflow")
                .to_string_lossy()
                .into_owned(),
            type_contracts_base: repo
                .join("crates/codegraph-type-contracts")
                .to_string_lossy()
                .into_owned(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn worker_build_plan() -> BuildPlan {
    BuildPlan {
        entity_form: false,
        ui_live_queries: false,
        ifml_tanstack_forms: false,
        entity_generators: vec![
            "ddl".to_string(),
            "sea_orm_entity".to_string(),
            "cornucopia_queries".to_string(),
            "cornucopia_repo".to_string(),
            "handler".to_string(),
            "dto".to_string(),
            "repository".to_string(),
            "command".to_string(),
            "query".to_string(),
            // ENTITY generators: the DTO definitions + query service live
            // in the domain-types crate (the worker's dto files re-export
            // from it — the crate must exist for the worker to compile).
            "domain_types_dto".to_string(),
            "domain_types_query_service".to_string(),
        ],
        domain_generators: vec![
            "errors".to_string(),
            "router".to_string(),
            "links".to_string(),
            "functions".to_string(),
            // Issue #1074: the rules plane is worker-routed.
            "rules".to_string(),
        ],
        global_generators: vec![
            "worker_scaffold".to_string(),
            // Emits the cornucopia-queries crate skeleton at the output root
            // (the worker/gateway Cargo manifests path-depend on it) and the
            // annotated SQL the stub tripwire pins against.
            "cornucopia_config".to_string(),
            "integration_tables".to_string(),
            "integration_config".to_string(),
            "integration_dispatch".to_string(),
            "integration_catalog".to_string(),
            // GLOBAL: the domain-types crate scaffold (lib.rs / mod.rs /
            // Cargo.toml) — output-anchored via `paths.domain_types_base`.
            "domain_types_scaffold".to_string(),
            // Issue #1130: each worker's document and the dump crate that
            // merges them.
            "openapi".to_string(),
        ],
        post_gen_scripts: vec![],
        ifml_frameworks: vec![],
        template_pack_path: None,
        database_target: codegraph::generate::db::dialect::DatabaseTarget::Postgres,
        has_fern: false,
        has_emdash: false,
        fern_sdk_languages: vec!["typescript".to_string()],
        persistence_provider: codegraph::profile::PersistenceProvider::Cornucopia,
        dto_key_casing: "snake".to_string(),
        deployment_topology: codegraph::profile::DeploymentTopology::Workers,
        dependency_strategy: codegraph::profile::DependencyStrategy::Rev,
        event_envelope: codegraph::generate::events::EnvelopeVariant::Native,
        events_transport: codegraph::generate::events::EventsTransport::Pgmq,
        api_key_authz: codegraph::profile::ApiKeyAuthz::default(),
        event_idempotency: false,
        auth_api_routes: true,
        db_pipelining: true,
        db_statement_functions: false,
        case_workflows_preview: false,
        case_workflows_runtime: codegraph::profile::CaseWorkflowsRuntime::Compiled,
        event_archive: false,
        events_producer: false,
        namespace_layout: false,
        ux_rules: false,
        expr_ir: false,
        ifml_e2e_auth: false,
        ifml_remote_functions: false,
        entity_remote_functions: false,
        testid_module: false,
        structural_gates: false,
        public_operations_rls: false,
        features: toml::Table::new(),
    }
}

/// codegraph#976: a hand implementation that reads through the
/// request-scoped session — a fresh client, a transaction, `ctx.scope`
/// (the query plane's RLS bundle), then a typed query — written over the
/// write-once stub so the scoping surface compiles natively AND on wasm32.
/// The refusal (issue #1131) keeps the `Result<T, String>` signature.
fn write_scoped_manual_impl(worker_src: &Path) {
    let manual = worker_src
        .join("domain")
        .join(DOMAIN)
        .join("functions")
        .join("manual.rs");
    fs::write(
        &manual,
        r#"//! Hand-owned implementations (gate-authored, codegraph#976).
use super::{FunctionContext, ManualImpls};
use crate::db_client::TypedClient;

pub struct DefaultManualImpls;

#[async_trait::async_trait]
impl ManualImpls for DefaultManualImpls {
    async fn line_count(&self, ctx: &FunctionContext, name: String) -> Result<i64, String> {
        if name.is_empty() {
            return Err(ctx.refuse(
                axum::http::StatusCode::NOT_FOUND,
                "PAY_RUN_NOT_FOUND",
                "no pay run has an empty name",
            ));
        }
        let mut client = ctx.client().await?;
        let tx = client.transaction().await.map_err(|e| e.to_string())?;
        ctx.scope(&tx).await?;
        let row = tx
            .query_typed_one(
                "SELECT count(*)::bigint FROM compensation.pay_run WHERE name = $1",
                &[(&name, tokio_postgres::types::Type::TEXT)],
            )
            .await
            .map_err(|e| e.to_string())?;
        let n: i64 = row.get(0);
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(n)
    }
}
"#,
    )
    .unwrap_or_else(|e| panic!("write {}: {e}", manual.display()));
}

fn assert_generated_surface(output_dir: &Path) {
    // The issue's minimum surface must be on disk: the per-worker module
    // tree (integration_dispatch, app_state, the command modules) plus the
    // gateway catalog surface.
    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    // Issue #1074: the rules plane lands in the domain worker, and the
    // worker's handler enforces the design invariant (409).
    let rules = fs::read_to_string(worker_src.join("domain").join(DOMAIN).join("rules.rs"))
        .unwrap_or_else(|e| panic!("the worker carries rules.rs: {e}"));
    assert!(
        rules.contains("pub fn pay_run_invariant_0("),
        "the invariant predicate fn:\n{rules}"
    );
    assert!(
        !output_dir
            .join("src")
            .join("domain")
            .join(DOMAIN)
            .join("rules.rs")
            .exists(),
        "no root-anchored rules.rs under workers"
    );
    let handler = fs::read_to_string(
        worker_src
            .join("api")
            .join(DOMAIN)
            .join(format!("{TABLE}_handler.rs")),
    )
    .unwrap();
    assert!(
        handler.contains("INVARIANT_VIOLATION")
            && handler.contains(&format!(
                "crate::domain::{DOMAIN}::rules::pay_run_invariant_0"
            )),
        "the worker handler enforces the invariant:\n{handler}"
    );
    // Issue #671: the worker whose op invokes a `.dmn` carries the engine.
    let worker_manifest =
        fs::read_to_string(output_dir.join("workers").join(DOMAIN).join("Cargo.toml")).unwrap();
    assert!(
        worker_manifest.contains("phero-backend-dmn = "),
        "the decision-invoking worker carries the DMN engine:\n{worker_manifest}"
    );
    // codegraph#671: the worker emits the functions plane and its decision
    // op awaits the manual provider before `decisions::apply`.
    let functions_mod = worker_src
        .join("domain")
        .join(DOMAIN)
        .join("functions")
        .join("mod.rs");
    let functions_text = fs::read_to_string(&functions_mod)
        .unwrap_or_else(|e| panic!("{} must exist: {e}", functions_mod.display()));
    assert!(
        functions_text.contains(
            "async fn line_count(&self, ctx: &FunctionContext, name: String) -> Result<i64, String>"
        ),
        "{functions_text}"
    );
    // Issue #1131: the worker serves both HTTP functions.
    let functions_api =
        fs::read_to_string(worker_src.join("api").join(DOMAIN).join("functions_api.rs"))
            .expect("the worker's functions_api.rs");
    for route in ["/line_count", "/same_label"] {
        assert!(
            functions_api.contains(&format!(".route(\"{route}\", post(")),
            "{functions_api}"
        );
    }
    assert!(
        fs::read_to_string(worker_src.join("api").join(DOMAIN).join("router.rs"))
            .expect("the worker's router")
            .contains("functions_api::functions_routes()"),
        "the worker's router mounts them"
    );
    // Issue #977: the checked-SQL service op is a QUERY route over the
    // query plane, not a 501 seam.
    assert!(
        !codegraph_files_containing(&worker_src, ".labels_for_in(&unit, prefix)").is_empty(),
        "a worker handler runs the checked-SQL read through the query plane"
    );
    // Issue #1115: the hand-written body is copied into the worker crate and
    // the route calls it on the request's unit.
    assert!(
        !codegraph_files_containing(
            &worker_src,
            "crate::domain::compensation::pay_run::manual_ops::calculate(&context, response"
        )
        .is_empty()
            && worker_src
                .join("domain/compensation/pay_run/manual_ops.rs")
                .is_file(),
        "the worker routes `calculate` to its committed hand-written body"
    );
    // Issue #1115 item 3: `calculate` invokes `NoteForName`, so the worker's
    // decisions module carries its typed function for the body.
    let decisions = fs::read_to_string(worker_src.join("domain/compensation/decisions.rs"))
        .expect("the worker's decisions module");
    assert!(
        decisions.contains(
            "pub fn note_for_name(input: &NoteForNameInput) -> Result<NoteForNameOutput, DecisionError> {"
        ),
        "{decisions}"
    );
    // Issue #1113: the injected guard and the caller guard read the
    // compensation row on the request's unit (no other query slot).
    assert!(
        !codegraph_files_containing(
            &worker_src,
            "service_op_review_authorize(&state, &api_key_info, &response, &unit).await"
        )
        .is_empty()
            && !codegraph_files_containing(
                &worker_src,
                "let compensation_repository = CompensationRepositoryGuard {"
            )
            .is_empty()
            && !codegraph_files_containing(
                &worker_src,
                "the caller cannot act on a record about themselves"
            )
            .is_empty(),
        "the review op's guards render on the worker's unit"
    );
    let handlers =
        codegraph_files_containing(&worker_src, "provider.line_count(&ctx, arg_0).await");
    assert!(
        !handlers.is_empty(),
        "a worker handler awaits the line_count provider"
    );
    for required in [
        "integration_dispatch.rs",
        "app_state.rs",
        "main.rs",
        "lib.rs",
        "worker.rs",
        "db_client.rs",
        "domain/compensation/pay_run/command.rs",
        "domain/compensation/pay_run/cornucopia_repository_impl.rs",
        "domain/compensation/pay_run/dto_response.rs",
        // WS4: the child plane compiles under the workers topology too.
        "domain/compensation/pay_run_line/command.rs",
        "domain/compensation/pay_run_line/cornucopia_repository_impl.rs",
        "domain/compensation/pay_run_line/dto_response.rs",
        // Issue #671: the domain's embedded decision models.
        "domain/compensation/decisions.rs",
        "domain/compensation/decisions/model_0.dmn.json",
    ] {
        let path = worker_src.join(required);
        assert!(
            path.exists(),
            "missing generated worker file: {}",
            path.display()
        );
    }
    // The service-op plane (issue #590): routes + policy-gated handlers
    // emit into the worker crate. WS4: the CHILD's action routes nest under
    // the parent router and its handler loads through the scoped read.
    let worker_router = fs::read_to_string(worker_src.join(format!("api/{DOMAIN}/router.rs")))
        .expect("worker router emits");
    assert!(
        worker_router.contains("/actions/approve"),
        "the worker router must register the action route:\n{worker_router}"
    );
    assert!(
        worker_router.contains(".nest(\"/{pay_run_id}/pay-run-line\", pay_run_line_routes())"),
        "the parent worker router must nest the child routes fn:\n{worker_router}"
    );
    let worker_handler =
        fs::read_to_string(worker_src.join(format!("api/{DOMAIN}/pay_run_handler.rs")))
            .expect("worker handler emits");
    assert!(
        worker_handler.contains("service_op_approve_authorize"),
        "the worker handler must carry the authorize fn:\n{worker_handler}"
    );
    assert!(
        worker_handler.contains(r#"if role == "api_key""#),
        "the api_key bypass must render in the worker handler:\n{worker_handler}"
    );
    // Issue #1109: the contained `addAnnotation` mounts on the ROOT and
    // inserts one row through the root's cornucopia adapter.
    assert!(
        worker_handler.contains("service_op_add_annotation")
            && worker_handler.contains(".add_annotations_item_in(&unit, parent_id, item"),
        "the contained add must call the root's one-row insert:\n{worker_handler}"
    );
    let child_handler =
        fs::read_to_string(worker_src.join(format!("api/{DOMAIN}/pay_run_line_handler.rs")))
            .expect("worker child handler emits");
    assert!(
        child_handler.contains("Path((parent_id, pay_run_line_id)): Path<(Uuid, Uuid)>"),
        "the child action handlers must bind the two-uuid tuple:\n{child_handler}"
    );
    assert!(
        child_handler.contains("find_by_id_scoped_in(&unit, pay_run_line_id, parent_id"),
        "the child record load must be parent-scoped in the worker crate:\n{child_handler}"
    );
    // Issue #692: the collection-level `add` loads the PARENT through the
    // same-domain query slot before the create (the worker AppState
    // carries only its own domain's slots, so the same-domain fact is
    // load-bearing for the compilation this gate proves). The parent
    // design's hand-built flags are auditable=false, so the load carries
    // no include-deleted argument.
    assert!(
        child_handler.contains(
            "state.compensation_pay_run_queries\n            .find_by_id_in(&unit, parent_id)"
        ),
        "the collection add must load the parent through the same-domain query \
         slot before its create:\n{child_handler}"
    );
    assert!(
        child_handler.contains("service_op_adjust"),
        "the child service op handler must emit:\n{child_handler}"
    );
    // Issue #1107: the root-guarded `addLine`/`saveLine` lock the parent row
    // on the unit's cornucopia connection (the typed client, the #964 rule)
    // and evaluate the guard over the loaded parent.
    for needle in [
        "crate::db_client::TypedClient::query_typed_opt(",
        "FOR SHARE",
        "tokio_postgres::types::Type::UUID",
        "root_record.name",
    ] {
        assert!(
            child_handler.contains(needle),
            "the root guard must carry `{needle}` in the worker crate:\n{child_handler}"
        );
    }
    // Issue #661: the aggregate child operations emit into the SAME child
    // handler — the collection-level `add` (create), the item-level `save`
    // (update) and `remove` (delete) — and must compile on both targets.
    for snake in ["add_line", "save_line", "remove_line"] {
        assert!(
            child_handler.contains(&format!("service_op_{snake}")),
            "the child action handler `{snake}` must emit:\n{child_handler}"
        );
    }
    assert!(
        child_handler.contains("CreatePayRunLineBody"),
        "the collection-level `add` must ride the create body extractor:\n{child_handler}"
    );
    assert!(
        worker_router.contains("\"/actions/add_line\""),
        "the worker child router must register the collection-level add:\n{worker_router}"
    );
    for required in [
        "workers/gateway/src/integration_catalog.rs",
        "workers/gateway/src/integration_router.rs",
        "workers/gateway/src/app_state.rs",
        // Issue #1094: the gateway serves `/auth/*` and `/api-keys`, so the
        // wasm32 gateway leg compiles those handlers too.
        "workers/gateway/src/auth_routes.rs",
        "workers/gateway/src/openapi.rs",
        "workers/Cargo.toml",
        "cornucopia-queries/Cargo.toml",
        "domain-types/Cargo.toml",
        "queries/compensation/pay_run.sql",
        "queries/compensation/pay_run_line.sql",
        "queries/compensation/compensation.sql",
        // Issue #781 P1: the scalar include target's own entity module.
        "workers/compensation/src/domain/compensation/compensation/dto_response.rs",
        "workers/compensation/src/domain/compensation/compensation/cornucopia_repository_impl.rs",
    ] {
        let path = output_dir.join(required);
        assert!(path.exists(), "missing generated file: {}", path.display());
    }
}

/// Issue #813: the contained child read must sit INSIDE `find_by_id`'s load
/// block. The row is read in an `if let` scrutinee, so the load's `?`
/// temporary lives to the end of the whole statement — a non-`Send` error
/// box is then held across the child read the success block awaits, and the
/// `#[async_trait]` future stops being `Send`. That is the shape the compile
/// phases (and mutation C) exist to arbitrate; this pin makes a fixture edit
/// that silently drops it name itself instead of hollowing the gate out.
fn assert_contained_child_read_crosses_the_find_by_id_load(output_dir: &Path) {
    let sql = fs::read_to_string(output_dir.join("queries").join(DOMAIN).join("pay_run.sql"))
        .expect("pay_run query SQL emits");
    for annotation in [
        "--! list_pay_run_pay_run_annotations (pay_run_id) : (id, text)",
        "--! list_pay_run_pay_run_annotations_batch (parent_ids) : (id, batch_parent_id, text)",
        "--! insert_pay_run_pay_run_annotations (",
        "--! delete_pay_run_pay_run_annotations (pay_run_id)",
    ] {
        assert!(
            sql.contains(annotation),
            "the contained child table's SQL must carry `{annotation}`:\n{sql}"
        );
    }

    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    let adapter = fs::read_to_string(
        worker_src.join("domain/compensation/pay_run/cornucopia_repository_impl.rs"),
    )
    .expect("pay_run cornucopia repository emits");
    let find_by_id = adapter_method(&adapter, "find_by_id");

    let load =
        "if let Some(row) = pay_run::get_pay_run().bind(db, &id).opt().await.map_err(db_err)? {";
    let load_at = find_by_id.find(load).unwrap_or_else(|| {
        panic!("`find_by_id` must load its row in an `if let` scrutinee:\n{find_by_id}")
    });
    // Issue #997: the read is the batched statement keyed on the loaded row.
    let child_read = "pay_run::list_pay_run_pay_run_annotations_batch().bind(db, &hydrate_ids).all().await.map_err(db_err)?;";
    let child_at = find_by_id.find(child_read).unwrap_or_else(|| {
        panic!("`find_by_id` must read the contained child collection:\n{find_by_id}")
    });
    let else_at = find_by_id[load_at..]
        .find("} else {")
        .unwrap_or_else(|| panic!("the load block must close with an else arm:\n{find_by_id}"));
    assert!(
        load_at < child_at && child_at < load_at + else_at,
        "the child read must be awaited INSIDE the load's success block — the \
         `?` temporary then crosses its `.await`:\n{find_by_id}"
    );
}

/// One trait method of the emitted adapter, from its signature line through
/// its closing brace (a `\n    }\n` at method indentation — the body is
/// indented deeper).
fn adapter_method(adapter: &str, method: &str) -> String {
    let start = adapter
        .find(&format!("    async fn {method}("))
        .unwrap_or_else(|| panic!("the adapter must emit `{method}`:\n{adapter}"));
    let rest = &adapter[start..];
    let end = rest
        .find("\n    }\n")
        .unwrap_or_else(|| panic!("`{method}` must close:\n{rest}"));
    rest[..end + "\n    }".len()].to_string()
}

/// Issue #781 P1: the cornucopia `?include=` hydration plane must be WIRED
/// into the worker tree before the compile phases mean anything — SQL,
/// adapter, query wrappers and handler call sites are four files that have to
/// agree on names and types. The compile is the arbiter of the types; these
/// pins make a silently dropped shape name itself.
///
/// Both implemented shapes ride the fixture: the reverse-FK collection
/// (`pay_run_line` — the child's config `parent_ref` FK) and the scalar FK
/// (`compensation` — a same-domain `refers`, since the workers topology
/// drops cross-domain includes).
fn assert_include_surface(output_dir: &Path) {
    let sql = fs::read_to_string(output_dir.join("queries").join(DOMAIN).join("pay_run.sql"))
        .expect("pay_run query SQL emits");
    for name in [
        "include_pay_run_line_for_pay_run",
        "include_pay_run_line_batch_for_pay_run",
        "include_compensation_for_pay_run",
        "include_compensation_batch_for_pay_run",
    ] {
        assert!(
            sql.contains(&format!("--! {name} ")),
            "the worker's include SQL must carry `--! {name}`:\n{sql}"
        );
    }

    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    let adapter = fs::read_to_string(
        worker_src.join("domain/compensation/pay_run/cornucopia_repository_impl.rs"),
    )
    .expect("pay_run cornucopia repository emits");
    for call in [
        "pay_run::include_pay_run_line_for_pay_run()",
        "pay_run::include_pay_run_line_batch_for_pay_run()",
        "pay_run::include_compensation_for_pay_run()",
        "pay_run::include_compensation_batch_for_pay_run()",
    ] {
        assert!(
            adapter.contains(call),
            "the include adapter must call `{call}`:\n{adapter}"
        );
    }

    let queries = fs::read_to_string(worker_src.join("domain/compensation/pay_run/query.rs"))
        .expect("pay_run query handler emits");
    for method in [
        "fetch_pay_run_line_for_pay_run",
        "fetch_pay_run_line_batch_for_pay_run",
        "fetch_compensation_for_pay_run",
        "fetch_compensation_batch_for_pay_run",
    ] {
        assert!(
            queries.contains(&format!("pub async fn {method}(")),
            "the worker query handler must carry `{method}`:\n{queries}"
        );
    }
    for shape in [
        "Result<Vec<PayRunLineResponse>, CompensationError>",
        "Result<std::collections::HashMap<Uuid, Vec<PayRunLineResponse>>, CompensationError>",
        "Result<Option<CompensationResponse>, CompensationError>",
        "Result<std::collections::HashMap<Uuid, Option<CompensationResponse>>, CompensationError>",
    ] {
        assert!(
            queries.contains(shape),
            "the include wrapper's return shape `{shape}` must emit:\n{queries}"
        );
    }
    assert!(
        queries.contains("let tx = db.begin(crate::uow::Session::new(api_key_id, organization_id, user_id, role, Uuid::new_v4()))")
            && queries.contains("pub async fn fetch_pay_run_line_for_pay_run_in(&self, tx: &crate::uow::Tx<'_>, "),
        "every include wrapper opens its own unit and has a unit-of-work twin (issue #1086):\n{queries}"
    );

    let handler = fs::read_to_string(worker_src.join(format!("api/{DOMAIN}/pay_run_handler.rs")))
        .expect("pay_run handler emits");
    for call in [
        "included.pay_run_line = Some(state.compensation_pay_run_queries.fetch_pay_run_line_for_pay_run_in(&unit, id)",
        "included.compensation = state.compensation_pay_run_queries.fetch_compensation_for_pay_run_in(&unit, id)",
        "fetch_pay_run_line_batch_for_pay_run_in(&unit, &ids)",
        "fetch_compensation_batch_for_pay_run_in(&unit, &ids)",
    ] {
        assert!(
            handler.contains(call),
            "the worker handler must hydrate `{call}`:\n{handler}"
        );
    }
}

// ── Replace the generated cornucopia-queries skeleton with the stub ──
// (see module doc): no live-Postgres codegen, same trait surface plus
// the fixture's query modules.
fn install_cornucopia_stub(output_dir: &Path) {
    let queries_dir = output_dir.join("cornucopia-queries");
    fs::write(
        queries_dir.join("Cargo.toml"),
        cornucopia_queries_stub::CARGO_TOML,
    )
    .unwrap();
    fs::write(
        queries_dir.join("build.rs"),
        cornucopia_queries_stub::BUILD_RS,
    )
    .unwrap();
    fs::write(
        queries_dir.join("src").join("lib.rs"),
        format!("{}\npub mod queries;\n", cornucopia_queries_stub::LIB_RS),
    )
    .unwrap();
    fs::write(queries_dir.join("src").join("queries.rs"), QUERIES_RS).unwrap();
}

// ── Tripwire: the stub's function set is pinned to the emitted SQL ──
fn assert_stub_tripwire(output_dir: &Path) {
    let sql_fns = emitted_query_fns(output_dir);
    let stub_fns = stub_query_fns();
    assert_eq!(
        sql_fns, stub_fns,
        "the stub query surface must cover EXACTLY the emitted `--!` annotations \
         (update QUERIES_RS when the fixture or the SQL emitter changes)"
    );
}

/// Operations whose request body has no fixed shape.
const FREE_FORM_BODIES: openapi_rules::Exceptions<'_> = &[(
    "_action_calculate",
    "its body is hand-written and reads whatever it likes",
)];

/// What an SDK user writes against the document: the envelope, a save
/// operation and a checked-SQL read, each with a misuse the types refuse.
const CLIENT_TS: &str = r#"
import createClient from "openapi-fetch";
import type { paths } from "./types";

const api = createClient<paths>({ baseUrl: "https://api.example.test" });
const id = "00000000-0000-0000-0000-000000000000";

export async function read(): Promise<string> {
  const { data, error } = await api.GET("{read}", { params: { path: { pay_run_id: id } } });
  if (error) {
    return error.error.message;
  }
  const correlation: string = data.meta.correlation_id;
  // @ts-expect-error the record is inside the envelope
  data.name;
  return data.data.name + correlation;
}

export async function list(): Promise<string[]> {
  const { data } = await api.GET("{list}", { params: { query: {} } });
  const total: number = data?.total ?? 0;
  return total > 0 ? data!.data.map((row) => row.name) : [];
}

export async function save(): Promise<string | undefined> {
  const { data } = await api.POST("{save}", {
    params: { path: { pay_run_id: id } },
    body: { name: "March" },
  });
  // The body is optional.
  await api.POST("{save}", { params: { path: { pay_run_id: id } } });
  // @ts-expect-error a name is text
  await api.POST("{save}", { params: { path: { pay_run_id: id } }, body: { name: 5 } });
  return data?.data.name;
}

type Overrides = NonNullable<
  NonNullable<paths["{preview}"]["post"]["requestBody"]>["content"]["application/json"]
>;
// Every override has a type: a member typed `unknown` wants `never` here.
export const typed: {
  [K in keyof Overrides]-?: unknown extends Overrides[K] ? never : true;
} = { name: true };

export async function preview(): Promise<string | undefined> {
  const { data } = await api.POST("{preview}", {
    params: { path: { pay_run_id: id } },
    body: { name: "March" },
  });
  // @ts-expect-error a name is text
  await api.POST("{preview}", { params: { path: { pay_run_id: id } }, body: { name: 5 } });
  // @ts-expect-error the read model's parameter is never null
  await api.POST("{preview}", { params: { path: { pay_run_id: id } }, body: { name: null } });
  return data?.data.notes;
}

export async function checkedSql(): Promise<string[]> {
  const { data } = await api.POST("{sql}", { body: { prefix: "M%" } });
  // @ts-expect-error `prefix` is required
  await api.POST("{sql}", { body: {} });
  return data?.data.map((row) => row.label) ?? [];
}
"#;

/// Issue #1130: runs the emitted dump crate and compares the document it
/// writes, and the one the compiled gateway then serves, with the routes the
/// emitted routers mount.
fn assert_openapi_document(output_dir: &Path) {
    let workers = output_dir.join("workers");
    let document_path = workers.join("gateway/openapi.json");
    assert!(
        !fs::read_to_string(&document_path)
            .unwrap()
            .contains("\"paths\""),
        "generation leaves a placeholder"
    );
    let dump = cargo_check(&["run", "-p", OPENAPI_CRATE]);
    assert_check_green("the OpenAPI dump", &dump);
    let document: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&document_path).unwrap()).unwrap();

    let worker = workers.join(DOMAIN);
    let domain = mounted_routes::domain_routes(&worker, DOMAIN);
    let mut mounted = domain.clone();
    mounted.extend(mounted_routes::router_routes(
        &worker.join("src/webhook_router.rs"),
        "webhook_routes",
        "/api/v1/webhooks",
    ));
    mounted.remove(&mounted_routes::operation(
        "post",
        "/api/v1/webhooks/_dispatch",
    ));
    for (file, name) in [
        ("auth_routes.rs", "auth_routes"),
        ("integration_router.rs", "integration_router"),
    ] {
        mounted.extend(mounted_routes::router_routes(
            &workers.join("gateway/src").join(file),
            name,
            "",
        ));
    }
    assert!(mounted.len() > 40, "{mounted:?}");
    assert_eq!(mounted_routes::document_operations(&document), mounted);
    assert_eq!(
        document["info"]["description"],
        "Staff and \"pay\".\nFor developers."
    );
    assert_eq!(document["info"]["contact"]["email"], "help@example.com");
    assert_eq!(document["info"]["license"]["name"], "Proprietary");
    assert_eq!(
        document["servers"],
        serde_json::json!([{ "url": "https://api.example.com" }])
    );
    let schemas = document["components"]["schemas"].as_object().unwrap();
    assert!(
        schemas.contains_key("PayRunResponse") && schemas.contains_key("WhoamiResponse"),
        "{:?}",
        schemas.keys().collect::<Vec<_>>()
    );
    let text = document.to_string();
    for reference in text.split("#/components/schemas/").skip(1) {
        let name = &reference[..reference.find('"').unwrap()];
        assert!(schemas.contains_key(name), "`{name}` is not defined");
    }

    let broken = openapi_rules::violations(&document, FREE_FORM_BODIES);
    assert!(broken.is_empty(), "{}", broken.join("\n"));

    let client = [
        ("{read}", "compensation_pay_run_get_by_id"),
        ("{list}", "compensation_pay_run_list"),
        ("{save}", "compensation_pay_run_action_annotate"),
        ("{sql}", "compensation_pay_run_action_labels"),
        ("{preview}", "compensation_pay_run_action_preview_grade"),
    ]
    .into_iter()
    .fold(CLIENT_TS.to_string(), |client, (slot, id)| {
        client.replace(slot, openapi_client::path_of(&document, id))
    });
    openapi_client::assert_typechecks(&output_dir.join("ts-client"), &document_path, &client);

    // The gateway embeds the file, so it is built after the dump.
    let built = cargo_check(&["build", "-p", GATEWAY_CRATE]);
    assert_check_green("the native gateway", &built);
    let gateway = NativeGateway::start(true);
    assert_eq!(gateway.get("/api-docs/openapi.json"), document);
    let one = gateway.get(&format!("/api-docs/{DOMAIN}/openapi.json"));
    assert_eq!(mounted_routes::document_operations(&one), domain);
    assert_eq!(
        gateway.get("/api-docs/nowhere/openapi.json")["error"]["code"],
        "NOT_FOUND"
    );
    drop(gateway);

    // A deployment without the domain's worker lists none of its routes.
    let gateway = NativeGateway::start(false);
    let left = mounted_routes::document_operations(&gateway.get("/api-docs/openapi.json"));
    assert!(
        !left.is_empty()
            && left
                .iter()
                .all(|(_, path)| !path.contains(DOMAIN) && !path.contains("/webhooks/")),
        "{left:?}"
    );
}

/// The compiled gateway on a free port, stopped when dropped.
struct NativeGateway {
    process: std::process::Child,
    port: u16,
}

impl NativeGateway {
    fn start(with_domain: bool) -> Self {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut command = Command::new(gate_target_dir().join("debug").join(GATEWAY_CRATE));
        command
            .env("BIND_ADDR", format!("127.0.0.1:{port}"))
            .env_remove("DATABASE_URL")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if with_domain {
            command.env("GATEWAY_UPSTREAM_COMPENSATION", "http://127.0.0.1:9");
        }
        let gateway = Self {
            process: command.spawn().expect("the gateway starts"),
            port,
        };
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                return gateway;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("the gateway never listened on {port}");
    }

    fn get(&self, path: &str) -> serde_json::Value {
        let output = Command::new("curl")
            .args(["-s", "--max-time", "30"])
            .arg(format!("http://127.0.0.1:{}{path}", self.port))
            .output()
            .expect("curl");
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{path}: {e}: {}", String::from_utf8_lossy(&output.stdout)))
    }
}

impl Drop for NativeGateway {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

#[tokio::test]
#[ignore = "compiles a generated workers workspace for native + wasm32: downloads crates.io deps, ~3-6 min cold (needs the wasm32-unknown-unknown target)"]
async fn generated_worker_wasm_check_is_in_ci() {
    let _tree = TREE_LOCK.lock().await;
    // ── Fixture: workers topology + extension points, cornucopia provider ──
    let mock = build_worker_fixture().await;
    let config = worker_domain_config();
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = template_engine::create_tera(&template_dir).unwrap();

    let root = tree_root();
    let _ = fs::remove_dir_all(&root);
    let output_dir = root.join("app");
    let domain_types_base = output_dir.join("domain-types");
    let hooks_tmp = root.join("hooks");
    fs::create_dir_all(&hooks_tmp).unwrap();

    let ext = worker_extension_points();
    let repo = repo_root();
    let project = worker_project_config(&repo);
    let plan = worker_build_plan();

    let report =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            integration_manifests: None,
            db: &mock,
            config: &config,
            output_dir: &output_dir,
            tera: &tera,
            ui_overrides: &Default::default(),
            ui_domains: &Default::default(),
            schema_base_dir: Path::new(""),
            domain_types_base: Some(&domain_types_base),
            hooks_base: Some(&hooks_tmp),
            ext_points: Some(&ext),
            seed_config: None,
            build_plan: Some(&plan),
            profile_name: "default",
            ifml_frameworks: vec![],
            ifml_components: None,
            ux_rules: None,
            project_config: Some(&project),
            emdash_plugins: None,
            domain_config_dir: None,
        })
        .await
        .unwrap();
    assert!(
        !report.has_errors(),
        "generation should succeed: {}",
        report.summary()
    );

    assert_generated_surface(&output_dir);
    assert_include_surface(&output_dir);
    assert_contained_child_read_crosses_the_find_by_id_load(&output_dir);
    assert_staging_wrangler(&output_dir);

    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    write_scoped_manual_impl(&worker_src);

    install_cornucopia_stub(&output_dir);
    assert_stub_tripwire(&output_dir);

    // ── Phase 1: native-green first (whole package: lib + bin) ──────────
    // The bin target is where the #537 module-gap class (worker_main's
    // `mod` list drifting from worker_lib's) manifests as E0433.
    let native = cargo_check(&["check", "-p", WORKER_CRATE]);
    assert_check_green("native whole-package worker", &native);

    // ── Phase 2: wasm-green, domain worker lib ──────────────────────────
    // Mirrors `worker-build --no-default-features --features
    // cloudflare-worker` (the lib is what worker-build compiles). The
    // domain-types / codegraph-workflow / codegraph-type-contracts deps
    // compile for wasm32 as part of this check.
    let wasm_worker = cargo_check(&[
        "check",
        "--lib",
        "-p",
        WORKER_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    assert_check_green("wasm32 domain worker lib", &wasm_worker);

    // ── Phase 3: wasm-green, gateway lib ────────────────────────────────
    let wasm_gateway = cargo_check(&[
        "check",
        "--lib",
        "-p",
        GATEWAY_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    assert_check_green("wasm32 gateway lib", &wasm_gateway);

    assert_openapi_document(&output_dir);

    // ── Phase 4: mutation A — revert the #537 event-loop bridge ─────────
    // Awaiting the wasm fetch leg directly poisons `notify`'s `Send`, so
    // every covered handler future is `!Send` and axum's `Handler` bound
    // refuses the router — the exact consumer failure this gate exists
    // for. The check must REJECT the mutated tree. (Since #1087 the bridge
    // is awaited over a oneshot, never detached.)
    const SPAWN_BLOCK: &str = "wasm_bindgen_futures::spawn_local(async move {\n                    this.post_event(&target_url, &payload, &installation_id, signing_secret.as_deref())\n                        .await;\n                    let _ = done_tx.send(());\n                });";
    let dispatch_path = worker_src.join("integration_dispatch.rs");
    let dispatch_original = fs::read_to_string(&dispatch_path).unwrap();
    assert!(
        dispatch_original.contains(SPAWN_BLOCK),
        "mutation A prerequisite: the #537/#1087 event-loop bridge must be \
         present in the emitted integration_dispatch.rs (the dispatcher.tera \
         shape moved — update SPAWN_BLOCK)"
    );
    let dispatch_mutated = dispatch_original.replacen(
        SPAWN_BLOCK,
        "(async move {\n                    this.post_event(&target_url, &payload, &installation_id, signing_secret.as_deref())\n                        .await;\n                    let _ = done_tx.send(());\n                })\n                .await;",
        1,
    );
    assert_ne!(
        dispatch_mutated, dispatch_original,
        "mutation A surgery must change the emitted dispatch"
    );
    fs::write(&dispatch_path, &dispatch_mutated).unwrap();
    let wasm_mutated = cargo_check(&[
        "check",
        "--lib",
        "-p",
        WORKER_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    // Since issue #1086 the post-commit notification is queued on the unit
    // (`Tx::after_commit` requires `Send`), so the non-`Send` future is
    // refused there, before axum's `Handler` bound sees it.
    assert_check_red(
        "wasm32 with the #536 break re-introduced",
        "cannot be sent between threads safely",
        &wasm_mutated,
    );
    fs::write(&dispatch_path, &dispatch_original).unwrap();

    // ── Phase 5: mutation B — the #537 module-gap class ─────────────────
    // Removing `pub mod integration_dispatch;` from the emitted lib.rs (the
    // one module tree: the binary drives the lib and declares none) leaves
    // the command module referencing a crate path that no longer resolves:
    // E0433 on the native whole-package check.
    let lib_path = worker_src.join("lib.rs");
    let lib_original = fs::read_to_string(&lib_path).unwrap();
    assert!(
        lib_original.contains("pub mod integration_dispatch;"),
        "mutation B prerequisite: the emitted lib.rs must declare \
         `pub mod integration_dispatch;` (the #537 fix)"
    );
    let lib_mutated = lib_original.replace("pub mod integration_dispatch;\n", "");
    assert_ne!(
        lib_mutated, lib_original,
        "mutation B surgery must change the emitted lib.rs"
    );
    fs::write(&lib_path, &lib_mutated).unwrap();
    let native_mutated = cargo_check(&["check", "-p", WORKER_CRATE]);
    assert_check_red(
        "native whole-package with the #537 module gap re-introduced",
        "E0433",
        &native_mutated,
    );
    fs::write(&lib_path, &lib_original).unwrap();

    // ── Phase 6: mutation C — the #813 non-Send error box re-introduced ─
    // PR #811 mapped the cornucopia adapter's errors to
    // `Box<dyn std::error::Error>` (no `Send + Sync`) and every native check
    // stayed green, because the fixture's root entity had no contained
    // child: `find_by_id` loads its row in an `if let` scrutinee, so the
    // load's `?` temporary lives to the end of the statement, and only a
    // contained child collection makes the success block `.await` inside
    // that scope. The future stops being `Send` and `#[async_trait]`'s
    // `Pin<Box<dyn Future + Send>>` cast fails — the failure that reached a
    // consumer's workers workspace (issue #813). Re-create the pre-#813
    // emission (trait + adapter agree on the non-Send box, so nothing else
    // is ill-typed) and the check must REJECT it.
    let domain_src = worker_src.join("domain").join(DOMAIN).join("pay_run");
    let trait_path = domain_src.join("repository.rs");
    let adapter_path = domain_src.join("cornucopia_repository_impl.rs");
    let trait_original = fs::read_to_string(&trait_path).unwrap();
    let adapter_original = fs::read_to_string(&adapter_path).unwrap();
    let re_introduce_non_send_box = |source: &str, what: &str| {
        let mutated = source.replace(
            "Box<dyn std::error::Error + Send + Sync>",
            "Box<dyn std::error::Error>",
        );
        assert!(
            mutated != source,
            "mutation C prerequisite: the emitted {what} must spell the Send + Sync error box"
        );
        mutated
    };
    fs::write(
        &trait_path,
        re_introduce_non_send_box(&trait_original, "repository trait"),
    )
    .unwrap();
    fs::write(
        &adapter_path,
        re_introduce_non_send_box(&adapter_original, "cornucopia adapter"),
    )
    .unwrap();
    let native_mutated = cargo_check(&["check", "-p", WORKER_CRATE]);
    assert_check_red(
        "native whole-package with the #813 non-Send error box re-introduced",
        "future cannot be sent between threads safely",
        &native_mutated,
    );
    fs::write(&trait_path, &trait_original).unwrap();
    fs::write(&adapter_path, &adapter_original).unwrap();
}

/// Issue #635: the `api_key_mode = "agent"` plane compiles in the
/// cornucopia worker — natively AND on wasm32. The cornucopia session
/// bundle gains the `app.session_kind` bind (a 14-parameter execute on the
/// command plane, 12 on the query plane), and the capability-gated action's
/// authorize fn renders the `"api_key"` arm instead of the bypass. Green
/// checks only (the mutation teeth live on the bypass leg above).
#[tokio::test]
#[ignore = "compiles a generated workers workspace for native + wasm32: downloads crates.io deps, ~3-6 min cold (needs the wasm32-unknown-unknown target)"]
async fn generated_worker_in_api_key_agent_mode_checks() {
    check_worker_in_api_key_mode(codegraph::profile::ApiKeyMode::Agent).await;
}

/// Issue #857: the same worker in `per_key` mode. The worker middleware
/// verifies through `verify_api_key_context` and carries the delegated
/// (creator) branch beside the agent arm; both must compile natively AND
/// for `wasm32-unknown-unknown`.
#[tokio::test]
#[ignore = "compiles a generated workers workspace for native + wasm32: downloads crates.io deps, ~3-6 min cold (needs the wasm32-unknown-unknown target)"]
async fn generated_worker_in_api_key_per_key_mode_checks() {
    check_worker_in_api_key_mode(codegraph::profile::ApiKeyMode::PerKey).await;
}

async fn check_worker_in_api_key_mode(mode: codegraph::profile::ApiKeyMode) {
    let _tree = TREE_LOCK.lock().await;
    let mock = build_worker_fixture().await;
    let config = worker_domain_config();
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = template_engine::create_tera(&template_dir).unwrap();

    let root = tree_root();
    let _ = fs::remove_dir_all(&root);
    let output_dir = root.join("app");
    let domain_types_base = output_dir.join("domain-types");
    let hooks_tmp = root.join("hooks");
    fs::create_dir_all(&hooks_tmp).unwrap();

    let ext = worker_extension_points();
    let repo = repo_root();
    let mut project = worker_project_config(&repo);
    project.codegen.api_key_mode = mode;
    let mut plan = worker_build_plan();
    plan.api_key_authz.mode = mode;

    let report =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            integration_manifests: None,
            db: &mock,
            config: &config,
            output_dir: &output_dir,
            tera: &tera,
            ui_overrides: &Default::default(),
            ui_domains: &Default::default(),
            schema_base_dir: Path::new(""),
            domain_types_base: Some(&domain_types_base),
            hooks_base: Some(&hooks_tmp),
            ext_points: Some(&ext),
            seed_config: None,
            build_plan: Some(&plan),
            profile_name: "default",
            ifml_frameworks: vec![],
            ifml_components: None,
            ux_rules: None,
            project_config: Some(&project),
            emdash_plugins: None,
            domain_config_dir: None,
        })
        .await
        .unwrap();
    assert!(
        !report.has_errors(),
        "generation should succeed: {}",
        report.summary()
    );

    // The agent plane is on disk before the build spend.
    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    let mut bundles = 0;
    let mut stack = vec![worker_src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(text) = fs::read_to_string(&path)
                && text.contains("async fn set_rls_session_vars")
            {
                assert!(
                    text.contains("&\"app.session_kind\""),
                    "{} must bind app.session_kind",
                    path.display()
                );
                bundles += 1;
            }
        }
    }
    assert!(bundles > 0, "no cornucopia session bundle emitted");
    if mode == codegraph::profile::ApiKeyMode::PerKey {
        let middleware = fs::read_to_string(worker_src.join("middleware.rs")).unwrap();
        assert!(
            middleware.contains("verify_api_key_context"),
            "per_key workers verify through the creator-aware function"
        );
    }

    install_cornucopia_stub(&output_dir);
    assert_stub_tripwire(&output_dir);

    let native = cargo_check(&["check", "-p", WORKER_CRATE]);
    assert_check_green(
        &format!("native whole-package worker ({} mode)", mode.as_str()),
        &native,
    );
    let wasm_worker = cargo_check(&[
        "check",
        "--lib",
        "-p",
        WORKER_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    assert_check_green(
        &format!("wasm32 domain worker lib ({} mode)", mode.as_str()),
        &wasm_worker,
    );
}

/// Issue #543 (the #551 pin for the Cloudflare Queues transport): the same
/// worker fixture plus a `.evt` model whose channel binds Cloudflare Queues.
/// The emitted events plane — the `EventSink` publish leg (wasm32:
/// `env.queue(..).send` on the worker event loop; native: inline dispatch),
/// the typed consumers, and the worker's `#[event(queue)]` envelope dispatch
/// — must compile natively AND for `wasm32-unknown-unknown`.
#[tokio::test]
#[ignore = "compiles a generated workers workspace for native + wasm32: downloads crates.io deps, ~3-6 min cold (needs the wasm32-unknown-unknown target)"]
async fn generated_worker_with_cloudflare_event_queues_checks() {
    use codegraph_core::traits::GraphIngestor;
    use codegraph_core::types::{
        EvtChannelNode, EvtEventField, EvtEventNode, EvtModelGraph, EvtSubscriptionNode,
    };

    let _tree = TREE_LOCK.lock().await;
    let mock = build_worker_fixture().await;
    // The channel is named like the worker's domain, so the placement's
    // tier 1 makes that worker the queue's one consumer.
    mock.ingest_evt_model(&EvtModelGraph {
        source_path: "compensation.evt".to_string(),
        events: vec![EvtEventNode {
            source_path: "compensation.evt".to_string(),
            name: "CompensationReviewed".to_string(),
            version: Some("1.0.0".to_string()),
            fields: vec![EvtEventField {
                name: "note".to_string(),
                type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                resolved_title: None,
                datatype: None,
            }],
            cloud_events: None,
            ordinal: 0,
        }],
        channels: vec![EvtChannelNode {
            source_path: "compensation.evt".to_string(),
            name: DOMAIN.to_string(),
            publishes: vec!["CompensationReviewed".to_string()],
            scope: None,
            ordinal: 0,
        }],
        subscriptions: vec![EvtSubscriptionNode {
            source_path: "compensation.evt".to_string(),
            name: "reviews".to_string(),
            events: vec!["CompensationReviewed".to_string()],
            consumer: "review-auditor".to_string(),
            when: None,
            delivery: None,
            ordinal: 0,
        }],
    })
    .await
    .unwrap();
    let config = worker_domain_config();
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = template_engine::create_tera(&template_dir).unwrap();

    let root = tree_root();
    let _ = fs::remove_dir_all(&root);
    let output_dir = root.join("app");
    let domain_types_base = output_dir.join("domain-types");
    let hooks_tmp = root.join("hooks");
    fs::create_dir_all(&hooks_tmp).unwrap();

    let ext = worker_extension_points();
    let repo = repo_root();
    let mut project = worker_project_config(&repo);
    project.codegen.events_transport = "cloudflare_queues".to_string();
    let mut plan = worker_build_plan();
    plan.events_transport = codegraph::generate::events::EventsTransport::CloudflareQueues;

    let report =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            integration_manifests: None,
            db: &mock,
            config: &config,
            output_dir: &output_dir,
            tera: &tera,
            ui_overrides: &Default::default(),
            ui_domains: &Default::default(),
            schema_base_dir: Path::new(""),
            domain_types_base: Some(&domain_types_base),
            hooks_base: Some(&hooks_tmp),
            ext_points: Some(&ext),
            seed_config: None,
            build_plan: Some(&plan),
            profile_name: "default",
            ifml_frameworks: vec![],
            ifml_components: None,
            ux_rules: None,
            project_config: Some(&project),
            emdash_plugins: None,
            domain_config_dir: None,
        })
        .await
        .unwrap();
    assert!(
        !report.has_errors(),
        "generation should succeed: {}",
        report.summary()
    );

    // The Cloudflare surface is on disk before the build spend.
    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    let emit = fs::read_to_string(worker_src.join("events/emit.rs")).unwrap();
    assert!(emit.contains("pub struct EventSink"), "{emit}");
    assert!(!emit.contains("pgmq.send"), "{emit}");
    let worker = fs::read_to_string(worker_src.join("worker.rs")).unwrap();
    assert!(
        worker.contains("MessageBatch<serde_json::Value>"),
        "{worker}"
    );

    install_cornucopia_stub(&output_dir);
    assert_stub_tripwire(&output_dir);

    let native = cargo_check(&["check", "-p", WORKER_CRATE]);
    assert_check_green("native whole-package worker (cloudflare queues)", &native);
    let wasm_worker = cargo_check(&[
        "check",
        "--lib",
        "-p",
        WORKER_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    assert_check_green("wasm32 domain worker lib (cloudflare queues)", &wasm_worker);
}

// ── Statement functions (issue #1091) ────────────────────────────────────

/// The served tables per statement function, read from the emitted `--!`
/// annotations.
#[derive(Clone, Copy)]
struct StubTables<'a> {
    cg_tables: &'a [String],
    list_tables: &'a [String],
    scoped_tables: &'a [String],
    search_tables: &'a [String],
    update_tables: &'a [String],
    create_tables: &'a [(String, bool)],
    delete_tables: &'a [String],
    gathers: &'a [(String, String)],
    /// The gathers of many records, and the tables with such an op.
    gathers_all: &'a [(String, String)],
    many_tables: &'a [String],
}

/// The stub surface the flag-on worker adds: per `cg_get_{t}` query its
/// constructor + bind + `.one()` (the JSON aggregate), inserted into module
/// `{t}`; the row structs derive `Deserialize` (the real cornucopia row
/// structs do, `derive-traits` in `cornucopia.toml`).
fn statement_fns_queries_rs(tables: &StubTables<'_>) -> String {
    let StubTables {
        cg_tables,
        list_tables,
        scoped_tables,
        search_tables,
        update_tables,
        create_tables,
        delete_tables,
        gathers,
        gathers_all,
        many_tables,
    } = *tables;
    // What a service op loads (issue #1091 Phase 3), of one record or of many:
    // (module, query, many).
    let one = gathers
        .iter()
        .map(|(table, op)| (table.clone(), format!("cg_gather_{table}_{op}"), false));
    let all = gathers_all
        .iter()
        .map(|(table, op)| (table.clone(), format!("cg_gathers_{table}_{op}"), true));
    let gets = many_tables
        .iter()
        .map(|table| (table.clone(), format!("cg_gets_{table}"), true));
    let loads: Vec<(String, String, bool)> = one.chain(all).chain(gets).collect();
    let mut text = QUERIES_RS.replace("#[derive(Debug)]", "#[derive(Debug, serde::Deserialize)]");
    // (query, struct stem, bind parameters, `one()` result) per stub.
    let mut extra: Vec<(String, String, String, &str)> = Vec::new();
    for table in scoped_tables {
        extra.push((
            table.clone(),
            "CgGetScoped".to_string(),
            "_session: &'a S, _id: &'a uuid::Uuid, _parent_id: &'a uuid::Uuid, _include_deleted: &'a bool"
                .to_string(),
            "Option<serde_json::Value>",
        ));
    }
    for table in search_tables {
        extra.push((
            table.clone(),
            "CgSearch".to_string(),
            "_session: &'a S, _q: &'a String, _page_size: &'a i64, _offset: &'a i64, _include_deleted: &'a bool"
                .to_string(),
            "serde_json::Value",
        ));
    }
    for table in update_tables {
        extra.push((
            table.clone(),
            "CgUpdate".to_string(),
            "_session: &'a S, _id: &'a uuid::Uuid, _patch: &'a String, _previous: &'a bool"
                .to_string(),
            "Option<serde_json::Value>",
        ));
    }
    for (table, parent) in create_tables {
        let parent = if *parent {
            ", _parent_id: &'a uuid::Uuid"
        } else {
            ""
        };
        extra.push((
            table.clone(),
            "CgCreate".to_string(),
            format!("_session: &'a S, _body: &'a String{parent}"),
            "Option<serde_json::Value>",
        ));
        extra.push((
            table.clone(),
            "CgBulkCreate".to_string(),
            format!("_session: &'a S, _items: &'a String{parent}"),
            "serde_json::Value",
        ));
    }
    for table in many_tables {
        extra.push((
            table.clone(),
            "CgBulkUpdate".to_string(),
            "_session: &'a S, _items: &'a String".to_string(),
            "serde_json::Value",
        ));
    }
    for table in delete_tables {
        extra.push((
            table.clone(),
            "CgDelete".to_string(),
            "_session: &'a S, _id: &'a uuid::Uuid".to_string(),
            "serde_json::Value",
        ));
    }
    for (table, stem, params, result) in &extra {
        let pascal = codegraph_naming::to_pascal_case(table);
        let func = codegraph_naming::to_snake_case(stem);
        let marker = format!("    pub mod {table} {{\n");
        // Real cornucopia names a row struct per query; this stub's scoped
        // query reuses the `get` row, so the scoped name is an alias.
        let alias = if stem == "CgGetScoped"
            && !text.contains(&format!("pub struct Get{pascal}Scoped {{"))
        {
            format!("        pub type Get{pascal}Scoped = Get{pascal};\n")
        } else {
            String::new()
        };
        let items = format!(
            "{alias}        pub struct {stem}{pascal}Stmt;\n\
             \x20       pub fn {func}_{table}() -> {stem}{pascal}Stmt {{\n\
             \x20           {stem}{pascal}Stmt\n\
             \x20       }}\n\
             \x20       pub struct {stem}{pascal}Query<'c, C: crate::client::GenericClient> {{\n\
             \x20           _marker: std::marker::PhantomData<&'c C>,\n\
             \x20       }}\n\
             \x20       impl {stem}{pascal}Stmt {{\n\
             \x20           #[allow(clippy::too_many_arguments)]\n\
             \x20           pub fn bind<'c, 'a, C: crate::client::GenericClient, S: ?Sized>(&self, _client: &'c C, {params}) -> {stem}{pascal}Query<'c, C> {{\n\
             \x20               {stem}{pascal}Query {{ _marker: std::marker::PhantomData }}\n\
             \x20           }}\n\
             \x20       }}\n\
             \x20       impl<'c, C: crate::client::GenericClient> {stem}{pascal}Query<'c, C> {{\n\
             \x20           pub async fn one(&self) -> Result<{result}, tokio_postgres::Error> {{\n\
             \x20               unreachable!(\"check stub never executes\")\n\
             \x20           }}\n\
             \x20       }}\n"
        );
        assert!(
            text.contains(&marker),
            "the stub has no `{table}` query module"
        );
        text = text.replacen(&marker, &format!("{marker}{items}"), 1);
    }
    for (table, name, many) in &loads {
        let stem = codegraph_naming::to_pascal_case(name);
        let (param, method, result) = if *many {
            ("_ids: &'a String", "all", "Vec<Option<serde_json::Value>>")
        } else {
            ("_id: &'a uuid::Uuid", "one", "Option<serde_json::Value>")
        };
        let marker = format!("    pub mod {table} {{\n");
        let items = format!(
            "        pub struct {stem}Stmt;\n\
             \x20       pub fn {name}() -> {stem}Stmt {{\n\
             \x20           {stem}Stmt\n\
             \x20       }}\n\
             \x20       pub struct {stem}Query<'c, C: crate::client::GenericClient> {{\n\
             \x20           _marker: std::marker::PhantomData<&'c C>,\n\
             \x20       }}\n\
             \x20       impl {stem}Stmt {{\n\
             \x20           pub fn bind<'c, 'a, C: crate::client::GenericClient, S: ?Sized>(&self, _client: &'c C, _session: &'a S, {param}) -> {stem}Query<'c, C> {{\n\
             \x20               {stem}Query {{ _marker: std::marker::PhantomData }}\n\
             \x20           }}\n\
             \x20       }}\n\
             \x20       impl<'c, C: crate::client::GenericClient> {stem}Query<'c, C> {{\n\
             \x20           pub async fn {method}(&self) -> Result<{result}, tokio_postgres::Error> {{\n\
             \x20               unreachable!(\"check stub never executes\")\n\
             \x20           }}\n\
             \x20       }}\n"
        );
        assert!(
            text.contains(&marker),
            "the stub has no `{table}` query module"
        );
        text = text.replacen(&marker, &format!("{marker}{items}"), 1);
    }
    for table in list_tables {
        let pascal = codegraph_naming::to_pascal_case(table);
        let marker = format!("    pub mod {table} {{\n");
        let items = format!(
            "        pub struct CgList{pascal}Stmt;\n\
             \x20       pub fn cg_list_{table}() -> CgList{pascal}Stmt {{\n\
             \x20           CgList{pascal}Stmt\n\
             \x20       }}\n\
             \x20       pub struct CgList{pascal}Query<'c, C: crate::client::GenericClient> {{\n\
             \x20           _marker: std::marker::PhantomData<&'c C>,\n\
             \x20       }}\n\
             \x20       impl CgList{pascal}Stmt {{\n\
             \x20           #[allow(clippy::too_many_arguments)]\n\
             \x20           pub fn bind<'c, 'a, C: crate::client::GenericClient, S: ?Sized, F: ?Sized>(\n\
             \x20               &self,\n\
             \x20               _client: &'c C,\n\
             \x20               _session: &'a S,\n\
             \x20               _filters: &'a F,\n\
             \x20               _page_size: &'a i64,\n\
             \x20               _offset: &'a i64,\n\
             \x20               _include_deleted: &'a bool,\n\
             \x20               _children: &'a Option<String>,\n\
             \x20           ) -> CgList{pascal}Query<'c, C> {{\n\
             \x20               CgList{pascal}Query {{ _marker: std::marker::PhantomData }}\n\
             \x20           }}\n\
             \x20       }}\n\
             \x20       impl<'c, C: crate::client::GenericClient> CgList{pascal}Query<'c, C> {{\n\
             \x20           pub async fn one(&self) -> Result<serde_json::Value, tokio_postgres::Error> {{\n\
             \x20               unreachable!(\"check stub never executes\")\n\
             \x20           }}\n\
             \x20       }}\n"
        );
        assert!(
            text.contains(&marker),
            "the stub has no `{table}` query module"
        );
        text = text.replacen(&marker, &format!("{marker}{items}"), 1);
    }
    for table in cg_tables {
        let pascal = codegraph_naming::to_pascal_case(table);
        let marker = format!("    pub mod {table} {{\n");
        let items = format!(
            "        pub struct CgGet{pascal}Stmt;\n\
             \x20       pub fn cg_get_{table}() -> CgGet{pascal}Stmt {{\n\
             \x20           CgGet{pascal}Stmt\n\
             \x20       }}\n\
             \x20       pub struct CgGet{pascal}Query<'c, C: crate::client::GenericClient> {{\n\
             \x20           _marker: std::marker::PhantomData<&'c C>,\n\
             \x20       }}\n\
             \x20       impl CgGet{pascal}Stmt {{\n\
             \x20           pub fn bind<'c, 'a, C: crate::client::GenericClient, S: ?Sized>(\n\
             \x20               &self,\n\
             \x20               _client: &'c C,\n\
             \x20               _session: &'a S,\n\
             \x20               _id: &'a uuid::Uuid,\n\
             \x20               _include_deleted: &'a bool,\n\
             \x20           ) -> CgGet{pascal}Query<'c, C> {{\n\
             \x20               CgGet{pascal}Query {{ _marker: std::marker::PhantomData }}\n\
             \x20           }}\n\
             \x20       }}\n\
             \x20       impl<'c, C: crate::client::GenericClient> CgGet{pascal}Query<'c, C> {{\n\
             \x20           pub async fn one(&self) -> Result<Option<serde_json::Value>, tokio_postgres::Error> {{\n\
             \x20               unreachable!(\"check stub never executes\")\n\
             \x20           }}\n\
             \x20       }}\n"
        );
        assert!(
            text.contains(&marker),
            "the stub has no `{table}` query module"
        );
        text = text.replacen(&marker, &format!("{marker}{items}"), 1);
    }
    text
}

#[tokio::test]
#[ignore = "compiles a generated workers workspace for native + wasm32: downloads crates.io deps, ~3-6 min cold (needs the wasm32-unknown-unknown target)"]
#[expect(
    clippy::too_many_lines,
    reason = "a linear scenario: each step needs the state the last one left"
)]
async fn generated_worker_with_statement_functions_checks() {
    let _tree = TREE_LOCK.lock().await;
    let mock = build_worker_fixture().await;
    let config = worker_domain_config();
    let template_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let tera = template_engine::create_tera(&template_dir).unwrap();

    let root = tree_root();
    let _ = fs::remove_dir_all(&root);
    let output_dir = root.join("app");
    let domain_types_base = output_dir.join("domain-types");
    let hooks_tmp = root.join("hooks");
    fs::create_dir_all(&hooks_tmp).unwrap();

    let ext = worker_extension_points();
    let repo = repo_root();
    let mut project = worker_project_config(&repo);
    project.codegen.db_statement_functions = true;
    project.codegen.events_producer = true;
    let mut plan = worker_build_plan();
    plan.db_statement_functions = true;
    plan.events_producer = true;
    // The publishing op (`annotate` emits `PayRunAnnotated`): its write runs
    // the statement function on the unit's transaction and publishes after
    // it (issue #1091). The channel is named like the domain, so it shares
    // the domain's pgmq queue.
    {
        use codegraph_core::traits::GraphIngestor;
        use codegraph_core::types::{EvtChannelNode, EvtEventField, EvtEventNode, EvtModelGraph};
        mock.ingest_evt_model(&EvtModelGraph {
            source_path: "compensation.evt".to_string(),
            events: vec![EvtEventNode {
                source_path: "compensation.evt".to_string(),
                name: "PayRunAnnotated".to_string(),
                version: Some("1.0.0".to_string()),
                fields: vec![EvtEventField {
                    name: "name".to_string(),
                    type_json: serde_json::json!({"type": "primitive", "value": "string"}),
                    resolved_title: None,
                    datatype: None,
                }],
                cloud_events: None,
                ordinal: 0,
            }],
            channels: vec![EvtChannelNode {
                source_path: "compensation.evt".to_string(),
                name: DOMAIN.to_string(),
                publishes: vec!["PayRunAnnotated".to_string()],
                scope: None,
                ordinal: 0,
            }],
            subscriptions: Vec::new(),
        })
        .await
        .unwrap();
    }

    let report =
        codegraph::generate::run_generators_with_opts(codegraph::generate::GeneratorOpts {
            integration_manifests: None,
            db: &mock,
            config: &config,
            output_dir: &output_dir,
            tera: &tera,
            ui_overrides: &Default::default(),
            ui_domains: &Default::default(),
            schema_base_dir: Path::new(""),
            domain_types_base: Some(&domain_types_base),
            hooks_base: Some(&hooks_tmp),
            ext_points: Some(&ext),
            seed_config: None,
            build_plan: Some(&plan),
            profile_name: "default",
            ifml_frameworks: vec![],
            ifml_components: None,
            ux_rules: None,
            project_config: Some(&project),
            emdash_plugins: None,
            domain_config_dir: None,
        })
        .await
        .unwrap();
    assert!(
        !report.has_errors(),
        "generation should succeed: {}",
        report.summary()
    );

    // The statement-function plane is on disk before the build spend: a
    // migration per served entity, the lazy unit, the adapter call.
    let emitted = emitted_query_fns(&output_dir);
    let cg_tables: Vec<String> = emitted
        .iter()
        .filter(|name| !name.starts_with("cg_get_scoped_"))
        .filter_map(|name| name.strip_prefix("cg_get_").map(str::to_string))
        .collect();
    let scoped_tables: Vec<String> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_get_scoped_").map(str::to_string))
        .collect();
    let search_tables: Vec<String> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_search_").map(str::to_string))
        .collect();
    let update_tables: Vec<String> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_update_").map(str::to_string))
        .collect();
    // A child entity's create function takes the parent id (its `--!`
    // header names `parent_id`).
    let create_tables: Vec<(String, bool)> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_create_").map(str::to_string))
        .map(|t| {
            let sql = fs::read_to_string(
                output_dir
                    .join("queries")
                    .join(DOMAIN)
                    .join(format!("{t}.sql")),
            )
            .unwrap_or_default();
            let parent = sql.contains(&format!("--! cg_create_{t} (session, body, parent_id)"));
            (t, parent)
        })
        .collect();
    let delete_tables: Vec<String> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_delete_").map(str::to_string))
        .collect();
    // Issue #1091 Phase 3: the `grade` decision op and its preview gather
    // their record and the `peersFor` read model in one call.
    let gathers: Vec<(String, String)> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix(&format!("cg_gather_{TABLE}_")))
        .map(|op| (TABLE.to_string(), op.to_string()))
        .collect();
    assert_eq!(
        gathers,
        ["grade", "preview_grade"].map(|op| (TABLE.to_string(), op.to_string())),
        "the decision op over a read model must be gathered: {emitted:?}"
    );
    // The domain holds a hand-written body, so `grade` also runs on many
    // records. The preview writes nothing and has no such form.
    let gathers_all: Vec<(String, String)> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix(&format!("cg_gathers_{TABLE}_")))
        .map(|op| (TABLE.to_string(), op.to_string()))
        .collect();
    assert_eq!(gathers_all, [(TABLE.to_string(), "grade".to_string())]);
    let many_tables: Vec<String> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_bulk_update_").map(str::to_string))
        .collect();
    assert_eq!(many_tables, [TABLE]);
    assert!(
        cg_tables.contains(&TABLE.to_string()),
        "the root entity must be served by a statement function: {emitted:?}"
    );
    let migrations: Vec<String> = fs::read_dir(output_dir.join("migrations"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| codegraph::generate::db::statement_fns::is_statement_fn_migration(n))
        .collect();
    let list_tables: Vec<String> = emitted
        .iter()
        .filter_map(|name| name.strip_prefix("cg_list_").map(str::to_string))
        .collect();
    assert!(
        list_tables.contains(&TABLE.to_string()),
        "the root entity must list through a statement function: {emitted:?}"
    );
    let served: std::collections::BTreeSet<&String> = cg_tables
        .iter()
        .chain(&list_tables)
        .chain(&scoped_tables)
        .chain(&search_tables)
        .chain(&delete_tables)
        .collect();
    assert_eq!(migrations.len(), served.len(), "{migrations:?}");
    let worker_src = output_dir.join("workers").join(DOMAIN).join("src");
    let uow = fs::read_to_string(worker_src.join("uow.rs")).unwrap();
    assert!(uow.contains("pub fn fn_conn(&self)"), "the lazy unit");
    let adapter = fs::read_to_string(
        worker_src
            .join("domain")
            .join(DOMAIN)
            .join(TABLE)
            .join("cornucopia_repository_impl.rs"),
    )
    .unwrap();
    assert!(
        adapter.contains("async fn find_aggregate_by_id("),
        "{adapter}"
    );
    assert!(adapter.contains("async fn list_aggregate("), "{adapter}");
    assert!(adapter.contains("async fn gather_grade("), "{adapter}");
    assert!(
        !codegraph_files_containing(&worker_src, ".gather_grade_in(&unit,").is_empty(),
        "the `grade` handler loads its record through the gather"
    );
    // The publishing op (issue #1091): the command writes through the
    // statement function on the unit's own transaction, then publishes.
    let publishing =
        codegraph_files_containing(&worker_src, "pub async fn update_with_events_returning_in(");
    assert!(!publishing.is_empty(), "the publishing command method");
    assert!(
        !codegraph_files_containing(&worker_src, "unit.fn_tx_conn().await").is_empty(),
        "the publishing write joins the unit's transaction"
    );
    assert!(uow.contains("pub async fn fn_tx_conn("), "{uow}");
    assert!(
        !codegraph_files_containing(&worker_src, ".update_with_events_returning_in(&unit,")
            .is_empty(),
        "the `annotate` handler writes through update_with_events_returning"
    );
    // The one-statement update (issue #1091 Phase 2), when the root's shape
    // is served, writes through the unit's write connection.
    if update_tables.contains(&TABLE.to_string()) {
        assert!(adapter.contains("async fn update_aggregate("), "{adapter}");
        assert!(
            uow.contains("pub async fn fn_write_conn<'s>("),
            "the write connection"
        );
    }

    install_cornucopia_stub(&output_dir);
    let queries_dir = output_dir.join("cornucopia-queries");
    fs::write(
        queries_dir.join("Cargo.toml"),
        format!(
            "{}serde = {{ version = \"1\", features = [\"derive\"] }}\nserde_json = \"1\"\n",
            cornucopia_queries_stub::CARGO_TOML
        ),
    )
    .unwrap();
    let stub = statement_fns_queries_rs(&StubTables {
        cg_tables: &cg_tables,
        list_tables: &list_tables,
        scoped_tables: &scoped_tables,
        search_tables: &search_tables,
        update_tables: &update_tables,
        create_tables: &create_tables,
        delete_tables: &delete_tables,
        gathers: &gathers,
        gathers_all: &gathers_all,
        many_tables: &many_tables,
    });
    fs::write(queries_dir.join("src").join("queries.rs"), &stub).unwrap();
    let mut expected = stub_query_fns();
    expected.extend(cg_tables.iter().map(|t| format!("cg_get_{t}")));
    expected.extend(list_tables.iter().map(|t| format!("cg_list_{t}")));
    expected.extend(scoped_tables.iter().map(|t| format!("cg_get_scoped_{t}")));
    expected.extend(search_tables.iter().map(|t| format!("cg_search_{t}")));
    expected.extend(update_tables.iter().map(|t| format!("cg_update_{t}")));
    expected.extend(create_tables.iter().map(|(t, _)| format!("cg_create_{t}")));
    expected.extend(
        create_tables
            .iter()
            .map(|(t, _)| format!("cg_bulk_create_{t}")),
    );
    expected.extend(delete_tables.iter().map(|t| format!("cg_delete_{t}")));
    expected.extend(gathers.iter().map(|(t, op)| format!("cg_gather_{t}_{op}")));
    expected.extend(
        gathers_all
            .iter()
            .map(|(t, op)| format!("cg_gathers_{t}_{op}")),
    );
    expected.extend(many_tables.iter().map(|t| format!("cg_gets_{t}")));
    expected.extend(many_tables.iter().map(|t| format!("cg_bulk_update_{t}")));
    expected.sort();
    assert_eq!(
        emitted, expected,
        "the stub query surface must cover EXACTLY the emitted `--!` annotations"
    );

    let native = cargo_check(&["check", "-p", WORKER_CRATE]);
    assert_check_green("native whole-package worker (statement functions)", &native);
    let wasm_worker = cargo_check(&[
        "check",
        "--lib",
        "-p",
        WORKER_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    assert_check_green(
        "wasm32 domain worker lib (statement functions)",
        &wasm_worker,
    );
    // Issue #1100: the gateway's platform plane renders the same flagged
    // `db_client.rs` (the lazy unit's `futures::lock::Mutex`), so the
    // gateway must compile with the flag on too.
    let wasm_gateway = cargo_check(&[
        "check",
        "--lib",
        "-p",
        GATEWAY_CRATE,
        "--no-default-features",
        "--features",
        "cloudflare-worker",
        "--target",
        "wasm32-unknown-unknown",
    ]);
    assert_check_green("wasm32 gateway lib (statement functions)", &wasm_gateway);
}
