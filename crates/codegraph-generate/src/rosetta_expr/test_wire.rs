//! Test-only: the compact `{"kind": …}` expression literals the transpiler
//! suites are written in, mapped onto the wire `RuneExpr` (graph format 25).

use serde_json::json;

use super::RuneExpr;

/// The test literals keep the compact `{"kind": …}` spelling the suite was
/// written in; this maps them onto the wire `RuneExpr` (adjacently tagged,
/// camelCase) the transpiler reads. Test-only — production payloads are
/// wire JSON written by the ingest.
pub(crate) fn wire(legacy: serde_json::Value) -> RuneExpr {
    serde_json::from_value(wire_json(&legacy)).expect("test literal maps onto a wire expression")
}

pub(crate) fn wire_json(v: &serde_json::Value) -> serde_json::Value {
    let kind = v["kind"].as_str().expect("test literal has a kind");
    let tag = {
        let mut chars = kind.chars();
        let first = chars.next().unwrap().to_ascii_lowercase();
        format!("{first}{}", chars.as_str())
    };
    let sub = |key: &str| wire_json(&v[key]);
    let function = || match &v["function"] {
        serde_json::Value::Null => None,
        f => Some(json!({
            "parameters": f["parameters"].clone(),
            "body": wire_json(&f["body"]),
        })),
    };
    let functional = || {
        let mut value = json!({"argument": sub("argument")});
        if let Some(f) = function() {
            value["function"] = f;
        }
        value
    };
    let value = match kind {
        "ImplicitVariable" => return json!({"type": "implicitVariable"}),
        "Boolean" | "String" => v["value"].clone(),
        "Number" | "Int" => v["text"].clone(),
        "List" => serde_json::Value::Array(
            v["elements"]
                .as_array()
                .unwrap()
                .iter()
                .map(wire_json)
                .collect(),
        ),
        "SymbolReference" => json!({
            "symbol": v["symbol"],
            "explicit": v.get("explicit").cloned().unwrap_or(json!(false)),
            "args": v.get("args").and_then(|a| a.as_array()).map(|a| a.iter().map(wire_json).collect::<Vec<_>>()).unwrap_or_default(),
        }),
        "FeatureCall" | "DeepFeatureCall" => {
            json!({"receiver": sub("receiver"), "feature": v["feature"]})
        }
        "Binary" => {
            let mut value = json!({"op": v["op"], "left": sub("left"), "right": sub("right")});
            if let Some(card) = v.get("cardMod") {
                value["cardMod"] = card.clone();
            }
            value
        }
        "Join" => json!({
            "left": sub("left"),
            "right": sub("right"),
            "explicitSeparator": v.get("explicitSeparator").cloned().unwrap_or(json!(false)),
        }),
        "Conditional" => json!({
            "if": sub("if"),
            "then": sub("then"),
            "else": sub("else"),
            "full": v.get("full").cloned().unwrap_or(json!(true)),
        }),
        "OnlyExists" => json!({
            "args": v["args"].as_array().unwrap().iter().map(wire_json).collect::<Vec<_>>(),
            "parentheses": v.get("parentheses").cloned().unwrap_or(json!(false)),
        }),
        "Exists" => json!({
            "modifier": v.get("modifier").cloned().unwrap_or(json!("none")),
            "argument": sub("argument"),
        }),
        "Min" | "Max" | "Filter" | "Map" | "Reduce" | "Sort" | "Then" => functional(),
        "Switch" => json!({
            "argument": sub("argument"),
            "cases": v["cases"].as_array().unwrap().iter().map(|case| {
                let expression = wire_json(&case["expression"]);
                if case.get("default").and_then(|d| d.as_bool()).unwrap_or(false) {
                    json!({"expression": expression})
                } else if case["guard"]["kind"] == "Literal" {
                    json!({"guard": {"type": "literal", "value": wire_json(&case["guard"]["value"])}, "expression": expression})
                } else {
                    json!({"guard": {"type": "reference", "value": case["guard"]["target"]}, "expression": expression})
                }
            }).collect::<Vec<_>>(),
        }),
        "WithMeta" => json!({
            "argument": sub("argument"),
            "entries": v.get("entries").and_then(|e| e.as_array()).map(|e| e.iter().map(|kv| json!({"key": kv["key"], "value": wire_json(&kv["value"])})).collect::<Vec<_>>()).unwrap_or_default(),
        }),
        "As" => json!({"type": v["type"], "argument": sub("argument")}),
        "ToEnum" => json!({"enumeration": v["enumeration"], "argument": sub("argument")}),
        "Choice" => {
            json!({"necessity": v["necessity"], "attributes": v["attributes"], "argument": sub("argument")})
        }
        "Constructor" => {
            json!({"type": v["type"], "values": [], "implicitEmpty": v["implicitEmpty"]})
        }
        // The unary families carry their argument directly.
        _ => sub("argument"),
    };
    json!({"type": tag, "value": value})
}

/// A compact test literal (as JSON text) → the stored wire `expr_json`.
pub(crate) fn wire_str(legacy: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(legacy).expect("test literal is JSON");
    serde_json::to_string(&wire(value)).expect("wire serializes")
}
