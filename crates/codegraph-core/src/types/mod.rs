mod annotation;
mod api;
mod atproto;
mod authorization;
mod case;
mod chart;
mod codelist;
mod composite;
mod composition;
mod condition;
mod ddd;
mod deploy;
mod discovery;
mod edge;
mod events;
mod field_def;
mod function;
mod ifml;
mod incompleteness;
mod media;
mod mox;
mod namespace;
mod persistence;
mod property;
mod regulatory;
mod relationship;
mod rule;
mod schema;
mod security;
mod stats;

pub use annotation::{Annotation, AnnotationArg};
pub use api::{
    ApiOperationNode, ApiResourceNode, ErrorDefinitionNode, HttpEndpointNode, InteractionNode,
    PermissionNode, PipelineNode,
};
// Naming-collision resolution (issue #267): the AT-Protocol repo namespace
// node is renamed `AtprotoNamespaceNode` (grafeo label `AtprotoNamespace`,
// trait methods `ingest_atproto_namespace`/`get_atproto_namespaces`) so the
// graph-wide namespace concept (#267) can own the canonical `NamespaceNode`
// name, `:Namespace` label, and `ingest_namespace`/`list_namespaces` trait
// methods. `EdgeType::InNamespace` stays shared by both features.
pub use atproto::{AtprotoNamespaceNode, CollectionNode, LexiconNode, RepositoryNode};
pub use authorization::{
    ActorNode, ActorPolicyModel, ActorPolicyNode, CapabilityNode, CapabilityScope,
    DelegationRecord, GrantEdge, GrantSessionKind, NeverBothGroup, Permit,
    resolve_effective_permits,
};
pub use case::{
    CASE_PLAN_ITEM_MILESTONE, CASE_PLAN_ITEM_SERVICE, CASE_PLAN_ITEM_STAGE, CASE_PLAN_ITEM_TASK,
    CASE_PLAN_ITEM_TIMER, CaseActorRefNode, CaseCapabilityRefNode, CaseCedarPolicyNode,
    CaseCriterionNode, CaseDecisionModelNode, CaseDecisionRefNode, CaseDecisionTableNode,
    CaseDesignImportNode, CaseEventRefNode, CaseFileDesignNode, CaseFileItemNode, CaseListenerNode,
    CaseListenerTriggerNode, CaseModelGraph, CaseNode, CaseOnPartNode, CaseOperationRefNode,
    CasePlanItemNode, CaseRoleNode, CaseSubscriptionNode, fnv1a64_hex,
};
pub use chart::{ChartDefinitionNode, ChartKind, ChartPropertyBinding};
pub use codelist::{CodeList, EnumValue};
pub use composite::{CompositeColumn, CompositeRange, StructuredSubField};
pub use composition::{
    ColumnInfo, CompositionNode, CompositionTree, FkDirection, FkTarget, ValueConstraints,
    entity_ref_on_delete,
};
pub use condition::{ConditionKind, ConditionNode};
pub use ddd::{
    DddAggregateBoundary, DddAggregateMembership, DddAggregateOrigin, DddApplicationNode,
    DddChildRef, DddConditionPath, DddConditionScope, DddDecisionRef, DddDeletedVisibility,
    DddDeletion, DddDeletionMarker, DddDeletionPropagation, DddDesignFlags, DddDesignNode,
    DddDocumentField, DddDtoMember, DddDtoShapeNode, DddEmittedRef, DddErrorDecl, DddInvariant,
    DddLifecycle, DddMarkerKind, DddModelGraph, DddModuleNode, DddPagination, DddParam,
    DddPayloadBinding, DddRepositoryNode, DddRepositoryOperation, DddSearchField, DddSearchNode,
    DddServiceNode, DddServiceOperation, DddStepBinding, DddStepRef, DddTransitionRef,
};
pub use deploy::{
    DeployApplicationNode, DeployBindingNode, DeployComponentNode, DeployConnectionNode,
    DeployDeploymentNode, DeployEnvNode, DeployMappingNode, DeployModelGraph, DeployPolicyNode,
    DeployProfileNode, DeploySettingNode, DeployTransportNode, DeployValueNode,
};
pub use discovery::{DetectionSource, Extension, ParentCandidate};
pub use edge::{EdgeProperties, EdgeType};
pub use events::{
    EvtChannelNode, EvtCloudEventsNode, EvtDatatypeNode, EvtDeliveryModeNode,
    EvtDeliveryPolicyNode, EvtEventField, EvtEventNode, EvtModelGraph, EvtSubscriptionNode,
};
pub use field_def::{
    FieldDefinition, codelist_enum_name_from_ref, ensure_id_suffix, resolve_field,
    resolve_fk_column_name,
};
pub use function::{
    FunctionAlias, FunctionDispatch, FunctionInput, FunctionNode, FunctionOperation,
    FunctionPostCondition, FunctionTransform, FunctionTransformKind,
};
pub use ifml::{
    ActionNode, DataBindingNode, DataBindingResolution, DataFlowData, EventNode, IfmlManifestNode,
    ModuleDefinitionNode, ModuleUseRecord, NavigationFlowData, NavigationFlowRecord,
    ParameterDefinitionNode, ViewComponentNode, ViewContainerNode, strip_ifml_prefix,
};
pub use incompleteness::{Incompleteness, IncompletenessReason};
pub use media::{
    KeyPlaceholder, KeySegment, KeyTemplate, MediaFieldPlan, MediaObjectRef, MediaPlan,
    MediaProvider, MediaProviderSettings, MediaRouteParent, MediaVisibility, ProviderCapability,
    UploadMode, provider_capabilities,
};
pub use mox::{
    MoxDerivedFeatureNode, MoxDomainModel, MoxEntry, MoxFacet, MoxOperationNode, MoxPackageNode,
    MoxParam, MoxVocabularyNode,
};
pub use namespace::{
    NamespaceImport, NamespaceNode, derive_namespace_depends, descendants, disambiguate_schema_ids,
    namespace_module_path, namespace_module_rust, qualified_schema_id, topological_namespace_order,
    topological_order,
};
pub use persistence::{
    AuditTimestampKind, AuditUserKind, PersistenceChildTable, PersistenceColumn,
    PersistenceColumnRole, PersistenceColumnType, PersistenceEntity, PersistenceEntityRelation,
};
pub use property::{
    CollectionKind, PropertyNode, inject_codelist_properties, ref_target_candidate_title,
};
pub use regulatory::{
    RegulatoryEdgeKind, RegulatoryKind, RegulatoryNode, RegulatoryOwner, RegulatoryRefRecord,
};
pub use relationship::{
    Cardinality, DeletionPropagation, ForeignKeySpec, Ownership, PropagationRule,
    PropagationTrigger, RelationshipNode,
};
pub use rule::{RuleKind, RuleNode, RuleRefRecord};
pub use schema::{
    Access, MOX_CLASS_KIND, MOX_CLASS_KIND_REGISTER, MOX_SOURCE, SchemaClassificationData,
    SchemaNode,
};
pub use security::{
    MembershipNode, MembershipStatus, Scope, ScopeKind, SecurityIdentityNode, TenantNode,
    TenantStrategy,
};
pub use stats::IngestStats;
