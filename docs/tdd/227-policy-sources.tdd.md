# TDD — actor policy sources + role mapping (epic #227: #235–#239)

Status: **LANDED** on `claude/confident-ritchie-wegysl`.
Issue triage: #235 is landed (path-based core already shipped with #874) and
closed. #236, #237 and #238 are implemented. #239 is implemented in narrowed
form. #240 is closed as superseded by #590 service ops. #670 is closed as a
duplicate of #857 slice 3.

## 0. The gaps (master `0702b03`)

- A `.actor` policy reached the graph only through `.ifml` imports or an owned
  case's imports. There was no `--actor-files` flag, and inline `actors` blocks
  in `.mox` were ignored, although upstream ships `phero_ir::Package::actors` (the
  same `ActorsDef` block type as `.actor`). Gates shimmed a fake `.ifml` to get a
  policy in.
- **Duplicate nodes.** The same `.actor` reached by two sources inserted a
  second `:Actor`/`:Capability` node set on Grafeo:
  - `create_registered_node` always inserts;
  - `get_actors` has no DISTINCT;
  - the mock keys by name, so mock tests could not see it.
- **Stale cache.** `.ifml` `.actor` imports were not graph-cache inputs, so
  editing one could serve a stale policy from a warm `.graph-cache/`.
- **#239.** `permission_middleware.tera::role_allows` hard-coded
  owner/manager/member/employee. The DB `role_enforced_*` RLS already read
  `[rbac] roles_hierarchy` + `permissions.min_roles`. So:
  - a custom role (`hr_admin`) was allowed by the DB and denied over HTTP;
  - a relaxed `min_roles` was overridden by the middleware.
- The role→actor guess (`owner` → first actor, `member` → last) was copied in
  4 places: service-op `PolicySurface`, case authz, Cedar, and IFML hydration.
  An actor like `Finance` was reachable by no JWT role.

## 1. Decisions

- **Overlap rule (#238, reframed).** The epic asked for "any overlap = error".
  That conflicts with #874's deliberate union of the same file reached through
  `.ifml` and case imports. The rule landed is:
  - the SAME declaration collapses: the same file through two sources, or an
    identical redeclaration;
  - a DIVERGENT one is a hard `Error::PolicyConflict` naming both declaring
    sources. Divergent means an actor `kind`/`extends`, a capability class, or
    the permit/forbid SET of a grant key (actor, capability, `when`, session
    kind).
  - Identity ignores `block`; `kind: None` ≡ `human` (the `policy_rls` reading).
- **Provenance on the graph.** `ActorNode.source` / `CapabilityNode.source`
  (serde-defaulted; Grafeo nullable `source` prop) let the check name the
  FIRST file across passes without threading a collector through every pass.
  - **`GRAPH_FORMAT_VERSION` is not bumped.** The field is diagnostic-only and
    no generator reads it.
  - A warm cache never re-ingests, so it never runs the check.
  - A cold ingest always writes the field.
- **One writer.** Every source converges on
  `ifml_actor_import::ingest_actor_policy_merged`, which now runs
  `policy_sources::trim_against_graph` first. Grafeo `insert_actor_policy`
  also skips an already-registered actor/capability (defense in depth).
- **Explicit inputs are hard errors.** A missing or uncompilable
  `--actor-files` input is `Error::ActorModel` (the `--mox-files` contract).
  This is stricter than the issue's warn. Policy IMPORTS keep
  warn-and-continue.
- **#239 narrowed.** The `<Verb><Class>` CRUD convention is dropped: CRUD
  authority is `permissions.min_roles`, already the DB plane's source. Instead:
  - `[rbac.role_actors]` (domains.toml) maps org roles to actors through ONE
    resolver, `codegraph_generate::authz`.
  - `PolicySurface`, case authz and Cedar iterate the BaseJump four (in their
    historical render order, so output is byte-identical) plus every extra
    hierarchy role.
  - The HTTP guard ranks by the emitted `ROLES_HIERARCHY` with per-resource
    `RESOURCE_MINIMA` overrides. The router templates are untouched.
  - `PermissionConfig::role_minima()` is the one minima derivation the DDL
    context and the guard both read.

## 2. Gates

- `cargo test -p codegraph --test policy_sources_tests` (7):
  - `--actor-files` → `020000_policy_rls.sql` with no `.ifml`;
  - inline `.mox` actors → the same;
  - a missing file is a hard error;
  - divergent redeclaration errors naming both files, in a batch and across passes;
  - an identical one collapses;
  - the same file via flag + `.ifml` import lands one node set on **Grafeo**;
  - both policy kinds are cache inputs;
  - doctor parity.
- `cargo test -p codegraph --test rbac_permission_guard_tests` (4):
  - the guard reads the custom hierarchy/minima, and the RLS minima agree;
  - **the #551 compile pin:** the generated `permission.rs` compiles in a
    scratch crate and RUNS its tests plus custom-role assertions. Teeth:
    inverting the rank comparison fails 3 tests;
  - the default config keeps the BaseJump matrix tests;
  - `rbac_role_actors` validation names an undeclared actor.
- In-crate: `authz::tests` (resolver KATs) and
  `ddd::service_ops::tests::role_actors_map_custom_roles_onto_policy_actors`.
- **Canaries:**
  - re-blessed `ux_rules_pre_feature_tree.sha256` and `forms_pre_feature_tree.sha256`;
  - re-blessed the `policy_rls_tests` full-output hash snapshot;
  - the per-file snapshot shows exactly ONE file moved: `src/middleware/permission.rs`.

## 3. Recorded, not fixed here

- **`member` → `employee`.** The DB `role_rank` normalizes `member` →
  `employee` (`rbac_roles.tera`), so in the DB a `member` minimum equals
  `employee`. The HTTP guard keeps today's exact matrix (no normalization), so
  with defaults the guard is the stricter plane, as before. Unifying them
  changes RLS behaviour and is its own decision.
- **Workers permission middleware** (`worker_middleware.tera::permission`) still
  accepts everything (pre-existing TODO); the config-driven guard is
  monolith-only.
- **Gate shims.** `service_ops_hurl_gate` / `service_ops_compile_gate` still feed
  their policy through a minimal `.ifml` shim. Switching them to
  `--actor-files` is a mechanical follow-up on the ignored live lanes.
- **IFML hydration.** It maps only BaseJump `owner`/`member` account roles. A
  custom role reaches the handler arms and the case gate, not the client-side
  `__USER_ROLES__` seeding.
