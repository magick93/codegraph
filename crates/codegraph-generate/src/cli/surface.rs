//! What the generated CLI offers for one entity.
//!
//! The command modules, the domain menus and `main.rs` read the same
//! [`CliSurface`], so a menu never lists a group without a command and a
//! command never calls a route the API does not mount. The facts come from
//! the planes that own them: routes from [`RouteTopology`], request fields
//! from the DTO plane, columns from the `.ifml` or the UI's list page.

use codegraph_config::DomainConfig;
use codegraph_core::class_title::names_title;
use codegraph_core::traits::GraphQuerier;
use codegraph_core::types::{PropertyNode, SchemaNode, resolve_field};
use codegraph_naming::{plural, to_kebab_case, to_words};
use codegraph_type_contracts::RefClassificationKind;
use serde::Serialize;

use crate::ProjectConfig;
use crate::db::ddl::business_id_property;
use crate::ddd::dto::{DtoContext, build_dto_context};
use crate::ddd::service_ops::dto_wire_key;
use crate::error::Result;
use crate::filter_fields::{
    FilterFieldInfo, NestedFilterFieldInfo, entity_filter_fields_with, resolve_nested_filter_fields,
};
use crate::resolved_entity::ResolvedEntity;
use crate::route_topology::{ChainEnd, RouteTopology, mounted_schema};

/// The most columns a list shows when no `.ifml` list chooses them.
const DEFAULT_COLUMNS: usize = 8;

/// The page size `--all` and `--limit` read with when the entity's search
/// declares no maximum.
const DEFAULT_MAX_PAGE_SIZE: u32 = 100;

/// Flags every command has (globals and clap's own).
const GLOBAL_FLAGS: &[&str] = &[
    "url",
    "api-key",
    "token",
    "profile",
    "insecure-storage",
    "output",
    "no-input",
    "help",
    "version",
];

/// The other flags of `create`.
const CREATE_FLAGS: &[&str] = &["from-file", "json"];

/// The other flags of `list`.
const LIST_FLAGS: &[&str] = &[
    "page",
    "page-size",
    "all",
    "limit",
    "columns",
    "sort",
    "order",
    "filter",
];

/// An entity's commands, by name.
#[derive(Debug, Clone, Serialize)]
pub struct CliSurface {
    pub title: String,
    pub entity_name: String,
    pub module_name: String,
    /// The entity's name in help text (`pay run`), and its plural.
    pub words: String,
    pub words_plural: String,
    /// What the entity is: its description's first sentence, else
    /// `Manage pay runs`.
    pub about: String,
    pub has_create: bool,
    pub has_read: bool,
    pub has_update: bool,
    pub has_delete: bool,
    pub has_list: bool,
    pub has_workflow: bool,
    pub has_approval_status: bool,
    pub has_fts: bool,
    /// The records the entity's routes nest under, outermost first.
    pub parents: Vec<CliParent>,
    pub path_segment: String,
    pub business_id: Option<CliBusinessId>,
}

/// The record's own business id, beside its `id`.
#[derive(Debug, Clone, Serialize)]
pub struct CliBusinessId {
    /// The list's filter key.
    pub key: String,
    pub words: String,
    /// A command takes either id: some command takes one, and the API finds a
    /// record by this one.
    pub lookup: bool,
}

/// A record in the route above the entity: its id is a required flag.
#[derive(Debug, Clone, Serialize)]
pub struct CliParent {
    pub path_segment: String,
    /// The Rust field (`parent_pay_run_id`).
    pub ident: String,
    /// The flag without dashes (`pay-run-id`).
    pub long: String,
    pub words: String,
    /// The entity's own column holding this id (the nearest parent only).
    #[serde(skip)]
    fk_column: Option<String>,
}

impl CliSurface {
    /// The surface of `title`, or `None` when the CLI offers no command for
    /// it: its domain is left out, the API mounts no route for it, or it has
    /// no operation (a record that exists only inside another one).
    pub async fn resolve(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        project: &ProjectConfig,
        domain: &str,
        title: &str,
    ) -> Result<Option<Self>> {
        if !project.cli_offers(domain) || mounted_schema(db, config, domain, title).await?.is_none()
        {
            return Ok(None);
        }
        let entity = ResolvedEntity::resolve(db, config, domain, title).await?;
        let candidates = db.get_parent_candidates().await?;
        let route = RouteTopology::resolve(db, config, domain, title, &candidates).await?;
        // Handlers bind a parent and a grandparent at most.
        if route.end != ChainEnd::Mounted || route.ancestors.len() > 2 {
            return Ok(None);
        }
        let workflow = entity.config.and_then(|c| c.workflow.as_ref());
        let has_workflow = workflow.is_some_and(|w| w.generate_action_endpoints);
        let by_id = has_workflow || ["read", "update", "delete"].iter().any(|op| entity.has(op));
        let props = db.get_properties_in_domain(title, domain).await?;
        let business_id = match business_id_property(&props) {
            Some(prop) => {
                let filters =
                    entity_filter_fields_with(db, &entity.designs, title, entity.config).await?;
                let key = resolve_field(prop).rust_field_name;
                Some(CliBusinessId {
                    words: to_words(bare(&key)),
                    lookup: by_id
                        && entity.has("list")
                        && filters.iter().any(|f| f.field_name == key),
                    key,
                })
            }
            None => None,
        };
        let words = to_words(&entity.schema.rust_type_name());
        let words_plural = plural(&words);
        let surface = Self {
            title: title.to_string(),
            entity_name: entity.schema.rust_type_name(),
            module_name: entity.schema.pg_table_name(),
            about: entity
                .schema
                .summary()
                .unwrap_or_else(|| format!("Manage {words_plural}")),
            words,
            words_plural,
            has_create: entity.has("create"),
            has_read: entity.has("read"),
            has_update: entity.has("update"),
            has_delete: entity.has("delete"),
            has_list: entity.has("list"),
            has_workflow,
            has_approval_status: workflow.is_some_and(|w| w.has_approvals()),
            // `search` is the list route's `?q=`.
            has_fts: entity.has_fts() && entity.has("list"),
            parents: parents(&route),
            path_segment: entity.path_segment.clone(),
            business_id,
        };
        Ok(surface.has_commands().then_some(surface))
    }

    /// Whether a command takes the business id instead of `id`.
    pub fn finds_by_business_id(&self) -> bool {
        self.business_id.as_ref().is_some_and(|own| own.lookup)
    }

    fn has_commands(&self) -> bool {
        self.has_create
            || self.has_read
            || self.has_update
            || self.has_delete
            || self.has_list
            || self.has_workflow
    }
}

/// The surfaces of a domain's entities, one per module.
pub async fn domain_surfaces(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    domain: &str,
    titles: &[String],
) -> Result<Vec<CliSurface>> {
    let mut out: Vec<CliSurface> = Vec::new();
    for title in titles {
        if let Some(surface) = CliSurface::resolve(db, config, project, domain, title).await?
            && !out.iter().any(|s| s.module_name == surface.module_name)
        {
            out.push(surface);
        }
    }
    Ok(out)
}

fn parents(route: &RouteTopology) -> Vec<CliParent> {
    let mut parents: Vec<CliParent> = route
        .ancestors
        .iter()
        .enumerate()
        .map(|(depth, ancestor)| CliParent {
            path_segment: ancestor.path_segment.clone(),
            ident: format!("parent_{}", ancestor.param_name),
            long: free_flag(&to_kebab_case(&ancestor.param_name), GLOBAL_FLAGS),
            words: to_words(&ancestor.entity_name),
            fk_column: (depth == 0).then(|| ancestor.fk_column.clone()),
        })
        .collect();
    parents.reverse();
    parents
}

/// `name`, or `field-{name}` when another flag has that name.
fn free_flag(name: &str, taken: &[&str]) -> String {
    if taken.contains(&name) {
        format!("field-{name}")
    } else {
        name.to_string()
    }
}

/// One request field: how a flag spells it and how its text becomes JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CliField {
    /// The JSON key.
    pub key: String,
    /// The Rust field of the flag (`field_title`).
    pub ident: String,
    /// The flag without dashes.
    pub long: String,
    /// How the CLI converts the text: see `Field::parse` in the generated
    /// `util.rs`. `json` has no flag.
    pub kind: &'static str,
    /// The values of a `choice`.
    pub values: Vec<String>,
    pub list: bool,
    pub required: bool,
    pub help: String,
    pub value_name: String,
}

/// A filter that also has a flag of its own.
#[derive(Debug, Clone, Serialize)]
pub struct CliFilter {
    pub key: String,
    pub ident: String,
    pub long: String,
    pub values: Vec<String>,
    pub help: String,
    pub value_name: String,
}

/// Everything an entity's command module renders from.
#[derive(Debug, Serialize)]
pub struct CliEntity {
    #[serde(flatten)]
    pub surface: CliSurface,
    pub domain: String,
    /// `create`'s fields with a flag.
    pub create_flags: Vec<CliField>,
    /// How many fields the flags fill, the parent's id included.
    pub flag_count: usize,
    /// `create`'s fields only JSON can give, and the required ones of them.
    pub create_json_only: Vec<String>,
    pub create_json_required: Vec<String>,
    /// The JSON key of the record's own business id: `create` makes one up
    /// when it is not given.
    pub own_id_key: Option<String>,
    /// The JSON key the nearest parent's id also fills.
    pub parent_key: Option<String>,
    pub update_fields: Vec<CliField>,
    pub filters: Vec<CliFilter>,
    pub filter_fields: Vec<FilterFieldInfo>,
    pub nested_filter_fields: Vec<NestedFilterFieldInfo>,
    /// The `--sort` values, empty when the API cannot sort.
    pub sort_fields: Vec<String>,
    /// A list's columns, and every column `--columns` takes.
    pub columns: Vec<String>,
    pub all_columns: Vec<String>,
    pub max_page_size: u32,
}

impl CliEntity {
    /// The commands of `title`; `None` as for [`CliSurface::resolve`].
    pub async fn resolve(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        project: &ProjectConfig,
        domain: &str,
        title: &str,
    ) -> Result<Option<Self>> {
        let Some(surface) = CliSurface::resolve(db, config, project, domain, title).await? else {
            return Ok(None);
        };
        let entity = ResolvedEntity::resolve(db, config, domain, title).await?;
        let props = db.get_properties_in_domain(title, domain).await?;
        let dto = build_dto_context(db, title, domain, config).await?;
        let request = RequestFields {
            db,
            project,
            schema: &entity.schema,
            props: &props,
            dto: &dto,
        };

        let mut taken: Vec<&str> = [GLOBAL_FLAGS, CREATE_FLAGS].concat();
        taken.extend(surface.parents.iter().map(|p| p.long.as_str()));
        let mut create = request.collect(&dto.workflow_excluded_fields, &taken).await;
        let parent_column = surface.parents.last().and_then(|p| p.fk_column.as_deref());
        let parent_key = parent_column.map(|column| request.wire(column));
        let parent_key = parent_key.filter(|key| create.iter().any(|f| &f.key == key));
        create.retain(|f| Some(&f.key) != parent_key.as_ref());
        let own_id_key = business_id_property(&props)
            .map(|prop| request.wire(&resolve_field(prop).rust_field_name))
            .filter(|key| create.iter().any(|f| &f.key == key && f.kind == "uuid"));
        for field in create
            .iter_mut()
            .filter(|f| Some(&f.key) == own_id_key.as_ref())
        {
            field.required = false;
            field.help.push_str(" (default: a new one)");
        }
        let (create_json, create_flags): (Vec<_>, Vec<_>) =
            create.into_iter().partition(|f| f.kind == "json");

        let filter_fields =
            entity_filter_fields_with(db, &entity.designs, title, entity.config).await?;
        let nested_filter_fields =
            resolve_nested_filter_fields(db, title, &surface.module_name, domain, config).await?;
        let search = entity.designs.search_for(title);
        let columns = CliColumns::resolve(db, config, project, domain, title, &request).await?;

        Ok(Some(Self {
            domain: domain.to_string(),
            create_json_only: create_json.iter().map(|f| f.key.clone()).collect(),
            create_json_required: create_json
                .into_iter()
                .filter(|f| f.required)
                .map(|f| f.key)
                .collect(),
            flag_count: create_flags.len() + usize::from(parent_key.is_some()),
            create_flags,
            own_id_key,
            parent_key,
            update_fields: request.collect(&dto.immutable_fields, &[]).await,
            filters: request.filters(&filter_fields, &surface.parents).await,
            filter_fields,
            nested_filter_fields,
            sort_fields: columns.sortable(search.map(|s| s.sorts.as_slice()), &props),
            columns: columns.default,
            all_columns: columns.all,
            max_page_size: search
                .and_then(|s| s.pagination.as_ref())
                .and_then(|p| p.max_limit)
                .unwrap_or(DEFAULT_MAX_PAGE_SIZE),
            surface,
        }))
    }
}

/// The DTO plane's request fields, as flags.
struct RequestFields<'a> {
    db: &'a dyn GraphQuerier,
    project: &'a ProjectConfig,
    schema: &'a SchemaNode,
    props: &'a [PropertyNode],
    dto: &'a DtoContext,
}

impl RequestFields<'_> {
    /// The JSON key of a DTO field.
    fn wire(&self, field: &str) -> String {
        dto_wire_key(bare(field), self.project.codegen.dto_key_casing)
    }

    /// The property a DTO field comes from (none for a composite's columns).
    fn property(&self, field: &str) -> Option<&PropertyNode> {
        self.props
            .iter()
            .find(|p| bare(&resolve_field(p).rust_field_name) == bare(field))
    }

    /// The values of the enum a field is typed with.
    async fn choices(&self, field: &str) -> Vec<String> {
        match self.property(field) {
            Some(prop)
                if matches!(
                    prop.effective_kind(),
                    Some(
                        RefClassificationKind::CodelistReference
                            | RefClassificationKind::CodelistCheck
                    )
                ) =>
            {
                crate::ui::common::resolve_codelist_values(self.db, prop, true).await
            }
            _ => Vec::new(),
        }
    }

    /// The fields a request takes: every DTO field but `excluded`, then the
    /// contained records. A field whose flag is in `taken` gets
    /// `--field-{name}`.
    async fn collect(&self, excluded: &[String], taken: &[&str]) -> Vec<CliField> {
        let mut out = Vec::new();
        for field in &self.dto.fields {
            if field.name == "id" || excluded.contains(&field.name) {
                continue;
            }
            let values = self.choices(&field.name).await;
            let structured = self.property(&field.name).is_some_and(|p| {
                p.effective_kind() == Some(RefClassificationKind::StructuredWrapper)
            });
            let kind = if structured {
                "json"
            } else if !values.is_empty() {
                "choice"
            } else {
                value_kind(&field.rust_type)
            };
            let name = bare(&field.name);
            out.push(CliField {
                key: self.wire(name),
                ident: format!("field_{name}"),
                long: free_flag(&to_kebab_case(name), taken),
                kind,
                value_name: value_name(kind, name),
                values,
                list: field.is_array,
                required: field.is_required,
                help: self
                    .property(name)
                    .and_then(|p| self.schema.field_summary(p))
                    .unwrap_or_else(|| help_or_words(&field.description, name)),
            });
        }
        for child in self.dto.child_dtos.iter().filter(|c| !c.is_media) {
            out.push(CliField {
                key: self.wire(&child.field_name),
                ident: String::new(),
                long: String::new(),
                kind: "json",
                values: Vec::new(),
                list: child.is_array,
                required: false,
                help: String::new(),
                value_name: String::new(),
            });
        }
        out
    }

    /// The direct filters, each with a flag.
    async fn filters(&self, fields: &[FilterFieldInfo], parents: &[CliParent]) -> Vec<CliFilter> {
        let mut taken: Vec<&str> = [GLOBAL_FLAGS, LIST_FLAGS].concat();
        taken.extend(parents.iter().map(|p| p.long.as_str()));
        let mut out = Vec::new();
        for field in fields {
            let name = bare(&field.field_name);
            let values = self.choices(name).await;
            // The API's own type: a filter on a reference may call itself text.
            let rust_type = self
                .dto
                .fields
                .iter()
                .find(|f| bare(&f.name) == name)
                .map_or(&field.rust_type, |f| &f.rust_type);
            let kind = if values.is_empty() {
                value_kind(rust_type)
            } else {
                "choice"
            };
            out.push(CliFilter {
                key: field.field_name.clone(),
                ident: format!("filter_{name}"),
                long: free_flag(&to_kebab_case(name), &taken),
                values,
                help: format!("Only those with this {}", to_words(name)),
                value_name: value_name(kind, name),
            });
        }
        out
    }
}

fn bare(field: &str) -> &str {
    field.strip_prefix("r#").unwrap_or(field)
}

fn help_or_words(description: &str, name: &str) -> String {
    if description.trim().is_empty() {
        let words = to_words(name);
        let mut chars = words.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => words,
        }
    } else {
        description.to_string()
    }
}

/// How the CLI turns a flag's text into a DTO type's JSON.
fn value_kind(rust_type: &str) -> &'static str {
    let base = rust_type
        .strip_prefix("Option<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(rust_type);
    match base.rsplit("::").next().unwrap_or(base) {
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" => "integer",
        "f32" | "f64" => "number",
        "Decimal" => "decimal",
        "bool" => "boolean",
        "Uuid" => "uuid",
        "NaiveDate" => "date",
        ty if ty.starts_with("DateTime<") || base.contains("DateTime<") => "datetime",
        "Value" => "json",
        _ => "text",
    }
}

fn value_name(kind: &str, field: &str) -> String {
    match kind {
        "integer" | "number" | "decimal" => "NUMBER".to_string(),
        "boolean" => "true|false".to_string(),
        "uuid" => "UUID".to_string(),
        "date" => "YYYY-MM-DD".to_string(),
        "datetime" => "RFC3339".to_string(),
        "choice" => codegraph_naming::to_snake_case(field).to_uppercase(),
        _ => "TEXT".to_string(),
    }
}

/// The columns of an entity's table output.
pub(crate) struct CliColumns {
    /// Shown without `--columns`.
    pub default: Vec<String>,
    all: Vec<String>,
    /// The API's `?sort=` keys.
    sortable: Vec<String>,
}

impl CliColumns {
    async fn resolve(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        project: &ProjectConfig,
        domain: &str,
        title: &str,
        request: &RequestFields<'_>,
    ) -> Result<Self> {
        let page =
            crate::ux::sort::resolve_list_columns(db, config, project, title, domain).await?;
        let mut all = vec!["id".to_string()];
        all.extend(
            request
                .dto
                .fields
                .iter()
                .map(|f| f.name.as_str())
                .chain(request.dto.child_dtos.iter().map(|c| c.field_name.as_str()))
                .filter(|name| *name != "id")
                .map(|name| request.wire(name)),
        );
        let modeled: Vec<String> = modeled_list_fields(db, config, title)
            .await?
            .iter()
            .filter_map(|name| {
                if name == "id" {
                    return Some(name.clone());
                }
                let prop = request
                    .props
                    .iter()
                    .find(|p| &p.name == name || bare(&p.rust_field_name()) == name)?;
                Some(request.wire(&resolve_field(prop).rust_field_name))
            })
            .filter(|key| all.contains(key))
            .collect();
        // `id` first, whatever the list names: `get`, `update` and `delete`
        // take it.
        let mut default = vec!["id".to_string()];
        if modeled.is_empty() {
            default.extend(
                page.ordered()
                    .into_iter()
                    .filter(|f| {
                        !f.is_array
                            && f.nested_type_name.is_none()
                            && f.structured_sub_fields.is_empty()
                    })
                    .map(|f| request.wire(&f.name))
                    .filter(|key| key != "id" && all.contains(key))
                    .take(DEFAULT_COLUMNS - 1),
            );
        } else {
            default.extend(modeled.into_iter().filter(|key| key != "id"));
        }
        Ok(Self {
            default,
            all,
            sortable: page
                .plan
                .as_ref()
                .map(|plan| crate::ux::sort::sort_plan_from_plan(plan).fields)
                .unwrap_or_default(),
        })
    }

    /// The `--sort` values: what the API sorts by, narrowed to the `.ddd`
    /// search's own list when it declares one.
    fn sortable(&self, declared: Option<&[String]>, props: &[PropertyNode]) -> Vec<String> {
        let Some(declared) = declared.filter(|d| !d.is_empty()) else {
            return self.sortable.clone();
        };
        self.sortable
            .iter()
            .filter(|key| {
                declared.iter().any(|name| {
                    name == *key
                        || props.iter().any(|p| {
                            &p.name == name && bare(&resolve_field(p).rust_field_name) == *key
                        })
                })
            })
            .cloned()
            .collect()
    }
}

/// The table columns of the entity `title`, for a modeled command that
/// prints its records.
pub(crate) async fn table_columns(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    project: &ProjectConfig,
    domain: &str,
    title: &str,
) -> Result<Vec<String>> {
    let schema = db
        .get_schema_in_domain(title, domain)
        .await?
        .ok_or_else(|| crate::error::Error::SchemaNotFound(title.to_string()))?;
    let props = db.get_properties_in_domain(title, domain).await?;
    let dto = build_dto_context(db, title, domain, config).await?;
    let request = RequestFields {
        db,
        project,
        schema: &schema,
        props: &props,
        dto: &dto,
    };
    Ok(
        CliColumns::resolve(db, config, project, domain, title, &request)
            .await?
            .default,
    )
}

/// The `fields:` of the first `.ifml` list over the entity, as written.
async fn modeled_list_fields(
    db: &dyn GraphQuerier,
    config: &DomainConfig,
    title: &str,
) -> Result<Vec<String>> {
    for view in db.get_ifml_view_containers().await? {
        for component in db.get_ifml_view_components(&view.name).await? {
            let over_entity = component
                .entity
                .as_deref()
                .is_some_and(|e| names_title(e, &config.defaults.type_suffix, title));
            if over_entity
                && matches!(component.component_type.as_str(), "list" | "table")
                && let Some(fields) = component.fields.filter(|f| !f.is_empty())
            {
                return Ok(fields);
            }
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_text_becomes_the_json_the_dto_reads() {
        for (rust_type, kind) in [
            ("String", "text"),
            ("i32", "integer"),
            ("i64", "integer"),
            ("f64", "number"),
            ("rust_decimal::Decimal", "decimal"),
            ("bool", "boolean"),
            ("uuid::Uuid", "uuid"),
            ("Uuid", "uuid"),
            ("chrono::NaiveDate", "date"),
            ("chrono::DateTime<chrono::Utc>", "datetime"),
            ("serde_json::Value", "json"),
        ] {
            assert_eq!(value_kind(rust_type), kind, "{rust_type}");
        }
    }

    #[test]
    fn a_field_never_takes_another_flags_name() {
        assert_eq!(free_flag("title", GLOBAL_FLAGS), "title");
        assert_eq!(free_flag("url", GLOBAL_FLAGS), "field-url");
    }

    #[test]
    fn a_field_without_a_description_is_named_in_words() {
        assert_eq!(help_or_words("", "refund_cents"), "Refund cents");
        assert_eq!(help_or_words("In cents", "refund_cents"), "In cents");
    }
}
