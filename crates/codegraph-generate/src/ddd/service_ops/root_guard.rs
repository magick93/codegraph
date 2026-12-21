//! Parent-state guards on aggregate child operations (issue #1107,
//! pherolang#528).
//!
//! A `children <Root>` operation may guard on its aggregate root:
//! `appendItem(TimecardItem item) => items.add when (root.timecardStatus ==
//! Open);`. The compiler lowers every `root.<field>` path as a
//! `conditionPaths` row with the `root` scope. This module plans the
//! handler side: the parent row is locked (`FOR SHARE`) on the request's
//! unit of work, loaded through the parent's own RLS-scoped query plane,
//! and the whole condition is evaluated over it (plus the loaded child row
//! for `save`/`remove`). A guard that does not hold is 403 and nothing is
//! written; the lock keeps a concurrent transition of the parent from
//! landing between the check and the write.

use std::collections::HashMap;

use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{DddConditionScope, DddServiceOperation};
use phero_expr::{Expr, ExprKind};

use super::injected_guard::injected_guard_facts;
use super::types::{
    ChildAction, ChildParentLoad, FieldInfo, FreshFixtureGuard, RootGuard, RowLock, fields_for,
};
use super::when_lower::{InjectedMachine, InjectedScope, lower_when_scoped};
use crate::ddd::design::DddDesignSurface;

/// The guard's name for the loaded parent inside the handler.
pub(super) const ROOT_LOCAL: &str = "root_record";

/// The qualifier the compiler accepts for the aggregate root (pherolang#528).
const ROOT_QUALIFIER: &str = "root";

/// Whether the operation's `when` reads the aggregate root.
pub(super) fn reads_root(op: &DddServiceOperation) -> bool {
    op.condition_paths
        .iter()
        .any(|path| matches!(path.scope, DddConditionScope::Root { .. }))
}

/// The inputs of [`plan_root_guard`].
pub(super) struct RootGuardInput<'a> {
    pub db: &'a dyn GraphQuerier,
    /// The parent aggregate's schema title.
    pub parent_title: &'a str,
    /// The child entity's schema title (the guard's own record).
    pub child_title: &'a str,
    /// The child's fields, read by bare names on `save`/`remove`.
    pub child_fields: &'a HashMap<String, FieldInfo>,
    /// The child's machine states (bare enum literals).
    pub child_states: &'a [String],
    pub action: ChildAction,
    /// The child row is loaded before the guard (`save`/`remove` with a
    /// `read` plane).
    pub record_load: bool,
    pub row_lock: RowLock,
    /// The parent's query slot (the #692 resolution, fail closed).
    pub load: ChildParentLoad,
}

/// Plan the parent-state guard of one child operation, or `None` when its
/// `when` reads no root field. Every shape the lowering cannot express is a
/// named generation error (the closed subset refuses, it never narrows).
pub(super) async fn plan_root_guard(
    op: &DddServiceOperation,
    input: RootGuardInput<'_>,
) -> Result<Option<RootGuard>, String> {
    if !reads_root(op) {
        return Ok(None);
    }
    let Some(source) = op.condition.as_deref() else {
        return Ok(None);
    };
    let db = input.db;
    let Some(parent) = db
        .get_schema(input.parent_title)
        .await
        .map_err(|e| e.to_string())?
    else {
        return Err(format!(
            "child operation `{}`: the aggregate root `{}` resolves to no schema — the \
             parent-state guard has no record to read",
            op.name, input.parent_title
        ));
    };
    let parent_props = db
        .get_properties(input.parent_title)
        .await
        .map_err(|e| e.to_string())?;
    let machine = DddDesignSurface::from_graph(db)
        .await
        .ok()
        .and_then(|surface| surface.machine_for(input.parent_title));
    let scope = InjectedScope {
        root: ROOT_QUALIFIER.to_string(),
        local: ROOT_LOCAL.to_string(),
        slot: format!("{}_{}", input.load.domain, input.load.module),
        auditable: input.load.auditable,
        fk_field: "parent_id".to_string(),
        fk_optional: false,
        fields: fields_for(&parent_props),
        machine: machine.map(|m| InjectedMachine {
            states: m.states().into_iter().map(str::to_string).collect(),
            field: m.field,
            initial: m.initial,
        }),
        direct_load: None,
    };
    let mut states = input.child_states.to_vec();
    if let Some(machine) = &scope.machine {
        for state in &machine.states {
            if !states.contains(state) {
                states.push(state.clone());
            }
        }
    }
    // `add` runs before the child row exists: a bare (child) name in the
    // guard has no record to read. `save`/`remove` read the loaded row.
    let empty = HashMap::new();
    let own_fields = if input.record_load {
        input.child_fields
    } else {
        &empty
    };
    let scopes = [scope];
    let lowered = lower_when_scoped(
        source,
        &op.name,
        input.child_title,
        own_fields,
        &states,
        &scopes,
    )
    .map_err(|reason| {
        if input.action == ChildAction::Add {
            format!(
                "child operation `{}`: {reason} (an `add` guard may read only the aggregate \
                 root through `root.<field>` — the child row does not exist yet)",
                op.name
            )
        } else if !input.record_load {
            format!(
                "child operation `{}`: {reason} (the child entity exposes no `read`, so the \
                 guard can read only the aggregate root)",
                op.name
            )
        } else {
            reason
        }
    })?;
    let fresh_fixture = fresh_fixture_verdict(op, source, &scopes, own_fields, &states);
    Ok(Some(RootGuard {
        condition: source.to_string(),
        lowered,
        lock_table: format!("\"{}\".\"{}\"", input.load.domain, parent.pg_table_name()),
        load: input.load,
        row_lock: input.row_lock,
        fresh_fixture,
    }))
}

/// The fresh-fixture verdict of a root guard, the #663 three-verdict model:
/// a fresh parent sits in its machine's initial state, so a machine-decided
/// `root.<state field>` comparison is provable either way. Anything else the
/// guard reads (a child field, a non-machine root field) leaves a passing
/// verdict undecided — never a guessed 200.
fn fresh_fixture_verdict(
    op: &DddServiceOperation,
    source: &str,
    scopes: &[InjectedScope],
    own_fields: &HashMap<String, FieldInfo>,
    states: &[String],
) -> FreshFixtureGuard {
    let Some(facts) = injected_guard_facts(op, scopes) else {
        return FreshFixtureGuard::Unverifiable;
    };
    match facts.fresh_fixture {
        FreshFixtureGuard::Satisfied => {
            let parsed = phero_expr::parse(source);
            match parsed.ast.filter(|_| parsed.errors.is_empty()) {
                Some(ast) if !reads_outside_root(&ast, own_fields, states) => {
                    FreshFixtureGuard::Satisfied
                }
                _ => FreshFixtureGuard::Unverifiable,
            }
        }
        other => other,
    }
}

/// Whether the condition reads anything besides `root.<field>` and literals.
fn reads_outside_root(
    expr: &Expr,
    own_fields: &HashMap<String, FieldInfo>,
    states: &[String],
) -> bool {
    match &expr.kind {
        ExprKind::Name(name) => own_fields.contains_key(name) || !states.contains(name),
        ExprKind::FeatureAccess { receiver, name, .. } => match &receiver.kind {
            ExprKind::Name(root) if root == ROOT_QUALIFIER => false,
            // A qualified enum literal (`TimecardStatus.Open`).
            ExprKind::Name(_) => !states.contains(&name.value),
            _ => true,
        },
        ExprKind::Binary { lhs, rhs, .. } => {
            reads_outside_root(lhs, own_fields, states)
                || reads_outside_root(rhs, own_fields, states)
        }
        ExprKind::Unary { expr, .. } => reads_outside_root(expr, own_fields, states),
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::String(_)
        | ExprKind::Bool(_)
        | ExprKind::Null
        | ExprKind::Date { .. } => false,
        _ => true,
    }
}
