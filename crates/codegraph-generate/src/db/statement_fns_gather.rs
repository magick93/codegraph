//! One gather statement per decision op (issue #1091, Phase 3 part A).
//!
//! A service op that `invokes` decision services loads its record, then runs
//! every single-row checked-SQL read model its DMN inputs need — one
//! statement each (#980/#987). With `db_statement_functions` on, the op
//! instead calls ONE generated function, `cg_gather_{e}_{op}`: the GET body
//! (the record and its children) plus each read model, run in the same
//! statement over the stored row. Reads go out as one round trip, however
//! many decision services the op chains.
//!
//! - **Where**: the cornucopia provider only — DD10 read models are
//!   cornucopia-only (the SeaORM provider refuses them by name).
//! - **Binding**: each read-model placeholder binds a scalar subquery on the
//!   stored row (`(SELECT t."col" FROM s.t AS t WHERE t."id" = p_id)`), the
//!   column's own type, under the same RLS session. The handler uses the
//!   gathered row only while every argument the decision context holds still
//!   equals the stored record's value; a body override or an earlier
//!   `invokes` output that changes one runs the read model as before.
//! - **One plan**: [`plan_for_route`] runs inside the service-op route plane
//!   and the result rides [`crate::ddd::service_ops::ServiceOpRoute::gather`];
//!   [`gather_plans`] reads it back for the query, repository, adapter and
//!   query-handler generators, so a method exists exactly where a handler
//!   calls it.

use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use crate::ddd::decisions::DecisionCall;
use crate::ddd::repository_emitter::EntityTree;
use crate::error::Result;

use super::statement_fns::{bind, function_name, get_root_definition, indent};

/// One read model folded into a gather function.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatherRead {
    /// The repository / query-handler method of the read model (`facts`).
    pub method: String,
    /// The returned DTO (the read model's projection type).
    pub dto: String,
    /// The read model's statement with every placeholder bound to the
    /// stored row (no trailing `;`).
    pub sql: String,
    /// The decoded row: `(field, Rust type as the JSON carries it)`.
    pub fields: Vec<(String, String)>,
    /// `(DTO field, expression over the decoded row \`row\`)` — the expanded
    /// adapter's own builder.
    pub build: Vec<(String, String)>,
}

/// The gather of one service op.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatherPlan {
    /// The op, snake_cased (`extras`).
    pub op_snake: String,
    /// The read models, in the op's first-use order.
    pub reads: Vec<GatherRead>,
    /// The op also runs on many records: its gather is served for a list of
    /// ids in one statement ([`super::statement_fns_batch`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
}

impl GatherPlan {
    /// The repository and query-handler method (`gather_extras`).
    #[must_use]
    pub fn method(&self) -> String {
        format!("gather_{}", self.op_snake)
    }

    /// The cornucopia query calling the function.
    #[must_use]
    pub fn query_name(&self, tree: &EntityTree) -> String {
        format!("cg_gather_{}_{}", tree.table_name, self.op_snake)
    }

    /// The repository and query-handler method answering a list of ids
    /// (`gathers_extras`; no op's own gather can take that name).
    #[must_use]
    pub fn many_method(&self) -> String {
        format!("gathers_{}", self.op_snake)
    }

    /// The cornucopia query running the function for a list of ids.
    #[must_use]
    pub fn many_query_name(&self, tree: &EntityTree) -> String {
        format!("cg_gathers_{}_{}", tree.table_name, self.op_snake)
    }

    /// The struct holding the gathered read-model rows.
    #[must_use]
    pub fn struct_name(&self, entity_name: &str) -> String {
        format!(
            "{entity_name}{}Gathered",
            codegraph_naming::to_pascal_case(&self.op_snake)
        )
    }
}

/// The gather plan of one service-op route, or `None` when the op keeps the
/// expanded loads: no checked-SQL read model, a nested record load (the
/// scoped GET stays), or an argument that is not a plain stored column of
/// the entity (the gather never guesses a value).
#[must_use]
pub fn plan_for_route(
    tree: &EntityTree,
    op_snake: &str,
    calls: &[DecisionCall],
    record_load: bool,
    nested: bool,
) -> Option<GatherPlan> {
    if !record_load || nested || tree.parent_ref.is_some() {
        return None;
    }
    let mut reads: Vec<GatherRead> = Vec::new();
    for provider in calls
        .iter()
        .flat_map(|c| &c.providers)
        .filter(|p| !p.sql_members.is_empty())
    {
        if reads.iter().any(|r| r.method == provider.fn_name) {
            continue;
        }
        reads.push(gather_read(tree, &provider.fn_name)?);
    }
    (!reads.is_empty()).then(|| GatherPlan {
        op_snake: op_snake.to_string(),
        reads,
        all: false,
    })
}

/// One read model's gather entry: its finder's statement with each
/// placeholder bound to the stored row.
fn gather_read(tree: &EntityTree, method: &str) -> Option<GatherRead> {
    let finder = tree.design_finders.iter().find(|f| {
        f.kind == crate::ddd::design::FinderKind::Sql && f.method_name == method && !f.returns_many
    })?;
    let plan = finder.sql.as_ref()?;
    let mut sql = crate::ddd::repository_sql::cornucopia_select(plan);
    for b in &plan.binds {
        let value = if b.param == "id" {
            "p_id".to_string()
        } else {
            let column = stored_column(tree, &b.param)?;
            format!(
                "(SELECT cg_rec.\"{column}\" FROM \"{}\".\"{}\" AS cg_rec WHERE cg_rec.\"id\" = p_id)",
                tree.schema_name, tree.table_name
            )
        };
        sql = bind(&sql, &b.param, &value);
    }
    let fields = plan
        .columns
        .iter()
        .map(|c| {
            let ty = if c.parse {
                "String".to_string()
            } else {
                c.rust_type.clone()
            };
            let ty = if c.optional {
                format!("Option<{ty}>")
            } else {
                ty
            };
            (c.field.clone(), ty)
        })
        .collect();
    let build = plan
        .columns
        .iter()
        .map(|c| {
            (
                c.field.clone(),
                crate::ddd::repository_sql::field_expr(c, "row"),
            )
        })
        .collect();
    Some(GatherRead {
        method: method.to_string(),
        dto: finder.return_rust_type.clone(),
        sql,
        fields,
        build,
    })
}

/// The stored column of the entity field a read-model parameter binds to
/// by name — the decision planner's rule (`decisions::field_for`, the DTO
/// field) — when it is one plain column.
fn stored_column(tree: &EntityTree, param: &str) -> Option<String> {
    tree.direct_columns
        .iter()
        .find(|c| {
            let dto = c.dto_field_name.as_deref().unwrap_or(&c.field_name);
            dto.trim_start_matches("r#") == param
                && !c.is_array
                && !c.is_composite_range
                && c.pg_cast.is_none()
        })
        .map(|c| c.pg_column_name.clone())
}

/// The gather function of `plan`: `(p_session jsonb, p_id uuid,
/// p_include_deleted boolean)` → the GET aggregate plus `rm_<method>` per
/// read model (`NULL` when it returns no row). Returns its qualified name
/// and definition.
pub fn gather_function(
    tree: &EntityTree,
    queries: &str,
    plan: &GatherPlan,
) -> Result<(String, String)> {
    let extra: Vec<String> = plan
        .reads
        .iter()
        .map(|r| {
            format!(
                "'rm_{}', (SELECT to_jsonb(r) FROM (\n{}\n        ) AS r LIMIT 1)",
                r.method,
                indent(&r.sql, 12)
            )
        })
        .collect();
    let create = get_root_definition(
        tree,
        queries,
        &format!("get_{}", tree.table_name),
        &[("id", "p_id")],
        "(p_session jsonb, p_id uuid, p_include_deleted boolean)",
        &extra,
    )?;
    Ok((function_name(tree, &plan.query_name(tree), &create), create))
}

/// The cornucopia query that calls the gather function (`false`: an action
/// loads only a live record).
#[must_use]
pub fn gather_query_sql(tree: &EntityTree, plan: &GatherPlan, qualified_name: &str) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "--! {query} (session, id) : (aggregate?)\n\
         --- One-statement gather (issue #1091): the session, the record, its children and the read models of `{op}`.\n\
         SELECT {qualified_name}(:session::text::jsonb, :id, false) AS \"aggregate\";\n\n",
        query = plan.query_name(tree),
        op = plan.op_snake,
    );
    out
}

/// The gather plans of an entity's service ops, and whether some op runs on
/// many records — read back from the route plane, which owns the decision
/// (empty when the flag is off or on a non-cornucopia provider).
pub async fn gather_plans(
    db: &dyn codegraph_core::traits::GraphQuerier,
    config: &codegraph_config::DomainConfig,
    project: &crate::ProjectConfig,
    domain: &str,
    schema_title: &str,
) -> super::statement_fns_batch::EntityGathers {
    let body = crate::ddd::service_ops::BodyRenderContext::from_project(project);
    if !body.gather {
        return super::statement_fns_batch::EntityGathers::default();
    }
    let routes =
        crate::ddd::service_ops::routes_for_entity(db, config, domain, schema_title, &body)
            .await
            .unwrap_or_default();
    super::statement_fns_batch::EntityGathers {
        batch: routes.iter().any(|route| route.all_in),
        plans: routes
            .into_iter()
            .filter_map(|route| route.gather)
            .collect(),
    }
}
