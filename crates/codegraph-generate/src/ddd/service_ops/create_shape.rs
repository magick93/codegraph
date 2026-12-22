//! The create-shaped operation plane (issues #767 + #1104): a service op that
//! creates the bound entity from one modeled input boundary lowers to a
//! COLLECTION-level `POST …/{entity}/actions/{op}` answering 201. Split out of
//! `routes.rs` (the file-length contract, issue #751).

use codegraph_config::DomainConfig;
use codegraph_core::class_title::leaf_class_name;
use codegraph_core::traits::GraphQuerier;

use super::types::ExecutionKind;

/// A create-shaped op declares no statement body and no machine transition,
/// binds the route entity, exposes the entity's `create` op, and has exactly
/// one parameter that is a modeled INPUT boundary — with a return slot that
/// resolves to the bound entity's designed class. A nested child entity is
/// NOT create-shaped: its create rides the child-op plane (the parent anchor
/// is the route), so a child's abstract op keeps its 501 seam.
///
/// A `save` DELEGATION is also accepted (the issue's widened predicate), even
/// though the pinned compiler cannot express one: a delegating service member
/// declares no parameter list (`name => Repository.save;`), so the shape is
/// reachable only through a hand-built/stale artifact. The arm stays for that
/// class rather than silently lowering it as an update.
pub(super) fn create_shape_candidate(
    op: &codegraph_core::types::DddServiceOperation,
    model: &codegraph_core::types::DddModelGraph,
    entity_title: &str,
    surface_ops: &[String],
    scoped: Option<&str>,
) -> bool {
    // Issue #1104: the canonical `let x = self.create(draft); return x;`
    // body IS a create-shaped op written out, so it lowers here too.
    let canonical_create_body = !op.bodies.is_empty() && is_create_body(op, model);
    if (!op.bodies.is_empty() && !canonical_create_body)
        || op.transition.is_some()
        || op.condition.is_some()
        || scoped.is_some()
    {
        // A `when` guard evaluates over the LOADED record; a collection-level
        // create has none, so a guarded op keeps its pre-#767 item-addressed
        // 501 seam instead of becoming a hard authorize-lowering error (a
        // guard over the CREATED record — what the CRUD create's eligibility
        // plane does — is a recorded follow-up).
        return false;
    }
    if !surface_ops.iter().any(|o| o == "create") {
        return false;
    }
    if op.params.len() != 1 {
        return false;
    }
    // No delegation, or the repository `save` (create-or-update) builtin.
    match op.delegation_operation.as_deref() {
        None => {}
        Some(operation) if operation.eq_ignore_ascii_case("save") => {}
        Some(_) => return false,
    }
    // The lone parameter must be a modeled DTO boundary.
    if crate::ddd::signature::signature_type(&op.params[0].type_json)
        .dto_name()
        .is_none()
    {
        return false;
    }
    // The return slot must resolve to the bound entity's designed class.
    let Some(return_name) = crate::ddd::signature::signature_type_opt(op.return_type.as_ref())
        .and_then(|slot| slot.class_name().map(str::to_string))
    else {
        return false;
    };
    let Some(entity_class) = model
        .designs
        .iter()
        .find(|d| d.resolved_title.as_deref() == Some(entity_title))
        .map(|d| d.class.as_str())
    else {
        return false;
    };
    leaf_class_name(&return_name) == leaf_class_name(entity_class)
}

/// Whether a service op's statement body is exactly the canonical create
/// (issue #1104, the pherolang#525 composite step shape):
///
/// ```text
/// Person enrol(PersonDraft draft) => PersonRepository {
///     let person = self.create(draft);
///     return person;
/// }
/// ```
///
/// `self.create` must be the receiver repository's declared
/// [`crate::ddd::design::is_declared_create`] operation, taking the SAME
/// boundary the op takes. Any other body that calls `self.create` keeps the
/// body plane's named refusal.
pub(super) fn is_create_body(
    op: &codegraph_core::types::DddServiceOperation,
    model: &codegraph_core::types::DddModelGraph,
) -> bool {
    let (Some(json), [param]) = (op.bodies.get("stmt"), op.params.as_slice()) else {
        return false;
    };
    if op.bodies.len() != 1 {
        return false;
    }
    let Ok(body) = crate::ddd::body_lower::parse_body(&op.name, json) else {
        return false;
    };
    let [
        phero_expr::stmt::Stmt::Let { name, expr },
        phero_expr::stmt::Stmt::Return {
            expr: Some(returned),
        },
    ] = body.stmts.as_slice()
    else {
        return false;
    };
    let call: String = expr.chars().filter(|c| !c.is_whitespace()).collect();
    if call != format!("self.create({})", param.name) || returned.trim() != name {
        return false;
    }
    let Some(boundary) = crate::ddd::signature::signature_type(&param.type_json)
        .dto_name()
        .map(str::to_string)
    else {
        return false;
    };
    let Some(receiver) = op.body_receiver.as_deref() else {
        return false;
    };
    let Some(repository) = model.repositories.iter().find(|r| r.name == receiver) else {
        return false;
    };
    // The op creates the receiver's own aggregate.
    let returns_receiver_class = crate::ddd::signature::signature_type_opt(op.return_type.as_ref())
        .and_then(|slot| slot.class_name().map(str::to_string))
        .is_some_and(|name| leaf_class_name(&name) == leaf_class_name(&repository.design_class));
    if !returns_receiver_class {
        return false;
    }
    repository.operations.iter().any(|repo_op| {
        crate::ddd::design::is_declared_create(repo_op, &repository.design_class)
            && crate::ddd::signature::signature_type(&repo_op.params[0].type_json).dto_name()
                == Some(boundary.as_str())
    })
}

/// Lower a create-shaped op (issue #767) into the collection-level create
/// body: the lone modeled boundary parameter becomes the entity's
/// `Create{Entity}Request` through the shared field-identity mapping
/// ([`crate::ddd::boundary_map::plan_boundary_request`]). Every unmappable
/// member is a NAMED generation error — never a silently dropped field.
pub(super) async fn create_execution(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    entity_title: &str,
    op: &codegraph_core::types::DddServiceOperation,
    params: &[crate::ddd::body_params::BodyParam],
    boundaries: &crate::ddd::dto_boundaries::DtoBoundaryIndex,
) -> Result<ExecutionKind, String> {
    let Some(param) = params.first() else {
        return Err(format!(
            "service op `{}` is create-shaped (returns the bound entity with one modeled \
             boundary parameter) but the body plane resolved no parameter — regenerate \
             the graph",
            op.name
        ));
    };
    if !param.direct_body {
        return Err(format!(
            "service op `{}` is create-shaped, but its body resolves to more than one \
             parameter — a create-shaped op takes exactly ONE input boundary",
            op.name
        ));
    }
    if param.optional {
        // An optional boundary extracts to `Option<Boundary>`, and the mapped
        // construction reads the boundary's FIELDS — a create body is always
        // present by definition, so an optional one is refused by name rather
        // than emitting a handler that dereferences an Option.
        return Err(format!(
            "service op `{}` is create-shaped and its boundary parameter is OPTIONAL \
             (`0..1`); a collection-level create body is always present — declare the \
             parameter required",
            op.name
        ));
    }
    let boundary_name = crate::ddd::signature::signature_type(&op.params[0].type_json)
        .dto_name()
        .unwrap_or_default()
        .to_string();
    let Some(shape) = boundaries.get(&boundary_name) else {
        return Err(format!(
            "service op `{}`: boundary `{boundary_name}` resolves to no modeled DTO shape",
            op.name
        ));
    };
    let plan = crate::ddd::boundary_map::plan_boundary_request(
        crate::ddd::boundary_map::BoundaryTarget {
            db,
            config,
            domain,
            entity_title,
        },
        shape,
        crate::ddd::boundary_map::BoundaryShapeSet {
            shapes: boundaries.shape_map(),
            module_of: boundaries.module_of(),
        },
        crate::ddd::boundary_map::RequestDtoKind::Create,
        param,
    )
    .await
    .map_err(|reason| format!("service op `{}`: {reason}", op.name))?;
    Ok(ExecutionKind::Create {
        plan: super::types::BoundaryPayloadPlan {
            dto_prefix: "Create".to_string(),
            extraction: plan.extraction,
            construct: plan.construct,
            defaulted: plan.defaulted,
            server_defaults: plan.server_defaults,
            request_body: param.request_body.clone(),
            sample: param.sample.clone(),
            required_class_refs: plan.required_class_refs,
        },
    })
}
