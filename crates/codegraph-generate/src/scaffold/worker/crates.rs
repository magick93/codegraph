//! The files of the gateway and of each domain's worker crate.

use std::path::{Path, PathBuf};

use codegraph_config::DomainConfig;
use serde::Serialize;

use super::{WorkerDomain, WorkerScaffoldContext};
use crate::ProjectConfig;
use crate::error::Result;
use crate::render_template_with_project;
use crate::traits::GeneratedFile;

/// Path from a worker crate dir (`{output}/workers/{domain}/`) to a shared
/// crate whose base path is absolute or declared relative to the process
/// CWD (repo root) — e.g. the hand-written hooks-api crate lives in the
/// consuming repo, outside the generated output. Empty bases (disabled
/// crates) yield an empty path.
pub(super) fn worker_crate_path(base: &str, abs_output: &Path, domain: &str) -> String {
    if base.is_empty() {
        return String::new();
    }
    let base_path = Path::new(base);
    let abs_base = if base_path.is_absolute() {
        base_path.to_path_buf()
    } else {
        std::env::current_dir()
            .expect("current_dir should be accessible")
            .join(base_path)
    };
    let worker_dir = abs_output.join("workers").join(domain);
    pathdiff::diff_paths(&abs_base, &worker_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Path from a worker crate dir to a shared crate whose base is
/// output-anchored (`{output}/{base}`) — the domain-types crate is
/// scaffolded inside the output, and the monolith root Cargo.toml renders
/// the same base manifest-relative. Empty bases yield an empty path.
pub(super) fn output_crate_path(base: &str, abs_output: &Path, domain: &str) -> String {
    if base.is_empty() {
        return String::new();
    }
    let base_path = Path::new(base);
    let abs_base = if base_path.is_absolute() {
        base_path.to_path_buf()
    } else {
        abs_output.join(base_path)
    };
    let worker_dir = abs_output.join("workers").join(domain);
    pathdiff::diff_paths(&abs_base, &worker_dir)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The auth migrations the worker middleware depends on: `0002` (API-key
/// management), `0016` (active organization, #1092) and, in the delegated
/// key modes, `0012` (key kinds, #857). The monolith scaffold emits the
/// same files; workers topology gates that scaffold off, so the worker
/// scaffold owns them here (same numbering, same templates).
pub(super) fn auth_migrations(
    tera: &tera::Tera,
    project: &ProjectConfig,
    output_dir: &std::path::Path,
    grant_schemas: Vec<String>,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    // `0002`: `public.verify_api_key` / `create_api_key` /
    // `log_api_key_usage` and the `api_keys_private` schema.
    let grant_ctx = serde_json::json!({ "grant_schemas": grant_schemas });
    let api_key_migration =
        render_template_with_project(tera, "db/api_key_migration.tera", &grant_ctx, project)?;
    files.push(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join("0002_api_key_management.sql"),
        content: api_key_migration,
    });
    // Issue #1092: the active-organization resolution the worker auth
    // middleware calls (0002 is an applied file).
    files.push(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join(crate::db::ACTIVE_ORG_MIGRATION),
        content: render_template_with_project(
            tera,
            "db/active_org_migration.tera",
            &grant_ctx,
            project,
        )?,
    });
    // Issue #1106: the fast API-key verification the worker auth middleware
    // calls on the cache-disabled binding.
    files.push(GeneratedFile {
        path: crate::db::migrations_root(output_dir).join(crate::db::API_KEY_DIGEST_MIGRATION),
        content: render_template_with_project(
            tera,
            "db/api_key_digest_migration.tera",
            &grant_ctx,
            project,
        )?,
    });
    // Issue #1094: the API-key admin functions the gateway's `/api-keys`
    // and `whoami` call (the monolith scaffold emits the same file).
    if project.workers_gateway_auth_routes_enabled() {
        files.push(GeneratedFile {
            path: crate::db::migrations_root(output_dir).join("0011_api_keys_admin.sql"),
            content: render_template_with_project(
                tera,
                "db/api_key_admin_migration.tera",
                &grant_ctx,
                project,
            )?,
        });
    }
    // Issue #857: the key-kind stamp + delegated-principal resolution
    // ships as its OWN migration (0002 is an applied file), only for the
    // modes that need it — every other mode is byte-identical.
    if project.api_key_authz().mode.has_delegated_keys() {
        let kinds = render_template_with_project(
            tera,
            "db/api_key_kinds_migration.tera",
            &grant_ctx,
            project,
        )?;
        files.push(GeneratedFile {
            path: crate::db::migrations_root(output_dir).join("0012_api_key_kinds.sql"),
            content: kinds,
        });
    }
    Ok(files)
}

/// The gateway's DB-backed platform surface (issues #521, #1094): the lean
/// AppState, the cornucopia client, the error plane, the auth middleware,
/// and — with the auth routes — `auth_routes.rs` + `openapi.rs`.
pub(super) fn gateway_platform_files(
    tera: &tera::Tera,
    config: &DomainConfig,
    project: &ProjectConfig,
    ctx: &WorkerScaffoldContext,
    gateway_dir: &std::path::Path,
    gateway_observability: bool,
) -> Result<Vec<GeneratedFile>> {
    let mut files = Vec::new();
    let gateway_shared_ctx = serde_json::json!({
        "gateway_name": &ctx.gateway_name,
        "worker_name": &ctx.gateway_name,
        "name": "gateway",
        "observability": gateway_observability,
        // The gateway carries no tokio-postgres/deadpool/sea-orm
        // dependencies, so the app error plane skips the SQLSTATE
        // classifier there (issue #828). The catalog handlers only
        // use `AppError`.
        "is_gateway": true,
        "gateway_auth_routes": ctx.gateway_auth_routes,
        "admin_roles": crate::authz::admin_roles(config.rbac.as_ref()),
        "separation_of_duties":
            !crate::separation_of_duties::rules(config.rbac.as_ref()).is_empty(),
    });
    let mut gateway_project = project.clone();
    gateway_project.identity.hooks_api_crate = String::new();

    let gateway_app_state = render_template_with_project(
        tera,
        "scaffold/gateway_app_state.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("app_state.rs"),
        content: gateway_app_state,
    });

    let gateway_db_client = render_template_with_project(
        tera,
        "scaffold/db_client.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("db_client.rs"),
        content: gateway_db_client,
    });

    let gateway_error = render_template_with_project(
        tera,
        "scaffold/error.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("error.rs"),
        content: gateway_error,
    });

    let gateway_middleware = render_template_with_project(
        tera,
        "scaffold/worker_middleware.tera",
        &gateway_shared_ctx,
        &gateway_project,
    )?;
    files.push(GeneratedFile {
        path: gateway_dir.join("src").join("middleware.rs"),
        content: gateway_middleware,
    });

    // Issue #1094: `/auth/*` and `/api-keys` name no domain, so the
    // gateway answers them, with its own OpenAPI document.
    if ctx.gateway_auth_routes {
        let admin_roles = crate::authz::admin_roles(config.rbac.as_ref());
        let routes = render_template_with_project(
            tera,
            "scaffold/gateway_auth_routes.tera",
            &serde_json::json!({
                "admin_roles": admin_roles,
                "separation_rules": crate::separation_of_duties::rules(config.rbac.as_ref()),
                "gateway": true,
            }),
            &gateway_project,
        )?;
        files.push(GeneratedFile {
            path: gateway_dir.join("src").join("auth_routes.rs"),
            content: routes,
        });
        // A plan without `openapi` documents only the gateway's own routes;
        // with it, `crate::scaffold::openapi` emits this module.
        if ctx.openapi_crate.is_none() {
            let openapi = render_template_with_project(
                tera,
                "scaffold/gateway_openapi.tera",
                &gateway_shared_ctx,
                &gateway_project,
            )?;
            files.push(GeneratedFile {
                path: gateway_dir.join("src").join("openapi.rs"),
                content: openapi,
            });
        }
    }
    Ok(files)
}

/// One template rendered with the project into a file.
pub(super) fn rendered<C: Serialize>(
    tera: &tera::Tera,
    project: &ProjectConfig,
    template: &str,
    ctx: &C,
    path: PathBuf,
) -> Result<GeneratedFile> {
    let content = render_template_with_project(tera, template, ctx, project)?;
    Ok(GeneratedFile { path, content })
}

/// The gateway worker crate.
pub(super) fn gateway_crate_files(
    tera: &tera::Tera,
    project: &ProjectConfig,
    ctx: &WorkerScaffoldContext,
    gateway_dir: &Path,
) -> Result<Vec<GeneratedFile>> {
    [
        ("scaffold/gateway_cargo_toml.tera", "Cargo.toml"),
        ("scaffold/worker_build_rs.tera", "build.rs"),
        ("scaffold/gateway_main.tera", "src/main.rs"),
        ("scaffold/gateway_lib.tera", "src/lib.rs"),
        ("scaffold/gateway_cors.tera", "src/cors.rs"),
        ("scaffold/gateway.tera", "src/worker.rs"),
        ("scaffold/gateway_wrangler.tera", "wrangler.toml"),
    ]
    .into_iter()
    .map(|(template, file)| rendered(tera, project, template, ctx, gateway_dir.join(file)))
    .collect()
}

/// One domain's worker crate.
pub(super) fn worker_crate_files(
    tera: &tera::Tera,
    project: &ProjectConfig,
    config: &DomainConfig,
    domain: &WorkerDomain,
    operation_jobs: &[crate::ddd::service_ops::JobTarget],
    base: &Path,
) -> Result<Vec<GeneratedFile>> {
    let render =
        |template: &str, file: &str| rendered(tera, project, template, domain, base.join(file));
    let mut files = vec![
        render("scaffold/worker_cargo_toml.tera", "Cargo.toml")?,
        render("scaffold/worker_build_rs.tera", "build.rs")?,
        render("scaffold/worker_main.tera", "src/main.rs")?,
        render("scaffold/worker_lib.tera", "src/lib.rs")?,
        render("scaffold/worker.tera", "src/worker.rs")?,
        render("scaffold/worker_app_state.tera", "src/app_state.rs")?,
    ];

    // Per-domain webhooks: when enabled, the worker compiles and serves
    // the webhook endpoint/subscription API plus a Queue-backed
    // dispatch/delivery module. These are provider-conditional
    // templates (cornucopia `DbClient`), unlike the monolith's SeaORM
    // `webhook/*.tera` generators which stay byte-identical.
    // The dispatch module is also the drain home for the events
    // plane (issue #505): a worker owning event queues without
    // webhooks still emits it (the wrangler queue blocks stay
    // has_webhooks-gated).
    if (domain.has_webhooks || domain.has_events) && project.is_cornucopia() {
        if domain.has_webhooks {
            files.push(render(
                "webhook/api_endpoints_cornucopia.tera",
                "src/webhook_api.rs",
            )?);
            files.push(render(
                "webhook/api_router_cornucopia.tera",
                "src/webhook_router.rs",
            )?);
        }
        files.push(render(
            "webhook/dispatch_worker.tera",
            "src/webhook_dispatch.rs",
        )?);
    }

    if domain.has_webhooks || domain.has_events || domain.operation_queue.is_some() {
        files.push(crate::scaffold::jobs::module(
            tera,
            project,
            config,
            Some(&domain.name),
            base,
        )?);
    }
    if project.is_cornucopia() {
        // Cornucopia client plumbing: deadpool pool (native) / per-request
        // Hyperdrive client (wasm32) behind a single ClientSource trait.
        files.push(render("scaffold/db_client.tera", "src/db_client.rs")?);
        // Request unit of work (issue #1086).
        files.push(render("scaffold/uow.tera", "src/uow.rs")?);
        if domain.operation_queue.is_some() {
            let targets: Vec<_> = operation_jobs
                .iter()
                .filter(|job| job.domain == domain.name)
                .cloned()
                .collect();
            files.push(crate::scaffold::operation_jobs::module(
                tera,
                project,
                &targets,
                base,
                Some(crate::scaffold::operation_jobs::QUEUE_BINDING),
            )?);
        }

        // Client-generic workflow engine adapter: bridges
        // codegraph_workflow's WorkflowTx/WorkflowClient to the
        // cornucopia client (per-request Hyperdrive client on wasm).
        files.push(render(
            "scaffold/worker_workflow_client.tera",
            "src/workflow_client.rs",
        )?);
    }

    files.push(render("scaffold/error.tera", "src/error.rs")?);
    // Query-string extractor used by generated list handlers
    // (`crate::qs_query::QsQuery`) — reuses the monolith template.
    files.push(render("scaffold/qs_query.tera", "src/qs_query.rs")?);
    // API-key scope enforcement is DB-level (#169): RESTRICTIVE
    // scope_enforced_* RLS policies + the error mapper replace the
    // former per-worker scope guard module.
    files.push(render(
        "scaffold/worker_middleware.tera",
        "src/middleware.rs",
    )?);
    // Shared API metadata type — routed handlers reference
    // `crate::api::meta::Meta`, so each worker crate needs its own
    // copy (same template as the monolith scaffold).
    files.push(render("scaffold/meta.tera", "src/api/meta.rs")?);

    // Hook registry re-export — worker_app_state.rs references
    // `crate::hooks::HookRegistry`; the registry itself lives in the
    // shared hooks-api crate (single source of truth for all domains'
    // lifecycle traits), so each worker re-exports it from there.
    // The handle adapters (issue #509) ride alongside: they adapt
    // the worker's cornucopia DbTx/ClientSource to the hooks
    // crate's persistence-agnostic SPI, so hooks fire in wasm32 too.
    if !project.identity.hooks_api_crate.is_empty() {
        files.push(render(
            "scaffold/worker_hooks_mod.tera",
            "src/hooks/mod.rs",
        )?);
        files.push(render(
            "scaffold/hook_adapters.tera",
            "src/hook_adapters.rs",
        )?);
    }

    files.push(render("scaffold/worker_wrangler.tera", "wrangler.toml")?);
    Ok(files)
}
