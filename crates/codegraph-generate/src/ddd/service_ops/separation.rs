//! The separation-of-duties gate of a service operation (issue #968).
//!
//! An operation whose capability is one side of a
//! `[rbac.separation_of_duties]` pair, and which writes, calls
//! `platform.separation_of_duties_gate` once, after the authorize gate and
//! before its write, on the request's own unit of work. The function refuses
//! (403) the caller who performed the other side on the same record, else
//! records this duty in the same transaction: an operation that fails later
//! rolls its record back.
//!
//! The record is the operation's own; an aggregate child operation acts on
//! its aggregate root, and a create records the row it made.

use std::collections::{BTreeMap, BTreeSet};

use codegraph_config::DomainConfig;
use codegraph_config::config::RbacConfig;
use codegraph_core::error::GraphError;
use codegraph_core::traits::GraphQuerier;
use serde::{Deserialize, Serialize};

use super::routes::{BodyRenderContext, routes_for_entity};
use super::types::{ChildAction, ExecutionKind, RowLock, ServiceOpRoute};
use super::when_lower::rust_string_literal;

/// One duty an operation performs under one rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Duty {
    pub rule: String,
    /// The capability this operation exercises.
    pub duty: String,
    /// The capability whose performer may not exercise it.
    pub partner: String,
    #[serde(rename = "default")]
    pub default_enforced: bool,
    pub configurable: bool,
}

/// A route's gate: its rendered block, and the facts the contract planner
/// reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeparationGate {
    pub duties: Vec<Duty>,
    /// `{domain}.{table}` of the record the duties are about.
    pub record_type: String,
    /// API-key sessions skip the refusal (`api_key_mode = "bypass"`).
    pub keys_exempt: bool,
    /// The handler block, last in the prelude. Empty for a create.
    pub prelude: String,
    /// The block of a create, spliced after the insert: it records the duty
    /// on the new row.
    pub after_create: String,
}

/// The duties `capabilities` carry.
pub fn duties_for(rbac: Option<&RbacConfig>, capabilities: &[String]) -> Vec<Duty> {
    let mut out = Vec::new();
    for rule in crate::separation_of_duties::rules(rbac) {
        let [a, b] = &rule.pair;
        for (duty, partner) in [(a, b), (b, a)] {
            if capabilities.contains(duty) {
                out.push(Duty {
                    rule: rule.name.clone(),
                    duty: duty.clone(),
                    partner: partner.clone(),
                    default_enforced: rule.default_enforced,
                    configurable: rule.tenant_configurable,
                });
            }
        }
    }
    out
}

/// What [`attach`] needs besides the route.
pub(super) struct AttachInput<'a> {
    pub rbac: Option<&'a RbacConfig>,
    /// `{domain}.{table}` of the operation's record: the aggregate root's
    /// for a child operation.
    pub record_type: &'a str,
    pub row_lock: RowLock,
    pub key_bypass: bool,
}

/// [`attach`] for an operation on its own record.
pub(super) fn attach_to_record(
    route: &mut ServiceOpRoute,
    facts: &super::self_guard::SelfGuardInput<'_>,
) -> Result<(), String> {
    let record_type = format!(
        "{}.{}",
        route.render_facts.domain, route.render_facts.entity_table
    );
    attach(
        route,
        &AttachInput {
            rbac: facts.config.rbac.as_ref(),
            record_type: &record_type,
            row_lock: facts.row_lock,
            key_bypass: facts.key_bypass,
        },
    )
}

/// [`attach`] for an aggregate child operation: its duty is about the
/// aggregate root.
pub(super) async fn attach_to_root(
    route: &mut ServiceOpRoute,
    ctx: &super::routes::ChildOpCtx<'_>,
    root_title: &str,
) -> Result<(), String> {
    if ctx.config.rbac.is_none() {
        return Ok(());
    }
    let root = ctx
        .db
        .get_schema(root_title)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("aggregate root `{root_title}` is not in the graph"))?;
    attach(
        route,
        &AttachInput {
            rbac: ctx.config.rbac.as_ref(),
            record_type: &format!("{}.{}", ctx.domain, root.pg_table_name()),
            row_lock: ctx.row_lock,
            key_bypass: ctx.surface.is_none_or(|policy| policy.key_bypass),
        },
    )
}

/// Attach the gate to a writing route. A read performs no duty, and a 501
/// seam does nothing.
pub(super) fn attach(route: &mut ServiceOpRoute, input: &AttachInput<'_>) -> Result<(), String> {
    let duties = duties_for(input.rbac, &route.capabilities);
    if duties.is_empty() {
        return Ok(());
    }
    if let Some(both) = duties
        .iter()
        .find(|duty| route.capabilities.contains(&duty.partner))
    {
        return Err(both_sides(&route.service, &route.op_name, both));
    }
    let id = match &route.execution {
        ExecutionKind::Read
        | ExecutionKind::ProjectionRead { .. }
        | ExecutionKind::SqlRead { .. }
        | ExecutionKind::Evaluate { .. }
        | ExecutionKind::Seam { .. } => return Ok(()),
        ExecutionKind::Composite { .. } => {
            return Err(on_composite(&route.service, &route.op_name, &duties[0]));
        }
        ExecutionKind::Create { .. } => "response.id".to_string(),
        ExecutionKind::ChildOp {
            action: ChildAction::Add | ChildAction::Save | ChildAction::Remove,
            ..
        } => "parent_id".to_string(),
        ExecutionKind::ContainedAdd { .. }
        | ExecutionKind::Delete
        | ExecutionKind::Update { .. }
        | ExecutionKind::Body { .. }
        | ExecutionKind::Manual { .. } => route.render_facts.id_param.clone(),
    };
    let block = render(&duties, input, &id);
    let (prelude, after_create) = if matches!(route.execution, ExecutionKind::Create { .. }) {
        (String::new(), format!("\n{}", block.trim_end()))
    } else {
        (block, String::new())
    };
    route.separation = Some(SeparationGate {
        duties,
        record_type: input.record_type.to_string(),
        keys_exempt: input.key_bypass,
        prelude,
        after_create,
    });
    Ok(())
}

fn both_sides(service: &str, op: &str, duty: &Duty) -> String {
    format!(
        "service op `{service}.{op}` carries both `{}` and `{}`, the two sides of \
         `[rbac.separation_of_duties] {}`: nobody could perform it",
        duty.duty, duty.partner, duty.rule
    )
}

fn on_composite(service: &str, op: &str, duty: &Duty) -> String {
    format!(
        "composite service op `{service}.{op}` carries `{}` of `[rbac.separation_of_duties] \
         {}`: a composite writes several records, so put the capability on the step \
         operation that performs the duty",
        duty.duty, duty.rule
    )
}

fn render(duties: &[Duty], input: &AttachInput<'_>, id: &str) -> String {
    let duties_json = serde_json::to_string(duties).unwrap_or_else(|_| "[]".to_string());
    let sql = rust_string_literal(&format!(
        "SELECT platform.separation_of_duties_gate('{}', $1, '{}'::jsonb, $2)",
        input.record_type.replace('\'', "''"),
        duties_json.replace('\'', "''"),
    ));
    let enforce = if input.key_bypass {
        "api_key_info.role != \"api_key\""
    } else {
        "true"
    };
    let db_error = "|e| AppError::from_db_error(e).with_correlation_id(correlation_id)";
    let query = match input.row_lock {
        RowLock::Cornucopia => format!(
            concat!(
                "crate::db_client::TypedClient::query_typed_one(\n",
                "            unit.conn(),\n",
                "            {sql},\n",
                "            &[\n",
                "                (&duty_record, tokio_postgres::types::Type::UUID),\n",
                "                (&duty_enforced, tokio_postgres::types::Type::BOOL),\n",
                "            ],\n",
                "        )\n",
                "        .await\n",
                "        .and_then(|row| row.try_get(0))\n",
                "        .map_err({db_error})?",
            ),
            sql = sql,
            db_error = db_error,
        ),
        RowLock::SeaOrm | RowLock::SeaOrmLazy => {
            let conn = if input.row_lock == RowLock::SeaOrmLazy {
                format!("unit.conn().await.map_err({db_error})?")
            } else {
                "unit.conn()".to_string()
            };
            format!(
                concat!(
                    "sea_orm::ConnectionTrait::query_one_raw(\n",
                    "            {conn},\n",
                    "            sea_orm::Statement::from_sql_and_values(\n",
                    "                sea_orm::DatabaseBackend::Postgres,\n",
                    "                {sql},\n",
                    "                [duty_record.into(), duty_enforced.into()],\n",
                    "            ),\n",
                    "        )\n",
                    "        .await\n",
                    "        .map_err({db_error})?\n",
                    "        .ok_or_else(|| AppError::internal(\"the separation-of-duties gate answered no row\").with_correlation_id(correlation_id))?\n",
                    "        .try_get_by_index(0)\n",
                    "        .map_err({db_error})?",
                ),
                conn = conn,
                sql = sql,
                db_error = db_error,
            )
        }
    };
    let rules: BTreeSet<&str> = duties.iter().map(|d| d.rule.as_str()).collect();
    format!(
        concat!(
            "    // Separation of duties (issue #968, `{rules}`): refuse the caller who\n",
            "    // performed the other side on this record, else record this duty. Same\n",
            "    // transaction as the write, so a failed operation records nothing.\n",
            "    {{\n",
            "        let duty_record: uuid::Uuid = {id};\n",
            "        let duty_enforced: bool = {enforce};\n",
            "        let refused: Option<String> = {query};\n",
            "        if let Some(reason) = refused {{\n",
            "            return Err(AppError::forbidden(reason).with_correlation_id(correlation_id));\n",
            "        }}\n",
            "    }}\n",
        ),
        rules = rules.into_iter().collect::<Vec<_>>().join("`, `"),
        id = id,
        enforce = enforce,
        query = query,
    )
}

/// What the graph makes impossible, as named refusals: an operation holding
/// both sides, a composite holding one, and a rule whose two sides never
/// meet on one record (it would silently guard nothing).
pub async fn separation_refusals(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    workers_topology: bool,
) -> Result<Vec<String>, GraphError> {
    let rbac = config.rbac.as_ref();
    let rules = crate::separation_of_duties::rules(rbac);
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let mut refusals = BTreeSet::new();
    for model in &db.get_ddd_models().await? {
        for service in &model.services {
            for op in service.operations.iter().filter(|op| !op.is_protected) {
                let duties = duties_for(rbac, &op.capabilities);
                if let Some(both) = duties
                    .iter()
                    .find(|duty| op.capabilities.contains(&duty.partner))
                {
                    refusals.insert(both_sides(&service.name, &op.name, both));
                } else if let Some(duty) = duties.first()
                    && op.is_composite()
                {
                    refusals.insert(on_composite(&service.name, &op.name, duty));
                }
            }
        }
    }
    if !refusals.is_empty() {
        return Ok(refusals.into_iter().collect());
    }
    // Which records each duty is performed on.
    let body = BodyRenderContext {
        workers_topology,
        ..Default::default()
    };
    let mut performed: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for schema in db.list_schemas(None).await? {
        let Some(domain) = schema.domain.as_deref() else {
            continue;
        };
        if !schema.is_entity || !config.domains.contains_key(domain) {
            continue;
        }
        // A lowering refusal is reported by its own check.
        let Ok(routes) = routes_for_entity(db, config, domain, &schema.title, &body).await else {
            continue;
        };
        for gate in routes.iter().filter_map(|route| route.separation.as_ref()) {
            for duty in &gate.duties {
                performed
                    .entry(duty.duty.clone())
                    .or_default()
                    .insert(gate.record_type.clone());
            }
        }
    }
    let none = BTreeSet::new();
    for rule in &rules {
        let [a, b] = &rule.pair;
        let (on_a, on_b) = (
            performed.get(a).unwrap_or(&none),
            performed.get(b).unwrap_or(&none),
        );
        if on_a.is_empty() || on_b.is_empty() {
            for capability in [(a, on_a), (b, on_b)]
                .into_iter()
                .filter(|(_, on)| on.is_empty())
                .map(|(capability, _)| capability)
            {
                refusals.insert(format!(
                    "`[rbac.separation_of_duties] {}`: no writing service operation with a \
                     route carries `{capability}`, so the rule would never apply",
                    rule.name
                ));
            }
        } else if on_a.is_disjoint(on_b) {
            refusals.insert(format!(
                "`[rbac.separation_of_duties] {}`: `{a}` is performed on {} and `{b}` on {} \
                 — the rule compares who acted on ONE record, and these never share one",
                rule.name,
                on_a.iter().cloned().collect::<Vec<_>>().join(", "),
                on_b.iter().cloned().collect::<Vec<_>>().join(", "),
            ));
        }
    }
    Ok(refusals.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rbac() -> RbacConfig {
        toml::from_str(
            r#"[separation_of_duties]
approval = { pair = ["Prepare", "Approve"], tenant_configurable = true }
"#,
        )
        .expect("rbac parses")
    }

    fn caps(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn either_side_names_the_other_as_its_partner() {
        let duties = duties_for(Some(&rbac()), &caps(&["Approve", "Other"]));
        assert_eq!(duties.len(), 1);
        assert_eq!(
            (duties[0].duty.as_str(), duties[0].partner.as_str()),
            ("Approve", "Prepare")
        );
        assert!(duties_for(Some(&rbac()), &caps(&["Other"])).is_empty());
        assert!(duties_for(None, &caps(&["Approve"])).is_empty());
    }

    #[test]
    fn the_gate_runs_on_the_unit_and_exempts_only_bypassed_keys() {
        let duties = duties_for(Some(&rbac()), &caps(&["Approve"]));
        let block = |row_lock, key_bypass| {
            render(
                &duties,
                &AttachInput {
                    rbac: None,
                    record_type: "payroll.pay_run",
                    row_lock,
                    key_bypass,
                },
                "pay_run_id",
            )
        };
        let sea = block(RowLock::SeaOrm, true);
        assert!(
            sea.contains("let duty_record: uuid::Uuid = pay_run_id;"),
            "{sea}"
        );
        assert!(
            sea.contains("let duty_enforced: bool = api_key_info.role != \"api_key\";"),
            "{sea}"
        );
        assert!(sea.contains("            unit.conn(),\n"), "{sea}");
        assert!(sea.contains("platform.separation_of_duties_gate('payroll.pay_run', $1,"));
        let lazy = block(RowLock::SeaOrmLazy, false);
        assert!(lazy.contains("unit.conn().await.map_err("), "{lazy}");
        assert!(lazy.contains("let duty_enforced: bool = true;"), "{lazy}");
        let worker = block(RowLock::Cornucopia, false);
        assert!(worker.contains("TypedClient::query_typed_one("), "{worker}");
    }
}
