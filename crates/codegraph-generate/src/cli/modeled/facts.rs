//! The API routes a command can be bound to, gathered from the graph with
//! the same helpers the API generators use.
//!
//! The resolver works over plain data ([`ApiCatalog`]) so each precedence
//! branch can be tested without a graph; [`ApiCatalog::from_graph`] fills it
//! from the routes the server actually mounts:
//!
//! - service operations: [`crate::ddd::service_ops::routes_for_entity`],
//!   addressed exactly as `templates/api/router.tera` mounts them;
//! - mox operations: [`crate::api::handler::routable_mox_ops`],
//!   `POST {base}/{id}/op/{snake}`;
//! - HTTP-exposed functions: [`crate::ddd::functions_api::bound_functions`],
//!   `POST /api/{v}/{domain}/{fn}`;
//! - the base path: [`crate::ifml::api_paths::resolve_entity_api`].

use std::collections::BTreeMap;

use codegraph_config::DomainConfig;
use codegraph_core::traits::GraphQuerier;

use super::types::TypeUniverse;
use crate::ddd::service_ops::{BodyRenderContext, ExecutionKind, ServiceOpRoute};

/// Which plane serves an operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpKind {
    /// A `.ddd` service operation of `service`.
    Service { service: String },
    /// A mox class operation.
    Mox,
    /// An HTTP-exposed modeled function.
    Function,
    /// Mounted under a parent's record (an aggregate child operation, or
    /// any operation of a nested entity), so a command cannot address it
    /// from the entity alone.
    Child,
}

/// Whether a route addresses the collection or one record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpAddress {
    Collection,
    Instance,
}

/// The HTTP method a route is served on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpMethod {
    Post,
    /// The HTTP `QUERY` method (checked SQL reads, decision evaluations).
    Query,
}

impl OpMethod {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "POST",
            Self::Query => "QUERY",
        }
    }
}

/// One input an operation reads from its request body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpInput {
    /// The wire name: the input's authored name.
    pub name: String,
    /// The input's type, as the model names it.
    pub type_ref: String,
    pub required: bool,
    /// The input names the addressed record itself (a parameter typed as
    /// the entity on an item-addressed route): the path `{id}` supplies
    /// it, so it is never a body field.
    pub record: bool,
}

/// One operation a command may invoke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpFacts {
    pub kind: OpKind,
    /// The operation's authored name.
    pub name: String,
    pub address: OpAddress,
    pub method: OpMethod,
    /// The full route, with `{id}` where an item-addressed route takes the
    /// record id.
    pub route: String,
    pub inputs: Vec<OpInput>,
    /// The reason the route answers 501, when it is an unlowered seam.
    pub seam: Option<String>,
}

/// One entity's routable operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityFacts {
    /// The name diagnostics use: the schema title, which for a mox class is
    /// the class name as written.
    pub class: String,
    /// The generated schema title.
    pub title: String,
    pub domain: String,
    /// The collection path (`/api/v1/support/ticket`).
    pub base_path: String,
    pub ops: Vec<OpFacts>,
    /// Names of the entity's `protected` operations, which have no route.
    pub protected: Vec<String>,
}

/// Everything the resolver may bind a command to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApiCatalog {
    /// Keyed by schema title. A manifest action's `resolved_target` names
    /// the model class; [`ApiCatalog::entity`] matches it exactly, then with
    /// the configured type suffix.
    pub entities: BTreeMap<String, EntityFacts>,
    /// Every HTTP-exposed modeled function, entity-less domains included.
    /// A target-less action resolves against these by name (issue #1030):
    /// functions are domain-level, so no entity is needed to address one.
    pub functions: Vec<OpFacts>,
    pub types: TypeUniverse,
}

impl ApiCatalog {
    /// The entity a model class name denotes: exact title, then title +
    /// type suffix (the `wire_alias_refs` chain).
    #[must_use]
    pub fn entity(&self, class: &str) -> Option<&EntityFacts> {
        self.entities.get(class).or_else(|| {
            let suffix = &self.types.type_suffix;
            if suffix.is_empty() {
                None
            } else {
                self.entities.get(&format!("{class}{suffix}"))
            }
        })
    }
}

/// The address, method and route of a service operation, exactly as
/// `templates/api/router.tera` mounts it.
pub(crate) fn service_route_shape(
    base: &str,
    execution: &ExecutionKind,
    snake: &str,
) -> (OpAddress, OpMethod, String) {
    let collection = format!("{base}/actions/{snake}");
    let item = format!("{base}/{{id}}/actions/{snake}");
    match execution {
        ExecutionKind::SqlRead { .. } => (OpAddress::Collection, OpMethod::Query, collection),
        ExecutionKind::Evaluate { .. } => (OpAddress::Instance, OpMethod::Query, item),
        ExecutionKind::Create { .. } => (OpAddress::Collection, OpMethod::Post, collection),
        ExecutionKind::ProjectionRead { plan } if plan.collection => {
            (OpAddress::Collection, OpMethod::Post, collection)
        }
        _ => (OpAddress::Instance, OpMethod::Post, item),
    }
}

/// The last `::`/`.` segment of a type name.
fn short_name(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

fn type_name(value: &serde_json::Value) -> String {
    let slot = crate::ddd::signature::signature_type(value);
    if let Some(class) = slot.class_name() {
        return short_name(class).to_string();
    }
    match slot.as_domain() {
        Some(t) => t
            .qualified_name()
            .map(|q| short_name(&q).to_string())
            .unwrap_or_else(|| slot.describe()),
        None => slot.describe(),
    }
}

fn is_required(multiplicity: Option<&serde_json::Value>) -> bool {
    multiplicity
        .and_then(|m| m.get("lower"))
        .and_then(serde_json::Value::as_u64)
        .is_none_or(|lower| lower > 0)
}

fn service_inputs(
    models: &[codegraph_core::types::DddModelGraph],
    route: &ServiceOpRoute,
    entity_title: &str,
    type_suffix: &str,
    address: OpAddress,
) -> Vec<OpInput> {
    let Some(op) = models
        .iter()
        .flat_map(|m| &m.services)
        .filter(|s| s.name == route.service)
        .flat_map(|s| &s.operations)
        .find(|o| o.name == route.op_name)
    else {
        return Vec::new();
    };
    op.params
        .iter()
        .map(|p| {
            let type_ref = type_name(&p.type_json);
            OpInput {
                record: address == OpAddress::Instance
                    && (type_ref == entity_title
                        || (!type_suffix.is_empty()
                            && format!("{type_ref}{type_suffix}") == entity_title)),
                name: p.name.clone(),
                required: is_required(p.multiplicity.as_ref()),
                type_ref,
            }
        })
        .collect()
}

impl ApiCatalog {
    /// Gather the catalog for every entity of every domain.
    ///
    /// # Errors
    /// A graph read fails.
    pub async fn from_graph(
        db: &dyn GraphQuerier,
        config: &DomainConfig,
        api_version: &str,
        body: &BodyRenderContext,
    ) -> crate::error::Result<Self> {
        let type_suffix = config.defaults.type_suffix.clone();
        let models = db.get_ddd_models().await?;
        let functions = crate::ddd::functions_api::bound_functions(db, config).await?;
        let mox_operations = db.get_mox_operations().await?;
        let mut catalog = Self {
            entities: BTreeMap::new(),
            functions: Vec::new(),
            types: TypeUniverse {
                type_suffix: type_suffix.clone(),
                ..TypeUniverse::default()
            },
        };
        for codelist in db.list_codelists().await? {
            let values = db
                .get_enum_values(&codelist.name)
                .await?
                .into_iter()
                .map(|v| v.value)
                .collect();
            catalog.types.enums.insert(codelist.name.clone(), values);
        }
        // Protected operations have no route, so they cannot be traced to
        // an entity through the route plane; every protected name is kept
        // so a command naming one is told why it has no route.
        let protected: Vec<String> = models
            .iter()
            .flat_map(|m| &m.services)
            .flat_map(|s| &s.operations)
            .filter(|o| o.is_protected)
            .map(|o| o.name.clone())
            .collect();
        for domain in config.domains.keys() {
            for schema in db.list_schemas(Some(domain)).await? {
                if !schema.is_entity {
                    continue;
                }
                let class = schema.title.clone();
                catalog.types.entities.insert(class.clone());
                let Some(api) = crate::ifml::api_paths::resolve_entity_api(
                    db,
                    config,
                    &schema.title,
                    api_version,
                )
                .await
                else {
                    continue;
                };
                let base = api.base_path;
                // A nested (child-role) entity mounts every route under its
                // parent's record; the flat base path would not reach them.
                let nested =
                    crate::ifml::api_paths::entity_is_non_root(db, config, domain, &schema.title)
                        .await;
                let mut ops = Vec::new();
                let routes = crate::ddd::service_ops::routes_for_entity(
                    db,
                    config,
                    domain,
                    &schema.title,
                    body,
                )
                .await
                .map_err(crate::error::Error::Config)?;
                for route in &routes {
                    let (address, method, path) =
                        service_route_shape(&base, &route.execution, &route.snake);
                    let kind = match &route.execution {
                        _ if nested => OpKind::Child,
                        ExecutionKind::ChildOp { .. } => OpKind::Child,
                        _ => OpKind::Service {
                            service: route.service.clone(),
                        },
                    };
                    ops.push(OpFacts {
                        kind,
                        name: route.op_name.clone(),
                        address,
                        method,
                        route: path,
                        inputs: service_inputs(&models, route, &class, &type_suffix, address),
                        seam: match &route.execution {
                            ExecutionKind::Seam { reason } => Some(reason.clone()),
                            _ => None,
                        },
                    });
                }
                let entity_name = schema.rust_type_name().clone();
                for mox in
                    crate::api::handler::routable_mox_ops(db, &schema.title, &entity_name).await
                {
                    let source = mox_operations
                        .iter()
                        .find(|o| o.name == mox.name && o.class == schema.title);
                    ops.push(OpFacts {
                        kind: if nested { OpKind::Child } else { OpKind::Mox },
                        name: mox.name.clone(),
                        address: OpAddress::Instance,
                        method: OpMethod::Post,
                        route: format!(
                            "{base}/{{id}}/op/{}",
                            codegraph_naming::to_snake_case(&mox.name)
                        ),
                        inputs: source
                            .map(|o| {
                                o.params
                                    .iter()
                                    .map(|p| OpInput {
                                        name: p.name.clone(),
                                        type_ref: p.type_.clone(),
                                        required: true,
                                        record: false,
                                    })
                                    .collect()
                            })
                            .unwrap_or_default(),
                        seam: None,
                    });
                }
                ops.extend(
                    functions
                        .iter()
                        .filter(|f| {
                            f.is_http() && f.node.domain.as_deref() == Some(domain.as_str())
                        })
                        .map(|f| function_facts(f, domain, api_version)),
                );
                catalog.entities.insert(
                    class.clone(),
                    EntityFacts {
                        class,
                        title: schema.title.clone(),
                        domain: domain.clone(),
                        base_path: base,
                        ops,
                        protected: protected.clone(),
                    },
                );
            }
        }
        catalog.functions = functions
            .iter()
            .filter(|f| f.is_http())
            .filter_map(|f| {
                let domain = f.node.domain.as_deref()?;
                config
                    .domains
                    .contains_key(domain)
                    .then(|| function_facts(f, domain, api_version))
            })
            .collect();
        Ok(catalog)
    }
}

/// The route facts of one HTTP-exposed function: `POST /api/{v}/{domain}/{fn}`,
/// exactly as `functions_api.rs` mounts it in the domain router.
fn function_facts(
    function: &crate::ddd::functions_api::BoundFunction,
    domain: &str,
    api_version: &str,
) -> OpFacts {
    OpFacts {
        kind: OpKind::Function,
        name: function.node.name.clone(),
        address: OpAddress::Collection,
        method: OpMethod::Post,
        route: format!(
            "/api/{api_version}/{domain}/{}",
            crate::ddd::functions_api::fn_snake(&function.node.name)
        ),
        inputs: function
            .node
            .inputs
            .iter()
            .map(|i| OpInput {
                name: i.name.clone(),
                type_ref: i.type_ref.clone(),
                required: !i.is_optional,
                record: false,
            })
            .collect(),
        seam: None,
    }
}
