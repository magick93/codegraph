//! The `hurl_contract` domain generator (issue #463 Phase 1): per-entity
//! hurl API contract files plus the once-per-run authn/authz suite, so every
//! generated app ships integration tests the ops api suite (`testkit api`)
//! runs with zero hand-written test files.
//!
//! Emission contract (pinned byte-for-byte by
//! `crates/codegraph/tests/hurl_contract_tests.rs`):
//!
//! - one file per entity, `20_{domain}_{module}.hurl` — a CONSTANT prefix
//!   (issue #899: a positional number shifted every later file whenever an
//!   entity was added, silently re-targeting `[hurl].skip` entries; each
//!   contract is self-contained, so lexical order is cosmetic) —
//!   LIST envelope asserts, CREATE 201 with a `data.id` capture, required FK
//!   parents created first via preceding POSTs with their own captures,
//!   GET-by-id field echo, zero-uuid 404, PUT roundtrip + GET verify,
//!   DELETE 204 + GET 404, `Authorization: Bearer {{api_key}}` everywhere;
//! - the four authn/authz files, emitted once per run (by the domain that
//!   owns the FIRST entity in generation order — the anchor entity):
//!   `01_auth.hurl` (missing/garbage key → 401), `03_scope_denial_403.hurl`
//!   (read-only key: read 200, write 403 INSUFFICIENT_SCOPE),
//!   `04_cross_tenant_404.hurl` (org-B GET of an org-A row → 404), and
//!   `08_rls_isolation.hurl` — the ops api-suite stage-8 convention file,
//!   named in the ops manifest's `[hurl].skip` so the main hurl loop never
//!   runs it (stage 8 runs it with `api_key_a`/`api_key_b` only).
//!
//! Bodies carry REQUIRED fields only (the same minimal-payload rule as the
//! ops smoke check). Codelist fields use the first enum code for create and
//! the second for the PUT roundtrip. Hurl variables never appear as template
//! literals — URLs, headers, bodies and assert blocks are precomputed in the
//! context so Tera never needs to escape `{{...}}`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use codegraph_config::DomainConfig;
use codegraph_core::class_title::schema_by_name;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{PropertyNode, SchemaNode};
use codegraph_type_contracts::RefClassificationKind;
use serde::Serialize;

mod actions;
mod derive_fold;
mod include;
mod include_deleted;
mod invariants;
mod lifecycle;
mod machine;
mod separation;
mod version;

use invariants::{InvariantContractFacts, invariant_contract_facts};

use super::api_model::{resolve_entity_operations, resolve_path_segment_with_config};
use crate::error::{Error, Result};
use crate::ordering::compute_generation_order;
use crate::output::render_template;
use crate::project_config::ProjectConfig;
use crate::route_topology::RouteTopology;
use crate::traits::{DomainGenerator, DomainGeneratorKind, GeneratedFile};

/// The zero UUID every generated GET-404 check requests.
pub const ZERO_UUID: &str = "00000000-0000-0000-0000-000000000000";

/// The stage-8 convention file — the ops manifest's `[hurl].skip` entry.
pub const ISOLATION_FILE: &str = "08_rls_isolation.hurl";

/// Default org ids — MUST stay aligned with `OpsHurl::default()`
/// (codegraph-config), which the api suite provisions keys against.
pub const ORG_ID_A: &str = "00000000-0000-0000-0000-000000000001";
pub const ORG_ID_B: &str = "00000000-0000-0000-0000-000000000002";

/// The prefix every per-entity contract file carries (slots 01/03/04/08 are
/// the fixed authn/authz convention, 09 media, 10-17 the band consumers'
/// hand-authored contracts use (the workers default skips name it), 70+
/// cases, 90+ hand-authored gate probes). Constant, never positional (issue
/// #899): a contract's file name must not change when a sibling entity is
/// added anywhere in the model.
const ENTITY_NN: &str = "20";

/// The separation-of-duties settings contract (issue #968).
pub const SEPARATION_FILE: &str = "07_separation_of_duties.hurl";

/// The identity + API-key administration contract (issue #993).
pub const API_KEYS_FILE: &str = "05_api_keys.hurl";

/// The webhook administration contract (issue #1080), generated once per run
/// when the webhook API is mounted.
pub const WEBHOOKS_FILE: &str = "06_webhooks.hurl";

pub struct HurlContractGenerator {
    output_dir: PathBuf,
    /// Whether the plan carries the `rules` domain generator: the
    /// invariant predicate fns (DD5, issue #666 slice 4e) exist only when
    /// the `RulesGenerator` runs, so the invariant-denied legs resolve
    /// their verdicts only under the same flag the handler uses.
    rules_guards: bool,
    /// Whether the run mounts the webhook administration API at
    /// `/api/{version}/webhooks` (monolith: the webhook plane is in the plan;
    /// workers: a domain declares `webhooks = true`, forwarded by the
    /// gateway). Gates [`WEBHOOKS_FILE`].
    webhooks: bool,
    boundaries: crate::ddd::dto_boundaries::BoundaryIndexCache,
}

impl HurlContractGenerator {
    pub fn new(output_dir: &Path) -> Self {
        Self {
            boundaries: crate::ddd::dto_boundaries::BoundaryIndexCache::new(),
            output_dir: output_dir.to_path_buf(),
            rules_guards: false,
            webhooks: false,
        }
    }

    /// Emit the webhook administration contract (issue #1080).
    pub fn with_webhooks(mut self, enabled: bool) -> Self {
        self.webhooks = enabled;
        self
    }

    /// Enable the invariant-denied contract legs (issue #666 slice 4e).
    /// The registry derives this from the build plan's `rules` generator
    /// membership — the handler call sites (and the predicates they call)
    /// exist only when that generator runs.
    pub fn with_rules_guards(mut self, enabled: bool) -> Self {
        self.rules_guards = enabled;
        self
    }
}

/// Fully-rendered section of a contract file (a request + its response
/// expectations). No trailing newline; the template's tag newlines provide
/// the separators.
#[derive(Clone, Serialize)]
struct ContractSection {
    body: String,
}

/// Template context for one entity's contract file.
#[derive(Serialize)]
struct EntityContractCtx {
    domain: String,
    module: String,
    nn: String,
    has_list: bool,
    has_create: bool,
    has_read: bool,
    has_update: bool,
    has_delete: bool,
    /// `{{base_url}}/api/v1/{domain}/{seg}?page=0&page_size=10`
    list_url: String,
    /// `{{base_url}}/api/v1/{domain}/{seg}` — id appended per request.
    item_url_base: String,
    /// `{{base_url}}/api/v1/{domain}/{seg}` (POST target)
    create_url: String,
    /// `Authorization: Bearer {{api_key}}`
    auth_header: String,
    /// Required-FK preamble POST sections (rendered).
    fk_parent_sections: Vec<ContractSection>,
    create_body: String,
    /// Bare capture name (`[Captures]` section).
    capture_name: String,
    /// Braced hurl variable reference (`{{module}}_id`) for URL use.
    capture_ref: String,
    create_asserts: &'static str,
    echo_asserts: String,
    /// The entity's minimal create payload — reused by the auth suite.
    minimal_body: String,
    update_body: String,
    update_asserts: String,
    /// Design-invariant contract legs (DD5, issue #666 slice 4e): the
    /// violating-create leg (when the contract's own values PROVE a
    /// denial) and the documented omission comments (when a verdict is
    /// undecidable — the `Body { may_refuse }` precedent). Empty for
    /// every entity without invariants — byte-identical contract.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    invariant_sections: Vec<ContractSection>,
    /// `?include=` contract legs (issue #781 P2): one GET leg and/or LIST leg
    /// per PROVABLE include path, rendered after the GET-by-id block; an
    /// omission comment for a path the contract cannot prove, and one
    /// comment line (no legs) for a provider that answers a guarded 501.
    /// Empty for every entity with no include surface — byte-identical
    /// contract.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    include_sections: Vec<ContractSection>,
    /// The LIST leg that finds the record by its own business id (issue
    /// #1161). Empty for an entity without one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    business_id_sections: Vec<ContractSection>,
    /// The `?include_deleted=` soft-delete toggle leg (issue #792): POST a
    /// second row, DELETE it (204 — soft delete on both providers), GET it
    /// WITH the toggle (200, the row is served) and WITHOUT it (404). One
    /// omission comment when the entity is auditable but a gate is missing;
    /// silence for non-auditable entities (the toggle is not served).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    include_deleted_sections: Vec<ContractSection>,
    /// `?include_deleted=false` on the item reads under a non-default
    /// `.ddd` lifecycle visibility (issue #1049), else empty.
    read_query: String,
    /// The restore/purge legs (issue #1049), after the DELETE.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    lifecycle_sections: Vec<ContractSection>,
    /// The machine-field refusal legs (crewbase#134): a create in a
    /// non-initial state and a PUT moving the state, each 422.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    machine_sections: Vec<ContractSection>,
    /// One LIST leg per orderable filter of the entity's resolved filter set
    /// (issue #1085): `filter[x][gte]=<operand>` answers 200, so a declared
    /// range filter the handler refuses fails the contract. Empty for an
    /// entity with no orderable filter — byte-identical contract. Never
    /// skipped on serialization: the template iterates it.
    range_filter_sections: Vec<ContractSection>,
    /// `true` when the contract's update values PROVABLY violate an
    /// invariant: the PUT roundtrip then pins 409 + INVARIANT_VIOLATION
    /// (the write never starts) instead of the 200 roundtrip.
    #[serde(default)]
    update_invariant_denied: bool,
    /// The update-denial comment naming the violated invariant (rendered
    /// inside the denied roundtrip branch).
    #[serde(skip_serializing_if = "Option::is_none")]
    update_invariant_note: Option<ContractSection>,
}

/// The note every declared-`NotFound` 404 leg carries (DD7, issue #665).
const DECLARED_NOT_FOUND_NOTE: &str =
    "declared `throws NotFound` (DD7): the action on a missing row answers 404";

/// The one leg a hand-written operation body carries (issue #1115).
const MANUAL_NOTE: &str = "hand-written body (issue #1115): its outcome is the consumer's; the record load answers 404 for a missing row";

/// Context for the per-entity `actions` hurl file (issue #590): a fresh
/// CREATE fixture then one POST per service op, pinning route existence
/// and the lowering.
#[derive(Serialize)]
struct ActionsContractCtx {
    domain: String,
    module: String,
    /// Rendered required-FK preamble sections (verbatim from the entity
    /// contract's resolution).
    fk_sections: Vec<ContractSection>,
    create_url: String,
    auth_header: String,
    create_body: String,
    capture_name: String,
    capture_ref: String,
    create_asserts: &'static str,
    item_url_base: String,
    ops: Vec<actions::OpLeg>,
    /// Ops whose payload leg is omitted because the boundary carries a
    /// REQUIRED entity reference (a generated contract cannot seed the target
    /// row). Rendered in the header so the omission is never silent.
    omitted_legs: Vec<String>,
    /// Whether the entity carries a lowered `.ddd` statement body (issue
    /// #662) — gates the body-plane doc line so a body-less model's contract
    /// stays byte-identical.
    has_statement_bodies: bool,
}

/// Shared route context for the auth-suite files (all anchor-entity routes).
#[derive(Serialize)]
struct AuthRoutes {
    domain: String,
    module: String,
    create_url: String,
    list_url: String,
    item_url_base: String,
    create_body: String,
    /// `Authorization: Bearer {{api_key_limited}}`
    limited_header: String,
    /// `Authorization: Bearer {{api_key_a}}`
    key_a_header: String,
    /// `Authorization: Bearer {{api_key_b}}`
    key_b_header: String,
    /// Braced hurl variable: `{{cross_tenant_{module}_id}}`
    cross_tenant_ref: String,
}

/// Template context for the stage-8 `rls_isolation.tera` file.
#[derive(Serialize)]
struct RlsIsolationCtx {
    domain: String,
    module: String,
    create_url: String,
    /// `{{base_url}}/…?page=0&page_size=100` — the org-B scoping sweep.
    list_page_url: String,
    item_url_base: String,
    create_body: String,
    key_a_header: String,
    key_b_header: String,
    /// Braced hurl variable: `{{rls_{module}_id}}`
    rls_ref: String,
    /// `jsonpath "$.data[*].id" not contains "{{rls_{module}_id}}"`
    not_contains_assert: String,
}

/// Which of the three `auth.tera` files is being rendered (template-side
/// `{% if kind == ... %}` gating). Each kind also carries the marker its
/// POST body is labelled with, so a failing run identifies the file that
/// created the row.
#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum AuthKind {
    Auth,
    ScopeDenial,
    CrossTenant,
}

impl AuthKind {
    fn marker(&self) -> &'static str {
        match self {
            AuthKind::Auth => "auth-probe",
            AuthKind::ScopeDenial => "scope-denial",
            AuthKind::CrossTenant => "org-a",
        }
    }
}

/// Label the string fixture values in a minimal payload with a per-file
/// marker (`"contract-widget-part"` → `"scope-denial-widget-part"`) so a
/// failing run identifies which contract file created the row.
fn marked_body(minimal_body: &str, marker: &str) -> String {
    minimal_body.replace("\"contract-", &format!("\"{marker}-"))
}

/// A required FK parent of an entity: route segment, FK json field, the
/// capture name its preamble POST introduces, and its own minimal payload.
#[derive(Debug)]
struct FkParent {
    /// The parent's DOMAIN (it may differ from the child's — a `refers`
    /// across bounded contexts). The preamble URL must use it, not the child's.
    domain: String,
    module: String,
    route_segment: String,
    json_name: String,
    capture: String,
    create_body: String,
}

#[async_trait]
impl DomainGenerator for HurlContractGenerator {
    fn kind(&self) -> DomainGeneratorKind {
        DomainGeneratorKind::HurlContract
    }

    async fn generate(
        &self,
        db: &dyn GraphQuerier,
        domain: &str,
        entity_titles: &[String],
        config: &DomainConfig,
        tera: &tera::Tera,
        project: &ProjectConfig,
    ) -> Result<Vec<GeneratedFile>> {
        if entity_titles.is_empty() {
            return Ok(vec![]);
        }

        // Global generation order drives the auth-suite anchor (first entity
        // of the first domain). Only entities get contracts and anchor:
        // codelists expose routes but are seed-data tables, not API contract
        // surface.
        let order = compute_generation_order(db, config).await?;
        let mut entity_order: Vec<(String, String)> = Vec::with_capacity(order.len());
        for entry in &order {
            if let Ok(Some(schema)) = db
                .get_schema_in_domain(&entry.schema_title, &entry.domain)
                .await
                && schema.is_entity
            {
                entity_order.push((entry.schema_title.clone(), entry.domain.clone()));
            }
        }
        let is_contract_entity =
            |title: &str, dom: &str| entity_order.iter().any(|(t, d)| t == title && d == dom);

        // The auth-suite anchor: the first ROOT entity in generation order
        // (children's routes nest under a parent, so top-level auth-suite
        // URLs would 404 against them). All-child models fall back to the
        // first entity.
        let is_child = |title: &str, dom: &str| -> bool {
            config
                .domains
                .get(dom)
                .and_then(|d| d.get_entity_config(title))
                .and_then(|ec| ec.role.clone())
                .as_deref()
                == Some("child")
        };
        // Issue #1080: an entity whose CRUD writes the actor capabilities
        // gate refuses the contract key unless it holds the gate (agent
        // modes). Such entities pin the 403 and never anchor the auth suite
        // while an ungated entity exists.
        let write_gates = crate::db::capability_write_rls::capability_write_gates(
            db,
            config,
            &order,
            project.api_key_authz(),
        )
        .await?
        .gates;
        let key_denied = |title: &str| {
            write_gates
                .iter()
                .any(|g| g.title == title && !g.api_key_holds)
        };
        let auth_anchor: Option<(String, String)> = entity_order
            .iter()
            .find(|(t, d)| !is_child(t, d) && !key_denied(t))
            .or_else(|| entity_order.iter().find(|(t, d)| !is_child(t, d)))
            .or_else(|| entity_order.first())
            .cloned();

        let api_version = &config.defaults.api_version;
        let mut files = Vec::new();

        for title in entity_titles {
            let Some(schema) = db.get_schema_in_domain(title, domain).await? else {
                continue;
            };
            if schema.pg_table_name().is_empty() {
                continue;
            }
            if !is_contract_entity(title, domain) {
                continue;
            }
            let nn = ENTITY_NN.to_string();

            let mut contract = build_entity_contract(
                db,
                domain,
                &schema,
                api_version,
                &nn,
                config,
                project,
                self.rules_guards,
            )
            .await?;
            if key_denied(title) {
                deny_writes(&mut contract, title);
            }

            files.push(GeneratedFile {
                path: self.output_dir.join("hurl").join(format!(
                    "{nn}_{}_{}.hurl",
                    domain,
                    schema.pg_table_name()
                )),
                content: render_template(tera, "hurl/entity.tera", &contract)?,
            });

            // The per-entity actions contract (issue #590): entities with
            // service ops. Children emit it too — the contract's URLs nest
            // under the parent collection (WS4), so the legs hit the real
            // mounted route.
            let ops = crate::ddd::service_ops::routes_for_entity(
                db,
                config,
                domain,
                title,
                &crate::ddd::service_ops::BodyRenderContext::from_project(project)
                    .with_boundary_cache(self.boundaries.clone()),
            )
            .await
            .map_err(codegraph_core::error::Error::Config)?;
            if !ops.is_empty() {
                let mut legs = actions::state_aware_legs(
                    &ops,
                    (&contract.create_body, &contract.update_body),
                    &contract.item_url_base,
                    &contract.capture_ref,
                );
                legs.extend(actions::unknown_operation_leg(&ops, api_version, domain));
                let served = project.auth_api_routes_served();
                let legs = separation::apply(
                    &ops,
                    legs,
                    &separation::SeparationLegs {
                        api_version,
                        second_keys: served && project.api_key_authz().mode.has_agent_keys(),
                        settings_route: served,
                        create_url: &contract.create_url,
                        create_body: &contract.create_body,
                        capture_ref: &contract.capture_ref,
                    },
                );
                let ctx = ActionsContractCtx {
                    domain: domain.to_string(),
                    module: schema.pg_table_name().clone(),
                    fk_sections: contract.fk_parent_sections.clone(),
                    create_url: contract.create_url.clone(),
                    auth_header: contract.auth_header.clone(),
                    create_body: contract.create_body.clone(),
                    capture_name: contract.capture_name.clone(),
                    capture_ref: contract.capture_ref.clone(),
                    create_asserts: contract.create_asserts,
                    item_url_base: contract.item_url_base.clone(),
                    has_statement_bodies: ops.iter().any(|op| {
                        matches!(
                            op.execution,
                            crate::ddd::service_ops::ExecutionKind::Body { .. }
                        )
                    }),
                    omitted_legs: ops
                        .iter()
                        .filter(|op| match &op.execution {
                            crate::ddd::service_ops::ExecutionKind::Create { plan } => {
                                !plan.required_class_refs.is_empty()
                            }
                            crate::ddd::service_ops::ExecutionKind::ChildOp {
                                payload: Some(plan),
                                ..
                            } => !plan.required_class_refs.is_empty(),
                            _ => false,
                        })
                        .map(|op| {
                            format!(
                                "{} (payload carries a required entity reference)",
                                op.op_name
                            )
                        })
                        .collect(),
                    ops: legs,
                };
                files.push(GeneratedFile {
                    path: self.output_dir.join("hurl").join(format!(
                        "{nn}_{}_{}_actions.hurl",
                        domain,
                        schema.pg_table_name()
                    )),
                    content: render_template(tera, "hurl/actions.tera", &ctx)?,
                });
            }

            // The authn/authz suite: exactly once per run, anchored at the
            // auth anchor — the first ROOT entity in generation order (its
            // domain emits it). A child anchor would emit top-level URLs
            // for nested routes, so children are skipped when any root
            // entity exists; all-child models fall back to the first
            // entity.
            if matches!(
                auth_anchor.as_ref(),
                Some((t, d)) if d == domain && t == title
            ) {
                files.extend(self.auth_suite(tera, domain, api_version, &contract)?);
                if project.auth_api_routes_served() {
                    files.push(GeneratedFile {
                        path: self.output_dir.join("hurl").join(API_KEYS_FILE),
                        content: render_template(
                            tera,
                            "hurl/api_keys.tera",
                            &serde_json::json!({ "api_version": api_version }),
                        )?,
                    });
                }
                let rules = crate::separation_of_duties::rules(config.rbac.as_ref());
                if project.auth_api_routes_served() && !rules.is_empty() {
                    files.push(GeneratedFile {
                        path: self.output_dir.join("hurl").join(SEPARATION_FILE),
                        content: render_template(
                            tera,
                            "hurl/separation_of_duties.tera",
                            &serde_json::json!({ "api_version": api_version, "rules": rules }),
                        )?,
                    });
                }
                if self.webhooks {
                    files.push(GeneratedFile {
                        path: self.output_dir.join("hurl").join(WEBHOOKS_FILE),
                        content: render_template(
                            tera,
                            "hurl/webhooks.tera",
                            &serde_json::json!({
                                "api_version": api_version,
                                "event_domain": domain,
                            }),
                        )?,
                    });
                }
            }
        }

        Ok(files)
    }
}

/// Issue #1080: the contract key cannot hold the actor capability gating the
/// entity's CRUD writes (an agent arm without the grant), so the create is
/// refused 403 and nothing after it can run. The LIST stays.
fn deny_writes(contract: &mut EntityContractCtx, title: &str) {
    if contract.has_create {
        // The required-FK parents still seed first: the refused body names
        // their captures.
        let mut sections = std::mem::take(&mut contract.fk_parent_sections);
        sections.push(ContractSection {
            body: format!(
                "# CREATE — 403: the contract's API key holds none of the actor \
                 capabilities that gate `{title}` writes (issue #1080)\n\
                 POST {}\n\
                 {}\n\
                 {}\n\
                 \n\
                 HTTP 403",
                contract.create_url, contract.auth_header, contract.create_body
            ),
        });
        contract.invariant_sections = sections;
    } else {
        contract.invariant_sections.clear();
    }
    contract.has_create = false;
    contract.has_read = false;
    contract.has_update = false;
    contract.has_delete = false;
    contract.fk_parent_sections.clear();
    contract.include_sections.clear();
    contract.business_id_sections.clear();
    contract.include_deleted_sections.clear();
    contract.lifecycle_sections.clear();
    contract.machine_sections.clear();
}

/// The range-filter LIST legs (issue #1085), from THE filter resolution the
/// handler and repository read
/// ([`crate::filter_fields::entity_filter_fields`]). The operand is a
/// fixed, parseable lower bound of the field's kind: the leg pins that the
/// list endpoint SERVES the range operator (200 + a collection), never
/// which rows match.
async fn range_filter_sections(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
    list_url: &str,
) -> Result<Vec<ContractSection>> {
    use crate::db::cornucopia_list_filters::{filter_value_kind, is_orderable_kind};
    let entity_cfg = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(&schema.rust_type_name()));
    let fields = crate::filter_fields::entity_filter_fields(db, &schema.title, entity_cfg).await?;
    Ok(fields
        .iter()
        .filter_map(|f| {
            let kind = filter_value_kind(&f.rust_type);
            if !is_orderable_kind(kind) {
                return None;
            }
            let operand = match kind {
                "date" => "2000-01-01",
                "datetime" => "2000-01-01T00:00:00Z",
                _ => "0",
            };
            Some(ContractSection {
                body: format!(
                    "# LIST — range filter `{field}` (issue #1085): the list endpoint \
                     serves `filter[{field}][gte]`\n\
                     GET {list_url}&filter[{field}][gte]={operand}\n\
                     Authorization: Bearer {{{{api_key}}}}\n\
                     \n\
                     HTTP 200\n\
                     [Asserts]\n\
                     jsonpath \"$.data\" isCollection",
                    field = f.field_name,
                ),
            })
        })
        .collect())
}

struct BusinessIdLeg<'a> {
    item_url: &'a str,
    list_url: &'a str,
    capture_name: &'a str,
}

/// The created record, found by its own business id (issue #1161): the list
/// filter the CLI falls back on. An optional id may be null, so it has no leg.
async fn business_id_sections(
    db: &dyn GraphQuerier,
    project: &ProjectConfig,
    schema: &SchemaNode,
    entity_cfg: Option<&codegraph_config::EntityConfig>,
    leg: &BusinessIdLeg<'_>,
) -> Result<Vec<ContractSection>> {
    let props = db.get_properties(&schema.title).await?;
    let Some(own) = crate::db::ddl::business_id_property(&props).filter(|p| p.is_required) else {
        return Ok(Vec::new());
    };
    let field = codegraph_core::types::resolve_field(own).rust_field_name;
    let filters = crate::filter_fields::entity_filter_fields(db, &schema.title, entity_cfg).await?;
    if !filters.iter().any(|f| f.field_name == field) {
        return Ok(Vec::new());
    }
    let key = crate::ddd::service_ops::dto_wire_key(&field, project.codegen.dto_key_casing);
    let (record, business) = (leg.capture_name, format!("{}_business", leg.capture_name));
    Ok(vec![ContractSection {
        body: format!(
            "# GET — the record's own business id `{field}`\n\
             GET {item}\n\
             Authorization: Bearer {{{{api_key}}}}\n\
             \n\
             HTTP 200\n\
             [Captures]\n\
             {business}: jsonpath \"$.data.{key}\"\n\
             \n\
             # LIST — finds that record by it\n\
             GET {list}&filter[{field}]={{{{{business}}}}}\n\
             Authorization: Bearer {{{{api_key}}}}\n\
             \n\
             HTTP 200\n\
             [Asserts]\n\
             jsonpath \"$.data\" count == 1\n\
             jsonpath \"$.data[0].id\" == \"{{{{{record}}}}}\"",
            item = leg.item_url,
            list = leg.list_url,
        ),
    }])
}

impl HurlContractGenerator {
    /// The four authn/authz files, all targeting the anchor entity's routes.
    fn auth_suite(
        &self,
        tera: &tera::Tera,
        domain: &str,
        _api_version: &str,
        contract: &EntityContractCtx,
    ) -> Result<Vec<GeneratedFile>> {
        let module = &contract.module;
        let auth = AuthRoutes {
            domain: domain.to_string(),
            module: module.clone(),
            create_url: contract.create_url.clone(),
            list_url: contract.list_url.clone(),
            item_url_base: contract.item_url_base.clone(),
            create_body: contract.minimal_body.clone(),
            limited_header: "Authorization: Bearer {{api_key_limited}}".to_string(),
            key_a_header: "Authorization: Bearer {{api_key_a}}".to_string(),
            key_b_header: "Authorization: Bearer {{api_key_b}}".to_string(),
            cross_tenant_ref: [
                "{{".to_string(),
                "cross_tenant_".to_string(),
                module.clone(),
                "_id".to_string(),
                "}}".to_string(),
            ]
            .concat(),
        };
        let with_kind = |kind: &AuthKind| -> serde_json::Value {
            let mut value = serde_json::to_value(&auth).expect("auth ctx serializes");
            value["create_body"] =
                serde_json::Value::String(marked_body(&contract.minimal_body, kind.marker()));
            value["kind"] = serde_json::to_value(kind).expect("kind serializes");
            value
        };
        let rls = RlsIsolationCtx {
            domain: domain.to_string(),
            module: module.clone(),
            create_url: contract.create_url.clone(),
            list_page_url: format!("{}?page=0&page_size=100", contract.item_url_base),
            item_url_base: contract.item_url_base.clone(),
            create_body: marked_body(&contract.minimal_body, "rls-isolation"),
            key_a_header: "Authorization: Bearer {{api_key_a}}".to_string(),
            key_b_header: "Authorization: Bearer {{api_key_b}}".to_string(),
            rls_ref: [
                "{{".to_string(),
                "rls_".to_string(),
                module.clone(),
                "_id".to_string(),
                "}}".to_string(),
            ]
            .concat(),
            not_contains_assert: format!(
                "jsonpath \"$.data[*].id\" not contains \"{{{{rls_{module}_id}}}}\""
            ),
        };

        Ok(vec![
            GeneratedFile {
                path: self.output_dir.join("hurl").join("01_auth.hurl"),
                content: render_template(tera, "hurl/auth.tera", &with_kind(&AuthKind::Auth))?,
            },
            GeneratedFile {
                path: self
                    .output_dir
                    .join("hurl")
                    .join("03_scope_denial_403.hurl"),
                content: render_template(
                    tera,
                    "hurl/auth.tera",
                    &with_kind(&AuthKind::ScopeDenial),
                )?,
            },
            GeneratedFile {
                path: self
                    .output_dir
                    .join("hurl")
                    .join("04_cross_tenant_404.hurl"),
                content: render_template(
                    tera,
                    "hurl/auth.tera",
                    &with_kind(&AuthKind::CrossTenant),
                )?,
            },
            GeneratedFile {
                path: self.output_dir.join("hurl").join(ISOLATION_FILE),
                content: render_template(tera, "hurl/rls_isolation.tera", &rls)?,
            },
        ])
    }
}

/// Resolve the route segment for a schema: entity_config override, then the
/// schema's `api_path_segment`, then the lowercased title.
async fn route_segment_for(config: &DomainConfig, domain: &str, schema: &SchemaNode) -> String {
    let entity_config = config
        .domains
        .get(domain)
        .and_then(|entry| entry.get_entity_config(&schema.title));
    resolve_path_segment_with_config(entity_config, schema, config)
}

/// Resolve a ref target schema: exact title first, then title +
/// `type_suffix` (the mox/JSON alias chain), then — for a path-style JSON
/// `$ref` (`../../common/json/EventBaseType.json`) — the filename stem as a
/// title. JSON ingestion stores the RAW `$ref` path in `ref_target`, so without
/// the stem fallback a `$ref`-to-entity is never resolved and its required FK
/// is omitted from the contract body (the RsvpType.event 422).
async fn resolve_ref_target(
    db: &dyn GraphQuerier,
    type_suffix: &str,
    ref_target: &str,
) -> Option<SchemaNode> {
    if let Ok(Some(schema)) = schema_by_name(db, ref_target, type_suffix).await {
        return Some(schema);
    }
    let stem = codegraph_core::types::codelist_enum_name_from_ref(&Some(ref_target.to_string()))?;
    if stem == ref_target {
        return None;
    }
    schema_by_name(db, &stem, type_suffix).await.ok().flatten()
}

/// The required FK parents of an entity: required, scalar, non-null
/// properties whose resolved target is a generated ENTITY — a direct
/// `EntityReference` **or** a value-object ref that resolves to an entity
/// (the JSON `$ref`-to-VO-that-auto-classifies-as-entity shape, e.g.
/// `RsvpType.event -> EventBaseType`). Both project as a `{name}_id` FK column
/// on the child (the DTO plane's `resolve_fk_column_name` contract), so both
/// must be seeded by a preamble POST. Skipped above depth 0 so parent payloads
/// never recurse (self/cyclic required refs terminate).
async fn resolve_fk_parents(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
    api_version: &str,
    depth: usize,
) -> Result<Vec<FkParent>> {
    if depth > 0 {
        return Ok(vec![]);
    }
    let type_suffix = &config.defaults.type_suffix;
    let props = db.get_properties(&schema.title).await?;
    let mut parents = Vec::new();
    for prop in props {
        if !prop.is_required || prop.is_array || prop.is_nullable {
            continue;
        }
        // The graph edge first (`$ref`/resolved ref target), then — for a
        // `*_id` column with no edge at all — the shared name-convention
        // resolver (issue #806: `vendor_id` on an entity whose model spells
        // the reference as a plain column). One resolver, shared with the
        // e2e fixture planes, so the contract and the UI seeds seed the same
        // parent.
        let parent = match prop.ref_target.clone() {
            Some(target) => {
                // Prefer the graph's resolved ref edge (title-accurate even
                // when the filename and title differ); fall back to the string
                // resolver for graphs that carry no edge.
                match db.get_property_ref_target(&prop.name, &schema.title).await {
                    Ok(Some(parent)) => parent,
                    _ => match resolve_ref_target(db, type_suffix, &target).await {
                        Some(parent) => parent,
                        None => continue,
                    },
                }
            }
            None => {
                match crate::fk_convention::resolve_convention_ref(
                    db,
                    &prop,
                    Some(domain),
                    &schema.title,
                )
                .await
                {
                    Some(parent) => parent,
                    None => continue,
                }
            }
        };
        // Only a resolved ENTITY can be created by a preamble POST. Pure value
        // objects/codelists/wrappers have no route (and no `{name}_id` DTO
        // field); they are omitted from the body by `payload_fields`.
        if !parent.is_entity {
            continue;
        }
        // The parent can live in another domain (a cross-bounded-context
        // `refers`); its route, payload config and URL all use THAT domain.
        let parent_domain = parent.domain.clone().unwrap_or_else(|| domain.to_string());
        // The FK column the DTO exposes (VO→entity refs included). `event` →
        // `event_id`; an already-suffixed name is idempotent.
        let json_name = codegraph_core::types::ensure_id_suffix(&prop.rust_field_name());
        // Boxed: the parent's payload resolution recurses back into
        // resolve_fk_parents (depth+1); the guard above terminates it but
        // the compiler still needs the future boxed.
        let parent_body = Box::pin(minimal_body_for(
            db,
            config,
            &parent_domain,
            &parent,
            api_version,
            depth + 1,
        ))
        .await?;
        let parent_segment = route_segment_for(config, &parent_domain, &parent).await;
        let capture = format!("parent_{json_name}");
        parents.push(FkParent {
            domain: parent_domain,
            module: parent.pg_table_name().clone(),
            route_segment: parent_segment,
            json_name,
            capture,
            create_body: parent_body,
        });
    }
    Ok(parents)
}

/// The create/PUT payload lines and GET echo asserts for one entity.
///
/// Returns `(create_lines, create_echo, update_lines, update_echo)` —
/// deterministic per type: strings get `-v2` on update, numbers increment,
/// booleans flip, codelists move to the second enum code. Required fields
/// only, MINUS the workflow-managed status/approval fields and configured
/// `dto.immutable_fields`: the generated Create/Update DTOs carry
/// `deny_unknown_fields` and exclude those fields, so a contract body
/// carrying them 422s (the WS2 live-gate finding — the exclusion set
/// mirrors `ddd::dto`'s workflow_excluded_fields and
/// `service_ops::state_field_is_dto_updatable`).
/// The machine seed facts the payload builder needs: the bound status field
/// (snake_case — the generated DTO's spelling) and the machine's declared
/// initial state (issue #752). `None` for a machine-less entity.
async fn machine_seed(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
) -> Option<(String, String)> {
    let workflow_field = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(&schema.title))
        .and_then(|ec| ec.workflow.as_ref())
        .map(|wf| wf.status_field.as_str());
    let surface =
        crate::machines::machine_surface_for_entity(db, &schema.title, workflow_field).await?;
    Some((
        codegraph_naming::to_snake_case(&surface.status_field),
        surface.initial_state,
    ))
}

#[allow(clippy::type_complexity)]
async fn payload_fields(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
    fk_captures: &[(String, String)],
    machine: Option<(&str, &str)>,
) -> Result<(Vec<String>, Vec<String>, Vec<String>, Vec<String>)> {
    let props = db.get_properties(&schema.title).await?;
    let entity_cfg = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(&schema.title));
    let mut excluded: Vec<String> = entity_cfg
        .and_then(|ec| ec.workflow.as_ref())
        .map(|wf| {
            let mut fields = vec![wf.status_field.clone()];
            if let Some(ref approval) = wf.approval_status_field {
                fields.push(approval.clone());
            }
            fields
        })
        .unwrap_or_default();
    if let Some(ec) = entity_cfg {
        excluded.extend(ec.dto.immutable_fields.iter().cloned());
    }
    let is_excluded = |name: &str| {
        excluded
            .iter()
            .any(|f| codegraph_naming::to_snake_case(f) == name)
    };

    let mut create = Vec::new();
    let mut echo = Vec::new();
    let mut update = Vec::new();
    let mut update_echo = Vec::new();

    for prop in &props {
        let name = &prop.rust_field_name();
        if matches!(name.as_str(), "id" | "created_at" | "updated_at") {
            continue;
        }
        if prop.is_array {
            continue;
        }
        if is_excluded(name) {
            continue;
        }
        if prop.is_nullable || !prop.is_required {
            continue;
        }
        // A convention-resolved FK (issue #806) carries no `$ref`, so no kind
        // arm below would emit it and the `_` arm would scaffold a literal
        // uuid — which fails the FK it is supposed to satisfy. Wire the parent
        // capture before the kind dispatch; every real FK arm below matches
        // the same capture, so this is equivalent for them.
        let fk_json_name = codegraph_core::types::ensure_id_suffix(name);
        if let Some((_, capture)) = fk_captures.iter().find(|(n, _)| *n == fk_json_name) {
            let value = "\"{{".to_string() + capture + "}}\"";
            create.push(format!(r#"  "{fk_json_name}": {value}"#));
            echo.push(format!(r#"jsonpath "$.data.{fk_json_name}" == {value}"#));
            update.push(format!(r#"  "{fk_json_name}": {value}"#));
            update_echo.push(format!(r#"jsonpath "$.data.{fk_json_name}" == {value}"#));
            continue;
        }
        match prop.effective_kind() {
            Some(RefClassificationKind::ValueObject)
            | Some(RefClassificationKind::StructuredWrapper) => {
                // A value-object `$ref` that resolves to a generated ENTITY
                // (the `RsvpType.event -> EventBaseType` shape) projects as a
                // `{name}_id` FK on the create DTO and must carry the parent
                // capture. A pure embedded VO has no capture and stays out of
                // the body (its child table is not a create-time field).
                let json_name = codegraph_core::types::ensure_id_suffix(name);
                if let Some((_, capture)) = fk_captures.iter().find(|(n, _)| *n == json_name) {
                    let value = "\"{{".to_string() + capture + "}}\"";
                    create.push(format!(r#"  "{json_name}": {value}"#));
                    echo.push(format!(r#"jsonpath "$.data.{json_name}" == {value}"#));
                    update.push(format!(r#"  "{json_name}": {value}"#));
                    update_echo.push(format!(r#"jsonpath "$.data.{json_name}" == {value}"#));
                }
            }
            Some(RefClassificationKind::EntityReference) => {
                let json_name = codegraph_core::types::resolve_field(prop).rust_field_name;
                if let Some((_, capture)) = fk_captures.iter().find(|(n, _)| *n == json_name) {
                    // JSON string carrying a hurl variable reference:
                    // "{{capture}}" (plain literals — no format-string
                    // brace escaping).
                    let value = "\"{{".to_string() + capture + "}}\"";
                    create.push(format!(r#"  "{json_name}": {value}"#));
                    echo.push(format!(r#"jsonpath "$.data.{json_name}" == {value}"#));
                    update.push(format!(r#"  "{json_name}": {value}"#));
                    update_echo.push(format!(r#"jsonpath "$.data.{json_name}" == {value}"#));
                }
            }
            Some(RefClassificationKind::CodelistReference)
            | Some(RefClassificationKind::InlineEnum)
            | Some(RefClassificationKind::CodelistCheck) => {
                // Both codelist FKs and inline enums serialize as the enum's
                // code string in the DTO plane — the values live on the
                // ref target's graph node either way (the mox bridge and
                // the JSON codelist path both ingest EnumValues). The raw
                // ref target may be a $ref (`codelist/X.json#`) — normalize
                // to the bare schema title (the shared helper).
                let target = codegraph_core::types::codelist_enum_name_from_ref(&prop.ref_target);
                let Some(target) = target else {
                    continue;
                };
                let values = db.get_enum_values(&target).await.unwrap_or_default();
                if values.is_empty() {
                    continue;
                }
                // Issue #752: a machine-bound field seeds the machine's
                // DECLARED initial state, not the codelist's first declared
                // value. Upstream validates only `initial ∈ members`, so a
                // legal model may declare it anywhere in the enum; seeding
                // `values[0]` made `state_aware_legs` (which starts from the
                // graph's real `initial`) mis-verdict both ways.
                //
                // The UPDATE body keeps the initial too: the plain CRUD PUT
                // runs BEFORE the action legs, and a `.ddd` machine field is
                // not DTO-excluded (only domains.toml workflow fields are),
                // so moving it here would desync the simulation's starting
                // state.
                let machine_initial = machine
                    .filter(|(field, _)| *field == name.as_str())
                    .map(|(_, initial)| initial.to_string());
                let first = machine_initial
                    .clone()
                    .unwrap_or_else(|| values[0].value.clone());
                let second = if machine_initial.is_some() {
                    first.clone()
                } else {
                    values
                        .get(1)
                        .map(|v| v.value.clone())
                        .unwrap_or_else(|| first.clone())
                };
                create.push(format!(r#"  "{name}": "{first}""#));
                echo.push(format!(r#"jsonpath "$.data.{name}" == "{first}""#));
                update.push(format!(r#"  "{name}": "{second}""#));
                update_echo.push(format!(r#"jsonpath "$.data.{name}" == "{second}""#));
            }
            _ => {
                let (create_value, update_value) = fixture_pair(&schema.pg_table_name(), prop)
                    .map_err(|reason| {
                        crate::error::Error::Validation(format!(
                            "hurl contract fixture for {}.{}: {reason}",
                            schema.title, prop.name
                        ))
                    })?;
                create.push(format!(r#"  "{name}": {create_value}"#));
                echo.push(format!(r#"jsonpath "$.data.{name}" == {create_value}"#));
                update.push(format!(r#"  "{name}": {update_value}"#));
                update_echo.push(format!(r#"jsonpath "$.data.{name}" == {update_value}"#));
            }
        }
    }

    Ok((create, echo, update, update_echo))
}

/// Deterministic create/update fixture values for a scalar property, as JSON
/// literals.
///
/// Strings and numbers honour the property's declared bounds (issue #1043):
/// `.mox` `example` values win when present (checked against the pattern,
/// length and range), otherwise a value is derived from the pattern and
/// fitted to the bounds. A field no valid value can be produced for is an
/// error naming the field, rather than a contract known to fail with 422.
fn fixture_pair(
    module: &str,
    prop: &PropertyNode,
) -> std::result::Result<(String, String), String> {
    let pg = prop.pg_column_type().to_uppercase();
    let rust = prop.rust_field_type().to_uppercase();
    if pg.contains("BOOL") || rust.contains("BOOL") {
        return Ok(("true".into(), "false".into()));
    }
    if pg.contains("UUID") {
        return Ok((
            "\"00000000-0000-0000-0000-000000000001\"".into(),
            "\"00000000-0000-0000-0000-000000000001\"".into(),
        ));
    }
    let constraints = crate::validation::sample::FieldConstraints {
        pattern: prop.pattern.as_deref(),
        min_length: prop.min_length,
        max_length: prop.max_length,
        minimum: prop.minimum,
        maximum: prop.maximum,
        examples: &prop.examples,
    };
    let is_integer = ["BIGINT", "INT", "INTEGER", "SMALLINT"]
        .iter()
        .any(|p| pg.starts_with(p))
        || rust.contains("I64")
        || rust.contains("I32");
    if is_integer
        || ["NUMERIC", "DECIMAL", "DOUBLE", "REAL", "FLOAT"]
            .iter()
            .any(|p| pg.starts_with(p))
    {
        return crate::validation::sample::numeric_samples(is_integer, &constraints);
    }
    if pg.starts_with("DATE") {
        return Ok(("\"2026-01-01\"".into(), "\"2026-01-01\"".into()));
    }
    if pg.starts_with("TIMESTAMP") {
        return Ok((
            "\"2026-01-01T00:00:00Z\"".into(),
            "\"2026-01-01T00:00:00Z\"".into(),
        ));
    }
    let (create, update) = crate::validation::sample::string_samples(module, &constraints)?;
    Ok((json_string(&create), json_string(&update)))
}

/// A JSON string literal (quotes and escapes included).
fn json_string(value: &str) -> String {
    serde_json::Value::String(value.to_string()).to_string()
}

/// The minimal JSON create payload (required fields only) for a schema —
/// used for FK-parent preamble POSTs and the auth-suite bodies.
async fn minimal_body_for(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
    api_version: &str,
    depth: usize,
) -> Result<String> {
    let (create_body, _, _, _, _) =
        payload_sections(db, config, domain, schema, api_version, depth).await?;
    Ok(create_body)
}

/// An entity's payload sections:
/// `(create_body, echo_asserts, update_body, update_asserts, fk_parents)`.
#[allow(clippy::type_complexity)]
async fn payload_sections(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
    api_version: &str,
    depth: usize,
) -> Result<(String, String, String, String, Vec<FkParent>)> {
    let fk_parents = resolve_fk_parents(db, config, domain, schema, api_version, depth).await?;
    let captures: Vec<(String, String)> = fk_parents
        .iter()
        .map(|p| (p.json_name.clone(), p.capture.clone()))
        .collect();
    let machine = machine_seed(db, config, domain, schema).await;
    let (create, echo, update, update_echo) = payload_fields(
        db,
        config,
        domain,
        schema,
        &captures,
        machine
            .as_ref()
            .map(|(field, initial)| (field.as_str(), initial.as_str())),
    )
    .await?;

    let body = |lines: &[String]| -> String {
        if lines.is_empty() {
            "{}".to_string()
        } else {
            format!("{{\n{}\n}}", lines.join(",\n"))
        }
    };
    Ok((
        body(&create),
        echo.join("\n"),
        body(&update),
        update_echo.join("\n"),
        fk_parents,
    ))
}

/// One hop in a child entity's nesting chain: the parent row the nested
/// route runs under, the capture its preamble POST introduces, and the
/// parent's own create URL + minimal payload.
struct NestingHop {
    module: String,
    route_segment: String,
    /// The child-side FK column the config declares (`parent_ref`), which
    /// doubles as the child-schema property name when the schema carries
    /// the FK — payload fields reference the hop's capture through it.
    fk_json_name: String,
    capture_name: String,
    create_url: String,
    create_body: String,
}

/// The parents the entity's route runs under, outermost first (the router's
/// nesting, [`RouteTopology`]). A root entity yields an empty chain.
async fn resolve_nesting_chain(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    domain: &str,
    schema: &SchemaNode,
    api_version: &str,
) -> Result<Vec<NestingHop>> {
    let candidates = db.get_parent_candidates().await?;
    let route = RouteTopology::resolve(db, config, domain, &schema.title, &candidates).await?;
    let mut hops: Vec<NestingHop> = Vec::new();
    for ancestor in route.ancestors.iter().rev() {
        let parent = db
            .get_schema_in_domain(&ancestor.title, domain)
            .await?
            .ok_or_else(|| Error::SchemaNotFound(ancestor.title.clone()))?;
        // The parent's own minimal payload; depth 1 skips ITS FK preamble
        // recursion (the guard in `resolve_fk_parents`) — a parent with
        // required FKs is seeded by its own contract file.
        let create_body = minimal_body_for(db, config, domain, &parent, api_version, 1).await?;
        hops.push(NestingHop {
            capture_name: format!("{}_id", ancestor.module_name),
            module: ancestor.module_name.clone(),
            route_segment: ancestor.path_segment.clone(),
            fk_json_name: ancestor.fk_column.clone(),
            create_url: format!(
                "{{{{base_url}}}}/api/{api_version}/{domain}/{}",
                ancestor.path_segment
            ),
            create_body,
        });
    }
    Ok(hops)
}

/// Assemble one entity's full template context.
#[allow(clippy::too_many_arguments)]
async fn build_entity_contract(
    db: &dyn GraphQuerier,
    domain: &str,
    schema: &SchemaNode,
    api_version: &str,
    nn: &str,
    config: &DomainConfig,
    project: &ProjectConfig,
    rules_guards: bool,
) -> Result<EntityContractCtx> {
    // The config-declared nesting chain (empty for roots): each hop's
    // preamble POST creates the parent row and captures its id, and the
    // entity's own URLs nest under the parent's collection.
    let nesting = resolve_nesting_chain(db, config, domain, schema, api_version).await?;

    // Required-FK parents of the entity itself. The nesting chain owns the
    // parent FK capture when the schema carries that property — drop it
    // from the FK resolution so the parent is created exactly once.
    let mut fk_parents = resolve_fk_parents(db, config, domain, schema, api_version, 0).await?;
    let child_cfg = config
        .domains
        .get(domain)
        .and_then(|d| d.get_entity_config(&schema.title));
    let child_parent_ref = child_cfg.and_then(|ec| ec.parent_ref.clone());
    if let Some(ref parent_ref) = child_parent_ref {
        fk_parents.retain(|p| p.json_name != *parent_ref);
    }

    let operations = resolve_entity_operations(db, config, domain, &schema.title).await;
    let has = |op: &str| operations.iter().any(|o| o == op);

    let segment = route_segment_for(config, domain, schema).await;
    let module = &schema.pg_table_name();
    let domain_base = format!("{{{{base_url}}}}/api/{api_version}/{domain}");
    let mut entity_url = domain_base.clone();
    for hop in &nesting {
        entity_url.push_str(&format!(
            "/{}/{{{{{}}}}}",
            hop.route_segment, hop.capture_name
        ));
    }
    entity_url.push_str(&format!("/{segment}"));

    let capture_name = format!("{module}_id");
    let capture_ref = ["{{".to_string(), capture_name.clone(), "}}".to_string()].concat();

    let mut fk_parent_sections = Vec::new();
    for hop in &nesting {
        fk_parent_sections.push(ContractSection {
            body: format!(
                "# Parent {} — the nested route requires a parent row, id captured\n\
                 POST {}\n\
                 Authorization: Bearer {{{{api_key}}}}\n\
                 {}\n\
                 \n\
                 HTTP 201\n\
                 [Captures]\n\
                 {}: jsonpath \"$.data.id\"",
                hop.module, hop.create_url, hop.create_body, hop.capture_name,
            ),
        });
    }
    for parent in &fk_parents {
        let parent_domain_base = format!("{{{{base_url}}}}/api/{api_version}/{}", parent.domain);
        let parent_url = format!("{parent_domain_base}/{}", parent.route_segment);
        fk_parent_sections.push(ContractSection {
            body: format!(
                "# Required FK parent {} — created first, id captured\n\
                 POST {}\n\
                 Authorization: Bearer {{{{api_key}}}}\n\
                 {}\n\
                 \n\
                 HTTP 201\n\
                 [Captures]\n\
                 {}: jsonpath \"$.data.id\"",
                parent.module, parent_url, parent.create_body, parent.capture,
            ),
        });
    }

    // Payload fields: the FK-parent captures plus the nesting chain's
    // parent captures (a child schema carrying the parent-FK property
    // references the nesting preamble's capture).
    let mut captures: Vec<(String, String)> = fk_parents
        .iter()
        .map(|p| (p.json_name.clone(), p.capture.clone()))
        .collect();
    for hop in &nesting {
        captures.push((hop.fk_json_name.clone(), hop.capture_name.clone()));
    }
    let machine = machine_seed(db, config, domain, schema).await;
    let (create, echo, update, update_echo) = payload_fields(
        db,
        config,
        domain,
        schema,
        &captures,
        machine
            .as_ref()
            .map(|(field, initial)| (field.as_str(), initial.as_str())),
    )
    .await?;
    let body = |lines: &[String]| -> String {
        if lines.is_empty() {
            "{}".to_string()
        } else {
            format!("{{\n{}\n}}", lines.join(",\n"))
        }
    };
    let create_body = body(&create);
    let echo_asserts = echo.join("\n");
    let update_body = body(&update);
    let update_asserts = update_echo.join("\n");

    // Design-invariant contract legs (DD5, issue #666 slice 4e). The SAME
    // plan-membership gate the handler uses — the predicate fns exist only
    // when the `rules` generator runs. Silent for every entity without
    // invariants: byte-identical contract.
    let invariant_facts = if rules_guards {
        invariant_contract_facts(
            db,
            config,
            domain,
            schema,
            &entity_url,
            &create_body,
            &update_body,
        )
        .await?
    } else {
        InvariantContractFacts {
            create_sections: Vec::new(),
            update_denied: false,
            update_note: None,
        }
    };

    // `?include=` contract legs (issue #781 P2). Resolved through the SAME
    // entity gate the handler hydrates from, so the contract can only assert
    // a surface the handler serves. Silent for every entity with no include
    // surface: byte-identical contract.
    let lifecycle = lifecycle::lifecycle_contract(
        db,
        config,
        project,
        &lifecycle::LifecycleContractInputs {
            domain,
            title: &schema.title,
            entity_url: &entity_url,
            capture_ref: &capture_ref,
            create_body: &create_body,
            has_delete: has("delete"),
            is_root: nesting.is_empty(),
        },
    )
    .await?;
    let list_url = format!(
        "{entity_url}?page=0&page_size=10{}",
        lifecycle.read_query.replace('?', "&")
    );
    let range_filter_sections = if has("list") {
        range_filter_sections(db, config, domain, schema, &list_url).await?
    } else {
        Vec::new()
    };
    let business_id_sections = if has("create") && has("read") && has("list") {
        business_id_sections(
            db,
            project,
            schema,
            child_cfg,
            &BusinessIdLeg {
                item_url: &format!("{entity_url}/{capture_ref}{}", lifecycle.read_query),
                list_url: &list_url,
                capture_name: &capture_name,
            },
        )
        .await?
    } else {
        Vec::new()
    };
    let include_sections = include::include_sections(
        db,
        config,
        project,
        domain,
        schema,
        &entity_url,
        &capture_ref,
        &list_url,
        &create_body,
        has("create"),
        has("read"),
        has("list"),
        api_version,
        &lifecycle.read_query,
    )
    .await?;

    // `?include_deleted=` toggle leg (issue #792). The entity's own
    // read-plane auditable decision gates the leg — the contract cannot pin
    // a toggle the handler does not serve. Silent for non-auditable
    // entities: byte-identical contract.
    let include_deleted_sections = include_deleted::include_deleted_sections(
        db,
        config,
        domain,
        schema,
        &entity_url,
        module,
        &create_body,
        has("create"),
        has("read"),
        has("delete"),
        &lifecycle.read_query,
    )
    .await?;

    let machine_sections = machine::machine_sections(
        db,
        config,
        domain,
        &schema.title,
        &machine::MachineLegInputs {
            entity_url: &entity_url,
            capture_ref: &capture_ref,
            create_body: &create_body,
            update_body: &update_body,
            has_create: has("create"),
            has_update: has("update"),
        },
    )
    .await;
    // Issue #1091: a versioned entity's If-Match legs ride the same slot,
    // after the update roundtrip they reuse (only when it pins 200).
    let mut machine_sections = machine_sections;
    if has("update")
        && has("read")
        && !invariant_facts.update_denied
        && crate::lifecycle::EntityLifecycle::resolve(db, config, domain, &schema.title)
            .await?
            .optimistic_lock
    {
        machine_sections.extend(version::version_sections(&version::VersionLegInputs {
            entity_url: &entity_url,
            capture_ref: &capture_ref,
            update_body: &update_body,
            read_query: &lifecycle.read_query,
        }));
    }

    Ok(EntityContractCtx {
        domain: domain.to_string(),
        module: module.clone(),
        nn: nn.to_string(),
        has_list: has("list"),
        has_create: has("create"),
        has_read: has("read"),
        has_update: has("update"),
        has_delete: has("delete"),
        list_url: list_url.clone(),
        item_url_base: entity_url.clone(),
        create_url: entity_url.clone(),
        auth_header: "Authorization: Bearer {{api_key}}".to_string(),
        fk_parent_sections,
        create_body: create_body.clone(),
        capture_name: capture_name.clone(),
        capture_ref: capture_ref.clone(),
        create_asserts: r#"jsonpath "$.data.id" exists"#,
        echo_asserts,
        minimal_body: create_body.clone(),
        update_body,
        update_asserts,
        invariant_sections: invariant_facts.create_sections,
        update_invariant_denied: invariant_facts.update_denied,
        update_invariant_note: invariant_facts.update_note,
        include_sections,
        business_id_sections,
        include_deleted_sections,
        read_query: lifecycle.read_query,
        lifecycle_sections: lifecycle.sections,
        machine_sections,
        range_filter_sections,
    })
}

#[cfg(test)]
mod tests;
