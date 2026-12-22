//! The caller guard of a service operation (issue #1113):
//! `[service_ops."Service.op"] forbid_self = "subject.userId"` with
//! `unless_roles = ["owner"]` in `domains.toml`.
//!
//! The `.ddd` grammar has no way to name the signed-in caller yet, so the
//! rule rides the config (the `[functions]` / `[charts]` precedent). The
//! handler compares the caller's user id with the record's SUBJECT — a
//! stored field of the bound record, or a field of the record one scalar
//! reference names — after the authorize gate and before any write:
//!
//! - the caller acting on a record about themselves answers 403 naming the
//!   rule, and nothing is written;
//! - a caller holding one of `unless_roles` passes;
//! - a record with no subject (an empty reference, a NULL field) passes;
//! - a session with no user (an agent API key) passes, and under
//!   `api_key_mode = "bypass"` API-key sessions pass like every policy gate.
//!
//! A path through a reference reads the referenced row with one statement
//! on the request's own unit of work (same transaction and RLS session, on
//! both topologies — every domain shares the database).

use codegraph_config::{DomainConfig, ServiceOpGuardConfig, ServiceOpImplementation};
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::PropertyNode;
use codegraph_naming::to_snake_case;

use super::types::RowLock;
use super::when_lower::rust_string_literal;

/// The config key of an operation: `Service.op`.
pub fn config_key(service: &str, op: &str) -> String {
    format!("{service}.{op}")
}

/// The configured caller guard of `service.op`, if any.
pub fn guard_config<'c>(
    config: &'c DomainConfig,
    service: &str,
    op: &str,
) -> Option<&'c ServiceOpGuardConfig> {
    config
        .service_ops
        .get(&config_key(service, op))
        .filter(|guard| guard.forbid_self.is_some())
}

/// Whether `service.op` is `implemented = "manual"` (issue #1115).
pub fn manual_config(config: &DomainConfig, service: &str, op: &str) -> bool {
    config
        .service_ops
        .get(&config_key(service, op))
        .is_some_and(|entry| entry.implemented == Some(ServiceOpImplementation::Manual))
}

/// The module a manual operation's consumer function lives in (issue
/// #1115): `crate::domain::{domain}::{module}::manual_ops`.
pub fn manual_module(domain: &str, module: &str) -> String {
    format!("crate::domain::{domain}::{module}::manual_ops")
}

/// The lowering of a manual operation (issue #1115): the route must load
/// the record it hands the body, so the entity must expose `read`.
pub(super) fn manual_execution(
    service: &str,
    operation: &codegraph_core::types::DddServiceOperation,
    shape: &super::RouteShape<'_>,
    state: Option<super::types::ServiceOpState>,
    background: Option<super::background::BackgroundPlan>,
) -> Result<super::types::ExecutionKind, String> {
    let op = operation.name.as_str();
    if !shape.record_load {
        return Err(format!(
            "service op `{service}.{op}` is `implemented = \"manual\"`, but `{}` exposes no \
             `read`: a hand-written body runs over the route's loaded record (add `findById` \
             to the design's repository)",
            shape.entity_title
        ));
    }
    Ok(super::types::ExecutionKind::Manual {
        function: to_snake_case(op),
        module: manual_module(shape.domain, shape.entity_table),
        decisions: operation
            .decision_refs
            .iter()
            .map(|reference| {
                codegraph_naming::escape_rust_keyword(&to_snake_case(&reference.service))
            })
            .collect(),
        state,
        begin_unit: shape.statement_functions,
        background,
    })
}

/// Whether `domain` holds a routed hand-written operation (issue #1115):
/// its handlers then also emit every operation's `{fn}_in` callable and the
/// all-or-nothing bulk create a body composes.
pub async fn domain_has_manual_op(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
) -> bool {
    if !config
        .service_ops
        .values()
        .any(|entry| entry.implemented == Some(ServiceOpImplementation::Manual))
    {
        return false;
    }
    let Ok(models) = db.get_ddd_models().await else {
        return false;
    };
    for model in &models {
        for service in &model.services {
            for op in &service.operations {
                if op.is_protected || !manual_config(config, &service.name, &op.name) {
                    continue;
                }
                let Some(title) =
                    super::bind_entity(model, op, db, &config.defaults.type_suffix).await
                else {
                    continue;
                };
                if crate::entity_domain::entity_domain(db, config, &title)
                    .await
                    .as_deref()
                    == Some(domain)
                {
                    return true;
                }
            }
        }
    }
    false
}

/// Every `[service_ops]` key that names no service operation of the graph,
/// as a named refusal (a misspelt key would otherwise guard nothing).
pub fn unknown_keys(config: &DomainConfig, known: &[String]) -> Vec<String> {
    let mut keys: Vec<&String> = config.service_ops.keys().collect();
    keys.sort();
    keys.into_iter()
        .filter(|key| !known.iter().any(|k| k == *key))
        .map(|key| {
            format!(
                "`[service_ops.\"{key}\"]` names no service operation — keys are \
                 `Service.operation` as authored in the `.ddd` design"
            )
        })
        .collect()
}

fn find_prop<'p>(props: &'p [PropertyNode], name: &str) -> Option<&'p PropertyNode> {
    props
        .iter()
        .find(|p| p.name == name || to_snake_case(&p.name) == name)
}

/// What the rendered guard reads.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Subject {
    /// A field of the loaded record (`response.user_id`).
    Own { rust_name: String, optional: bool },
    /// A field of the record one reference names.
    Hop {
        fk_rust_name: String,
        fk_optional: bool,
        sql: String,
    },
}

/// The facts a rendered guard needs from the route.
pub struct SelfGuardInput<'a> {
    pub db: &'a dyn GraphQuerier,
    pub config: &'a DomainConfig,
    pub service: &'a str,
    pub op: &'a str,
    pub entity_title: &'a str,
    pub props: &'a [PropertyNode],
    pub record_load: bool,
    pub row_lock: RowLock,
    /// API-key sessions bypass the policy gates (`api_key_mode = "bypass"`).
    pub key_bypass: bool,
    /// The project's DTO wire-key casing (the client copy reads the record
    /// the API returned).
    pub casing: crate::project_config::DtoKeyCasing,
}

/// A planned caller guard: the handler block and, when the page can decide
/// it, its client copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfGuardPlan {
    /// The pre-rendered handler block.
    pub block: String,
    /// `callerMayAct(__record__?.<wire key>, [<exempt roles>])` over the
    /// [`super::client_guard::RECORD`] placeholder, for a subject that is a
    /// field of the bound record. `None` for a subject reached through a
    /// reference: the page does not hold the referenced row.
    pub client: Option<String>,
}

/// The name of the client helper the pages import from `$lib/caller`.
pub const CLIENT_HELPER: &str = "callerMayAct";

/// The client copy of a guard over the record's own field `wire_key`.
fn client_copy(wire_key: &str, guard: &ServiceOpGuardConfig) -> String {
    let roles: Vec<String> = guard
        .unless_roles
        .iter()
        .map(|role| serde_json::to_string(role).unwrap_or_else(|_| "\"\"".to_string()))
        .collect();
    format!(
        "{CLIENT_HELPER}({}?.{wire_key}, [{}])",
        super::client_guard::RECORD,
        roles.join(", ")
    )
}

/// The pre-rendered guard block, `None` when the op configures none. An
/// unresolvable path is a named generation error, never a silently missing
/// guard.
pub async fn plan_self_guard(input: SelfGuardInput<'_>) -> Result<Option<SelfGuardPlan>, String> {
    let Some(guard) = guard_config(input.config, input.service, input.op) else {
        return Ok(None);
    };
    let path = guard
        .forbid_self_path()
        .expect("guard_config keeps entries with forbid_self")
        .map_err(|e| {
            format!(
                "`[service_ops.\"{}\"]`: {e}",
                config_key(input.service, input.op)
            )
        })?;
    let key = config_key(input.service, input.op);
    if !input.record_load {
        return Err(format!(
            "`[service_ops.\"{key}\"] forbid_self`: the operation loads no record (its \
             entity `{}` exposes no `read`, or the route is collection-level), so there \
             is no subject to compare the caller with",
            input.entity_title
        ));
    }
    let subject = resolve_subject(&input, &key, &path).await?;
    let client = match &subject {
        Subject::Own { rust_name, .. } => Some(client_copy(
            &super::transitions::dto_wire_key(rust_name, input.casing),
            guard,
        )),
        Subject::Hop { .. } => None,
    };
    Ok(Some(SelfGuardPlan {
        block: render(&key, guard, &subject, input.row_lock, input.key_bypass),
        client,
    }))
}

async fn resolve_subject(
    input: &SelfGuardInput<'_>,
    key: &str,
    path: &[String],
) -> Result<Subject, String> {
    let missing = |field: &str, entity: &str| {
        format!(
            "`[service_ops.\"{key}\"] forbid_self = \"{}\"`: `{entity}` has no stored \
             field `{field}`",
            path.join(".")
        )
    };
    if let [field] = path {
        let prop =
            find_prop(input.props, field).ok_or_else(|| missing(field, input.entity_title))?;
        if prop.is_array {
            return Err(format!(
                "`[service_ops.\"{key}\"] forbid_self`: `{field}` is many-valued; the \
                 subject must be one value"
            ));
        }
        return Ok(Subject::Own {
            rust_name: prop.rust_field_name().clone(),
            optional: prop.is_nullable,
        });
    }
    let (reference, field) = (&path[0], &path[1]);
    let fk =
        find_prop(input.props, reference).ok_or_else(|| missing(reference, input.entity_title))?;
    let is_ref = !fk.is_array
        && fk.effective_kind()
            == Some(codegraph_type_contracts::RefClassificationKind::EntityReference);
    let Some(target) = fk
        .ref_target
        .as_deref()
        .filter(|_| is_ref)
        .map(super::direct_load::ref_target_stem)
    else {
        return Err(format!(
            "`[service_ops.\"{key}\"] forbid_self`: `{reference}` of `{}` is not a \
             single reference to another entity",
            input.entity_title
        ));
    };
    let suffix = &input.config.defaults.type_suffix;
    let mut schema = input
        .db
        .get_schema(target)
        .await
        .map_err(|e| e.to_string())?;
    if schema.is_none() && !target.ends_with(suffix.as_str()) {
        schema = input
            .db
            .get_schema(&format!("{target}{suffix}"))
            .await
            .map_err(|e| e.to_string())?;
    }
    let Some(schema) = schema else {
        return Err(format!(
            "`[service_ops.\"{key}\"] forbid_self`: the reference `{reference}` names \
             `{target}`, which is not in the graph"
        ));
    };
    let Some(domain) = schema.domain.clone() else {
        return Err(format!(
            "`[service_ops.\"{key}\"] forbid_self`: `{}` carries no domain",
            schema.title
        ));
    };
    let target_props = input
        .db
        .get_properties(&schema.title)
        .await
        .map_err(|e| e.to_string())?;
    let prop = find_prop(&target_props, field).ok_or_else(|| missing(field, &schema.title))?;
    if prop.is_array {
        return Err(format!(
            "`[service_ops.\"{key}\"] forbid_self`: `{field}` of `{}` is many-valued; \
             the subject must be one value",
            schema.title
        ));
    }
    let live =
        crate::lifecycle::EntityLifecycle::resolve(input.db, input.config, &domain, &schema.title)
            .await
            .map_err(|e| e.to_string())?
            .soft_delete
            .map(|marker| marker.sql_live(&format!("\"{}\"", marker.column)));
    let mut sql = format!(
        "SELECT \"{}\"::text FROM \"{domain}\".\"{}\" WHERE \"id\" = $1",
        prop.pg_column_name(),
        schema.pg_table_name()
    );
    if let Some(live) = live {
        sql.push_str(&format!(" AND {live}"));
    }
    Ok(Subject::Hop {
        fk_rust_name: fk.rust_field_name().clone(),
        fk_optional: fk.is_nullable,
        sql,
    })
}

fn render(
    key: &str,
    guard: &ServiceOpGuardConfig,
    subject: &Subject,
    row_lock: RowLock,
    key_bypass: bool,
) -> String {
    let message = rust_string_literal(&format!(
        "`{key}`: the caller cannot act on a record about themselves (forbid_self {})",
        guard.forbid_self.as_deref().unwrap_or_default()
    ));
    let mut exempt: Vec<String> = guard
        .unless_roles
        .iter()
        .map(|role| rust_string_literal(role))
        .collect();
    if key_bypass {
        exempt.push(rust_string_literal("api_key"));
    }
    let role_check = if exempt.is_empty() {
        String::new()
    } else {
        format!(
            " && !matches!(api_key_info.role.as_str(), {})",
            exempt.join(" | ")
        )
    };
    let db_error = "|e| AppError::from_db_error(e).with_correlation_id(correlation_id)";
    let read = match subject {
        Subject::Own {
            rust_name,
            optional: false,
        } => format!(
            "        let subject: Option<String> = Some(response.{rust_name}.to_string());\n"
        ),
        Subject::Own {
            rust_name,
            optional: true,
        } => format!(
            "        let subject: Option<String> = response.{rust_name}.as_ref().map(|v| v.to_string());\n"
        ),
        Subject::Hop {
            fk_rust_name,
            fk_optional,
            sql,
        } => {
            let id = if *fk_optional {
                format!("response.{fk_rust_name}")
            } else {
                format!("Some(response.{fk_rust_name})")
            };
            let sql = rust_string_literal(sql);
            let query = match row_lock {
                RowLock::Cornucopia => format!(
                    concat!(
                        "crate::db_client::TypedClient::query_typed_opt(\n",
                        "                unit.conn(),\n",
                        "                {sql},\n",
                        "                &[(&id, tokio_postgres::types::Type::UUID)],\n",
                        "            )\n",
                        "            .await\n",
                        "            .map_err({db_error})?\n",
                        "            .and_then(|row| row.try_get::<_, Option<String>>(0).ok().flatten())",
                    ),
                    sql = sql,
                    db_error = db_error,
                ),
                RowLock::SeaOrm | RowLock::SeaOrmLazy => {
                    let conn = if row_lock == RowLock::SeaOrmLazy {
                        format!("unit.conn().await.map_err({db_error})?")
                    } else {
                        "unit.conn()".to_string()
                    };
                    format!(
                        concat!(
                            "sea_orm::ConnectionTrait::query_one_raw(\n",
                            "                {conn},\n",
                            "                sea_orm::Statement::from_sql_and_values(\n",
                            "                    sea_orm::DatabaseBackend::Postgres,\n",
                            "                    {sql},\n",
                            "                    [id.into()],\n",
                            "                ),\n",
                            "            )\n",
                            "            .await\n",
                            "            .map_err({db_error})?\n",
                            "            .and_then(|row| row.try_get_by_index::<Option<String>>(0).ok().flatten())",
                        ),
                        conn = conn,
                        sql = sql,
                        db_error = db_error,
                    )
                }
            };
            format!(
                concat!(
                    "        // The subject is reached through a reference: one\n",
                    "        // statement on this request's unit (same transaction and\n",
                    "        // RLS session).\n",
                    "        let subject: Option<String> = match {id} {{\n",
                    "            Some(id) => {query},\n",
                    "            None => None,\n",
                    "        }};\n",
                ),
                id = id,
                query = query,
            )
        }
    };
    format!(
        concat!(
            "    // Issue #1113: `forbid_self` — the caller may not act on a record\n",
            "    // about themselves{unless}. A session with no user passes.\n",
            "    if !api_key_info.user_id.is_nil(){role_check} {{\n",
            "{read}",
            "        if subject.as_deref() == Some(api_key_info.user_id.to_string().as_str()) {{\n",
            "            return Err(AppError::forbidden({message}.to_string()).with_correlation_id(correlation_id));\n",
            "        }}\n",
            "    }}\n",
        ),
        unless = if guard.unless_roles.is_empty() {
            String::new()
        } else {
            format!(" unless their role is {}", guard.unless_roles.join(" or "))
        },
        role_check = role_check,
        read = read,
        message = message,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard(path: &str, roles: &[&str]) -> ServiceOpGuardConfig {
        ServiceOpGuardConfig {
            forbid_self: Some(path.to_string()),
            unless_roles: roles.iter().map(|r| r.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn an_own_field_compares_the_loaded_record() {
        let block = render(
            "ReviewService.approve",
            &guard("userId", &["owner"]),
            &Subject::Own {
                rust_name: "user_id".to_string(),
                optional: false,
            },
            RowLock::SeaOrm,
            true,
        );
        assert!(
            block.contains(
                r#"if !api_key_info.user_id.is_nil() && !matches!(api_key_info.role.as_str(), "owner" | "api_key") {"#
            ),
            "{block}"
        );
        assert!(
            block.contains("let subject: Option<String> = Some(response.user_id.to_string());"),
            "{block}"
        );
        assert!(block.contains("return Err(AppError::forbidden("), "{block}");
    }

    #[test]
    fn a_reference_reads_the_subject_on_the_unit() {
        let sql =
            r#"SELECT "user_id"::text FROM "hr"."person" WHERE "id" = $1 AND "deleted_at" IS NULL"#;
        let subject = Subject::Hop {
            fk_rust_name: "subject_id".to_string(),
            fk_optional: true,
            sql: sql.to_string(),
        };
        let cornucopia = render(
            "ReviewService.approve",
            &guard("subject.userId", &[]),
            &subject,
            RowLock::Cornucopia,
            false,
        );
        assert!(cornucopia.contains("let subject: Option<String> = match response.subject_id {"));
        assert!(cornucopia.contains(
            "crate::db_client::TypedClient::query_typed_opt(\n                unit.conn(),"
        ));
        assert!(
            cornucopia.contains("if !api_key_info.user_id.is_nil() {"),
            "no exempt roles and no key bypass: {cornucopia}"
        );
        let seaorm = render(
            "ReviewService.approve",
            &guard("subject.userId", &[]),
            &subject,
            RowLock::SeaOrmLazy,
            false,
        );
        assert!(seaorm.contains("unit.conn().await.map_err("), "{seaorm}");
        assert!(
            seaorm.contains("row.try_get_by_index::<Option<String>>(0)"),
            "{seaorm}"
        );
    }

    #[test]
    fn a_path_is_one_or_two_identifiers() {
        assert!(guard("a.b.c", &[]).forbid_self_path().unwrap().is_err());
        assert!(guard("", &[]).forbid_self_path().unwrap().is_err());
        assert_eq!(
            guard("subject.userId", &[])
                .forbid_self_path()
                .unwrap()
                .unwrap(),
            vec!["subject".to_string(), "userId".to_string()]
        );
    }

    #[test]
    fn the_client_copy_reads_the_records_own_field_with_the_exempt_roles() {
        assert_eq!(
            client_copy("user_id", &guard("userId", &["owner", "hr_admin"])),
            "callerMayAct(__record__?.user_id, [\"owner\", \"hr_admin\"])"
        );
        assert_eq!(
            client_copy("userId", &guard("userId", &[])),
            "callerMayAct(__record__?.userId, [])"
        );
    }
}
