use crate::ProjectConfig;
use crate::resolved_entity::ResolvedEntity;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::ParentCandidate;
use serde::Serialize;

use crate::api::api_model::resolve_entity_operations;
use crate::ddd::repository_emitter::RepositoryImplEmitter;
use crate::error::{Error, Result};
use crate::filter_fields::FilterFieldInfo;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
pub struct QueryContext {
    pub entity_name: String,
    pub module_name: String,
    pub domain: String,
    pub has_read: bool,
    pub has_create: bool,
    pub has_list: bool,
    /// The query handler emits `find_by_id` (issue #869 — the ONE loader
    /// derivation, [`crate::ddd::loaders::QueryLoaders`]).
    pub has_find_by_id: bool,
    /// The query handler emits `find_by_id_scoped` (issue #869).
    pub has_find_by_id_scoped: bool,
    /// `find_by_id` runs as one generated statement function call (issue
    /// #1091, [`crate::db::statement_fns::serves_get`]).
    pub one_statement_get: bool,
    /// `list` runs as one generated statement function call (issue #1091,
    /// [`crate::db::statement_fns::serves_list`]).
    pub one_statement_list: bool,
    /// `find_by_id_scoped` runs as one generated statement function call
    /// (issue #1091, [`crate::db::statement_fns::serves_get_scoped`]).
    pub one_statement_get_scoped: bool,
    /// `search` runs as one generated statement function call (issue #1091,
    /// [`crate::db::statement_fns::serves_search`]).
    pub one_statement_search: bool,
    pub has_fts: bool,
    pub has_embeddings: bool,
    pub filter_fields: Vec<FilterFieldInfo>,
    /// FK column for parent-scoped lookups (child entities only).
    pub parent_ref: Option<String>,
    /// Whether this entity supports soft-delete/audit.
    #[serde(default)]
    pub is_auditable: bool,
    /// Hierarchy parent field configured — emits `find_tree` on the query
    /// handler so the tree endpoint works on every persistence provider.
    #[serde(default)]
    pub hierarchy_field: bool,
    /// Whether the tree query returns JOINed `serde_json::Value` rows
    /// (tree_include configured) versus typed `{Entity}Response` rows.
    #[serde(default)]
    pub tree_include: bool,
    /// Whether the list query accepts the ux sort param (issue #306).
    /// When false, `list_filtered` keeps its pre-#306 signature so
    /// flag-off output stays byte-identical.
    #[serde(default)]
    pub ux_sort: bool,
    /// Mox derived feature names populated at SELECT time (issue #508).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mox_derived_names: Vec<String>,
    /// Pre-rendered cornucopia `?include=` hydration methods (issue #781 P1,
    /// default ON). Empty unless the provider is cornucopia and the entity
    /// models at least one implemented include shape.
    #[serde(default)]
    pub include_query_methods: String,
    /// The `use …;` lines the include methods need (target response DTOs).
    #[serde(default)]
    pub include_response_imports: String,
}

/// The op set the query plane serves for one entity — the #449 precedence:
/// the config/graph operations, replaced by the design's repository
/// built-ins when a design covers the title. ONE derivation for the query
/// handler's own emission and for every plane that asks which query
/// methods exist: the machine read model's loader check reads it here
/// rather than re-deriving it (issue #824).
pub(crate) async fn effective_operations(
    db: &dyn GraphQuerier,
    design_surface: &crate::ddd::design::DddDesignSurface,
    config: &DomainConfig,
    domain: &str,
    schema_title: &str,
) -> Vec<String> {
    match design_surface.operations_for(schema_title) {
        Some(design_ops) => design_ops,
        None => resolve_entity_operations(db, config, domain, schema_title).await,
    }
}

pub struct QueryGenerator {
    output_dir: PathBuf,
    parent_candidates: Vec<ParentCandidate>,
}

impl QueryGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            parent_candidates: Vec::new(),
        }
    }

    pub fn with_parent_candidates(mut self, candidates: Vec<ParentCandidate>) -> Self {
        self.parent_candidates = candidates;
        self
    }
}

#[async_trait]
impl EntityGenerator for QueryGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::Query
    }

    #[expect(
        clippy::too_many_lines,
        reason = "straight-line assembly of one render context"
    )]
    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        let entity = ResolvedEntity::resolve(db, config, domain, schema_title).await?;
        let schema = &entity.schema;
        let entity_name = schema.rust_type_name().clone();
        let module_name = schema.pg_table_name().clone();
        let domain = domain.to_string();

        if module_name.is_empty() {
            return Ok(Vec::new());
        }

        let entity_cfg = entity.config;

        // DDD design surface (issue #449): a design covering this title
        // replaces the operations with its repository built-in mapping and
        // drives the FTS surface + filter fields from its search
        // definition.
        let operations = entity.operations.clone();
        let has_fts = entity.has_fts();
        let has_embeddings = entity.has_embeddings();

        // Issue #1085: the ONE filter resolution every plane reads.
        let filter_fields = crate::filter_fields::entity_filter_fields_with(
            db,
            &entity.designs,
            schema_title,
            entity_cfg,
        )
        .await?;

        // Resolve parent_ref for child entities
        let parent_ref = crate::resolve_parent_fk_column_same_domain(
            schema_title,
            &self.parent_candidates,
            entity_cfg,
            &domain,
            config,
            db,
        )
        .await;

        // Tree support mirrors the handler/repository emitters: entities with
        // a hierarchy_field get a `find_tree` query-handler method so the
        // tree endpoint can route through it on every persistence provider.
        let hierarchy_field = entity_cfg
            .and_then(|ec| ec.hierarchy_field.as_ref())
            .is_some();
        let tree_include = if hierarchy_field {
            RepositoryImplEmitter
                .resolve_tree_include(db, schema_title, &domain, config, parent_ref.as_deref())
                .await
                .unwrap_or(false)
        } else {
            false
        };

        let is_auditable = entity.lifecycle.auditable;

        // ux sort plane (issue #306): thread the param only when the
        // allow-list is non-empty, so the trait/query/repository
        // signatures stay in sync and flag-off output is byte-identical.
        let ux_sort = operations.iter().any(|op| op == "list")
            && crate::ux::sort::resolve_ux_sort_plan(db, config, project, schema_title, &domain)
                .await
                .map(|plan| !plan.is_empty())
                .unwrap_or(false);

        // SELECT-time derived-field population (issue #508): the mox
        // derived response fields are computed from the loaded row. The
        // skip list is the DTO field set — the same decision dto.rs makes
        // when it splits stored-derived columns from computed extras.
        let dto_names: std::collections::HashSet<String> =
            match crate::ddd::dto::build_dto_context(db, schema_title, &domain, config).await {
                Ok(dto) => dto.fields.iter().map(|f| f.name.clone()).collect(),
                Err(_) => std::collections::HashSet::new(),
            };
        let mox_derived_names: Vec<String> = db
            .get_mox_derived_features()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|d| d.class == schema_title || d.class == entity_name)
            .map(|d| {
                codegraph_naming::escape_rust_keyword(&codegraph_naming::to_snake_case(&d.name))
            })
            .filter(|name| !dto_names.contains(name.as_str()))
            .collect();

        // `?include=` hydration wrappers (issue #781 P1, default ON):
        // cornucopia-only, pre-rendered — the query handler owns the client,
        // the transaction, and the RLS session vars, exactly like the tree /
        // CRUD methods above.
        let (mut include_query_methods, include_response_imports) =
            cornucopia_include_query_surface(
                db,
                config,
                project,
                &domain,
                schema_title,
                &entity_name,
                &module_name,
            )
            .await;
        // Checked SQL read models (issue #977): one query-handler method per
        // DD10 finder, so a service op (or a decision input, #980) runs the
        // finder inside the request's RLS session. Cornucopia only — the
        // SeaORM provider refuses checked SQL by name.
        if project.is_cornucopia() {
            let error_type = format!("{}Error", codegraph_naming::to_pascal_case(&domain));
            for finder in entity.designs.sql_finders_for(schema_title, &entity_name)? {
                let projection = finder.projection.as_ref().ok_or_else(|| {
                    Error::Config(format!(
                        "checked SQL read `{}` returns no DTO boundary",
                        finder.name
                    ))
                })?;
                let dto = format!(
                    "{}::dto::{}::{}",
                    project.identity.domain_types_crate, projection.module, projection.name
                );
                let ret = if finder.returns_many {
                    format!("Vec<{dto}>")
                } else {
                    format!("Option<{dto}>")
                };
                let params = finder
                    .params
                    .iter()
                    .map(|p| format!("{}: {}, ", p.name, p.rust_type))
                    .collect::<String>();
                let args = std::iter::once("tx.conn()".to_string())
                    .chain(finder.params.iter().map(|p| p.name.clone()))
                    .collect::<Vec<_>>()
                    .join(", ");
                include_query_methods.push_str(&format!(
                    "\n    /// Checked SQL read model `{}` (issue #977), run inside the request's RLS session.\n",
                    finder.name
                ));
                push_unit_query_method(
                    &mut include_query_methods,
                    &UnitQueryMethod {
                        error_type: &error_type,
                        name: &finder.method_name,
                        params: &params,
                        ret: &ret,
                        repo_method: &finder.method_name,
                        repo_args: &args,
                    },
                );
            }
        }

        // The gather of each decision op (issue #1091 Phase 3): the record
        // and the op's read models in one statement-function call.
        let gathers = crate::db::statement_fns_gather::gather_plans(
            db,
            config,
            project,
            &domain,
            schema_title,
        )
        .await;
        let error_type = format!("{}Error", codegraph_naming::to_pascal_case(&domain));
        for plan in &gathers.plans {
            push_gather_method(&mut include_query_methods, &error_type, &entity_name, plan);
            if plan.all {
                push_load_all_method(
                    &mut include_query_methods,
                    &error_type,
                    &plan.many_method(),
                    &format!(
                        "({entity_name}Response, super::repository::{})",
                        plan.struct_name(&entity_name)
                    ),
                );
            }
        }
        if gathers.batch {
            push_load_all_method(
                &mut include_query_methods,
                &error_type,
                "find_all_by_id",
                &format!("{entity_name}Response"),
            );
        }
        let loaders =
            crate::ddd::loaders::QueryLoaders::for_operations(&operations, parent_ref.is_some());
        let ctx = QueryContext {
            has_read: operations.contains(&"read".to_string()),
            has_create: operations.contains(&"create".to_string()),
            has_list: operations.contains(&"list".to_string()),
            has_find_by_id: loaders.find_by_id,
            has_find_by_id_scoped: loaders.find_by_id_scoped,
            one_statement_get: crate::db::statement_fns::serves_get(project, loaders),
            one_statement_get_scoped: crate::db::statement_fns::serves_get_scoped(project, loaders),
            one_statement_search: crate::db::statement_fns::serves_search(project, has_fts),
            one_statement_list: crate::db::statement_fns::serves_list(
                project,
                operations.contains(&"list".to_string()),
            ),
            has_fts,
            has_embeddings,
            filter_fields,
            parent_ref,
            entity_name,
            module_name: module_name.clone(),
            domain: domain.clone(),
            is_auditable,
            hierarchy_field,
            tree_include,
            ux_sort,
            mox_derived_names,
            include_query_methods,
            include_response_imports,
        };

        /// Build the cornucopia `?include=` query-handler surface (issue #781 P1).
        ///
        /// Returns `(methods, imports)`:
        ///
        /// * `methods` — one GET wrapper + one LIST wrapper per IMPLEMENTED include
        ///   path, rendered at the `impl {Entity}QueryHandler` level. Each opens the
        ///   client + transaction, installs the RLS session vars, calls the adapter
        ///   fetch on that transaction, and commits — the tree handler's call shape,
        ///   so the session context (and therefore RLS) is exactly the same as every
        ///   other cornucopia read.
        /// * `imports` — the `use crate::domain::{target}::dto_response::{Resp};`
        ///   lines the method signatures need (deduped, self-targets skipped because
        ///   the header already imports them).
        ///
        /// Empty pair unless the provider is cornucopia and the entity models
        /// at least one implemented include shape (issue #781 P1, default ON).
        #[allow(clippy::too_many_arguments)]
        async fn cornucopia_include_query_surface(
            db: &dyn GraphQuerier,
            config: &DomainConfig,
            project: &ProjectConfig,
            domain: &str,
            schema_title: &str,
            entity_name: &str,
            module_name: &str,
        ) -> (String, String) {
            if !project.is_cornucopia() {
                return (String::new(), String::new());
            }
            let entity_cfg = config
                .domains
                .get(domain)
                .and_then(|d| d.get_entity_config(schema_title));
            let paths = crate::api::include_path::resolve_include_paths_for_entity(
                db,
                config,
                domain,
                schema_title,
                entity_cfg,
                project.is_workers_topology(),
            )
            .await
            .unwrap_or_default();
            // The SAME per-path verdict the handler and the emitters read: a shape
            // the plane does not implement gets no wrapper (its request answers 501).
            let support = crate::api::include_plan::include_support_for(project);
            let supported = support.supported_paths(&paths);
            if supported.is_empty() {
                return (String::new(), String::new());
            }

            let error_type = format!("{}Error", codegraph_naming::to_pascal_case(domain));
            let mut methods = String::new();
            let mut imports = String::new();
            let mut imported: std::collections::HashSet<String> =
                std::collections::HashSet::from([format!("{entity_name}Response")]);

            for path in supported {
                let Some(seg) = path.segments.first() else {
                    continue;
                };
                // The SAME classifier the handler and the SQL/adapter planes
                // read: it decides whether the wrapper returns a single value
                // or the collection of the reverse-FK shape.
                let Ok(shape) = crate::api::include_plan::CornucopiaIncludeShape::classify(path)
                else {
                    continue;
                };
                let resp = &path.response_rust_type;
                if shape == crate::api::include_plan::CornucopiaIncludeShape::Dot {
                    // The combined response type lives in THIS entity's
                    // `dto_included` (it carries the first hop's base fields
                    // plus the leaf), so it is a sibling import — not the
                    // target's `dto_response`.
                    if imported.insert(resp.clone()) {
                        imports.push_str(&format!("use super::dto_included::{resp};\n"));
                    }
                } else {
                    let same_module = seg.domain == domain && seg.module_name == module_name;
                    if !same_module && imported.insert(resp.clone()) && resp.ends_with("Response") {
                        imports.push_str(&format!(
                            "use crate::domain::{}::{}::dto_response::{};\n",
                            seg.domain, seg.module_name, resp
                        ));
                    }
                }
                // The GET return type tracks the DTO include field: a scalar
                // path is `Option<{Target}Response>`, an array path is the
                // whole `Vec<{Target}Response>` (the handler wraps it in
                // `Some`), and a dot path is the combined response the handler
                // merges (the LIST map values follow the same split — the dot
                // batch is `HashMap<Uuid, Combined>` with no `Option`, the
                // SeaORM dot batch's contract).
                let (get_ret, map_ret) = if shape.is_array() {
                    (
                        format!("Vec<{resp}>"),
                        format!("std::collections::HashMap<Uuid, Vec<{resp}>>"),
                    )
                } else if shape == crate::api::include_plan::CornucopiaIncludeShape::Dot {
                    (
                        format!("Option<{resp}>"),
                        format!("std::collections::HashMap<Uuid, {resp}>"),
                    )
                } else {
                    (
                        format!("Option<{resp}>"),
                        format!("std::collections::HashMap<Uuid, Option<{resp}>>"),
                    )
                };
                methods.push_str(&format!(
                    "\n    /// Eager-load `{}` for one {entity_name} row (issue #781 P1).\n",
                    path.alias
                ));
                push_unit_query_method(
                    &mut methods,
                    &UnitQueryMethod {
                        error_type: &error_type,
                        name: &path.fetch_method,
                        params: "source_id: Uuid, ",
                        ret: &get_ret,
                        repo_method: &path.fetch_method,
                        repo_args: "tx.conn(), source_id",
                    },
                );

                methods.push_str(&format!(
            "\n    /// Eager-load `{}` for many {entity_name} rows, keyed by source id (issue #781 P1).\n",
            path.alias
        ));
                push_unit_query_method(
                    &mut methods,
                    &UnitQueryMethod {
                        error_type: &error_type,
                        name: &path.batch_fetch_method,
                        params: "source_ids: &[Uuid], ",
                        ret: &map_ret,
                        repo_method: &path.batch_fetch_method,
                        repo_args: "tx.conn(), source_ids",
                    },
                );
            }

            (methods, imports)
        }

        let mut content = render_template_with_project(tera, "ddd/query.tera", &ctx, project)?;
        // A design that exposes no read renders no query method: the handler
        // then holds nothing it would read (dead fields and an unused session
        // helper were compiler warnings), so it renders the method-less shape.
        if !content.contains("pub async fn ") && content.matches("    pub fn ").count() == 1 {
            content = render_template_with_project(tera, "ddd/query_empty.tera", &ctx, project)?;
        }
        let content =
            crate::rust_usage::prune_imports_by(&content, crate::rust_usage::generated_import_used);
        Ok(vec![GeneratedFile {
            path: self
                .output_dir
                .join("src")
                .join("domain")
                .join(&domain)
                .join(&module_name)
                .join("query.rs"),
            content,
        }])
    }
}

/// One cornucopia query-handler method over a single repository call (the
/// `?include=` wrappers, checked SQL read models): `{name}_in` runs on the
/// request's unit of work, `{name}` opens its own read-only unit (issue
/// #1086).
struct UnitQueryMethod<'a> {
    error_type: &'a str,
    name: &'a str,
    /// Parameter declarations, each ending in `, `.
    params: &'a str,
    ret: &'a str,
    repo_method: &'a str,
    /// The repository call's arguments, starting with `tx.conn()`.
    repo_args: &'a str,
}

fn push_unit_query_method(out: &mut String, m: &UnitQueryMethod<'_>) {
    let UnitQueryMethod {
        error_type,
        name,
        params,
        ret,
        repo_method,
        repo_args,
    } = m;
    let arg_names = params
        .split(", ")
        .filter_map(|p| p.split(':').next())
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>();
    let call_args = std::iter::once("&tx")
        .chain(arg_names.iter().copied())
        .collect::<Vec<_>>()
        .join(", ");
    out.push_str(&format!(
        "    pub async fn {name}(&self, {params}api_key_id: Uuid, organization_id: Uuid, user_id: Uuid, role: String) -> Result<{ret}, {error_type}> {{\n"
    ));
    out.push_str(
        "        let db = crate::uow::UowClient::from_source(&*self.client_source).await\n",
    );
    out.push_str(&format!(
        "            .map_err(|e| {error_type}::from_repo_err(e))?;\n"
    ));
    out.push_str("        let tx = db.begin(crate::uow::Session::new(api_key_id, organization_id, user_id, role, Uuid::new_v4())).await\n");
    out.push_str(&format!(
        "            .map_err(|e| {error_type}::from_repo_err(e))?;\n"
    ));
    out.push_str(&format!(
        "        let result = self.{name}_in({call_args}).await?;\n"
    ));
    out.push_str("        tx.release();\n");
    out.push_str("        Ok(result)\n    }\n\n");
    out.push_str(&format!(
        "    pub async fn {name}_in(&self, tx: &crate::uow::Tx<'_>, {params}) -> Result<{ret}, {error_type}> {{\n"
    ).replace(", ) ->", ") ->"));
    out.push_str(&format!(
        "        self.repo.{repo_method}({repo_args}).await\n"
    ));
    out.push_str(&format!(
        "            .map_err(|e| {error_type}::from_repo_err(e))\n    }}\n"
    ));
}

/// One gather method pair (issue #1091 Phase 3): `gather_{op}` on its own
/// unit and `gather_{op}_in` on the request's. The gather precedes the op's
/// write, so it runs on the unit's write connection — never answered by a
/// query cache (issue #1082).
fn push_gather_method(
    out: &mut String,
    error_type: &str,
    entity_name: &str,
    plan: &crate::db::statement_fns_gather::GatherPlan,
) {
    let name = plan.method();
    let ret = format!(
        "Option<({entity_name}Response, super::repository::{})>",
        plan.struct_name(entity_name)
    );
    out.push_str(&format!(
        "\n    /// The record and the read models `{op}` evaluates over, in ONE gather\n\
         \x20   /// statement-function call (issue #1091).\n\
         \x20   pub async fn {name}(&self, id: Uuid, api_key_id: Uuid, organization_id: Uuid, user_id: Uuid, role: String) -> Result<{ret}, {error_type}> {{\n\
         \x20       let db = crate::uow::UowClient::from_source(&*self.client_source).await\n\
         \x20           .map_err(|e| {error_type}::from_repo_err(e))?;\n\
         \x20       let tx = db.begin(crate::uow::Session::new(api_key_id, organization_id, user_id, role, Uuid::new_v4())).await\n\
         \x20           .map_err(|e| {error_type}::from_repo_err(e))?;\n\
         \x20       let result = self.{name}_in(&tx, id).await?;\n\
         \x20       tx.release();\n\
         \x20       Ok(result)\n\
         \x20   }}\n\n\
         \x20   /// [`Self::{name}`] on the request's unit of work: the gather precedes the\n\
         \x20   /// op's write, so it runs on the write connection (issue #1082).\n\
         \x20   pub async fn {name}_in(&self, tx: &crate::uow::Tx<'_>, id: Uuid) -> Result<{ret}, {error_type}> {{\n\
         \x20       let mut fresh = None;\n\
         \x20       let conn = tx.fn_write_conn(&mut fresh).await\n\
         \x20           .map_err(|e| {error_type}::from_repo_err(e))?;\n\
         \x20       self.repo.{name}(&conn, &tx.session_json(), id).await\n\
         \x20           .map_err(|e| {error_type}::from_repo_err(e))\n\
         \x20   }}\n",
        op = plan.op_snake,
    ));
}

/// `{name}_in(tx, ids)`: the records of `ids` in ONE statement, in their
/// order, on the write connection like the single gather.
fn push_load_all_method(out: &mut String, error_type: &str, name: &str, item: &str) {
    out.push_str(&format!(
        "\n    /// Every record of `ids` in ONE statement, in their order; `None` for one\n\
         \x20   /// the session cannot see.\n\
         \x20   pub async fn {name}_in(&self, tx: &crate::uow::Tx<'_>, ids: &[Uuid]) -> Result<Vec<Option<{item}>>, {error_type}> {{\n\
         \x20       let mut fresh = None;\n\
         \x20       let conn = tx.fn_write_conn(&mut fresh).await\n\
         \x20           .map_err(|e| {error_type}::from_repo_err(e))?;\n\
         \x20       self.repo.{name}(&conn, &tx.session_json(), ids).await\n\
         \x20           .map_err(|e| {error_type}::from_repo_err(e))\n\
         \x20   }}\n"
    ));
}
