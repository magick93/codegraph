//! Restore and purge — the lifecycle operations a `.ddd` lifecycle's
//! scoped capabilities unlock (issue #1049 slice B).
//!
//! An `.actor` capability `scope Restore` (or `scope Purge`) on a class
//! that soft-deletes makes its entity expose:
//!
//! * `restore` — clear the soft-delete marker of a deleted row (a Status
//!   marker takes the target state from the request);
//! * `purge` — hard-delete a soft-deleted row.
//!
//! Both refuse a live row (409) and an unknown one (404). Upstream E0751
//! already guarantees a scoped capability names a soft-deleting class; the
//! gate here (`soft_delete.is_some()`) is the stale-artifact backstop.
//!
//! [`lifecycle_ops`] is the ONE derivation the repository trait, both
//! repository impls, the command plane, the handler and the router read,
//! so the planes cannot disagree on which methods exist.
//! [`capability_holders`] resolves who may call them — the session roles
//! whose effective permits hold the capability unconditionally, with
//! API keys per `api_key_mode` — and is shared with the
//! `CollectionVisibility` read gate.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::CapabilityScope;

use crate::ProjectConfig;
use crate::error::Result;

/// The lifecycle operations an entity exposes: the capability names that
/// unlock them (`None` = not exposed).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct LifecycleOps {
    /// The `scope Restore` capability on the entity's class.
    pub restore: Option<String>,
    /// The `scope Purge` capability on the entity's class.
    pub purge: Option<String>,
}

impl LifecycleOps {
    /// Whether neither operation is exposed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.restore.is_none() && self.purge.is_none()
    }
}

/// The first capability of `scope` whose class resolves to `schema_title`
/// (exact, then with the configured type suffix — the service-op rule).
pub async fn scoped_capability(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    schema_title: &str,
    scope: CapabilityScope,
) -> Result<Option<String>> {
    let type_suffix = config.defaults.type_suffix.as_str();
    for cap in db.get_capabilities().await? {
        if cap.scope != Some(scope) {
            continue;
        }
        let title =
            crate::ddd::service_ops::routes::schema_title_for_class(db, &cap.class, type_suffix)
                .await;
        if title.as_deref() == Some(schema_title) {
            return Ok(Some(cap.name));
        }
    }
    Ok(None)
}

/// The restore/purge operations of `title`: present only when the entity
/// soft-deletes and a capability of the matching scope names its class.
pub async fn lifecycle_ops(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    title: &str,
) -> Result<LifecycleOps> {
    let lifecycle = crate::lifecycle::EntityLifecycle::resolve(db, config, domain, title).await?;
    if lifecycle.soft_delete.is_none() {
        return Ok(LifecycleOps::default());
    }
    Ok(LifecycleOps {
        restore: scoped_capability(db, config, title, CapabilityScope::Restore).await?,
        purge: scoped_capability(db, config, title, CapabilityScope::Purge).await?,
    })
}

/// Who may exercise a capability at the HTTP surface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CapabilityHolders {
    /// The capability name.
    pub name: String,
    /// The session roles whose effective permits hold it unconditionally
    /// (a `when`-guarded permit is not held — fail closed).
    pub holder_roles: Vec<String>,
    /// Whether API-key sessions pass (`api_key_mode = "bypass"`, or no
    /// actor policy at all).
    pub key_bypass: bool,
}

impl CapabilityHolders {
    /// The emitted `fn {fn_name}(auth_info: &ApiKeyInfo) -> bool`, with
    /// `doc` as its doc comment lines.
    #[must_use]
    pub fn helper_fn(&self, fn_name: &str, doc: &str) -> String {
        let holders = self
            .holder_roles
            .iter()
            .map(|role| format!("\"{role}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let bypass = if self.key_bypass {
            "    if matches!(auth_info.auth_mode, crate::middleware::AuthMode::ApiKey { .. }) {\n        return true;\n    }\n"
        } else {
            ""
        };
        let doc = doc
            .lines()
            .map(|line| format!("/// {line}\n"))
            .collect::<String>();
        format!(
            "{doc}fn {fn_name}(auth_info: &ApiKeyInfo) -> bool {{\n\
             {bypass}    const HOLDERS: &[&str] = &[{holders}];\n\
             \x20   HOLDERS.contains(&auth_info.role.as_str())\n\
             }}"
        )
    }
}

/// Resolve [`CapabilityHolders`] for capability `name` through the
/// service-op policy surface (BaseJump role → actors → effective permits).
pub async fn capability_holders(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    name: String,
) -> Result<CapabilityHolders> {
    let surface = crate::ddd::service_ops::policy::PolicySurface::from_graph(
        db,
        project.api_key_authz(),
        config.rbac.as_ref(),
    )
    .await?
    .unwrap_or_default();
    let holder_roles = surface
        .roles
        .iter()
        .filter(|(_, permits)| {
            permits
                .get(&name)
                .is_some_and(|whens| whens.iter().any(Option::is_none))
        })
        .map(|(role, _)| role.clone())
        .collect();
    Ok(CapabilityHolders {
        name,
        holder_roles,
        key_bypass: surface.key_bypass || surface.roles.is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_helper_fn_lists_the_holders_and_the_key_bypass() {
        let holders = CapabilityHolders {
            name: "RestoreOrder".into(),
            holder_roles: vec!["owner".into(), "manager".into()],
            key_bypass: true,
        };
        let helper = holders.helper_fn("restore_allowed", "Restoring needs `RestoreOrder`.");
        assert!(helper.starts_with("/// Restoring needs `RestoreOrder`.\nfn restore_allowed("));
        assert!(helper.contains("AuthMode::ApiKey"));
        assert!(helper.contains(r#"const HOLDERS: &[&str] = &["owner", "manager"];"#));
        let strict = CapabilityHolders {
            key_bypass: false,
            ..holders
        };
        assert!(!strict.helper_fn("f", "d").contains("AuthMode::ApiKey"));
        assert!(LifecycleOps::default().is_empty());
    }
}
