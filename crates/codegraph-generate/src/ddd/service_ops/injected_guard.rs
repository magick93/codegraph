//! The fresh-fixture verdict of an injected-scope `when` guard (issue
//! #663): the facts the hurl contract planner reads to pin, keep or omit a
//! guarded leg. Split out of `routes.rs` (the #751 size budget).

use codegraph_naming::to_snake_case;
use phero_expr::{BinOp, Expr, ExprKind, UnOp};

use super::types::{FreshFixtureGuard, InjectedGuard};
use super::when_lower::InjectedScope;

/// The compact guard facts the hurl contract's planner needs (issue #663):
/// the THREE-verdict model — [`FreshFixtureGuard::Satisfied`] (every
/// comparison machine-decided and passing on a fresh row), [`FreshFixtureGuard::Denied`]
/// (an optional FK — the fresh row's FK is NULL and the gate denies before
/// evaluating — or a machine-decided comparison failing on the fresh row),
/// or [`FreshFixtureGuard::Unverifiable`] (any comparison the collector
/// does not fully understand). `None` when the op carries no injected
/// scopes.
pub(super) fn injected_guard_facts(
    op: &codegraph_core::types::DddServiceOperation,
    scopes: &[InjectedScope],
) -> Option<InjectedGuard> {
    if scopes.is_empty() {
        return None;
    }
    let source = op.condition.as_deref()?;
    let verdict = |fresh: FreshFixtureGuard| {
        Some(InjectedGuard {
            condition: source.to_string(),
            fresh_fixture: fresh,
        })
    };
    // An optional FK denies BEFORE any comparison is evaluated: the create
    // body omits nullable props, so the fresh row's FK is NULL and the
    // rendered `let Some(..) else` fires. Provable 403 regardless of the
    // condition's content.
    if scopes.iter().any(|scope| scope.fk_optional) {
        return verdict(FreshFixtureGuard::Denied);
    }
    let parsed = phero_expr::parse(source);
    let Some(ast) = parsed.ast.filter(|_| parsed.errors.is_empty()) else {
        return verdict(FreshFixtureGuard::Unverifiable);
    };
    let mut comparisons = Vec::new();
    // Only comparisons under PLAIN AND from the root are collected (a
    // failing one there decides the whole guard); negation, `||`
    // composition and arithmetic set `fully_understood = false` and their
    // subtrees are not pushed — uncollected ⇒ Unverifiable (omit, never
    // guess).
    let mut fully_understood = true;
    collect_injected_comparisons(&ast, scopes, &mut comparisons, &mut fully_understood, true);
    // Every pushed comparison is machine-decidable (the collector filters);
    // a decided comparison FAILING on the fresh row means, under AND
    // composition (the only composition collected), the guard is false.
    let machine_decided: Vec<bool> = comparisons
        .iter()
        .map(|(scope_index, _, op, literal)| {
            let machine = scopes[*scope_index]
                .machine
                .as_ref()
                .expect("the collector only pushes machine-decidable comparisons");
            match op {
                BinOp::Eq => literal == &machine.initial,
                BinOp::Ne => literal != &machine.initial,
                _ => false,
            }
        })
        .collect();
    if machine_decided.iter().any(|passes| !passes) {
        return verdict(FreshFixtureGuard::Denied);
    }
    if !fully_understood || comparisons.is_empty() {
        return verdict(FreshFixtureGuard::Unverifiable);
    }
    verdict(FreshFixtureGuard::Satisfied)
}

/// The `(scope index, field, operator, literal)` triples of every injected
/// eq/ne comparison the planner can decide. ONLY comparisons under PLAIN
/// AND from the root are pushed, and ONLY machine-decidable ones (the
/// scope carries a machine and the field is its machine field): anything
/// else in a plain-AND context — ordering comparisons (`hours > 100`),
/// same-scope field-to-field, float/bool/date literals, non-machine
/// fields — is a conjunct that can fail on the fresh row while the
/// collected set reads Satisfied, so it sets `fully_understood = false`
/// and the planner's verdict becomes Unverifiable: the contract OMITS the
/// leg — a guess in either direction fails the suite just as hard.
/// Negation flips polarity and `||` may pass via the own-record side, so
/// their whole subtrees are undecided too. Pure own-record leaf
/// comparisons are skipped without marking: the planner's injected
/// verdict does not reason about them (the own-machine state is the
/// existing state-aware planner's input; a non-transition op's own-record
/// conjuncts are the documented pre-#663 surface).
#[allow(clippy::too_many_arguments)]
fn collect_injected_comparisons(
    expr: &Expr,
    scopes: &[InjectedScope],
    out: &mut Vec<(usize, String, BinOp, String)>,
    fully_understood: &mut bool,
    plain_and: bool,
) {
    // A decidable literal is a bare name (an enum member), a string, or an
    // integer — everything else (floats, bools, dates, arithmetic) leaves
    // the fresh value undecidable.
    let literal_side = |e: &Expr| -> Option<String> {
        match &e.kind {
            ExprKind::Name(name) => Some(name.clone()),
            ExprKind::String(text) => Some(text.clone()),
            ExprKind::Int(value) => Some(value.to_string()),
            _ => None,
        }
    };
    // Machine-decidable at COLLECT time: the scope carries a machine and
    // the field is its machine field. A non-machine Eq/Ne conjunct's fresh
    // value is fixture-seeded (required ints seed 42, strings seed
    // `contract-{table}`, codelists seed values[0]) — deciding it at the
    // fold would guess.
    let machine_decidable = |index: usize, field: &str| -> bool {
        scopes[index].machine.as_ref().is_some_and(|machine| {
            let snake = to_snake_case(&machine.field);
            let names = [machine.field.as_str(), snake.as_str()];
            names.contains(&field)
        })
    };
    match &expr.kind {
        ExprKind::Binary { op, lhs, rhs } => {
            let lhs_injected = injected_scope_of(lhs, scopes);
            let rhs_injected = injected_scope_of(rhs, scopes);
            let touches = lhs_injected.is_some() || rhs_injected.is_some();
            if plain_and && matches!(*op, BinOp::Eq | BinOp::Ne) && touches {
                // An injected-side Eq/Ne conjunct under plain AND: it can
                // decide the whole guard — understand it or mark undecided.
                // The operands of a comparison are values, not conjuncts —
                // nothing more to collect either way.
                if let (Some((index, field)), Some(literal)) = (lhs_injected, literal_side(rhs)) {
                    // NOTE: `literal` may be any bare Name — including an
                    // OWN-record field when a future relaxation lifts the
                    // cross-scope field-to-field refusal (the lowering
                    // refuses that pair today, so this push is unreachable
                    // for it). If that refusal ever lifts, re-derive the
                    // freshness reasoning here — a decided-but-meaningless
                    // comparison would silently mis-verdict (#749's
                    // follow-up ledger).
                    if machine_decidable(index, &field) {
                        out.push((index, field, *op, literal));
                    } else {
                        *fully_understood = false;
                    }
                    return;
                }
                if let (Some(literal), Some((index, field))) = (literal_side(lhs), rhs_injected) {
                    // Flip so the literal is compared against the field.
                    let flipped = match op {
                        BinOp::Eq => BinOp::Eq,
                        _ => BinOp::Ne,
                    };
                    if machine_decidable(index, &field) {
                        out.push((index, field, flipped, literal));
                    } else {
                        *fully_understood = false;
                    }
                    return;
                }
                // An injected comparison the collector cannot represent —
                // ordering, same-scope field-to-field, float/bool/date
                // literals, cross-scope pairs — is a dropped conjunct that
                // can fail on the fresh row while the collected set reads
                // Satisfied. Undecided, never dropped-silent.
                *fully_understood = false;
                return;
            }
            if plain_and && touches {
                // An ordering (or otherwise non-Eq/Ne) injected-side
                // conjunct under plain AND: the fresh value may be derivable
                // (required ints seed 42) but the planner does not model it
                // — undecided, never dropped-silent. The operands are
                // values, not conjuncts — nothing more to collect.
                *fully_understood = false;
                return;
            }
            if !touches && !matches!(*op, BinOp::And | BinOp::Or) {
                // A pure own-record LEAF comparison (its operands are
                // values — nothing injected anywhere in it): skip without
                // marking. AND/OR nodes always recurse: their operands ARE
                // the conjuncts.
                return;
            }
            match op {
                // `||`: the guard may pass via the own-record side — the
                // collected set no longer decides the whole condition, and
                // nothing under it is plain-AND from the root.
                BinOp::Or => *fully_understood = false,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div => *fully_understood = false,
                _ => {}
            }
            let child_and = plain_and && matches!(*op, BinOp::And);
            collect_injected_comparisons(lhs, scopes, out, fully_understood, child_and);
            collect_injected_comparisons(rhs, scopes, out, fully_understood, child_and);
        }
        ExprKind::Unary { op, expr } => {
            // Negation flips polarity: an un-negated collect would decide
            // the comparison upside down, and nothing under it is
            // plain-AND from the root.
            if matches!(op, UnOp::Not) {
                *fully_understood = false;
            }
            collect_injected_comparisons(expr, scopes, out, fully_understood, false);
        }
        _ => {}
    }
}

/// The injected scope `expr`'s FEATURE-ACCESS root names, if it is a bare
/// `Root.field` chain (the collect shape).
fn injected_scope_of(expr: &Expr, scopes: &[InjectedScope]) -> Option<(usize, String)> {
    let ExprKind::FeatureAccess {
        receiver,
        name,
        optional_safe: false,
    } = &expr.kind
    else {
        return None;
    };
    let ExprKind::Name(root) = &receiver.kind else {
        return None;
    };
    let index = scopes.iter().position(|scope| &scope.root == root)?;
    Some((index, name.value.clone()))
}
