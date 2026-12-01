# TDD — API-key kinds + the RLS session-kind plane (issue #857, #635 slices 2–3)

Status: **LANDED** on `claude/confident-ritchie-wegysl-857`. #670 (session-kind
grants in `policy_rls`) was closed as a duplicate: it is slice 3 below.

## 0. The gap

#856 (slice 1) shipped `api_key_mode = "bypass" | "agent"`, `unmodified_grants`
and `session_kind_planes = ["handler"]`. Three things were left over:

- **Reserved values.** `delegated`, `per_key` and the `rls` plane parsed to a
  named "not yet supported" error.
- **No creator on keys.** `public.create_api_key` stamped `created_by` with the
  nil UUID. No key knew its creator, so a key could not act as a user. It also
  meant #877's per-principal separation of duties (`case_api_key_owner`) saw
  every key as its own principal.
- **`policy_rls` ignored grant session kinds.** A capability granted
  `permit human X` to one actor and `permit agent X` to another OR-joined into
  ONE policy, so each kind's grant leaked to the other kind.

## 1. Decisions (from the #635 brief + the #227 triage)

### `delegated`: a key acts as the user who minted it

- The session carries the creator's **current** org role, re-resolved on every
  request.
- `user_id` is the creator, and the session kind is `human`.
- A key with no creator, or whose creator is no longer a member, is **401**.
  It is never downgraded to an anonymous or agent session.
- The handler renders no bypass and no agent arm: keys hit the creator role's
  arm.
- The DB role gate ranks them by `app.role`, which is the creator's role.

### `per_key`: the kind is stamped at mint time

- `create_api_key_with_kind(…, 'agent' | 'human')`.
- `agent` keys are agent principals, exactly like `api_key_mode = "agent"`.
- `human` keys are delegated.
- The 4-argument `create_api_key` mints `agent` under `per_key` and `human`
  under `delegated`.

### One new migration, emitted only for those two modes

`0004_api_key_kinds.sql` (`db/api_key_kinds_migration.tera`):

- `0002_api_key_management.sql` is an applied file, and the boot runner
  refuses a changed checksum (#756), so it is never edited.
- The migration adds `api_keys_private.api_keys.session_kind` (a CHECK
  constraint: `agent` | `human`, default `agent`).
- It stamps `created_by` from `request.jwt.claim.sub`, else the bundle's
  `app.user_id`.
- It adds `verify_api_key_context(p_key)`: the verification, the kind, the
  creator and the creator's role, in ONE round trip
  (`get_current_user_role`, the JWT path's own lookup).
- Every statement is idempotent, and its grants are guarded on the role
  existing (`authenticated` exists only on Supabase). The first live run
  caught an unguarded `GRANT … TO authenticated` failing on plain Postgres.

### The session kind rides the bundle in every non-bypass mode

- `app.session_kind` is still derived from the session's role literal: an
  agent key carries `role = "api_key"`, and every other session (JWT or
  delegated key) is `human`.
- No signature changes. `bypass` without the `rls` plane is byte-identical.

### The `rls` plane: one policy per (capability, kind)

`session_kind_planes = ["handler", "rls"]`, which requires
`rls_from_policy = true`.

- A kind-scoped permit gets `policy_{cap}_{kind}`, with
  `… AND current_setting('app.session_kind', true) = '<kind>'`.
- An unset kind (a non-HTTP session) matches no kind-scoped policy. It fails
  closed.
- Kind-less grants render exactly as before.
- Forbids stay kind-blind (the #635 fail-closed rule).

### Warnings (run path, `api_key_authz`)

- Delegated modes say that keys minted with no user answer 401. That covers
  the generated hurl contracts and the IFML persona specs.
- The `rls` plane warns per `never_both` pair whose capabilities share a
  session kind. RLS scopes by kind, not principal, so only the handler
  enforces SoD there.

## 2. Gates

- **Profile KATs** (`profile::api_key_authz`): the values are accepted;
  `rls` requires `rls_from_policy`.
- **`service_ops_tests::api_key_mode_matrix`**: gains the `delegated` and
  `per_key` rows. It asserts:
  - the bypass appears only in bypass mode;
  - the agent arm exists only in agent / per_key;
  - the hurl 403 set;
  - `app.session_kind` is set outside bypass;
  - the role gate;
  - `0004_api_key_kinds.sql` exists exactly for the delegated modes;
  - the warnings.
- **`policy_rls_snapshot_tests::rls_plane_emits_one_policy_per_capability_and_kind`**:
  one policy per kind with its predicate, and the plane-off twin.
- **`init_tests::doctor_resolves_api_key_modes_and_refuses_unknown_ones`**:
  all four modes resolve; an unknown one is a hard failure.
- **Migration fixture KAT** (`scaffold::generator::tests::api_key_kinds_migration_mints_per_mode_and_matches_the_live_fixture`):
  `delegated` mints `human`, `per_key` mints `agent`; the delegated render
  is held byte-equal to `codegraph-ops/tests/fixtures/api_key_kinds_delegated.sql`
  (re-bless `API_KEY_KINDS_BLESS=1`).
- **Live DB leg** (`authz_contract -- --ignored ::
  api_key_kinds_stamp_the_creator_in_db`): the fixture applies twice; the
  minter stamps the user from `app.user_id`; a user-less key records no
  creator; an explicit kind is honoured and an unknown one refused;
  `verify_api_key_context`, called as `app_user`, returns the kind, the
  creator and the creator's org role.
- **Compile pins**:
  - `service_ops_compile_gate::generated_app_compiles_in_every_api_key_mode`
    gains `delegated` and `per_key` rows, asserting the middleware verifies
    through `verify_api_key_context`;
  - `worker_wasm_compile_tests::generated_worker_in_api_key_per_key_mode_checks`
    checks the worker natively and for wasm32.
- The standing canaries hold with no re-bless. No canaried profile selects a
  new mode.

## 3. Recorded, not done here

- **Ops and test key provisioning.**
  - **Gap:** under `delegated`, the ops harness and the IFML `auth.setup` mint
    keys with no user, so those suites 401. The run path WARNs about this.
  - **Fix:** they need per-persona users minted through GoTrue.
- **Live HTTP legs.**
  - **Missing:** a JWT human leg and a delegated-key leg in
    `service_ops_hurl_gate`, and a live RLS kind-predicate leg.
  - **Why:** the HTTP legs need the Supabase stack (GoTrue users).
  - **Today:** the migration is live-gated at the DB tier, the middleware
    compiles in every mode, and the RLS predicate is snapshot-pinned.
- **Other follow-ups.**
  - Session kinds on `forbid` and delegation grants (sign-off).
  - A non-bypass `init` default (the next emitted-contract major).
- These are tracked in the follow-up issue filed with the PR.
