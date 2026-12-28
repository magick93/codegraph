use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, RwLock};

use async_trait::async_trait;

use crate::error::GraphError;
use crate::traits::GraphQuerier;
use crate::types::{
    ActionNode, ActorNode, ActorPolicyNode, ApiOperationNode, ApiResourceNode, CapabilityNode,
    CaseModelGraph, ChartDefinitionNode, ChartPropertyBinding, CodeList, CompositeColumn,
    CompositeRange, CompositionTree, ConditionNode, DataBindingResolution, DddModelGraph,
    DeployModelGraph, EnumValue, ErrorDefinitionNode, EventNode, EvtModelGraph, Extension,
    FunctionNode, GrantEdge, HttpEndpointNode, IfmlManifestNode, InteractionNode, MembershipNode,
    ModuleDefinitionNode, MoxDerivedFeatureNode, MoxOperationNode, MoxVocabularyNode,
    NamespaceImport, NamespaceNode, NavigationFlowRecord, ParameterDefinitionNode, ParentCandidate,
    PermissionNode, Permit, PipelineNode, PropertyNode, RegulatoryNode, RegulatoryRefRecord,
    RelationshipNode, RuleNode, RuleRefRecord, SchemaClassificationData, SchemaNode,
    SecurityIdentityNode, StructuredSubField, TenantNode, ViewComponentNode, ViewContainerNode,
    ref_target_candidate_title,
};

/// Cached codelist-for-property value: `Option<(CodeList, render_as)>`.
type CodelistPropertyVal = Option<(CodeList, String)>;

/// Process-wide cache hit/miss counters per cached method family
/// (issue #473). Keyed by method name → `(hits, misses)`; a miss means the
/// lookup went to the inner querier. Populated by `CachingQuerier` calls
/// only — `warm()`'s bulk fills are neither hits nor misses.
static CACHE_STATS: Mutex<BTreeMap<&'static str, (u64, u64)>> = Mutex::new(BTreeMap::new());

fn cache_record(method: &'static str, hit: bool) {
    let mut stats = CACHE_STATS.lock().unwrap();
    let entry = stats.entry(method).or_insert((0, 0));
    if hit {
        entry.0 += 1;
    } else {
        entry.1 += 1;
    }
}

/// Snapshot the cache hit/miss counters: method family → `(hits, misses)`.
pub fn cache_stats_snapshot() -> BTreeMap<String, (u64, u64)> {
    CACHE_STATS
        .lock()
        .unwrap()
        .iter()
        .map(|(k, (hits, misses))| ((*k).to_string(), (*hits, *misses)))
        .collect()
}

/// Zero the cache hit/miss counters.
pub fn cache_stats_reset() {
    CACHE_STATS.lock().unwrap().clear();
}

/// A caching wrapper around a `&dyn GraphQuerier`.
///
/// Caches the results of frequently-called query methods (get_schema,
/// get_properties, etc.) so that multiple generators querying the same
/// entity do not re-execute identical graph queries.
///
/// The cache is populated lazily on first access and lives for the
/// duration of the wrapper (typically one full generation run).
pub struct CachingQuerier<'a> {
    inner: &'a dyn GraphQuerier,
    /// The first graph read that failed, whether or not its caller used the
    /// error. See [`Self::check_reads`].
    first_failure: Mutex<Option<String>>,
    schema_cache: RwLock<HashMap<String, Option<SchemaNode>>>,
    schema_id_cache: RwLock<HashMap<String, Option<SchemaNode>>>,
    schema_in_domain_cache: RwLock<HashMap<(String, String), Option<SchemaNode>>>,
    properties_cache: RwLock<HashMap<String, Vec<PropertyNode>>>,
    properties_in_domain_cache: RwLock<HashMap<(String, String), Vec<PropertyNode>>>,
    properties_by_schema_id_cache: RwLock<HashMap<String, Vec<PropertyNode>>>,
    child_schemas_cache: RwLock<HashMap<String, Vec<SchemaNode>>>,
    composite_columns_cache: RwLock<HashMap<(String, String), Vec<CompositeColumn>>>,
    structured_sub_fields_cache: RwLock<HashMap<String, Vec<StructuredSubField>>>,
    composite_range_cache: RwLock<HashMap<String, Option<CompositeRange>>>,
    consumed_fields_cache: RwLock<HashMap<String, Vec<(PropertyNode, String)>>>,
    codelist_for_property_cache: RwLock<HashMap<(String, String), CodelistPropertyVal>>,
    codelist_cache: RwLock<HashMap<String, Option<CodeList>>>,
    enum_values_cache: RwLock<HashMap<String, Vec<EnumValue>>>,
    extensions_cache: RwLock<HashMap<String, Vec<Extension>>>,
    composition_tree_cache: RwLock<HashMap<String, CompositionTree>>,
    allof_targets_cache: RwLock<HashMap<String, Vec<String>>>,
    schemas_that_extend_cache: RwLock<HashMap<String, Vec<SchemaNode>>>,
    referencing_cache: RwLock<HashMap<String, Vec<String>>>,
    referenced_cache: RwLock<HashMap<String, Vec<SchemaNode>>>,
    property_ref_target_cache: RwLock<HashMap<(String, String), Option<SchemaNode>>>,
    property_ref_target_by_id_cache: RwLock<HashMap<(String, String), Option<SchemaNode>>>,
    array_item_schema_cache: RwLock<HashMap<(String, String), Option<SchemaNode>>>,
    pipeline_for_endpoint_cache: RwLock<HashMap<String, Option<PipelineNode>>>,
    api_resources_cache: RwLock<Option<Vec<ApiResourceNode>>>,
    api_operations_cache: RwLock<HashMap<String, Vec<ApiOperationNode>>>,
    relationships_cache: RwLock<HashMap<String, Vec<RelationshipNode>>>,
    all_relationships_cache: RwLock<Option<Vec<RelationshipNode>>>,
    ddd_models_cache: RwLock<Option<Vec<DddModelGraph>>>,
    evt_models_cache: RwLock<Option<Vec<EvtModelGraph>>>,
    deploy_models_cache: RwLock<Option<Vec<DeployModelGraph>>>,
    case_models_cache: RwLock<Option<Vec<CaseModelGraph>>>,
    /// The IFML manifest, cached INCLUDING its absence (`None` inside =
    /// not yet read; a graph without a manifest node caches `Some(None)` —
    /// the read-compat answer must not re-query per consumer).
    ifml_manifest_cache: RwLock<Option<Option<IfmlManifestNode>>>,
    chart_definitions_cache: RwLock<Option<Vec<ChartDefinitionNode>>>,
    codelists_cache: RwLock<Option<Vec<CodeList>>>,
    parent_candidates_cache: RwLock<Option<Vec<ParentCandidate>>>,
    /// Whole-store families cached first-read-wins (issue #350: the
    /// generation loop re-reads these per entity; the graph is immutable
    /// under this wrapper, so one fetch serves the whole pass).
    entity_names_cache: RwLock<Option<Vec<String>>>,
    list_schemas_cache: RwLock<HashMap<String, Vec<SchemaNode>>>,
    list_all_properties_cache: RwLock<Option<HashMap<String, Vec<PropertyNode>>>>,
    mox_derived_features_cache: RwLock<Option<Vec<MoxDerivedFeatureNode>>>,
    /// Whether the ref-target per-key cache has been bulk-seeded via the
    /// `list_all_property_ref_targets` batch (issue #350). The batch result
    /// itself is not cached — it populates the per-key entries.
    property_ref_targets_seeded: RwLock<bool>,
    /// Populated for future tenant-scoped queries; not read yet.
    #[allow(dead_code)]
    tenants_cache: RwLock<HashMap<String, TenantNode>>,
}

impl<'a> CachingQuerier<'a> {
    pub fn new(inner: &'a dyn GraphQuerier) -> Self {
        Self {
            inner,
            first_failure: Mutex::new(None),
            schema_cache: RwLock::new(HashMap::new()),
            schema_id_cache: RwLock::new(HashMap::new()),
            schema_in_domain_cache: RwLock::new(HashMap::new()),
            properties_cache: RwLock::new(HashMap::new()),
            properties_in_domain_cache: RwLock::new(HashMap::new()),
            properties_by_schema_id_cache: RwLock::new(HashMap::new()),
            child_schemas_cache: RwLock::new(HashMap::new()),
            composite_columns_cache: RwLock::new(HashMap::new()),
            structured_sub_fields_cache: RwLock::new(HashMap::new()),
            composite_range_cache: RwLock::new(HashMap::new()),
            consumed_fields_cache: RwLock::new(HashMap::new()),
            codelist_for_property_cache: RwLock::new(HashMap::new()),
            codelist_cache: RwLock::new(HashMap::new()),
            enum_values_cache: RwLock::new(HashMap::new()),
            extensions_cache: RwLock::new(HashMap::new()),
            composition_tree_cache: RwLock::new(HashMap::new()),
            allof_targets_cache: RwLock::new(HashMap::new()),
            schemas_that_extend_cache: RwLock::new(HashMap::new()),
            referencing_cache: RwLock::new(HashMap::new()),
            referenced_cache: RwLock::new(HashMap::new()),
            property_ref_target_cache: RwLock::new(HashMap::new()),
            property_ref_target_by_id_cache: RwLock::new(HashMap::new()),
            array_item_schema_cache: RwLock::new(HashMap::new()),
            pipeline_for_endpoint_cache: RwLock::new(HashMap::new()),
            api_resources_cache: RwLock::new(None),
            api_operations_cache: RwLock::new(HashMap::new()),
            relationships_cache: RwLock::new(HashMap::new()),
            all_relationships_cache: RwLock::new(None),
            ddd_models_cache: RwLock::new(None),
            evt_models_cache: RwLock::new(None),
            deploy_models_cache: RwLock::new(None),
            case_models_cache: RwLock::new(None),
            ifml_manifest_cache: RwLock::new(None),
            chart_definitions_cache: RwLock::new(None),
            codelists_cache: RwLock::new(None),
            parent_candidates_cache: RwLock::new(None),
            entity_names_cache: RwLock::new(None),
            list_schemas_cache: RwLock::new(HashMap::new()),
            list_all_properties_cache: RwLock::new(None),
            mox_derived_features_cache: RwLock::new(None),
            property_ref_targets_seeded: RwLock::new(false),
            tenants_cache: RwLock::new(HashMap::new()),
        }
    }

    /// Errors when any graph read through this querier failed.
    ///
    /// Many callers treat a failed read as "nothing there", which would
    /// generate an incomplete tree and report success. The run asks here
    /// instead, so a failed read stops it whatever the caller did with the
    /// error. `NotFound` is an answer, not a failure.
    pub fn check_reads(&self) -> Result<(), GraphError> {
        match self.first_failure.lock().unwrap().as_ref() {
            Some(failure) => Err(GraphError::Query(failure.clone())),
            None => Ok(()),
        }
    }

    /// Await one read of the inner querier and remember its first failure.
    async fn read<T>(
        &self,
        method: &'static str,
        read: impl Future<Output = Result<T, GraphError>>,
    ) -> Result<T, GraphError> {
        let result = read.await;
        if let Err(error) = &result
            && !matches!(error, GraphError::NotFound(_))
        {
            self.first_failure
                .lock()
                .unwrap()
                .get_or_insert_with(|| format!("{method}: {error}"));
        }
        result
    }

    /// Pre-warm the cache by bulk-loading all schemas, properties, and reference
    /// edges in a small number of graph queries. This avoids hundreds of
    /// individual queries during generation.
    pub async fn warm(&self) -> Result<(), GraphError> {
        // 1. Bulk-load all schemas → schema_cache
        let all_schemas = self
            .read("list_schemas", self.inner.list_schemas(None))
            .await?;
        {
            let mut cache = self.schema_cache.write().unwrap();
            for schema in &all_schemas {
                cache.insert(schema.title.clone(), Some(schema.clone()));
            }
        }

        // 1b. Build schema_id_cache from all_schemas
        {
            let mut cache = self.schema_id_cache.write().unwrap();
            for schema in &all_schemas {
                cache.insert(schema.schema_id.clone(), Some(schema.clone()));
            }
        }

        // 2. Bulk-load all properties → properties_cache
        let all_props = self
            .read("list_all_properties", self.inner.list_all_properties())
            .await?;
        let schema_by_title: HashMap<&str, &SchemaNode> =
            all_schemas.iter().map(|s| (s.title.as_str(), s)).collect();
        {
            let mut cache = self.properties_cache.write().unwrap();
            // Insert empty vecs for schemas that have no properties
            for schema in &all_schemas {
                cache.entry(schema.title.clone()).or_default();
            }
            for (title, props) in &all_props {
                cache.insert(title.clone(), props.clone());
            }
        }

        // 3. Bulk-load all schema references → referenced_cache
        let all_refs = self
            .read(
                "list_all_schema_references",
                self.inner.list_all_schema_references(),
            )
            .await?;
        {
            let mut cache = self.referenced_cache.write().unwrap();
            // Build per-source map of SchemaNodes
            let mut ref_map: HashMap<String, Vec<SchemaNode>> = HashMap::new();
            for (src, tgt) in &all_refs {
                if let Some(schema) = schema_by_title.get(tgt.as_str()) {
                    ref_map
                        .entry(src.clone())
                        .or_default()
                        .push((*schema).clone());
                }
            }
            for (src, targets) in ref_map {
                cache.insert(src, targets);
            }
            // Also pre-populate empty entries for schemas with no refs
            for schema in &all_schemas {
                cache.entry(schema.title.clone()).or_default();
            }
        }

        // 4. Build child_schemas_cache: inline #/$defs children (the
        //    `parent_schema` back-pointer) PLUS derived refers children
        //    (array-of-entity-ref properties whose ref target is an entity,
        //    issue #312) — mirroring `get_child_schemas`' two routes so the
        //    pre-warmed cache agrees with the lazy inner calls.
        {
            let schema_by_title: HashMap<&str, &SchemaNode> =
                all_schemas.iter().map(|s| (s.title.as_str(), s)).collect();
            let mut cache = self.child_schemas_cache.write().unwrap();
            let mut children_map: HashMap<String, Vec<SchemaNode>> = HashMap::new();
            for schema in &all_schemas {
                if let Some(ref parent) = schema.parent_schema {
                    children_map
                        .entry(parent.clone())
                        .or_default()
                        .push(schema.clone());
                }
            }
            for (title, props) in &all_props {
                for prop in props {
                    if !prop.is_array {
                        continue;
                    }
                    let Some(ref target) = prop.ref_target else {
                        continue;
                    };
                    let candidate = ref_target_candidate_title(target);
                    if candidate == title {
                        continue;
                    }
                    if let Some(child) = schema_by_title.get(candidate)
                        && child.is_entity
                    {
                        let entry = children_map.entry(title.clone()).or_default();
                        if !entry.iter().any(|c| c.title == child.title) {
                            entry.push((*child).clone());
                        }
                    }
                }
            }
            for (parent, mut children) in children_map {
                children.sort_by(|a, b| a.title.cmp(&b.title));
                cache.insert(parent, children);
            }
        }

        // 5. Build referencing_cache (reverse of referenced)
        {
            let mut cache = self.referencing_cache.write().unwrap();
            let mut rev_map: HashMap<String, Vec<String>> = HashMap::new();
            for (src, tgt) in &all_refs {
                rev_map.entry(tgt.clone()).or_default().push(src.clone());
            }
            for (tgt, sources) in rev_map {
                cache.insert(tgt, sources);
            }
        }

        // 7. Bulk-load all relationships
        {
            let rels = self
                .read(
                    "list_all_relationships",
                    self.inner.list_all_relationships(),
                )
                .await?;
            *self.all_relationships_cache.write().unwrap() = Some(rels);
        }

        Ok(())
    }
}

/// Helper macro to implement a cached method with a single string key.
macro_rules! cached_single {
    ($self:ident, $cache:ident, $method:expr, $key:expr, $inner_call:expr) => {{
        {
            let cache = $self.$cache.read().unwrap();
            if let Some(val) = cache.get($key) {
                cache_record($method, true);
                return Ok(val.clone());
            }
        }
        cache_record($method, false);
        let result = $self.read($method, $inner_call).await?;
        {
            let mut cache = $self.$cache.write().unwrap();
            cache.insert($key.to_string(), result.clone());
        }
        Ok(result)
    }};
}

/// Helper macro for cached methods with a two-string key.
macro_rules! cached_pair {
    ($self:ident, $cache:ident, $method:expr, $k1:expr, $k2:expr, $inner_call:expr) => {{
        let key = ($k1.to_string(), $k2.to_string());
        {
            let cache = $self.$cache.read().unwrap();
            if let Some(val) = cache.get(&key) {
                cache_record($method, true);
                return Ok(val.clone());
            }
        }
        cache_record($method, false);
        let result = $self.read($method, $inner_call).await?;
        {
            let mut cache = $self.$cache.write().unwrap();
            cache.insert(key, result.clone());
        }
        Ok(result)
    }};
}

#[async_trait]
impl GraphQuerier for CachingQuerier<'_> {
    async fn get_schema(&self, title: &str) -> Result<Option<SchemaNode>, GraphError> {
        cached_single!(
            self,
            schema_cache,
            "get_schema",
            title,
            self.inner.get_schema(title)
        )
    }

    async fn get_schema_by_id(&self, schema_id: &str) -> Result<Option<SchemaNode>, GraphError> {
        {
            let cache = self.schema_id_cache.read().unwrap();
            if let Some(val) = cache.get(schema_id) {
                cache_record("get_schema_by_id", true);
                return Ok(val.clone());
            }
        }
        cache_record("get_schema_by_id", false);
        let result = self
            .read("get_schema_by_id", self.inner.get_schema_by_id(schema_id))
            .await?;
        {
            let mut cache = self.schema_id_cache.write().unwrap();
            cache.insert(schema_id.to_string(), result.clone());
        }
        Ok(result)
    }

    async fn get_schema_in_domain(
        &self,
        title: &str,
        domain: &str,
    ) -> Result<Option<SchemaNode>, GraphError> {
        cached_pair!(
            self,
            schema_in_domain_cache,
            "get_schema_in_domain",
            title,
            domain,
            self.inner.get_schema_in_domain(title, domain)
        )
    }

    async fn list_schemas(&self, domain: Option<&str>) -> Result<Vec<SchemaNode>, GraphError> {
        let key = domain.unwrap_or("");
        if let Some(cached) = self.list_schemas_cache.read().unwrap().get(key) {
            cache_record("list_schemas", true);
            return Ok(cached.clone());
        }
        cache_record("list_schemas", false);
        let schemas = self
            .read("list_schemas", self.inner.list_schemas(domain))
            .await?;
        self.list_schemas_cache
            .write()
            .unwrap()
            .insert(key.to_string(), schemas.clone());
        Ok(schemas)
    }

    async fn get_properties(&self, schema_title: &str) -> Result<Vec<PropertyNode>, GraphError> {
        cached_single!(
            self,
            properties_cache,
            "get_properties",
            schema_title,
            self.inner.get_properties(schema_title)
        )
    }

    async fn get_properties_in_domain(
        &self,
        schema_title: &str,
        domain: &str,
    ) -> Result<Vec<PropertyNode>, GraphError> {
        cached_pair!(
            self,
            properties_in_domain_cache,
            "get_properties_in_domain",
            schema_title,
            domain,
            async {
                let mut props = self
                    .inner
                    .get_properties_in_domain(schema_title, domain)
                    .await?;
                // The engine's domain query sorts by name; generated forms
                // follow the order `get_properties` gives.
                let order = self.get_properties(schema_title).await?;
                props.sort_by_key(|p| order.iter().position(|o| o.name == p.name));
                Ok(props)
            }
        )
    }

    async fn get_child_schemas(&self, schema_title: &str) -> Result<Vec<SchemaNode>, GraphError> {
        cached_single!(
            self,
            child_schemas_cache,
            "get_child_schemas",
            schema_title,
            self.inner.get_child_schemas(schema_title)
        )
    }

    async fn get_classification_data(&self) -> Result<Vec<SchemaClassificationData>, GraphError> {
        self.read(
            "get_classification_data",
            self.inner.get_classification_data(),
        )
        .await
    }

    async fn get_entity_names(&self) -> Result<Vec<String>, GraphError> {
        if let Some(cached) = self.entity_names_cache.read().unwrap().as_ref() {
            cache_record("get_entity_names", true);
            return Ok(cached.clone());
        }
        cache_record("get_entity_names", false);
        let names = self
            .read("get_entity_names", self.inner.get_entity_names())
            .await?;
        *self.entity_names_cache.write().unwrap() = Some(names.clone());
        Ok(names)
    }

    async fn get_entity_schema_map(&self) -> Result<HashMap<String, String>, GraphError> {
        self.read("get_entity_schema_map", self.inner.get_entity_schema_map())
            .await
    }

    async fn get_value_object_schemas(&self) -> Result<Vec<SchemaNode>, GraphError> {
        self.read(
            "get_value_object_schemas",
            self.inner.get_value_object_schemas(),
        )
        .await
    }

    async fn get_parent_candidates(&self) -> Result<Vec<ParentCandidate>, GraphError> {
        if let Some(cached) = self.parent_candidates_cache.read().unwrap().as_ref() {
            cache_record("get_parent_candidates", true);
            return Ok(cached.clone());
        }
        cache_record("get_parent_candidates", false);
        let candidates = self
            .read("get_parent_candidates", self.inner.get_parent_candidates())
            .await?;
        self.parent_candidates_cache
            .write()
            .unwrap()
            .replace(candidates.clone());
        Ok(candidates)
    }

    async fn get_codelist(&self, name: &str) -> Result<Option<CodeList>, GraphError> {
        cached_single!(
            self,
            codelist_cache,
            "get_codelist",
            name,
            self.inner.get_codelist(name)
        )
    }

    async fn list_codelists(&self) -> Result<Vec<CodeList>, GraphError> {
        if let Some(cached) = self.codelists_cache.read().unwrap().as_ref() {
            cache_record("list_codelists", true);
            return Ok(cached.clone());
        }
        cache_record("list_codelists", false);
        let codelists = self
            .read("list_codelists", self.inner.list_codelists())
            .await?;
        self.codelists_cache
            .write()
            .unwrap()
            .replace(codelists.clone());
        Ok(codelists)
    }

    async fn get_enum_values(&self, codelist_name: &str) -> Result<Vec<EnumValue>, GraphError> {
        cached_single!(
            self,
            enum_values_cache,
            "get_enum_values",
            codelist_name,
            self.inner.get_enum_values(codelist_name)
        )
    }

    async fn get_composite_columns(
        &self,
        property_name: &str,
        schema_title: &str,
    ) -> Result<Vec<CompositeColumn>, GraphError> {
        cached_pair!(
            self,
            composite_columns_cache,
            "get_composite_columns",
            property_name,
            schema_title,
            self.inner
                .get_composite_columns(property_name, schema_title)
        )
    }

    async fn get_structured_sub_fields(
        &self,
        schema_title: &str,
    ) -> Result<Vec<StructuredSubField>, GraphError> {
        cached_single!(
            self,
            structured_sub_fields_cache,
            "get_structured_sub_fields",
            schema_title,
            self.inner.get_structured_sub_fields(schema_title)
        )
    }

    async fn get_composite_range(
        &self,
        schema_title: &str,
    ) -> Result<Option<CompositeRange>, GraphError> {
        cached_single!(
            self,
            composite_range_cache,
            "get_composite_range",
            schema_title,
            self.inner.get_composite_range(schema_title)
        )
    }

    async fn get_consumed_fields(
        &self,
        schema_title: &str,
    ) -> Result<Vec<(PropertyNode, String)>, GraphError> {
        cached_single!(
            self,
            consumed_fields_cache,
            "get_consumed_fields",
            schema_title,
            self.inner.get_consumed_fields(schema_title)
        )
    }

    async fn get_codelist_for_property(
        &self,
        property_name: &str,
        schema_title: &str,
    ) -> Result<Option<(CodeList, String)>, GraphError> {
        cached_pair!(
            self,
            codelist_for_property_cache,
            "get_codelist_for_property",
            property_name,
            schema_title,
            self.inner
                .get_codelist_for_property(property_name, schema_title)
        )
    }

    async fn get_required_extensions(
        &self,
        schema_title: &str,
    ) -> Result<Vec<Extension>, GraphError> {
        cached_single!(
            self,
            extensions_cache,
            "get_required_extensions",
            schema_title,
            self.inner.get_required_extensions(schema_title)
        )
    }

    async fn get_composition_tree(
        &self,
        schema_title: &str,
    ) -> Result<CompositionTree, GraphError> {
        cached_single!(
            self,
            composition_tree_cache,
            "get_composition_tree",
            schema_title,
            self.inner.get_composition_tree(schema_title)
        )
    }

    async fn get_allof_targets(&self, schema_title: &str) -> Result<Vec<String>, GraphError> {
        cached_single!(
            self,
            allof_targets_cache,
            "get_allof_targets",
            schema_title,
            self.inner.get_allof_targets(schema_title)
        )
    }

    async fn get_referencing_schemas(&self, schema_title: &str) -> Result<Vec<String>, GraphError> {
        cached_single!(
            self,
            referencing_cache,
            "get_referencing_schemas",
            schema_title,
            self.inner.get_referencing_schemas(schema_title)
        )
    }

    async fn get_schemas_that_extend(
        &self,
        parent_title: &str,
    ) -> Result<Vec<SchemaNode>, GraphError> {
        cached_single!(
            self,
            schemas_that_extend_cache,
            "get_schemas_that_extend",
            parent_title,
            self.inner.get_schemas_that_extend(parent_title)
        )
    }

    async fn get_referenced_schemas(
        &self,
        schema_title: &str,
    ) -> Result<Vec<SchemaNode>, GraphError> {
        cached_single!(
            self,
            referenced_cache,
            "get_referenced_schemas",
            schema_title,
            self.inner.get_referenced_schemas(schema_title)
        )
    }

    async fn get_property_ref_target(
        &self,
        property_name: &str,
        schema_title: &str,
    ) -> Result<Option<SchemaNode>, GraphError> {
        let key = (property_name.to_string(), schema_title.to_string());
        {
            let cache = self.property_ref_target_cache.read().unwrap();
            if let Some(val) = cache.get(&key) {
                cache_record("get_property_ref_target", true);
                return Ok(val.clone());
            }
        }
        // Miss: bulk-seed the per-key cache once via the batch API (issue
        // #350 — ref-target keys are unique per call, so per-key caching
        // alone never hits on first touch). The batch result itself is not
        // cached; it populates the per-key entries. An inner querier
        // without batch support returns an empty map and we degrade to the
        // per-key call below.
        if !*self.property_ref_targets_seeded.read().unwrap() {
            let batch = self
                .read(
                    "list_all_property_ref_targets",
                    self.inner.list_all_property_ref_targets(),
                )
                .await?;
            {
                let mut cache = self.property_ref_target_cache.write().unwrap();
                for (batch_key, target) in batch {
                    cache.insert(batch_key, target);
                }
            }
            *self.property_ref_targets_seeded.write().unwrap() = true;
            let cache = self.property_ref_target_cache.read().unwrap();
            if let Some(val) = cache.get(&key) {
                cache_record("get_property_ref_target", false);
                return Ok(val.clone());
            }
        }
        cache_record("get_property_ref_target", false);
        let result = self
            .read(
                "get_property_ref_target",
                self.inner
                    .get_property_ref_target(property_name, schema_title),
            )
            .await?;
        {
            let mut cache = self.property_ref_target_cache.write().unwrap();
            cache.insert(key, result.clone());
        }
        Ok(result)
    }

    async fn get_property_ref_target_by_id(
        &self,
        property_name: &str,
        schema_id: &str,
    ) -> Result<Option<SchemaNode>, GraphError> {
        cached_pair!(
            self,
            property_ref_target_by_id_cache,
            "get_property_ref_target_by_id",
            property_name,
            schema_id,
            self.inner
                .get_property_ref_target_by_id(property_name, schema_id)
        )
    }

    async fn get_properties_by_schema_id(
        &self,
        schema_id: &str,
    ) -> Result<Vec<PropertyNode>, GraphError> {
        cached_single!(
            self,
            properties_by_schema_id_cache,
            "get_properties_by_schema_id",
            schema_id,
            self.inner.get_properties_by_schema_id(schema_id)
        )
    }

    async fn get_array_item_schema(
        &self,
        property_name: &str,
        schema_title: &str,
    ) -> Result<Option<SchemaNode>, GraphError> {
        cached_pair!(
            self,
            array_item_schema_cache,
            "get_array_item_schema",
            property_name,
            schema_title,
            self.inner
                .get_array_item_schema(property_name, schema_title)
        )
    }

    async fn get_generation_order(&self) -> Result<Vec<String>, GraphError> {
        self.read("get_generation_order", self.inner.get_generation_order())
            .await
    }

    async fn list_all_schema_references(&self) -> Result<Vec<(String, String)>, GraphError> {
        self.read(
            "list_all_schema_references",
            self.inner.list_all_schema_references(),
        )
        .await
    }

    async fn list_property_target_titles(
        &self,
    ) -> Result<std::collections::HashSet<String>, GraphError> {
        self.read(
            "list_property_target_titles",
            self.inner.list_property_target_titles(),
        )
        .await
    }

    async fn list_all_properties(&self) -> Result<HashMap<String, Vec<PropertyNode>>, GraphError> {
        if let Some(cached) = self.list_all_properties_cache.read().unwrap().as_ref() {
            cache_record("list_all_properties", true);
            return Ok(cached.clone());
        }
        cache_record("list_all_properties", false);
        let all = self
            .read("list_all_properties", self.inner.list_all_properties())
            .await?;
        *self.list_all_properties_cache.write().unwrap() = Some(all.clone());
        Ok(all)
    }

    // ── IFML query delegation ──────────────────────────────────────────

    async fn get_ifml_view_containers(&self) -> Result<Vec<ViewContainerNode>, GraphError> {
        self.read(
            "get_ifml_view_containers",
            self.inner.get_ifml_view_containers(),
        )
        .await
    }

    async fn get_ifml_modules(&self) -> Result<Vec<ModuleDefinitionNode>, GraphError> {
        self.read("get_ifml_modules", self.inner.get_ifml_modules())
            .await
    }

    async fn get_ifml_view_components(
        &self,
        container_name: &str,
    ) -> Result<Vec<ViewComponentNode>, GraphError> {
        self.read(
            "get_ifml_view_components",
            self.inner.get_ifml_view_components(container_name),
        )
        .await
    }

    async fn get_ifml_container_children(
        &self,
        parent: &str,
    ) -> Result<Vec<ViewContainerNode>, GraphError> {
        self.read(
            "get_ifml_container_children",
            self.inner.get_ifml_container_children(parent),
        )
        .await
    }

    async fn get_ifml_events(&self, parent_id: &str) -> Result<Vec<EventNode>, GraphError> {
        self.read("get_ifml_events", self.inner.get_ifml_events(parent_id))
            .await
    }

    async fn get_ifml_navigation_flows(&self) -> Result<Vec<NavigationFlowRecord>, GraphError> {
        self.read(
            "get_ifml_navigation_flows",
            self.inner.get_ifml_navigation_flows(),
        )
        .await
    }

    async fn get_ifml_data_flows(
        &self,
    ) -> Result<Vec<(String, String, Option<String>, Option<String>)>, GraphError> {
        self.read("get_ifml_data_flows", self.inner.get_ifml_data_flows())
            .await
    }

    async fn get_ifml_actions(&self) -> Result<Vec<ActionNode>, GraphError> {
        self.read("get_ifml_actions", self.inner.get_ifml_actions())
            .await
    }

    async fn get_ifml_action_triggers(&self) -> Result<Vec<(String, String)>, GraphError> {
        self.read(
            "get_ifml_action_triggers",
            self.inner.get_ifml_action_triggers(),
        )
        .await
    }

    async fn get_ifml_parameters(&self) -> Result<Vec<ParameterDefinitionNode>, GraphError> {
        self.read("get_ifml_parameters", self.inner.get_ifml_parameters())
            .await
    }

    async fn get_parameters_for_view(
        &self,
        container_name: &str,
    ) -> Result<Vec<ParameterDefinitionNode>, GraphError> {
        self.read(
            "get_parameters_for_view",
            self.inner.get_parameters_for_view(container_name),
        )
        .await
    }

    async fn get_data_bindings(&self) -> Result<Vec<DataBindingResolution>, GraphError> {
        self.read("get_data_bindings", self.inner.get_data_bindings())
            .await
    }

    // ── Constraint plane query delegation (issue #261) ─────────────────

    async fn get_conditions_for_schema(
        &self,
        schema_title: &str,
    ) -> Result<Vec<ConditionNode>, GraphError> {
        self.read(
            "get_conditions_for_schema",
            self.inner.get_conditions_for_schema(schema_title),
        )
        .await
    }

    async fn list_conditions(&self) -> Result<Vec<ConditionNode>, GraphError> {
        self.read("list_conditions", self.inner.list_conditions())
            .await
    }

    // ── Regulatory reference plane delegation (issue #265) ─────────────

    async fn list_regulatory(&self) -> Result<Vec<RegulatoryNode>, GraphError> {
        self.read("list_regulatory", self.inner.list_regulatory())
            .await
    }

    async fn list_regulatory_references(&self) -> Result<Vec<RegulatoryRefRecord>, GraphError> {
        self.read(
            "list_regulatory_references",
            self.inner.list_regulatory_references(),
        )
        .await
    }

    // ── Computation plane delegation (issue #263) ──────────────────────

    async fn list_functions(&self) -> Result<Vec<FunctionNode>, GraphError> {
        self.read("list_functions", self.inner.list_functions())
            .await
    }

    async fn list_function_extends(&self) -> Result<Vec<(String, String)>, GraphError> {
        self.read("list_function_extends", self.inner.list_function_extends())
            .await
    }

    // ── Rule plane delegation (issue #264) ─────────────────────────────

    async fn list_rules(&self) -> Result<Vec<RuleNode>, GraphError> {
        self.read("list_rules", self.inner.list_rules()).await
    }

    async fn list_rule_applies_to(&self) -> Result<Vec<(String, String)>, GraphError> {
        self.read("list_rule_applies_to", self.inner.list_rule_applies_to())
            .await
    }

    async fn list_rule_references(&self) -> Result<Vec<RuleRefRecord>, GraphError> {
        self.read("list_rule_references", self.inner.list_rule_references())
            .await
    }

    // ── Namespace plane delegation (issue #267) ────────────────────────

    async fn list_namespaces(&self) -> Result<Vec<NamespaceNode>, GraphError> {
        self.read("list_namespaces", self.inner.list_namespaces())
            .await
    }

    async fn list_schemas_by_namespace(
        &self,
        fqn: &str,
        recursive: bool,
    ) -> Result<Vec<SchemaNode>, GraphError> {
        self.read(
            "list_schemas_by_namespace",
            self.inner.list_schemas_by_namespace(fqn, recursive),
        )
        .await
    }

    async fn get_namespace_imports(&self, fqn: &str) -> Result<Vec<NamespaceImport>, GraphError> {
        self.read(
            "get_namespace_imports",
            self.inner.get_namespace_imports(fqn),
        )
        .await
    }

    async fn namespace_generation_order(&self) -> Result<Vec<String>, GraphError> {
        self.read(
            "namespace_generation_order",
            self.inner.namespace_generation_order(),
        )
        .await
    }

    // ── API metamodel query delegation ──────────────────────────────────

    async fn get_api_resources(&self) -> Result<Vec<ApiResourceNode>, GraphError> {
        if let Some(cached) = self.api_resources_cache.read().unwrap().as_ref() {
            cache_record("get_api_resources", true);
            return Ok(cached.clone());
        }
        cache_record("get_api_resources", false);
        let result = self
            .read("get_api_resources", self.inner.get_api_resources())
            .await?;
        self.api_resources_cache
            .write()
            .unwrap()
            .replace(result.clone());
        Ok(result)
    }

    async fn get_api_resource(&self, name: &str) -> Result<Option<ApiResourceNode>, GraphError> {
        self.read("get_api_resource", self.inner.get_api_resource(name))
            .await
    }

    async fn get_api_operation(&self, name: &str) -> Result<Option<ApiOperationNode>, GraphError> {
        self.read("get_api_operation", self.inner.get_api_operation(name))
            .await
    }

    async fn get_http_endpoint_for_operation(
        &self,
        operation_name: &str,
    ) -> Result<Option<HttpEndpointNode>, GraphError> {
        self.read(
            "get_http_endpoint_for_operation",
            self.inner.get_http_endpoint_for_operation(operation_name),
        )
        .await
    }

    async fn get_api_operations(
        &self,
        resource_name: &str,
    ) -> Result<Vec<ApiOperationNode>, GraphError> {
        if let Some(cached) = self.api_operations_cache.read().unwrap().get(resource_name) {
            cache_record("get_api_operations", true);
            return Ok(cached.clone());
        }
        cache_record("get_api_operations", false);
        let result = self
            .read(
                "get_api_operations",
                self.inner.get_api_operations(resource_name),
            )
            .await?;
        self.api_operations_cache
            .write()
            .unwrap()
            .insert(resource_name.to_string(), result.clone());
        Ok(result)
    }

    async fn get_interactions(
        &self,
        operation_name: &str,
    ) -> Result<Vec<InteractionNode>, GraphError> {
        self.read(
            "get_interactions",
            self.inner.get_interactions(operation_name),
        )
        .await
    }

    async fn get_http_endpoints(&self) -> Result<Vec<HttpEndpointNode>, GraphError> {
        self.read("get_http_endpoints", self.inner.get_http_endpoints())
            .await
    }

    async fn get_error_definitions(&self) -> Result<Vec<ErrorDefinitionNode>, GraphError> {
        self.read("get_error_definitions", self.inner.get_error_definitions())
            .await
    }

    async fn get_permissions(&self) -> Result<Vec<PermissionNode>, GraphError> {
        self.read("get_permissions", self.inner.get_permissions())
            .await
    }

    async fn get_pipelines(&self) -> Result<Vec<PipelineNode>, GraphError> {
        self.read("get_pipelines", self.inner.get_pipelines()).await
    }

    async fn get_pipeline_for_endpoint(
        &self,
        endpoint_path: &str,
    ) -> Result<Option<PipelineNode>, GraphError> {
        cached_single!(
            self,
            pipeline_for_endpoint_cache,
            "get_pipeline_for_endpoint",
            endpoint_path,
            self.inner.get_pipeline_for_endpoint(endpoint_path)
        )
    }

    // ── Persistence metamodel queries ──────────────────────────────────

    async fn get_relationships_for_schema(
        &self,
        schema_title: &str,
    ) -> Result<Vec<RelationshipNode>, GraphError> {
        {
            let cache = self.relationships_cache.read().unwrap();
            if let Some(rels) = cache.get(schema_title) {
                cache_record("get_relationships_for_schema", true);
                return Ok(rels.clone());
            }
        }
        cache_record("get_relationships_for_schema", false);
        let rels = self
            .read(
                "get_relationships_for_schema",
                self.inner.get_relationships_for_schema(schema_title),
            )
            .await?;
        self.relationships_cache
            .write()
            .unwrap()
            .insert(schema_title.to_string(), rels.clone());
        Ok(rels)
    }

    async fn get_relationship_by_name(
        &self,
        name: &str,
    ) -> Result<Option<RelationshipNode>, GraphError> {
        self.read(
            "get_relationship_by_name",
            self.inner.get_relationship_by_name(name),
        )
        .await
    }

    async fn list_all_relationships(&self) -> Result<Vec<RelationshipNode>, GraphError> {
        {
            let cache = self.all_relationships_cache.read().unwrap();
            if let Some(rels) = cache.as_ref() {
                cache_record("list_all_relationships", true);
                return Ok(rels.clone());
            }
        }
        cache_record("list_all_relationships", false);
        let rels = self
            .read(
                "list_all_relationships",
                self.inner.list_all_relationships(),
            )
            .await?;
        *self.all_relationships_cache.write().unwrap() = Some(rels.clone());
        Ok(rels)
    }

    // ── Security metamodel queries ─────────────────────────────────────

    async fn get_security_identity(
        &self,
        subject: &str,
    ) -> Result<Option<SecurityIdentityNode>, GraphError> {
        self.read(
            "get_security_identity",
            self.inner.get_security_identity(subject),
        )
        .await
    }

    async fn get_memberships_for_identity(
        &self,
        identity_name: &str,
    ) -> Result<Vec<MembershipNode>, GraphError> {
        self.read(
            "get_memberships_for_identity",
            self.inner.get_memberships_for_identity(identity_name),
        )
        .await
    }

    async fn get_tenant(&self, name: &str) -> Result<Option<TenantNode>, GraphError> {
        self.read("get_tenant", self.inner.get_tenant(name)).await
    }

    async fn list_all_tenants(&self) -> Result<Vec<TenantNode>, GraphError> {
        self.read("list_all_tenants", self.inner.list_all_tenants())
            .await
    }

    // ── Authorization metamodel queries ────────────────────────────────

    async fn get_actors(&self) -> Result<Vec<ActorNode>, GraphError> {
        self.read("get_actors", self.inner.get_actors()).await
    }

    async fn get_capabilities(&self) -> Result<Vec<CapabilityNode>, GraphError> {
        self.read("get_capabilities", self.inner.get_capabilities())
            .await
    }

    async fn get_grants(&self) -> Result<Vec<GrantEdge>, GraphError> {
        self.read("get_grants", self.inner.get_grants()).await
    }

    async fn get_actor_policy(&self) -> Result<Option<ActorPolicyNode>, GraphError> {
        self.read("get_actor_policy", self.inner.get_actor_policy())
            .await
    }

    async fn effective_permits(&self, actor: &str) -> Result<Vec<Permit>, GraphError> {
        self.read("effective_permits", self.inner.effective_permits(actor))
            .await
    }

    async fn get_ddd_models(&self) -> Result<Vec<DddModelGraph>, GraphError> {
        if let Some(models) = self.ddd_models_cache.read().unwrap().clone() {
            cache_record("get_ddd_models", true);
            return Ok(models);
        }
        cache_record("get_ddd_models", false);
        let models = self
            .read("get_ddd_models", self.inner.get_ddd_models())
            .await?;
        *self.ddd_models_cache.write().unwrap() = Some(models.clone());
        Ok(models)
    }

    async fn get_chart_definitions(&self) -> Result<Vec<ChartDefinitionNode>, GraphError> {
        if let Some(charts) = self.chart_definitions_cache.read().unwrap().clone() {
            cache_record("get_chart_definitions", true);
            return Ok(charts);
        }
        cache_record("get_chart_definitions", false);
        let charts = self
            .read("get_chart_definitions", self.inner.get_chart_definitions())
            .await?;
        *self.chart_definitions_cache.write().unwrap() = Some(charts.clone());
        Ok(charts)
    }

    async fn get_chart_property_bindings(&self) -> Result<Vec<ChartPropertyBinding>, GraphError> {
        self.read(
            "get_chart_property_bindings",
            self.inner.get_chart_property_bindings(),
        )
        .await
    }

    async fn get_evt_models(&self) -> Result<Vec<EvtModelGraph>, GraphError> {
        if let Some(models) = self.evt_models_cache.read().unwrap().clone() {
            cache_record("get_evt_models", true);
            return Ok(models);
        }
        cache_record("get_evt_models", false);
        let models = self
            .read("get_evt_models", self.inner.get_evt_models())
            .await?;
        *self.evt_models_cache.write().unwrap() = Some(models.clone());
        Ok(models)
    }

    async fn get_deploy_models(&self) -> Result<Vec<DeployModelGraph>, GraphError> {
        if let Some(models) = self.deploy_models_cache.read().unwrap().clone() {
            return Ok(models);
        }
        let models = self
            .read("get_deploy_models", self.inner.get_deploy_models())
            .await?;
        *self.deploy_models_cache.write().unwrap() = Some(models.clone());
        Ok(models)
    }

    async fn get_case_models(&self) -> Result<Vec<CaseModelGraph>, GraphError> {
        if let Some(models) = self.case_models_cache.read().unwrap().clone() {
            return Ok(models);
        }
        let models = self
            .read("get_case_models", self.inner.get_case_models())
            .await?;
        *self.case_models_cache.write().unwrap() = Some(models.clone());
        Ok(models)
    }

    async fn get_ifml_manifest(&self) -> Result<Option<IfmlManifestNode>, GraphError> {
        if let Some(cached) = self.ifml_manifest_cache.read().unwrap().clone() {
            cache_record("get_ifml_manifest", true);
            return Ok(cached);
        }
        cache_record("get_ifml_manifest", false);
        let node = self
            .read("get_ifml_manifest", self.inner.get_ifml_manifest())
            .await?;
        *self.ifml_manifest_cache.write().unwrap() = Some(node.clone());
        Ok(node)
    }

    async fn composition_table_conflict(
        &self,
        schema_title: &str,
    ) -> Result<Option<(String, String)>, GraphError> {
        self.read(
            "composition_table_conflict",
            self.inner.composition_table_conflict(schema_title),
        )
        .await
    }

    // ── mox domain queries ─────────────────────────────────────────────

    async fn get_mox_vocabularies(&self) -> Result<Vec<MoxVocabularyNode>, GraphError> {
        self.read("get_mox_vocabularies", self.inner.get_mox_vocabularies())
            .await
    }

    async fn get_mox_operations(&self) -> Result<Vec<MoxOperationNode>, GraphError> {
        self.read("get_mox_operations", self.inner.get_mox_operations())
            .await
    }

    async fn get_mox_derived_features(&self) -> Result<Vec<MoxDerivedFeatureNode>, GraphError> {
        if let Some(cached) = self.mox_derived_features_cache.read().unwrap().as_ref() {
            cache_record("get_mox_derived_features", true);
            return Ok(cached.clone());
        }
        cache_record("get_mox_derived_features", false);
        let features = self
            .read(
                "get_mox_derived_features",
                self.inner.get_mox_derived_features(),
            )
            .await?;
        *self.mox_derived_features_cache.write().unwrap() = Some(features.clone());
        Ok(features)
    }

    async fn get_mox_derived_features_for_schema(
        &self,
        schema_title: &str,
    ) -> Result<Vec<MoxDerivedFeatureNode>, GraphError> {
        self.read(
            "get_mox_derived_features_for_schema",
            self.inner.get_mox_derived_features_for_schema(schema_title),
        )
        .await
    }
}

#[cfg(test)]
mod read_failure_tests {
    use super::*;
    use crate::mock::MockEngine;

    #[tokio::test]
    async fn a_failed_read_is_reported_even_when_its_caller_drops_the_error() {
        let engine = MockEngine::new();
        engine.fail_reads_of("get_actors");
        let querier = CachingQuerier::new(&engine);
        assert!(querier.get_actors().await.unwrap_or_default().is_empty());
        let error = querier.check_reads().unwrap_err().to_string();
        assert!(
            error.contains("get_actors") && error.contains("store unavailable"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_missing_node_is_an_answer_not_a_failure() {
        let engine = MockEngine::new();
        let querier = CachingQuerier::new(&engine);
        assert!(matches!(
            querier.get_composition_tree("Nope").await,
            Err(GraphError::NotFound(_))
        ));
        querier.check_reads().unwrap();
    }
}

#[cfg(test)]
mod cache_stats_tests {
    use super::*;
    use crate::mock::MockEngine;
    use std::sync::Mutex;

    /// Serializes tests in this module: the counters are process-global, so
    /// exact/reset assertions must not interleave. Poison-tolerant (a failed
    /// test must not cascade into its siblings).
    static STATS_LOCK: Mutex<()> = Mutex::new(());

    fn stats_lock() -> std::sync::MutexGuard<'static, ()> {
        STATS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    fn ddd_hits_misses() -> (u64, u64) {
        cache_stats_snapshot()
            .get("get_ddd_models")
            .copied()
            .unwrap_or((0, 0))
    }

    #[test]
    fn double_read_records_one_miss_then_one_hit() {
        let _guard = stats_lock();
        block_on(async {
            let mock = MockEngine::default();
            let querier = CachingQuerier::new(&mock);

            let (before_hits, before_misses) = ddd_hits_misses();
            let first = querier.get_ddd_models().await.unwrap();
            let after_first = ddd_hits_misses();
            let second = querier.get_ddd_models().await.unwrap();
            let after_second = ddd_hits_misses();

            assert_eq!(first, second, "first-read-wins semantics unchanged");
            assert_eq!(after_first.1 - before_misses, 1, "first call is a miss");
            assert_eq!(after_first.0, before_hits, "first call is not a hit");
            assert_eq!(
                after_second.0 - after_first.0,
                1,
                "second call is served from cache"
            );
            assert_eq!(after_second.1, after_first.1, "second call is not a miss");
        });
    }

    #[test]
    fn every_cached_family_records_under_its_own_name() {
        let _guard = stats_lock();
        block_on(async {
            let mock = MockEngine::default();
            let querier = CachingQuerier::new(&mock);
            cache_stats_reset();

            let _ = querier.get_ddd_models().await.unwrap();
            let _ = querier.get_evt_models().await.unwrap();
            let _ = querier.get_ddd_models().await.unwrap();
            let _ = querier.list_all_relationships().await.unwrap();

            let snapshot = cache_stats_snapshot();
            assert_eq!(snapshot.get("get_ddd_models"), Some(&(1, 1)));
            assert_eq!(snapshot.get("get_evt_models"), Some(&(0, 1)));
            assert_eq!(snapshot.get("list_all_relationships"), Some(&(0, 1)));
        });
    }

    /// One miss then one hit per family added by issue #483. The mock
    /// returns empty/None results, so the "hit" assertions also pin that
    /// negative results are cached (a repeated not-found lookup must not
    /// re-query).
    #[test]
    fn miss_heavy_families_added_by_483_record_miss_then_hit() {
        let _guard = stats_lock();
        block_on(async {
            let mock = MockEngine::default();
            let querier = CachingQuerier::new(&mock);
            cache_stats_reset();
            let baseline = cache_stats_snapshot();

            // (title, domain) pair-keyed: the same lookup repeated across
            // generators must serve the second call from cache.
            let _ = querier.get_schema_in_domain("Widget", "pkg0").await;
            let _ = querier.get_schema_in_domain("Widget", "pkg0").await;
            let _ = assert_family(&baseline, "get_schema_in_domain");

            let _ = querier.get_properties_by_schema_id("ns::Widget").await;
            let _ = querier.get_properties_by_schema_id("ns::Widget").await;
            let _ = assert_family(&baseline, "get_properties_by_schema_id");

            let _ = querier.get_pipeline_for_endpoint("/api/v1/widgets").await;
            let _ = querier.get_pipeline_for_endpoint("/api/v1/widgets").await;
            let _ = assert_family(&baseline, "get_pipeline_for_endpoint");

            let _ = querier.list_codelists().await;
            let _ = querier.list_codelists().await;
            let _ = assert_family(&baseline, "list_codelists");

            let _ = querier.get_parent_candidates().await;
            let _ = querier.get_parent_candidates().await;
            let _ = assert_family(&baseline, "get_parent_candidates");
        });
    }

    /// Assert `family` recorded exactly one miss then one hit in the
    /// delta between `before` and the current snapshot; returns the
    /// current snapshot for the next delta.
    fn assert_family(
        before: &BTreeMap<String, (u64, u64)>,
        family: &str,
    ) -> BTreeMap<String, (u64, u64)> {
        let after = cache_stats_snapshot();
        let (hits, misses) = after.get(family).copied().unwrap_or((0, 0));
        let (prev_hits, prev_misses) = before.get(family).copied().unwrap_or((0, 0));
        assert_eq!(
            (hits - prev_hits, misses - prev_misses),
            (1, 1),
            "{family}: expected one miss then one hit"
        );
        after
    }

    #[test]
    fn cache_stats_reset_clears_counters() {
        let _guard = stats_lock();
        cache_record("cache_stats_test_family", true);
        assert!(cache_stats_snapshot().contains_key("cache_stats_test_family"));
        cache_stats_reset();
        assert!(!cache_stats_snapshot().contains_key("cache_stats_test_family"));
    }

    /// Whole-store families cached first-read-wins (issue #350): the
    /// generation loop re-reads these per entity; one miss then cache hits.
    #[test]
    fn whole_store_families_record_miss_then_hit() {
        let _guard = stats_lock();
        block_on(async {
            let mock = MockEngine::default();
            let querier = CachingQuerier::new(&mock);
            cache_stats_reset();

            let _ = querier.get_entity_names().await.unwrap();
            let _ = querier.get_entity_names().await.unwrap();
            let snapshot = cache_stats_snapshot();
            assert_eq!(snapshot.get("get_entity_names"), Some(&(1, 1)));

            let _ = querier.list_all_properties().await.unwrap();
            let _ = querier.list_all_properties().await.unwrap();
            let snapshot = cache_stats_snapshot();
            assert_eq!(snapshot.get("list_all_properties"), Some(&(1, 1)));

            let _ = querier.list_schemas(None).await.unwrap();
            let _ = querier.list_schemas(None).await.unwrap();
            let snapshot = cache_stats_snapshot();
            assert_eq!(snapshot.get("list_schemas"), Some(&(1, 1)));

            let _ = querier.get_mox_derived_features().await.unwrap();
            let _ = querier.get_mox_derived_features().await.unwrap();
            let snapshot = cache_stats_snapshot();
            assert_eq!(snapshot.get("get_mox_derived_features"), Some(&(1, 1)));
        });
    }
}

#[cfg(test)]
mod batch_tests {
    //! Issue #350: batch-backed miss path + whole-store family caching.

    use super::*;
    use crate::mock::MockEngine;
    use crate::test_fixtures::{gender_codelist_schema, person_properties};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    /// Inner querier double that counts batch vs per-key ref-target calls.
    struct CountingInner {
        mock: MockEngine,
        batch_calls: AtomicUsize,
        point_calls: AtomicUsize,
    }

    impl CountingInner {
        fn new(mock: MockEngine) -> Self {
            Self {
                mock,
                batch_calls: AtomicUsize::new(0),
                point_calls: AtomicUsize::new(0),
            }
        }

        fn batch_calls(&self) -> usize {
            self.batch_calls.load(Ordering::Relaxed)
        }

        fn point_calls(&self) -> usize {
            self.point_calls.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl GraphQuerier for CountingInner {
        async fn get_schema(&self, title: &str) -> Result<Option<SchemaNode>, GraphError> {
            self.mock.get_schema(title).await
        }

        async fn list_schemas(&self, domain: Option<&str>) -> Result<Vec<SchemaNode>, GraphError> {
            self.mock.list_schemas(domain).await
        }

        async fn get_properties(
            &self,
            schema_title: &str,
        ) -> Result<Vec<PropertyNode>, GraphError> {
            self.mock.get_properties(schema_title).await
        }

        async fn get_child_schemas(
            &self,
            schema_title: &str,
        ) -> Result<Vec<SchemaNode>, GraphError> {
            self.mock.get_child_schemas(schema_title).await
        }

        async fn get_classification_data(
            &self,
        ) -> Result<Vec<SchemaClassificationData>, GraphError> {
            self.mock.get_classification_data().await
        }

        async fn get_entity_names(&self) -> Result<Vec<String>, GraphError> {
            self.mock.get_entity_names().await
        }

        async fn get_entity_schema_map(&self) -> Result<HashMap<String, String>, GraphError> {
            self.mock.get_entity_schema_map().await
        }

        async fn get_value_object_schemas(&self) -> Result<Vec<SchemaNode>, GraphError> {
            self.mock.get_value_object_schemas().await
        }

        async fn get_parent_candidates(&self) -> Result<Vec<ParentCandidate>, GraphError> {
            self.mock.get_parent_candidates().await
        }

        async fn get_codelist(&self, name: &str) -> Result<Option<CodeList>, GraphError> {
            self.mock.get_codelist(name).await
        }

        async fn list_codelists(&self) -> Result<Vec<CodeList>, GraphError> {
            self.mock.list_codelists().await
        }

        async fn get_enum_values(&self, codelist_name: &str) -> Result<Vec<EnumValue>, GraphError> {
            self.mock.get_enum_values(codelist_name).await
        }

        async fn get_composite_columns(
            &self,
            property_name: &str,
            schema_title: &str,
        ) -> Result<Vec<CompositeColumn>, GraphError> {
            self.mock
                .get_composite_columns(property_name, schema_title)
                .await
        }

        async fn get_structured_sub_fields(
            &self,
            schema_title: &str,
        ) -> Result<Vec<StructuredSubField>, GraphError> {
            self.mock.get_structured_sub_fields(schema_title).await
        }

        async fn get_composite_range(
            &self,
            schema_title: &str,
        ) -> Result<Option<CompositeRange>, GraphError> {
            self.mock.get_composite_range(schema_title).await
        }

        async fn get_consumed_fields(
            &self,
            schema_title: &str,
        ) -> Result<Vec<(PropertyNode, String)>, GraphError> {
            self.mock.get_consumed_fields(schema_title).await
        }

        async fn get_codelist_for_property(
            &self,
            property_name: &str,
            schema_title: &str,
        ) -> Result<Option<(CodeList, String)>, GraphError> {
            self.mock
                .get_codelist_for_property(property_name, schema_title)
                .await
        }

        async fn get_required_extensions(
            &self,
            schema_title: &str,
        ) -> Result<Vec<Extension>, GraphError> {
            self.mock.get_required_extensions(schema_title).await
        }

        async fn get_composition_tree(
            &self,
            schema_title: &str,
        ) -> Result<CompositionTree, GraphError> {
            self.mock.get_composition_tree(schema_title).await
        }

        async fn get_allof_targets(&self, schema_title: &str) -> Result<Vec<String>, GraphError> {
            self.mock.get_allof_targets(schema_title).await
        }

        async fn get_referencing_schemas(
            &self,
            schema_title: &str,
        ) -> Result<Vec<String>, GraphError> {
            self.mock.get_referencing_schemas(schema_title).await
        }

        async fn get_referenced_schemas(
            &self,
            schema_title: &str,
        ) -> Result<Vec<SchemaNode>, GraphError> {
            self.mock.get_referenced_schemas(schema_title).await
        }

        async fn get_property_ref_target(
            &self,
            property_name: &str,
            schema_title: &str,
        ) -> Result<Option<SchemaNode>, GraphError> {
            self.point_calls.fetch_add(1, Ordering::Relaxed);
            self.mock
                .get_property_ref_target(property_name, schema_title)
                .await
        }

        async fn get_array_item_schema(
            &self,
            property_name: &str,
            schema_title: &str,
        ) -> Result<Option<SchemaNode>, GraphError> {
            self.mock
                .get_array_item_schema(property_name, schema_title)
                .await
        }

        async fn get_generation_order(&self) -> Result<Vec<String>, GraphError> {
            self.mock.get_generation_order().await
        }

        async fn list_all_property_ref_targets(
            &self,
        ) -> Result<HashMap<(String, String), Option<SchemaNode>>, GraphError> {
            self.batch_calls.fetch_add(1, Ordering::Relaxed);
            self.mock.list_all_property_ref_targets().await
        }
    }

    fn ref_target_mock() -> MockEngine {
        MockEngine::builder()
            .with_properties("PersonType", person_properties())
            .with_ref_target("gender", "PersonType", gender_codelist_schema())
            .build()
    }

    #[test]
    fn ref_target_batch_seeds_per_key_cache_once() {
        block_on(async {
            let inner = CountingInner::new(ref_target_mock());
            let querier = CachingQuerier::new(&inner);

            let gender = gender_codelist_schema();

            // First miss bulk-seeds every key from the batch; covered keys
            // never reach the point query.
            let first = querier
                .get_property_ref_target("gender", "PersonType")
                .await
                .unwrap();
            assert_eq!(first.as_ref(), Some(&gender));
            assert_eq!(inner.batch_calls(), 1);
            assert_eq!(inner.point_calls(), 0);

            // A negative-space key (property without a reference edge) is
            // served from the seed's None entry.
            let none = querier
                .get_property_ref_target("givenName", "PersonType")
                .await
                .unwrap();
            assert_eq!(none, None);
            assert_eq!(inner.batch_calls(), 1);
            assert_eq!(inner.point_calls(), 0);

            // Repeat reads are plain cache hits.
            let _ = querier
                .get_property_ref_target("gender", "PersonType")
                .await
                .unwrap();
            assert_eq!(inner.batch_calls(), 1);
            assert_eq!(inner.point_calls(), 0);

            // A key the batch did not cover (no such property) degrades to
            // the point query.
            let miss = querier
                .get_property_ref_target("absent", "PersonType")
                .await
                .unwrap();
            assert_eq!(miss, None);
            assert_eq!(inner.batch_calls(), 1);
            assert_eq!(inner.point_calls(), 1);
        });
    }

    #[test]
    fn mock_batch_matches_point_lookups() {
        block_on(async {
            let mock = ref_target_mock();
            let batch = mock.list_all_property_ref_targets().await.unwrap();
            // The property universe: the fixture's three PersonType props.
            assert_eq!(batch.len(), 3);
            let gender = gender_codelist_schema();
            assert_eq!(
                batch
                    .get(&("gender".to_string(), "PersonType".to_string()))
                    .cloned()
                    .flatten(),
                Some(gender)
            );
            assert_eq!(
                batch
                    .get(&("givenName".to_string(), "PersonType".to_string()))
                    .cloned()
                    .flatten(),
                None
            );
            for ((pname, stitle), target) in &batch {
                assert_eq!(
                    target.as_ref(),
                    mock.get_property_ref_target(pname, stitle)
                        .await
                        .unwrap()
                        .as_ref()
                );
            }
        });
    }
}

#[cfg(test)]
mod manifest_tests {
    //! WS6: the folded IFML control/route manifest persists and reads back
    //! whole (Mock + CachingQuerier first-read-wins).

    use super::*;
    use crate::mock::MockEngine;
    use crate::traits::GraphIngestor;
    use crate::types::IfmlManifestNode;

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(fut)
    }

    fn manifest_node() -> IfmlManifestNode {
        IfmlManifestNode {
            source_paths: vec!["app.ifml".to_string()],
            model_json: r#"{"formatVersion":1,"edges":[{"source":{"type":"view","value":{"view":"Detail","component":"info"}},"trigger":"escalate","kind":"action","target":"Escalate"}],"actions":[{"name":"Escalate","target":"RefundRequest"}]}"#
                .to_string(),
        }
    }

    #[test]
    fn ifml_manifest_round_trips_through_mock() {
        block_on(async {
            let engine = MockEngine::new();
            engine.ingest_ifml_manifest(&manifest_node()).await.unwrap();

            let loaded = engine.get_ifml_manifest().await.unwrap();
            assert_eq!(loaded.as_ref(), Some(&manifest_node()));
        });
    }

    #[test]
    fn mock_reingest_replaces_the_manifest_singleton() {
        block_on(async {
            let engine = MockEngine::new();
            engine.ingest_ifml_manifest(&manifest_node()).await.unwrap();
            let mut replaced = manifest_node();
            replaced.source_paths = vec!["other.ifml".to_string()];
            engine.ingest_ifml_manifest(&replaced).await.unwrap();

            let loaded = engine.get_ifml_manifest().await.unwrap();
            assert_eq!(loaded.as_ref(), Some(&replaced));
        });
    }

    #[test]
    fn caching_querier_reads_the_manifest_first_read_wins() {
        block_on(async {
            let engine = MockEngine::new();
            engine.ingest_ifml_manifest(&manifest_node()).await.unwrap();
            let querier = CachingQuerier::new(&engine);

            let first = querier.get_ifml_manifest().await.unwrap();
            assert_eq!(first.as_ref(), Some(&manifest_node()));

            // A post-first-read re-ingest does NOT change the cached view
            // (the wrapper is created only in the generation phase — the
            // graph is immutable there).
            let mut moved = manifest_node();
            moved.source_paths = vec!["moved.ifml".to_string()];
            engine.ingest_ifml_manifest(&moved).await.unwrap();
            let second = querier.get_ifml_manifest().await.unwrap();
            assert_eq!(second, first);
        });
    }

    #[test]
    fn caching_querier_caches_an_absent_manifest() {
        block_on(async {
            let engine = MockEngine::new();
            let querier = CachingQuerier::new(&engine);

            // Old graphs carry no manifest node: None, cached, stable.
            let first = querier.get_ifml_manifest().await.unwrap();
            assert_eq!(first, None);
            let second = querier.get_ifml_manifest().await.unwrap();
            assert_eq!(second, None);
        });
    }
}
