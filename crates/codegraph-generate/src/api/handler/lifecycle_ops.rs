//! The restore and purge HTTP handlers (issue #1049 slice B), pre-rendered
//! here so the handler template carries no lifecycle logic.
//!
//! `POST …/{id}/restore` and `DELETE …/{id}/purge` mount on non-nested
//! entities whose class a `scope Restore` / `scope Purge` capability names
//! ([`crate::lifecycle_ops::lifecycle_ops`], the set the repository and
//! command planes read). Each handler checks the capability first
//! ([`crate::lifecycle_ops::capability_holders`] — the roles holding it
//! unconditionally, API keys per `api_key_mode`) and answers:
//! 204 on success, 403 without the capability, 404 for an unknown row, 409
//! for a live one. A Status marker's restore reads the target state from
//! the JSON body (its DTO wire key) and refuses the deleted literal with
//! 422; a state outside the codelist fails the column's FK (422, #828).

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use crate::ProjectConfig;
use crate::error::Result;
use crate::lifecycle_ops::{CapabilityHolders, capability_holders, lifecycle_ops};

/// The names the rendered handlers use.
pub(crate) struct LifecycleHandlerNames<'a> {
    pub domain: &'a str,
    pub entity_name: &'a str,
    pub module_name: &'a str,
    pub path_segment: &'a str,
    pub param_name: &'a str,
    pub tag: &'a str,
    /// The handler topology role: nested children get no lifecycle routes.
    pub role: &'a str,
}

/// Set the handler context's deleted-row surface (issue #792 and #1049):
/// the `?include_deleted=` gate (helper + guard block + default) under the
/// entity's lifecycle visibility, the delete's 409 arm for a
/// `propagation Restrict` lifecycle, and the restore/purge handlers.
/// Every field stays empty for a lifecycle-free, non-auditable entity, so
/// the handler renders byte-identically.
pub(crate) async fn attach(
    ctx: &mut super::HandlerContext,
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    schema_title: &str,
) -> Result<()> {
    // The hierarchy is the domain's `[rbac] roles_hierarchy` (default
    // basejump) — the same source the DB-level role policies read.
    let roles_hierarchy = config
        .rbac
        .as_ref()
        .map(|r| r.hierarchy_or_default())
        .unwrap_or_else(codegraph_config::config::default_roles_hierarchy);
    let policy =
        super::include_deleted::deleted_read_policy(db, config, project, &ctx.domain, schema_title)
            .await?;
    let gate = super::include_deleted::build_lifecycle_include_deleted_gate(
        ctx.is_auditable,
        ctx.has_read,
        ctx.has_list,
        ctx.has_fts,
        &roles_hierarchy,
        &policy,
    );
    ctx.include_deleted_default = policy.default_literal().to_string();
    ctx.include_deleted_helper_fn = gate.helper_fn;
    ctx.include_deleted_guard_block = gate.guard_block;

    let lifecycle =
        crate::lifecycle::EntityLifecycle::resolve(db, config, &ctx.domain, schema_title).await?;
    ctx.contained_refusal = lifecycle.declared
        && lifecycle.propagation == codegraph_core::types::DddDeletionPropagation::Restrict;
    ctx.lifecycle_ops_block = lifecycle_ops_block(
        db,
        config,
        project,
        schema_title,
        &LifecycleHandlerNames {
            domain: &ctx.domain,
            entity_name: &ctx.entity_name,
            module_name: &ctx.module_name,
            path_segment: &ctx.path_segment,
            param_name: &ctx.param_name,
            tag: &ctx.tag,
            role: &ctx.role,
        },
    )
    .await?;
    Ok(())
}

/// The pre-rendered restore/purge handlers of one entity (empty when it
/// exposes neither, or is nested under a parent route).
pub(crate) async fn lifecycle_ops_block(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    schema_title: &str,
    names: &LifecycleHandlerNames<'_>,
) -> Result<String> {
    let ops = lifecycle_ops(db, config, names.domain, schema_title).await?;
    if ops.is_empty() {
        return Ok(String::new());
    }
    if names.role == "child" {
        eprintln!(
            "warning: lifecycle: {}.{schema_title} is nested under a parent route; its \
             restore/purge operations are not mounted (issue #1049)",
            names.domain
        );
        return Ok(String::new());
    }
    let lifecycle =
        crate::lifecycle::EntityLifecycle::resolve(db, config, names.domain, schema_title).await?;
    let state = lifecycle.soft_delete.as_ref().and_then(|marker| {
        marker
            .deleted_literal()
            .map(|literal| (wire_key(&marker.column, project), literal.to_string()))
    });
    let mut out = String::new();
    if let Some(name) = ops.restore {
        let holders = capability_holders(db, config, project, name).await?;
        out.push_str(&render_restore(project, names, &holders, state.as_ref()));
    }
    if let Some(name) = ops.purge {
        let holders = capability_holders(db, config, project, name).await?;
        out.push_str(&render_purge(project, names, &holders));
    }
    Ok(out)
}

/// The DTO serde key of a column under the project's key casing.
fn wire_key(column: &str, project: &ProjectConfig) -> String {
    use heck::ToLowerCamelCase;
    let field = codegraph_naming::to_snake_case(column);
    match project.codegen.dto_key_casing {
        crate::project_config::DtoKeyCasing::Snake => field,
        crate::project_config::DtoKeyCasing::Camel => field.to_lower_camel_case(),
    }
}

fn item_path(project: &ProjectConfig, names: &LifecycleHandlerNames<'_>, verb: &str) -> String {
    format!(
        "/api/{}/{}/{}/{{{}}}/{verb}",
        project.identity.api_version, names.domain, names.path_segment, names.param_name
    )
}

fn domain_error(names: &LifecycleHandlerNames<'_>) -> String {
    format!("{}Error", codegraph_naming::to_pascal_case(names.domain))
}

fn render_restore(
    project: &ProjectConfig,
    names: &LifecycleHandlerNames<'_>,
    holders: &CapabilityHolders,
    state: Option<&(String, String)>,
) -> String {
    let LifecycleHandlerNames {
        domain,
        entity_name,
        module_name,
        param_name,
        tag,
        ..
    } = names;
    let allowed = format!("{module_name}_restore_allowed");
    let helper = holders.helper_fn(
        &allowed,
        &format!(
            "Restoring a {entity_name} needs the `{}` capability (scope `Restore`, issue #1049).",
            holders.name
        ),
    );
    let (body_doc, body_param, body_extract, state_arg) = match state {
        Some((wire, literal)) => (
            "    request_body = serde_json::Value,\n".to_string(),
            "    Json(body): Json<serde_json::Value>,\n".to_string(),
            format!(
                "    // The lifecycle marks a deleted {entity_name} by `{wire}` = `{literal}`:\n\
                 \x20   // the restore names the state the row returns to.\n\
                 \x20   let target = body\n\
                 \x20       .get(\"{wire}\")\n\
                 \x20       .and_then(|value| value.as_str())\n\
                 \x20       .filter(|value| *value != \"{literal}\")\n\
                 \x20       .map(str::to_string)\n\
                 \x20       .ok_or_else(|| {{\n\
                 \x20           AppError::validation(\n\
                 \x20               \"Restoring a {entity_name} names the state it returns to\",\n\
                 \x20               vec![crate::error::FieldError {{\n\
                 \x20                   field: \"{wire}\".to_string(),\n\
                 \x20                   message: \"required: a state other than `{literal}`\".to_string(),\n\
                 \x20               }}],\n\
                 \x20           )\n\
                 \x20           .with_correlation_id(correlation_id)\n\
                 \x20       }})?;\n"
            ),
            ", target",
        ),
        None => (String::new(), String::new(), String::new(), ""),
    };
    let unprocessable = if state.is_some() {
        "        (status = 422, description = \"Missing or deleted target state\"),\n"
    } else {
        ""
    };
    let error = domain_error(names);
    let path = item_path(project, names, "restore");
    let cap = &holders.name;
    format!(
        "\n{helper}\n\n\
         /// Restore a soft-deleted {entity_name} (issue #1049).\n\
         #[utoipa::path(\n\
         \x20   post,\n\
         \x20   path = \"{path}\",\n\
         \x20   params((\"{param_name}\" = Uuid, Path, description = \"{entity_name} ID\")),\n\
         {body_doc}\
         \x20   tag = \"{tag}\",\n\
         \x20   operation_id = \"{domain}_{module_name}_restore\",\n\
         \x20   responses(\n\
         \x20       (status = 204, description = \"Restored\"),\n\
         \x20       (status = 403, description = \"Requires the `{cap}` capability\"),\n\
         \x20       (status = 404, description = \"Not found\"),\n\
         \x20       (status = 409, description = \"Not deleted\"),\n\
         {unprocessable}\
         \x20   )\n\
         )]\n\
         #[tracing::instrument(skip(state, headers), fields(domain = \"{domain}\", entity = \"{module_name}\"))]\n\
         pub async fn restore(\n\
         \x20   State(state): State<AppState>,\n\
         \x20   Extension(api_key_info): Extension<ApiKeyInfo>,\n\
         \x20   headers: HeaderMap,\n\
         \x20   Path(id): Path<Uuid>,\n\
         {body_param}\
         ) -> Result<axum::http::StatusCode, AppError> {{\n\
         \x20   let correlation_id = extract_correlation_id(&headers);\n\
         \x20   if !{allowed}(&api_key_info) {{\n\
         \x20       return Err(AppError::forbidden(\"restoring a {entity_name} requires the `{cap}` capability\")\n\
         \x20           .with_correlation_id(correlation_id));\n\
         \x20   }}\n\
         {body_extract}\
         \x20   state.{domain}_{module_name}_commands.restore(id{state_arg}, correlation_id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await\n\
         \x20       .map_err(|e: {error}| {{\n\
         \x20           AppError::from_domain_error(e.http_status(), e.to_string(), \"Failed to restore {entity_name}\")\n\
         \x20               .with_correlation_id(correlation_id)\n\
         \x20       }})?;\n\
         \x20   Ok(axum::http::StatusCode::NO_CONTENT)\n\
         }}\n"
    )
}

fn render_purge(
    project: &ProjectConfig,
    names: &LifecycleHandlerNames<'_>,
    holders: &CapabilityHolders,
) -> String {
    let LifecycleHandlerNames {
        domain,
        entity_name,
        module_name,
        param_name,
        tag,
        ..
    } = names;
    let allowed = format!("{module_name}_purge_allowed");
    let helper = holders.helper_fn(
        &allowed,
        &format!(
            "Purging a {entity_name} needs the `{}` capability (scope `Purge`, issue #1049).",
            holders.name
        ),
    );
    let error = domain_error(names);
    let path = item_path(project, names, "purge");
    let cap = &holders.name;
    format!(
        "\n{helper}\n\n\
         /// Hard-delete a soft-deleted {entity_name} (issue #1049).\n\
         #[utoipa::path(\n\
         \x20   delete,\n\
         \x20   path = \"{path}\",\n\
         \x20   params((\"{param_name}\" = Uuid, Path, description = \"{entity_name} ID\")),\n\
         \x20   tag = \"{tag}\",\n\
         \x20   operation_id = \"{domain}_{module_name}_purge\",\n\
         \x20   responses(\n\
         \x20       (status = 204, description = \"Purged\"),\n\
         \x20       (status = 403, description = \"Requires the `{cap}` capability\"),\n\
         \x20       (status = 404, description = \"Not found\"),\n\
         \x20       (status = 409, description = \"Not deleted\"),\n\
         \x20   )\n\
         )]\n\
         #[tracing::instrument(skip(state, headers), fields(domain = \"{domain}\", entity = \"{module_name}\"))]\n\
         pub async fn purge(\n\
         \x20   State(state): State<AppState>,\n\
         \x20   Extension(api_key_info): Extension<ApiKeyInfo>,\n\
         \x20   headers: HeaderMap,\n\
         \x20   Path(id): Path<Uuid>,\n\
         ) -> Result<axum::http::StatusCode, AppError> {{\n\
         \x20   let correlation_id = extract_correlation_id(&headers);\n\
         \x20   if !{allowed}(&api_key_info) {{\n\
         \x20       return Err(AppError::forbidden(\"purging a {entity_name} requires the `{cap}` capability\")\n\
         \x20           .with_correlation_id(correlation_id));\n\
         \x20   }}\n\
         \x20   state.{domain}_{module_name}_commands.purge(id, correlation_id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await\n\
         \x20       .map_err(|e: {error}| {{\n\
         \x20           AppError::from_domain_error(e.http_status(), e.to_string(), \"Failed to purge {entity_name}\")\n\
         \x20               .with_correlation_id(correlation_id)\n\
         \x20       }})?;\n\
         \x20   Ok(axum::http::StatusCode::NO_CONTENT)\n\
         }}\n"
    )
}
