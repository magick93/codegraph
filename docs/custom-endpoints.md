# Custom endpoints and their CLI commands

How to add hand-written endpoints, such as a `run` or a `compare`, to a
generated app, and get CLI subcommands for them, **without editing anything
codegraph generates** (issue #1030).

## Pick a mechanism

| | Route | OpenAPI | Auth / RLS | Generated CLI command | Survives regen |
|---|---|---|---|---|---|
| **1. Manual HTTP function** (recommended) | `POST /api/{v}/{domain}/{fn}` | yes | inherited; `ctx.scoped()` for RLS | **yes** (IFML `command`) | yes: write-once `manual.rs` |
| **2. `custom_routes` + `handwritten_routes.rs`** | anything under `/api/{v}/{domain}` | no | inherited | no, write it by hand | yes: write-once stub |
| **3. Separate crate** (via 2 + `extra_dependencies`) | anything under `/api/{v}/{domain}` | no | inherited | no | yes: your crate |
| `.ddd` abstract service op | `POST …/actions/{op}` | yes | inherited | yes | no hand slot: answers 501 |
| mox op with a `rust { … }` body | `POST …/{id}/op/{op}` | no | inherited | yes | yes, but no DB context, item-addressed, synchronous |
| `--template-dir` override of `api/router.tera` / `scaffold/server.tera` | anything | — | — | no | drifts on every codegraph bump: last resort |

Use **1** for any request/response endpoint whose inputs and output are
primitives, codelists or entity responses: one model declaration gives you
the route, the OpenAPI entry, a typed hand-owned implementation slot and the
CLI command. Use **2** (optionally **3**) for what cannot be modeled:
streaming, websockets, file uploads, proxies, or payloads built from value
objects.

## 1. A manual HTTP function (`run` / `compare`)

Declare the function in the Rosetta model. Its body is ignored once it is
bound `manual`; the signature is the contract.

```rosetta
// model/payroll.rosetta
namespace payroll

func Compare: <"compare two pay runs">
	inputs:
		baseline string (1..1)
		candidate string (1..1)
	output:
		result string (1..1)

	set result:
		baseline
```

Bind it in `domains.toml`:

```toml
[functions."Compare"]
implementation = "manual"
exposure = "http"
```

No profile change is needed: a non-default binding implies the `functions`
generator, even on a profile that does not list it and has
`rosetta_backend` off.

Generate (`--rosetta-files model/payroll.rosetta` beside your other model
inputs). You get:

| File | What it is |
|---|---|
| `src/api/payroll/functions_api.rs` | `CompareRequest` / `CompareResponse`, the `#[utoipa::path]` handler, merged into `src/api/payroll/router.rs` |
| `src/domain/payroll/functions/mod.rs` | the `ManualImpls` trait (re-emitted every run) and `FunctionContext` |
| `src/domain/payroll/functions/manual.rs` | **write-once**: `DefaultManualImpls`, your implementation |
| `src/domain/payroll/functions/provide.rs` | **write-once**: `manual_impls()`, which provider the handlers use |

Implement it in `manual.rs`:

```rust
#[async_trait::async_trait]
impl ManualImpls for DefaultManualImpls {
    async fn compare(
        &self,
        ctx: &FunctionContext,
        baseline: String,
        candidate: String,
    ) -> Result<String, String> {
        // An RLS-scoped transaction for the caller's organization.
        let tx = ctx.scoped().await?;
        // ... read both pay runs through `tx`, diff them ...
        Ok(format!("{baseline} vs {candidate}"))
    }
}
```

`manual.rs` is never overwritten. The trait is re-emitted, so a model change
that alters the signature fails to compile in your file instead of drifting.
Until a provider is registered the endpoint answers 501 naming the gap.
`ctx.identity` carries the caller's API key, organization, user and role.

### Refusing a request

Return the string `ctx.refuse` gives you:

```rust
use axum::http::StatusCode;

if baseline == candidate {
    return Err(ctx.refuse(
        StatusCode::UNPROCESSABLE_ENTITY,
        "SAME_PAY_RUN",
        "baseline and candidate are the same pay run",
    ));
}
```

The caller gets that status and the error body every other route uses:

```json
{ "error": { "code": "SAME_PAY_RUN", "message": "baseline and candidate are the same pay run" } }
```

Any other `Err(text)`, such as a failed query, answers 500 with the code
`INTERNAL_ERROR`. The text goes to the log and is not sent to the caller. The
same happens if you change the string `ctx.refuse` returned, or pass it a
status outside 4xx.

The signature stays `Result<T, String>`, so a `manual.rs` written before
`ctx.refuse` existed keeps compiling. Its errors now answer that 500 instead
of sending their text. A function used as a decision input answers 422
`DECISION_INPUT_FAILED` with the text, refusal or not.

### The CLI command

Declare an IFML `command` whose `on run` action names the function. The
action needs no `target:`, because functions are domain-level:

```ifml
// cli.ifml
import "pay_run.mox";

command "payrun" {
    description: "Work pay runs";

    command "compare" {
        description: "Compare two pay runs";
        option baseline: String;
        option candidate: String;
        output: json;
        on run -> action("Compare");
    }
}

action "Compare" {
}
```

Pass it with `--ifml-files cli.ifml`. The `cli_commands` generator emits
`cli/src/modeled/payrun.rs`:

```bash
app payrun compare --baseline 2026-11 --candidate 2026-12
# POST /api/v1/payroll/compare  {"baseline": "2026-11", "candidate": "2026-12"}
```

Command inputs bind to function inputs by name. A target-less action
whose name matches no HTTP-exposed function, or matches functions in two
domains, fails generation with the rejection named. An action that *does*
name a `target:` entity still resolves against that entity's operations,
the domain's functions included.

`tests/custom_endpoints_tests.rs` (`modeled_endpoint_reaches_router_openapi_and_cli`)
generates exactly this example.

### Limits

- Function inputs and output must be primitives, codelists or entities
  (entity `{Title}Response` DTOs). Value-object-typed slots are refused at
  generation, naming the function.

### On Workers

With `deployment_topology = "workers"` a function belongs to its domain's
worker: `workers/{domain}/src/api/{domain}/functions_api.rs` and
`workers/{domain}/src/domain/{domain}/functions/`. The gateway forwards the
same `/api/{v}/{domain}/{fn}` address.

| Binding | On Workers |
|---|---|
| `implementation = "manual"` | yes. Open a client with `ctx.client()` and scope the transaction with `ctx.scope(&tx)`; there is no `ctx.scoped()` |
| `implementation = "dsl"` | yes |
| `implementation = "sql"` | no: refused at generation and by `codegraph doctor` |
| `implementation = "external"` | no: refused the same way. Call the service from a `manual` function |
| `exposure = "event"` | not yet: skipped with a warning |

## 2. `custom_routes` and `handwritten_routes.rs`

For routes you cannot model, set `custom_routes` on the domain:

```toml
[domains.payroll]
custom_routes = true          # with or without entities

[domains.ext]                  # or a routes-only domain
label = "Extensions"
schema_dir = "ext"
postgres_schema = "ext"
entities = []
auto_discover = false
custom_routes = true
```

The domain's generated `router.rs` then starts from
`handwritten_routes::router()` and nests the generated entity routes on top.
codegraph emits `src/api/{domain}/handwritten_routes.rs` **once**, as a stub,
and never overwrites or removes it:

```rust
use axum::Router;

use crate::app_state::AppState;

pub fn router() -> Router<AppState> {
    Router::new().route("/run", axum::routing::post(run))
}

async fn run(
    axum::extract::State(state): axum::extract::State<AppState>,
    axum::Json(body): axum::Json<serde_json::Value>,
) -> axum::Json<serde_json::Value> {
    axum::Json(body)
}
```

These routes are served at `/api/{v}/{domain}/…` behind the same `/api`
middleware stack as every generated route (authentication, API-key scopes).
They have no OpenAPI entry and no generated CLI command. This works in the
monolith and the workers topology.

## 3. A separate crate

Keep larger hand-written surfaces in their own crate, and declare it in the
profile so it reaches the generated `Cargo.toml`:

```toml
[profiles.default.meta]
extra_dependencies = 'my-app-ext = { path = "../crates/my-app-ext" }'
```

Relative paths resolve from the generated crate's directory. The crate cannot
name the generated `AppState`, so make its routers generic over the state
and take what they need through extractors or arguments:

```rust
// crates/my-app-ext/src/lib.rs
pub fn payroll_routes<S: Clone + Send + Sync + 'static>() -> axum::Router<S> {
    axum::Router::new().route("/compare-files", axum::routing::post(compare_files))
}
```

Then merge it from the seam:

```rust
// generated/src/api/payroll/handwritten_routes.rs
pub fn router() -> Router<AppState> {
    Router::new().merge(my_app_ext::payroll_routes())
}
```

## Versioning the hand-owned files

They live under the gitignored `generated/` tree. `codegraph init`'s
`.gitignore` un-ignores exactly the write-once files (`functions/manual.rs`,
`functions/provide.rs`, `api/*/handwritten_routes.rs`). Existing projects can
copy that block from `crates/codegraph-generate/templates/project/gitignore.tera`.

That block covers the monolith's paths. On Workers the same files live under
`generated/workers/{domain}/src/`, so add the matching lines for that tree, or
keep the sources elsewhere and copy them in with a `post_generate` hook.
