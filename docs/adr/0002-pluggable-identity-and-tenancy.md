# ADR 0002: Identity and tenancy are configurable providers behind one session contract

* Status: proposed
* Date: 2026-12-18
* Tracking: #1097
* Design and slices: [docs/tdd/1097-identity-tenancy-providers.tdd.md](../tdd/1097-identity-tenancy-providers.tdd.md)

## Context

Generated apps authenticate people with Supabase Auth (GoTrue) and model
organizations, memberships and roles with BaseJump. #1097 asks how to make that
configurable, so the same model can run on Zitadel and the two can be tested
and benchmarked side by side.

The answer attached to #1097 recommends separating identity, tenancy,
authorization and enforcement, and owning the application's identity and
tenancy model. That direction is right. Several of its claims are wrong or do
not apply to codegraph:

- **"Zitadel requires PostgreSQL RLS integration."** Not here. Generated RLS
  reads only the `app.*` session variables (`app.organization_id`,
  `app.user_id`, `app.role`, `app.session_kind`), installed per transaction by
  `scaffold/uow.tera` and `ddd/_session_context.tera`. It never reads
  `auth.uid()` or `basejump.*`; `template_harness/ddl.rs` asserts the
  `auth.uid()` part. Enforcement is already independent of the identity
  provider.
- **"Configure Supabase to trust Zitadel's JWTs."** The generated server
  verifies tokens itself and does not serve data through PostgREST. The
  PostgREST dependencies left are UI RPCs (`get_accounts`,
  `get_account_members`, `create_invitation`, `create_api_key`), which belong
  behind the generated API anyway (#993 and #1092 already moved API keys and
  memberships there).
- **"Both have organisations, memberships and roles."** The models differ. In
  Zitadel a user is owned by one organization; access to other organizations
  comes from project grants and user grants, and roles reach the token per
  organization (the `urn:zitadel:iam:org:project:roles` claim, shaped
  `{role: {orgId: domain}}`, when role assertion is on). Roles in a token are
  as old as the token (12 hours by default). BaseJump answers
  membership and role from live rows on every request.

What the answer misses is what actually blocks a switch today:

1. **Identifiers.** Every plane carries user and organization ids as `Uuid`
   (`AuthInfo`, `app.user_id`, `api_keys.created_by`, case launchers,
   `platform_organization_id`). Zitadel's user and organization ids are not
   UUIDs.
2. **Token verification.** `verify_jwt` (`scaffold/middleware.tera`,
   `scaffold/worker_middleware.tera`) accepts HS256 (`SUPABASE_JWT_SECRET`) and
   ES256 with EC keys from GoTrue's JWKS URL, requires `aud = authenticated`,
   does not check the issuer, and rejects RS256, which Zitadel uses by default.
   The monolith refetches the JWKS on every ES256 request. The cases Workflows
   worker (`cases/workflows/auth.tera`) accepts HS256 only and checks no
   audience.
3. **Resolver SQL reads BaseJump directly.** `resolve_user_org`,
   `get_current_user_role`, `resolve_jwt_context(_for_org)` and
   `list_user_memberships` (`db/api_key_migration.tera`,
   `db/active_org_migration.tera`) read `basejump.accounts` and
   `basejump.account_user`; the cases worker queries
   `basejump.account_user` itself.
4. **Roles live in a BaseJump enum.** `db/rbac_roles.tera` extends
   `basejump.account_role` with `[rbac] roles_hierarchy` and normalizes
   BaseJump's `member` to `employee`; `authz.rs` hard-codes `BASEJUMP_ROLES`
   and the owner-first / member-last actor convention.
5. **UI and harness.** `@supabase/ssr` sessions, BaseJump RPCs in the layouts
   and `packages/ui`, role hydration from `get_accounts` (which sees only
   `owner`/`member`), GoTrue admin-API personas in `global_setup.tera`, and
   `auth.users`/BaseJump stand-ins in the Rust gates.

No configuration for an auth provider exists. `atproto_backend` replaces the
whole middleware with a hand-written crate; it is not a model for a swap.
`api_key_mode` (strict closed enum, defaults byte-identical) and
`MediaProvider` (adapter per provider) are.

## Decision

**D1 — The session bundle is the contract.** Every provider combination
produces the same `AuthInfo { organization_id: Uuid, user_id: Uuid, role,
session_kind }` and the same `app.*` variables. RLS, `role_at_least`, Cedar case
gates, service-op `authorize` functions and capability write policies do not
change and do not know which provider ran.

**D2 — Two independent switches, plus fixed enforcement.** Strict
`profiles.toml [features]` keys, unknown values a hard config error, defaults
reproducing today's output byte for byte:

```toml
identity_provider = "supabase"   # "supabase" | "oidc"
tenancy_provider  = "basejump"   # "basejump" | "directory" | "claims"
```

Non-secret provider settings go in a `domains.toml [identity]` table (issuer,
audience, JWKS URL, accepted algorithms, claim paths, `preset = "zitadel"`).
Secrets stay environment variables. Enforcement is Postgres RLS over `app.*`
and is not a switch.

Valid combinations: `supabase × {basejump, directory}`,
`oidc × {directory, claims}`. `oidc × basejump` is refused: BaseJump's tables
and triggers hang off `auth.users`. `claims` requires `oidc`.

**D3 — One verifier, parameterized.** The middleware verifies a token against
an issuer, an audience, a key source (HS256 secret or a JWKS URL with a TTL
cache on both monolith and worker) and an algorithm allow-list (HS256, ES256,
RS256). `supabase` is a preset of today's values; `oidc` is generic and Zitadel
is a preset of it, not a separate code path. The verifier returns
`(issuer, subject, claims)`. It never parses the subject as a UUID.

**D4 — Codegraph owns identity mapping.** A new migration (applied files are
never edited) adds `platform.app_user (id uuid)`,
`platform.user_identity (issuer, subject → user_id)` and
`platform.tenant (id uuid, provider, external_ref)`. The app's UUIDs are the
only ids any other plane sees. For `supabase` the identity row maps GoTrue's
user id to the same UUID, so existing data and keys are unchanged. For `oidc`
rows are provisioned on first sight.

**D5 — One resolver contract in SQL.** Authentication resolves in one round
trip (the #169 / #1092 budget) through

```sql
platform.resolve_session(p_issuer text, p_subject text,
                         p_requested_org uuid, p_claims jsonb) RETURNS jsonb
-- {"user_id", "organization_id", "role"} | {"forbidden": true}
```

and `/auth/memberships` reads `platform.list_memberships(user_id)`. Each
tenancy provider ships a migration implementing both. The `basejump`
implementation wraps today's `resolve_jwt_context_for_org`, so behaviour
(including #1092's active-organization rules) is unchanged.

**D6 — Three tenancy providers.**

* `basejump`: today. Live roles from BaseJump rows; invitations through BaseJump.
* `directory`: codegraph-owned `platform.tenant_membership (tenant, user,
  role)` with `[rbac] roles_hierarchy` as a lookup table, generated membership
  and invitation routes, live roles. The identity provider only
  authenticates. This is the provider-neutral baseline and the
  apples-to-apples comparison point between GoTrue and Zitadel.
* `claims`: organization and role come from token claims (configurable
  paths; the Zitadel preset reads `urn:zitadel:iam:org:project:roles`). The
  requested organization (`X-Organization-Id`) is matched through
  `platform.tenant.external_ref`; memberships are mirrored as they are seen.
  Roles are as fresh as the token, which the ADR accepts as this mode's
  trade-off and the benchmark measures.

**D7 — Roles leave BaseJump.** The default hierarchy becomes the tenancy
provider's default. The `basejump.account_role` enum extension, the
`member → employee` normalization and the owner/member actor convention move
into the `basejump` provider. `authz::role_actors` stays the single role →
actor resolver.

**D8 — API keys stay in the application.** `sk_` keys, `api_key_mode` and its
kinds work under every provider. `created_by` and `minting_user()` read the
app user id (`app.user_id`), not `request.jwt.claim.sub`. Zitadel machine
users are a possible later verifier input, not a replacement.

**D9 — The UI talks to the generated API only.** Memberships, roles, team
administration and API keys go through generated routes; the PostgREST RPCs
are retired. Login is an adapter: `supabase` (today's `@supabase/ssr`) or
`oidc` (authorization code with PKCE, handled server-side in SvelteKit, its
session feeding `locals.apiKey`; `$lib/server/api` already forwards whatever
token it is given). Role hydration reads `/auth/whoami`, which also fixes
hydration ignoring hierarchy roles beyond `owner`/`member`.

**D10 — Tests and benchmarks run per combination.** Persona provisioning sits
behind one ops interface with GoTrue, Zitadel and directory implementations;
the directory one mints tokens with a local RSA key and a JWKS stub, so PR CI
needs no identity server. Live gates run each valid combination over the same
hurl corpus. A benchmark suite reports authentication latency and database
round trips per request for each combination. Zitadel itself runs only in the
nightly lane.

## Costs

* A second identity table set and a resolver indirection in every
  authenticated request (the contract keeps it to one round trip).
* Three tenancy implementations to keep equivalent; equivalence is held by
  running the same hurl and authorization contracts against each.
* An OIDC login flow in the UI, and a second persona harness.
* `claims` mode accepts stale roles until token refresh.

## Alternatives considered

* **Replace Supabase with Zitadel outright.** Gives no comparison, and loses
  Supabase-only planes (Storage media provider, the Supabase migration band)
  for every consumer at once.
* **A Zitadel-specific code path** (the `atproto_backend` shape). Forks the
  middleware and duplicates every gate; a second OIDC provider would fork
  again. A generic OIDC verifier with presets covers Zitadel, Keycloak, Entra
  and Auth0 with one path.
* **Make Supabase/PostgREST trust Zitadel tokens and keep BaseJump.** BaseJump
  is keyed on `auth.users`; a Zitadel user has no row there unless one is
  synthesized, and the generated server would still need its own verifier.
* **Claims only, no app-side tenancy tables.** Leaves UUID mapping unsolved and
  makes the database unable to answer "who belongs to this tenant" without
  the identity provider.

## Consequences

* Default output does not move; every change is behind the two switches.
* Enforcement stays where #169 put it, so authorization tests written once
  apply to every provider.
* The Supabase Postgres image stays a requirement only for `basejump` and the
  Supabase media provider; `directory` and `claims` run on plain Postgres
  plus pgmq.
* Zitadel behaviours this ADR depends on (token algorithm, audience, subject
  format, role claim shape, organization scopes, JWT vs opaque access tokens)
  were confirmed against Zitadel v4.22.1 in slice S0; the TDD records the
  findings and `scripts/zitadel-spike/` reproduces them.
