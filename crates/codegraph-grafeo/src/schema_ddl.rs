/// Version of the graph schema/document format produced by this binary.
/// Persisted graphs and exported artifacts carry it; a reader refusing a
/// NEWER version than its own constant keeps old binaries honest, and a
/// writer bumping it invalidates persisted-graph caches deterministically.
///
/// NOT bumped for issue #279 (`Schema.access`/`Schema.annotations`): the
/// properties are nullable, old persisted graphs read them as NULL
/// (→ `None`), and inserts of the new properties are tolerated on
/// pre-existing node types — verified against the grafeo engine.
///
/// Bumped for issue #590 (`DddServiceOperation.condition`): the field rides
/// the `:DddService.operations_json` blob, so a cached graph persisted by a
/// pre-#590 binary would read every op condition as `None` and silently
/// drop the route-level transition guards — cold re-ingest instead.
///
/// NOT bumped for the pherolang 194056b mirror fields: `emits`/`invokes` ride
/// the same `operations_json` blob (old payloads deserialize to `[]` via
/// serde defaults), `DddService.decision_dependencies` rides a new nullable
/// `decision_dependencies_json` prop (old graphs read NULL → `[]`, and
/// inserts of new properties on pre-existing node types are tolerated —
/// the #279 precedent), and old binaries could never author the new
/// clauses anyway, so no information can be silently lost.
///
/// Bumped to 3 for the `.ddd` machine mirror (`DddDesign.machine_json`): a
/// cached graph persisted by a pre-machine binary reads the new nullable
/// prop as NULL, silently losing the lifecycle — cold re-ingest instead.
///
/// Bumped to 4 for the IFML manifest plane (WS6): the folded
/// `IfmlManifestNode` (whole `IfmlManifest` blob) is a NEW node type —
/// the #279 nullable-prop tolerance covers reads, but a cached graph
/// persisted by a pre-WS6 binary would serve no manifest to the action
/// plane and silently drop the e2e action surface — cold re-ingest
/// instead.
///
/// Bumped to 6 for DD9 typed repository queries (issue #659):
/// `DddRepositoryOperation.query_json`/`capabilities_json` are new
/// nullable props, and a cached graph persisted by a pre-DD9 binary
/// reads them as NULL — a design query would silently degrade to the
/// equality-finder heuristic it replaces. Cold re-ingest instead.
///
/// Bumped to 7 for executable statement bodies (issue #662):
/// `DddServiceOperation.bodies`/`body_receiver`/`throws` ride the
/// serde-serialized `operations_json` blob, so a cached graph persisted by
/// a pre-#662 binary deserializes them as EMPTY (serde defaults) — every
/// bodied operation would silently degrade to the 501 seam it replaces,
/// with no error. Cold re-ingest instead.
///
/// Bumped to 8 for authored transition bindings (issue #660):
/// `DddServiceOperation.transition` rides the serde-serialized
/// `operations_json` blob, so a cached graph persisted by a pre-#660
/// binary deserializes it as `None` — every authored binding would
/// silently degrade to the trigger heuristics it replaces (a wrong
/// `from -> to`, or none at all), with no error. Cold re-ingest instead.
///
/// Bumped to 9 for mox explicit table names and register classes (issue
/// #668): a pre-#668 binary ingested `class X table "…"` with the DERIVED
/// `pg_table_name` (ignoring the declaration) and a `register` class as an
/// ordinary entity. A warm cache would keep serving the derived table and the
/// entity/CRUD surface with no error — the delivered facts (declared table,
/// `mox_class_kind = "register"` annotation, codelist classification) are
/// exactly the ones a cached graph silently lacks. Cold re-ingest instead.
///
/// Bumped to 10 for aggregate child operations (issue #661):
/// `DddDesignNode.child_operations` is a new nullable prop
/// (`child_operations_json`) and `DddServiceOperation.child_scope` rides
/// the `operations_json` blob. A cached graph persisted by a pre-#661
/// binary would serve NO child operations at all — a modeled
/// `children PayRun { addLine => lines.add }` block would silently emit
/// nothing (the pre-#661 silent-drop) instead of its nested action route.
/// Cold re-ingest instead.
///
/// Bumped to 11 for injected-scope `when` guards (issue #663):
/// `DddServiceOperation.condition_paths` rides the `operations_json` blob,
/// so a cached graph persisted by a pre-#663 binary deserializes it as
/// EMPTY and silently keeps refusing every cross-entity guard. Cold
/// re-ingest instead.
///
/// Bumped to 12 for authored aggregate boundaries and design invariants
/// (DD4/DD5, issue #666): `DddDesignNode.aggregate_boundary` and
/// `.invariants` are new nullable props (`aggregate_json`/
/// `invariants_json`). A cached graph persisted by a pre-#666 binary
/// serves an UNDECIDED boundary and no invariants — the authored facts a
/// later slice's enforcement plane consumes are exactly the ones it
/// silently lacks. Cold re-ingest instead.
///
/// Bumped to 13 for the DD7 declared error vocabulary (issue #665):
/// `DddApplicationNode.errors` and `DddModuleNode.errors` ride new
/// `errors_json` props. A cached graph persisted by a pre-#665 binary
/// deserializes both as EMPTY — every declared variant the generated
/// `{Domain}Error` plane would carry silently vanishes, and every
/// `throws` entry silently maps to no variant. Cold re-ingest instead.
///
/// Bumped to 14 for the modeled DTO boundary family (issue #667): the
/// `DddDtoShape` node + `DddHasDtoShape` edge are new. A cached graph
/// persisted by a pre-#667 binary serves NO boundaries — every modeled
/// DTO plane (and the #768 projection constructors that lower onto it)
/// silently vanishes. Cold re-ingest instead.
///
/// Bumped to 15 for the machine kernel mirror (issue #815,
/// pherolang#388): `DddDesignNode.machine_ir_json` +
/// `machine_provenance_json` are new nullable props. A cached graph
/// persisted by a pre-#815 binary serves no machine IR — the compiled
/// artifact the machine kernel emitter embeds and validates is exactly
/// what it silently lacks. Cold re-ingest instead.
///
/// Bumped to 20 for `.evt` payload datatype lowering (issue #898): each
/// `EvtEventField` gains a serde-defaulted `datatype` (the `.mox` datatype
/// the field is typed by, with the Rust type it lowers to). A cached graph
/// persisted by a pre-#898 binary reads every datatype-typed payload field
/// as untyped (`serde_json::Value`) — the declared-id payloads would keep
/// refusing. Cold re-ingest instead.
///
/// Bumped to 18 for artifact-owned cases (pherolang CM1–CM8, epic #872
/// batch B1): a `:CaseModel` is now keyed by the OWNING `.ddd` file and its
/// `CaseModelGraph` mirror gains the owning module, the case version,
/// `requires`/`requiresRef`, `emits`/`emission`, subscriptions, role
/// `actorRef`, the case-file `design`, plan-item `executeRef`/`invokesRef`/
/// `requiresRef`/`emits`, and the entry/exit criteria (on-parts). A warm
/// pre-B1 cache would serve the standalone-`.cmmn` shape — cold re-ingest.
///
/// Bumped to 19 for case executor wiring (issue #875, epic #872 C3): the
/// `CaseModelGraph` mirror gains the embedded `.dmn` decision models (+
/// their tables) and the decision task's `inputs`/`outputs`/model key. A
/// warm pre-#875 cache deserializes them EMPTY, so every decision task
/// would refuse as "model not gathered" — cold re-ingest instead.
///
/// Bumped to 17 for the case plane (pherolang#436, issue #873): a
/// `:CaseModel` node per compiled `.cmmn` model, carrying the whole
/// `CaseModelGraph` (the engine-ready `CaseDefinition` JSON included). A
/// cached graph persisted by a pre-#873 binary carries no case node, so a
/// warm cache would silently generate an app with no case runtime — cold
/// re-ingest instead.
///
/// Bumped to 16 for grant session kinds (issue #635): the `Grant` edge
/// gains a nullable `session_kind` prop. A cached graph persisted by a
/// pre-#635 binary reads every grant as `any` — a `permit human X` would
/// admit agent sessions (fail-open). Cold re-ingest instead.
///
/// Bumped to 21 for Cedar case authorization (issue #877, epic #872 C5):
/// the `:CaseModel` blob gains the upstream Cedar policy sets
/// (`cedar_policies`) and the lowering's refusal (`cedar_refusal`). A cached
/// graph persisted by a pre-#877 binary carries neither, so the generated
/// case gate would evaluate an EMPTY actor policy (every capability denied)
/// — cold re-ingest instead.
///
/// Bumped to 22 for datatype base mapping (issue #896): a `.mox` datatype
/// with no `format` now maps by the primitive it `wraps` (`wraps int` is an
/// INTEGER/`i32` property, not TEXT/`String`). The cache inputs hash covers
/// the model files, not the codegraph rev, so a warm pre-#896 cache would
/// keep serving the TEXT properties — cold re-ingest instead.
///
/// Bumped to 23 for case versioning (issue #881, epic #872 C9): each
/// `:CaseModel` case gains its verbatim phero-ir `CaseDef`
/// (`case_def_json`), the input of the compatibility classification the
/// generator runs against the committed `cases.lock.json`. A cached graph
/// persisted by a pre-#881 binary carries none, so every changed case would
/// refuse as unclassifiable — cold re-ingest instead.
///
/// Bumped to 24 for collection kinds (issue #664): a many-valued `.mox`
/// property carries its `collection` (`unique_list` / `set`). The cache
/// inputs hash covers the model files, not the codegraph rev, so a warm
/// pre-#664 cache would serve every set as a plain list — cold re-ingest
/// instead.
///
/// Bumped to 26 for the design decision plane (issue #671): a
/// `:DddApplication` carries the `.dmn` models it imports
/// (`decision_models_json`) and a service operation its resolved
/// `decision_refs` (inside `operations_json`). A cached graph persisted by a
/// pre-#671 binary serves neither, so every `invokes` would generate no
/// decision call — cold re-ingest instead.
///
/// Bumped to 27 for checked SQL repository queries (pherolang#505, DD10):
/// `DddRepositoryOperation.sql_json` is a new nullable prop. A cached graph
/// persisted by a pre-DD10 binary reads it as NULL, so a SQL read model
/// would silently degrade to an equality finder — cold re-ingest instead.
///
/// Bumped to 28 for IFML manifest v3 (pherolang#514, epic #578): the stored
/// `:IfmlManifest` blob gains `ManifestCommand.output`. A cached graph
/// persisted by a pre-v3 binary holds a v2 blob, which reads every command's
/// output kind as `None` — cold re-ingest instead.
///
/// Bumped to 29 for the target-neutral core (issue #1010, M1c): `:Property`
/// gains `logical_type`, the JSON-encoded neutral `TypeExpr`. A cached graph
/// persisted by a pre-v29 binary has no logical types — cold re-ingest
/// instead.
///
/// Bumped to 30 for the neutral stored-key fact (issue #1010, M2.3):
/// `:Property` gains `stores_key` (written only when true) — the `.mox`
/// path's owned key column, formerly an ingest-path convention. A pre-v30
/// cached `.mox` graph has no `stores_key` and would realise its stored
/// foreign keys under bare names — cold re-ingest instead.
///
/// Bumped to 33 for `.mox` sample values (issue #1043): `:Property` gains
/// `examples`, the JSON-encoded `example` values (written only when
/// declared). A pre-v33 cached graph has none, so the hurl contracts would
/// fall back to generated fixtures — cold re-ingest instead.
///
/// Bumped to 34 for range-wrapper open ends (issue #1055): `:Property` gains
/// `open_end` (written only when true) and `:CompositeRange` drops its unread
/// `open_end`. A pre-v34 cached graph has no `open_end`, so every configured
/// open range would render an end-required form field — cold re-ingest
/// instead.
///
/// Bumped to 35 for the `.ddd` persistence lifecycle (issue #1049):
/// `:DddDesign` gains `lifecycle_json` and `:Capability` gains `scope`. A
/// pre-v35 cached graph would serve no lifecycle, so a soft-deleting design
/// would silently hard-delete — cold re-ingest instead.
///
/// Bumped to 36 for composite service operations (issue #1104,
/// pherolang#525): `DddServiceOperation.steps` rides inside
/// `:DddService.operations_json`. A pre-v36 cached graph would serve a
/// composite as an operation with no implementation — cold re-ingest
/// instead.
///
/// Bumped to 37 for the emitted-event payload bindings (issue #1104 Phase
/// C): `DddServiceOperation.emitted_refs` rides inside
/// `:DddService.operations_json`. A pre-v37 cached graph would serve a
/// composite's `emits` with no bindings — cold re-ingest instead.
///
/// Bumped to 38 for the IFML data bindings: `BindsToEntity` and
/// `BindsToProperty` link to the title the entity name denotes, where they
/// used to assume `{Entity}Type`. A pre-v38 cached graph has no such edge
/// for a bare-titled entity — cold re-ingest instead.
pub const GRAPH_FORMAT_VERSION: u32 = 38;

/// Generation of the grafeo storage engine's on-disk format, distinct from
/// [`GRAPH_FORMAT_VERSION`] (which versions codegraph's own artifact
/// document). Grafeo 0.6 replaced the 0.5.x file format: a persisted graph
/// written by 0.5.x would otherwise be silently migrated in place on the
/// first open (old files kept as `.pre-0.6`). Folding this into the
/// persisted-graph cache inputs hash forces one clean cold re-ingest per
/// engine-format change instead. Bump on every grafeo minor that changes
/// the database file format — or, as at 0.6.0 → 0.6.2 (generation 3), on a
/// release whose query semantics change what an ingest writes (0.6.2: a
/// string never equals a number, `{k: NULL}` matches nothing, wrong-kind
/// operands raise 22G12), so a warm cache never serves a graph the old
/// engine built.
pub const GRAFEO_STORAGE_GENERATION: u32 = 3;

/// Returns GQL DDL statements for node types and edge types.
/// These match the `codegraph-core` shared types (derived from `db/schema.hx`).
pub fn ddl_statements() -> Vec<&'static str> {
    let mut stmts = Vec::new();
    stmts.extend(node_type_ddl());
    stmts.extend(edge_type_ddl());
    stmts
}

/// Returns property names that should be indexed via `GrafeoDB::create_property_index()`.
///
/// Every entry is a property an ingestor edge MATCH (or querier MATCH)
/// actually keys on — property indexes are global by name, so only real
/// MATCH keys earn their maintenance cost (issue #482 additions: the
/// composite/enum/error/regulator keys `insert_edge` matches on).
pub fn indexed_properties() -> Vec<&'static str> {
    vec![
        "title",
        "schema_id",
        "_schema_title",
        "_schema_id",
        "name",
        "_codelist_name",
        "nsid",
        "authority",
        "fqn",
        "did",
        "target_schema",
        "source_schema",
        "subject",
        "identity",
        "tenant",
        // CompositeColumn natural key (`ExpandsTo` target MATCH).
        "suffix",
        "wrapper_schema",
        // CompositeRange natural key (`CollapsesTo`/`ConsumesField` MATCH).
        "pg_column_name",
        // EnumValue natural key (`HasEnumValue` target MATCH).
        "value",
        // ErrorDefinition natural key (`CanReturnError` target MATCH).
        "code",
        // Regulatory natural key (`regulatory_reference_gql` MATCH —
        // `Regulatory {name, kind}`).
        "kind",
    ]
}

/// Node-type DDL — AT Protocol namespaces/lexicons/collections/repos + the shared InNamespace endpoints.
const ATPROTO_NODE_DDL: &[&str] = &[
    // AtprotoNamespace — AT Protocol repo namespaces. Renamed from
    // `Namespace` (issue #267 collision resolution) so the graph-wide
    // namespace concept owns the plain label.
    "CREATE NODE TYPE IF NOT EXISTS AtprotoNamespace (
            authority STRING NOT NULL,
            segment STRING NOT NULL,
            domain STRING NOT NULL
        )",
    // Namespace — graph-wide namespaces (issue #267). `fqn` is the
    // unique key; `parent` is persisted flat (and as a NamespaceParent
    // edge); `source` records the declaration provenance ("config",
    // "discovered", "mox", ...).
    "CREATE NODE TYPE IF NOT EXISTS Namespace (
            fqn STRING NOT NULL,
            parent STRING,
            source STRING
        )",
    // Lexicon — AT Protocol
    "CREATE NODE TYPE IF NOT EXISTS Lexicon (
            nsid STRING NOT NULL,
            lex_type STRING NOT NULL,
            key_strategy STRING NOT NULL,
            revision INTEGER,
            description STRING,
            domain STRING NOT NULL
        )",
    // Collection — AT Protocol
    "CREATE NODE TYPE IF NOT EXISTS Collection (
            nsid STRING NOT NULL,
            key_strategy STRING NOT NULL,
            domain STRING NOT NULL
        )",
    // Repository — AT Protocol
    "CREATE NODE TYPE IF NOT EXISTS Repository (
            did STRING NOT NULL,
            handle STRING,
            pds_endpoint STRING NOT NULL,
            org_name STRING NOT NULL,
            tenancy_mode STRING NOT NULL
        )",
];

/// Node-type DDL — core schema/property plane (Schema, Property, CodeList, EnumValue, composite columns/ranges, Extension, Domain).
const SCHEMA_NODE_DDL: &[&str] = &[
    // SchemaNode — 22 fields from codegraph-core/src/types/schema.rs
    "CREATE NODE TYPE IF NOT EXISTS Schema (
            schema_id STRING NOT NULL,
            title STRING NOT NULL,
            description STRING,
            schema_type STRING NOT NULL,
            classification STRING NOT NULL,
            domain STRING,
            namespace STRING,
            rel_path STRING NOT NULL,
            rust_type_name STRING NOT NULL,
            pg_table_name STRING NOT NULL,
            api_path_segment STRING NOT NULL,
            parent_schema STRING,
            is_entity BOOLEAN NOT NULL,
            is_codelist BOOLEAN NOT NULL,
            is_primitive_wrapper BOOLEAN NOT NULL,
            has_all_of BOOLEAN NOT NULL,
            has_one_of BOOLEAN NOT NULL,
            has_any_of BOOLEAN NOT NULL,
            has_definitions BOOLEAN NOT NULL,
            custom_annotations STRING NOT NULL,
            access STRING,
            annotations STRING
        )",
    // PropertyNode — 16 fields + scalar/item bounds + _schema_title
    // denormalized. Bounds are persisted as STRING (u64/Decimal serialize
    // via to_string) because Decimal has no native grafeo Value;
    // conversions parses back.
    "CREATE NODE TYPE IF NOT EXISTS Property (
            name STRING NOT NULL,
            prop_type STRING NOT NULL,
            description STRING,
            format STRING,
            is_required BOOLEAN NOT NULL,
            is_nullable BOOLEAN NOT NULL,
            is_array BOOLEAN NOT NULL,
            pattern STRING,
            min_length STRING,
            max_length STRING,
            min_items STRING,
            max_items STRING,
            minimum STRING,
            maximum STRING,
            pg_column_name STRING NOT NULL,
            pg_column_type STRING NOT NULL,
            rust_field_name STRING NOT NULL,
            rust_field_type STRING NOT NULL,
            sea_orm_type STRING NOT NULL,
            render_strategy STRING NOT NULL,
            ref_target STRING,
            classification STRING,
            collection STRING,
            logical_type STRING,
            stores_key BOOLEAN,
            examples STRING,
            open_end BOOLEAN,
            _schema_title STRING NOT NULL,
            _schema_id STRING
        )",
    // CodeList — 4 fields
    "CREATE NODE TYPE IF NOT EXISTS CodeList (
            name STRING NOT NULL,
            description STRING,
            pg_table_name STRING NOT NULL,
            render_as STRING NOT NULL
        )",
    // EnumValue — 3 fields + _codelist_name denormalized
    "CREATE NODE TYPE IF NOT EXISTS EnumValue (
            value STRING NOT NULL,
            display_name STRING,
            sort_order INTEGER NOT NULL,
            _codelist_name STRING NOT NULL
        )",
    // CompositeColumn — 5 fields
    "CREATE NODE TYPE IF NOT EXISTS CompositeColumn (
            suffix STRING NOT NULL,
            pg_type STRING NOT NULL,
            rust_type STRING NOT NULL,
            sea_orm_type STRING NOT NULL,
            fk_target STRING
        )",
    // CompositeRange — 5 fields
    "CREATE NODE TYPE IF NOT EXISTS CompositeRange (
            pg_column_name STRING NOT NULL,
            pg_type STRING NOT NULL,
            rust_type STRING NOT NULL,
            start_field STRING NOT NULL,
            end_field STRING NOT NULL
        )",
    // Extension — 1 field
    "CREATE NODE TYPE IF NOT EXISTS Extension (
            name STRING NOT NULL
        )",
    // Domain — 1 field
    "CREATE NODE TYPE IF NOT EXISTS Domain (
            name STRING NOT NULL
        )",
];

/// Node-type DDL — IFML interaction plane (view containers/components, events, actions, params, data bindings, module definitions).
const IFML_NODE_DDL: &[&str] = &[
    // ViewContainer — IFML
    "CREATE NODE TYPE IF NOT EXISTS ViewContainer (
            name STRING NOT NULL,
            label STRING,
            is_xor BOOLEAN NOT NULL DEFAULT false,
            is_default BOOLEAN NOT NULL DEFAULT false,
            is_landmark BOOLEAN NOT NULL DEFAULT false,
            is_modal BOOLEAN NOT NULL DEFAULT false,
            domain STRING
        )",
    // ViewComponent — IFML
    "CREATE NODE TYPE IF NOT EXISTS ViewComponent (
            name STRING NOT NULL,
            component_type STRING NOT NULL,
            mode STRING,
            entity STRING,
            fields STRING,
            filter STRING,
            api_operation STRING,
            spec STRING,
            domain STRING
        )",
    // Event — IFML
    "CREATE NODE TYPE IF NOT EXISTS Event (
            name STRING NOT NULL,
            event_type STRING NOT NULL,
            params STRING,
            domain STRING
        )",
    // Action — IFML
    "CREATE NODE TYPE IF NOT EXISTS ActionNode (
            name STRING NOT NULL,
            domain STRING
        )",
    // ParameterDefinition — IFML
    "CREATE NODE TYPE IF NOT EXISTS ParameterDefinition (
            name STRING NOT NULL,
            direction STRING NOT NULL,
            type_ref STRING NOT NULL,
            domain STRING
        )",
    // DataBinding — IFML
    "CREATE NODE TYPE IF NOT EXISTS DataBinding (
            name STRING NOT NULL,
            conditional_expression STRING,
            expression_language STRING NOT NULL DEFAULT 'ifml',
            domain STRING
        )",
    // ModuleDefinition — IFML
    "CREATE NODE TYPE IF NOT EXISTS ModuleDefinition (
            name STRING NOT NULL,
            domain STRING
        )",
];

/// Node-type DDL — chart plane (issue #577).
const CHART_NODE_DDL: &[&str] = &[
    // ChartDefinition — chart plane (issue #577)
    "CREATE NODE TYPE IF NOT EXISTS ChartDefinition (
            name STRING NOT NULL,
            kind STRING NOT NULL,
            title STRING,
            domain STRING,
            entity STRING,
            entity_title STRING,
            route STRING,
            config_json STRING
        )",
];

/// Node-type DDL — API metamodel (resources, operations, interactions, endpoints, pipelines, errors, permissions).
const API_NODE_DDL: &[&str] = &[
    // ApiResource — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS ApiResource (
            name STRING NOT NULL,
            schema_title STRING NOT NULL,
            domain STRING NOT NULL,
            label STRING,
            path_segment STRING NOT NULL
        )",
    // ApiOperation — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS ApiOperation (
            name STRING NOT NULL,
            kind STRING NOT NULL,
            input_schema STRING,
            output_schema STRING NOT NULL,
            paging BOOLEAN NOT NULL DEFAULT false,
            sorting BOOLEAN NOT NULL DEFAULT false,
            filtering BOOLEAN NOT NULL DEFAULT false,
            domain STRING
        )",
    // Interaction — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS Interaction (
            name STRING NOT NULL,
            transport STRING NOT NULL,
            domain STRING
        )",
    // HttpEndpoint — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS HttpEndpoint (
            name STRING NOT NULL,
            method STRING NOT NULL,
            path_template STRING NOT NULL,
            domain STRING
        )",
    // Pipeline — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS Pipeline (
            name STRING NOT NULL,
            middleware STRING,
            domain STRING
        )",
    // ErrorDefinition — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS ErrorDefinition (
            code STRING NOT NULL,
            description STRING NOT NULL,
            http_status INTEGER NOT NULL,
            domain STRING
        )",
    // Permission — API metamodel
    "CREATE NODE TYPE IF NOT EXISTS Permission (
            name STRING NOT NULL,
            domain STRING
        )",
];

/// Node-type DDL — persistence metamodel (relationships, identities, memberships, tenants).
const PERSISTENCE_NODE_DDL: &[&str] = &[
    // Relationship — persistence metamodel
    "CREATE NODE TYPE IF NOT EXISTS Relationship (
            name STRING NOT NULL,
            source_schema STRING NOT NULL,
            target_schema STRING NOT NULL,
            cardinality STRING NOT NULL,
            ownership STRING NOT NULL,
            fk_json STRING NOT NULL,
            propagation_json STRING NOT NULL,
            domain STRING
        )",
    // SecurityIdentity — persistence metamodel
    "CREATE NODE TYPE IF NOT EXISTS SecurityIdentity (
            name STRING NOT NULL,
            subject STRING NOT NULL,
            domain STRING
        )",
    // Membership — persistence metamodel
    "CREATE NODE TYPE IF NOT EXISTS Membership (
            identity STRING NOT NULL,
            tenant STRING NOT NULL,
            status STRING NOT NULL,
            roles_json STRING NOT NULL,
            valid_from STRING NOT NULL,
            valid_until STRING NOT NULL
        )",
    // Tenant — persistence metamodel
    "CREATE NODE TYPE IF NOT EXISTS Tenant (
            name STRING NOT NULL,
            label STRING NOT NULL,
            strategy_json STRING NOT NULL,
            domain STRING
        )",
];

/// Node-type DDL — pherolang authorization metamodel (actors, capabilities, policy singleton).
const AUTHZ_NODE_DDL: &[&str] = &[
    // Actor — authorization metamodel
    "CREATE NODE TYPE IF NOT EXISTS Actor (
            name STRING NOT NULL,
            kind STRING,
            extends STRING,
            block STRING,
            source STRING
        )",
    // Capability — authorization metamodel
    "CREATE NODE TYPE IF NOT EXISTS Capability (
            name STRING NOT NULL,
            class STRING NOT NULL,
            block STRING,
            source STRING,
            scope STRING
        )",
    // ActorPolicy — authorization metamodel model-level carrier
    "CREATE NODE TYPE IF NOT EXISTS ActorPolicy (
            name STRING NOT NULL,
            blocks STRING,
            never_both STRING
        )",
];

/// Node-type DDL — mox domain metamodel (vocabularies, packages, operations, derived features).
const MOX_NODE_DDL: &[&str] = &[
    // Vocabulary — mox domain metamodel
    "CREATE NODE TYPE IF NOT EXISTS Vocabulary (
            name STRING NOT NULL,
            package STRING NOT NULL,
            source STRING NOT NULL,
            version STRING,
            key_facet STRING NOT NULL,
            facets_json STRING NOT NULL,
            entries_json STRING NOT NULL
        )",
    // MoxPackage — mox domain metamodel package carrier
    "CREATE NODE TYPE IF NOT EXISTS MoxPackage (
            name STRING NOT NULL
        )",
    // Operation — mox domain metamodel (class behavior, verbatim bodies)
    "CREATE NODE TYPE IF NOT EXISTS Operation (
            name STRING NOT NULL,
            class STRING NOT NULL,
            package STRING NOT NULL,
            description STRING,
            return_type STRING NOT NULL,
            params_json STRING NOT NULL,
            bodies_json STRING NOT NULL
        )",
    // DerivedFeature — mox domain metamodel (computed, never stored)
    "CREATE NODE TYPE IF NOT EXISTS DerivedFeature (
            name STRING NOT NULL,
            class STRING NOT NULL,
            package STRING NOT NULL,
            type_ref STRING NOT NULL,
            expr STRING
        )",
];

/// Node-type DDL — constraint plane (issue #261).
const CONSTRAINT_NODE_DDL: &[&str] = &[
    // Condition — constraint plane (issue #261). `options` persists the
    // one_of option titles as a JSON array string; `expr_json` carries
    // the canonical Expr::to_json() payload for named conditions.
    "CREATE NODE TYPE IF NOT EXISTS Condition (
            name STRING NOT NULL,
            owner_title STRING NOT NULL,
            kind STRING NOT NULL,
            expr_json STRING,
            options STRING,
            definition STRING,
            domain STRING
        )",
];

/// Node-type DDL — regulatory reference plane (issue #265).
const REGULATORY_NODE_DDL: &[&str] = &[
    // Regulatory — regulatory reference plane (issue #265). ONE
    // parameterized node type (the Condition precedent) carrying the
    // seven regulatory kinds (report/body/corpus/segment/rule source/
    // rule schema/meta type) in `kind`; the disjoint per-kind payloads
    // persist as one JSON object string in `properties_json`.
    "CREATE NODE TYPE IF NOT EXISTS Regulatory (
            name STRING NOT NULL,
            kind STRING NOT NULL,
            label STRING,
            definition STRING,
            domain STRING,
            properties_json STRING
        )",
];

/// Node-type DDL — computation plane (issue #263).
const COMPUTATION_NODE_DDL: &[&str] = &[
    // Function — computation plane (issue #263). ONE structured node
    // per rosetta func: the common shape persists flat (name, domain,
    // definition, extends_function); the typed structured payload
    // (dispatch head, inputs, output, aliases, operations,
    // post-conditions, transform annotations, open-ended metadata)
    // persists as one JSON object string in `payload_json` — Grafeo
    // node properties are a flat bag, so nested Vecs serialize (the
    // ConditionNode `options`/RegulatoryNode `properties_json`
    // precedent).
    "CREATE NODE TYPE IF NOT EXISTS Function (
            name STRING NOT NULL,
            domain STRING,
            definition STRING,
            extends_function STRING,
            payload_json STRING NOT NULL
        )",
];

/// Node-type DDL — rule plane (issue #264).
const RULE_NODE_DDL: &[&str] = &[
    // Rule — computation plane (issue #264). ONE structured node per
    // rosetta reporting/eligibility rule: the common shape persists
    // flat (name, domain, definition, kind, input_type); the payload
    // (expr_json, open-ended metadata) persists as one JSON object
    // string in `payload_json` (the FunctionNode precedent).
    "CREATE NODE TYPE IF NOT EXISTS Rule (
            name STRING NOT NULL,
            domain STRING,
            definition STRING,
            kind STRING NOT NULL,
            input_type STRING,
            payload_json STRING NOT NULL
        )",
];

/// Node-type DDL — DDD design plane (issue #449).
const DDD_NODE_DDL: &[&str] = &[
    // DDD design plane (issue #449). Seven node families mirroring the
    // phero-ir `.ddd` artifact; service/search sub-structures persist as
    // JSON-string properties (the ActorPolicy singleton pattern), while
    // repository operations are their own node family (repositories are
    // cross-queried).
    "CREATE NODE TYPE IF NOT EXISTS DddApplication (
            name STRING NOT NULL,
            base STRING,
            source_path STRING NOT NULL,
            errors_json STRING NOT NULL,
            decision_models_json STRING
        )",
    "CREATE NODE TYPE IF NOT EXISTS DddModule (
            application STRING NOT NULL,
            name STRING NOT NULL,
            ordinal INTEGER NOT NULL,
            errors_json STRING NOT NULL
        )",
    "CREATE NODE TYPE IF NOT EXISTS DddDesign (
            application STRING NOT NULL,
            module STRING NOT NULL,
            class STRING NOT NULL,
            resolved_title STRING,
            stereotype STRING NOT NULL,
            is_abstract BOOLEAN NOT NULL,
            flags_json STRING NOT NULL,
            machine_json STRING,
            machine_ir_json STRING,
            machine_provenance_json STRING,
            child_operations_json STRING,
            aggregate_json STRING,
            invariants_json STRING,
            lifecycle_json STRING,
            ordinal INTEGER NOT NULL
        )",
    // Modeled DTO boundaries (DD3, issue #667). One node per `dto` design —
    // mirror, projection, and standalone alike (a standalone boundary has no
    // `DddDesign` node, hence its own family). Members ride as one
    // serde-serialized blob (the `child_operations_json` discipline); the
    // boundary name is unique application-wide upstream.
    "CREATE NODE TYPE IF NOT EXISTS DddDtoShape (
            application STRING NOT NULL,
            module STRING NOT NULL,
            name STRING NOT NULL,
            source_json STRING,
            direction STRING NOT NULL,
            members_json STRING NOT NULL,
            ordinal INTEGER NOT NULL
        )",
    "CREATE NODE TYPE IF NOT EXISTS DddRepository (
            application STRING NOT NULL,
            name STRING NOT NULL,
            design_class STRING NOT NULL
        )",
    "CREATE NODE TYPE IF NOT EXISTS DddRepositoryOperation (
            application STRING NOT NULL,
            repository_name STRING NOT NULL,
            name STRING NOT NULL,
            builtin STRING,
            return_type_json STRING,
            return_multiplicity STRING,
            params_json STRING NOT NULL,
            ordinal INTEGER NOT NULL,
            query_json STRING,
            sql_json STRING,
            capabilities_json STRING
        )",
    "CREATE NODE TYPE IF NOT EXISTS DddService (
            application STRING NOT NULL,
            module STRING NOT NULL,
            name STRING NOT NULL,
            description STRING,
            dependencies_json STRING NOT NULL,
            decision_dependencies_json STRING,
            operations_json STRING NOT NULL,
            ordinal INTEGER NOT NULL
        )",
    "CREATE NODE TYPE IF NOT EXISTS DddSearch (
            application STRING NOT NULL,
            module STRING NOT NULL,
            name STRING NOT NULL,
            description STRING,
            entity_class STRING NOT NULL,
            entity_title STRING,
            text_json STRING NOT NULL,
            filters_json STRING NOT NULL,
            sorts_json STRING NOT NULL,
            document_json STRING NOT NULL,
            ranking STRING,
            analyzer STRING,
            pagination_json STRING,
            capabilities_json STRING NOT NULL,
            ordinal INTEGER NOT NULL
        )",
];

/// Node-type DDL — event-contract plane (issue #454).
const EVT_NODE_DDL: &[&str] = &[
    // Event-contract plane (issue #454). Three standalone node families
    // mirroring the phero-ir `.evt` artifact; the intra-file event
    // references (channel publishes, subscription events) and payload
    // fields persist as JSON-string properties (the DddService
    // `operations_json` pattern) — no edge types this time. Unrelated
    // to the IFML `:Event` label.
    "CREATE NODE TYPE IF NOT EXISTS EvtEvent (
            source_path STRING NOT NULL,
            name STRING NOT NULL,
            version STRING,
            fields_json STRING NOT NULL,
            cloud_events_json STRING,
            ordinal INTEGER NOT NULL
        )",
    "CREATE NODE TYPE IF NOT EXISTS EvtChannel (
            source_path STRING NOT NULL,
            name STRING NOT NULL,
            publishes_json STRING NOT NULL,
            scope STRING,
            ordinal INTEGER NOT NULL
        )",
    "CREATE NODE TYPE IF NOT EXISTS EvtSubscription (
            source_path STRING NOT NULL,
            name STRING NOT NULL,
            events_json STRING NOT NULL,
            consumer STRING NOT NULL,
            when_expr STRING,
            delivery_json STRING,
            ordinal INTEGER NOT NULL
        )",
];

/// Node-type DDL — the case plane (pherolang#436, issue #873): one node per
/// compiled `.cmmn` model, the whole graph mirror serialized.
const CASE_NODE_DDL: &[&str] = &[
    // Case plane (pherolang#436, issue #873): ONE node per `.cmmn` model.
    "CREATE NODE TYPE IF NOT EXISTS CaseModel (
            source_path STRING NOT NULL,
            model_json STRING NOT NULL
        )",
];

/// Node-type DDL — deployment plane (pherolang #49) + the IFML manifest singleton (WS6).
const DEPLOY_NODE_DDL: &[&str] = &[
    // Deployment plane (pherolang #49). ONE node per `.deploy` model (the
    // model is small and consumers always want it whole — the
    // FunctionNode payload_json pattern): `source_path` is the upsert
    // key and `model_json` carries the whole `DeployModelGraph`
    // serialized (every sub-type is Serialize/Deserialize), so no node
    // families or edge types this time.
    "CREATE NODE TYPE IF NOT EXISTS DeployModel (
            source_path STRING NOT NULL,
            model_json STRING NOT NULL
        )",
    // IFML manifest plane (pherolang #118, WS6). ONE singleton node per
    // run: `model_json` carries the whole folded `IfmlManifest`
    // serialized (`:DeployModel` pattern — consumers always want it
    // whole), `source_paths` is the JSON array of the `.ifml` files
    // that folded into it. Pre-WS6 graphs carry no node; consumers
    // degrade to `None` (presence-gated).
    "CREATE NODE TYPE IF NOT EXISTS IfmlManifest (
            source_paths STRING NOT NULL,
            model_json STRING NOT NULL
        )",
];

fn node_type_ddl() -> Vec<&'static str> {
    [
        ATPROTO_NODE_DDL,
        SCHEMA_NODE_DDL,
        IFML_NODE_DDL,
        CHART_NODE_DDL,
        API_NODE_DDL,
        PERSISTENCE_NODE_DDL,
        AUTHZ_NODE_DDL,
        MOX_NODE_DDL,
        CONSTRAINT_NODE_DDL,
        REGULATORY_NODE_DDL,
        COMPUTATION_NODE_DDL,
        RULE_NODE_DDL,
        DDD_NODE_DDL,
        EVT_NODE_DDL,
        DEPLOY_NODE_DDL,
        CASE_NODE_DDL,
    ]
    .concat()
}

fn edge_type_ddl() -> Vec<&'static str> {
    vec![
        "CREATE EDGE TYPE IF NOT EXISTS HasProperty (sort_order INTEGER)",
        "CREATE EDGE TYPE IF NOT EXISTS ReferencesSchema (ref_path STRING, resolved_classification STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS ExtendsSchema (composition_type STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS DependsOn (dependency_type STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS HasEnumValue",
        "CREATE EDGE TYPE IF NOT EXISTS UsesCodeList (render_as STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS ExpandsTo (sort_order INTEGER)",
        "CREATE EDGE TYPE IF NOT EXISTS CollapsesTo",
        "CREATE EDGE TYPE IF NOT EXISTS ConsumesField (role STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS ItemsOf",
        "CREATE EDGE TYPE IF NOT EXISTS RequiresExtension",
        "CREATE EDGE TYPE IF NOT EXISTS InDomain",
        "CREATE EDGE TYPE IF NOT EXISTS DomainDepends (dependency_type STRING)",
        // AT Protocol edge types
        "CREATE EDGE TYPE IF NOT EXISTS InNamespace ()",
        "CREATE EDGE TYPE IF NOT EXISTS ProjectsToLexicon ()",
        "CREATE EDGE TYPE IF NOT EXISTS DefinesCollection ()",
        "CREATE EDGE TYPE IF NOT EXISTS LexiconReferences (ref_path STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS StoredInRepository ()",
        // IFML edge types
        "CREATE EDGE TYPE IF NOT EXISTS ContainsViewContainer (sort_order INTEGER)",
        "CREATE EDGE TYPE IF NOT EXISTS ContainsViewComponent (sort_order INTEGER)",
        "CREATE EDGE TYPE IF NOT EXISTS HasEvent",
        "CREATE EDGE TYPE IF NOT EXISTS NavigationFlow (target_param_binding STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS DataFlow (source_param STRING, target_param STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS HasParameter (direction STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS ParameterBindingGroup",
        "CREATE EDGE TYPE IF NOT EXISTS ParameterBinding",
        "CREATE EDGE TYPE IF NOT EXISTS HasDataBinding",
        "CREATE EDGE TYPE IF NOT EXISTS BindsToEntity",
        "CREATE EDGE TYPE IF NOT EXISTS BindsToProperty (role STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS BindsToOperation",
        "CREATE EDGE TYPE IF NOT EXISTS TriggersAction",
        "CREATE EDGE TYPE IF NOT EXISTS ActionEvent (outcome STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS HasModuleDefinition",
        "CREATE EDGE TYPE IF NOT EXISTS HasViewComponentPart (role STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS HasConditionalExpr",
        // Chart plane edge types (issue #577)
        "CREATE EDGE TYPE IF NOT EXISTS ChartBindsEntity",
        "CREATE EDGE TYPE IF NOT EXISTS ChartBindsProperty (role STRING)",
        // API metamodel edge types
        "CREATE EDGE TYPE IF NOT EXISTS ExposesResource",
        "CREATE EDGE TYPE IF NOT EXISTS BindsToSchema",
        "CREATE EDGE TYPE IF NOT EXISTS HasOperation",
        "CREATE EDGE TYPE IF NOT EXISTS InputBoundTo",
        "CREATE EDGE TYPE IF NOT EXISTS OutputBoundTo",
        "CREATE EDGE TYPE IF NOT EXISTS CanReturnError",
        "CREATE EDGE TYPE IF NOT EXISTS RequiresPermission",
        "CREATE EDGE TYPE IF NOT EXISTS HasInteraction",
        "CREATE EDGE TYPE IF NOT EXISTS BindsHttpEndpoint",
        "CREATE EDGE TYPE IF NOT EXISTS UsesPipeline",
        // Persistence metamodel edge types
        "CREATE EDGE TYPE IF NOT EXISTS HasPolicy",
        "CREATE EDGE TYPE IF NOT EXISTS PolicyAppliesTo",
        "CREATE EDGE TYPE IF NOT EXISTS HasRelationship",
        "CREATE EDGE TYPE IF NOT EXISTS RelationshipSource",
        "CREATE EDGE TYPE IF NOT EXISTS RelationshipTarget",
        "CREATE EDGE TYPE IF NOT EXISTS PolicyOnRelationship",
        "CREATE EDGE TYPE IF NOT EXISTS TenantOwns",
        "CREATE EDGE TYPE IF NOT EXISTS HasMembership",
        "CREATE EDGE TYPE IF NOT EXISTS MembershipInTenant",
        "CREATE EDGE TYPE IF NOT EXISTS HasRole",
        // Authorization metamodel edge types
        "CREATE EDGE TYPE IF NOT EXISTS Grant (effect STRING NOT NULL, when_expr STRING, obligations STRING, session_kind STRING)",
        // mox domain metamodel edge types
        "CREATE EDGE TYPE IF NOT EXISTS BelongsToClass ()",
        "CREATE EDGE TYPE IF NOT EXISTS VocabularyInPackage ()",
        // Constraint plane edge types (issue #261)
        "CREATE EDGE TYPE IF NOT EXISTS HasCondition ()",
        // Regulatory reference plane edge types (issue #265)
        "CREATE EDGE TYPE IF NOT EXISTS RegulatoryReference (ref_path STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS HasRuleSource ()",
        "CREATE EDGE TYPE IF NOT EXISTS CorpusInBody ()",
        "CREATE EDGE TYPE IF NOT EXISTS DerivesFrom ()",
        // Computation plane edge types (issue #263)
        "CREATE EDGE TYPE IF NOT EXISTS FunctionExtends ()",
        // Rule plane edge types (issue #264)
        "CREATE EDGE TYPE IF NOT EXISTS RuleAppliesTo ()",
        "CREATE EDGE TYPE IF NOT EXISTS RuleReference (ref_path STRING, rule_source STRING)",
        // Namespace plane edge types (issue #267). InNamespace (shared with
        // AT-Protocol) is declared above; NamespaceDepends is derived and
        // never ingested today.
        "CREATE EDGE TYPE IF NOT EXISTS NamespaceParent ()",
        "CREATE EDGE TYPE IF NOT EXISTS NamespaceImports (wildcard BOOLEAN, alias STRING)",
        "CREATE EDGE TYPE IF NOT EXISTS NamespaceDepends ()",
        // DDD design plane edge types (issue #449). DddBindsClass links a
        // DddDesign/DddSearch to its resolved Schema (advisory).
        "CREATE EDGE TYPE IF NOT EXISTS DddHasModule ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddHasDesign ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddHasDtoShape ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddHasRepository ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddHasService ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddHasSearch ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddHasOperation ()",
        "CREATE EDGE TYPE IF NOT EXISTS DddBindsClass ()",
    ]
}
