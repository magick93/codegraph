//! Unit tests for [`super`] (`ddd::design`), split out of `design.rs` to
//! keep that file under the file-length contract (issue #751).

/// Declared-finder tests never reach the builtin path — an empty
/// feature universe keeps them focused on the signature lowering.
fn features(_title: &str) -> EntityFeatures {
    EntityFeatures::default()
}

use super::*;
use codegraph_core::types::{
    DddApplicationNode, DddDesignFlags, DddModelGraph, DddModuleNode, DddParam, DddRepositoryNode,
    DddRepositoryOperation, DddSearchField, DddSearchNode,
};

fn class_json(name: &str) -> serde_json::Value {
    serde_json::json!({"type": "class", "value": {"package": "nz.example.library", "name": name}})
}

fn string_json() -> serde_json::Value {
    serde_json::json!({"type": "primitive", "value": "string"})
}

fn enum_json(name: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "enum",
        "value": {"package": "nz.example.library", "name": name}
    })
}

fn many_json() -> serde_json::Value {
    serde_json::json!({"lower": 0, "upper": "unbounded"})
}

fn param(name: &str, type_json: serde_json::Value) -> DddParam {
    DddParam {
        name: name.to_string(),
        type_json,
        multiplicity: None,
    }
}

fn design(class: &str, title: Option<&str>, stereotype: &str) -> DddDesignNode {
    DddDesignNode {
        application: "Library".to_string(),
        module: "media".to_string(),
        class: class.to_string(),
        resolved_title: title.map(|t| t.to_string()),
        stereotype: stereotype.to_string(),
        is_abstract: false,
        flags: DddDesignFlags::default(),
        machine_json: None,
        machine_ir_json: None,
        machine_provenance_json: None,
        child_operations: Vec::new(),
        aggregate_boundary: None,
        invariants: Vec::new(),
        ordinal: 0,
        lifecycle: None,
    }
}

fn repository(name: &str, class: &str, ops: Vec<DddRepositoryOperation>) -> DddRepositoryNode {
    DddRepositoryNode {
        application: "Library".to_string(),
        name: name.to_string(),
        design_class: class.to_string(),
        operations: ops,
    }
}

fn builtin(name: &str, builtin: &str, ordinal: usize) -> DddRepositoryOperation {
    DddRepositoryOperation {
        name: name.to_string(),
        builtin: Some(builtin.to_string()),
        return_type: None,
        return_multiplicity: None,
        params: Vec::new(),
        ordinal,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    }
}

fn model(
    designs: Vec<DddDesignNode>,
    repositories: Vec<DddRepositoryNode>,
    searches: Vec<DddSearchNode>,
) -> DddModelGraph {
    DddModelGraph {
        source_path: "library.ddd".to_string(),
        application: DddApplicationNode {
            name: "Library".to_string(),
            base: Some("nz.example.library".to_string()),
            source_path: "library.ddd".to_string(),
            errors: Vec::new(),
            decision_models: Vec::new(),
        },
        modules: vec![DddModuleNode {
            application: "Library".to_string(),
            name: "media".to_string(),
            ordinal: 0,
            errors: Vec::new(),
        }],
        designs,
        repositories,
        services: Vec::new(),
        searches,
        dto_shapes: Vec::new(),
    }
}

#[test]
fn a_projection_dto_never_shadows_the_entity_design_of_its_source() {
    // DD3: `dto BookSummary from Book` lowers a `dto` design whose class
    // is Book — a BOUNDARY beside the entity design, with every flag off
    // and no repository. Indexing it over the entity design would empty
    // the operation set and drop `auditable` for the whole Book plane.
    let mut projection = design("Book", Some("BookType"), "dto");
    projection.ordinal = 1;
    let surface = DddDesignSurface::from_models(&[model(
        vec![
            design("Book", Some("BookType"), "entity"),
            projection,
            // ...and the mirror ordering (DTO first, entity second) must
            // resolve the same way.
            design("Movie", Some("MovieType"), "dto"),
            design("Movie", Some("MovieType"), "entity"),
        ],
        vec![repository(
            "BookRepository",
            "Book",
            vec![
                builtin("findById", "findById", 0),
                builtin("save", "save", 1),
            ],
        )],
        vec![],
    )]);
    for title in ["BookType", "MovieType"] {
        let design = surface.design_for(title).expect("the entity design");
        assert_eq!(
            design.stereotype, "entity",
            "the projection DTO must not shadow the entity design for {title}"
        );
    }
    assert_eq!(
        surface.operations_for("BookType"),
        Some(vec![
            "create".to_string(),
            "update".to_string(),
            "read".to_string()
        ]),
        "the entity design's repository must still map its operations"
    );
}

#[test]
fn surface_indexes_designs_by_resolved_title_and_skips_unresolved() {
    let surface = DddDesignSurface::from_models(&[model(
        vec![
            design("Book", Some("BookType"), "entity"),
            design("Chapter", None, "entity"),
        ],
        vec![],
        vec![],
    )]);
    assert!(!surface.is_empty());
    assert!(surface.design_for("BookType").is_some());
    assert!(surface.design_for("Chapter").is_none());
}

#[test]
fn surface_spans_two_applications_and_modules() {
    let mut second = design("Movie", Some("MovieType"), "entity");
    second.application = "Cinema".to_string();
    second.module = "film".to_string();
    let surface = DddDesignSurface::from_models(&[
        model(
            vec![design("Book", Some("BookType"), "entity")],
            vec![],
            vec![],
        ),
        model(vec![second], vec![], vec![]),
    ]);
    assert!(surface.design_for("BookType").is_some());
    assert!(surface.design_for("MovieType").is_some());
}

#[test]
fn operations_map_from_repository_builtins() {
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository(
            "BookRepository",
            "Book",
            vec![
                builtin("findById", "findById", 0),
                builtin("findAll", "findAll", 1),
                builtin("save", "save", 2),
                builtin("delete", "delete", 3),
            ],
        )],
        vec![],
    )]);
    let ops = surface.operations_for("BookType").expect("design exists");
    assert_eq!(ops, vec!["create", "update", "read", "delete", "list"]);
}

#[test]
fn design_without_repository_maps_to_empty_operations() {
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![],
        vec![],
    )]);
    let ops = surface.operations_for("BookType").expect("design exists");
    assert!(ops.is_empty());
    assert!(surface.operations_for("Unknown").is_none());
}

#[test]
fn rust_name_keyed_callers_resolve_the_type_suffixed_design() {
    // Issue #663 compile-gate finding (the crewbase class): handlers,
    // routers, and openapi key entities by `rust_type_name` — the title
    // with the mox bridge's `Type` suffix stripped (`Timecard` for
    // `TimecardType`) — while the surface is keyed by TITLE. A miss
    // falls back to the config defaults and silently re-adds operations
    // the design's repository does not implement (its Timecard design
    // declares no `delete`, yet the emitted DELETE handler called a
    // command plane that gated it out — E0599).
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Timecard", Some("TimecardType"), "entity")],
        vec![repository(
            "TimecardRepository",
            "Timecard",
            vec![
                builtin("findById", "findById", 0),
                builtin("findAll", "findAll", 1),
                builtin("save", "save", 2),
            ],
        )],
        vec![],
    )]);
    // The exact-title lookup still wins.
    assert_eq!(
        surface.operations_for("TimecardType"),
        Some(vec![
            "create".to_string(),
            "update".to_string(),
            "read".to_string(),
            "list".to_string()
        ])
    );
    // The rust name resolves the same design — NO `delete` (the
    // design's repository declares none).
    let ops = surface
        .operations_for_rust_name("Timecard")
        .expect("the rust-name alias resolves the design");
    assert!(
        !ops.contains(&"delete".to_string()),
        "the design's op set must gate the route plane: {ops:?}"
    );
    // A rust name no design claims stays `None` (defaults flow).
    assert!(surface.operations_for_rust_name("Shelf").is_none());
}

#[test]
fn repository_binds_to_its_design_class_title() {
    let surface = DddDesignSurface::from_models(&[model(
        vec![
            design("Book", Some("BookType"), "entity"),
            design("Movie", Some("MovieType"), "entity"),
        ],
        vec![
            repository(
                "BookRepository",
                "Book",
                vec![builtin("findById", "findById", 0)],
            ),
            repository(
                "MovieRepository",
                "Movie",
                vec![builtin("findAll", "findAll", 0)],
            ),
        ],
        vec![],
    )]);
    assert_eq!(
        surface.operations_for("BookType"),
        Some(vec!["read".to_string()])
    );
    assert_eq!(
        surface.operations_for("MovieType"),
        Some(vec!["list".to_string()])
    );
}

#[test]
fn finder_parsed_enum_param_binds_the_text_code() {
    // P2.5: `findByStatus(BookStatus status)` must resolve to the text
    // column, not be skipped as an unresolvable parameter type.
    let op = DddRepositoryOperation {
        name: "findByStatus".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: None,
        params: vec![param("status", enum_json("BookStatus"))],
        ordinal: 4,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository(
            "BookRepository",
            "Book",
            vec![builtin("findById", "findById", 0), op],
        )],
        vec![],
    )]);
    let finders = surface
        .finders_for("BookType", "Book", &features("Book"))
        .expect("finders lower");
    assert_eq!(finders.len(), 1);
    assert_eq!(finders[0].params[0].rust_type, "String");
}

#[test]
fn finder_parsed_single_scalar_param() {
    let op = DddRepositoryOperation {
        name: "findByTitle".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: None,
        params: vec![param("title", string_json())],
        ordinal: 4,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository(
            "BookRepository",
            "Book",
            vec![builtin("findById", "findById", 0), op],
        )],
        vec![],
    )]);
    let finders = surface
        .finders_for("BookType", "Book", &features("Book"))
        .expect("finders lower");
    assert_eq!(finders.len(), 1);
    let finder = &finders[0];
    assert_eq!(finder.name, "findByTitle");
    assert_eq!(finder.method_name, "find_by_title");
    assert_eq!(finder.params.len(), 1);
    assert_eq!(finder.params[0].name, "title");
    assert_eq!(finder.params[0].rust_type, "String");
    assert!(!finder.returns_many);
    assert_eq!(finder.return_rust_type, "BookResponse");
    assert_eq!(finder.entity_name, "Book");
}

#[test]
fn finder_multiplicity_drives_returns_many() {
    let op = DddRepositoryOperation {
        name: "findByStatus".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: Some(many_json()),
        params: vec![param("status", string_json())],
        ordinal: 4,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository("BookRepository", "Book", vec![op])],
        vec![],
    )]);
    let finders = surface
        .finders_for("BookType", "Book", &features("Book"))
        .expect("finders lower");
    assert!(finders[0].returns_many);
}

#[test]
fn finder_multi_params_and_supported_primitives() {
    let op = DddRepositoryOperation {
        name: "findByNameAndYear".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: Some(many_json()),
        params: vec![
            param("authorName", string_json()),
            param(
                "publishedYear",
                serde_json::json!({"type": "primitive", "value": "int"}),
            ),
            param(
                "published",
                serde_json::json!({"type": "primitive", "value": "boolean"}),
            ),
        ],
        ordinal: 4,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository("BookRepository", "Book", vec![op])],
        vec![],
    )]);
    let finders = surface
        .finders_for("BookType", "Book", &features("Book"))
        .expect("finders lower");
    assert_eq!(finders[0].params.len(), 3);
    assert_eq!(finders[0].params[0].name, "author_name");
    assert_eq!(finders[0].params[0].rust_type, "String");
    assert_eq!(finders[0].params[1].name, "published_year");
    assert_eq!(finders[0].params[1].rust_type, "i64");
    assert_eq!(finders[0].params[2].name, "published");
    assert_eq!(finders[0].params[2].rust_type, "bool");
    assert!(finders[0].returns_many);
}

#[test]
fn finder_skips_no_params_non_entity_return_and_unresolvable_param() {
    let no_params = DddRepositoryOperation {
        name: "findAllSorted".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: None,
        params: vec![],
        ordinal: 4,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let non_entity = DddRepositoryOperation {
        name: "countBooks".to_string(),
        builtin: None,
        return_type: Some(serde_json::json!({
            "type": "primitive", "value": "int"
        })),
        return_multiplicity: None,
        params: vec![param(
            "minYear",
            serde_json::json!({"type": "primitive", "value": "int"}),
        )],
        ordinal: 5,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let unresolvable = DddRepositoryOperation {
        name: "findByAuthor".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: None,
        params: vec![param("author", class_json("Author"))],
        ordinal: 6,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let wrong_entity = DddRepositoryOperation {
        name: "findMovieByTitle".to_string(),
        builtin: None,
        return_type: Some(class_json("Movie")),
        return_multiplicity: None,
        params: vec![param("title", string_json())],
        ordinal: 7,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository(
            "BookRepository",
            "Book",
            vec![no_params, non_entity, unresolvable, wrong_entity],
        )],
        vec![],
    )]);
    assert!(
        surface
            .finders_for("BookType", "Book", &features("Book"))
            .expect("finders lower")
            .is_empty()
    );
}

#[test]
fn finder_with_a_dto_boundary_slot_names_the_boundary() {
    // DD3: a signature slot may be a DTO boundary (`{"dto":"Name"}`).
    // A finder binds and returns the designing entity, so a boundary is
    // refused by NAME — never reported as a generic parse failure.
    let dto = || serde_json::json!({ "dto": "BookSummary" });

    let dto_return = DddRepositoryOperation {
        name: "summaries".to_string(),
        builtin: None,
        return_type: Some(dto()),
        return_multiplicity: None,
        params: vec![param("title", string_json())],
        ordinal: 8,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let reason = lower_finder(
        &dto_return,
        "Book",
        "Book",
        &features("Book"),
        &HashMap::new(),
    )
    .expect_err("a DTO return type cannot lower to a finder");
    assert!(
        reason.contains("DTO boundary `BookSummary`"),
        "reason must name the boundary: {reason}"
    );

    let dto_param = DddRepositoryOperation {
        name: "findBySummary".to_string(),
        builtin: None,
        return_type: Some(class_json("Book")),
        return_multiplicity: None,
        params: vec![param("request", dto())],
        ordinal: 9,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let reason = lower_finder(
        &dto_param,
        "Book",
        "Book",
        &features("Book"),
        &HashMap::new(),
    )
    .expect_err("a DTO parameter cannot lower to a finder");
    assert!(
        reason.contains("DTO boundary `BookSummary`"),
        "reason must name the boundary: {reason}"
    );
}

#[test]
fn finder_with_a_projection_return_lowers_to_the_read_model() {
    // Issue #768: a projection boundary whose source class IS the
    // designing entity is a legal return slot — the finder returns the
    // read model and constructs it through the boundary's `from_row`.
    let dto = || serde_json::json!({ "dto": "BookSummary" });
    let shape = |source: &str| codegraph_core::types::DddDtoShapeNode {
        application: "Library".to_string(),
        module: "catalog".to_string(),
        name: "BookSummary".to_string(),
        source_json: Some(class_json(source)),
        direction: "output".to_string(),
        members: Vec::new(),
        ordinal: 1,
    };
    let op = DddRepositoryOperation {
        name: "summaryById".to_string(),
        builtin: None,
        return_type: Some(dto()),
        return_multiplicity: None,
        params: vec![param("id", class_json("Uuid"))],
        ordinal: 9,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };

    // The accepting shape: source == the designing entity.
    let mut surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository("BookRepository", "Book", vec![op.clone()])],
        vec![],
    )]);
    surface
        .dto_shapes
        .insert("BookSummary".to_string(), shape("Book"));
    let finders = surface
        .finders_for("BookType", "Book", &features("Book"))
        .expect("the projection finder lowers");
    assert_eq!(finders.len(), 1, "{finders:?}");
    assert_eq!(finders[0].return_rust_type, "BookSummary");
    assert_eq!(
        finders[0].projection.as_ref().map(|p| p.name.as_str()),
        Some("BookSummary")
    );
    assert_eq!(
        finders[0].projection.as_ref().map(|p| p.module.as_str()),
        Some("catalog")
    );

    // A boundary deriving from ANOTHER class still refuses, naming both.
    let mut wrong = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository("BookRepository", "Book", vec![op.clone()])],
        vec![],
    )]);
    wrong
        .dto_shapes
        .insert("BookSummary".to_string(), shape("Movie"));
    let reason = lower_finder(
        &DddRepositoryOperation {
            name: "summaryAgain".to_string(),
            ..op.clone()
        },
        "Book",
        "Book",
        &features("Book"),
        &wrong.dto_shapes,
    )
    .expect_err("a foreign-source projection must refuse");
    assert!(reason.contains("derives from `Movie`"), "{reason}");
    assert!(reason.contains("`Book`"), "{reason}");

    // An INPUT-direction boundary is never a read model (the constructor
    // plane emits from_row for output shapes only).
    let mut input = wrong.dto_shapes.get("BookSummary").cloned().unwrap();
    input.direction = "input".to_string();
    let mut input_surface = DddDesignSurface::from_models(&[model(
        vec![design("Book", Some("BookType"), "entity")],
        vec![repository("BookRepository", "Book", vec![op.clone()])],
        vec![],
    )]);
    input_surface
        .dto_shapes
        .insert("BookSummary".to_string(), input);
    let reason = lower_finder(
        &DddRepositoryOperation {
            name: "summaryOnceMore".to_string(),
            ..op
        },
        "Book",
        "Book",
        &features("Book"),
        &input_surface.dto_shapes,
    )
    .expect_err("an input-direction boundary must refuse as a return slot");
    assert!(reason.contains("INPUT boundary"), "{reason}");
}

#[test]
fn search_indexed_by_entity_title_with_boosts() {
    let search = DddSearchNode {
        application: "Library".to_string(),
        module: "media".to_string(),
        name: "BookSearch".to_string(),
        description: None,
        entity_class: "Book".to_string(),
        entity_title: Some("BookType".to_string()),
        text: vec![
            DddSearchField {
                property: "title".to_string(),
                boost: Some(3.0),
                analyzer: None,
            },
            DddSearchField {
                property: "blurb".to_string(),
                boost: None,
                analyzer: Some("simple".to_string()),
            },
        ],
        filters: vec!["status".to_string()],
        sorts: vec!["published_year".to_string()],
        document: Vec::new(),
        ranking: Some("bm25".to_string()),
        analyzer: Some("english".to_string()),
        pagination: None,
        capabilities: Vec::new(),
        ordinal: 0,
    };
    let surface = DddDesignSurface::from_models(&[model(vec![], vec![], vec![search])]);
    let s = surface.search_for("BookType").expect("search indexed");
    assert_eq!(s.text.len(), 2);
    assert_eq!(s.filters, vec!["status"]);
    assert_eq!(s.sorts, vec!["published_year"]);
    let weights = surface.search_boost_weights("BookType").expect("weights");
    // Higher boost first: title gets A.
    assert_eq!(weights[0], ("title".to_string(), 'A'));
    assert_eq!(weights[1], ("blurb".to_string(), 'B'));
}

#[test]
fn stereotype_mismatch_detector() {
    let surface = DddDesignSurface::from_models(&[model(
        vec![
            design("Book", Some("BookType"), "value"),
            design("Movie", Some("MovieType"), "entity"),
        ],
        vec![],
        vec![],
    )]);
    // value design over an entity schema → mismatch
    surface.warn_stereotype_mismatch("BookType", true);
    // entity design over an entity schema → no mismatch
    surface.warn_stereotype_mismatch("MovieType", true);
    // no design → silent
    surface.warn_stereotype_mismatch("Unknown", false);
}

/// Issue #1104: `X create(XDraft draft);` is the create builtin's typed twin
/// — recognised by shape, so it never lowers as an equality finder.
#[test]
fn a_declared_create_is_recognised_by_its_shape() {
    let draft = |type_json: serde_json::Value| DddParam {
        name: "draft".to_string(),
        type_json,
        multiplicity: None,
    };
    let op = |name: &str, param: serde_json::Value, ret: &str| DddRepositoryOperation {
        name: name.to_string(),
        builtin: None,
        return_type: Some(class_json(ret)),
        return_multiplicity: None,
        params: vec![draft(param)],
        ordinal: 0,
        is_protected: false,
        query_json: None,
        sql_json: None,
        capabilities: Vec::new(),
    };
    let dto = serde_json::json!({"dto": "PersonDraft"});
    assert!(is_declared_create(
        &op("create", dto.clone(), "Person"),
        "nz.example.library::Person"
    ));
    // Another name, a domain-typed parameter, or another class: not a create.
    assert!(!is_declared_create(
        &op("enrol", dto.clone(), "Person"),
        "Person"
    ));
    assert!(!is_declared_create(
        &op("create", string_json(), "Person"),
        "Person"
    ));
    assert!(!is_declared_create(&op("create", dto, "Worker"), "Person"));
}
