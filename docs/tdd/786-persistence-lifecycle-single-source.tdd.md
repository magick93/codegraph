# ADR/TDD — persistence lifecycle facts have ONE source (issue #786)

Status: **DECIDED (Option B) and LANDED** on `claude/confident-ritchie-wegysl-786`.

## 0. The question

Soft-delete / audit / tenant facts had two co-existing sources:

- **The `PolicyNode` plane** (`SoftDelete`, `TenantIsolation`, `Audit`,
  `RowSecurity`, `Retention`). Its only production producer,
  `ingest/policy_ingest.rs`, was never compiled and was deleted in #415. Its
  `EntityConfig.policies` input no longer existed. So `get_policies_for_schema`
  returned `[]` in every production run.
- **The DDL/config auditable decision.** This is what actually ran — but it was
  re-derived per plane, with drift.

## 1. Consumer map (before #786)

**D** = the domain's `auditable` (default true). **AO** = append-only
(explicit flag, or no `update`/`delete` op). **design** = the `.ddd`
`flags.auditable`.

| Consumer | Fact read from policies | Production (no policies) | Drift |
|---|---|---|---|
| `db/ddl/query/context.rs` | — | D && !AO | ignored the design flag |
| `db/entity.rs` (SeaORM model) | Audit, SoftDelete, TenantIsolation | tenant col always; audit band when D && !AO; `has_soft_delete=false` (scopes never emitted) | ignored design |
| `persistence.rs` (cornucopia IR) | all five kinds | `PersistencePolicies` all empty, no reader; audit band when D | ignored AO and design |
| `ddd/repository_emitter/emitter.rs` | Audit, SoftDelete | (design or D) && !AO; `soft_delete_*`/`track_*` fields dead | — |
| `ddd/repository.rs` | Audit, SoftDelete visibility | (design or D) && !AO; `soft_delete_visibility` unread | — |
| `ddd/query.rs` | Audit | (design or D) && !AO | — |
| `api/handler/mod.rs::resolve_is_auditable` | Audit | (design or D) && !AO | — |
| `api/workflow_action.rs` | Audit | D | ignored design AND AO |
| `ux/sort.rs` | SoftDelete marker | `deleted_at` when D | ignored AO and design |
| `media/plan.rs` (#699) | — | D && !AO | ignored design |
| `include_soft_delete_marker` / cornucopia SQL (#784/#788) | — | `tree.is_auditable` | — |
| Tenancy (`is_global_entity` ×3) | TenantIsolation (entity/persistence column name only) | always tenant-scoped | three stub copies |

## 2. Decision: Option B

The DDL/config decision is the only source. The policy plane is retired.

| Criterion | B |
|---|---|
| Reachability | every fact has a production producer (config + design) |
| One truth per fact | one resolver; every plane reads it |
| No silent divergence | the design flag now reaches the DDL too |
| Semantics match | `deleted_at` exists ⇔ reads filter ⇔ handlers pass `include_deleted` |
| Migration cost | one slice; no canaried tree carries a design auditable flag or a policy |
| Upstream fit | lifecycle in `.ddd` is pherolang#371 (option D) — still open upstream; when it lands it becomes an input of the SAME resolver |

Rejected:
- **A (revive the policy plane).** It needs a producer that does not exist and
  a config surface that was dropped. Synthesizing defaults would just move the
  divergence.
- **C (hybrid with overrides).** It keeps two inputs and a precedence table.
  Nothing today needs the overrides (visibility, cascade and retention were
  never reachable).

## 3. What landed

- `codegraph-generate/src/lifecycle.rs::EntityLifecycle`:
  - `decide(explicit_append_only, operations, design_auditable, domain_auditable)`
    is the pure rule; `resolve(db, config, domain, title)` is the
    graph-backed form;
  - `append_only` = explicit flag || no `update`/`delete` op (design ops
    included);
  - `auditable` = (design flag, else domain `auditable`, default ON) && !append_only;
  - `soft_delete_marker()` = `deleted_at` ⇔ auditable;
  - `is_global_entity` = ONE stub, replacing three.
- **Every consumer above reads it.** The DDL, `entity.rs`, `persistence.rs`,
  `workflow_action`, `ux/sort`, `media/plan` and the handler use `resolve`; the
  repository emitter, the repository trait and the query plane call `decide`
  over their own design-overridden operation set.
- **Retired:**
  - `GraphIngestor::ingest_policy[ies]`, `GraphQuerier::get_policies_for_schema`
    and `list_all_policies`, with the Grafeo, Mock and CachingQuerier impls;
  - the `:Policy` node type, `IngestStats.policy_count`, and the `PolicyNode` /
    `PolicyKind` / `*Policy` types;
  - `PersistencePolicies` and the effect types;
  - the dead `EntityTree.{soft_delete_visibility, soft_delete_column,
    soft_delete_cascade, track_updated_user, track_deleted_user}` and
    `RepositoryContext.soft_delete_visibility`;
  - the policy-driven `active()`/`including_deleted()` scopes on ENTITY
    models (never emitted: no policy existed). Composition child-table
    models keep theirs byte-identically — they always carry `deleted_at`.
  - `DeletionPropagation` moved to `types/relationship.rs` (the live
    `RelationshipNode` uses it).
- **`GRAPH_FORMAT_VERSION` is not bumped.** No production graph ever held a
  `:Policy` node, so a warm cache carries nothing the new binary misreads.

## 4. Behaviour changes (intended)

- **A `.ddd` design's `auditable` flag now reaches the DDL, the entity model
  and the media gate.** Before, a design with `auditable` over a domain with
  `auditable = false` produced a repository filtering `deleted_at` on a table
  without the column (a runtime 500). The opposite case (`!auditable` over an
  auditable domain) left an unused audit band.
- **Append-only entities.** `workflow_action` stops passing `include_deleted`,
  `ux/sort` stops naming `deleted_at`, and the cornucopia persistence IR stops
  listing `updated_at`/the audit band — the table has none of them.

## 5. Gates

- `cargo test -p codegraph-generate --lib -- lifecycle`: the KATs for the
  domain default, the opt-out, append-only both ways, and the design flag
  winning both ways.
- `cargo test -p codegraph --test lifecycle_agreement_tests`: one fixture,
  every plane agrees per combination.
- The standing canaries hold. The soft-delete suites hold:
  `cornucopia_crud_soft_delete_tests`, `include_soft_delete`, and
  `repository_compile_tests`.
