# Issue #1097 — configurable identity and tenancy providers

Decision record: [ADR 0002](../adr/0002-pluggable-identity-and-tenancy.md).
This file holds the contracts, the coupling inventory each slice removes, and
the slices with their gates. Status: S0–S3 landed (see "Landed" below); S4–S8 open.

## Coupling inventory (master, 2026-12-18)

| Seam | Where | Today |
|---|---|---|
| Token verification | `scaffold/middleware.tera` `verify_jwt`, `scaffold/worker_middleware.tera`, gateway (`gateway.tera`, `gateway_main.tera`, `gateway_app_state.tera`) | HS256 `SUPABASE_JWT_SECRET`; ES256 EC keys from `{SUPABASE_URL}/auth/v1/.well-known/jwks.json` (monolith: no cache; worker: 5 min cache); `aud = authenticated`; no issuer check; RS256 rejected; `sub` must be a UUID |
| Cases Workflows worker | `cases/workflows/auth.tera`, `cases/workflows/jwt.tera` | HS256 only, no `aud` check; reads `basejump.account_user` directly; mints GoTrue-shaped HS256 sessions for automated tasks |
| user → org → role | `db/api_key_migration.tera` (0002), `db/active_org_migration.tera` (0016), `db/api_key_kinds_migration.tera` (0012) | `resolve_user_org`, `get_current_user_role`, `resolve_jwt_context(_for_org)`, `list_user_memberships`, `verify_api_key_context`; all read `basejump.accounts` / `basejump.account_user` |
| Roles | `db/rbac_roles.tera`, `src/authz.rs` | `ALTER TYPE basejump.account_role ADD VALUE` per hierarchy role; `member → employee` normalization; `BASEJUMP_ROLES`; owner-first / member-last actor convention (`basejump_role_actors` callers in `ddd/service_ops`, `cases/authz.rs`, `lifecycle_ops.rs`, `db/capability_write_rls.rs`) |
| BaseJump install + grants | `src/db/basejump_setup.rs` (0001), `db/platform_grants.tera`, `db/seed.tera` | needs the `auth` schema; grants on `basejump.*`; seeds `auth.users` |
| Key minting user | `db/api_key_kinds_migration.tera` `minting_user()`; `api/auth_routes.tera`, `scaffold/gateway_auth_routes.tera` | reads / sets `request.jwt.claim.sub` |
| UI | `ui/scaffold/{supabase_client,hooks_server,auth_callback,login_page,signup_page,app_layout,app_guard_layout,api_client}.tera`, `ifml/route_generator/hydration.rs`, `project/packages/ui/*` | `@supabase/ssr` session cookie; BaseJump RPCs `get_accounts`, `get_account_members`, `create_invitation`; PostgREST `create_api_key`; hydration sees only `owner`/`member` |
| Harness | `codegraph-ops` `supabase.rs`, `suites/e2e.rs`; `ui/scaffold/global_setup.tera`; `tests/test_framework/postgres.rs`; stand-ins in `case_mvp_compose_gate.rs`, `db_integration.rs`, `authz_contract.rs` | GoTrue admin API personas; Supabase image required; hand-built `auth.users` / BaseJump stand-ins on plain Postgres |
| Media (Supabase provider only) | `src/media/migration.rs` | storage policies read `auth.jwt() -> 'app_metadata'`; out of scope (a media-provider concern) |

Already neutral, and the contract every slice preserves: `AuthInfo`, the
`app.*` session bundle (`uow.tera`, `_session_context.tera`, media/webhook/
integration sessions), `get_current_org_id()`, generated RLS,
`role_at_least`/`role_rank`, `X-Organization-Id` + `active_org` cookie,
`$lib/server/api`.

## Configuration

```toml
# profiles.toml
[profiles.default.features]
identity_provider = "supabase"   # "supabase" (default) | "oidc"
tenancy_provider  = "basejump"   # "basejump" (default) | "directory" | "claims"
```

```toml
# domains.toml (only read when identity_provider = "oidc" or tenancy_provider = "claims")
[identity]
preset    = "zitadel"            # optional; fills the defaults below
issuer    = "https://auth.example.com"          # env OIDC_ISSUER overrides; no path for Zitadel
audience  = ["<project id>"]                    # env OIDC_AUDIENCE overrides; the project id is in every token's aud
jwks_url  = "https://auth.example.com/oauth/v2/keys"  # default: discovery jwks_uri
algorithms = ["RS256"]
jwks_ttl_secs = 300

[identity.claims]                # tenancy_provider = "claims" only
roles = "urn:zitadel:iam:org:project:{project}:roles"  # {role: {org_id: org_domain}}
```

Parsing follows `profile/api_key_authz.rs`: closed enums on `BuildPlan` →
`CodegenConfig` (templates read `project.identity_provider` /
`project.tenancy_provider`). Refusals (hard `Error::Config`, before any tree):
unknown value; `oidc × basejump`; `claims` without `oidc`; `oidc` without an
issuer (config or documented env); `[identity.claims]` without `claims`.
Doctor prints `INFO identity — <provider> / tenancy — <provider>` and the
same refusals.

The preset values above were confirmed against Zitadel v4.22.1 in S0 (below).

## Contracts

### Verifier output (Rust, monolith + worker)

```rust
struct VerifiedToken { issuer: String, subject: String, claims: serde_json::Value }
```

Checks: signature (HS256 secret | JWKS key by `kid`, RSA or EC), `exp`, `nbf`,
`iss` equals the configured issuer (supabase preset: `{SUPABASE_URL}/auth/v1`),
`aud` intersects the configured audience. JWKS cached per isolate/process with
the TTL, refetched once on an unknown `kid`. Opaque (non-JWT) bearer tokens are
refused with a named 401 (`oidc` requires JWT access tokens; introspection is a
recorded follow-up).

### Resolver (SQL, one round trip)

```sql
platform.resolve_session(p_issuer text, p_subject text,
                         p_requested_org uuid, p_claims jsonb) RETURNS jsonb
-- {"user_id": uuid, "organization_id": uuid, "role": text}
-- | {"forbidden": true}      -- requested org named but not a member → 403
-- | {"unknown": true}        -- no tenancy for this user → 401 (directory, claims)

platform.list_memberships(p_user uuid) RETURNS jsonb   -- [{organization_id, name, role}]
```

`SECURITY DEFINER`, `search_path` pinned, EXECUTE revoked from PUBLIC and the
Supabase roles, granted to `app_user` (the #1092 pattern).
`resolve_jwt_context_for_org` and `list_user_memberships` stay as thin aliases
for the basejump provider so applied databases and hand-written callers keep
working.

### Identity tables (new migration `0017_identity.sql`)

```sql
platform.app_user      (id uuid PK, created_at)
platform.user_identity (issuer text, subject text, user_id uuid → app_user,
                        PRIMARY KEY (issuer, subject))
platform.tenant        (id uuid PK, provider text, external_ref text,
                        name text, UNIQUE (provider, external_ref))
```

`supabase`: identity rows backfilled from `auth.users` with `user_id = auth.users.id`
(and a trigger for new users), so every existing UUID is preserved. `oidc`:
`resolve_session` inserts the identity and app user on first sight
(`ON CONFLICT DO NOTHING`, then read). basejump tenants are not copied; the
basejump provider keeps using `basejump.accounts.id` as the organization id.

### Tenancy providers

| | membership source | role freshness | org id | needs |
|---|---|---|---|---|
| `basejump` | `basejump.account_user` | live | `basejump.accounts.id` | Supabase image (`auth` schema) |
| `directory` | `platform.tenant_membership (tenant, user, role, created_at)` | live | `platform.tenant.id` | plain Postgres |
| `claims` | token claims, mirrored into `tenant_membership` | until token refresh | `platform.tenant.id` via `external_ref` | `oidc` |

`directory` and `claims` replace the `basejump.account_role` enum with
`platform.role (name PK, rank int)` seeded from `[rbac] roles_hierarchy`;
`role_rank` reads it (no `member → employee` normalization). `claims` picks
the organization from `X-Organization-Id` (matched on `platform.tenant.id`),
else the oldest membership the token lists (the #1092 default rule, applied to the
claim's org keys); a role absent from the token for that org is
`{"forbidden": true}`. The Zitadel `urn:zitadel:iam:org:id:{id}` scope cannot
select the tenant: it means the org that owns the user (S0 finding 4).

Generated routes for `directory`: `GET/POST /api/{v}/tenants/{id}/members`,
`DELETE …/members/{user}`, `POST …/invitations`, admin-floor gated like the
#993 API-key routes, with hurl legs. `claims` emits read-only membership
routes (the identity provider owns grants).

### Roles

`authz::BASEJUMP_ROLES` and the owner/member convention become
`TenancyProvider::default_hierarchy()` / `convention_role_actors` for
`basejump` only. `directory`/`claims` require `[rbac] roles_hierarchy` and, when
a policy exists, `[rbac.role_actors]` (no name convention — a hard config error
naming unmapped roles instead).

## Slices

Each slice is its own issue; every one keeps `supabase × basejump` output byte
identical (handler matrix, ux/forms canaries, `policy_rls` snapshot, review
fixture drift pin).

| Slice | Scope | Gates |
|---|---|---|
| **S0** Zitadel spike — **done** | Zitadel in docker; token alg, `iss`/`aud`, `sub` format, org ids, role claim shape per scope, JWT vs opaque access tokens, refresh behaviour, machine users. Findings below. | `scripts/zitadel-spike/` (reproducible) |
| **S1** Config — **done** | enums + `[identity]` parsing, matrix refusals, doctor line | profile KATs; `init_tests` doctor pin |
| **S2** Verifier — **done** | `VerifiedToken`; issuer/aud/alg allow-list; RSA+EC JWKS; TTL cache in the monolith; cases worker aud check | in-crate KATs over a local RSA/EC key and JWKS stub; `worker_wasm_compile_tests`; `case_workflows_tests` typecheck |
| **S3** Identity + resolver — **done** (with a minimal `directory`) | `0017_identity.sql`; `resolve_session` / `list_memberships`; basejump implementation wrapping today's functions; middleware/worker/gateway call the contract; `minting_user()` reads `app.user_id` | `authz_contract -- --ignored` (live: same answers as `resolve_jwt_context_for_org` for every #1092 case); `auth_api_routes_tests` |
| **S4** Role decoupling | `platform.role`; enum extension only for basejump; `authz.rs` provider defaults; hydration via `/auth/whoami` | `authz::tests`; `rbac_permission_guard_tests`; IFML hydration pins |
| **S5** `directory` | tenancy migration, membership/invitation routes, hurl contract | node-free emission pins; live leg on plain Postgres |
| **S6** `claims` | claim extraction (preset paths), tenant mirroring, staleness doc | resolver KATs over recorded S0 tokens; live leg with minted tokens |
| **S7** UI adapter | OIDC login (auth code + PKCE in `hooks.server.ts`), retire PostgREST RPCs in layouts and `packages/ui` | `entity_codegen_gate`; `ifml_codegen_gate` |
| **S8** Harness + bench | persona provider trait (GoTrue / Zitadel / minted-token); per-combination live gates; `testkit bench auth` (latency + round trips per request); Zitadel in the nightly lane only | `codegraph-ops` unit tests; nightly gate |

## Landed: S1–S3 (2026-12-18)

S3 was pulled into the same batch, with a minimal `directory` (tables and
resolver, no admin routes), so an OIDC token works end to end.

- **What differs from the plan above.**
  - Migration numbers: `0017_identity.sql` is emitted in every tree;
    `0018_tenancy_directory.sql` only for `directory`. The `0018` functions
    replace the BaseJump bodies `0017` installs, so a tree that switches
    tenancy later just appends `0018`.
  - The resolver contract has three functions: `platform.resolve_session`
    (the middleware), `platform.resolve_membership(user, org)` (also the
    case launcher re-verify, which holds an app UUID, not a token) and
    `platform.list_memberships()`.
  - The verifier settings are a per-process `OnceLock` (`identity_settings()`
    from the process env; Workers call `init_identity_settings` with their
    bindings), not an `AppState` field. This avoided touching six
    `AppState` constructors.
  - No `[identity.claims]` yet (it belongs to S6).
- **Found while building it.**
  - jsonwebtoken validates `aud`/`iss` only when the token carries them, so
    the pre-#1097 middleware accepted an HS256 token with no audience. The
    verifier now requires `exp`, `sub`, `aud` (and `iss` when configured).
    Caught by the verifier KAT.
  - `DecodingKey::from_secret` returns a `Result` in jsonwebtoken 12; caught
    by the same KAT's compile step.
- **Recorded refusals (lift in later slices).**
  - `claims` (S6).
  - `delegated`/`per_key` API keys with a non-BaseJump tenancy (S5).
  - `oidc` with `case_workflows_preview`: the TS cases worker verifies HS256
    only.
- **Gates.**
  - `jwt_verify_tests`: 7 KATs over a rendered verifier, including RS256
    `kid` rotation.
  - `authz_contract -- --ignored identity_resolution_in_db`.
  - `oidc_directory_live_gate -- --ignored` (CI `live-a`,
    `just ops-oidc-directory`).
  - Fixture drift pins `IDENTITY_BLESS=1`.
  - Compile: `grafeo_generated_code_compiles`, `worker_wasm_compile_tests`
    and `workers_gateway_compile_tests`.

## S0 findings (Zitadel v4.22.1, 2026-12-18)

Reproduce: `scripts/zitadel-spike/up.sh <dir>` (Zitadel + Postgres 16 in
docker), then `python3 scripts/zitadel-spike/probe.py <dir>/admin.pat
findings.json`. The probe builds orgs `acme`, `globex` (a project grant from
acme) and `initech` (no grant), project `codegraph` (roles owner / manager /
member, role assertion on), user `alice` (owner in acme, member in globex), and
logs alice in through the OIDC code flow with PKCE using the v2 session and
auth-request APIs, so no browser is needed. Every finding below was observed on
two fresh instances.

1. **Signing.** Access and ID tokens are RS256 (`typ: JWT`, a `kid`). The JWKS
   at `/oauth/v2/keys` held two RSA keys, so the verifier must select by `kid`.
   Discovery also advertises EdDSA, ES*, RS384/512 for ID tokens. Today's
   verifier rejects RS256 and decodes only EC keys, so S2 needs RSA from
   `n`/`e` (`DecodingKey::from_rsa_components`).
2. **Issuer.** `iss` is the external origin with no path
   (`http://localhost:8080`). GoTrue's is `{SUPABASE_URL}/auth/v1`.
3. **Audience.** A user token's `aud` lists every client id in the project plus
   the project id; a machine token's `aud` is the project id. Configure the
   audience as the project id. `aud = authenticated` never appears.
4. **Subjects and orgs are not UUIDs.** `sub`, org ids and project ids are
   18-digit numeric strings (`404445741314998275`). Today's
   `verify_jwt` refuses the token ("JWT sub is not a valid UUID"). This confirms
   the identity mapping (D4) is required, not optional.
5. **Roles for every org arrive in one claim, without a role scope.** With the
   project's role assertion and the app's access-token role assertion on, the
   access token carries
   `urn:zitadel:iam:org:project:roles` and
   `urn:zitadel:iam:org:project:{projectId}:roles`, both shaped
   `{role: {orgId: orgDomain}}`, and listing every org the user holds a grant
   in (`owner` in acme, `member` in globex). The ADR's "only for the scopes
   requested" was too strong: scopes matter for machine users (finding 9), not
   for user tokens with assertion on. `claims` mode can therefore list
   memberships and select the active org from one token.
6. **Cross-org membership works.** A user owned by acme can hold a role in
   globex through a project grant to globex plus a user grant created in
   globex. This is Zitadel's equivalent of a BaseJump team membership.
7. **The org scope does not select a tenant.**
   `urn:zitadel:iam:org:id:{id}` is accepted only for the org that owns the
   user. For globex, where alice holds a granted role, and for an unrelated org,
   the login is refused with "User is no member of the required organization".
   Tenant selection stays the app's job (`X-Organization-Id` checked against the
   roles claim). The `urn:zitadel:iam:user:resourceowner` scope adds
   `urn:zitadel:iam:user:resourceowner:{id,name,primary_domain}`: the owning
   org, not the active tenant.
8. **Opaque tokens need introspection.** An app configured for `Bearer` access
   tokens gets a 5-segment JWE, not a JWT. The same holds for personal access
   tokens (`alg: A256GCMKW`). Neither can be verified locally.
   `/oauth/v2/introspect` requires client authentication (an API app with
   basic auth was used) and returns the same role claims plus `active`. `oidc`
   therefore requires JWT access tokens. Introspection stays a recorded
   follow-up and would cost a network call per request unless cached.
9. **Machine users.** A `client_credentials` token for a machine user
   configured with JWT access tokens is RS256 with `aud = [projectId]` and
   `client_id` = the username. Roles appear only with the scope
   `urn:zitadel:iam:org:projects:roles`, and then only in the project-specific
   claim. With `urn:zitadel:iam:org:project:roles` no roles appear. The preset
   therefore reads the project-specific claim, which is present for users and
   machines alike. Machine principals stay out of scope (D8: `sk_` keys).
10. **Freshness.** The default access-token lifetime is 43200 s (12 h).
    - After a grant was removed, the unexpired JWT still carried the role, and
      it verifies locally until `exp`.
    - A refresh (`offline_access`) returned the reduced roles.
    - Introspection reported the old token inactive after the refresh.
    - Introspection also reported inactive after the user was deactivated.

    `claims` mode can therefore act on a revoked role for up to the access-token
    lifetime. Shorten that lifetime, or use `directory`, where roles are read
    live.
11. **Eventual consistency.** Roles granted immediately before a token request
    were sometimes missing. The probe waits 3 s after each grant. The harness
    (S8) must poll for the grant before minting tokens, not sleep.
12. **Login without a browser.** `/oauth/v2/authorize` sent with an
    `x-zitadel-login-client` header returns a v2 `authRequest` id. A
    `POST /v2/sessions` with a password check, followed by
    `POST /v2/oidc/auth_requests/{id}`, returns the callback URL with the code.
    The calling account needs the `IAM_LOGIN_CLIENT` instance role. This is the
    S8 persona path for Zitadel.

Consequences for the slices:
- **S2**: RSA keys, `kid` selection, issuer without path, project-id audience,
  and refusing non-JWT bearers with a named 401.
- **S6**: the preset reads the project-specific roles claim and selects the
  org from its keys.
- **S8**: personas through finding 12, and polling for grant visibility.

## Benchmark protocol (S8)

Same generated model, same hurl corpus, same Postgres; vary only the two
switches. Record per combination: p50/p95 authenticated-request latency,
database round trips per request (pg_stat_statements delta), JWKS fetches,
cold-start cost on Workers, and role-change propagation time (live vs token
refresh). `supabase × directory` against `oidc × directory` isolates the
identity provider; `oidc × directory` against `oidc × claims` isolates the
tenancy source.

## Open questions

* ~~Zitadel organizations as tenants vs one org with projects granted per
  customer~~ — decided by S0: tenants are Zitadel organizations that hold a
  project grant of the app's project; a user's memberships are their user
  grants across those orgs (findings 5–7).
* Whether invitations under `directory` should send email (needs a mail
  plane) or only return a link.
* Token introspection for opaque tokens (and its cache) if a consumer cannot
  issue JWT access tokens.
