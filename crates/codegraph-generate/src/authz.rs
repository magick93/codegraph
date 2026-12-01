//! Session role → `.actor` actor mapping (issue #239).
//!
//! Generated apps authenticate sessions with an org ROLE (BaseJump
//! `account_role` / the `[rbac] roles_hierarchy`); the authorization plane
//! speaks pherolang ACTORS. Every plane that bridges the two — the service-op
//! authorize fns (`ddd::service_ops::PolicySurface`), the case gate
//! (`cases::authz`), the Cedar case policies (`cases::cedar`) and the IFML
//! hydration layouts — reads THIS resolver, so they cannot disagree.
//!
//! Resolution per role: the domains.toml `[rbac.role_actors]` entry when
//! present (only actors the policy declares are kept), else the BaseJump
//! convention — the actor whose snake_case name IS the role; else `owner` →
//! the first actor, `member` → the last; else none. With no
//! `[rbac.role_actors]` table every plane renders exactly as before.

use codegraph_config::config::{RbacConfig, default_roles_hierarchy};
use codegraph_naming::to_snake_case;

/// The BaseJump account roles the generated middleware has always resolved,
/// in the order every plane has always rendered them.
pub const BASEJUMP_ROLES: [&str; 4] = ["owner", "member", "manager", "employee"];

/// The session roles a JWT session can carry: the four BaseJump roles (in
/// their historical render order, so existing output is byte-identical),
/// then every additional role of the configured `[rbac] roles_hierarchy`
/// (issue #239 — a custom role such as `hr_admin` now gets an arm instead
/// of being denied everything).
pub fn session_roles(rbac: Option<&RbacConfig>) -> Vec<String> {
    let hierarchy = hierarchy(rbac);
    let mut roles: Vec<String> = BASEJUMP_ROLES.iter().map(|r| r.to_string()).collect();
    for role in hierarchy {
        if !roles.contains(&role) {
            roles.push(role);
        }
    }
    roles
}

/// The `[rbac] roles_hierarchy` in force (highest privilege first).
pub fn hierarchy(rbac: Option<&RbacConfig>) -> Vec<String> {
    rbac.map(RbacConfig::hierarchy_or_default)
        .unwrap_or_else(default_roles_hierarchy)
}

/// The actors a session holding `role` acts as (see the module docs).
pub fn role_actors(rbac: Option<&RbacConfig>, role: &str, actor_names: &[String]) -> Vec<String> {
    if let Some(mapped) = rbac
        .and_then(|rbac| rbac.role_actors.as_ref())
        .and_then(|map| map.get(role))
    {
        return mapped
            .iter()
            .filter(|actor| actor_names.contains(actor))
            .cloned()
            .collect();
    }
    convention_role_actors(role, actor_names)
}

/// The BaseJump naming convention alone (no configured mapping).
pub fn convention_role_actors(role: &str, actor_names: &[String]) -> Vec<String> {
    let snake_match = actor_names.iter().find(|a| to_snake_case(a) == role);
    match (role, snake_match, actor_names.first(), actor_names.last()) {
        (_, Some(a), _, _) => vec![a.clone()],
        ("owner", None, Some(first), _) => vec![first.clone()],
        ("member", None, _, Some(last)) => vec![last.clone()],
        _ => Vec::new(),
    }
}

/// `[rbac.role_actors]` entries naming an actor the policy does not declare,
/// as `(role, actor)` pairs in map order — a validation error: the mapping
/// would silently drop the actor and the role would hold nothing.
pub fn unknown_role_actors(
    rbac: Option<&RbacConfig>,
    actor_names: &[String],
) -> Vec<(String, String)> {
    let Some(map) = rbac.and_then(|rbac| rbac.role_actors.as_ref()) else {
        return Vec::new();
    };
    map.iter()
        .flat_map(|(role, actors)| {
            actors
                .iter()
                .filter(|actor| !actor_names.contains(actor))
                .map(move |actor| (role.clone(), actor.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn rbac(map: &[(&str, &[&str])]) -> RbacConfig {
        let mut role_actors = BTreeMap::new();
        for (role, actors) in map {
            role_actors.insert(role.to_string(), names(actors));
        }
        RbacConfig {
            roles_hierarchy: Some(names(&[
                "owner", "manager", "member", "employee", "hr_admin",
            ])),
            role_actors: Some(role_actors),
        }
    }

    #[test]
    fn without_a_map_the_convention_is_unchanged() {
        let actors = names(&["Admin", "Agent", "Customer"]);
        assert_eq!(role_actors(None, "owner", &actors), names(&["Admin"]));
        assert_eq!(role_actors(None, "member", &actors), names(&["Customer"]));
        assert!(role_actors(None, "manager", &actors).is_empty());
        let snake = names(&["Owner", "Manager", "Member"]);
        assert_eq!(role_actors(None, "manager", &snake), names(&["Manager"]));
        assert_eq!(
            session_roles(None),
            names(&["owner", "member", "manager", "employee"])
        );
    }

    #[test]
    fn a_mapped_role_reaches_any_actor_and_keeps_only_declared_ones() {
        let actors = names(&["Admin", "Agent", "Finance"]);
        let config = rbac(&[("hr_admin", &["Finance", "Ghost"]), ("owner", &["Agent"])]);
        assert_eq!(
            role_actors(Some(&config), "hr_admin", &actors),
            names(&["Finance"])
        );
        // The map wins over the convention for a mapped role…
        assert_eq!(
            role_actors(Some(&config), "owner", &actors),
            names(&["Agent"])
        );
        // …and the convention still answers an unmapped one.
        assert_eq!(
            role_actors(Some(&config), "member", &actors),
            names(&["Finance"])
        );
        assert_eq!(
            unknown_role_actors(Some(&config), &actors),
            vec![("hr_admin".to_string(), "Ghost".to_string())]
        );
        assert_eq!(
            session_roles(Some(&config)).last().map(String::as_str),
            Some("hr_admin")
        );
    }
}
