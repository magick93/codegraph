//! The `?include_deleted=` role gate (issue #792).
//!
//! The soft-delete read toggle is a PRIVILEGED read: honoring it requires
//! more than a session. Two layers, both required:
//!
//! 1. **Authentication** — already in place (`scaffold/middleware.tera`'s
//!    `auth_middleware` authenticates every `/api` request and inserts
//!    `AuthInfo` into the request extensions). Nothing new.
//! 2. **Role gate** — the session's JWT role must rank `manager`-or-better
//!    in the domain's role hierarchy
//!    (`codegraph_config::config::default_roles_hierarchy()` = owner,
//!    manager, member, employee; `[rbac] roles_hierarchy` overrides). Rank
//!    is the index — lower index = higher privilege. An under-privileged
//!    session sending `?include_deleted=true` answers 403 naming the
//!    requirement; absent/`false` needs no gate (today's read behaviour).
//!
//! API-key sessions bypass the role gate — the `permission_middleware.tera`
//! precedent (`AuthMode::ApiKey { .. } => true`): a key's authority is its
//! RLS scopes (#169), and API-key sessions carry `role: "api_key"`, which is
//! not a hierarchy role. Without the bypass every generated hurl contract
//! and machine consumer would 403.
//!
//! Fail closed: a hierarchy without `manager` (or an unknown role) refuses
//! everything.
//!
//! ONE spec function ([`include_deleted_role_allows`]) is consumed by the
//! generator so the emitted helper and these KATs derive from one place; the
//! emitted helper is the spec fn + the api-key bypass + the hierarchy const,
//! byte-pinned by the handler matrix.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use crate::ProjectConfig;
use crate::error::Result;

/// The spec: does `role` rank `manager`-or-better in `hierarchy`?
///
/// Rank is the index (lower index = higher privilege). `manager` itself
/// passes; everything after it — and every role the hierarchy does not name
/// — refuses. A hierarchy without `manager` refuses everything (fail
/// closed).
pub fn include_deleted_role_allows(role: &str, hierarchy: &[String]) -> bool {
    let Some(min_rank) = hierarchy.iter().position(|r| r == "manager") else {
        return false;
    };
    hierarchy
        .iter()
        .position(|r| r == role)
        .is_some_and(|rank| rank <= min_rank)
}

/// The pre-rendered gate artifacts for one entity's handler file.
/// Empty fields keep the handler byte-identical (non-auditable entities and
/// shapes with no read surface render nothing — see
/// [`build_include_deleted_gate`]).
pub struct IncludeDeletedGate {
    /// The emitted `include_deleted_role_allows` helper fn (top level, once
    /// per handler file). Whitespace-exact; no trailing newline.
    pub helper_fn: String,
    /// The pre-rendered 403 guard block, rendered after the handler's
    /// `let correlation_id = …` line (the `#338` block convention: starts
    /// with a newline, carries NO trailing newline — the template supplies
    /// the line break).
    pub guard_block: String,
}

/// Build the gate artifacts for one entity. Active only when the entity is
/// auditable AND at least one GET/LIST/SEARCH surface exists to consult the
/// gate (`has_read or has_list or has_fts`) — otherwise the helper would be
/// dead code and the guard would reference a `params` binding no handler
/// binds. Empty fields keep the handler byte-identical.
pub fn build_include_deleted_gate(
    is_auditable: bool,
    has_read: bool,
    has_list: bool,
    has_fts: bool,
    hierarchy: &[String],
) -> IncludeDeletedGate {
    build_lifecycle_include_deleted_gate(
        is_auditable,
        has_read,
        has_list,
        has_fts,
        hierarchy,
        &DeletedReadPolicy::default(),
    )
}

/// How a `.ddd` lifecycle (issue #1049) shapes the deleted-row read: the
/// default visibility and who may widen it. The default value is the
/// pre-#1049 contract (exclude by default, the #792 role gate).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeletedReadPolicy {
    /// `IncludeByDefault`: reads return deleted rows unless narrowed.
    pub include_by_default: bool,
    /// `ExplicitOnly`: a read without `?include_deleted=` is a 400.
    pub explicit_only: bool,
    /// A `CollectionVisibility`-scoped capability on the class replaces the
    /// role gate: its name, the session roles holding it unconditionally,
    /// and whether API-key sessions bypass (the `api_key_mode` reading).
    pub capability: Option<VisibilityCapability>,
}

/// The `CollectionVisibility` capability gating the widened read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisibilityCapability {
    pub name: String,
    pub holder_roles: Vec<String>,
    pub key_bypass: bool,
}

impl DeletedReadPolicy {
    /// The handler's `include_deleted` default literal.
    pub fn default_literal(&self) -> &'static str {
        if self.include_by_default {
            "true"
        } else {
            "false"
        }
    }
}

/// [`build_include_deleted_gate`] under a lifecycle's [`DeletedReadPolicy`].
pub fn build_lifecycle_include_deleted_gate(
    is_auditable: bool,
    has_read: bool,
    has_list: bool,
    has_fts: bool,
    hierarchy: &[String],
    policy: &DeletedReadPolicy,
) -> IncludeDeletedGate {
    let active = is_auditable && (has_read || has_list || has_fts);
    if !active {
        return IncludeDeletedGate {
            helper_fn: String::new(),
            guard_block: String::new(),
        };
    }
    if *policy != DeletedReadPolicy::default() {
        return lifecycle_gate(hierarchy, policy);
    }
    let hierarchy_list = hierarchy
        .iter()
        .map(|role| format!("\"{role}\""))
        .collect::<Vec<_>>()
        .join(", ");
    IncludeDeletedGate {
        helper_fn: format!(
            r#"/// `?include_deleted=true` is a privileged read (issue #792): JWT sessions
/// need a `manager`-or-better role in the domain's role hierarchy (earlier
/// ranks higher). API-key sessions pass — their authority is the key's RLS
/// scopes (#169). Unknown roles and hierarchies without `manager` fail closed.
fn include_deleted_role_allows(auth_info: &ApiKeyInfo) -> bool {{
    if matches!(auth_info.auth_mode, crate::middleware::AuthMode::ApiKey {{ .. }}) {{
        return true;
    }}
    const HIERARCHY: &[&str] = &[{hierarchy_list}];
    let Some(min_rank) = HIERARCHY.iter().position(|r| *r == "manager") else {{
        return false;
    }};
    HIERARCHY
        .iter()
        .position(|r| *r == auth_info.role.as_str())
        .is_some_and(|rank| rank <= min_rank)
}}"#
        ),
        guard_block: r#"
    // `?include_deleted=true` needs a `manager`-or-better role (issue #792);
    // API-key sessions pass (their scopes enforce at the DB tier). Absent or
    // `false` is the default read and needs no gate.
    if params.include_deleted == Some(true) && !include_deleted_role_allows(&api_key_info) {
        return Err(AppError::forbidden(
            "?include_deleted=true requires a manager-or-better role",
        )
        .with_correlation_id(correlation_id));
    }"#
        .to_string(),
    }
}

/// The gate artifacts of a lifecycle-designed entity (issue #1049).
fn lifecycle_gate(hierarchy: &[String], policy: &DeletedReadPolicy) -> IncludeDeletedGate {
    let (helper_fn, requirement) = match &policy.capability {
        Some(cap) => {
            let holders = cap
                .holder_roles
                .iter()
                .map(|role| format!("\"{role}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let bypass = if cap.key_bypass {
                "    if matches!(auth_info.auth_mode, crate::middleware::AuthMode::ApiKey { .. }) {\n        return true;\n    }\n"
            } else {
                ""
            };
            (
                format!(
                    "/// `?include_deleted=` widens reads to soft-deleted rows: it needs the\n\
                     /// `{name}` capability (scope `CollectionVisibility`, issue #1049).\n\
                     fn include_deleted_role_allows(auth_info: &ApiKeyInfo) -> bool {{\n\
                     {bypass}    const HOLDERS: &[&str] = &[{holders}];\n\
                     \x20   HOLDERS.contains(&auth_info.role.as_str())\n\
                     }}",
                    name = cap.name,
                ),
                format!("the `{}` capability", cap.name),
            )
        }
        None => (
            build_include_deleted_gate(true, true, false, false, hierarchy).helper_fn,
            "a manager-or-better role".to_string(),
        ),
    };
    let mut guard = String::new();
    if policy.explicit_only {
        guard.push_str(
            r#"
    // The lifecycle's visibility is `ExplicitOnly` (issue #1049): every read
    // states whether it wants soft-deleted rows.
    if params.include_deleted.is_none() {
        return Err(AppError::bad_request(
            "?include_deleted= is required: pass true or false",
        )
        .with_correlation_id(correlation_id));
    }"#,
        );
    }
    if !policy.include_by_default {
        guard.push_str(&format!(
            r#"
    // `?include_deleted=true` widens the read to soft-deleted rows (issue
    // #1049): it needs {requirement}.
    if params.include_deleted == Some(true) && !include_deleted_role_allows(&api_key_info) {{
        return Err(AppError::forbidden(
            "?include_deleted=true requires {requirement}",
        )
        .with_correlation_id(correlation_id));
    }}"#
        ));
    }
    IncludeDeletedGate {
        helper_fn: if policy.include_by_default {
            String::new()
        } else {
            helper_fn
        },
        guard_block: guard,
    }
}

/// The deleted-row read policy of one entity (issue #1049): the lifecycle's
/// visibility, and the `CollectionVisibility`-scoped capability on its class
/// (if the policy declares one) with the session roles that hold it.
pub(crate) async fn deleted_read_policy(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    domain: &str,
    schema_title: &str,
) -> Result<DeletedReadPolicy> {
    use codegraph_core::types::{CapabilityScope, DddDeletedVisibility};
    let lifecycle =
        crate::lifecycle::EntityLifecycle::resolve(db, config, domain, schema_title).await?;
    if !lifecycle.declared || !lifecycle.auditable {
        return Ok(DeletedReadPolicy::default());
    }
    let type_suffix = config.defaults.type_suffix.as_str();
    let mut capability = None;
    for cap in db.get_capabilities().await? {
        if cap.scope != Some(CapabilityScope::CollectionVisibility) {
            continue;
        }
        let title =
            crate::ddd::service_ops::routes::schema_title_for_class(db, &cap.class, type_suffix)
                .await;
        if title.as_deref() == Some(schema_title) {
            capability = Some(cap.name.clone());
            break;
        }
    }
    let capability = match capability {
        Some(name) => {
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
            Some(VisibilityCapability {
                name,
                holder_roles,
                key_bypass: surface.key_bypass || surface.roles.is_empty(),
            })
        }
        None => {
            if lifecycle.visibility != DddDeletedVisibility::IncludeByDefault {
                eprintln!(
                    "warning: lifecycle: {domain}.{schema_title} soft-deletes but no \
                     `scope CollectionVisibility` capability names its class; \
                     `?include_deleted=` keeps the manager role gate (issue #1049)"
                );
            }
            None
        }
    };
    Ok(DeletedReadPolicy {
        include_by_default: lifecycle.visibility == DddDeletedVisibility::IncludeByDefault,
        explicit_only: lifecycle.visibility == DddDeletedVisibility::ExplicitOnly,
        capability,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_config::config::default_roles_hierarchy;

    fn hierarchy(values: &[&str]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    /// owner/manager pass, member/employee/unknown refuse — the default
    /// hierarchy.
    #[test]
    fn default_hierarchy_ranks_the_manager_minimum() {
        let h = default_roles_hierarchy();
        assert_eq!(h, hierarchy(&["owner", "manager", "member", "employee"]));

        assert!(
            include_deleted_role_allows("owner", &h),
            "owner outranks manager"
        );
        assert!(
            include_deleted_role_allows("manager", &h),
            "manager itself passes (manager-or-better)"
        );
        assert!(
            !include_deleted_role_allows("member", &h),
            "member ranks below manager"
        );
        assert!(
            !include_deleted_role_allows("employee", &h),
            "employee ranks below manager"
        );
        assert!(
            !include_deleted_role_allows("api_key", &h),
            "unknown roles refuse (the emitted helper bypasses them explicitly, the spec refuses)"
        );
        assert!(!include_deleted_role_allows("", &h));
    }

    /// A custom hierarchy ranks by ITS order; `manager` names the minimum.
    #[test]
    fn custom_hierarchies_rank_by_their_own_order() {
        let h = hierarchy(&["admin", "manager", "clerk"]);
        assert!(include_deleted_role_allows("admin", &h));
        assert!(include_deleted_role_allows("manager", &h));
        assert!(!include_deleted_role_allows("clerk", &h));
        assert!(
            !include_deleted_role_allows("owner", &h),
            "not in this hierarchy"
        );
    }

    /// A hierarchy without `manager` refuses EVERY role — fail closed.
    #[test]
    fn hierarchy_without_manager_fails_closed() {
        let h = hierarchy(&["owner", "admin", "member"]);
        for role in ["owner", "admin", "member", "manager", "api_key"] {
            assert!(
                !include_deleted_role_allows(role, &h),
                "{role} must refuse: no `manager` in the hierarchy"
            );
        }
        let empty: Vec<String> = Vec::new();
        assert!(!include_deleted_role_allows("owner", &empty));
    }

    /// The emitted helper embeds the configured hierarchy and the same
    /// rank comparison the spec fn carries, plus the api-key bypass.
    #[test]
    fn emitted_helper_embeds_the_hierarchy_and_the_bypass() {
        let gate = build_include_deleted_gate(true, true, false, false, &default_roles_hierarchy());
        assert!(
            gate.helper_fn.contains(
                r#"const HIERARCHY: &[&str] = &["owner", "manager", "member", "employee"];"#
            ),
            "the hierarchy rides the emitted const:\n{}",
            gate.helper_fn
        );
        assert!(
            gate.helper_fn
                .contains("crate::middleware::AuthMode::ApiKey"),
            "the api-key bypass rides the emitted helper:\n{}",
            gate.helper_fn
        );
        assert!(
            gate.helper_fn
                .contains("is_some_and(|rank| rank <= min_rank)"),
            "the same rank comparison as the spec fn:\n{}",
            gate.helper_fn
        );
    }

    /// The guard block names the requirement and consults the helper.
    #[test]
    fn guard_block_names_the_manager_minimum() {
        let gate = build_include_deleted_gate(true, true, true, false, &default_roles_hierarchy());
        assert!(
            gate.guard_block
                .contains("params.include_deleted == Some(true)"),
            "fires only on an explicit true:\n{}",
            gate.guard_block
        );
        assert!(
            gate.guard_block
                .contains("include_deleted_role_allows(&api_key_info)"),
            "consults the emitted helper:\n{}",
            gate.guard_block
        );
        assert!(
            gate.guard_block
                .contains("requires a manager-or-better role"),
            "the 403 names the `manager` minimum:\n{}",
            gate.guard_block
        );
        assert!(
            gate.guard_block.starts_with('\n') && !gate.guard_block.ends_with('\n'),
            "the #338 block convention: leading newline, no trailing newline"
        );
    }

    /// Inactive shapes render empty: non-auditable, and auditable entities
    /// with no GET/LIST/SEARCH surface (the helper would be dead code and
    /// the guard would reference an unbound `params`).
    #[test]
    fn inactive_shapes_render_nothing() {
        for (is_auditable, has_read, has_list, has_fts) in
            [(false, true, true, true), (true, false, false, false)]
        {
            let gate = build_include_deleted_gate(
                is_auditable,
                has_read,
                has_list,
                has_fts,
                &default_roles_hierarchy(),
            );
            assert!(
                gate.helper_fn.is_empty() && gate.guard_block.is_empty(),
                "gate must be inactive for auditable={is_auditable} read={has_read} list={has_list} fts={has_fts}"
            );
        }
    }

    /// A custom hierarchy (including one without `manager`) renders into the
    /// emitted const verbatim.
    #[test]
    fn custom_hierarchy_renders_into_the_emitted_const() {
        let gate = build_include_deleted_gate(
            true,
            true,
            false,
            false,
            &hierarchy(&["admin", "manager", "clerk"]),
        );
        assert!(
            gate.helper_fn
                .contains(r#"const HIERARCHY: &[&str] = &["admin", "manager", "clerk"];"#),
            ":\n{}",
            gate.helper_fn
        );
        // The `manager`-less hierarchy still emits the helper — the emitted
        // `let Some(...) else` arm fails closed at runtime.
        let closed =
            build_include_deleted_gate(true, true, false, false, &hierarchy(&["owner", "admin"]));
        assert!(
            closed.helper_fn.contains("return false;"),
            "the no-manager helper keeps the fail-closed arm:\n{}",
            closed.helper_fn
        );
    }
}
