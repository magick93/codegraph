# TDD — Generate a CLI from IFML commands, with an API-key lifecycle (issue #578)

Status: **DESIGN** (supersedes the rexlang-era design in the #578 body). Related: #735 (docs/completions), #475 (gateway auth), pherolang manifest v3 (upstream).

## Amendments (2026-12-09, after pherolang#515)

Phase 0 landed upstream as pherolang#515 (`74369cc`), which closes
pherolang#514. Compared with the design below:

- **One pin bump, not two.** `74369cc` also carries pherolang#512/#513
  (per-call `mappings`, `refuse when` and `effective <field>` on an
  `invokes` entry). Phase 1 moves straight to `74369cc`. codegraph does not
  mirror those three clauses yet (#987), so each one is a named hard error on
  the run path and in `doctor --ddd-files`
  (`ingest::ddd_invokes::unlowered_invokes_clauses`), never silently dropped.
- **`CommandOutput` has five variants:** `Table`, `Details`, `Json`, `None`,
  `Custom(String)`. An unknown kind is upstream checker error E0112, which
  codegraph's IFML front door already treats as a hard error. The command
  plan still refuses `Custom` by name, for stale or hand-built manifests.
  `None` prints nothing (Phase 5).
- **No `ManifestAction.operation`.** The optional ask was not shipped;
  `ManifestAction` still carries only `name`, `target` and
  `resolved_target`. Phase 2's case-insensitive last-segment match is the
  only route from an action to its service operation.
- **Reading v2 and v3.** Upstream's `IfmlManifest::from_json` accepts only
  v3. codegraph reads the stored blob through one reader,
  `codegraph_generate::ifml::manifest::read_manifest`, which accepts v2
  (every `output = None`) and v3, and turns anything else into a named
  error. A warm graph cache would still serve a v2 blob, so
  `GRAPH_FORMAT_VERSION` moves 27 → 28.
- **Doctor's rev checks need no change.** `rev.rs` embeds the codegraph
  rev, and its pherolang rev (`rune_rev`) is read from `Cargo.lock` at build
  time, so it follows the pin by itself.
- **Branch.** Work lands on this repository's working branches, one PR per
  phase; the `claude/zen-ptolemy-w1a652` branch named in Phase 7 is no
  longer the target.


### Phase 2 as built (#992)

- **Routes follow the router, not a GET row.** Every service-op route the
  router mounts is `POST`, except checked-SQL reads and decision
  evaluations, which are `QUERY`. The resolver uses the router's shape for
  each `ExecutionKind` (`cli::modeled::facts::service_route_shape`, pinned
  against every kind).
- **Seams resolve.** An abstract operation still has a route (it answers
  501); the resolved call carries the seam's reason so the generator can say
  so, instead of refusing a command the model declares.
- **Parent-mounted operations are refused.** Aggregate child operations and
  every operation of a nested (child-role) entity are mounted under the
  parent's record, which a command cannot address.
- **A `confirm` prompt may feed nothing.** It gates the call; every other
  unused input is refused.
- **The upstream example does not bind.** `examples/support/cli.ifml` names
  records by key (`ticketNo: String`) while the design's operations are
  item-addressed; the unit tests pin the exact rejection list for it.

### Phase 3 as built (#993)

- **On a Postgres monolith only.** `ProjectConfig::auth_api_routes_enabled`
  also excludes atproto apps (their auth stack is cosmos-extensions) and the
  workers topology (the gateway would need its own copy; recorded).
- **Minting goes through `public.mint_api_key`**, a new definer function
  over `create_api_key`. It reads the organization and the minting key from
  the request bundle, so the subset check cannot be skipped by a caller that
  names another organization.
- **A key cannot outlive its parent.** Besides the scope subset, an
  expiring key may only mint a key that expires no later.
- **`admin` falls back to the top role.** BaseJump's default hierarchy has
  no `admin`, so the gate admits the roles down to `admin` when it exists,
  else only the top role.
- **Not done: choosing a key's kind.** Under `api_key_mode = "per_key"` a
  REST-minted key takes the column default (`agent`).

### Phase 4 as built (#994)

- **`keyring` 4** (the `v1` feature: Keychain, Credential Manager, and the
  Secret Service over pure-Rust zbus) needs no system library. A refused
  write falls back to the owner-only file with a warning on stderr.
- **Entity commands are untouched.** The client keeps `anyhow::Result`; its
  errors carry a typed `ApiError` that `main` downcasts for the exit code.
- **`version` without a URL** still reports "not configured" instead of
  probing the default URL.
- **The live API leg moves to #996.** `cli_connect_lifecycle_tests` drives
  the built CLI against a stub of the #993 routes. Running it against the
  generated API belongs with the testkit `cli` suite.

### Phase 5 as built (#995)

- **Rust emitter, not Tera.** The command tree nests to any depth, so
  `cli/modeled/emit.rs` writes it. The per-node pieces (an `Args` struct, an
  optional `Subcommand` enum, an `execute_*` function) are flat; the shared
  runtime is `templates/cli/modeled_mod.tera`.
- **No `dialoguer`.** Select prompts carry no choices in the manifest (they
  read a string), so a terminal prompt is a line on stdin, or `rpassword` for
  secrets. That adds no dependency.
- **Clap help attributes live on the variant.** `long_about` on an `Args`
  struct is ignored, so `Requires:` and `Only when:` ride the subcommand's
  `#[command(...)]` and the root's attributes in `main.rs`.
- **Docs and completions are #735's.** They will be built from the same plan.

## Context

#578 was written in the rexlang era. Several things have changed since:

- **The language moved.** rexlang is now **pherolang** (`phero-*` crates, pinned at `658997f` in `Cargo.toml`).
- **The command surface already exists upstream.** `command "x" { argument/option/prompt; on run -> action("X"); command "sub" {...} }`, lowered to `phero_ir::ifml::CommandDeclaration`. Reference example: `pherolang/examples/support/cli.ifml`.
- **The manifest is now the agreed input.** #735 settled that codegraph consumes `phero_ir::ifml_manifest::IfmlManifest` and never re-walks `IfmlModel.commands`. The manifest (format v2) already carries:
  - `commands[]`, flattened by invocation path;
  - command handlers, as `ManifestEdge { source: Command{path}, trigger: custom "run", kind: Action, target, bindings, condition }`;
  - `actions[]`, each with `resolved_target` (package, entity).
- **Action-to-operation binding is upstream's job.** pherolang's driver binds an IFML action to a DDD service operation by case-insensitive name and rejects a missing or ambiguous match (X0005 / X0006).
- **codegraph already stores the manifest.** It is ingested as one `IfmlManifestNode` blob, read back with `GraphQuerier::get_ifml_manifest()` (`codegraph-core/src/types/ifml.rs:130`). A per-command graph node (`CommandNode`) is therefore unnecessary.
- **The `output:` hint is lost.** `output: table|details` is an untyped property, and `ManifestCommand` drops it.
- **Auth is half-built.** The generated API already accepts `Authorization: Bearer sk_…`:
  - `scaffold/middleware.tera` checks the key with `verify_api_key` and resolves the org from the key;
  - RLS and `enforce_api_key_scope` enforce scopes;
  - OpenAPI declares the `ApiKeyAuth` scheme.

  What is missing:
  - a REST endpoint that reports who the caller is (whoami);
  - REST endpoints to list, create and revoke keys (keys are minted only via the SQL RPC `create_api_key` from the UI settings page);
  - any revoke function;
  - on the CLI side, anything beyond a static `--token` / `config set-token` stored in plain `config.toml`.

**Outcome:** a project that ships `.ifml` commands gets a generated CLI that:

- signs in with an API key;
- keeps named profiles;
- manages keys;
- runs the modeled commands against the generated Axum API;
- ships the #735 docs and completions.

The pipeline is the same one the Svelte UI uses.

**Decisions taken:**

- **Manifest v3 upstream for `output`.** codegraph reads the manifest only.
- **v1 auth scope:** key login, logout, whoami, profiles, keychain storage, plus REST and CLI key management. Device-code login is a follow-up.
- **Placement:** modeled commands sit at the root next to the generated per-domain CRUD trees. A name collision is a named generate-time rejection.

---

## Phase 0: Upstream pherolang, manifest v3 (separate PR in yestechgroup/pherolang)

- **`phero-ir/src/ifml.rs`:**
  - add `CommandOutput { Table, Details, Json, None, Custom(String) }`;
  - add `CommandDeclaration.output: Option<CommandOutput>`, using serde default so v2 payloads still read.
- **`phero-ifml/src/lower.rs` (`lower_command`):** pull `output` out of the property bag, the same way `description` and `requires` are pulled out.
- **`phero-ifml/src/check`:** reject an unknown output kind with a new code, or with E0101 plus a context message.
- **`phero-ir/src/ifml_manifest.rs`:**
  - add `ManifestCommand.output`;
  - bump `IFML_MANIFEST_FORMAT_VERSION` to 3;
  - `phero-ifml/src/manifest.rs` `walk_command` copies the field.
- **Tests:** re-bless the conformance fixtures `tests/conformance/ifml/cli.manifest.json` and `examples/artifacts/cli.manifest.json`.
- **Optional:** expose a resolved `ManifestAction.operation` (package, service, operation), taken from the driver's `binds` edge, so codegraph does not repeat the name match. If that is out of scope upstream, codegraph does the same case-insensitive last-segment match described in Phase 2.

## Phase 1: Rev bump in codegraph

- Bump the `phero-*` rev in `Cargo.toml` and add a pin-history comment block, following the existing convention.
- Check `docs/pherolang-upgrade.md`.
- Accept manifest format 2 and 3 wherever the manifest blob is deserialized. A v2 manifest has `output = None`.
- Update doctor's embedded-rev handling if needed: `crates/codegraph/src/rev.rs`, and `init/commands.rs` `check_codegraph_rev` (around line 452). Doctor gains no new check.

## Phase 2: Command plan and endpoint resolution (pure, generate-side; red tests first)

New module `crates/codegraph-generate/src/cli/modeled/`.

**`plan.rs`**

- `CliCommandPlan::from_manifest(&IfmlManifest)` rebuilds the tree from `commands[].path`. Each node carries:
  - arguments, options, prompts, requires, condition, output;
  - its `run` edge: the edge whose source is `Command{path}` and whose trigger is custom `"run"`.
- The tree keeps manifest order and is deterministic.

**`resolve.rs`: `resolve_command_endpoint(db, config, cmd) -> Result<ResolvedCall, CommandRejection>`**

Precedence:

1. **No run edge.** The command is a pure group: it renders help only, or a rejection if it is a leaf.
2. **Find the operation.** Look up the edge's `target` in `manifest.actions` to get `resolved_target` (package, entity). Then find the service operation:
   - use Phase 0's `operation` field if present;
   - otherwise match the operation by case-insensitive last segment within the entity's domain, the same rule as the driver's `Symbols::service_operations_named`.
3. **Get the route.** Reuse `crate::ddd::service_ops::routes_for_entity` (`ddd/service_ops/routes.rs:251`) and its `ServiceOpRoute { op_name, snake, execution }`. The route shape must mirror `templates/api/router.tera:129-148`:
   - collection-level `POST {base}/actions/{snake}`;
   - instance-level `POST {base}/{id}/actions/{snake}`;
   - mox op `POST {base}/{id}/op/{snake}`;
   - an HTTP-exposed function from `functions_api`: `POST /api/{v}/{domain}/{fn}`;
   - read and query operations map to GET, with options as query parameters.
4. **Get the base path.** Reuse `ifml::api_paths::resolve_entity_api` (`ifml/api_paths.rs:31`), the same helper the UI uses.
5. **Bind parameters:**
   - **Path `{id}`:** the single argument whose type is the entity's id type. If there is none, use the first argument named in the edge `bindings` against the id. If neither exists, reject.
   - **Body / query fields:**
     - explicit edge `bindings` first;
     - then same-named arguments, options and prompts matching the operation's input parameters;
     - leftover command inputs are rejected;
     - required operation inputs with no source are rejected.
6. **Reject otherwise.** Every other case produces a `CommandRejection` naming:
   - the command path;
   - the action;
   - the resolved entity;
   - the operations it tried.

   The generator collects every rejection and fails generation once, listing all of them. There is no CRUD-verb fallback and no silent skip.

**Also in this phase**

- **Type mapping.** `type_ref` maps to a clap value type:
  - builtins `String / Int / Float / Bool / Date / Uuid`;
  - an enum `ValueEnum` when the type is a domain enum;
  - an entity type means its id (`Uuid`).

  Reuse the existing `type_mapping` / naming helpers in codegraph-generate.
- **Collision check.** A modeled root name that equals a domain subcommand, or one of the reserved names (`login`, `logout`, `whoami`, `profile`, `keys`, `config`, `version`, `completions`), is a rejection.
- **Guards.** The `if` condition and `requires` are documentation only in v1. They are rendered into help with `phero_ir::ifml::render_expression`, and enforcement stays with the API's permission layer and RLS.

## Phase 3: Generated API, auth and key endpoints (`templates/api`, `templates/db`)

**`GET /api/{v}/auth/whoami`**

- Authenticated route, not guarded per entity.
- Returns `{ auth_mode, organization_id, user_id, role, api_key: { id, name, prefix, scopes, expires_at }? }` from `AuthInfo`.
- Lives in a new `templates/api/auth_routes.tera`, merged in `scaffold/server.tera` inside the `/api/{v}` auth stack.

**`/api/{v}/api-keys`**

- `GET`: list the org's keys. Never returns a hash or plaintext.
- `POST {name, scopes, expires_at?}`: returns the plaintext key once.
- `DELETE /{id}`: revoke.

**SQL**

- Extend `db/api_key_migration.tera` (or add a new numbered migration template) with `public.list_api_keys()` and `public.revoke_api_key(id)`. Both are security definer, org-scoped through `get_current_org_id()`, and set `is_active=false`.
- Creating a key goes through the existing `create_api_key` / `create_api_key_with_kind`, honoring `api_key_mode`.

**Authorization**

- JWT callers need a role at or above `admin` in `[rbac]`.
- API-key callers need the scope `platform.api_keys.*` (or `*`).
- A key cannot mint a key with scopes broader than its own: a subset check in SQL.

**Also**

- Add utoipa annotations so the routes appear in `/api-docs/openapi.json` under `ApiKeyAuth`.
- Follow the gate on generator flags: on by default when the API scaffold is generated, with per-profile opt-out through `[features]`, mirroring how `api_key_mode` is parsed in `profile/api_key_authz.rs`.

## Phase 4: CLI scaffold, connect lifecycle (`templates/cli`, `cli/scaffold.rs`)

**`config.tera`**

- Replace `CliConfig { api_url, api_token }` with `{ current_profile, profiles: Map<name, Profile { api_url, key_ref? }> }`.
- Migrate the legacy file on load.
- File permissions stay 0600.

**New `credentials.tera`**

- Use the `keyring` crate, keyed by service = app name and account = profile.
- Fall back to `credentials.toml` (0600) when the keychain is unavailable, or when `--insecure-storage` / env `{APP}_NO_KEYRING` is set.
- `zeroize` the key after use.

**Credential precedence**

1. `--api-key` / `{APP}_API_KEY` (keep `--token` / `API_TOKEN` as hidden aliases)
2. the profile's keychain entry
3. the file fallback

URL precedence: `--url` / `{APP}_API_URL`, then the profile, then `http://localhost:3000`. Add `--profile` / `{APP}_PROFILE`.

**Commands in `main.tera`**

- `login [--url U] [--profile P] [--with-key-stdin]`:
  - prompts for the key with hidden input (`rpassword` / `dialoguer::Password`) when on a TTY;
  - otherwise reads stdin;
  - validates `sk_` format;
  - calls `GET /auth/whoami`;
  - stores the key only on 200;
  - prints the org, role and key name.
- `logout [--profile P]` removes the stored credential.
- `whoami` prints the identity.
- `profile list|use|show|remove`.
- `keys list|create --name --scope … [--expires]|revoke <id>`. `create` prints the plaintext once, to stdout only. `--output json` works.
- `completions <shell>`, through `clap_complete`.
- Keep `config show` (key masked) and `version`, and add `#[command(version)]`. That fixes the existing `testkit cli --version` mismatch.

**`client.tera`**

- Typed error enum.
- Map 401 to "not signed in or key revoked — run `<app> login`" and 403 to a scope message.
- Set a `User-Agent` of `<app>-cli/<ver>`.
- Configurable timeout.

**`main`**

- Map errors to stable exit codes:

  | Code | Meaning |
  |---|---|
  | 0 | success |
  | 1 | generic error |
  | 2 | usage |
  | 3 | auth (401) |
  | 4 | forbidden (403) |
  | 5 | not found |
  | 6 | validation (4xx) |
  | 7 | server / network |

- Document the codes in the generated README and in help.

**Dependencies** (`cargo_toml.tera`): add `keyring`, `rpassword`, `zeroize`, `clap_complete`. Add `dialoguer` only if Phase 5 prompts use it.

## Phase 5: The `cli_commands` generator (modeled commands)

**Generator**

- New `GlobalGenerator` `CliModeledCommandsGenerator` in `cli/modeled/generator.rs`, kind `CliModeledCommands`.
- Register it in `registry.rs` next to `cli_scaffold` (line 446) and in `traits.rs`.
- Presence-gated on `get_ifml_manifest()` returning `Some` with non-empty `commands`. With no manifest, the output is byte-identical to today's.

**Templates**

- `templates/cli/modeled_command.tera` emits `cli/src/modeled/{root}.rs`:
  - a clap-derive `Subcommand` tree that mirrors the paths;
  - arguments are typed positionals;
  - options are `--kebab` flags with declared defaults (a `ValueExpression` rendered as a literal);
  - help comes from `description`, and `requires` / guards appear in `long_about`.
- `templates/cli/modeled_mod.tera` emits the dispatcher.
- `main.tera` gains `{% for root in modeled_roots %}`, which adds the roots to `Commands`.

**Prompts**

- Each prompt becomes a flag (`--amount`, `--confirm`).
- When the flag is missing and stdin is a TTY, ask interactively with `dialoguer`:
  - `secret` uses `Password`;
  - `confirm` uses `Confirm`;
  - `select` uses `Select` over the domain enum.
- When it is missing and there is no TTY, use the declared default, or exit 2 with "missing --amount" when there is no default.
- Add a global `--no-input` flag that forces the non-interactive path.
- This folds the old "interactive prompts follow-up" into v1 because the auth phase needs a TTY-aware input layer anyway. If that is too much, it degrades to flags only.

**Run and output**

- `on run` becomes an `ApiClient` call taken from `ResolvedCall`: method, path template, query and body builders.
- `output`:
  - `table` uses the existing `output.tera` table printer;
  - `details` uses the key/value printer;
  - `json` and none mean raw.
- The global `--output json|json-pretty` always overrides.

**Docs from #735**

Produce the four deterministic files (`commands.md`, `help.txt`, `completions.bash`, `completions.zsh`) under `cli/docs/` from the same `CliCommandPlan`. They are emitted here, or in #735's generator if that lands first; either way they share the plan.

**Wiring**

- Add `cli_commands` to `[profiles.default|cli|ci.cli].generators` in `profiles.toml`.
- Add `cap("cli_commands", Global, Cli, …)` in `profile/capabilities.rs` (around line 255).
- Add a stale-file sweep for `cli/src/modeled` in `pipeline.rs` / `output.rs:531`.

## Phase 6: Ops e2e (`crates/codegraph-ops/src/suites/cli.rs`)

### As built (#996)

- The suite runs the CLI in an isolated home with `{APP}_NO_KEYRING=1` and
  the CLI env variables removed, so a developer's profiles and keychain are
  never read or written.
- Modeled commands are read back from the generated `cli/docs/help.txt`
  (#735): the harness cannot know a consumer's commands otherwise. The
  `--no-input` probe uses the first command with a prompt without a default
  whose arguments a placeholder satisfies (a word or a nil uuid), and
  requires exit 2 plus the named flag, so a clap parse error cannot pass.
- `list --limit` became `--page-size` (the generated flag).
- Gate: `testkit_cli_suite_drives_the_connect_lifecycle`, `run_cli` over the
  built CLI and a stateful stub API; a live run against a generated API
  (`testkit api --keep` then `testkit cli`) is the consumer lane.

**Fixture.** Ship a fixture that includes `commands.ifml` (based on support/tickets), with matching service operations in its `.mox`.

**Fix the existing drift**

- `list --limit` should become `--page-size`.
- `--version` now exists.

**Lifecycle**

1. `login --with-key-stdin` using the key from `ui::read_or_provision_api_key` → `whoami` (org matches) → `profile list`.
2. `keys create --scope '*'` → log in with the new key on profile `ci2` → `keys revoke` → `whoami` with the revoked key exits 3.
3. Modeled commands: `tickets` (table) → `tickets show <no>` → `tickets refund <no> --amount 5 --confirm --no-input` → `--output json` shape check.
4. A prompt with no default under `--no-input` exits 2.
5. `logout` → `whoami` exits 3.
6. Run with `{APP}_NO_KEYRING=1` in CI (there is no keychain daemon).

**Negative case:** a generation unit test confirms that a fixture with an unresolvable action fails with the named rejection.

## Phase 7: Docs and gates

### As built (#735)

- `cli/modeled/docs.rs` renders the four files from the resolved
  `CliCommandPlan`; the `cli_commands` generator writes them to `cli/docs/`.
- They describe the emitted binary rather than the IFML: synopses start with
  the program name, prompts appear as flags, and `requires`/`if` guards from
  the command and its `on run` handler are merged.
- Completions offer only declared words. Value flags are skipped when the
  function walks the command path; confirm prompts are switches.
- Review fixes: zsh's `path` is tied to `$PATH`, so the walk uses
  `cmd_path`; and an option's value (`--state open`) was being read as a
  subcommand.
- Golden tests over the upstream `cli.manifest.json`; the ignored build gate
  holds the completions to the real `--help`.

- In `AGENTS.md`, add an IFML commands section (manifest v3 input, resolution precedence, rejections, prompts policy) and a CLI auth lifecycle section.
- Update the CLI section of `README.md`.
- In `docs/systems-and-generators.md`, correct the claim that the CLI already has profiles and key storage.
- Run `cargo test --workspace`, `cargo clippy --all-targets -D warnings` and `cargo fmt --check`.
- Re-bless golden canaries with an enumerated diff.
- Open the PR on branch `claude/zen-ptolemy-w1a652`.

---

## Critical files

- **Upstream:** `pherolang/crates/phero-ir/src/{ifml.rs,ifml_manifest.rs}`, `phero-ifml/src/{lower.rs,manifest.rs,check/mod.rs}`
- **Pin:** `codegraph/Cargo.toml`
- **CLI generators:** `crates/codegraph-generate/src/cli/{scaffold.rs,modeled/*}`, `src/registry.rs`, `src/traits.rs`, `src/profile/capabilities.rs`, `profiles.toml`
- **Templates:** `templates/cli/{main,config,client,cargo_toml}.tera`, plus new `credentials.tera`, `modeled_command.tera`, `modeled_mod.tera`
- **API and DB templates:** `templates/api/router.tera`, new `templates/api/auth_routes.tera`, `templates/scaffold/server.tera`, `templates/db/api_key_migration.tera`
- **Ops:** `crates/codegraph-ops/src/suites/cli.rs`

**Reuse:**

- `ifml::api_paths::resolve_entity_api`
- `ddd::service_ops::routes_for_entity`
- `api::api_model::resolve_path_segment`
- `GraphQuerier::get_ifml_manifest`
- `phero_ir::ifml::render_expression`
- `ui::read_or_provision_api_key`
- the existing `output.tera` printers

## Verification

- **Unit (red first):**
  - plan reconstruction from `cli.manifest.json`;
  - one resolver test per precedence branch, plus every rejection message;
  - clap type mapping;
  - collision rejection;
  - golden tests for the modeled templates and the #735 docs;
  - `bash -n` on the completions, and `zsh -n` when zsh is available.
- **Generate a fixture app and `cargo build` its `cli/`.** Then run:
  - `<app> --help`;
  - `<app> tickets refund --help`, which must show prompts as flags and the guard text.
- **Live:** `testkit cli` against the fixture API (`testkit api --keep`) runs the Phase 6 lifecycle end to end.
- **Regression:** a profile with no `.ifml` produces byte-identical CLI output, apart from the auth scaffold changes, which are covered by re-blessed canaries.
