//! Separation of duties per record (issue #968):
//! `[rbac.separation_of_duties]` in `domains.toml`.
//!
//! The `.actor` policy's `never_both` is decided per ROLE at generation
//! time: a role holding both sides is refused. A configured rule is decided
//! per PERSON at run time: every write under one of the pair's capabilities
//! records who did it on which record, and the other side is refused to the
//! same principal on that record. An organization may switch a
//! `tenant_configurable` rule off through the generated
//! `/separation-of-duties` routes.
//!
//! This module owns the facts every plane reads (the rules, the pairs that
//! leave the role-level check) and the migration. The route block is
//! [`crate::ddd::service_ops::separation`].

use std::path::Path;

use codegraph_config::config::{DomainConfig, RbacConfig, SeparationDefault};
use serde::Serialize;

use crate::ProjectConfig;
use crate::db::dialect::DatabaseTarget;
use crate::error::Result;
use crate::output::render_template;
use crate::traits::GeneratedFile;

/// The ledger, the per-organization settings and their functions: a static
/// file after the operation-job band.
pub const MIGRATION_FILE: &str = "027000_separation_of_duties.sql";

/// One rule as the templates and the route block read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rule {
    pub name: String,
    pub pair: [String; 2],
    pub default_enforced: bool,
    pub tenant_configurable: bool,
}

/// The configured rules, in name order.
pub fn rules(rbac: Option<&RbacConfig>) -> Vec<Rule> {
    rbac.into_iter()
        .flat_map(|rbac| &rbac.separation_of_duties)
        .map(|(name, rule)| Rule {
            name: name.clone(),
            pair: rule.pair.clone(),
            default_enforced: rule.default == SeparationDefault::Enforced,
            tenant_configurable: rule.tenant_configurable,
        })
        .collect()
}

/// Whether a configured rule covers the pair `{a, b}`.
pub fn covers(rbac: Option<&RbacConfig>, a: &str, b: &str) -> bool {
    rbac.is_some_and(|rbac| {
        rbac.separation_of_duties
            .values()
            .any(|rule| rule.pair.iter().any(|c| c == a) && rule.pair.iter().any(|c| c == b))
            && a != b
    })
}

/// The `never_both` groups still decided per role: a pair a configured rule
/// covers leaves its group, whose other pairs stay.
pub fn role_level_groups(rbac: Option<&RbacConfig>, groups: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for group in groups {
        let pairs: Vec<[&String; 2]> = group
            .iter()
            .enumerate()
            .flat_map(|(i, a)| group[i + 1..].iter().map(move |b| [a, b]))
            .collect();
        if !pairs.iter().any(|[a, b]| covers(rbac, a, b)) {
            out.push(group);
            continue;
        }
        out.extend(
            pairs
                .into_iter()
                .filter(|[a, b]| !covers(rbac, a, b))
                .map(|[a, b]| vec![a.clone(), b.clone()]),
        );
    }
    out
}

/// What the run's project settings make impossible, as named config errors
/// (checked before any tree is written).
pub fn project_refusals(config: &DomainConfig, project: &ProjectConfig) -> Vec<String> {
    let rules = rules(config.rbac.as_ref());
    if rules.is_empty() {
        return Vec::new();
    }
    let mut refusals = Vec::new();
    if project.database.database_target != DatabaseTarget::Postgres {
        refusals.push(format!(
            "[rbac.separation_of_duties] needs a Postgres database (the duties ledger is a \
             Postgres function); database_target is {:?}",
            project.database.database_target
        ));
    }
    if !project.auth_api_routes_served() {
        for rule in rules.iter().filter(|rule| rule.tenant_configurable) {
            refusals.push(format!(
                "[rbac.separation_of_duties] {}: tenant_configurable = true needs the \
                 generated `/separation-of-duties` routes, which are served with the \
                 identity routes (auth_api_routes = true, without atproto)",
                rule.name
            ));
        }
    }
    refusals
}

/// The migration, when some rule is configured.
pub fn migration(
    tera: &tera::Tera,
    config: &DomainConfig,
    output_dir: &Path,
) -> Result<Option<GeneratedFile>> {
    if rules(config.rbac.as_ref()).is_empty() {
        return Ok(None);
    }
    Ok(Some(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join(MIGRATION_FILE),
        content: render_template(
            tera,
            "db/separation_of_duties_migration.tera",
            &serde_json::json!({}),
        )?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rbac() -> RbacConfig {
        toml::from_str(
            r#"[separation_of_duties]
pay_run_approval = { pair = ["Prepare", "Approve"], tenant_configurable = true }
"#,
        )
        .expect("rbac parses")
    }

    fn group(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_rule_is_enforced_by_default() {
        let rules = rules(Some(&rbac()));
        assert_eq!(rules.len(), 1);
        assert!(rules[0].default_enforced && rules[0].tenant_configurable);
    }

    #[test]
    fn a_covered_pair_leaves_the_role_level_check_and_the_others_stay() {
        let rbac = rbac();
        assert!(role_level_groups(Some(&rbac), vec![group(&["Approve", "Prepare"])]).is_empty());
        assert_eq!(
            role_level_groups(Some(&rbac), vec![group(&["Prepare", "Approve", "Pay"])]),
            vec![group(&["Prepare", "Pay"]), group(&["Approve", "Pay"])]
        );
        let untouched = vec![group(&["Prepare", "Pay"])];
        assert_eq!(role_level_groups(Some(&rbac), untouched.clone()), untouched);
        assert_eq!(role_level_groups(None, untouched.clone()), untouched);
    }

    #[test]
    fn project_settings_that_cannot_carry_a_rule_are_refused() {
        let config = codegraph_config::config::parse_domain_config_str(
            "[domains]\n[rbac.separation_of_duties]\n\
             pay_run_approval = { pair = [\"Prepare\", \"Approve\"], tenant_configurable = true }",
        )
        .expect("config parses");
        let mut project = ProjectConfig::default();
        assert_eq!(project_refusals(&config, &project), Vec::<String>::new());
        project.codegen.auth_api_routes = false;
        let refusals = project_refusals(&config, &project);
        assert_eq!(refusals.len(), 1);
        assert!(refusals[0].contains("pay_run_approval"), "{refusals:?}");
        project.database.database_target = DatabaseTarget::Sqlite;
        assert!(project_refusals(&config, &project)[0].contains("Postgres"));
    }
}
