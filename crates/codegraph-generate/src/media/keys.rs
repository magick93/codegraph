//! Media key lowering (issue #625 R7): the overwrite-in-place object key
//! is a PURE FUNCTION of (org, domain, entity, id, field) — so deletion
//! cleanup never needs to read the (possibly already-cascaded) child rows.
//! This module lowers a domain's key template into per-field Rust format
//! strings for the generated DELETE handler's cleanup block: `{org}` and
//! `{id}` stay runtime placeholders (the session bundle + the path param);
//! `{domain}`/`{entity}`/`{field}` bake to literals at generation time.
//!
//! Issue #884 splits the single pre-rendered block into TWO and changes
//! what it deletes:
//!
//! - **The key READ runs before the delete statement** (the row still
//!   exists): the STORED keys are read from the media child table through
//!   `crate::media::session::read_stored_keys` (bound parameters, the #690
//!   session bundle). In `presigned` / `client-direct` modes the stored
//!   reference is client-writable (issue #707), so the recomputed key is
//!   not the authority — only the stored value deletes the object.
//! - **The object DELETE runs after the delete commits**, guarded by the
//!   #707 rule: an org-first key template deletes only keys starting with
//!   the session org's rendered first segment; any other template deletes
//!   only a key equal to the recomputed `render_key(org, id)`.
//! - **Auditable entities (the default) emit NO byte delete at all** — the
//!   CRUD delete is a SOFT delete, the row is restorable and still holds
//!   the keys, so the bytes persist (collected at hard delete / retention).
//!   Only the documenting comment emits.

use codegraph_core::types::{KeyPlaceholder, KeySegment, KeyTemplate};

/// Whether the template's FIRST path segment is exactly the `{org}`
/// placeholder — the org-first shape.
///
/// This is the ONE derivation of "the org is checkable as a key prefix",
/// shared by the generated media route's guard (issue #707) and the bucket
/// RLS bootstrap (`media/migration.rs`, issue #625), so the request-plane
/// check and the bucket policy cannot disagree. Both consumers need the SAME
/// thing: the org id occupying the whole first segment — a prefix check can
/// render it, and `split_part(name, '/', 1) = <org>` can compare it.
///
/// A template that carries `{org}` somewhere else (`media/{org}/…`, mixed
/// into the first segment as `media-{org}`, or joined to another placeholder
/// as `{org}-{domain}`) is deliberately NOT org-first: the route then guards
/// with the full `render_key` equality (strictly stronger than any prefix
/// test) and the migration records that bucket RLS cannot scope objects by
/// tenant (#625).
///
/// The separator check is load-bearing. `KeyTemplate::parse` splits on `/`
/// but pushes placeholders WITHIN a chunk before appending the separator, so
/// `{org}-{domain}/…` yields `[Org, "-", Domain, "/", …]` — its first
/// LEXEME is the org placeholder while its first SEGMENT is `{org}-{domain}`.
/// Matching only `segments[0]` claimed org-first for that template and
/// emitted the `"{org}/"` prefix guard, which can never match the rendered
/// key `<org>-<domain>/…` — every legitimate display/remove would 404.
pub fn key_template_is_org_first(template: &KeyTemplate) -> bool {
    let segments = template.segments();
    matches!(
        segments.first(),
        Some(KeySegment::Placeholder(KeyPlaceholder::Org))
    ) && matches!(segments.get(1), Some(KeySegment::Literal(l)) if l == "/")
}

/// The org-first key PREFIX as a plain string with `{org}` left as a runtime
/// slot — `"{org}/"` — or `None` for a non-org-first template.
///
/// The const is a PLAIN string (the emitted guard `.replace`s `{org}`, it
/// never runs `format!` on runtime text), so nothing here is format-escaped.
/// It is derived from [`key_template_is_org_first`] rather than hardcoded:
/// that predicate guarantees the first segment is the bare `{org}`
/// placeholder, which is exactly what this renders.
pub fn key_prefix_format_for(template: &KeyTemplate) -> Option<String> {
    key_template_is_org_first(template).then(|| "{org}/".to_string())
}

/// One entity field's deletion-cleanup lowering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaCleanupField {
    /// The contained-value feature (snake) — the cleanup emits one key read
    /// + one guarded delete per field.
    pub field_snake: String,
    /// A Rust format string with `org` and `id` named args, e.g.
    /// `"{org}/core/person/{id}/avatar"`.
    pub key_format: String,
    /// The media child table, SCHEMA-QUALIFIED with the domain key (issue
    /// #702 — `app_user`'s search_path is `public, extensions`) — the table
    /// the stored key is read from.
    pub child_table: String,
    /// The child table's parent FK column (`{parent}_id`).
    pub parent_fk_column: String,
    /// The url column on the child table.
    pub url_column: String,
    /// The tenant column on the child table (`None` for a GLOBAL parent —
    /// the DDL's own tenancy rule).
    pub parent_tenant_column: Option<String>,
}

/// Lower the template into the Rust format string for one field. Braces in
/// literal segments are escaped (a literal `{` would otherwise open a
/// format placeholder).
pub fn key_format_for(
    template: &KeyTemplate,
    domain: &str,
    entity: &str,
    field_snake: &str,
) -> String {
    let mut out = String::new();
    for seg in template.segments() {
        match seg {
            KeySegment::Literal(lit) => out.push_str(&lit.replace('{', "{{").replace('}', "}}")),
            KeySegment::Placeholder(ph) => match ph {
                KeyPlaceholder::Org => out.push_str("{org}"),
                KeyPlaceholder::Id => out.push_str("{id}"),
                KeyPlaceholder::Domain => {
                    out.push_str(&domain.replace('{', "{{").replace('}', "}}"))
                }
                KeyPlaceholder::Entity => {
                    out.push_str(&entity.replace('{', "{{").replace('}', "}}"))
                }
                KeyPlaceholder::Field => {
                    out.push_str(&field_snake.replace('{', "{{").replace('}', "}}"))
                }
            },
        }
    }
    out
}

/// The cleanup fields for one entity from its domain plan (sorted by field
/// name — deterministic emission). Empty when the entity carries no media
/// fields (flag-off ⇒ no block).
pub fn cleanup_fields_for(
    plan: &codegraph_core::types::MediaPlan,
    entity_title: &str,
) -> Vec<MediaCleanupField> {
    plan.fields
        .iter()
        .filter(|f| f.entity_title == entity_title)
        .map(|f| MediaCleanupField {
            key_format: key_format_for(
                &plan.key_template,
                &plan.domain,
                &f.entity_table,
                &f.field_snake,
            ),
            field_snake: f.field_snake.clone(),
            child_table: format!("{}.{}", plan.domain, f.child_table),
            parent_fk_column: f.parent_fk_column.clone(),
            url_column: f.url_column.clone(),
            parent_tenant_column: f.parent_tenant_column.clone(),
        })
        .collect()
}

/// The best-effort cleanup WARN wording (issue #631 R7): a failed object
/// delete — or a failed key read (issue #884) — only logs; the
/// `testkit storage --gc` sweep is the backstop. ONE spelling, so the
/// generated surfaces cannot drift.
pub const CLEANUP_WARN_MESSAGE: &str = "media cleanup failed (gc sweep will retry)";

/// The pre-rendered DELETE-handler media blocks for one entity (issue
/// #884): `(key_read, post_delete)`. The read block executes BEFORE the
/// delete statement (the row — and its media child rows — still exist
/// there) and is itself a HARD-delete surface: a soft delete keeps the
/// rows, so nothing is read; the post-delete block then carries only the
/// documenting comment. Empty pair when the entity carries no media fields
/// (byte identity).
///
/// `plan` is `None` when the domain declares no `[media]` (or the topology
/// is workers — the media slot is monolith-only) and `hard_delete` is the
/// handler plane's OWN `!is_auditable` decision (issue #884 gap 4): an
/// auditable entity's delete is a SOFT delete, so no byte delete fires and
/// only the documenting comment emits.
pub fn handler_cleanup_blocks(
    domain: &str,
    plan: Option<&codegraph_core::types::MediaPlan>,
    entity_title: &str,
    hard_delete: bool,
) -> (String, String) {
    let Some(plan) = plan else {
        return (String::new(), String::new());
    };
    let fields = cleanup_fields_for(plan, entity_title);
    let org_prefix = key_prefix_format_for(&plan.key_template);
    // The key read is a HARD-delete surface too: a soft delete keeps the
    // row AND its media child rows (nothing is removed to collect), so
    // reading keys there would be dead code + an unused local.
    let read = if hard_delete {
        render_key_read_block(domain, &fields)
    } else {
        String::new()
    };
    (
        read,
        render_cleanup_block(domain, &fields, org_prefix.as_deref(), hard_delete),
    )
}

/// The pre-rendered STORED-KEY READ block (issue #884 gap 3), placed before
/// the delete statement in the DELETE handler. Opens the #690 session
/// bundle (`begin_scoped` — the child-table RLS policies need the request
/// context) and reads each media field's stored keys through
/// `crate::media::session::read_stored_keys` into `media_keys` as
/// `(stored, expected)` pairs — `expected` is the recomputed
/// `render_key(org, id)` the #707 non-org-first guard compares against.
/// Starts and ends with a newline so the template can glue it between the
/// guard block and the delete call. Empty when the entity carries no media
/// fields (byte identity).
pub fn render_key_read_block(domain: &str, fields: &[MediaCleanupField]) -> String {
    if fields.is_empty() {
        return String::new();
    }
    let mut reads = String::new();
    for f in fields {
        let tenant_arg = match &f.parent_tenant_column {
            Some(column) => format!("Some(\"{column}\")"),
            None => "None".to_string(),
        };
        reads.push_str(&format!(
            "                match crate::media::session::read_stored_keys(\n\
             \x20                   &tx,\n\
             \x20                   \"{table}\",\n\
             \x20                   \"{url_column}\",\n\
             \x20                   \"{parent_fk_column}\",\n\
             \x20                   {tenant_arg},\n\
             \x20                   id,\n\
             \x20                   api_key_info.organization_id,\n\
             \x20               )\n\
             \x20               .await\n\
             \x20               {{\n\
             \x20                   Ok(keys) => {{\n\
             \x20                       for key in keys {{\n\
             \x20                           media_keys.push((key, format!(\"{key_format}\")));\n\
             \x20                       }}\n\
             \x20                   }}\n\
             \x20                   Err(e) => {{\n\
             \x20                       tracing::warn!(error = %e, \"{warn}\");\n\
             \x20                   }}\n\
             \x20               }}\n",
            table = f.child_table,
            url_column = f.url_column,
            parent_fk_column = f.parent_fk_column,
            tenant_arg = tenant_arg,
            key_format = f.key_format,
            warn = CLEANUP_WARN_MESSAGE,
        ));
    }
    format!(
        "\n\
         \x20   // Media cleanup key read (issue #884): collect the STORED keys\n\
         \x20   // while the row still exists — the delete below removes the media\n\
         \x20   // child rows, and in `presigned` / `client-direct` modes the\n\
         \x20   // stored reference is client-writable (issue #707), so the\n\
         \x20   // recomputed key is not the authority. Best-effort: a failed read\n\
         \x20   // only skips the byte delete (the `testkit storage --gc` sweep is\n\
         \x20   // the backstop).\n\
         \x20   let mut media_keys: Vec<(String, String)> = Vec::new();\n\
         \x20   if state.{domain}_media_storage.is_some() {{\n\
         \x20       match crate::media::session::begin_scoped(\n\
         \x20           &state.db,\n\
         \x20           api_key_info.api_key_id,\n\
         \x20           api_key_info.organization_id,\n\
         \x20           api_key_info.user_id,\n\
         \x20           &api_key_info.role,\n\
         \x20       )\n\
         \x20       .await\n\
         \x20       {{\n\
         \x20           Ok(tx) => {{\n\
         \x20               let org = api_key_info.organization_id.to_string();\n\
         {reads}\
         \x20           }}\n\
         \x20           Err(e) => {{\n\
         \x20               tracing::warn!(error = %e, \"{warn}\");\n\
         \x20           }}\n\
         \x20       }}\n\
         \x20   }}\n",
        domain = domain,
        reads = reads,
        warn = CLEANUP_WARN_MESSAGE,
    )
}

/// The pre-rendered POST-DELETE cleanup block, placed after the delete
/// command in the DELETE handler. Three shapes (issue #884):
///
/// - **soft delete** (`hard_delete = false`, the auditable default): a
///   comment only — the row is restorable and still holds the keys, so the
///   bytes persist (collected at hard delete / retention).
/// - **hard delete, org-first key template** (`org_prefix = Some(..)`):
///   delete each stored key that starts with the session org's rendered
///   first segment — the #707 prefix rule.
/// - **hard delete, any other template**: delete each stored key equal to
///   the recomputed `render_key(org, id)` — strictly stronger than any
///   prefix test (#707), because `storage.delete` removes ANY key.
///
/// Starts and ends with a newline (the template glues `Ok(...)` after it).
/// Empty when the entity carries no media fields (byte identity).
pub fn render_cleanup_block(
    domain: &str,
    fields: &[MediaCleanupField],
    org_prefix: Option<&str>,
    hard_delete: bool,
) -> String {
    if fields.is_empty() {
        return String::new();
    }
    if !hard_delete {
        return "\n\
          \x20   // Media bytes survive this SOFT delete (issue #884): the row is\n\
          \x20   // restorable and still holds its stored media keys, so the\n\
          \x20   // `testkit storage --gc` sweep keeps the objects referenced. The\n\
          \x20   // bytes are collected when the row is hard-deleted (retention\n\
          \x20   // sweep).\n"
            .to_string();
    }
    // The prefix guard needs the session org inside the post-commit effect.
    let capture = if org_prefix.is_some() {
        "        let org = api_key_info.organization_id.to_string();\n"
    } else {
        ""
    };
    let loop_body = if let Some(prefix) = org_prefix {
        format!(
            "        let org_prefix = \"{prefix}\".replace(\"{{org}}\", &org);\n\
             \x20       for (stored, _expected) in &media_keys {{\n\
             \x20           if !stored.starts_with(&org_prefix) {{\n\
             \x20               continue;\n\
             \x20           }}\n\
             \x20           if let Err(e) = storage.delete(stored).await {{\n\
             \x20               tracing::warn!(key = %stored, error = %e, \"{warn}\");\n\
             \x20           }}\n\
             \x20       }}\n",
            prefix = prefix,
            warn = CLEANUP_WARN_MESSAGE,
        )
    } else {
        format!(
            "        for (stored, expected) in &media_keys {{\n\
             \x20           if stored != expected {{\n\
             \x20               // Issue #707: only the deterministic render_key(org,\n\
             \x20               // id) may be deleted — `delete` removes ANY key.\n\
             \x20               continue;\n\
             \x20           }}\n\
             \x20           if let Err(e) = storage.delete(stored).await {{\n\
             \x20               tracing::warn!(key = %stored, error = %e, \"{warn}\");\n\
             \x20           }}\n\
             \x20       }}\n",
            warn = CLEANUP_WARN_MESSAGE,
        )
    };
    format!(
        "\n\
         \x20   // Media cleanup (issue #631 R7, #884): the keys were read from\n\
         \x20   // the media child table BEFORE the row delete (the stored\n\
         \x20   // reference is client-writable in `presigned` / `client-direct`\n\
         \x20   // modes — issue #707), so each STORED key is deleted best-effort\n\
         \x20   // after the delete commits; the `testkit storage --gc` sweep is\n\
         \x20   // the backstop.\n\
         \x20   if let Some(storage) = state.{domain}_media_storage.clone() {{\n\
         {capture}\
         \x20       unit.after_commit(async move {{\n\
         {loop_body}\
         \x20       }});\n\
         \x20   }}\n",
        domain = domain,
        capture = capture,
        loop_body = loop_body,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codegraph_core::types::{
        MediaFieldPlan, MediaProvider, MediaProviderSettings, MediaVisibility, UploadMode,
    };

    fn template() -> KeyTemplate {
        KeyTemplate::parse("{org}/{domain}/{entity}/{id}/{field}").expect("template")
    }

    #[test]
    fn org_first_predicate_matches_only_a_leading_bare_org_segment() {
        let org_first = |t: &str| key_template_is_org_first(&KeyTemplate::parse(t).expect("t"));
        // The default and any template whose FIRST segment is exactly {org}.
        assert!(org_first("{org}/{domain}/{entity}/{id}/{field}"));
        assert!(org_first("{org}/media/{id}/{field}"));
        // `{org}` elsewhere, mixed into the first segment, or absent — all
        // NOT org-first (no segment a prefix test can compare, and the
        // bucket-RLS `split_part` predicate cannot express them either).
        assert!(!org_first("media/{org}/{domain}/{entity}/{id}/{field}"));
        assert!(!org_first("media-{org}/{domain}/{entity}/{id}/{field}"));
        assert!(!org_first("{domain}/{entity}/{id}/{field}"));
        // Joined to another placeholder: the first LEXEME is the org but the
        // first SEGMENT is `{org}-{domain}`, so a `"{org}/"` prefix test can
        // never match the rendered key `<org>-<domain>/…`. Treating this as
        // org-first 404'd every legitimate display/remove (#707 review).
        assert!(!org_first("{org}-{domain}/{entity}/{id}/{field}"));
        assert!(!org_first("{org}{domain}/{entity}/{id}/{field}"));
        assert!(!org_first("{org}.{domain}/{entity}/{id}/{field}"));
    }

    #[test]
    fn key_prefix_format_is_derived_from_the_predicate() {
        let t = template();
        assert_eq!(key_prefix_format_for(&t).as_deref(), Some("{org}/"));
        // A non-org-first template gets NO prefix const — the route falls back
        // to the full `render_key` equality (issue #707 review).
        let non_org_first =
            KeyTemplate::parse("media/{org}/{domain}/{entity}/{id}/{field}").expect("template");
        assert_eq!(key_prefix_format_for(&non_org_first), None);
        let mixed = KeyTemplate::parse("media-{org}/{domain}/{entity}/{id}/{field}").expect("t");
        assert_eq!(key_prefix_format_for(&mixed), None);
        let joined = KeyTemplate::parse("{org}-{domain}/{entity}/{id}/{field}").expect("t");
        assert_eq!(key_prefix_format_for(&joined), None);
    }

    #[test]
    fn default_template_lowers_to_runtime_org_and_id() {
        let fmt = key_format_for(&template(), "core", "person", "avatar");
        assert_eq!(fmt, "{org}/core/person/{id}/avatar");
    }

    #[test]
    fn custom_template_bakes_literals_and_escapes_braces() {
        let t = KeyTemplate::parse("media/{org}/fixed/{id}/{field}").expect("template");
        let fmt = key_format_for(&t, "core", "person", "avatar");
        assert_eq!(fmt, "media/{org}/fixed/{id}/avatar");
        // Literal braces in the template survive as escaped braces.
        let t2 = KeyTemplate::parse("{id}/{field}").expect("template");
        let _ = t2; // parse guard
        let literal = key_format_for(&template(), "co{re}", "per{son", "avatar");
        assert!(
            literal.contains("co{{re}}"),
            "literal braces escaped: {literal}"
        );
        assert!(literal.contains("per{{son"), "{literal}");
    }

    #[test]
    fn cleanup_fields_filter_by_entity_and_sort_by_field() {
        let plan = codegraph_core::types::MediaPlan {
            domain: "core".to_string(),
            provider: MediaProvider::Supabase,
            upload_mode: UploadMode::ClientDirect,
            bucket: "person-media".to_string(),
            key_template: template(),
            visibility: MediaVisibility::Signed,
            max_bytes: 100,
            accept: vec![],
            display_ttl_secs: 300,
            media_classes: vec![],
            fields: vec![
                MediaFieldPlan {
                    entity_title: "PersonType".to_string(),
                    entity_table: "person".to_string(),
                    entity_path_segment: "person".to_string(),
                    route_parents: vec![],
                    field_name: "bannerImage".to_string(),
                    field_snake: "banner_image".to_string(),
                    child_table: "person_banner_image".to_string(),
                    parent_fk_column: "person_id".to_string(),
                    url_column: "url".to_string(),
                    mime_column: "mime_type".to_string(),
                    parent_tenant_column: Some("platform_organization_id".to_string()),
                    parent_soft_delete: Some("\"deleted_at\" IS NULL".to_string()),
                    parent_link_column: None,
                    size_column: None,
                    etag_column: None,
                    original_name_column: None,
                },
                MediaFieldPlan {
                    entity_title: "OtherType".to_string(),
                    entity_table: "other".to_string(),
                    entity_path_segment: "other".to_string(),
                    route_parents: vec![],
                    field_name: "avatar".to_string(),
                    field_snake: "avatar".to_string(),
                    child_table: "other_avatar".to_string(),
                    parent_fk_column: "other_id".to_string(),
                    url_column: "url".to_string(),
                    mime_column: "mime_type".to_string(),
                    parent_tenant_column: Some("platform_organization_id".to_string()),
                    parent_soft_delete: Some("\"deleted_at\" IS NULL".to_string()),
                    parent_link_column: None,
                    size_column: None,
                    etag_column: None,
                    original_name_column: None,
                },
                MediaFieldPlan {
                    entity_title: "PersonType".to_string(),
                    entity_table: "person".to_string(),
                    entity_path_segment: "person".to_string(),
                    route_parents: vec![],
                    field_name: "avatar".to_string(),
                    field_snake: "avatar".to_string(),
                    child_table: "person_avatar".to_string(),
                    parent_fk_column: "person_id".to_string(),
                    url_column: "url".to_string(),
                    mime_column: "mime_type".to_string(),
                    parent_tenant_column: None,
                    parent_soft_delete: Some("\"deleted_at\" IS NULL".to_string()),
                    parent_link_column: None,
                    size_column: None,
                    etag_column: None,
                    original_name_column: None,
                },
            ],
            provider_settings: MediaProviderSettings::Supabase,
        };
        let fields = cleanup_fields_for(&plan, "PersonType");
        assert_eq!(
            fields
                .iter()
                .map(|f| f.field_snake.as_str())
                .collect::<Vec<_>>(),
            vec!["banner_image", "avatar"],
            "only this entity's fields, in plan order"
        );
        assert_eq!(fields[1].key_format, "{org}/core/person/{id}/avatar");
        // Issue #884: the read carries the plan's own storage facts — the
        // child table SCHEMA-QUALIFIED with the domain key (issue #702),
        // the parent FK + url columns, and the tenant column verbatim
        // (`None` passes through for a global parent).
        assert_eq!(fields[0].child_table, "core.person_banner_image");
        assert_eq!(fields[1].child_table, "core.person_avatar");
        assert_eq!(fields[0].parent_fk_column, "person_id");
        assert_eq!(fields[0].url_column, "url");
        assert_eq!(
            fields[0].parent_tenant_column.as_deref(),
            Some("platform_organization_id")
        );
        assert_eq!(fields[1].parent_tenant_column, None);
    }

    fn field(key_format: &str, tenant: Option<&str>) -> MediaCleanupField {
        MediaCleanupField {
            field_snake: "avatar".to_string(),
            key_format: key_format.to_string(),
            child_table: "core.person_avatar".to_string(),
            parent_fk_column: "person_id".to_string(),
            url_column: "url".to_string(),
            parent_tenant_column: tenant.map(str::to_string),
        }
    }

    #[test]
    fn blocks_are_empty_without_media_fields() {
        // Byte identity: entities without `[media]` render exactly what the
        // pre-#884 tree rendered — nothing, in both template slots.
        assert_eq!(render_key_read_block("core", &[]), "");
        assert_eq!(render_cleanup_block("core", &[], Some("{org}/"), false), "");
        assert_eq!(render_cleanup_block("core", &[], None, false), "");
        assert_eq!(render_cleanup_block("core", &[], Some("{org}/"), true), "");
    }

    #[test]
    fn key_read_block_reads_the_stored_keys_with_bound_params() {
        let fields = vec![
            field(
                "{org}/core/person/{id}/avatar",
                Some("platform_organization_id"),
            ),
            field("{org}/core/person/{id}/banner_image", None),
        ];
        let block = render_key_read_block("core", &fields);
        // The read rides the #690 session bundle on the monolith pool.
        assert!(
            block.contains("crate::media::session::begin_scoped(\n            &state.db,"),
            "begin_scoped on state.db: {block}"
        );
        assert!(
            block.contains("api_key_info.api_key_id,\n            api_key_info.organization_id,"),
            "session args: {block}"
        );
        assert!(
            block.contains("let mut media_keys: Vec<(String, String)> = Vec::new();"),
            "the (stored, expected) sink: {block}"
        );
        // One bound-param read per field, generator constants baked as
        // literals (never interpolated request data).
        assert!(
            block.contains("crate::media::session::read_stored_keys(\n                    &tx,\n                    \"core.person_avatar\",\n                    \"url\",\n                    \"person_id\",\n                    Some(\"platform_organization_id\"),"),
            "tenant-scoped read: {block}"
        );
        assert!(
            block.contains("                    None,\n                    id,\n                    api_key_info.organization_id,"),
            "global parent read (no tenant column): {block}"
        );
        // The expected half of each pair recomputes render_key via the
        // lowered format string (implicit capture of the `org`/`id`
        // locals) — the non-org-first guard compares against it.
        assert!(
            block.contains("media_keys.push((key, format!(\"{org}/core/person/{id}/avatar\")));"),
            "org/id captured from the handler locals: {block}"
        );
        assert!(
            block.contains(
                "media_keys.push((key, format!(\"{org}/core/person/{id}/banner_image\")));"
            ),
            "per-field expected: {block}"
        );
        // A failed read only logs — the gc sweep is the backstop.
        assert_eq!(
            block.matches(CLEANUP_WARN_MESSAGE).count(),
            3,
            "read failures (per field + tx open) WARN with the #631 wording: {block}"
        );
    }

    #[test]
    fn cleanup_block_org_first_deletes_stored_keys_under_the_org_prefix() {
        let fields = vec![field(
            "{org}/core/person/{id}/avatar",
            Some("platform_organization_id"),
        )];
        let block = render_cleanup_block("core", &fields, Some("{org}/"), true);
        assert!(
            block.contains("if let Some(storage) = state.core_media_storage.clone() {"),
            "{block}"
        );
        // Issue #1086: the delete runs in the request unit, so the bytes are
        // deleted only once that unit commits.
        assert!(block.contains("unit.after_commit(async move {"), "{block}");
        // The prefix is rendered from the session org — a PLAIN string
        // replace, never a format! over runtime text.
        assert!(
            block.contains("let org_prefix = \"{org}/\".replace(\"{org}\", &org);"),
            "the plain-string prefix render: {block}"
        );
        assert!(
            block.contains("for (stored, _expected) in &media_keys {"),
            "org-first ignores the expected half: {block}"
        );
        assert!(
            block.contains("if !stored.starts_with(&org_prefix) {"),
            "the #707 prefix guard: {block}"
        );
        assert!(
            block.contains("storage.delete(stored).await"),
            "the STORED key is what gets deleted: {block}"
        );
        assert!(
            block.contains(
                "tracing::warn!(key = %stored, error = %e, \"media cleanup failed (gc sweep will retry)\");"
            ),
            "the #631 WARN wording, verbatim: {block}"
        );
    }

    #[test]
    fn cleanup_block_non_org_first_requires_render_key_equality() {
        let fields = vec![field(
            "{org}/core/person/{id}/avatar",
            Some("platform_organization_id"),
        )];
        let block = render_cleanup_block("core", &fields, None, true);
        assert!(
            !block.contains("org_prefix"),
            "no prefix const on a non-org-first template: {block}"
        );
        assert!(
            block.contains("for (stored, expected) in &media_keys {"),
            "{block}"
        );
        assert!(
            block.contains("if stored != expected {"),
            "the #707 equality guard (strictly stronger than any prefix test): {block}"
        );
        assert!(block.contains("storage.delete(stored).await"), "{block}");
    }

    #[test]
    fn cleanup_block_soft_delete_is_comment_only() {
        let fields = vec![field(
            "{org}/core/person/{id}/avatar",
            Some("platform_organization_id"),
        )];
        for org_prefix in [Some("{org}/"), None] {
            let block = render_cleanup_block("core", &fields, org_prefix, false);
            assert!(
                block.contains("// Media bytes survive this SOFT delete (issue #884)"),
                "the documenting comment: {block}"
            );
            assert!(
                block.contains("collected when the row is hard-deleted (retention"),
                "the retention deferral: {block}"
            );
            assert!(
                !block.contains("storage.delete") && !block.contains("media_keys"),
                "NO byte delete and NO key read for a soft delete: {block}"
            );
        }
    }

    #[test]
    fn handler_cleanup_blocks_pair_the_slots_and_stay_empty_without_media() {
        let plan = codegraph_core::types::MediaPlan {
            domain: "core".to_string(),
            provider: MediaProvider::Supabase,
            upload_mode: UploadMode::ClientDirect,
            bucket: "person-media".to_string(),
            key_template: template(),
            visibility: MediaVisibility::Signed,
            max_bytes: 100,
            accept: vec![],
            display_ttl_secs: 300,
            media_classes: vec![],
            fields: vec![MediaFieldPlan {
                entity_title: "PersonType".to_string(),
                entity_table: "person".to_string(),
                entity_path_segment: "person".to_string(),
                route_parents: vec![],
                field_name: "avatar".to_string(),
                field_snake: "avatar".to_string(),
                child_table: "person_avatar".to_string(),
                parent_fk_column: "person_id".to_string(),
                url_column: "url".to_string(),
                mime_column: "mime_type".to_string(),
                parent_tenant_column: Some("platform_organization_id".to_string()),
                parent_soft_delete: Some("\"deleted_at\" IS NULL".to_string()),
                parent_link_column: None,
                size_column: None,
                etag_column: None,
                original_name_column: None,
            }],
            provider_settings: MediaProviderSettings::Supabase,
        };
        // No plan (no `[media]` / workers topology) ⇒ both slots empty.
        assert_eq!(
            handler_cleanup_blocks("core", None, "PersonType", false),
            (String::new(), String::new())
        );
        let (read, post) = handler_cleanup_blocks("core", Some(&plan), "PersonType", true);
        assert!(read.contains("read_stored_keys("), "{read}");
        assert!(post.contains("storage.delete(stored)"), "{post}");
        // The soft delete twin: NO key read (the rows survive), the
        // documenting comment only.
        let (read, post) = handler_cleanup_blocks("core", Some(&plan), "PersonType", false);
        assert_eq!(read, "", "a soft delete reads nothing");
        assert!(
            post.contains("SOFT delete") && !post.contains("storage.delete"),
            "{post}"
        );
        // The entity filter rides along: another entity's fields emit nothing.
        let (read, post) = handler_cleanup_blocks("core", Some(&plan), "OtherType", true);
        assert_eq!((read, post), (String::new(), String::new()));
    }
}
