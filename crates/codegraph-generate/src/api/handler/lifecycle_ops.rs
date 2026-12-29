//! The restore and purge HTTP handlers (issue #1049 slice B), pre-rendered
//! here so the handler template carries no lifecycle logic.
//!
//! `POST …/{id}/restore` and `DELETE …/{id}/purge` mount on entities whose
//! class a `scope Restore` / `scope Purge` capability names
//! ([`crate::lifecycle_ops::mounted_lifecycle_ops`], over the set the
//! repository and command planes read). A nested child's routes are
//! addressed by the ancestor ids like its CRUD routes, and prove the row
//! belongs to the URL parent with the scoped load (deleted rows included)
//! before the command runs — a row under another parent is 404 (issue
//! #1063). Each handler checks the capability first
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
use crate::lifecycle_ops::{CapabilityHolders, capability_holders, mounted_lifecycle_ops};

/// The names the rendered handlers use.
pub(crate) struct LifecycleHandlerNames<'a> {
    pub domain: &'a str,
    pub entity_name: &'a str,
    pub module_name: &'a str,
    pub path_segment: &'a str,
    pub param_name: &'a str,
    pub tag: &'a str,
    /// The handler topology role (`child` routes nest under the parent).
    pub role: &'a str,
    /// Ancestor path parameters (1 child, 2+ grandchild).
    pub depth: usize,
    /// The parent's domain, entity, path segment and parameter (children).
    pub parent_domain: Option<&'a str>,
    pub parent_entity: Option<&'a str>,
    pub parent_path_segment: Option<&'a str>,
    pub parent_param_name: Option<&'a str>,
    /// The grandparent's `(path segment, path parameter)`, depth-2 children only.
    pub grandparent: Option<(&'a str, &'a str)>,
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
            depth: ctx.ancestor_path_params,
            parent_domain: ctx.parent_domain.as_deref(),
            parent_entity: ctx.parent_entity.as_deref(),
            parent_path_segment: ctx.parent_path_segment.as_deref(),
            parent_param_name: ctx.parent_param_name.as_deref(),
            grandparent: ctx
                .grandparent_path_segment
                .as_deref()
                .zip(ctx.grandparent_param_name.as_deref()),
        },
    )
    .await?;
    Ok(())
}

/// The pre-rendered restore/purge handlers of one entity (empty when it
/// mounts neither).
pub(crate) async fn lifecycle_ops_block(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    schema_title: &str,
    names: &LifecycleHandlerNames<'_>,
) -> Result<String> {
    let ops = mounted_lifecycle_ops(db, config, names.domain, schema_title).await?;
    if ops.is_empty() {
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

fn nested(names: &LifecycleHandlerNames<'_>) -> bool {
    names.role == "child" && names.parent_param_name.is_some()
}

/// The utoipa path. A child's mirrors its CRUD item routes, every ancestor
/// included.
fn item_path(project: &ProjectConfig, names: &LifecycleHandlerNames<'_>, verb: &str) -> String {
    if let (true, Some(parent_segment), Some(parent_param)) = (
        nested(names),
        names.parent_path_segment,
        names.parent_param_name,
    ) {
        let grandparent = names
            .grandparent
            .map(|(segment, param)| format!("{segment}/{{{param}}}/"))
            .unwrap_or_default();
        return format!(
            "/api/{}/{}/{grandparent}{parent_segment}/{{{parent_param}}}/{}/{{{}}}/{verb}",
            project.identity.api_version,
            names.parent_domain.unwrap_or(names.domain),
            names.path_segment,
            names.param_name
        );
    }
    format!(
        "/api/{}/{}/{}/{{{}}}/{verb}",
        project.identity.api_version, names.domain, names.path_segment, names.param_name
    )
}

/// The utoipa `params(...)` entries.
fn path_params(names: &LifecycleHandlerNames<'_>) -> String {
    let own = format!(
        "(\"{}\" = Uuid, Path, description = \"{} ID\")",
        names.param_name, names.entity_name
    );
    match (nested(names), names.parent_param_name) {
        (true, Some(parent_param)) => format!(
            "{}(\"{parent_param}\" = Uuid, Path, description = \"{} ID\"), {own}",
            names
                .grandparent
                .map(|(_, param)| format!(
                    "(\"{param}\" = Uuid, Path, description = \"Grandparent ID\"), "
                ))
                .unwrap_or_default(),
            names.parent_entity.unwrap_or("Parent")
        ),
        _ => own,
    }
}

/// The `Path(…)` binding: the CRUD item routes' ancestor tuple.
fn path_binding(names: &LifecycleHandlerNames<'_>) -> &'static str {
    if !nested(names) {
        "Path(id): Path<Uuid>"
    } else if names.depth >= 2 {
        "Path((_grandparent_id, parent_id, id)): Path<(Uuid, Uuid, Uuid)>"
    } else {
        "Path((parent_id, id)): Path<(Uuid, Uuid)>"
    }
}

/// A nested child's ownership proof (issue #1063): the scoped load, deleted
/// rows included, must find the row under the URL parent — another
/// parent's row is 404, never restored or purged. Empty for a root.
fn ownership_block(names: &LifecycleHandlerNames<'_>) -> String {
    if !nested(names) {
        return String::new();
    }
    let LifecycleHandlerNames {
        domain,
        entity_name,
        module_name,
        ..
    } = names;
    let error = domain_error(names);
    format!(
        "\x20   // Issue #1063: the row must belong to the URL parent — the scoped\n\
         \x20   // load (deleted rows included) is the ownership proof.\n\
         \x20   state.{domain}_{module_name}_queries.find_by_id_scoped_in(&unit, id, parent_id, true).await\n\
         \x20       .map_err(|e: {error}| {{\n\
         \x20           AppError::from_domain_error(e.http_status(), e.to_string(), \"Failed to find {entity_name}\")\n\
         \x20               .with_correlation_id(correlation_id)\n\
         \x20       }})?\n\
         \x20       .ok_or_else(|| AppError::not_found(format!(\"{entity_name} {{id}} not found under parent {{parent_id}}\"))\n\
         \x20           .with_correlation_id(correlation_id))?;\n"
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
    let params = path_params(names);
    let binding = path_binding(names);
    let ownership = ownership_block(names);
    let cap = &holders.name;
    format!(
        "\n{helper}\n\n\
         /// Restore a soft-deleted {entity_name} (issue #1049).\n\
         #[utoipa::path(\n\
         \x20   post,\n\
         \x20   path = \"{path}\",\n\
         \x20   params({params}),\n\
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
         \x20   {binding},\n\
         {body_param}\
         ) -> Result<axum::http::StatusCode, AppError> {{\n\
         \x20   let correlation_id = extract_correlation_id(&headers);\n\
         \x20   if !{allowed}(&api_key_info) {{\n\
         \x20       return Err(AppError::forbidden(\"restoring a {entity_name} requires the `{cap}` capability\")\n\
         \x20           .with_correlation_id(correlation_id));\n\
         \x20   }}\n\
         {ownership}\
         {body_extract}\
         \x20   state.{domain}_{module_name}_commands.restore_in(&unit, id{state_arg}).await\n\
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
    let params = path_params(names);
    let binding = path_binding(names);
    let ownership = ownership_block(names);
    let cap = &holders.name;
    format!(
        "\n{helper}\n\n\
         /// Hard-delete a soft-deleted {entity_name} (issue #1049).\n\
         #[utoipa::path(\n\
         \x20   delete,\n\
         \x20   path = \"{path}\",\n\
         \x20   params({params}),\n\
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
         \x20   {binding},\n\
         ) -> Result<axum::http::StatusCode, AppError> {{\n\
         \x20   let correlation_id = extract_correlation_id(&headers);\n\
         \x20   if !{allowed}(&api_key_info) {{\n\
         \x20       return Err(AppError::forbidden(\"purging a {entity_name} requires the `{cap}` capability\")\n\
         \x20           .with_correlation_id(correlation_id));\n\
         \x20   }}\n\
         {ownership}\
         \x20   state.{domain}_{module_name}_commands.purge_in(&unit, id).await\n\
         \x20       .map_err(|e: {error}| {{\n\
         \x20           AppError::from_domain_error(e.http_status(), e.to_string(), \"Failed to purge {entity_name}\")\n\
         \x20               .with_correlation_id(correlation_id)\n\
         \x20       }})?;\n\
         \x20   Ok(axum::http::StatusCode::NO_CONTENT)\n\
         }}\n"
    )
}
