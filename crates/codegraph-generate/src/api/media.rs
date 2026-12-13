//! The media route family (issue #625 PR-C — the dormant plane revived).
//!
//! Plan-driven, mode-gated: routes fire for a domain's media fields when the
//! configured `upload_mode` needs an app-plane data path (`through-app` |
//! `presigned`). Client-direct (the Supabase default, R5) emits NO routes —
//! the browser speaks to the provider directly with its session. The old
//! MediaWrapper-classification trigger is retired: mox-first consumers could
//! never produce it, which is exactly why this plane went dormant.
//!
//! Handlers ride the monolith's AppState media slot (`state.{domain}_
//! media_storage`, PR-B) — never the hooks-crate registry slot. The emitted
//! module writes the CHILD row (the contained-value table), not parent
//! columns; keys render from the domain's key template (R7 — overwrite in
//! place).

use crate::ProjectConfig;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{MediaFieldPlan, MediaRouteParent};
use serde::Serialize;

use crate::error::Result;
use crate::media::keys;
use crate::media::plan;
use crate::render_template_with_project;
use crate::traits::{EntityGenerator, EntityGeneratorKind, GeneratedFile};
use codegraph_config::DomainConfig;

#[derive(Debug, Serialize)]
struct MediaRouteContext {
    entity_name: String,
    entity_snake: String,
    /// The API route prefix the handlers are mounted at — the ONE derivation
    /// carried on the plan (issue #713): the entity's own path segment plus
    /// the nesting chain `router.tera` mounts a child under
    /// (`/{parent_segment}/{parent_param}/…`).
    route_prefix: String,
    /// The ancestor hops behind `route_prefix` (`{path_segment}` +
    /// `{param_name}`), so the utoipa `params` block documents every path
    /// parameter the route template carries.
    route_parents: Vec<MediaRouteParent>,
    /// How many ancestor ids the route carries (issue #722): 0 = root (flat
    /// extractor), 1 = child, 2+ = grandchild. Mirrors the CRUD handler's
    /// `ancestor_path_params` depth rule.
    nesting_depth: usize,
    /// The pre-rendered `Path(...)` extractor argument (issue #722) — flat for
    /// a root entity (byte-identical to pre-#722 output), the ancestor tuple
    /// for a nested one. Outermost-anchor-first, matching `route_parents`.
    path_extractor: String,
    /// The pre-rendered parent-gate call (issue #722): the root form is the
    /// pre-#722 byte-identical `scoped_tx(&state, &api_key_info, id)`; a
    /// nested field adds the URL parent id.
    scoped_tx_call: String,
    /// The owning table's FK column to its URL parent (issue #722) — emitted
    /// as `PARENT_LINK_COLUMN` for a nested field, `None` for a root entity.
    parent_link_column: Option<String>,
    entity_module: String,
    domain: String,
    media_field_name: String,
    media_accept: Vec<String>,
    /// The domain's Postgres schema — generated tables are schema-qualified
    /// (`{schema}.{table}`); `app_user`'s search_path is `public, extensions`.
    schema: String,
    child_table: String,
    parent_fk_column: String,
    /// The owning table's tenant column (`None` for a global parent).
    parent_tenant_column: Option<String>,
    /// The owning table's live predicate (issue #699, the modeled marker
    /// since #1064) — the parent gate filters soft-deleted rows with it.
    /// Emitted as `PARENT_SOFT_DELETE`, a generation-time constant, never
    /// request data. `None` when the table deletes hard.
    parent_soft_delete: Option<String>,
    url_column: String,
    mime_column: String,
    /// Issue #884 gap 5: the optional metadata columns. `None` when the
    /// config does not declare the key — every gated template block then
    /// emits nothing and the module stays byte-identical to the pre-#884
    /// shape.
    size_column: Option<String>,
    etag_column: Option<String>,
    original_name_column: Option<String>,
    /// The 1-based placeholder number each declared metadata column binds at
    /// in the upload INSERT: the base arity is 3 (no tenant) or 4 (tenant),
    /// so the columns continue from there in declaration order (size → etag
    /// → original_name). `None` when undeclared; never 0 (Tera treats 0 as
    /// falsy, which is the same outcome anyway).
    size_bind_index: Option<u32>,
    etag_bind_index: Option<u32>,
    original_name_bind_index: Option<u32>,
    /// Presigned mode ⇒ presign issuance route (no multipart upload).
    mode_presigned: bool,
    max_bytes: u64,
    key_format: String,
    /// Issue #707: the domain's key template is configurable, so the
    /// stored-key guard is DERIVED from it, never assumed. `true` when the
    /// template's first path segment is `{org}` (`keys::key_template_is_org_first`
    /// — the same predicate the bucket-RLS migration uses) ⇒ the guard is a
    /// prefix check on that segment's rendering; otherwise the guard is the
    /// full `render_key` equality (a non-org-first template has no checkable
    /// prefix, and equality is the stronger form).
    key_org_first: bool,
    /// The org-first prefix as a PLAIN string with `{org}` as the runtime
    /// slot (`{org}/`) — the emitted `KEY_PREFIX_FORMAT` const. Empty for a
    /// non-org-first template (the const is not emitted at all there).
    key_prefix_format: String,
    display_ttl_secs: u64,
    presign_ttl_secs: u64,
}

pub struct MediaRouteGenerator {
    output_dir: PathBuf,
}

impl MediaRouteGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            output_dir: output_dir.to_path_buf(),
        }
    }
}

#[async_trait]
impl EntityGenerator for MediaRouteGenerator {
    fn kind(&self) -> EntityGeneratorKind {
        EntityGeneratorKind::MediaRoute
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        schema_title: &str,
        domain: &str,
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        // Mode gate (R5): client-direct needs no app-plane route.
        let fields = plan::media_route_fields(db, config, domain, schema_title).await?;
        if fields.is_empty() {
            return Ok(Vec::new());
        }
        let Some(entry) = config.domains.get(domain) else {
            return Ok(Vec::new());
        };
        let Some(media_cfg) = entry.media.as_ref() else {
            return Ok(Vec::new());
        };
        // Schema source (issue #702, resolved): the DOMAIN key is the single
        // Postgres schema source of truth — the schema the DDL created the
        // tables in, and the one `app_user`'s grants and the RLS policies
        // cover. The declared `postgres_schema` stays a required domains.toml
        // field but is validated equal to the domain key (the consistency
        // gate + `codegraph doctor`), so the two can no longer diverge.
        let postgres_schema = domain.to_string();
        let titles = [schema_title.to_string()];
        let media_plan = plan::build_media_plan_for_domain(
            db,
            config,
            domain,
            media_cfg,
            &config.defaults.type_suffix,
            &titles,
        )
        .await?;

        let schema = match db.get_schema_in_domain(schema_title, domain).await? {
            Some(s) => s,
            None => return Ok(Vec::new()),
        };
        let entity_name = schema.rust_type_name().clone();
        let entity_snake = schema.pg_table_name().clone();
        let entity_module = format!("{}_{}", domain, entity_snake);
        if entity_snake.is_empty() {
            return Ok(Vec::new());
        }

        let mut files = Vec::new();
        for field in &media_plan.fields {
            let key_format = keys::key_format_for(
                &media_plan.key_template,
                &media_plan.domain,
                &field.entity_table,
                &field.field_snake,
            );
            let metadata_binds = metadata_bind_indexes(field);
            let ctx = MediaRouteContext {
                entity_name: entity_name.clone(),
                entity_snake: entity_snake.clone(),
                // Issue #713: the documented path is the plan's ONE derivation
                // (the entity's segment + the nesting chain the router mounts)
                // — never re-derived here, and never the table name.
                route_prefix: field.route_prefix(&project.identity.api_version, domain),
                route_parents: field.route_parents.clone(),
                // Issue #722: a nested route carries its ancestor ids, so the
                // extractor must mirror `api/handler.tera`'s `ancestor_path_params`
                // shape — a single `Path<Uuid>` answers 400 when axum's
                // `PathDeserializer` sees more than one url param.
                nesting_depth: field.route_parents.len(),
                path_extractor: path_extractor_for(field.route_parents.len()).to_string(),
                scoped_tx_call: scoped_tx_call_for(field.route_parents.len()).to_string(),
                parent_link_column: field.parent_link_column.clone(),
                entity_module: entity_module.clone(),
                domain: domain.to_string(),
                media_field_name: field.field_snake.clone(),
                media_accept: media_cfg.accept.clone(),
                schema: postgres_schema.clone(),
                child_table: field.child_table.clone(),
                parent_fk_column: field.parent_fk_column.clone(),
                parent_tenant_column: field.parent_tenant_column.clone(),
                parent_soft_delete: field.parent_soft_delete.clone(),
                url_column: field.url_column.clone(),
                mime_column: field.mime_column.clone(),
                size_column: field.size_column.clone(),
                etag_column: field.etag_column.clone(),
                original_name_column: field.original_name_column.clone(),
                size_bind_index: metadata_binds.size,
                etag_bind_index: metadata_binds.etag,
                original_name_bind_index: metadata_binds.original_name,
                mode_presigned: media_plan.upload_mode
                    == codegraph_core::types::UploadMode::Presigned,
                max_bytes: media_plan.max_bytes,
                key_format: key_format.clone(),
                key_org_first: keys::key_template_is_org_first(&media_plan.key_template),
                key_prefix_format: keys::key_prefix_format_for(&media_plan.key_template)
                    .unwrap_or_default(),
                display_ttl_secs: media_plan.display_ttl_secs,
                presign_ttl_secs: media_plan
                    .provider_settings
                    .presign_ttl_secs()
                    .unwrap_or(crate::media::DEFAULT_PRESIGN_TTL_SECS),
            };
            let content =
                render_template_with_project(tera, "api/media_route.tera", &ctx, project)?;
            files.push(GeneratedFile {
                path: self
                    .output_dir
                    .join("src")
                    .join("api")
                    .join(domain)
                    .join(format!("media_{}_{}.rs", entity_snake, field.field_snake)),
                content,
            });
        }

        Ok(files)
    }
}

/// The 1-based placeholder number each DECLARED metadata column binds at in
/// the upload INSERT (issue #884 gap 5). The base arity is 3 (no tenant
/// column) or 4 (tenant bound second), so the columns continue from there in
/// declaration order — size, then etag, then original_name — matching the
/// template's column list order exactly.
fn metadata_bind_indexes(field: &MediaFieldPlan) -> MetadataBindIndexes {
    let mut next = if field.parent_tenant_column.is_some() {
        5
    } else {
        4
    };
    let size = field.size_column.is_some().then(|| {
        let idx = next;
        next += 1;
        idx
    });
    let etag = field.etag_column.is_some().then(|| {
        let idx = next;
        next += 1;
        idx
    });
    let original_name = field.original_name_column.is_some().then(|| {
        let idx = next;
        next += 1;
        idx
    });
    MetadataBindIndexes {
        size,
        etag,
        original_name,
    }
}

/// The placeholder numbers for the declared metadata columns (`None` when
/// undeclared — the template emits nothing for that column).
#[derive(Debug, Clone, Copy)]
struct MetadataBindIndexes {
    size: Option<u32>,
    etag: Option<u32>,
    original_name: Option<u32>,
}

/// The `Path(...)` extractor argument for a media handler (issue #722), the
/// CRUD handler's `ancestor_path_params` rule (`api/handler.tera`): a root
/// entity keeps the single-id extractor, depth 1 binds the URL parent, depth
/// 2+ binds the grandparent as `_grandparent_id` (unused — the parent gate
/// checks the IMMEDIATE parent only, mirroring `find_by_id_scoped`). A single
/// `Path<Uuid>` on a nested route is the #722 defect: axum's
/// `PathDeserializer` rejects it with 400 whenever the route carries more than
/// one url param.
fn path_extractor_for(nesting_depth: usize) -> &'static str {
    match nesting_depth {
        0 => "Path(id): Path<Uuid>,",
        1 => "Path((parent_id, id)): Path<(Uuid, Uuid)>,",
        _ => "Path((_grandparent_id, parent_id, id)): Path<(Uuid, Uuid, Uuid)>,",
    }
}

/// The rendered parent-gate call (issue #722). A nested route passes the URL
/// parent id; a root route's call is byte-identical to the pre-#722 shape.
fn scoped_tx_call_for(nesting_depth: usize) -> &'static str {
    if nesting_depth == 0 {
        "scoped_tx(&state, &api_key_info, id)"
    } else {
        "scoped_tx(&state, &api_key_info, id, parent_id)"
    }
}
