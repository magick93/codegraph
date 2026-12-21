//! IFML actions bound to aggregate child operations (issue #1107).
//!
//! A `children <Root>` `add` operation is mounted under its parent:
//! `POST /api/{v}/{domain}/{parent}/{parent_id}/{child}/actions/{op}`. A form
//! whose action targets one (`on save -> action("AppendItem")`) posts the
//! child's fields there, with the parent id read from the view's
//! parameters, and refreshes the page's data on success — instead of
//! falling back to the child's top-level CRUD path (which the API plane
//! never mounts for a nested child) or a root operation whose body does not
//! carry the child's fields.

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use super::context::action_target_key;
use crate::ddd::service_ops::{ChildAction, ExecutionKind, ServiceOpRoute};
use crate::ifml::api_paths::resolve_entity_api;
use crate::ifml::context::{IfmlAction, IfmlComponent, ParameterDef};

/// A form submit bound to a child `add` route.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ChildAddBinding {
    /// The child operation, snake-cased (the route's last segment).
    pub op_snake: String,
    /// The view parameter carrying the parent id.
    pub parent_param: String,
    /// The collection route with `{PARENT}` where the parent id goes:
    /// `/api/v1/payroll/pay-run/{PARENT}/pay-run-line/actions/add_line`.
    pub route: String,
}

/// The placeholder [`ChildAddBinding::route`] carries for the parent id.
pub(super) const PARENT_PLACEHOLDER: &str = "{PARENT}";

impl ChildAddBinding {
    /// The client fetch URL (a JS template literal over `viewParams`).
    pub fn client_url(&self) -> String {
        format!(
            "`{}`",
            self.route.replace(
                PARENT_PLACEHOLDER,
                &format!("${{viewParams.{}}}", self.parent_param)
            )
        )
    }

    /// The server-side remote-command path (a JS template literal over the
    /// command's `args.id`, the parent id).
    pub fn remote_path(&self) -> String {
        format!("`{}`", self.route.replace(PARENT_PLACEHOLDER, "${args.id}"))
    }
}

/// Resolve the child `add` route a form component's action targets, if any.
///
/// `routes` is the component entity's service-op route set (the child's own
/// set carries the child operations that act on it). The parent comes from
/// the config nesting (`role = "child"` + `parent`), else the authored
/// aggregate boundary; the parent id is the view parameter named like the
/// router's parent parameter (`pay_run_id` / `payRunId`), else the view's
/// id parameter. `None` when the component targets no child `add`, or the
/// view carries no parameter to read the parent id from.
pub(super) async fn child_add_binding(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    api_version: &str,
    c: &IfmlComponent,
    params: &[ParameterDef],
    id_param: Option<&str>,
    routes: &[ServiceOpRoute],
) -> Option<ChildAddBinding> {
    let entity = c.entity.as_deref()?;
    let schema = db.get_schema(entity).await.ok().flatten().or(db
        .get_schema(&format!("{entity}{}", config.defaults.type_suffix))
        .await
        .ok()
        .flatten())?;
    let targets: Vec<String> = c
        .events
        .iter()
        .filter_map(|event| match &event.action {
            IfmlAction::Action(target) => Some(action_target_key(target)),
            _ => None,
        })
        .collect();
    let route = targets.iter().find_map(|key| {
        routes.iter().find(|route| {
            action_target_key(&route.op_name) == *key
                && matches!(
                    route.execution,
                    ExecutionKind::ChildOp {
                        action: ChildAction::Add,
                        ..
                    }
                )
        })
    });
    let Some(route) = route else {
        // Issue #1109: an `add` over a CONTAINED collection mounts on the
        // root (`…/{root}/{root_id}/actions/{op}`), not on the child.
        return contained_add_binding(
            db,
            config,
            api_version,
            &schema.title,
            &targets,
            params,
            id_param,
        )
        .await;
    };
    let domain = schema.domain.clone()?;
    let configured = config
        .domains
        .get(&domain)
        .and_then(|d| d.get_entity_config(&schema.title))
        .and_then(|ec| ec.parent.clone());
    let parent = match configured {
        Some(parent) => parent,
        None => {
            crate::ddd::aggregate::authored_routing_parent(db, config, &domain, &schema.title)
                .await?
                .parent_title
        }
    };
    let parent_api = resolve_entity_api(db, config, &parent, api_version).await?;
    let child_api = resolve_entity_api(db, config, entity, api_version).await?;
    let child_segment = child_api.base_path.rsplit('/').next()?.to_string();
    let parent_segment = parent_api.base_path.rsplit('/').next()?.to_string();
    let router_param = format!("{}_id", parent_segment.replace('-', "_"));
    let parent_param = params
        .iter()
        .find(|p| codegraph_naming::to_snake_case(&p.name) == router_param)
        .map(|p| p.name.clone())
        .or_else(|| id_param.map(str::to_string))?;
    Some(ChildAddBinding {
        op_snake: route.snake.clone(),
        parent_param,
        route: format!(
            "{}/{PARENT_PLACEHOLDER}/{child_segment}/actions/{}",
            parent_api.base_path, route.snake
        ),
    })
}

/// The root-mounted binding of a contained-collection `add` (issue #1109)
/// whose child class is `child_title`.
async fn contained_add_binding(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    api_version: &str,
    child_title: &str,
    targets: &[String],
    params: &[ParameterDef],
    id_param: Option<&str>,
) -> Option<ChildAddBinding> {
    let models = db.get_ddd_models().await.ok()?;
    let type_suffix = config.defaults.type_suffix.as_str();
    let mut roots: Vec<String> = Vec::new();
    for design in models.iter().flat_map(|m| m.designs.iter()) {
        if let Some(root) = design.resolved_title.as_ref()
            && !design.child_operations.is_empty()
            && !roots.contains(root)
        {
            roots.push(root.clone());
        }
    }
    for root in roots {
        let ops =
            crate::ddd::service_ops::contained::contained_child_ops(db, &root, type_suffix).await;
        let Some(op) = ops.iter().find(|op| {
            op.is_lowered()
                && op.child_title == child_title
                && targets.contains(&action_target_key(&op.op_name))
        }) else {
            continue;
        };
        let root_api = resolve_entity_api(db, config, &root, api_version).await?;
        let root_segment = root_api.base_path.rsplit('/').next()?.to_string();
        let router_param = format!("{}_id", root_segment.replace('-', "_"));
        let parent_param = params
            .iter()
            .find(|p| codegraph_naming::to_snake_case(&p.name) == router_param)
            .map(|p| p.name.clone())
            .or_else(|| id_param.map(str::to_string))?;
        let op_snake = codegraph_naming::to_snake_case(&op.op_name);
        return Some(ChildAddBinding {
            route: format!(
                "{}/{PARENT_PLACEHOLDER}/actions/{op_snake}",
                root_api.base_path
            ),
            op_snake,
            parent_param,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_route_reads_the_parent_from_view_params_or_the_command_args() {
        let binding = ChildAddBinding {
            op_snake: "append_item".to_string(),
            parent_param: "timecardId".to_string(),
            route: "/api/v1/hr/timecard/{PARENT}/timecard-item/actions/append_item".to_string(),
        };
        assert_eq!(
            binding.client_url(),
            "`/api/v1/hr/timecard/${viewParams.timecardId}/timecard-item/actions/append_item`"
        );
        assert_eq!(
            binding.remote_path(),
            "`/api/v1/hr/timecard/${args.id}/timecard-item/actions/append_item`"
        );
    }
}
