//! Actor capabilities gate an entity's CRUD writes in the database (issue
//! #1080).
//!
//! A pherolang `.actor` capability is bound to a class (`ExecuteCheck on
//! ComplianceCheck`). Service ops on that class already enforce it in the
//! handler, but the generated CRUD create/update/delete admitted any member
//! of the organization — the capabilities the actor file declares did not
//! reach the entity's own writes. This plane closes that in the database,
//! the same request round trip as the data:
//!
//! - For every ENTITY table whose class carries at least one (unscoped)
//!   capability, the migration `020100_capability_write_rls.sql` adds
//!   RESTRICTIVE `capability_write_{insert,update,delete}` policies
//!   (`TO app_user, api_key`). A write passes when the session's BaseJump
//!   org role (`app.role`, set by the request bundle) holds ANY capability
//!   on the class — the role → actor mapping, inheritance, `forbid` and
//!   session kinds are the service-op gate's own resolution
//!   ([`PolicySurface`]), so CRUD and service ops agree by construction.
//!   Reads are not gated (a capability names an action, not visibility).
//! - A grant `when` lowers onto the row through [`lower_when_expr`] (the
//!   policy-RLS subset); one outside that subset is a warning and the grant
//!   does NOT admit the write (fail closed).
//! - API keys: `api_key_mode = "bypass"` (the default) passes them, like the
//!   service-op gate; the agent arm (`api_key_mode = "agent" | "per_key"`)
//!   holds what agent-admitting grants permit; delegated keys carry their
//!   creator's role.
//! - A session with no role (non-HTTP system work: the case dispatcher,
//!   event consumers) passes — the `role_at_least` precedent.
//! - Denial raises P0403 `CAPABILITY_FORBIDDEN` through
//!   `public.capability_write_check`, which the generated error classifier
//!   maps to HTTP 403. The decision is the function's ARGUMENT, so it is
//!   evaluated before the call (no reliance on OR short-circuit order).
//!
//! Capabilities with a `scope` (#1049: collection visibility, restore,
//! purge) authorize their own lifecycle operations and never gate writes.
//! Neither do READ capabilities — the DSL has no verb vocabulary, so a
//! capability whose name starts with a read verb ([`READ_VERBS`]:
//! `ReadTicket`, `ViewPayslip`, `ListWorkers`, …) names visibility, not a
//! write; a class carrying only read capabilities is not write-gated.
//! Postgres only: sqlite has no RLS.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::class_title::schema_for_class;
use codegraph_core::traits::GraphQuerier;
use serde::Serialize;

use crate::GenerationEntry;
use crate::db::dialect::{DatabaseTarget, SqlDialect, dialect_for_target};
use crate::db::expr_sql::lower_when_expr;
use crate::db::policy_rls::fields_for_schema;
use crate::ddd::service_ops::PolicySurface;
use crate::error::{Error, Result};
use crate::render_template_with_project;
use crate::traits::{GeneratedFile, GlobalGenerator, GlobalGeneratorKind};
use codegraph_config::DomainConfig;

/// The migration carrying the write gates (after the policy-RLS band at
/// `020000`; the `_rls` suffix puts it in the ops harness's policy phase).
pub const CAPABILITY_WRITE_RLS_MIGRATION: &str = "020100_capability_write_rls.sql";

/// Capability-name prefixes that name a read, not a write.
pub const READ_VERBS: &[&str] = &["Read", "View", "List", "See", "Get", "Browse", "Search"];

/// Whether `name` is a read capability (a [`READ_VERBS`] prefix followed by
/// an uppercase letter, or the bare verb).
pub fn is_read_capability(name: &str) -> bool {
    READ_VERBS.iter().any(|verb| {
        name.strip_prefix(verb).is_some_and(|rest| {
            rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_uppercase())
        })
    })
}

/// The API-key session role (`scaffold/middleware.tera`).
const API_KEY_ROLE: &str = "api_key";

/// One gated entity table.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CapabilityWriteGate {
    /// The entity's schema title.
    pub title: String,
    /// Postgres schema (the domain key, #702).
    pub schema: String,
    pub table: String,
    /// The capabilities bound to the class, sorted.
    pub capabilities: Vec<String>,
    /// The SQL boolean deciding whether the session may write the row.
    pub predicate: String,
    /// Whether an API-key session (role `api_key`) may write
    /// unconditionally — false only under an agent arm lacking the grant.
    pub api_key_holds: bool,
}

/// The gates of a run plus the warnings their derivation produced.
#[derive(Debug, Default)]
pub struct CapabilityWriteGates {
    pub gates: Vec<CapabilityWriteGate>,
    pub warnings: Vec<String>,
}

fn sql_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

const SESSION_ROLE: &str = "coalesce(current_setting('app.role', true), '')";

/// Derive the write gates for the entities this run emits. Empty when the
/// graph carries no actor policy or no capability binds an emitted entity.
pub async fn capability_write_gates(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    generation_order: &[GenerationEntry],
    authz: crate::profile::ApiKeyAuthz,
) -> Result<CapabilityWriteGates> {
    let mut out = CapabilityWriteGates::default();
    let capabilities = db.get_capabilities().await.map_err(Error::Graph)?;
    if capabilities.is_empty() {
        return Ok(out);
    }
    let Some(surface) = PolicySurface::from_graph(db, authz, config.rbac.as_ref())
        .await
        .map_err(Error::Graph)?
    else {
        return Ok(out);
    };
    let emitted: BTreeSet<(&str, &str)> = generation_order
        .iter()
        .map(|e| (e.schema_title.as_str(), e.domain.as_str()))
        .collect();
    let type_suffix = &config.defaults.type_suffix;

    // title → (schema node, class as written, capability names)
    let mut by_title: BTreeMap<
        String,
        (codegraph_core::types::SchemaNode, String, BTreeSet<String>),
    > = BTreeMap::new();
    for cap in &capabilities {
        if cap.scope.is_some() || is_read_capability(&cap.name) {
            continue;
        }
        let Some(schema) = schema_for_class(db, &cap.class, type_suffix).await? else {
            continue;
        };
        let domain = schema.domain.clone().unwrap_or_default();
        if !schema.is_entity
            || schema.pg_table_name().is_empty()
            || !emitted.contains(&(schema.title.as_str(), domain.as_str()))
        {
            continue;
        }
        by_title
            .entry(schema.title.clone())
            .or_insert_with(|| (schema.clone(), cap.class.clone(), BTreeSet::new()))
            .2
            .insert(cap.name.clone());
    }

    for (title, (schema, class, caps)) in by_title {
        let fields = fields_for_schema(db, &schema).await?;
        let mut unconditional: BTreeSet<String> = BTreeSet::new();
        // Sessions without a role claim (system work) pass.
        unconditional.insert(String::new());
        if surface.key_bypass {
            unconditional.insert(API_KEY_ROLE.to_string());
        }
        let mut conditional: BTreeSet<(String, String)> = BTreeSet::new();
        for (role, permits) in &surface.roles {
            for cap in &caps {
                let Some(whens) = permits.get(cap) else {
                    continue;
                };
                for when in whens {
                    match when {
                        None => {
                            unconditional.insert(role.clone());
                        }
                        Some(source) => match lower_when_expr(source, cap, &class, &fields) {
                            Ok(sql) => {
                                conditional.insert((role.clone(), sql));
                            }
                            Err(reason) => out.warnings.push(format!(
                                "capability write gate: the `when` of capability `{cap}` \
                                 for role `{role}` cannot be lowered to SQL ({reason}); the \
                                 grant does not admit CRUD writes to `{title}`"
                            )),
                        },
                    }
                }
            }
        }
        // A role holding the capability unconditionally needs no condition.
        conditional.retain(|(role, _)| !unconditional.contains(role));
        let roles: Vec<String> = unconditional.iter().map(|r| sql_literal(r)).collect();
        let mut terms = vec![format!("{SESSION_ROLE} IN ({})", roles.join(", "))];
        for (role, sql) in &conditional {
            terms.push(format!(
                "({SESSION_ROLE} = {} AND {sql})",
                sql_literal(role)
            ));
        }
        let predicate = if terms.len() == 1 {
            terms.remove(0)
        } else {
            terms
                .iter()
                .map(|t| format!("({t})"))
                .collect::<Vec<_>>()
                .join(" OR ")
        };
        out.gates.push(CapabilityWriteGate {
            title,
            schema: schema.domain.clone().unwrap_or_default(),
            table: schema.pg_table_name().clone(),
            capabilities: caps.into_iter().collect(),
            predicate,
            api_key_holds: unconditional.contains(API_KEY_ROLE),
        });
    }
    Ok(out)
}

#[derive(Serialize)]
struct RenderedGate {
    schema: String,
    table: String,
    capabilities: String,
    check: String,
}

pub struct CapabilityWriteRlsGenerator {
    output_dir: PathBuf,
    dialect: Box<dyn SqlDialect>,
}

impl CapabilityWriteRlsGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
            dialect: dialect_for_target(DatabaseTarget::Postgres),
        }
    }

    pub fn with_dialect(mut self, dialect: Box<dyn SqlDialect>) -> Self {
        self.dialect = dialect;
        self
    }
}

#[async_trait]
impl GlobalGenerator for CapabilityWriteRlsGenerator {
    fn kind(&self) -> GlobalGeneratorKind {
        GlobalGeneratorKind::CapabilityWriteRls
    }

    fn supported_targets(&self) -> Option<Vec<DatabaseTarget>> {
        Some(vec![DatabaseTarget::Postgres])
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        generation_order: &[GenerationEntry],
        tera: &tera::Tera,
        project: &crate::ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        if !self.dialect.has_rls() {
            return Ok(vec![]);
        }
        let derived =
            capability_write_gates(db, config, generation_order, project.api_key_authz()).await?;
        for warning in &derived.warnings {
            eprintln!("warning: {warning}");
        }
        if derived.gates.is_empty() {
            return Ok(vec![]);
        }
        let gates: Vec<RenderedGate> = derived
            .gates
            .iter()
            .map(|g| {
                let qualified = format!("{}.{}", g.schema, g.table);
                let caps = g.capabilities.join(", ");
                RenderedGate {
                    check: format!(
                        "public.capability_write_check(({}), {}, {})",
                        g.predicate,
                        sql_literal(&qualified),
                        sql_literal(&caps)
                    ),
                    schema: g.schema.clone(),
                    table: g.table.clone(),
                    capabilities: caps,
                }
            })
            .collect();
        let content = render_template_with_project(
            tera,
            "db/capability_write_rls.tera",
            &serde_json::json!({ "gates": gates }),
            project,
        )?;
        Ok(vec![GeneratedFile {
            path: crate::db::migrations_root(&self.output_dir).join(CAPABILITY_WRITE_RLS_MIGRATION),
            content,
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_verbs_name_read_capabilities() {
        for read in [
            "ReadTicket",
            "ViewPayslip",
            "ListWorkers",
            "SeeDeletedOrders",
            "Read",
        ] {
            assert!(is_read_capability(read), "{read}");
        }
        for write in [
            "ExecuteCheck",
            "Readmit",
            "Viewport",
            "ApproveRefund",
            "Listen",
        ] {
            assert!(!is_read_capability(write), "{write}");
        }
    }
}
