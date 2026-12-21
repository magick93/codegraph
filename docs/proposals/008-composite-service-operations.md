# Proposal: composite service operations (several aggregates, one transaction)

Status: **implemented upstream** (pherolang#525, commit 0ecb0f8) — consumer issue: #1104
(needed by crewbase#228)
Shipped as: `ServiceOperation.steps: Vec<StepRef { service, service_ref, operation,
bindings: Vec<StepBinding { member, from_step }> }>`, `DDD_MODEL_FORMAT_VERSION` 6.
One change from this draft: a step must be a statement-BODY operation with one DTO
input (`Worker register(WorkerDraft draft) => WorkerRepository { … }`), not any public
op. codegraph mirrors the steps and refuses each composite by name until it lowers.

Target: pherolang (phero-driver ddd designs; phero-ir `ServiceOperation`)

## Problem

Some operations have to save two aggregates or neither. The case in hand is
hiring: create a `Person`, then a `Worker` that refers to it. Each generated
write is its own request and its own transaction, so when the second save
fails the first one stays committed. Consumers work around this by choosing
both business ids up front, looking each record up before saving it, and
retrying. That costs up to four requests, and an abandoned attempt still
leaves an orphan.

The model has no way to say "these operations go together". Executable
bodies (proposal 003) operate on the route's own aggregate only: `self.save`
is the bound repository. Child operations (proposal 004) stay inside one
aggregate. An operation that runs other service operations in order is the
missing construct.

codegraph can already run it. Since codegraph#1086 every generated request
runs in ONE database transaction with one RLS session, and every command
method has a form that joins a caller's transaction. What is missing is the
model fact.

## Proposed syntax

A delegation to an ordered list of service operations:

```
service OnboardingService {
    inject WorkerService;
    inject EmploymentService;

    onboard => [WorkerService.register, EmploymentService.start]
        capability Onboard
        emits WorkerOnboarded;
}
```

Each step names a public operation of an injected service. A step's input is
that operation's own (modeled boundary) input. A later step may consume a
record an earlier step returned:

- **Implicit.** When exactly one member of the later step's input is typed as
  the class an earlier step returns, that member is bound to the returned
  record's identity.
- **Explicit.** Otherwise the step names the binding, and the compiler
  refuses any ambiguity:
  `EmploymentService.start { worker = register }`.

## Proposed IR

```rust
pub struct ServiceOperation {
    // ...
    pub steps: Vec<StepRef>,          // NEW, empty for every other op
}

#[serde(rename_all = "camelCase")]
pub struct StepRef {
    pub service: String,              // the injected service
    pub operation: String,            // its public operation
    pub bindings: Vec<StepBinding>,   // resolved, implicit ones included
}

#[serde(rename_all = "camelCase")]
pub struct StepBinding {
    pub member: String,               // the later step's input member
    pub from_step: usize,             // index of the earlier step
}
```

`DDD_MODEL_FORMAT_VERSION` moves once, for the new field.

Compiler checks:

- every step resolves to a PUBLIC operation of an injected service. A
  `protected` operation, an `abstract` operation and a composite (v1: no
  nesting) are errors;
- each step's input is a single modeled DTO boundary, which keeps the
  request body well defined;
- every binding names an earlier step, and the earlier step's return type is
  the member's class. An ambiguous implicit binding is an error naming the
  candidates;
- a composite declares no body and no `transition`. Its `capability` is
  checked in addition to each step's own, never in place of it;
- `emits` follows the existing rules (E0416 included), and its payload binds
  against the steps' returned records.

## Semantics (what a consumer may rely on)

- **One unit.** All steps commit together or not at all. A failure in any
  step, including a guard, invariant or declared raise, rolls back every
  earlier step.
- **Each step is itself.** A step applies its own capability, `when` guard,
  invariants and `throws`. The composite adds only its own capability.
- **Effects once.** Events, push deliveries and case starts are published
  once, with the commit.
- **Repeats.** A repeat carrying the same business identities violates the
  per-tenant uniqueness of the sole `id` feature. The whole unit rolls back
  and answers a conflict, so nothing is written twice. Replaying the stored
  records instead is out of scope.
- **Placement.** Steps may span modules of one application. A deployment
  whose components cannot share a transaction (one worker per domain) is the
  generator's refusal, not a compile error.

## Acceptance

- Conformance fixtures:
  - a two-step composite with an implicit binding;
  - an explicit binding;
  - an ambiguous-binding refusal;
  - a protected-step refusal;
  - a nested-composite refusal;
  - `emits` on a composite.
- codegraph (#1104) lowers a composite to one collection-level action route:
  - the body carries one part per step;
  - the steps run in one unit of work and commit once;
  - a cross-domain composite under the Workers topology is refused by name.

## Consumer impact

- Wire: `POST …/{entity}/actions/{op}` on the first step's entity, body
  `{ "<step operation>": <step input>, … }`, response 201 with one record per
  step.
- Serde-defaulted IR field: existing artifacts parse unchanged, apart from
  the format bump.
- Retires the client-side "choose ids, look up, retry" workaround
  (crewbase#228).
