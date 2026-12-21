use std::path::Path;

use crate::capabilities::Capability;
use crate::context::GeneratorContext;
use crate::output::{
    generator_base, is_worker_routed_domain_generator, is_worker_routed_entity_generator,
};
use crate::traits::{DomainGenerator, EntityGenerator, GlobalGenerator};
use crate::{
    api, atproto, charts, cli, db, ddd, domain_types, emdash, evt_events, fern, grpc, hooks, ifml,
    integration, media, ops, playwright, scaffold, seed, test, ui, webhook,
};

/// Build the per-entity generator set.
pub(crate) fn build_entity_generators(
    ctx: &GeneratorContext<'_>,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
    worker_base: Option<&Path>,
) -> Vec<Box<dyn EntityGenerator>> {
    let output_dir = ctx.output_dir;
    // Push-covered entity refs (issue #503): the entities whose command
    // module and workflow transition handler carry dispatcher.notify call
    // sites. Empty without extension points — output byte-identical.
    let push_covered: std::collections::HashSet<String> = ctx
        .ext_points
        .map(|ext| {
            ext.points
                .values()
                .filter(|def| {
                    def.directions
                        .contains(&codegraph_ext_points::Direction::Push)
                })
                .flat_map(|def| def.entities.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    // Routed generators (backend Rust source for one domain) get the
    // per-domain worker crate directory; all others stay at the root.
    let base = |name: &str| {
        generator_base(
            output_dir,
            worker_base,
            is_worker_routed_entity_generator(name),
        )
    };
    vec![
        Box::new(
            db::ddl::DdlGenerator::new(base("ddl"))
                .with_dialect(ctx.make_dialect())
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            db::entity::SeaOrmEntityGenerator::new(base("sea_orm_entity"))
                .with_dialect(ctx.make_dialect())
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            db::cornucopia_queries::CornucopiaQueryGenerator::new(base("cornucopia_queries"))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            ddd::cornucopia_repo::CornucopiaRepoGenerator::new(base("cornucopia_repo"))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            ddd::repository::RepositoryTraitGenerator::new(base("repository"))
                .with_parent_candidates(parent_candidates.to_vec())
                // Issue #746: the run's own registry — never the ambient one.
                .with_type_registry(ctx.type_registry().clone()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            ddd::command::CommandGenerator::new(base("command"))
                .with_parent_candidates(parent_candidates.to_vec())
                .with_extension_points(push_covered.clone())
                .with_producer_plans(ctx.producer_plans().cloned()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            ddd::query::QueryGenerator::new(base("query"))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(ddd::event::EventGenerator::new(base("event"))) as Box<dyn EntityGenerator>,
        Box::new(
            ddd::dto::DtoGenerator::new(base("dto"))
                .with_type_registry(ctx.type_registry().clone()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            api::handler::HandlerGenerator::new(base("handler"))
                .with_parent_candidates(parent_candidates.to_vec())
                .with_type_registry(ctx.type_registry().clone())
                // Handler-site eligibility guards (issue #338): the call
                // targets live in the `rules` generator's module, so the
                // flag rides the plan. Plan-less runs never emit the
                // rules module — guards stay off.
                .with_rules_guards(ctx.build_plan.is_some_and(|bp| bp.has_domain_gen("rules")))
                // Producer publishing (issue #820 slice b): the handler
                // passes the events to the command's transactional seam.
                .with_producer_plans(ctx.producer_plans().cloned())
                // Hand-written service-operation bodies (issue #1115).
                .with_manual_ops_dir(ctx.config.manual_ops.dir.as_ref().map(|p| {
                    ctx.domain_config_dir
                        .map(|dir| dir.join(p))
                        .unwrap_or_else(|| p.clone())
                })),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            api::workflow_action::WorkflowActionGenerator::new(base("workflow_action"))
                .with_parent_candidates(parent_candidates.to_vec())
                .with_extension_points(push_covered.clone()),
        ) as Box<dyn EntityGenerator>,
        Box::new(api::media::MediaRouteGenerator::new(base("media_route")))
            as Box<dyn EntityGenerator>,
        Box::new(test::test_gen::TestGenerator::new(base("test"))) as Box<dyn EntityGenerator>,
        Box::new(
            ui::page::UiPageGenerator::new(base("ui-page"))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(ui::form::UiFormGenerator::new(base("ui-form"))) as Box<dyn EntityGenerator>,
        Box::new(ui::cosmos_entity_form::CosmosEntityFormGenerator::new(
            base("ui-form"),
        )) as Box<dyn EntityGenerator>,
        Box::new(
            ui::store::UiStoreGenerator::new(base("ui-store"))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn EntityGenerator>,
        Box::new(
            ui::e2e_test::UiE2eTestGenerator::new(base("ui-e2e-test"))
                .with_parent_candidates(parent_candidates.to_vec())
                // The shared POM kernel is one file per run, so its media
                // upload surface (issue #633) rides a project-level fact:
                // any domain declaring `[media]`. No media ⇒ byte-identical.
                .with_media_declared(ctx.config.domains.values().any(|d| d.media.is_some())),
        ) as Box<dyn EntityGenerator>,
        Box::new(playwright::entity_gen::PlaywrightEntityGenerator::new(
            base("playwright-entity"),
        )) as Box<dyn EntityGenerator>,
        Box::new(ui::descriptor::UiDescriptorGenerator::new(
            base("ui-descriptor"),
            ctx.ui_overrides.clone(),
            ctx.ui_domains.clone(),
        )) as Box<dyn EntityGenerator>,
        // `ui-shell` is retired (issue #897): its top-level route tree
        // collides with the `(app)` group. No run — profiled or plan-less —
        // constructs it (`profile::RETIRED_GENERATORS`).
        Box::new(
            hooks::lifecycle_trait::LifecycleTraitGenerator::new_with_base(
                ctx.hooks_base
                    .map(|b| b.to_path_buf())
                    .unwrap_or_else(|| output_dir.to_path_buf()),
            ),
        ) as Box<dyn EntityGenerator>,
        // domain_types generators: use the provided base override, defaulting to output_dir.
        Box::new(domain_types::dto::DomainTypesDtoGenerator::new_with_base(
            ctx.domain_types_base
                .map(|b| b.to_path_buf())
                .unwrap_or_else(|| output_dir.to_path_buf()),
        )) as Box<dyn EntityGenerator>,
        Box::new(
            domain_types::query_service::QueryServiceGenerator::new_with_base(
                ctx.domain_types_base
                    .map(|b| b.to_path_buf())
                    .unwrap_or_else(|| output_dir.to_path_buf()),
            ),
        ) as Box<dyn EntityGenerator>,
        Box::new(cli::command::CliCommandGenerator::new(base("cli_command")))
            as Box<dyn EntityGenerator>,
        // gRPC entity generators
        Box::new(grpc::proto::GrpcProtoGenerator::new(base("grpc_proto")))
            as Box<dyn EntityGenerator>,
        Box::new(grpc::service::GrpcServiceGenerator::new(base(
            "grpc_service",
        ))) as Box<dyn EntityGenerator>,
        // atproto entity generators
        Box::new(atproto::lexicon_gen::LexiconEmitter::new(base("lexicon")))
            as Box<dyn EntityGenerator>,
        Box::new(atproto::types_gen::AtprotoTypesEmitter::new(base(
            "atproto_types",
        ))) as Box<dyn EntityGenerator>,
        Box::new(atproto::client_gen::AtprotoClientEmitter::new(base(
            "atproto_client",
        ))) as Box<dyn EntityGenerator>,
        Box::new(atproto::xrpc_gen::AtprotoXrpcEmitter::new(base(
            "atproto_xrpc",
        ))) as Box<dyn EntityGenerator>,
    ]
    .into_iter()
    .filter(|generator| ctx.plan_has_entity(generator.name()))
    .filter(|generator| {
        generator
            .supported_targets()
            .map(|targets| targets.contains(&ctx.current_target))
            .unwrap_or(true)
    })
    // Media routes are a MONOLITH surface (issue #703): the emitted module
    // imports `crate::app_state::AppState` and calls
    // `crate::media::session::begin_scoped` — root-crate paths the
    // per-domain worker crates do not carry (`worker_lib.tera` declares no
    // `pub mod media;`, `worker_app_state.tera` has no media slot), so a
    // routed media module is an uncompilable worker. The DELETE handler's
    // media cleanup block carries the matching `!workers` gate; the route
    // tree is gated HERE at the construction site, and the router's media
    // surface is emptied under workers (api/router.rs) so nothing references
    // modules that were never emitted.
    .filter(|generator| !(ctx.workers_topology && generator.name() == "media_route"))
    .collect::<Vec<_>>()
}

/// Build the per-domain generator set.
pub(crate) fn build_domain_generators(
    ctx: &GeneratorContext<'_>,
    parent_candidates: &[codegraph_core::types::ParentCandidate],
    worker_base: Option<&Path>,
) -> Vec<Box<dyn DomainGenerator>> {
    let output_dir = ctx.output_dir;
    // Routed domain generators (backend source for one domain) get the
    // per-domain worker crate directory; all others stay at the root.
    let base = |name: &str| {
        generator_base(
            output_dir,
            worker_base,
            is_worker_routed_domain_generator(name),
        )
    };
    let mut gens: Vec<Box<dyn DomainGenerator>> = vec![
        Box::new(ddd::errors::ErrorGenerator::new(base("errors"))) as Box<dyn DomainGenerator>,
        // Constraint-plane validations (issue #261) — gated by the
        // `rosetta_backend` capability.
        Box::new(ddd::validations::ConditionValidationsGenerator::new(base(
            "condition_validations",
        ))) as Box<dyn DomainGenerator>,
        // Regulatory report scaffolding (issue #265) — gated by the
        // `rosetta_backend` capability.
        Box::new(ddd::regulatory_report::RegulatoryReportGenerator::new(
            base("regulatory_reports"),
        )) as Box<dyn DomainGenerator>,
        // Rosetta function codegen (issue #263) — gated by the
        // `rosetta_backend` capability.
        Box::new(ddd::functions::FunctionsGenerator::new(base("functions")))
            as Box<dyn DomainGenerator>,
        // Rosetta rule codegen (issue #264) — gated by the
        // `rosetta_backend` capability.
        Box::new(ddd::rules::RulesGenerator::new(base("rules"))) as Box<dyn DomainGenerator>,
        // Mox operation codegen (issue #501) — presence-gated: emits only
        // when the graph carries mox operations.
        Box::new(ddd::mox_ops::MoxOpsGenerator::new(
            base("mox_ops"),
            ctx.domain_types_base
                .map(|b| b.to_path_buf())
                .unwrap_or_else(|| output_dir.to_path_buf()),
        )) as Box<dyn DomainGenerator>,
        Box::new(
            api::router::RouterGenerator::new(base("router"))
                .with_atproto(ctx.capabilities.has(Capability::Atproto))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn DomainGenerator>,
        Box::new(
            api::contract::ApiContractGenerator::new(base("api_contract"))
                .with_parent_candidates(parent_candidates.to_vec()),
        ) as Box<dyn DomainGenerator>,
        Box::new(api::links::LinksGenerator::new(base("links"))) as Box<dyn DomainGenerator>,
        // hurl API contract tests (issue #463) — per-entity contracts plus
        // the once-per-run authn/authz suite.
        Box::new(
            api::hurl_contract::HurlContractGenerator::new(base("hurl_contract"))
                // The invariant-denied legs call nothing — they evaluate the
                // AUTHORED expressions against the contract's own bodies —
                // but they only exist when the predicates (and the handler
                // call sites) do: the `rules` plan membership gates them.
                .with_rules_guards(ctx.plan_has_domain("rules"))
                // Issue #1080: the webhook administration contract rides the
                // same mounting decision as the API itself.
                .with_webhooks(webhook_api_mounted(ctx)),
        ) as Box<dyn DomainGenerator>,
        Box::new(ui::domain_layout::UiDomainLayoutGenerator::new(base(
            "ui-domain-layout",
        ))) as Box<dyn DomainGenerator>,
        Box::new(cli::domain::CliDomainGenerator::new(base("cli_domain")))
            as Box<dyn DomainGenerator>,
        // gRPC domain generator
        Box::new(grpc::router::GrpcRouterGenerator::new(base("grpc_router")))
            as Box<dyn DomainGenerator>,
        // atproto domain generators
        Box::new(atproto::appview_gen::AtprotoAppviewEmitter::new(base(
            "atproto_appview",
        ))) as Box<dyn DomainGenerator>,
        Box::new(atproto::xrpc_gen::AtprotoXrpcEmitter::new(base(
            "atproto_xrpc_router",
        ))) as Box<dyn DomainGenerator>,
    ];
    // EmDash plugin packages — only when the profile enables the feature
    // AND the plugins.toml config was loaded by the CLI wrapper.
    if ctx.capabilities.has(Capability::EmDash)
        && let Some(ref plugins) = ctx.emdash_plugins
    {
        gens.push(Box::new(emdash::plugin_gen::EmdashPluginGenerator::new(
            output_dir.to_path_buf(),
            plugins.clone(),
        )) as Box<dyn DomainGenerator>);
    }
    // Binding-driven functions plane (issue #1030): a non-default
    // `[functions]` binding makes the router (`has_functions_http`), the
    // OpenAPI paths, the AppState provider slots and the CLI catalog all
    // reference `functions_api.rs` / `functions/`, read straight from the
    // graph + config. A plan that omits `functions` (or a profile without
    // `rosetta_backend`) would leave those references dangling in a tree
    // that reports 0 errors, so the binding implies the generator. No
    // feature check is needed: bindings only resolve against graph
    // functions, and only Rosetta ingestion creates those.
    let functions_implied = ctx.config.functions.requires_functions_plane();
    gens.into_iter()
        .filter(|generator| {
            ctx.plan_has_domain(generator.name())
                || functions_implied && generator.name() == "functions"
        })
        .collect::<Vec<_>>()
}

/// Build the global generator set: fixed core generators, the topology-
/// dependent scaffold, feature-gated extras, IFML generators per framework,
/// and integration generators when extension points are configured.
pub(crate) fn build_global_generators(ctx: &GeneratorContext<'_>) -> Vec<Box<dyn GlobalGenerator>> {
    let output_dir = ctx.output_dir;
    // Push-covered entity refs ("domain.table") — the entities whose command
    // layer carries notify call sites (issue #503). Pull-only points never
    // notify. Derived once here: the dispatcher module emission, the worker
    // scaffold's per-domain dispatch gating (#553), and the command-plane
    // injection all consume the SAME set.
    let push_covered: std::collections::HashSet<String> = ctx
        .ext_points
        .map(|ext| {
            ext.points
                .values()
                .filter(|def| {
                    def.directions
                        .contains(&codegraph_ext_points::Direction::Push)
                })
                .flat_map(|def| def.entities.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    // The domains owning at least one push-covered entity — each one's
    // worker crate carries the dispatcher module (issue #553).
    let push_covered_domains: std::collections::HashSet<String> = push_covered
        .iter()
        .filter_map(|entity| entity.split('.').next().map(str::to_string))
        .collect();
    let mut global_gens: Vec<Box<dyn GlobalGenerator>> = vec![
        Box::new(
            db::basejump_setup::BasejumpSetupGenerator::new(output_dir)
                .with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(
            db::event_trigger::PgmqSetupGenerator::new(output_dir).with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(
            db::label_setup::LabelSetupGenerator::new(output_dir).with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(
            db::service_tables::ServiceTablesGenerator::new(output_dir)
                .with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(
            db::platform_schema::PlatformSchemaGenerator::new(output_dir)
                .with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(
            db::platform_grants::PlatformGrantsGenerator::new(output_dir)
                .with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(
            db::workflow_seed::WorkflowSeedGenerator::new(output_dir)
                .with_dialect(ctx.make_dialect()),
        ) as Box<dyn GlobalGenerator>,
        Box::new(db::cornucopia_config::CornucopiaConfigGenerator::new(
            output_dir,
        )) as Box<dyn GlobalGenerator>,
        Box::new(api::openapi::OpenApiGenerator::new(output_dir)) as Box<dyn GlobalGenerator>,
        Box::new(api::contract::ApiContractIndexGenerator::new(output_dir))
            as Box<dyn GlobalGenerator>,
    ];

    // The monolith scaffold (src/main.rs, src/server.rs, root Cargo.toml,
    // etc.) is gated off in workers topology: the workers scaffold generators
    // (step 3) own the per-domain worker crate and gateway scaffolds plus the
    // workspace Cargo.toml, and a root-level monolith Cargo.toml / src/ would
    // collide with them.  In monolith topology it keeps its original position
    // in the generator list so monolith output stays byte-identical.
    if ctx.workers_topology {
        global_gens.push(Box::new(
            scaffold::worker::WorkerScaffoldGenerator::new(output_dir)
                .with_push_covered_domains(push_covered_domains.clone()),
        ) as Box<dyn GlobalGenerator>);
    } else {
        global_gens.push(Box::new(
            scaffold::generator::ScaffoldGenerator::new(
                output_dir,
                ctx.capabilities.has(Capability::Webhooks),
                ctx.capabilities.has(Capability::Reports),
                ctx.capabilities.has(Capability::Grpc),
                ctx.capabilities.has(Capability::Atproto),
                ctx.capabilities.has(Capability::Cli),
                ctx.capabilities.has(Capability::TestGen),
                ctx.capabilities.has(Capability::Fern),
                ctx.capabilities.has(Capability::AuthRateLimit),
                ctx.capabilities.has(Capability::AdminCli),
                ctx.capabilities.has(Capability::Labels),
                &ctx.migration_strategy,
            )
            .with_seed(ctx.capabilities.has(Capability::Seed)),
        ) as Box<dyn GlobalGenerator>);
    }

    global_gens.push(Box::new(ui::scaffold::UiScaffoldGenerator::new(
        output_dir,
        ctx.ext_points.is_some(),
        ctx.capabilities.has(Capability::Webhooks),
    )) as Box<dyn GlobalGenerator>);
    global_gens
        .push(Box::new(ui::types::UiTypeGenerator::new(output_dir)) as Box<dyn GlobalGenerator>);
    // One testid vocabulary (issue #468 W3): emits `ui/src/lib/testids.js`
    // + `testids.d.ts` when the `testid_module` feature is on (the
    // generator itself warns and emits nothing otherwise). Plan-filtered
    // like the other globals.
    global_gens.push(
        Box::new(ui::testids_gen::UiTestidsGenerator::new(output_dir)) as Box<dyn GlobalGenerator>,
    );
    global_gens.push(Box::new(ui::codelist::UiCodelistGenerator::new(
        output_dir,
        ctx.schema_base_dir,
    )) as Box<dyn GlobalGenerator>);
    // Modeled charts (issue #577): the `ui_charts` capability renders the
    // graph's ChartDefinition nodes as routes. Presence-gated internally
    // (no charts ⇒ zero files).
    global_gens.push(Box::new(
        charts::UiChartsGenerator::new(output_dir).with_mappings(ctx.ifml_components.cloned()),
    ) as Box<dyn GlobalGenerator>);
    global_gens.push(
        Box::new(hooks::registry::HookRegistryGenerator::new_with_base(
            ctx.hooks_base
                .map(|b| b.to_path_buf())
                .unwrap_or_else(|| output_dir.to_path_buf()),
        )) as Box<dyn GlobalGenerator>,
    );
    global_gens.push(Box::new(
        domain_types::scaffold::DomainTypesScaffoldGenerator::new_with_base(
            ctx.domain_types_base
                .map(|b| b.to_path_buf())
                .unwrap_or_else(|| output_dir.to_path_buf()),
        ),
    ) as Box<dyn GlobalGenerator>);
    // Modeled DTO boundaries (DD3, issue #667) — presence-gated on the graph:
    // no `dto` designs ⇒ no files. Implied by `domain_types_scaffold`
    // (issue #979): the scaffold declares `pub mod dto;` from the graph alone,
    // so a profile that predates this generator must not drop it (E0583).
    let dto_boundaries_implied = match ctx.build_plan {
        Some(bp) => {
            !bp.has_global_gen("dto_boundaries") && bp.has_global_gen("domain_types_scaffold")
        }
        None => false,
    };
    global_gens.push(Box::new(
        ddd::dto_boundaries::DddDtoBoundariesGenerator::new_with_base(
            ctx.domain_types_base
                .map(|b| b.to_path_buf())
                .unwrap_or_else(|| output_dir.to_path_buf()),
        )
        .implied(dto_boundaries_implied),
    ) as Box<dyn GlobalGenerator>);
    // The modeled commands (issue #995) mount in the scaffold's `main.rs`
    // only when the plan also runs the `cli_commands` generator.
    let cli_commands = ctx.plan_has_global("cli_commands");
    global_gens.push(Box::new(
        cli::scaffold::CliScaffoldGenerator::new(output_dir).with_modeled_commands(cli_commands),
    ) as Box<dyn GlobalGenerator>);
    global_gens.push(
        Box::new(cli::modeled::generator::CliModeledCommandsGenerator::new(
            output_dir,
        )) as Box<dyn GlobalGenerator>,
    );
    global_gens.push(Box::new(
        db::report_view::ReportViewGenerator::new(output_dir)
            .with_reports_dir(ctx.domain_config_dir)
            .with_dialect(ctx.make_dialect()),
    ) as Box<dyn GlobalGenerator>);
    global_gens.push(Box::new(
        db::seed::SeedDataGenerator::new(output_dir, ctx.seed_config.map(|p| p.to_path_buf()))
            .with_dialect(ctx.make_dialect()),
    ) as Box<dyn GlobalGenerator>);
    global_gens.push(
        Box::new(playwright::global_gen::PlaywrightGlobalGenerator::new(
            output_dir,
        )) as Box<dyn GlobalGenerator>,
    );
    global_gens.push(
        Box::new(webhook::dispatch::WebhookDispatchGenerator::new(output_dir))
            as Box<dyn GlobalGenerator>,
    );
    global_gens.push(
        Box::new(webhook::endpoint_api::WebhookEndpointApiGenerator::new(
            output_dir,
        )) as Box<dyn GlobalGenerator>,
    );
    // Typed event emission + subscriptions (issues #454/#455): the
    // generator itself gates on the architecture — no `.evt` input emits
    // zero files — so it registers unconditionally. Under the workers
    // topology the plane routes into the owning worker crates (issue
    // #505) instead of the output root.
    global_gens.push(Box::new(
        evt_events::EvtEventsGenerator::new(output_dir)
            .with_workers_topology(ctx.workers_topology)
            .with_producer_report(ctx.producer_report().cloned())
            .with_event_handlers(ctx.config.events.handlers.as_ref().map(|p| {
                ctx.domain_config_dir
                    .map(|dir| dir.join(p))
                    .unwrap_or_else(|| p.clone())
            })),
    ) as Box<dyn GlobalGenerator>);
    // Media storage seam (issue #625 PR-A): `[media]` config is the flag,
    // not the generator list — presence-gated inside, so it registers
    // unconditionally and runs on every plan (the functions_sql precedent).
    global_gens
        .push(Box::new(media::MediaStorageGenerator::new(output_dir)) as Box<dyn GlobalGenerator>);
    // Machine kernel (issue #815): the compiled artifact's `machine_ir`
    // blobs are the flag, not the generator list — presence-gated inside
    // (no machine ⇒ zero files), so it registers unconditionally and runs
    // on every plan (the media_storage precedent). Home: the domain-types
    // crate (sea_orm-free, wasm32-safe, both topologies reach it).
    global_gens.push(
        Box::new(crate::machines::MachineKernelGenerator::new_with_base(
            ctx.domain_types_base
                .map(|b| b.to_path_buf())
                .unwrap_or_else(|| output_dir.to_path_buf()),
        )) as Box<dyn GlobalGenerator>,
    );
    // Embedded CMMN case runtime (issue #873, epic #872 C1): the compiled
    // `.cmmn` artifacts' engine definitions embedded in the app + the
    // Postgres case store. Presence-gated inside (no case models ⇒ zero
    // files), so it registers unconditionally. The deployment projection
    // (issue #878, C6) runs the engine in-host; the workers topology (the
    // edge) is a named pre-generation REFUSAL. The committed cases lock
    // (issue #881) lives in the domains.toml directory.
    global_gens.push(Box::new(
        crate::cases::CaseRuntimeGenerator::new_with_base(
            output_dir.to_path_buf(),
            ctx.workers_topology,
        )
        .with_lock_dir(ctx.domain_config_dir),
    ) as Box<dyn GlobalGenerator>);
    // Demo-data seed module + CLI (opt-in via the `seed_provision` capability).
    if ctx.capabilities.has(Capability::Seed) {
        global_gens.push(
            Box::new(seed::provision::SeedProvisionGenerator::new(output_dir))
                as Box<dyn GlobalGenerator>,
        );
    }
    // gRPC global generator
    global_gens.push(
        Box::new(grpc::scaffold::GrpcScaffoldGenerator::new(output_dir))
            as Box<dyn GlobalGenerator>,
    );
    // Policy-driven RLS from the actor policy graph (issue #219) — gated by
    // the `rls_from_policy` capability (Postgres only; sqlite is a no-op).
    global_gens.push(Box::new(
        db::policy_rls::PolicyRlsGenerator::new(output_dir).with_dialect(ctx.make_dialect()),
    ) as Box<dyn GlobalGenerator>);
    // Actor capabilities gate the entity's CRUD writes in the database
    // (issue #1080). Presence-gated inside (no class-bound capability ⇒ no
    // file); runs on every plan that emits the DDL it attaches to.
    global_gens.push(Box::new(
        db::capability_write_rls::CapabilityWriteRlsGenerator::new(output_dir)
            .with_dialect(ctx.make_dialect()),
    ) as Box<dyn GlobalGenerator>);
    // Public-operations RLS + route gating (issue #279) — gated by the
    // `public_operations_rls` capability (Postgres only; sqlite no-op).
    global_gens.push(Box::new(
        db::public_operations_rls::PublicOperationsRlsGenerator::new(output_dir)
            .with_dialect(ctx.make_dialect()),
    ) as Box<dyn GlobalGenerator>);
    // SQL-bound function migration (issue #450): the generator itself
    // gates on the `[functions]` bindings — no `implementation = "sql"`
    // entry emits zero files — so it registers unconditionally (the
    // binding is the flag; the evt_events precedent). Postgres only.
    global_gens.push(
        Box::new(ddd::functions_sql::FunctionsSqlGenerator::new(output_dir))
            as Box<dyn GlobalGenerator>,
    );
    // atproto global generators
    global_gens.push(Box::new(atproto::scaffold_gen::LexiconScaffoldEmitter::new(
        output_dir,
    )) as Box<dyn GlobalGenerator>);
    global_gens.push(
        Box::new(atproto::client_gen::AtprotoClientScaffoldEmitter::new(
            output_dir,
        )) as Box<dyn GlobalGenerator>,
    );
    global_gens.push(Box::new(atproto::identity_gen::AtprotoIdentityEmitter::new(
        output_dir,
    )) as Box<dyn GlobalGenerator>);
    global_gens.push(
        Box::new(atproto::types_gen::GeneratedTypesEmitter::new(output_dir))
            as Box<dyn GlobalGenerator>,
    );
    global_gens.push(
        Box::new(atproto::xrpc_merge_gen::AtprotoXrpcMergeEmitter::new(
            output_dir,
        )) as Box<dyn GlobalGenerator>,
    );
    // Fern SDK config generator
    global_gens
        .push(Box::new(fern::config::FernConfigGenerator::new(output_dir))
            as Box<dyn GlobalGenerator>);
    // EmDash plugin family scaffold — only when the profile enables the
    // feature AND the plugins.toml config was loaded by the CLI wrapper.
    if ctx.capabilities.has(Capability::EmDash)
        && let Some(ref plugins) = ctx.emdash_plugins
    {
        global_gens.push(
            Box::new(emdash::scaffold_gen::EmdashPluginScaffoldGenerator::new(
                output_dir.to_path_buf(),
                plugins.clone(),
            )) as Box<dyn GlobalGenerator>,
        );
    }
    // ops harness manifest + testkit crate
    global_gens.push(Box::new(
        ops::OpsManifestGenerator::new(
            output_dir,
            ctx.capabilities.has(Capability::Cli),
            ctx.capabilities.has(Capability::Ui),
            ctx.capabilities.has(Capability::AdminCli),
            ctx.capabilities.has(Capability::Grpc),
        )
        // The [hurl] manifest section rides the hurl_contract generator
        // (issue #463): emit it exactly when that generator is in the plan.
        .with_hurl_contracts(ctx.plan_has_domain("hurl_contract"))
        // Workers topology: seed the manifest's `[workers]` plan.
        .with_workers(ctx.workers_topology)
        .with_workers_plan(ctx.profile_name),
    ) as Box<dyn GlobalGenerator>);

    // .evt inputs imply the events module: the graph-driven scaffold gate
    // (`has_events`) declares `pub mod events;` whenever the architecture is
    // non-empty, so a profile that predates `evt_events` (init templates
    // before #456) must not silently drop the generator — the generated lib
    // would declare a module with no files (E0583). Implied beats omitted.
    let evt_events_implied = match ctx.build_plan {
        Some(bp) => !bp.has_global_gen("evt_events"),
        None => false,
    };

    let mut global_gens: Vec<Box<dyn GlobalGenerator>> = global_gens
        .into_iter()
        .filter(|generator| {
            // The workers topology swap (above) replaces the monolith
            // scaffold with the per-worker scaffold + gateway — the plan may
            // gate it under either spelling: the profile-facing "scaffold"
            // (profiles.toml lists the monolith name) or the explicit
            // "worker_scaffold".
            if ctx.workers_topology && generator.name() == "worker_scaffold" {
                ctx.plan_has_global("worker_scaffold") || ctx.plan_has_global("scaffold")
            } else {
                // Binding-driven function planes (issue #450): the
                // `[functions]` table is the flag, not the generator list —
                // presence-gated inside, so they run on every plan. An
                // event-exposed function also implies `webhook_dispatch`
                // (the drain home its consumers dispatch through) even on
                // a plan that omits it — the spawn without the module
                // would be E0433.
                let function_event_bindings = ctx.config.functions.iter().any(|(_, binding)| {
                    binding.exposure == codegraph_config::FunctionExposure::Event
                });
                generator.name() == "evt_events" && evt_events_implied
                    || generator.name() == "dto_boundaries" && dto_boundaries_implied
                    || generator.name() == "functions_sql"
                    || generator.name() == "media_storage"
                    || generator.name() == "machine_kernel"
                    || generator.name() == "capability_write_rls" && ctx.plan_has_entity("ddl")
                    || generator.name() == "case_runtime"
                    || generator.name() == "webhook_dispatch" && function_event_bindings
                    || { ctx.plan_has_global(generator.name()) }
            }
        })
        .filter(|generator| {
            generator
                .supported_targets()
                .map(|targets| targets.contains(&ctx.current_target))
                .unwrap_or(true)
        })
        .collect::<Vec<_>>();

    // Add IFML generators per framework
    let ifml_frameworks = if ctx.ifml_frameworks.is_empty() {
        vec!["svelte".to_string()]
    } else {
        ctx.ifml_frameworks.clone()
    };
    for fw in &ifml_frameworks {
        // Issue #468 W1b: integrated mode — when the SAME plan builds the
        // entity ui app (`ui_scaffold`/`ui_page`) AND the IFML route
        // generator for svelte, the IFML artifacts land INSIDE the ui tree
        // (`ui/`) so one app and one playwright run cover entity CRUD and
        // the modeled views. Standalone plans (ifml-only profiles, plan-less
        // runs, non-svelte frameworks) keep the disjoint `{fw}/` tree.
        let integrated = ifml_integrated(ctx, fw);
        let fw_output = if integrated {
            output_dir.join("ui")
        } else {
            output_dir.join(fw)
        };
        if ctx.build_plan.is_none() || ctx.plan_has_global(&format!("ifml_skeleton_{}", fw)) {
            // If-absent emission: inside an existing ui tree every skeleton
            // file is already scaffolded, so this is a no-op; in an ifml-only
            // plan it still builds the standalone SvelteKit skeleton.
            let mut skeleton = ifml::skeleton::IfmlSkeletonGenerator::new(&fw_output, fw);
            if integrated {
                // The hydration layout is group-scoped: a ROOT layout inside
                // the entity ui tree would wrap the `(app)` routes.
                skeleton = skeleton.with_route_root(ifml::route_generator::ROUTE_GROUP);
            }
            global_gens.push(Box::new(skeleton) as Box<dyn GlobalGenerator>);
        }
        if ctx.build_plan.is_none() || ctx.plan_has_global(&format!("ifml_route_{}", fw)) {
            let mut route_gen = ifml::route_generator::IfmlRouteGenerator::new(&fw_output, fw)
                .with_mappings(ctx.ifml_components.cloned());
            if integrated {
                // Route group: sibling of the entity `(app)`/`(auth)` groups,
                // so the entity auth-guard layout does not wrap views — views
                // gate themselves via their +page.ts guards.
                route_gen = route_gen.with_route_root(ifml::route_generator::ROUTE_GROUP);
            }
            global_gens.push(Box::new(route_gen) as Box<dyn GlobalGenerator>);
        }
        if ctx.build_plan.is_none() || ctx.plan_has_global(&format!("ifml_navigation_{}", fw)) {
            global_gens.push(
                Box::new(ifml::navigation_generator::IfmlNavigationGenerator::new(
                    &fw_output, fw,
                )) as Box<dyn GlobalGenerator>,
            );
        }
        if ctx.build_plan.is_none() || ctx.plan_has_global(&format!("ifml_e2e_test_{}", fw)) {
            let mut e2e_gen = ifml::e2e_test::IfmlE2eTestGenerator::new(&fw_output, fw)
                .with_mappings(ctx.ifml_components.cloned())
                .with_dto_casing(match ctx.build_plan {
                    // The fixture POST bodies must match the DTOs' serde
                    // key contract (deny_unknown_fields, #539).
                    Some(plan) => {
                        crate::project_config::DtoKeyCasing::from_config(&plan.dto_key_casing)
                    }
                    None => crate::project_config::DtoKeyCasing::default(),
                })
                .with_api_key_authz(
                    ctx.build_plan
                        .map(|plan| plan.api_key_authz)
                        .unwrap_or_default(),
                );
            if integrated {
                // Specs/journeys/bootstrap move under ui/tests/ifml (support
                // under ui/tests/ifml/support) so they never collide with the
                // entity suite's tests/e2e tree.
                e2e_gen = e2e_gen.with_integration();
            }
            global_gens.push(Box::new(e2e_gen) as Box<dyn GlobalGenerator>);
        }
    }

    if let Some(ext) = ctx.ext_points {
        // Under workers topology each covered domain's worker crate gets a
        // local copy of the dispatcher module (the covered-domain set is the
        // one derived at the top of this function — issue #553).
        let worker_domains: Vec<String> = if ctx.workers_topology {
            let mut domains: Vec<String> = push_covered_domains.iter().cloned().collect();
            domains.sort();
            domains
        } else {
            Vec::new()
        };
        let integration_gens: [Box<dyn GlobalGenerator>; 4] = [
            Box::new(
                integration::tables::IntegrationTablesGenerator::new(output_dir, ext.clone())
                    .with_manifests(ctx.integration_manifests),
            ),
            Box::new(integration::config::IntegrationConfigGenerator::new(
                output_dir,
                ext.clone(),
            )),
            Box::new(
                integration::dispatch::IntegrationDispatchGenerator::new(output_dir)
                    .with_worker_domains(worker_domains),
            ),
            Box::new(integration::catalog::IntegrationCatalogGenerator::new(
                output_dir,
            )),
        ];
        for generator in integration_gens {
            if ctx.plan_has_global(generator.name()) {
                global_gens.push(generator);
            }
        }
    }

    global_gens
}

/// Integrated IFML mode (issue #468 W1b): the build plan carries BOTH the
/// entity ui app generators (`ui_scaffold` global or `ui_page` entity) AND
/// the `ifml_route_{fw}` generator for the framework. Svelte only — the
/// route-group layout is a SvelteKit device. Plan-less runs never integrate
/// (there is no plan promising the ui app), and the plan-less `ifml_generate`
/// path never reaches here anyway.
/// Whether the run serves the webhook administration API at
/// `/api/{version}/webhooks` (issue #1080): the monolith mounts it with the
/// webhook plane; under workers a domain declaring `webhooks = true` hosts it
/// and the gateway forwards the path there.
fn webhook_api_mounted(ctx: &GeneratorContext<'_>) -> bool {
    if ctx.workers_topology {
        !ctx.config.domains.contains_key("webhooks")
            && ctx.config.domains.values().any(|d| d.webhooks_or(false))
    } else {
        ctx.capabilities.has(Capability::Webhooks) && ctx.plan_has_global("webhook_endpoint_api")
    }
}

fn ifml_integrated(ctx: &GeneratorContext<'_>, fw: &str) -> bool {
    if fw != "svelte" {
        return false;
    }
    match ctx.build_plan {
        Some(bp) => {
            (bp.has_global_gen("ui_scaffold") || bp.has_entity_gen("ui_page"))
                && bp.has_global_gen(&format!("ifml_route_{fw}"))
        }
        None => false,
    }
}

#[cfg(test)]
mod charts_capability_audit {
    use super::*;
    use crate::context::build_generator_context;
    use crate::db::dialect::DatabaseTarget;
    use crate::profile::GeneratorKind;
    use crate::profile::capabilities::base_capabilities;
    use crate::profile::{BuildPlan, DependencyStrategy, DeploymentTopology, PersistenceProvider};
    use crate::project_config::{GeneratorOpts, ProjectConfig};
    use codegraph_config::{DomainConfig, UiDomainConfig, UiOverrideConfig};
    use codegraph_core::mock::MockEngine;

    /// The #577 class-killer: every Global capability `base_capabilities()`
    /// declares MUST have a construction site in `build_global_generators`.
    /// A listed-but-never-built generator is silent dead wiring — the
    /// capability list lies. (Issue #577: `ui_orgchart` shipped for months
    /// with zero construction and zero warning.)
    ///
    /// The context is MAXIMAL: a plan listing every Global capability name
    /// (so the plan filter never drops a built generator) plus every config
    /// input a conditional constructor reads (extension points, emdash
    /// plugins, topology union across monolith AND workers).
    #[tokio::test]
    async fn every_global_capability_has_a_registry_constructor() {
        let engine = MockEngine::new();
        let config: DomainConfig = toml::from_str(
            "[defaults]\noperations = []\n\n[domains.common]\nlabel = \"Common\"\nschema_dir = \"common\"\npostgres_schema = \"common\"\n",
        )
        .expect("minimal config");
        let tera = crate::template_engine::create_tera_with_overrides(&[]).expect("tera");
        let out = tempfile::tempdir().expect("tempdir");
        let project = ProjectConfig::default();

        let caps = base_capabilities();
        // VERBATIM capability spellings — exactly what a profile lists
        // (issue #859: feeding both spellings hid that a hyphenated profile
        // entry never matched the run-path lookup).
        let names_of = |kind: GeneratorKind| -> Vec<String> {
            caps.values()
                .filter(|c| c.kind == kind)
                .map(|c| c.name.clone())
                .collect()
        };
        let global_names = names_of(GeneratorKind::Global);
        let entity_names = names_of(GeneratorKind::Entity);
        let domain_names = names_of(GeneratorKind::Domain);

        let ext_points: codegraph_ext_points::ExtensionPointsConfig =
            toml::from_str("").expect("empty ext points");
        let emdash_plugins = crate::emdash::EmdashPluginsConfig::default();

        let make_plan = |topology: DeploymentTopology| BuildPlan {
            entity_generators: entity_names.clone(),
            domain_generators: domain_names.clone(),
            global_generators: global_names.clone(),
            post_gen_scripts: Vec::new(),
            ifml_frameworks: Vec::new(),
            template_pack_path: None,
            database_target: DatabaseTarget::Postgres,
            has_atproto: true,
            atproto_tenancy: "shared_pds".to_string(),
            has_fern: true,
            fern_sdk_languages: vec!["typescript".to_string()],
            has_emdash: true,
            persistence_provider: PersistenceProvider::SeaOrm,
            dto_key_casing: "snake".to_string(),
            deployment_topology: topology,
            dependency_strategy: DependencyStrategy::Rev,
            event_envelope: crate::events::EnvelopeVariant::Native,
            events_transport: crate::events::EventsTransport::Pgmq,
            api_key_authz: crate::profile::ApiKeyAuthz::default(),
            event_idempotency: false,
            auth_api_routes: true,
            db_pipelining: true,
            db_statement_functions: false,
            case_workflows_preview: false,
            case_workflows_runtime: crate::profile::CaseWorkflowsRuntime::Compiled,
            event_archive: false,
            events_producer: false,
            namespace_layout: false,
            ux_rules: false,
            ifml_e2e_auth: false,
            ifml_remote_functions: false,
            entity_remote_functions: false,
            entity_form: false,
            ui_live_queries: false,
            ifml_tanstack_forms: false,
            testid_module: false,
            structural_gates: false,
            expr_ir: false,
            public_operations_rls: false,
            features: toml::Table::new(),
        };

        let mut built: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut built_entity: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut built_domain: std::collections::HashSet<String> = std::collections::HashSet::new();
        for topology in [DeploymentTopology::Monolith, DeploymentTopology::Workers] {
            let plan = make_plan(topology);
            let opts = GeneratorOpts {
                db: &engine,
                config: &config,
                output_dir: out.path(),
                tera: &tera,
                ui_overrides: &UiOverrideConfig::default(),
                ui_domains: &UiDomainConfig::default(),
                schema_base_dir: out.path(),
                seed_config: None,
                domain_types_base: None,
                hooks_base: None,
                ext_points: Some(&ext_points),
                integration_manifests: None,
                build_plan: Some(&plan),
                profile_name: "default",
                ifml_frameworks: Vec::new(),
                ifml_components: None,
                ux_rules: None,
                project_config: None,
                emdash_plugins: Some(emdash_plugins.clone()),
                domain_config_dir: None,
            };
            let ctx = build_generator_context(opts, &project).await.expect("ctx");
            built.extend(
                build_global_generators(&ctx)
                    .iter()
                    .map(|g| g.name().replace('-', "_")),
            );
            built_entity.extend(
                build_entity_generators(&ctx, &[], None)
                    .iter()
                    .map(|g| g.name().replace('-', "_")),
            );
            built_domain.extend(
                build_domain_generators(&ctx, &[], None)
                    .iter()
                    .map(|g| g.name().replace('-', "_")),
            );
        }

        // Capabilities whose generators are constructed OUTSIDE the
        // registry builders, independent of the plan filter.
        const BUILT_ELSEWHERE: &[&str] = &[
            // `pipeline.rs::run_codelist_generators` runs every codelist
            // generator unconditionally (codelists are not entities).
            "codelist",
        ];
        // Retired capabilities (issue #897) are deliberately never built.
        let retired = |name: &str| crate::profile::retired_generator_reason(name).is_some();
        let missing_of = |kind: GeneratorKind, built: &std::collections::HashSet<String>| {
            caps.values()
                .filter(|c| c.kind == kind && !built.contains(&c.name.replace('-', "_")))
                .filter(|c| !BUILT_ELSEWHERE.contains(&c.name.as_str()))
                .filter(|c| !retired(&c.name))
                .map(|c| c.name.clone())
                .collect::<std::collections::BTreeSet<_>>()
        };
        let missing = missing_of(GeneratorKind::Global, &built);
        assert!(
            missing.is_empty(),
            "Global capabilities with NO registry constructor (the #577 \
             class — the capability list lies): {missing:?}"
        );
        // Issue #859: a plan listing an Entity/Domain capability by its
        // verbatim (possibly hyphenated) name must actually run it.
        let missing = missing_of(GeneratorKind::Entity, &built_entity);
        assert!(
            missing.is_empty(),
            "Entity capabilities a verbatim plan entry never runs (the #859 \
             class): {missing:?}"
        );
        let missing = missing_of(GeneratorKind::Domain, &built_domain);
        assert!(
            missing.is_empty(),
            "Domain capabilities a verbatim plan entry never runs (the #859 \
             class): {missing:?}"
        );
    }
}

#[cfg(test)]
mod type_registry_wiring {
    //! Issue #746 F3: the registry-consuming generators the REGISTRY builds
    //! must use the run's handle, not the ambient fallback. If any
    //! `.with_type_registry(...)` wiring is deleted, the per-run handle never
    //! observes the generator's registrations and this node-free test fails
    //! (instead of only the slow ignored compile gate).

    use std::path::Path;

    use codegraph_config::{DomainConfig, UiDomainConfig, UiOverrideConfig};
    use codegraph_core::mock::MockEngine;
    use codegraph_core::types::{PropertyNode, SchemaNode};
    use codegraph_type_contracts::RefClassificationKind;

    use super::*;
    use crate::context::build_generator_context;
    use crate::project_config::{GeneratorOpts, ProjectConfig};
    use crate::traits::EntityGeneratorKind;

    fn candidate_schema() -> SchemaNode {
        SchemaNode {
            schema_id: "library/CandidateType".to_string(),
            title: "CandidateType".to_string(),
            description: None,
            schema_type: "object".to_string(),
            classification: "entity".to_string(),
            domain: Some("library".to_string()),
            namespace: None,
            rel_path: "library/CandidateType.json".to_string(),
            name: "Candidate".to_string(),
            table_name: None,
            api_path_segment: "candidates".to_string(),
            parent_schema: None,
            is_entity: true,
            is_codelist: false,
            is_primitive_wrapper: false,
            has_all_of: false,
            has_one_of: false,
            has_any_of: false,
            has_definitions: false,
            custom_annotations: Default::default(),
            access: None,
            annotations: None,
        }
    }

    fn name_prop() -> PropertyNode {
        PropertyNode {
            name: "name".to_string(),
            prop_type: "string".to_string(),
            description: None,
            format: None,
            is_required: true,
            is_nullable: false,
            is_id: false,
            is_array: false,
            min_items: None,
            max_items: None,
            pattern: None,
            min_length: None,
            max_length: None,
            minimum: None,
            maximum: None,
            examples: vec![],
            render_strategy: "primitive".to_string(),
            ref_target: None,
            classification: None,
            projection: None,
            classification_kind: Some(RefClassificationKind::PrimitiveWrapper),
            type_expr: None,
            logical_type: codegraph_type_contracts::TypeExpr::from_legacy_spelling(
                "TEXT", "String",
            ),
            stores_key: false,
            open_end: false,
            ui_override_detail: None,
            ui_override_list_cell: None,
            ui_override_form: None,
            ui_override_inline: None,
            collection: Default::default(),
        }
    }

    /// The title is GRAPH-DISCOVERED only (no `entities` entry), so the
    /// context pre-registers nothing — every resolved name below can only
    /// come from the generator's own registrations on the run's handle.
    #[tokio::test]
    async fn entity_generators_write_to_the_context_type_registry() {
        let engine = MockEngine::builder()
            .with_schema(candidate_schema())
            .with_properties("CandidateType", vec![name_prop()])
            .build();
        let config: DomainConfig = toml::from_str(
            "[domains.library]\nlabel = \"Library\"\nschema_dir = \"schemas/library\"\npostgres_schema = \"library\"\n",
        )
        .expect("config parses");
        let tera = crate::template_engine::create_tera_with_overrides(&[]).expect("tera");
        let out = tempfile::tempdir().expect("tempdir");
        let ui_overrides = UiOverrideConfig::default();
        let ui_domains = UiDomainConfig::default();
        let project = ProjectConfig::default();

        let ctx = build_generator_context(
            GeneratorOpts {
                db: &engine,
                config: &config,
                output_dir: out.path(),
                tera: &tera,
                ui_overrides: &ui_overrides,
                ui_domains: &ui_domains,
                schema_base_dir: Path::new(""),
                seed_config: None,
                domain_types_base: None,
                hooks_base: None,
                ext_points: None,
                integration_manifests: None,
                build_plan: None,
                profile_name: "default",
                ifml_frameworks: Vec::new(),
                ifml_components: None,
                ux_rules: None,
                project_config: None,
                emdash_plugins: None,
                domain_config_dir: None,
            },
            &project,
        )
        .await
        .expect("context builds");

        assert!(
            ctx.type_registry()
                .resolve_imports(&["CandidateResponse".to_string()], &[])
                .is_empty(),
            "the fixture must start with nothing pre-registered for a graph-discovered title"
        );

        let generators = build_entity_generators(&ctx, &[], None);
        let dto = generators
            .iter()
            .find(|g| g.kind() == EntityGeneratorKind::Dto)
            .expect("the registry builds a DTO generator");
        dto.generate(
            ctx.db(),
            "CandidateType",
            "library",
            ctx.config,
            ctx.tera,
            ctx.project,
        )
        .await
        .expect("dto generation succeeds");

        assert_eq!(
            ctx.type_registry()
                .resolve_imports(&["CandidateResponse".to_string()], &[]),
            vec![
                "use crate::domain::library::candidate::dto_response::CandidateResponse;"
                    .to_string()
            ],
            "the DTO generator must register into the context's per-run handle"
        );
        assert!(ctx.type_registry().conflict_messages().is_empty());
    }
}
