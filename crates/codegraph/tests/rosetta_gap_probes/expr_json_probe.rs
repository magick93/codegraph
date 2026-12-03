//! WP1.6 — Rune expression payload stability (the wire `RuneExpr` since
//! graph format 25; originally `Expr::to_json`) + expression-typing scope probes
//! (issue #254; findings in `docs/rosetta/findings/wp1.6-expr-json-typing.md`).
//!
//! Questions:
//! (a) Is `Expr::to_json` output stable enough to embed as the condition
//!     payload of a future ConditionNode/RuleNode?
//! (b) Does sigil type-check or interpret expressions? Expected: NO —
//!     parse + name resolution only; the #262 transpiler must scope that
//!     honestly.
//!
//! Characterization only: if a probe fails against the pinned behavior,
//! the surprise is the finding.

use std::collections::BTreeSet;

use phero_ir::rune::RuneExpr;
use phero_rune_model::expr::Expr;
use phero_rune_model::{ModelFile, SemanticElement};
use phero_rune_resolve::wire;

const FAMILIES_MODEL_NAME: &str = "families_probe.rosetta";

/// One type's conditions plus a func and two rules, collectively exercising
/// the Expr variant families. Syntax mirrors the sigil oracle fixtures
/// (`tests/oracle/expressions.rosetta`, `functions.rosetta`); the model is
/// embedded so the probe carries its own source of truth.
const FAMILIES_MODEL: &str = r#"namespace probe.families

version "1.0.0"

enum Quotation:
	Ask
	Bid displayName "Bid Price"

type Trade:
	price number (1..1)
	quantity number (1..1)
	label string (1..1)
	tags string (0..*)
	prices number (0..*)

	condition IntLiteral: 42
	condition NegativeIntLiteral: -7
	condition NumberLiteral: 1.50
	condition StringLiteral: "hello"
	condition BooleanTrue: True
	condition EmptyListLiteral: []
	condition IntListLiteral: [1, 2, 3]
	condition SymbolReference: price
	condition QualifiedSymbol: Trade.price
	condition FeatureCall: price -> label
	condition DeepFeatureCall: prices ->> label
	condition Equality: price = 1.0
	condition NotEquality: price <> 2.0
	condition Comparison: price >= 1.0
	condition Additive: price + quantity = 3.0
	condition Multiplicative: price * quantity + 1.0 = 3.0
	condition LogicalAnd: price = 1.0 and quantity = 2.0
	condition LogicalOr: price = 1.0 or quantity = 2.0
	condition Contains: prices contains 1.0
	condition DefaultOp: price default 0.0 = 0.0
	condition JoinSep: tags join ", " = "a, b"
	condition Exists: price exists
	condition SingleExists: prices single exists
	condition IsAbsent: price is absent
	condition OnlyElement: prices only-element = 1.0
	condition Count: prices count = 1
	condition Flatten: prices flatten = [1.0]
	condition Distinct: prices distinct = [1.0]
	condition Reverse: prices reverse = [1.0]
	condition First: prices first = 1.0
	condition Last: prices last = 1.0
	condition Sum: prices sum = 1.0
	condition FilterExplicit: prices filter p [p > 1.0] = [2.0]
	condition ExtractImplicit: prices extract price + 1.0
	condition ReduceExplicit: prices reduce a, b [a + b] = 3.0
	condition SortFn: prices sort a, b [a - b]
	condition MinFn: prices min p [p > 0.0]
	condition MaxFn: prices max p [p < 10.0]
	condition OneOf: label one-of
	condition ToString: price to-string = "1.0"
	condition ToNumber: label to-number = 1.0
	condition ToInt: label to-int = 1
	condition ToEnum: label to-enum Quotation = Quotation -> Ask
	condition SwitchLiteral: price switch 1 then "a", 2.5 then "b", default "c"
	condition ConditionalElse: if price > 1.0 then prices else [0.0]
	condition ConditionalNoElse: if price > 1.0 then prices
	condition OnlyExistsPaths: (price, quantity) only exists
	condition Constructor: Trade { price: 1.0, quantity: 2.0 }
	condition Disjoint: prices disjoint [1.0, 2.0]
	condition ToDate: label to-date
	condition ToTime: label to-time
	condition ToDateTime: label to-date-time
	condition ToZonedDateTime: label to-zoned-date-time
	condition WithMeta: price with-meta { scheme: "S" }
	condition AsNumber: price as number

func Quote:
	inputs:
		trade Trade (1..1)
	output:
		result number (1..1)

	alias base: trade -> price
	alias deep: trade ->> prices

	condition InputsPresent:
		trade exists and base exists

	set result:
		trade -> price

	add result:
		trade -> quantity * 2.0

	post-condition ResultPresent:
		result exists

eligibility rule IsEligible from Trade:
	price exists and quantity exists

reporting rule LabeledTags from Trade:
	tags
		filter l [l <> ""]
		then join ", "
"#;

const ILLTYPED_MODEL_NAME: &str = "illtyped_probe.rosetta";

/// Deliberately ill-typed conditions (arithmetic mixing number and string,
/// a string compared to a number) next to one unresolvable symbol head.
/// If sigil typed expressions the first three would be diagnostics; the
/// fourth is the control proving resolution is at least name-aware.
const ILLTYPED_MODEL: &str = r#"namespace probe.illtyped

type Widget:
	amount number (1..1)
	name string (1..1)

	condition MixedArithmetic: amount + name = 1.0
	condition LiteralPlusString: amount + "x" = 1
	condition CompareStringToNumber: name > 5
	condition UnknownHead: bogus + 1.0 = 1.0
"#;

fn parse_lower(source_name: &str, text: &str) -> (ModelFile, Vec<String>) {
    // Parse + lower through the pherolang Rune front door (the retired
    // sigil-syntax crates moved there). The lowered file is the resolution's
    // single user file; the syntax diagnostics are those the resolver did not
    // raise (resolution diagnostics carry an `at <path>` help line).
    let pool = vec![(source_name.to_string(), text.to_string())];
    let compilation = phero_driver::rune::compile_rune(
        &[source_name],
        &pool,
        phero_driver::rune::RuneSelection::Exact,
    );
    let syntax: Vec<String> = compilation
        .diagnostics
        .iter()
        .filter(|(_, d)| d.help.is_none())
        .map(|(file, d)| format!("{file}: {}", d.message))
        .collect();
    let resolution = compilation
        .resolution
        .unwrap_or_else(|| panic!("parse produced no unit: {syntax:?}"));
    let model = resolution
        .user_files()
        .first()
        .cloned()
        .expect("one lowered user file");
    (model, syntax)
}

/// Whether a resolver diagnostic is an error (the severity type lives in
/// pherolang's staged Rune diagnostics crate, which codegraph does not name).
fn is_error(severity: &impl std::fmt::Debug) -> bool {
    format!("{severity:?}") == "Error"
}

/// Visit every Expr node (DFS pre-order) hanging off the model: Data
/// conditions, Function conditions/post-conditions/shortcuts/operations,
/// and Rule expressions (sigil-model lib.rs Condition :180, Function :324,
/// Rule :443).
fn walk_model_exprs<F: FnMut(&mut Expr)>(files: &mut [ModelFile], visit: &mut F) {
    fn recurse<F: FnMut(&mut Expr)>(expr: &mut Expr, visit: &mut F) {
        visit(expr);
        // The crate's own visitor drives the descent (sigil-model
        // expr.rs:401 for_each_child_mut).
        expr.for_each_child_mut(&mut |child| recurse(child, visit));
    }
    for file in files.iter_mut() {
        for element in file.elements.iter_mut() {
            match element {
                SemanticElement::Data(d) => {
                    for c in d.conditions.iter_mut() {
                        recurse(&mut c.expression, visit);
                    }
                }
                SemanticElement::Function(f) => {
                    for c in f.conditions.iter_mut().chain(f.post_conditions.iter_mut()) {
                        recurse(&mut c.expression, visit);
                    }
                    for s in f.shortcuts.iter_mut() {
                        recurse(&mut s.expression, visit);
                    }
                    for o in f.operations.iter_mut() {
                        recurse(&mut o.expression, visit);
                    }
                }
                SemanticElement::Rule(r) => recurse(&mut r.expression, visit),
                _ => {}
            }
        }
    }
}

/// Variant identity as recoverable from the JSON shape: the `kind` tag,
/// refined by `op` for the seven Rust variants that all collapse to
/// `"kind": "Binary"` (arithmetic/logical/equality/comparison/contains/
/// disjoint/default).
fn variant_key(expr: &RuneExpr) -> String {
    let kind = codegraph::generate::rosetta_expr::kind_name(expr);
    match expr {
        RuneExpr::Binary(binary) => format!("{kind}({})", binary.op),
        _ => kind.to_string(),
    }
}

/// Probe 1 — parse + lower + resolve a model whose expressions collectively
/// cover the Expr variant families; assert clean resolution and collect
/// every node's `to_json()`.
#[test]
fn parse_and_resolve_exercises_expression_families() {
    let (model, syntax) = parse_lower(FAMILIES_MODEL_NAME, FAMILIES_MODEL);
    assert!(syntax.is_empty(), "syntax diagnostics: {syntax:?}");

    let mut resolution = phero_rune_resolve::resolve(vec![model]);
    let errors: Vec<String> = resolution
        .diagnostics
        .iter()
        .filter(|d| is_error(&d.severity))
        .map(|d| format!("{:?} {} {}: {}", d.severity, d.code, d.path, d.message))
        .collect();
    assert!(errors.is_empty(), "resolution errors: {errors:?}");

    let mut exprs = Vec::new();
    walk_model_exprs(&mut resolution.files, &mut |e| exprs.push(wire::expr(e)));
    assert!(
        exprs.len() >= 100,
        "fixture shrank: only {} expr nodes collected",
        exprs.len()
    );

    let keys: BTreeSet<String> = exprs.iter().map(variant_key).collect();
    println!("distinct variant keys ({}): {keys:?}", keys.len());
    assert!(
        keys.len() >= 8,
        "expected >= 8 distinct variant families, got {keys:?}"
    );
    let required = [
        // literals
        "Int",
        "Number",
        "String",
        "Boolean",
        "List",
        // references / feature calls
        "SymbolReference",
        "FeatureCall",
        "DeepFeatureCall",
        // arithmetic
        "Binary(+)",
        "Binary(*)",
        // equality / comparison / word operators
        "Binary(=)",
        "Binary(<>)",
        "Binary(>=)",
        "Binary(contains)",
        "Binary(default)",
        // logical
        "Binary(and)",
        "Binary(or)",
        // exists / quantifier
        "Exists",
        "Absent",
        "OnlyExists",
        // collection algebra
        "Count",
        "Flatten",
        "Distinct",
        "Reverse",
        "First",
        "Last",
        "Sum",
        "Filter",
        "Map",
        "Reduce",
        "Sort",
        "Min",
        "Max",
        // conditional / dispatch
        "Conditional",
        "Switch",
        // misc
        "Join",
        "OneOf",
        "ToString",
        "ToNumber",
        "ToInt",
        "ToEnum",
        "Constructor",
        "Then",
        "Binary(disjoint)",
        "ToDate",
        "ToDateTime",
        "ToZonedDateTime",
        "WithMeta",
        "As",
    ];
    for key in required {
        assert!(keys.contains(key), "missing family {key}; have {keys:?}");
    }
}

/// Probe 2 — the embedding contract (graph format 25): the wire
/// expression `phero_rune_resolve::wire::expr` renders is deterministic per
/// node, and its JSON round-trips back into an equal `RuneExpr` and the
/// identical string — the stored `expr_json` the transpiler reads.
#[test]
fn wire_expr_is_deterministic_and_serialization_stable() {
    let (model, syntax) = parse_lower(FAMILIES_MODEL_NAME, FAMILIES_MODEL);
    assert!(syntax.is_empty(), "syntax diagnostics: {syntax:?}");
    let mut resolution = phero_rune_resolve::resolve(vec![model]);

    let mut pairs = Vec::new();
    walk_model_exprs(&mut resolution.files, &mut |e| {
        pairs.push((wire::expr(e), wire::expr(e)))
    });
    assert!(!pairs.is_empty());
    for (first, second) in &pairs {
        assert_eq!(first, second, "wire::expr not deterministic for {first:?}");
    }
    for (expr, _) in &pairs {
        let s1 = serde_json::to_string(expr).unwrap();
        let back: RuneExpr = serde_json::from_str(&s1).unwrap();
        assert_eq!(&back, expr, "wire round-trip drifted for {s1}");
        assert_eq!(serde_json::to_string(&back).unwrap(), s1);
    }
    let sample = pairs
        .iter()
        .map(|(v, _)| v)
        .find(|v| variant_key(v) == "Binary(+)")
        .unwrap();
    let json = serde_json::to_string(sample).unwrap();
    assert!(json.starts_with(r#"{"type":"binary","value":"#), "{json}");
}

/// Probe 3 — resolve() does NOT type-check (or interpret) expressions.
/// Three ill-typed conditions parse and resolve silently; the only
/// diagnostic is the unknown-symbol control, proving resolution checks
/// names, not types.
#[test]
fn resolve_does_not_typecheck_expressions() {
    let (model, syntax) = parse_lower(ILLTYPED_MODEL_NAME, ILLTYPED_MODEL);
    // Characterization: the untyped grammar ACCEPTS arithmetic mixing a
    // number attribute with a string attribute/literal and a string
    // compared to an int. (If this ever fails, the parser grew syntax-level
    // type gating — update the finding.)
    assert!(
        syntax.is_empty(),
        "syntax rejected the ill-typed expressions: {syntax:?}"
    );

    let resolution = phero_rune_resolve::resolve(vec![model]);
    let described: Vec<String> = resolution
        .diagnostics
        .iter()
        .map(|d| format!("{:?} {} {}: {}", d.severity, d.code, d.path, d.message))
        .collect();

    // Exactly ONE diagnostic — the deliberate unknown symbol — and it is a
    // name-resolution error, not a type error. `amount + name`,
    // `amount + "x"` and `name > 5` produce nothing at all.
    assert_eq!(described.len(), 1, "diagnostics: {described:?}");
    let d = &resolution.diagnostics[0];
    assert_eq!(d.code, "E0520");
    assert!(is_error(&d.severity), "{:?}", d.severity);
    assert!(
        d.message.contains("unknown symbol 'bogus'"),
        "unexpected message: {}",
        d.message
    );
    assert!(
        d.path.contains("UnknownHead"),
        "diagnostic path: {}",
        d.path
    );
}

/// Probe 4 — the wire model embeds expressions losslessly: each condition
/// carries exactly `wire::expr` of the model expression, ill-typed or not,
/// and diagnostics ride along.
#[test]
fn wire_model_embeds_expressions_losslessly() {
    let (model, syntax) = parse_lower(ILLTYPED_MODEL_NAME, ILLTYPED_MODEL);
    assert!(syntax.is_empty(), "syntax diagnostics: {syntax:?}");
    let resolution = phero_rune_resolve::resolve(vec![model]);

    // Model-side truth: Widget's four condition expressions.
    let widget = resolution.user_files()[0]
        .elements
        .iter()
        .find_map(|e| match e {
            SemanticElement::Data(d) if d.name == "Widget" => Some(d),
            _ => None,
        })
        .unwrap();
    let model_exprs: Vec<RuneExpr> = widget
        .conditions
        .iter()
        .map(|c| wire::expr(&c.expression))
        .collect();
    assert_eq!(model_exprs.len(), 4);

    let sources = vec![(ILLTYPED_MODEL_NAME.to_string(), ILLTYPED_MODEL.to_string())];
    let artifact = wire::to_wire(&resolution, &sources);
    let wire_exprs: Vec<RuneExpr> = artifact
        .files
        .iter()
        .flat_map(|file| &file.elements)
        .filter_map(|element| match element {
            phero_ir::rune::RuneElement::Data(d) if d.name == "Widget" => Some(d),
            _ => None,
        })
        .flat_map(|d| d.conditions.iter().map(|c| c.expression.clone()))
        .collect();
    assert_eq!(wire_exprs, model_exprs, "the artifact's conditions drift");
    let embedded = serde_json::to_string(&wire_exprs[1]).unwrap();
    assert!(embedded.contains(r#""type":"binary""#), "{embedded}");
    assert!(embedded.contains(r#""type":"string""#), "{embedded}");

    // Diagnostics ride along next to the (unchecked) expressions;
    // expression-head E0520s carry no span.
    assert_eq!(artifact.diagnostics.len(), 1, "{:?}", artifact.diagnostics);
    let d = &artifact.diagnostics[0];
    assert_eq!(d.code, "E0520");
    assert_eq!(d.severity, phero_ir::rune::RuneSeverity::Error);
    assert_eq!(d.file, ILLTYPED_MODEL_NAME);
    assert!(d.path.contains("UnknownHead"), "path: {}", d.path);
    assert!(d.span.is_none(), "{:?}", d.span);
}
