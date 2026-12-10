//! Issue #460: cross-plane child-table consistency.
//!
//! Every table the repository plane persists or hydrates must be created by
//! the DDL plane in the same run. A drift means the generated app fails at
//! runtime — INSERT/SELECT against a table no migration creates (the
//! `person_legal_documents` 500 that surfaced this issue). Divergence is a
//! generation-time ERROR: refusing to emit divergent output beats a missing
//! table at runtime.
//!
//! WS5: entity-producing title collisions. Two DISTINCT titles in one
//! domain that BOTH produce entities (tables) and strip to the same
//! module/pg_table_name silently overwrite each other's entity module and
//! migration (`PayRun` + `PayRunType` → `pay_run`). The ordering WARN is
//! entity-blind (fixtures legitimately carry entity+VO/codelist pairs); this
//! check is the entity-aware escalation to a hard `Error::Config`. It keys
//! on titles/modules/tables and COMPLEMENTS the duplicate-FK gate below
//! (different key: FK constraint names per (schema, table)).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::ParentCandidate;

use crate::db::ddl::DdlGenerator;
use crate::ddd::repository_emitter::RepositoryImplEmitter;
use crate::error::{Error, Result};
use crate::project_config::GenerationEntry;

/// Issue #702: the domain key is the single Postgres schema source of truth.
/// `postgres_schema` stays a required domains.toml field (the init scaffold
/// emits it, parsing is unchanged), but every Postgres-qualified plane —
/// the DDL, the RLS/grants planes, the media session SQL, the sql-function
/// schemas — reads the DOMAIN key. A `postgres_schema` naming a different
/// schema would scatter tables and their policies across two schemas
/// silently; it is a named hard config error. Config-only: no graph access,
/// so callers may run it unconditionally and early. Returns one
/// human-readable line per divergent domain (empty = clean), sorted for
/// deterministic diagnostics.
pub fn postgres_schema_alignments(config: &DomainConfig) -> Vec<String> {
    let mut divergences = BTreeSet::new();
    for (name, entry) in &config.domains {
        if entry.postgres_schema != *name {
            divergences.insert(format!(
                "domains.{name}.postgres_schema = \"{}\" does not match the domain key \
                 \"{name}\" — the domain key is the Postgres schema source of truth (#702)",
                entry.postgres_schema
            ));
        }
    }
    divergences.into_iter().collect()
}

/// The consistency sweep. Returns one human-readable line per divergence
/// (empty = clean). Errors from the underlying context builders propagate —
/// an entity that cannot build its contexts fails generation anyway.
pub async fn check_child_table_consistency(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    order: &[GenerationEntry],
    parent_candidates: &[ParentCandidate],
) -> Result<Vec<String>> {
    // ── The DDL plane's table universe: every entry's own table plus
    // every child table of every context, flattened.
    let ddl = DdlGenerator::new(std::path::Path::new(""))
        .with_parent_candidates(parent_candidates.to_vec());
    let mut ddl_tables: HashSet<(String, String)> = HashSet::new();
    // One FK constraint name may exist on exactly ONE table in the emitted
    // migration set. A second emission is the duplicate-constraint class
    // (`fk_deployment_job_id`): apply-time `ADD CONSTRAINT` aborts.
    //
    // Root cause (observed consumer shape): two titles in one domain strip
    // to the same module/table (the `compute_generation_order` module
    // collision warning), so both DDL contexts emit the table and its FKs.
    // The fix is a model rename (the warning names both titles); this gate
    // is defense-in-depth — silently dropping one of two entities would
    // hide a real modeling conflict, so we refuse to emit instead.
    let mut fk_owners: BTreeMap<(String, String, String), String> = BTreeMap::new();
    let mut duplicate_fks: BTreeSet<String> = BTreeSet::new();
    for entry in generation_entries(config, order) {
        let ctx = ddl
            .query_ddl_context(db, &entry.schema_title, &entry.domain, config)
            .await?;
        let owner = format!("{}/{}", entry.domain, entry.schema_title);
        ddl_tables.insert((ctx.schema_name.clone(), ctx.table_name.clone()));
        for fk in &ctx.foreign_keys {
            record_fk(
                &mut fk_owners,
                &mut duplicate_fks,
                &ctx.schema_name,
                &ctx.table_name,
                &format!("fk_{}_{}", ctx.table_name, fk.column_name),
                &owner,
            );
        }
        for child in flatten_ddl_children(&ctx.child_tables) {
            ddl_tables.insert((child.schema_name.clone(), child.table_name.clone()));
            record_fk(
                &mut fk_owners,
                &mut duplicate_fks,
                &child.schema_name,
                &child.table_name,
                &format!("fk_{}_parent", child.table_name),
                &owner,
            );
            for fk in &child.foreign_keys {
                record_fk(
                    &mut fk_owners,
                    &mut duplicate_fks,
                    &child.schema_name,
                    &child.table_name,
                    &format!("fk_{}_{}", child.table_name, fk.column_name),
                    &owner,
                );
            }
        }
    }

    // ── The repository plane's table demands: every child and junction
    // table of every entity tree must exist in the DDL universe.
    let emitter = RepositoryImplEmitter;
    let mut divergences: BTreeSet<String> = BTreeSet::new();
    for entry in generation_entries(config, order) {
        let tree = emitter
            .query_entity_tree(db, &entry.schema_title, &entry.domain, config, None)
            .await?;
        // Only entries whose repository plane actually emits SQL (an
        // effective operation or a declared design finder) can diverge.
        // Ops-less trees (e.g. a contained value object whose `.ddd`
        // design carries no repository) generate repository files with no
        // SQL body — their child-table classification is inert.
        let emits_repo_sql = tree.has_create
            || tree.has_read
            || tree.has_update
            || tree.has_delete
            || tree.has_list
            || !tree.design_finders.is_empty();
        if !emits_repo_sql {
            continue;
        }
        for child in flatten_tree_children(&tree.child_tables) {
            let key = (child.sql_schema_name.clone(), child.sql_table_name.clone());
            if !ddl_tables.contains(&key) {
                divergences.insert(format!(
                    "{}/{}: repository {} targets `{}.{}` (field `{}`) but the DDL never creates it{}",
                    entry.domain,
                    entry.schema_title,
                    if child.is_back_ref { "back-ref child" } else { "child table" },
                    child.sql_schema_name,
                    child.sql_table_name,
                    child.field_name,
                    if child.is_back_ref {
                        " — the contains-target must project as a back-ref on its own entity table"
                    } else {
                        " — contained children must project as {parent}_{feature} in the DDL"
                    },
                ));
            }
        }
        for j in &tree.junction_tables {
            let key = (j.sql_schema_name.clone(), j.sql_table_name.clone());
            if !ddl_tables.contains(&key) {
                divergences.insert(format!(
                    "{}/{}: junction table `{}.{}` (field `{}`) has no DDL",
                    entry.domain,
                    entry.schema_title,
                    j.sql_schema_name,
                    j.sql_table_name,
                    j.field_name,
                ));
            }
        }

        // ── Ref-field agreement (issue #539): every entity-ref field the
        // DTO plane accepts must have a repository-plane counterpart with
        // the SAME name — arrays land as junction writers, scalars as FK
        // columns. A mismatch is the silent-drop shape: the API accepts
        // the ids (or a differently-named field) and every create/update
        // drops them. The DTO↔repo probes are shared helpers; this gate
        // pins that no plane ever drifts again.
        let dto_ctx =
            crate::ddd::dto::build_dto_context(db, &entry.schema_title, &entry.domain, config)
                .await?;
        for field in &dto_ctx.fields {
            if !field.is_entity_ref || field.name == "id" {
                continue;
            }
            if field.is_array {
                let written = tree
                    .junction_tables
                    .iter()
                    .any(|j| j.field_name == field.name);
                if !written {
                    divergences.insert(format!(
                        "{}/{}: create/update DTO accepts ref array `{}` but the repository plane has no junction writer for it — `refers` links would be silently dropped",
                        entry.domain, entry.schema_title, field.name,
                    ));
                }
            } else {
                let bound = tree
                    .direct_columns
                    .iter()
                    .any(|c| c.is_entity_ref && c.field_name == field.name);
                if !bound {
                    divergences.insert(format!(
                        "{}/{}: create/update DTO accepts ref field `{}` but the repository plane binds no FK column for it — the link would be silently dropped",
                        entry.domain, entry.schema_title, field.name,
                    ));
                }
            }
        }
        for j in &tree.junction_tables {
            let carried = dto_ctx
                .fields
                .iter()
                .any(|f| f.is_entity_ref && f.is_array && f.name == j.field_name);
            if !carried {
                divergences.insert(format!(
                    "{}/{}: repository junction writer `{}` has no matching create/update DTO field — the junction would be written by nothing",
                    entry.domain, entry.schema_title, j.field_name,
                ));
            }
        }
    }

    for duplicate in duplicate_fks {
        divergences.insert(duplicate);
    }
    Ok(divergences.into_iter().collect())
}

/// The entity-aware module/table collision sweep (WS5). Within ONE domain,
/// two DISTINCT schema titles that both produce entities (tables) and land on
/// the same effective table name (which is also the generated module/file
/// stem) would silently overwrite each other's entity module + migration — a
/// hard error naming both titles, the domain, and the collision.
///
/// A mox `table "…"` override (issue #668) joins the table key as the
/// EFFECTIVE name, so a declared table colliding with another class's
/// (declared or derived) table is caught with a dedicated message naming the
/// declaring classes — the declaration is what has to change.
///
/// Entity-awareness is the point: the generation order carries VOs and
/// codelists too, and a `PayRunType` entity + a `PayRun` contained value
/// object sharing the `pay_run` module is LEGAL (the VO projects as
/// `{parent}_{feature}` child tables and owns no module of its own; a
/// codelist is a seed table). Only titles whose graph schema is
/// entity-classified participate here. Titles whose entity-ness cannot be
/// seen (profiles without the `ddl` generator — the check's gate) keep the
/// entity-blind ordering WARN.
///
/// Returns one human-readable collision line per colliding group (empty =
/// clean); the caller turns non-empty into `Error::Config`.
pub async fn check_entity_module_collisions(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    order: &[GenerationEntry],
) -> Result<Vec<String>> {
    let schemas = db
        .list_schemas(None)
        .await
        .map_err(|e| Error::Config(e.to_string()))?;
    // title → schema record (the querier dedupes by title); entity-ness is
    // the schema's own flag and the pg table name its effective (declared or
    // derived) name, so one record per title is sufficient.
    let by_title: HashMap<&str, &codegraph_core::types::SchemaNode> =
        schemas.iter().map(|s| (s.title.as_str(), s)).collect();

    // Entity-producing titles grouped by (domain, effective table name) —
    // BTree keys + title sets so both the grouping and the error text are
    // deterministic. ONE key covers both collisions the WS5 sweep cares
    // about: `pg_table_name` is the PostgreSQL table AND the generated
    // module/file stem on every plane (entity module, domain dir, migration
    // file), so a declared `table "…"` moves both together (issue #668).
    let mut by_table: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for entry in generation_entries(config, order) {
        let Some(schema) = by_title.get(entry.schema_title.as_str()) else {
            continue;
        };
        // Only entity-producing titles: a contained value object shares
        // the module legally (child-table projection), a codelist is a
        // seed table, inline children generate from their parent.
        if !schema.is_entity
            || schema.is_codelist
            || schema.pg_table_name().is_empty()
            || schema.parent_schema.is_some()
        {
            continue;
        }
        by_table
            .entry((entry.domain.clone(), schema.pg_table_name().clone()))
            .or_default()
            .insert(entry.schema_title.clone());
    }

    let mut collisions: BTreeSet<String> = BTreeSet::new();
    for ((domain, table), titles) in &by_table {
        if titles.len() > 1 {
            let list: Vec<String> = titles.iter().map(|t| format!("`{t}`")).collect();
            // A DECLARED `table "…"` (issue #668) gets its own message: the
            // declaration is what must change, and both classes are named.
            let declaring: Vec<String> = titles
                .iter()
                .filter(|title| {
                    by_title
                        .get(title.as_str())
                        .is_some_and(|s| s.declares_table_name(&config.defaults.type_suffix))
                })
                .map(|title| format!("`{title}`"))
                .collect();
            if !declaring.is_empty() {
                collisions.insert(format!(
                    "domain `{domain}`: classes {} all resolve to pg table `{table}` — {} \
                     declares it with `table \"{table}\"`; rename the class or re-point the \
                     declaration so each class keeps its own table (each would emit the same \
                     table and migration)",
                    list.join(", "),
                    declaring.join(", ")
                ));
                continue;
            }
            collisions.insert(format!(
                "domain `{domain}`: entity-producing titles {} all map to module/pg table \
                 `{table}` — rename all but one so their stripped names differ (each would \
                 emit the same entity module, table and migration)",
                list.join(", ")
            ));
        }
    }
    Ok(collisions.into_iter().collect())
}

fn record_fk(
    owners: &mut BTreeMap<(String, String, String), String>,
    duplicates: &mut BTreeSet<String>,
    schema: &str,
    table: &str,
    name: &str,
    owner: &str,
) {
    let name = codegraph_naming::truncate_pg_identifier(name);
    let key = (schema.to_string(), table.to_string(), name.clone());
    if let Some(previous) = owners.insert(key, owner.to_string()) {
        duplicates.insert(format!(
            "`{schema}.{table}` constraint `{name}` is emitted twice (by {previous} and {owner}) — a duplicate ADD CONSTRAINT aborts at apply time"
        ));
    }
}

/// Issue #807 (Stage 0): the query-target-table consistency gate.
///
/// Every cornucopia query file the run emits targets `{domain}.{table}` —
/// the file name IS the target table (`render_entity_sql`'s FROM clause and
/// the emitted `queries/{domain}/{table}.sql` path derive from the same
/// tree). A target absent from the DDL universe is the plane-disagreement
/// class the #807 consumer hit: the queries plane says the table exists,
/// the DDL never creates it, and `cornucopia-queries`' build.rs (which
/// compiles every query against the live migrated database) fails the
/// consumer build on the missing relation. Divergence is a generation-time
/// ERROR naming the query file, the domain, and both planes — never a
/// silent mismatch. Also checked: any `queries/{domain}/*.sql` file
/// lingering in the output tree after the stale sweep (a sweep gap or a
/// hand-seeded file would otherwise be the one survivor the build.rs still
/// compiles). Returns one human-readable line per divergence (empty =
/// clean); errors from the underlying context builders propagate.
pub async fn check_query_target_tables(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    order: &[GenerationEntry],
    parent_candidates: &[ParentCandidate],
    output_dir: &Path,
) -> Result<Vec<String>> {
    // ── The DDL plane's table universe: every entry's own table plus every
    // child table of every context, flattened (the same composition
    // `check_child_table_consistency` walks).
    let ddl = DdlGenerator::new(Path::new("")).with_parent_candidates(parent_candidates.to_vec());
    let mut ddl_tables: HashSet<(String, String)> = HashSet::new();
    for entry in generation_entries(config, order) {
        let ctx = ddl
            .query_ddl_context(db, &entry.schema_title, &entry.domain, config)
            .await?;
        ddl_tables.insert((ctx.schema_name.clone(), ctx.table_name.clone()));
        for child in flatten_ddl_children(&ctx.child_tables) {
            ddl_tables.insert((child.schema_name.clone(), child.table_name.clone()));
        }
    }

    // ── Planned query targets: one query file per enumerated entity whose
    // tree table is non-empty (the cornucopia plane's emission rule —
    // `tree.table_name.is_empty()` emits nothing).
    let emitter = RepositoryImplEmitter;
    let mut planned: Vec<(String, String, String)> = Vec::new();
    for entry in generation_entries(config, order) {
        let tree = emitter
            .query_entity_tree(db, &entry.schema_title, &entry.domain, config, None)
            .await?;
        if tree.table_name.is_empty() {
            continue;
        }
        planned.push((
            entry.domain.clone(),
            tree.table_name.clone(),
            entry.schema_title.clone(),
        ));
    }

    // ── On-disk survivors: every `queries/{domain}/*.sql` file present
    // AFTER the stale sweep (the gate runs post-sweep in the pipeline, so
    // a file still on disk is one cornucopia's build.rs will compile).
    let mut on_disk: Vec<(String, String)> = Vec::new();
    let queries_root = output_dir.join("queries");
    if queries_root.is_dir()
        && let Ok(domain_entries) = std::fs::read_dir(&queries_root)
    {
        for domain_child in domain_entries.flatten() {
            let domain_path = domain_child.path();
            if !domain_path.is_dir() {
                continue;
            }
            let Some(domain) = domain_path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if let Ok(file_entries) = std::fs::read_dir(&domain_path) {
                for file_child in file_entries.flatten() {
                    let name = match file_child.path().file_name().and_then(|n| n.to_str()) {
                        Some(n) => n.to_string(),
                        None => continue,
                    };
                    let Some(stem) = name.strip_suffix(".sql") else {
                        continue;
                    };
                    on_disk.push((domain.to_string(), stem.to_string()));
                }
            }
        }
    }

    Ok(query_target_divergence_lines(
        &ddl_tables,
        &planned,
        &on_disk,
    ))
}

/// The pure comparison behind [`check_query_target_tables`]: planned and
/// on-disk query targets against the DDL universe. `planned` carries
/// (domain, table, owner schema title); `on_disk` carries (domain, table).
pub(crate) fn query_target_divergence_lines(
    ddl_tables: &HashSet<(String, String)>,
    planned: &[(String, String, String)],
    on_disk: &[(String, String)],
) -> Vec<String> {
    let mut divergences: BTreeSet<String> = BTreeSet::new();
    for (domain, table, owner) in planned {
        let key = (domain.clone(), table.clone());
        if !ddl_tables.contains(&key) {
            divergences.insert(format!(
                "{domain}/{owner}: the cornucopia queries plane would emit \
                 `queries/{domain}/{table}.sql` targeting `{domain}.{table}`, but the DDL never \
                 creates it — the planes disagree on whether this entity has a table (#807)"
            ));
        }
    }
    for (domain, table) in on_disk {
        let key = (domain.clone(), table.clone());
        if !ddl_tables.contains(&key) {
            divergences.insert(format!(
                "{domain}/{table}: a cornucopia query file `queries/{domain}/{table}.sql` \
                 lingers in the output tree targeting `{domain}.{table}`, but the DDL never \
                 creates it — cornucopia-queries' build.rs would compile it against the live \
                 database and fail on the missing relation (#807)"
            ));
        }
    }
    divergences.into_iter().collect()
}

fn generation_entries<'a>(
    config: &DomainConfig,
    order: &'a [GenerationEntry],
) -> impl Iterator<Item = &'a GenerationEntry> {
    order.iter().filter(|entry| {
        let mode = config
            .domains
            .get(&entry.domain)
            .and_then(|d| d.get_entity_config(&entry.schema_title))
            .and_then(|ec| ec.generation_mode.as_deref())
            .unwrap_or(&config.defaults.generation_mode);
        mode != "none"
    })
}

fn flatten_ddl_children(
    children: &[crate::db::ddl::ChildTableDef],
) -> Vec<&crate::db::ddl::ChildTableDef> {
    let mut out = Vec::new();
    for child in children {
        out.push(child);
        out.extend(flatten_ddl_children(&child.child_tables));
    }
    out
}

fn flatten_tree_children(
    children: &[crate::ddd::repository_emitter::ChildTableInfo],
) -> Vec<&crate::ddd::repository_emitter::ChildTableInfo> {
    let mut out = Vec::new();
    for child in children {
        out.push(child);
        out.extend(flatten_tree_children(&child.child_tables));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_postgres_schema(pg_schema: &str) -> DomainConfig {
        toml::from_str(&format!(
            r#"
[domains.core]
label = "Core"
schema_dir = "core"
postgres_schema = "{pg_schema}"

[domains.payroll]
label = "Payroll"
schema_dir = "payroll"
postgres_schema = "payroll"
"#
        ))
        .expect("config")
    }

    #[test]
    fn postgres_schema_divergence_names_the_domain_and_both_spellings() {
        let config = config_with_postgres_schema("core_legacy");
        let lines = postgres_schema_alignments(&config);
        assert_eq!(
            lines.len(),
            1,
            "exactly the divergent domain is reported: {lines:?}"
        );
        let message = &lines[0];
        assert!(
            message.contains("domains.core.postgres_schema"),
            "must name the config path: {message}"
        );
        assert!(
            message.contains("core_legacy"),
            "must name the declared spelling: {message}"
        );
        assert!(
            message.contains("\"core\""),
            "must name the domain key: {message}"
        );
        assert!(message.contains("#702"), "must cite the issue: {message}");
    }

    #[test]
    fn aligned_postgres_schema_is_silent() {
        let config = config_with_postgres_schema("core");
        assert!(
            postgres_schema_alignments(&config).is_empty(),
            "aligned schemas are the standing fixture shape — nothing to report"
        );
    }

    #[test]
    fn duplicate_fk_names_are_reported() {
        let mut owners = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        record_fk(
            &mut owners,
            &mut duplicates,
            "common",
            "deployment",
            "fk_deployment_job_id",
            "payroll/PayRun",
        );
        assert!(duplicates.is_empty());
        record_fk(
            &mut owners,
            &mut duplicates,
            "common",
            "deployment",
            "fk_deployment_job_id",
            "core/Deployment",
        );
        assert_eq!(duplicates.len(), 1);
        let message = duplicates.iter().next().unwrap();
        assert!(message.contains("fk_deployment_job_id"), "{message}");
        assert!(message.contains("payroll/PayRun"), "{message}");
    }

    #[test]
    fn same_fk_name_on_a_different_table_is_not_a_duplicate() {
        let mut owners = BTreeMap::new();
        let mut duplicates = BTreeSet::new();
        record_fk(&mut owners, &mut duplicates, "common", "a", "fk_a_id", "x");
        record_fk(&mut owners, &mut duplicates, "common", "b", "fk_a_id", "y");
        assert!(duplicates.is_empty());
    }

    /// Issue #807: a planned query target absent from the DDL universe is
    /// the plane-disagreement class — the line names the query file, the
    /// domain, and both planes.
    #[test]
    fn planned_query_target_missing_from_ddl_is_reported() {
        let mut universe = HashSet::new();
        universe.insert(("recruiting".to_string(), "application".to_string()));
        let planned = vec![(
            "recruiting".to_string(),
            "disposition".to_string(),
            "Disposition".to_string(),
        )];
        let lines = query_target_divergence_lines(&universe, &planned, &[]);
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert!(
            line.contains("queries/recruiting/disposition.sql"),
            "{line}"
        );
        assert!(line.contains("recruiting.disposition"), "{line}");
        assert!(line.contains("DDL never creates it"), "{line}");
        assert!(line.contains("#807"), "{line}");
    }

    /// A lingering query file (the stale-sweep gap class — cornucopia's
    /// build.rs still compiles it) is reported even when nothing in the
    /// current plan emits it.
    #[test]
    fn lingering_query_file_missing_from_ddl_is_reported() {
        let mut universe = HashSet::new();
        universe.insert(("recruiting".to_string(), "application".to_string()));
        let on_disk = vec![("recruiting".to_string(), "disposition".to_string())];
        let lines = query_target_divergence_lines(&universe, &[], &on_disk);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].contains("lingers in the output tree"),
            "{}",
            lines[0]
        );
        assert!(lines[0].contains("recruiting.disposition"), "{}", lines[0]);
    }

    /// Aligned planes report nothing: every planned AND on-disk target is
    /// a table the DDL creates (the standing fixture shape).
    #[test]
    fn aligned_query_targets_report_nothing() {
        let mut universe = HashSet::new();
        universe.insert(("recruiting".to_string(), "application".to_string()));
        universe.insert((
            "recruiting".to_string(),
            "application_history_step".to_string(),
        ));
        let planned = vec![(
            "recruiting".to_string(),
            "application".to_string(),
            "Application".to_string(),
        )];
        let on_disk = vec![(
            "recruiting".to_string(),
            "application_history_step".to_string(),
        )];
        let lines = query_target_divergence_lines(&universe, &planned, &on_disk);
        assert!(lines.is_empty(), "{lines:?}");
    }

    /// Cross-domain targeting diverges even when the same table name exists
    /// in another schema — the (schema, table) pair is the identity.
    #[test]
    fn same_table_name_in_another_domain_is_still_a_divergence() {
        let mut universe = HashSet::new();
        universe.insert(("common".to_string(), "disposition".to_string()));
        let planned = vec![(
            "recruiting".to_string(),
            "disposition".to_string(),
            "Disposition".to_string(),
        )];
        let lines = query_target_divergence_lines(&universe, &planned, &[]);
        assert_eq!(lines.len(), 1, "{lines:?}");
    }
}
