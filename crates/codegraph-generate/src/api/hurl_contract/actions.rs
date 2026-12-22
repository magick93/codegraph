//! The service-op action-leg planner (issues #590, #661–#663, #692, #767,
//! #768): the state-aware machine simulation, the aggregate-child legs,
//! and the declared-NotFound failure legs. `OpLeg` is the render model the
//! `actions.tera` template consumes.
use serde::Serialize;

use super::{DECLARED_NOT_FOUND_NOTE, MANUAL_NOTE, derive_fold};
/// One service-op action leg in the actions contract (issue #590).
#[derive(Serialize, Default, Clone)]
pub(super) struct OpLeg {
    pub(super) op_name: String,
    pub(super) service: String,
    pub(super) snake: String,
    /// Expected status: 200 (wired delegation / lowered body), 409 (wrong
    /// state for a machine transition), 422 (malformed child payload), 404
    /// (unknown child under the parent), or 501 (seam).
    pub(super) expect: u16,
    pub(super) seam: bool,
    pub(super) seam_reason: String,
    /// A replay leg proving the wrong-state 409 contract.
    pub(super) wrong_state: bool,
    /// The JSON action body a bodied op's declared parameters need (issue
    /// #662); empty for every other lowering.
    pub(super) body: String,
    /// `true` for a COLLECTION-level child action (`add`, issue #661): the
    /// leg posts to `{item_url_base}/actions/{snake}` — no child id segment,
    /// because the element does not exist yet.
    collection: bool,
    /// Non-empty ⇒ the HTTP method (`GET` for a child `add` read-back leg);
    /// empty ⇒ `POST`.
    method: String,
    /// Non-empty ⇒ a URL SUFFIX appended to `item_url_base` (the child
    /// `add` read-back and the child failure legs); empty ⇒ the action
    /// route.
    url: String,
    /// Non-empty ⇒ the COMPLETE request URL, used verbatim (issue #692's
    /// bogus-parent leg: the collection route with the parent id segment
    /// replaced by the zero uuid — a suffix on `item_url_base` cannot
    /// express that). Empty ⇒ the `url`/`collection` selection.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub(super) full_url: String,
    /// Non-empty ⇒ a `[Captures]` entry (`name: jsonpath "$.data.id"`) this
    /// leg records — the child `add` leg captures the created element.
    capture: String,
    /// Extra `[Asserts]` lines (the read-back leg).
    asserts: Vec<String>,
    /// A human note rendered after the leg's header (`— <note>`).
    note: String,
    /// Non-empty ⇒ this leg's own `Authorization` header instead of the
    /// contract's (another caller, issue #968).
    #[serde(skip_serializing_if = "String::is_empty")]
    auth_header: String,
    /// Non-empty ⇒ the id segment of an item action, instead of the
    /// contract's captured record.
    #[serde(skip_serializing_if = "String::is_empty")]
    record: String,
    /// Non-empty ⇒ the whole entry, verbatim; every other field is ignored.
    #[serde(skip_serializing_if = "String::is_empty")]
    raw: String,
}

impl OpLeg {
    /// A hand-written entry between the action legs.
    pub(super) fn raw(entry: String) -> Self {
        Self {
            raw: entry,
            ..Default::default()
        }
    }

    /// Whether the request passes the route's record load and policy gate, so
    /// the separation-of-duties gate decides it (issue #968). A wrong-state
    /// 409 is answered after that gate.
    pub(super) fn reaches_the_gate(&self) -> bool {
        matches!(self.expect, 200 | 201 | 409)
            && self.method.is_empty()
            && self.url.is_empty()
            && self.full_url.is_empty()
            && self.raw.is_empty()
    }

    /// An item action on the record the contract itself created.
    pub(super) fn on_own_record(&self) -> bool {
        !self.collection && self.capture.is_empty()
    }

    /// The same request, refused 403 by the gate.
    pub(super) fn refused(&self, note: &str) -> Self {
        Self {
            expect: 403,
            wrong_state: false,
            seam_reason: String::new(),
            capture: String::new(),
            asserts: vec![
                "jsonpath \"$.error.message\" contains \"separation of duties\"".to_string(),
            ],
            note: note.to_string(),
            ..self.clone()
        }
    }

    pub(super) fn sent_with(mut self, auth_header: String) -> Self {
        self.auth_header = auth_header;
        self
    }

    /// The same step on another record.
    pub(super) fn on_record(mut self, record: &str, own: &str) -> Self {
        for assert in &mut self.asserts {
            *assert = assert.replace(own, record);
        }
        self.record = record.to_string();
        self
    }
}

/// The action-body JSON one leg sends: one minimal value per declared
/// parameter (`{}` when the op declares none). Empty string ⇒ no body line.
/// A sample JSON body for a checked-SQL read (issue #977): one well-typed
/// value per parameter, keyed by its authored name.
fn sql_read_sample_body(plan: &crate::ddd::service_ops::SqlReadPlan) -> String {
    let mut body = serde_json::Map::new();
    for param in &plan.params {
        let value = match param.rust_type.as_str() {
            "i16" | "i32" | "i64" | "u32" | "u64" => serde_json::json!(1),
            "f32" | "f64" => serde_json::json!(1.0),
            "bool" => serde_json::json!(true),
            "chrono::NaiveDate" | "NaiveDate" => serde_json::json!("2024-01-01"),
            "chrono::DateTime<chrono::Utc>" => serde_json::json!("2024-01-01T00:00:00Z"),
            "uuid::Uuid" | "Uuid" => serde_json::json!("00000000-0000-0000-0000-000000000000"),
            "rust_decimal::Decimal" | "Decimal" => serde_json::json!("1"),
            _ => serde_json::json!("contract"),
        };
        body.insert(param.wire.clone(), value);
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(body)).unwrap_or_default()
}

pub(super) fn op_body_json(route: &crate::ddd::service_ops::ServiceOpRoute) -> String {
    use crate::ddd::service_ops::ExecutionKind;
    // Issue #767: a create-shaped op's body IS the modeled boundary object.
    if let ExecutionKind::Create { plan } = &route.execution {
        return plan.sample.to_string();
    }
    let ExecutionKind::Body { plan } = &route.execution else {
        return String::new();
    };
    if plan.params.is_empty() {
        return String::new();
    }
    // Issue #667: a lone modeled DTO parameter IS the request body, so the
    // contract sends the boundary object directly (not wrapped by its name).
    if plan.params.len() == 1 && plan.params[0].direct_body {
        return if plan.params[0].optional {
            "null".to_string()
        } else {
            plan.params[0].sample.to_string()
        };
    }
    let mut object = serde_json::Map::new();
    for param in &plan.params {
        object.insert(
            param.name.clone(),
            if param.optional {
                serde_json::Value::Null
            } else {
                param.sample.clone()
            },
        );
    }
    serde_json::Value::Object(object).to_string()
}

/// Build the state-aware action legs: walk the machine from its initial
/// state in declaration order. A transition valid from the current state
/// pins 200 and advances; an out-of-order transition pins 409 (the handler
/// refuses it); seams pin 501. Finally, replay one exercised non-self
/// transition from the post-sequence state to GUARANTEE a 409 leg even when
/// declaration order happens to be valid end to end.
///
/// `child_bodies` carries the entity's own create/update payloads: an
/// aggregate child `add` posts the create body and a child `save` posts the
/// update body (issue #661) — the same wire shapes the entity contract
/// exercises, so a DTO change cannot desync the action contract.
#[expect(clippy::too_many_lines, reason = "split pending: #1121")]
pub(super) fn state_aware_legs(
    ops: &[crate::ddd::service_ops::ServiceOpRoute],
    child_bodies: (&str, &str),
    item_url_base: &str,
    capture_ref: &str,
) -> Vec<OpLeg> {
    use crate::ddd::service_ops::{ExecutionKind, ServiceOpTransition};

    let mut current: Option<String> = ops
        .iter()
        .find_map(|op| op.execution.transition_state())
        .map(|state| state.initial.as_str().to_string());

    let mut legs = Vec::with_capacity(ops.len() + 1);
    // Delete legs run LAST: a delete removes the captured row, so any
    // read/transition after it would 404. The contract still exercises the
    // route; only the order is moved.
    let mut delete_legs = Vec::new();
    let mut exercised: Vec<(String, String, ServiceOpTransition)> = Vec::new();
    for op in ops {
        // API-key authorization modes (issue #635): the contract's
        // requests carry `{{api_key}}`, so under `api_key_mode = "agent"`
        // the key arm's verdict decides the leg BEFORE any execution leg —
        // a provable denial pins 403 (the row and the machine stream do
        // not move); a permit reachable only through grant `when`s is
        // undecidable on a fresh fixture and the leg is omitted (never a
        // guessed status). `Unaffected` (bypass, the default) changes
        // nothing.
        match &op.api_key {
            crate::ddd::service_ops::ApiKeyGate::Unaffected
            | crate::ddd::service_ops::ApiKeyGate::Admitted => {}
            crate::ddd::service_ops::ApiKeyGate::Denied { reason } => {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: op.service.clone(),
                    snake: op.snake.clone(),
                    expect: 403,
                    seam: false,
                    seam_reason: String::new(),
                    wrong_state: false,
                    body: String::new(),
                    note: format!(
                        "api_key_mode = \"agent\": the contract's API key is an agent \
                         session and the policy denies it ({reason})"
                    ),
                    ..Default::default()
                });
                continue;
            }
            crate::ddd::service_ops::ApiKeyGate::Conditional => continue,
        }
        if matches!(op.execution, ExecutionKind::Delete) {
            delete_legs.push(OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 200,
                seam: false,
                seam_reason: "wired".to_string(),
                wrong_state: false,
                body: String::new(),
                ..Default::default()
            });
            // A declared `throws NotFound` vocabulary gets its
            // deterministic 404 leg (DD7, issue #665) alongside — the
            // zero uuid never resolves, so the load-or-404 contract is
            // provable without guessing.
            if op.throws.iter().any(|name| name == "NotFound") {
                delete_legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: op.service.clone(),
                    snake: op.snake.clone(),
                    expect: 404,
                    seam: false,
                    seam_reason: String::new(),
                    wrong_state: false,
                    body: String::new(),
                    url: format!("/00000000-0000-0000-0000-000000000000/actions/{}", op.snake),
                    note: DECLARED_NOT_FOUND_NOTE.to_string(),
                    ..Default::default()
                });
            }
            continue;
        }
        // Aggregate child operations (issue #661). `add` appends a NEW
        // element (its own capture + read-back) and pins the create DTO's
        // unknown-field 422 as the failure leg; `save` patches the captured
        // element and pins an unknown id's 404; `remove` DELETES the
        // captured element, so it is deferred to the end like every delete.
        if let ExecutionKind::ChildOp {
            action, read_back, ..
        } = &op.execution
        {
            let child_legs =
                child_action_legs(op, *action, *read_back, child_bodies, item_url_base);
            match action {
                crate::ddd::service_ops::ChildAction::Remove => delete_legs.extend(child_legs),
                _ => legs.extend(child_legs),
            }
            continue;
        }
        // An injected-scope `when` guard (issue #663): the fresh-fixture
        // verdict decides the leg, never a guess — a mis-pinned status
        // fails the suite as hard in either direction.
        // - Denied: the fresh row PROVABLY fails the guard (an optional FK
        //   is NULL — the create body omits nullable props — so the gate
        //   denies before evaluating, or a machine-decided comparison
        //   fails on the initial state) → pin 403, machine stream NOT
        //   advanced.
        // - Unverifiable: some comparison the planner cannot decide → the
        //   leg is OMITTED with the documented header (the
        //   `Body { may_refuse }` precedent).
        // - Satisfied: the guard provably holds → the normal legs below.
        if let Some(guard) = &op.injected_guard {
            match guard.fresh_fixture {
                crate::ddd::service_ops::FreshFixtureGuard::Satisfied => {}
                crate::ddd::service_ops::FreshFixtureGuard::Denied => {
                    legs.push(OpLeg {
                        op_name: op.op_name.clone(),
                        service: op.service.clone(),
                        snake: op.snake.clone(),
                        expect: 403,
                        seam: false,
                        seam_reason: String::new(),
                        wrong_state: false,
                        body: String::new(),
                        note: format!(
                            "injected-scope `when` guard ({}): the fresh fixture row \
                             provably fails the guard (an optional related-reference FK \
                             is left NULL by the create body, or a machine-decided \
                             comparison fails on the related record's initial state), \
                             so the contract pins the denial",
                            guard.condition
                        ),
                        ..Default::default()
                    });
                    continue;
                }
                crate::ddd::service_ops::FreshFixtureGuard::Unverifiable => {
                    continue;
                }
            }
        }
        // A bodied op that may answer a declared 4xx has NO deterministic
        // expected status (it depends on the fixture row the contract just
        // created) — the leg is omitted rather than mis-pinned. The live
        // gate drives those with a hand-authored probe carrying the real
        // parameter values.
        if let ExecutionKind::Body { plan } = &op.execution
            && plan.may_refuse
        {
            continue;
        }
        // A projection read (issue #768): the read model is CONSTRUCTED in
        // the handler, so the contract can prove the derived members
        // COMPUTE — each derive expression folds over the contract's own
        // create body (the same seeded values the row carries) and the leg
        // asserts the computed value on the response. An expression that
        // names a value the create body does not seed (an optional column,
        // a non-numeric leaf) omits that one assert; the 200 leg still
        // covers the route. The item read adds the deterministic zero-uuid
        // 404 (the load-or-404 contract).
        if let ExecutionKind::ProjectionRead { plan } = &op.execution {
            let seeded: serde_json::Value =
                serde_json::from_str(child_bodies.0).unwrap_or(serde_json::Value::Null);
            let asserts: Vec<String> = plan
                .derived
                .iter()
                .filter_map(|member| {
                    // The contract's create body IS the request object (the
                    // `{ "data": … }` envelope is the RESPONSE wrapper) — the
                    // seeded values sit at the top level.
                    let value = derive_fold::fold_derive(&member.expression, &seeded)?;
                    Some(match (plan.collection, &value) {
                        (true, folded) => format!(
                            "jsonpath \"$.data[?(@.id == '{capture_ref}')].{}\" == {}",
                            member.wire_key, folded
                        ),
                        (false, folded) => {
                            format!("jsonpath \"$.data.{}\" == {}", member.wire_key, folded)
                        }
                    })
                })
                .collect();
            legs.push(OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 200,
                seam: false,
                seam_reason: if plan.collection {
                    "collection projection read".to_string()
                } else {
                    "projection read".to_string()
                },
                wrong_state: false,
                body: String::new(),
                collection: plan.collection,
                asserts,
                note: "the projection's derived members are asserted against the seeded row"
                    .to_string(),
                ..Default::default()
            });
            if !plan.collection {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: op.service.clone(),
                    snake: op.snake.clone(),
                    expect: 404,
                    seam: false,
                    seam_reason: String::new(),
                    wrong_state: false,
                    body: String::new(),
                    url: format!("/00000000-0000-0000-0000-000000000000/actions/{}", op.snake),
                    ..Default::default()
                });
            }
            continue;
        }
        // A checked-SQL read (issue #977): a collection-level `QUERY`. A
        // `Dto[]` read answers 200 with a collection whatever the data; a
        // single-row read's status depends on the rows (200 or 404), so only
        // its deterministic failure leg is pinned — a body missing a
        // parameter answers 422 naming it.
        if let ExecutionKind::SqlRead { plan } = &op.execution {
            if plan.returns_many {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: op.service.clone(),
                    snake: op.snake.clone(),
                    expect: 200,
                    method: "QUERY".to_string(),
                    collection: true,
                    body: sql_read_sample_body(plan),
                    asserts: vec!["jsonpath \"$.data\" isCollection".to_string()],
                    note: format!(
                        "checked SQL read `{}.{}` (QUERY)",
                        plan.repository, plan.operation
                    ),
                    ..Default::default()
                });
            }
            if let Some(first) = plan.params.first() {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: op.service.clone(),
                    snake: op.snake.clone(),
                    expect: 422,
                    method: "QUERY".to_string(),
                    collection: true,
                    body: "{}".to_string(),
                    asserts: vec![format!(
                        "jsonpath \"$.error.details[0].field\" == \"{}\"",
                        first.wire
                    )],
                    note: "a missing query parameter is refused by name".to_string(),
                    ..Default::default()
                });
            }
            continue;
        }
        // A decision evaluation (issue #980): whether the decisions succeed
        // depends on the seeded row, so no 200 is guessed — the load-or-404
        // is the route's deterministic contract.
        if let ExecutionKind::Evaluate { .. } = &op.execution {
            legs.push(OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 404,
                method: "QUERY".to_string(),
                url: format!("/00000000-0000-0000-0000-000000000000/actions/{}", op.snake),
                body: "{}".to_string(),
                note: "decision evaluation (QUERY): an unknown record answers 404".to_string(),
                ..Default::default()
            });
            continue;
        }
        // Issue #1104: a composite is COLLECTION-level and answers 201 with one
        // record per step; a body missing a later step's input answers 422
        // once the earlier steps ran — the unit rolls them back. A step whose
        // unbound required entity reference the contract cannot seed omits
        // both legs (the #767 rule).
        if let ExecutionKind::Composite { plan } = &op.execution {
            if plan
                .steps
                .iter()
                .any(|step| !step.required_class_refs.is_empty())
            {
                continue;
            }
            let body = |steps: &[crate::ddd::service_ops::CompositeStep]| {
                serde_json::Value::Object(
                    steps
                        .iter()
                        .map(|step| (step.key.clone(), step.sample.clone()))
                        .collect(),
                )
                .to_string()
            };
            legs.push(OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 201,
                seam_reason: "composite".to_string(),
                collection: true,
                body: body(&plan.steps),
                ..Default::default()
            });
            if let Some((last, earlier)) = plan.steps.split_last()
                && !earlier.is_empty()
            {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: op.service.clone(),
                    snake: op.snake.clone(),
                    expect: 422,
                    collection: true,
                    body: body(earlier),
                    note: format!(
                        "composite without step `{}`: the earlier steps run, then the \
                             request fails and the unit rolls them back",
                        last.key
                    ),
                    ..Default::default()
                });
            }
            continue;
        }
        // Issue #1115: a hand-written body's outcome is the consumer's.
        if matches!(op.execution, ExecutionKind::Manual { .. }) {
            legs.push(manual_leg(op));
            continue;
        }
        let leg = match &op.execution {
            ExecutionKind::Seam { reason } => OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 501,
                seam: true,
                seam_reason: reason.clone(),
                wrong_state: false,
                body: String::new(),
                ..Default::default()
            },
            ExecutionKind::Update { .. } | ExecutionKind::Body { .. }
                if op
                    .execution
                    .transition_state()
                    .is_some_and(|state| !state.op.is_empty()) =>
            {
                let state = op
                    .execution
                    .transition_state()
                    .expect("guarded by the match arm");
                let body = op_body_json(op);
                let from = current
                    .clone()
                    .unwrap_or_else(|| state.initial.as_str().to_string());
                match state.op.iter().find(|t| t.from.as_str() == from) {
                    Some(transition) => {
                        exercised.push((
                            op.op_name.clone(),
                            op.service.clone(),
                            transition.clone(),
                        ));
                        current = Some(transition.to.as_str().to_string());
                        OpLeg {
                            op_name: op.op_name.clone(),
                            service: op.service.clone(),
                            snake: op.snake.clone(),
                            expect: 200,
                            seam: false,
                            seam_reason: "wired".to_string(),
                            wrong_state: false,
                            body,
                            ..Default::default()
                        }
                    }
                    None => OpLeg {
                        op_name: op.op_name.clone(),
                        service: op.service.clone(),
                        snake: op.snake.clone(),
                        expect: 409,
                        seam: false,
                        seam_reason: format!("no transition from the current state `{from}`"),
                        wrong_state: true,
                        body,
                        ..Default::default()
                    },
                }
            }
            // Issue #767: a payload carrying a REQUIRED entity reference
            // cannot be seeded by a generated contract (the target row is not
            // created here), so the leg would post the nil uuid and 500 —
            // omit it and record the omission in the contract header.
            ExecutionKind::Create { plan } if !plan.required_class_refs.is_empty() => continue,
            // Issue #767: a create-shaped op is COLLECTION-level and answers
            // 201 with the created record (the entity create's own contract).
            ExecutionKind::Create { .. } => OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 201,
                seam: false,
                seam_reason: "collection-level create".to_string(),
                wrong_state: false,
                collection: true,
                body: op_body_json(op),
                ..Default::default()
            },
            _ => OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 200,
                seam: false,
                seam_reason: "wired".to_string(),
                wrong_state: false,
                body: op_body_json(op),
                ..Default::default()
            },
        };
        legs.push(leg);
        // A declared `throws NotFound` vocabulary gets a deterministic 404
        // leg (DD7, issue #665): the action on the zero uuid always 404s
        // (the load-or-404 is the route's existence contract), so the
        // declared-error path is pinned without guessing. Body ops with
        // 4xx raises already emit no leg (the may_refuse rule above); a
        // seam 501s regardless; child actions carry their own failure
        // legs.
        if op.throws.iter().any(|name| name == "NotFound")
            && !matches!(
                op.execution,
                ExecutionKind::Seam { .. }
                    | ExecutionKind::Body { .. }
                    | ExecutionKind::Create { .. }
                    | ExecutionKind::ChildOp { .. }
            )
        {
            legs.push(OpLeg {
                op_name: op.op_name.clone(),
                service: op.service.clone(),
                snake: op.snake.clone(),
                expect: 404,
                seam: false,
                seam_reason: String::new(),
                wrong_state: false,
                body: String::new(),
                url: format!("/00000000-0000-0000-0000-000000000000/actions/{}", op.snake),
                note: DECLARED_NOT_FOUND_NOTE.to_string(),
                ..Default::default()
            });
        }
    }

    // Guarantee the wrong-state edge is exercised. Replaying an already
    // exercised transition from the final state is a 409 unless the
    // transition is a self-edge (which leaves the state addressable again).
    if let Some(current) = current.as_deref()
        && let Some((op_name, service, transition)) = exercised
            .iter()
            .rev()
            .find(|(_, _, t)| t.to.as_str() == current && t.from != t.to)
    {
        legs.push(OpLeg {
            op_name: op_name.clone(),
            service: service.clone(),
            snake: codegraph_naming::to_snake_case(op_name),
            expect: 409,
            seam: false,
            seam_reason: format!(
                "wrong-state replay: `{}` has no transition from `{current}`",
                transition.from
            ),
            wrong_state: true,
            body: String::new(),
            ..Default::default()
        });
    }
    legs.extend(delete_legs);
    legs
}

/// The hurl legs one aggregate child action emits (issue #661):
///
/// - `add` → POST the collection action with the entity's create body
///   (200, capturing the created element), an optional read-back GET by the
///   captured id (200 — proves the element really landed and is readable
///   under the parent), then the failure legs: the create DTO denies unknown
///   fields, so a bogus key pins 422; and (issue #692) the SAME collection
///   route with the parent id segment replaced by the zero uuid pins 404 —
///   the handler's parent load-or-404 is the route's existence contract, so
///   a bogus parent must never reach the FK (a 500, pre-fix);
/// - `save` → POST the item action with the entity's update body (200), then
///   the failure leg: an unknown child id under the parent pins 404;
/// - `remove` → POST the item action (200, the caller defers it to the end),
///   then the same unknown-id 404 failure leg.
pub(super) fn child_action_legs(
    op: &crate::ddd::service_ops::ServiceOpRoute,
    action: crate::ddd::service_ops::ChildAction,
    read_back: bool,
    child_bodies: (&str, &str),
    item_url_base: &str,
) -> Vec<OpLeg> {
    use crate::ddd::service_ops::ChildAction;

    let base = &op.service;
    // Issue #767: when the operation declares a modeled INPUT boundary whose
    // source class IS the child, the handler deserializes THAT type (its own
    // `deny_unknown_fields`), not the child's generated request DTO — so the
    // contract must send the boundary's sample, or every leg would 422 on a
    // key the boundary does not declare.
    let payload = op.execution.child_payload();
    let payload_body = payload.map(|plan| plan.sample.to_string());
    let add_body = payload_body
        .clone()
        .unwrap_or_else(|| child_bodies.0.to_string());
    let save_body = payload_body.unwrap_or_else(|| child_bodies.1.to_string());
    // A required entity reference in the boundary payload cannot be seeded by
    // a generated contract (the target row is not created here), so a payload
    // leg would post the nil uuid and 500 — the same rule the collection-level
    // create leg follows. The ownership / unknown-field failure legs stay.
    let payload_unseedable = payload.is_some_and(|plan| !plan.required_class_refs.is_empty());
    let mut legs = Vec::new();
    // Issue #1107: a parent-state guard. The fresh parent sits in its
    // machine's initial state, so the guard's verdict over it decides the
    // action leg (the #663 three-verdict model): Denied pins the 403 (and no
    // element is written), Unverifiable omits the leg, Satisfied keeps the
    // ordinary 2xx legs. The 404 failure legs answer before the guard.
    if let Some(guard) = op.execution.child_root_guard() {
        use crate::ddd::service_ops::FreshFixtureGuard;
        match guard.fresh_fixture {
            FreshFixtureGuard::Satisfied => {}
            verdict => {
                if verdict == FreshFixtureGuard::Denied {
                    legs.push(OpLeg {
                        op_name: op.op_name.clone(),
                        service: base.clone(),
                        snake: op.snake.clone(),
                        expect: 403,
                        body: match action {
                            ChildAction::Add => add_body.clone(),
                            ChildAction::Save => save_body.clone(),
                            ChildAction::Remove => String::new(),
                        },
                        collection: action == ChildAction::Add,
                        note: format!(
                            "parent-state guard ({}): the fresh parent provably fails \
                             it, so the action is refused and nothing is written",
                            guard.condition
                        ),
                        ..Default::default()
                    });
                }
                match action {
                    ChildAction::Add => {
                        legs.push(add_bogus_parent_leg(op, item_url_base, &add_body))
                    }
                    ChildAction::Save | ChildAction::Remove => legs.push(child_failure_leg(op)),
                }
                return legs;
            }
        }
    }
    match action {
        ChildAction::Add => {
            let capture = format!("added_{}_id", op.snake);
            if !payload_unseedable {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: base.clone(),
                    snake: op.snake.clone(),
                    expect: 200,
                    body: add_body.clone(),
                    collection: true,
                    capture: capture.clone(),
                    note: "aggregate child `add` — create-and-link under the parent".to_string(),
                    ..Default::default()
                });
            }
            if read_back && !payload_unseedable {
                legs.push(OpLeg {
                    op_name: format!("{} (read-back)", op.op_name),
                    service: base.clone(),
                    snake: op.snake.clone(),
                    expect: 200,
                    method: "GET".to_string(),
                    url: format!("/{{{{{capture}}}}}"),
                    asserts: vec![r#"jsonpath "$.data.id" exists"#.to_string()],
                    note: "read-back: the added element is readable under the parent".to_string(),
                    ..Default::default()
                });
            }
            legs.push(OpLeg {
                op_name: format!("{} (failure)", op.op_name),
                service: base.clone(),
                snake: op.snake.clone(),
                expect: 422,
                collection: true,
                body: "{\n  \"__unknown_field__\": true\n}".to_string(),
                note: "failure leg: the create body denies unknown fields (422)".to_string(),
                ..Default::default()
            });
            // Issue #692: the bogus-parent 404 leg — the same collection
            // route under a parent id that does not exist. The handler's
            // parent load-or-404 must answer BEFORE the create; a leg that
            // 500s (the FK failure surfacing) or 200s (a missing parent
            // check) fails the contract.
            legs.push(add_bogus_parent_leg(op, item_url_base, &add_body));
        }
        ChildAction::Save => {
            if !payload_unseedable {
                legs.push(OpLeg {
                    op_name: op.op_name.clone(),
                    service: base.clone(),
                    snake: op.snake.clone(),
                    expect: 200,
                    body: save_body.clone(),
                    note: "aggregate child `save` — update the parent-scoped element".to_string(),
                    ..Default::default()
                });
            }
            legs.push(child_failure_leg(op));
        }
        ChildAction::Remove => {
            legs.push(OpLeg {
                op_name: op.op_name.clone(),
                service: base.clone(),
                snake: op.snake.clone(),
                expect: 200,
                note: "aggregate child `remove` — delete the parent-scoped element".to_string(),
                ..Default::default()
            });
            legs.push(child_failure_leg(op));
        }
    }
    legs
}

/// The child `add`'s bogus-parent leg (issue #692): the same collection
/// route under a parent id that does not exist must answer 404 through the
/// parent load (or the #1107 guard's locked load) — never a 500.
fn add_bogus_parent_leg(
    op: &crate::ddd::service_ops::ServiceOpRoute,
    item_url_base: &str,
    add_body: &str,
) -> OpLeg {
    OpLeg {
        op_name: format!("{} (failure)", op.op_name),
        service: op.service.clone(),
        snake: op.snake.clone(),
        expect: 404,
        full_url: format!(
            "{}/actions/{}",
            zero_uuid_parent_base(item_url_base),
            op.snake
        ),
        body: add_body.to_string(),
        note: "failure leg: a bogus parent answers 404 through the parent \
               load-or-404 — never a 500"
            .to_string(),
        ..Default::default()
    }
}

/// The nested entity URL with every parent id capture replaced by the zero
/// uuid (issue #692): the bogus-parent probe's base. `{{base_url}}` stays
/// verbatim (it is the hurl origin variable); the parent captures end in
/// `_id`. Depth-2 chains replace every ancestor id — a bogus grandparent
/// fails the parent load just as deterministically.
pub(super) fn zero_uuid_parent_base(item_url_base: &str) -> String {
    const ZERO_UUID: &str = "00000000-0000-0000-0000-000000000000";
    let mut out = String::with_capacity(item_url_base.len());
    let mut rest = item_url_base;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let Some(end_offset) = rest[start..].find("}}") else {
            break;
        };
        let name = rest[start + 2..start + end_offset].trim();
        if name == "base_url" {
            out.push_str(&rest[start..start + end_offset + 2]);
        } else {
            out.push_str(ZERO_UUID);
        }
        rest = &rest[start + end_offset + 2..];
    }
    out.push_str(rest);
    out
}

/// The child action's failure leg: an id the parent does not own (the zero
/// uuid) must 404 — the scoped read is the route's ownership contract.
pub(super) fn child_failure_leg(op: &crate::ddd::service_ops::ServiceOpRoute) -> OpLeg {
    OpLeg {
        op_name: format!("{} (failure)", op.op_name),
        service: op.service.clone(),
        snake: op.snake.clone(),
        expect: 404,
        url: format!("/00000000-0000-0000-0000-000000000000/actions/{}", op.snake),
        note: "failure leg: an element the parent does not own answers 404".to_string(),
        ..Default::default()
    }
}

/// The one leg of a hand-written body (issue #1115): the record load the
/// generator owns answers 404 for an unknown id (zero uuid).
fn manual_leg(op: &crate::ddd::service_ops::ServiceOpRoute) -> OpLeg {
    OpLeg {
        op_name: op.op_name.clone(),
        service: op.service.clone(),
        snake: op.snake.clone(),
        expect: 404,
        seam: false,
        seam_reason: String::new(),
        wrong_state: false,
        body: String::new(),
        url: format!("/00000000-0000-0000-0000-000000000000/actions/{}", op.snake),
        note: MANUAL_NOTE.to_string(),
        ..Default::default()
    }
}
