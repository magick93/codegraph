# Proposal: read DTO members in statement bodies (non-create composite steps)

Status: **proposed** — consumer issue: #1104 (follow-up to proposal 008,
pherolang#525)

Target: pherolang (phero-driver `ddd/bodies.rs`, `ddd/dtos.rs`; the
statement-body checker in phero-expr)

## Problem

Proposal 008 shipped composite service operations: a composite runs an
ordered list of service operations as one unit of work. A step must be a
statement-BODY operation with exactly one DTO input (E0435, E0437).
codegraph lowers composites whose steps are creates (codegraph#1104):

```
Person enrol(PersonDraft draft) => PersonRepository {
    let person = self.create(draft);
    return person;
}
```

Every other kind of step is unwritable, because a body cannot read its DTO
input. The body checker registers each DTO as a synthetic class with no
features (`dtos::body_type_ref` maps a DTO slot to a class in the `<dto>`
package; `bodies.rs` inserts those classes with empty feature lists). So a
step cannot say which existing record it acts on. On 0ecb0f8:

```
Worker activate(WorkerRef ref) throws NotFound => WorkerRepository {
    let worker = self.findById(ref.worker.id) else error NotFound("Worker", ref.worker.id);
    let saved = self.save(worker);
    return saved;
}
dto WorkerRef { Worker worker; }
```

```
E0360 invalid service body in operation 'activate': let-else 'worker':
unknown feature `worker` on class `WorkerRef`
```

A step can therefore create a record, but it cannot update one, move one
through its machine, delete one or read one. Hiring needs those: register
a Worker, then activate it; or end an Employment and start a new one in the
same unit. The record id cannot come from the URL either, because a
composite route addresses no record.

## Proposed change

1. **DTO members are typed in bodies.** A DTO-typed parameter exposes its
   members:
   - a `select` member (`role;`) has the source feature's type;
   - a reference-id member (`person = person.id`) and a class-typed
     declared member (`Worker worker;`) have the referenced class's type,
     so `.id` reads the key (they travel on the wire as that id);
   - a declared member has its declared type;
   - a `derive` member is output-only and stays unreadable (E0360, as
     today).
2. **A member is a load key.** `self.findById(input.worker.id)` (or
   `input.worker` where the member is typed as the id) type-checks against
   the synthesized `findById(key)` signature, unchanged.
3. **`self.delete(key)` in bodies.** The builtin is already synthesized
   (`Boolean delete(key)`); this proposal only asks for a conformance
   fixture, written as `let deleted = self.delete(input.employment.id);`,
   so consumers can rely on it.
4. **Composites take these bodies as steps.** No new rule: E0435 still
   requires a body, and bindings keep working by member class. A
   class-typed member binds implicitly to the earlier step that returns
   that class:

   ```
   onboard => [PersonService.enrol, WorkerService.register, WorkerService.activate]
       capability Onboard;
   ```

   Here `activate`'s `WorkerRef.worker` binds to `register`. A step may
   carry its own `transition` binding (`activate … transition Activate`):
   E0440 refuses `transition` on the composite, not on its steps.

## IR

No new IR. The checked body lowers to the same canonical `StmtBody` JSON,
whose expressions now contain member paths over the DTO parameter
(`ref.worker.id`). `DDD_MODEL_FORMAT_VERSION` does not need to move.

## Acceptance

A conformance fixture (an extension of `tests/conformance/ddd/composites.ddd`)
with one step of each kind:

- update: `Person rename(PersonRename change)`, which loads by
  `change.person.id`, assigns `name = change.name`, saves and returns;
- transition: `Worker activate(WorkerRef ref) transition Activate`, which
  loads, saves and returns;
- delete: `Employment end(EmploymentRef ref)`, which loads, deletes and
  returns the loaded record;
- read: `Person lookup(PersonRef ref)`, which loads and returns;
- a composite over a create, a transition and an update with an implicit
  binding: `[WorkerService.register, WorkerService.activate, PersonService.rename]`;
- refusals:
  - reading a `derive` member;
  - an unknown member (the E0360 message names the DTO and the member).

## Consumer impact (codegraph)

codegraph lowers an input-addressed body through its existing #662
statement-body plane:

- The load runs on the request's unit of work under its RLS session, where
  today the route loads the record by its path id. A missing row answers the
  declared 404.
- Such an operation gets a collection-level action route whose body is the
  DTO.
- Inside a composite, the steps run in order on one unit: a failure in any
  step rolls every earlier step back. The composite answers 201 when a step
  creates, else 200.
