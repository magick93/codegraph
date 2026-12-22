//! Decision services a hand-written operation body calls in process (issue
//! #1115, item 3).
//!
//! An `implemented = "manual"` op names the services it uses with `invokes`
//! (so pherolang resolves them against the imported `.dmn` models), but
//! codegraph lowers nothing for it: the body decides when to evaluate each
//! service and what to do with the result. This module renders the typed
//! seam the body calls, appended to the domain's `decisions.rs`:
//!
//! ```text
//! pub mod services {
//!     pub struct PayeInput { #[serde(rename = "grossCents")] pub gross_cents: i64, … }
//!     pub struct PayeOutput { #[serde(rename = "Paye")] pub paye: i64 }
//!     pub fn paye(input: &PayeInput) -> Result<PayeOutput, DecisionError>;
//! }
//! ```
//!
//! Each function serializes its input, runs the module's own `evaluate`
//! (the one dsntk evaluator every other decision plane uses, so a result is
//! reproducible from the embedded model, whose hash is `MODEL_SHA256`), and
//! decodes the result. Nothing is persisted: the body writes when it is done.

use std::collections::{BTreeMap, BTreeSet};

use codegraph_naming::{escape_rust_keyword, to_pascal_case, to_snake_case};
use phero_ir::dmn::DmnModel;

/// One `(model key, service)` pair a manual op of the domain invokes.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WantedService {
    pub key: String,
    pub service: String,
}

/// The Rust type of a DMN type, and whether it needs the decimal number
/// codec (the generated crates serialize `Decimal` as a string, which FEEL
/// would not read as a number).
fn rust_type(type_ref: &phero_ir::TypeRef) -> (String, bool) {
    match crate::ddd::design::phero_type_to_rust(type_ref).as_deref() {
        Some("rust_decimal::Decimal") => ("rust_decimal::Decimal".to_string(), true),
        Some("NaiveDate") => ("chrono::NaiveDate".to_string(), false),
        Some("Uuid") => ("uuid::Uuid".to_string(), false),
        Some(other) => (other.to_string(), false),
        None => ("serde_json::Value".to_string(), false),
    }
}

/// One rendered struct field.
struct Field {
    wire: String,
    ident: String,
    ty: String,
    decimal: bool,
    doc: Option<String>,
}

fn render_struct(out: &mut String, name: &str, doc: &str, fields: &[Field]) {
    out.push_str(&format!("    /// {doc}\n"));
    out.push_str("    #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]\n");
    out.push_str(&format!("    pub struct {name} {{\n"));
    for field in fields {
        if let Some(doc) = &field.doc {
            out.push_str(&format!("        /// {doc}\n"));
        }
        let with = if field.decimal {
            ", with = \"decimal_number\""
        } else {
            ""
        };
        out.push_str(&format!(
            "        #[serde(rename = {:?}{with})]\n        pub {}: {},\n",
            field.wire, field.ident, field.ty
        ));
    }
    out.push_str("    }\n\n");
}

/// Snake-cased, keyword-escaped field idents, refusing two names that
/// collide once snake-cased.
fn ident_for(seen: &mut BTreeSet<String>, wire: &str, owner: &str) -> Result<String, String> {
    let ident = escape_rust_keyword(&to_snake_case(wire));
    if !seen.insert(ident.clone()) {
        return Err(format!(
            "decision service `{owner}`: two names map to the Rust field `{ident}`"
        ));
    }
    Ok(ident)
}

/// The `services` module for the `wanted` services, or an empty string when
/// none is wanted. `models` is `(key, compiled model JSON)`.
pub(crate) fn services_module(
    models: &[(String, String)],
    wanted: &[WantedService],
) -> Result<String, String> {
    if wanted.is_empty() {
        return Ok(String::new());
    }
    let parsed: BTreeMap<&str, DmnModel> = models
        .iter()
        .map(|(key, json)| {
            DmnModel::from_json(json)
                .map(|model| (key.as_str(), model))
                .map_err(|e| format!("decision model `{key}` is not a valid artifact: {e}"))
        })
        .collect::<Result<_, _>>()?;
    let mut body = String::new();
    let mut any_decimal = false;
    let mut fns = BTreeSet::new();
    let mut wanted = wanted.to_vec();
    wanted.sort();
    wanted.dedup();
    for WantedService { key, service } in &wanted {
        let model = parsed
            .get(key.as_str())
            .ok_or_else(|| format!("decision model `{key}` is not embedded"))?;
        let svc = model
            .services
            .iter()
            .find(|s| &s.name == service)
            .ok_or_else(|| format!("decision model `{key}` declares no service `{service}`"))?;
        let fn_name = escape_rust_keyword(&to_snake_case(service));
        if !fns.insert(fn_name.clone()) {
            return Err(format!(
                "decision service `{service}`: another invoked service of the domain is also \
                 named `{fn_name}`; rename one of them"
            ));
        }
        let pascal = to_pascal_case(service);
        let decision = |name: &str| model.decisions.iter().find(|d| d.name == name);

        // The input struct: one field per service input, an input data's
        // type, or a single-output decision's output type.
        let mut seen = BTreeSet::new();
        let mut inputs = Vec::new();
        for name in &svc.inputs {
            let (ty, decimal) = if let Some(data) = model.inputs.iter().find(|i| &i.name == name) {
                rust_type(&data.type_ref)
            } else if let Some(d) = decision(name)
                && let [only] = d.outputs.as_slice()
            {
                rust_type(&only.type_ref)
            } else {
                ("serde_json::Value".to_string(), false)
            };
            any_decimal |= decimal;
            inputs.push(Field {
                wire: name.clone(),
                ident: ident_for(&mut seen, name, service)?,
                ty,
                decimal,
                doc: None,
            });
        }

        // The output struct: one field per output decision. A compound
        // decision (several outputs) gets a struct of its own.
        let mut nested = String::new();
        let mut outputs = Vec::new();
        let mut checks = Vec::new();
        let mut seen = BTreeSet::new();
        for name in &svc.outputs {
            let d = decision(name).ok_or_else(|| {
                format!(
                    "decision service `{service}` outputs `{name}`, which `{key}` does not declare"
                )
            })?;
            let (ty, decimal) = match d.outputs.as_slice() {
                [only] => {
                    checks.push(format!("({name:?}, None)"));
                    rust_type(&only.type_ref)
                }
                many => {
                    let struct_name = format!("{pascal}{}", to_pascal_case(name));
                    let mut inner_seen = BTreeSet::new();
                    let mut fields = Vec::new();
                    for output in many {
                        let (ty, decimal) = rust_type(&output.type_ref);
                        any_decimal |= decimal;
                        checks.push(format!("({name:?}, Some({:?}))", output.name));
                        fields.push(Field {
                            wire: output.name.clone(),
                            ident: ident_for(&mut inner_seen, &output.name, service)?,
                            ty,
                            decimal,
                            doc: None,
                        });
                    }
                    render_struct(
                        &mut nested,
                        &struct_name,
                        &format!("The outputs of decision `{name}`."),
                        &fields,
                    );
                    (struct_name, false)
                }
            };
            any_decimal |= decimal;
            outputs.push(Field {
                wire: name.clone(),
                ident: ident_for(&mut seen, name, service)?,
                ty,
                decimal,
                doc: d.description.clone().map(|text| text.replace('\n', " ")),
            });
        }

        render_struct(
            &mut body,
            &format!("{pascal}Input"),
            &format!(
                "The inputs of decision service `{service}` (`{key}`), named as the model names them."
            ),
            &inputs,
        );
        body.push_str(&nested);
        render_struct(
            &mut body,
            &format!("{pascal}Output"),
            &format!("The decisions service `{service}` returns."),
            &outputs,
        );
        if let Some(doc) = &svc.description {
            body.push_str(&format!("    /// {}\n    ///\n", doc.replace('\n', " ")));
        }
        body.push_str(&format!(
            "    /// Evaluate decision service `{service}` of `{key}` in process. Nothing is \
             persisted;\n    /// a null output (no rule matched) is [`DecisionError::NoRuleMatched`].\n"
        ));
        body.push_str(&format!(
            "    pub fn {fn_name}(input: &{pascal}Input) -> Result<{pascal}Output, DecisionError> {{\n\
             \x20       run({key:?}, {service:?}, input, {sole}, &[{checks}])\n    }}\n\n",
            sole = svc.outputs.len() == 1,
            checks = checks.join(", "),
        ));
    }

    let mut out = String::from(
        "\n/// Decision services a hand-written operation body calls in process (issue\n\
         /// #1115): one typed function per service an `implemented = \"manual\"` op\n\
         /// `invokes`. Each evaluates through [`evaluate`](super::evaluate) and\n\
         /// returns the decisions; nothing is written.\n\
         pub mod services {\n",
    );
    out.push_str(RUNTIME);
    if any_decimal {
        out.push_str(DECIMAL_CODEC);
    }
    out.push_str(&body);
    let trimmed = out.trim_end().to_string();
    Ok(format!("{trimmed}\n}}\n"))
}

/// The error type and the shared evaluate-and-decode helper.
const RUNTIME: &str = r#"    /// A failed in-process evaluation, naming the model and the service.
    #[derive(Debug, Clone, PartialEq)]
    pub enum DecisionError {
        /// The engine refused the evaluation (an input it cannot read, a
        /// model that cannot be built).
        Evaluation {
            model: &'static str,
            service: &'static str,
            message: String,
        },
        /// An output came back null: no rule matched.
        NoRuleMatched {
            model: &'static str,
            service: &'static str,
            output: &'static str,
        },
        /// The result does not have the declared shape.
        Decode {
            model: &'static str,
            service: &'static str,
            message: String,
        },
    }

    impl std::fmt::Display for DecisionError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Evaluation { model, service, message } => {
                    write!(f, "decision service `{service}` ({model}) failed: {message}")
                }
                Self::NoRuleMatched { model, service, output } => write!(
                    f,
                    "decision service `{service}` ({model}) produced no `{output}`: no rule matched"
                ),
                Self::Decode { model, service, message } => {
                    write!(f, "decision service `{service}` ({model}) returned an unexpected result: {message}")
                }
            }
        }
    }

    impl std::error::Error for DecisionError {}

    /// Evaluate `service` of `model` over `input`, shape the result as an
    /// object keyed by output decision, refuse a null output, and decode.
    /// `checks` lists `(decision, output)`: `None` for a single-output
    /// decision, the output name for one field of a compound decision.
    fn run<I: serde::Serialize, O: serde::de::DeserializeOwned>(
        model: &'static str,
        service: &'static str,
        input: &I,
        sole: bool,
        checks: &[(&'static str, Option<&'static str>)],
    ) -> Result<O, DecisionError> {
        let decode = |message: String| DecisionError::Decode { model, service, message };
        let index = super::MODEL_KEYS
            .iter()
            .position(|known| *known == model)
            .ok_or_else(|| decode(format!("decision model `{model}` is not embedded")))?;
        let inputs = serde_json::to_value(input).map_err(|e| decode(e.to_string()))?;
        let result = super::evaluate(index, service, &inputs).map_err(|message| {
            DecisionError::Evaluation { model, service, message }
        })?;
        // The engine returns a sole output decision's value directly.
        let shaped = match (sole, checks.first()) {
            (true, Some((decision, _))) => serde_json::json!({ *decision: result }),
            _ => result,
        };
        for (decision, output) in checks {
            let value = shaped.get(*decision);
            let value = match output {
                Some(output) => value.and_then(|v| v.get(*output)),
                None => value,
            };
            if value.is_none_or(serde_json::Value::is_null) {
                return Err(DecisionError::NoRuleMatched {
                    model,
                    service,
                    output: output.unwrap_or(decision),
                });
            }
        }
        serde_json::from_value(shaped).map_err(|e| decode(e.to_string()))
    }

"#;

/// A `Decimal` as a JSON number, the way the engine reads and writes it.
const DECIMAL_CODEC: &str = r#"    /// `Decimal` fields travel as JSON numbers: the generated crates
    /// serialize `Decimal` as a string, which FEEL does not read as a number.
    mod decimal_number {
        use std::str::FromStr;

        pub fn serialize<S: serde::Serializer>(
            value: &rust_decimal::Decimal,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            let number = serde_json::Number::from_str(&value.normalize().to_string())
                .map_err(serde::ser::Error::custom)?;
            serde::Serialize::serialize(&number, serializer)
        }

        pub fn deserialize<'de, D: serde::Deserializer<'de>>(
            deserializer: D,
        ) -> Result<rust_decimal::Decimal, D::Error> {
            let number: serde_json::Number = serde::Deserialize::deserialize(deserializer)?;
            let text = number.to_string();
            rust_decimal::Decimal::from_str(&text)
                .or_else(|_| rust_decimal::Decimal::from_scientific(&text))
                .map_err(serde::de::Error::custom)
        }
    }

"#;

#[cfg(test)]
mod tests {
    use super::*;

    fn model() -> String {
        let prim = |p: &str| serde_json::json!({ "type": "primitive", "value": p });
        serde_json::json!({
            "formatVersion": phero_ir::dmn::DMN_MODEL_FORMAT_VERSION,
            "name": "Pricing",
            "inputs": [
                { "name": "cents", "typeRef": prim("int") },
                { "name": "note", "typeRef": { "type": "enum", "value": { "package": "p", "name": "Note" } } }
            ],
            "decisions": [
                {
                    "name": "Tier",
                    "outputs": [
                        { "name": "tier", "typeRef": prim("string") },
                        { "name": "discount", "typeRef": prim("int") }
                    ]
                },
                { "name": "Flag", "outputs": [{ "name": "Flag", "typeRef": prim("boolean") }] }
            ],
            "services": [
                { "name": "PriceTier", "inputs": ["cents", "note"], "outputs": ["Tier"] },
                { "name": "Both", "inputs": ["cents"], "outputs": ["Tier", "Flag"] }
            ]
        })
        .to_string()
    }

    fn render(services: &[&str]) -> Result<String, String> {
        services_module(
            &[("rules/pricing.dmn".to_string(), model())],
            &services
                .iter()
                .map(|s| WantedService {
                    key: "rules/pricing.dmn".to_string(),
                    service: (*s).to_string(),
                })
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn no_wanted_service_renders_nothing() {
        assert_eq!(render(&[]).unwrap(), "");
    }

    #[test]
    fn a_sole_compound_decision_gets_its_own_struct() {
        let module = render(&["PriceTier"]).unwrap();
        assert!(module.contains("pub struct PriceTierInput {"), "{module}");
        assert!(module.contains("#[serde(rename = \"cents\")]\n        pub cents: i64,"));
        // An enum the codegraph mapping cannot name travels as JSON.
        assert!(module.contains("pub note: serde_json::Value,"));
        assert!(module.contains("pub struct PriceTierTier {"));
        assert!(module.contains("pub tier: String,"));
        assert!(module.contains("#[serde(rename = \"Tier\")]\n        pub tier: PriceTierTier,"));
        assert!(module.contains(
            "pub fn price_tier(input: &PriceTierInput) -> Result<PriceTierOutput, DecisionError> {\n        run(\"rules/pricing.dmn\", \"PriceTier\", input, true, &[(\"Tier\", Some(\"tier\")), (\"Tier\", Some(\"discount\"))])"
        ));
        assert!(!module.contains("mod decimal_number"));
    }

    #[test]
    fn several_outputs_are_keyed_by_decision() {
        let module = render(&["Both"]).unwrap();
        assert!(module.contains("run(\"rules/pricing.dmn\", \"Both\", input, false, &[(\"Tier\", Some(\"tier\")), (\"Tier\", Some(\"discount\")), (\"Flag\", None)])"), "{module}");
        assert!(module.contains("pub flag: bool,"));
    }

    #[test]
    fn an_unknown_service_is_refused_by_name() {
        assert_eq!(
            render(&["Missing"]).unwrap_err(),
            "decision model `rules/pricing.dmn` declares no service `Missing`"
        );
    }
}
