//! Reads the HTTP routes a generated app MOUNTS out of its emitted routers
//! (issue #1130), so a test can compare them with what the app's OpenAPI
//! document lists. Neither side is a hand list: the routes come from the
//! `.route(..)` / `.nest(..)` / `.merge(..)` calls axum runs.

#![allow(dead_code)]

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// `(METHOD, path)` with every path parameter spelled `{}`.
pub type Operations = BTreeSet<(String, String)>;

pub fn operation(method: &str, path: &str) -> (String, String) {
    (method.to_ascii_uppercase(), normalize(path))
}

/// A router names a parameter as it likes, so only its position counts.
fn normalize(path: &str) -> String {
    let mut out = String::new();
    let mut in_param = false;
    for c in path.chars() {
        match c {
            '{' => {
                in_param = true;
                out.push_str("{}");
            }
            '}' => in_param = false,
            _ if in_param => {}
            _ => out.push(c),
        }
    }
    out.trim_end_matches('/').to_string()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The source without comment lines.
fn code(source: &str) -> String {
    source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The text between the parenthesis at `open` and its partner.
fn call_args(source: &str, open: usize) -> &str {
    let mut depth = 0usize;
    let mut in_string = false;
    for (i, c) in source[open..].char_indices() {
        match c {
            '"' => in_string = !in_string,
            '(' if !in_string => depth += 1,
            ')' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return &source[open + 1..open + i];
                }
            }
            _ => {}
        }
    }
    panic!("unbalanced call: {}", &source[open..]);
}

/// The body of `fn {name}(`.
fn fn_body<'a>(source: &'a str, name: &str) -> &'a str {
    let start = source
        .find(&format!("fn {name}("))
        .unwrap_or_else(|| panic!("no fn {name} in:\n{source}"));
    let rest = &source[start..];
    let end = rest.find("\n}").unwrap_or(rest.len());
    &rest[..end]
}

fn first_string(args: &str) -> &str {
    let start = args.find('"').expect("a path literal") + 1;
    let end = args[start..].find('"').expect("a closed path literal") + start;
    &args[start..end]
}

/// The `.route`s of one router fn, following the `.nest`s it makes to sibling
/// fns in the same file and the functions router it merges.
fn collect(source: &str, name: &str, prefix: &str, functions: Option<&str>, out: &mut Operations) {
    let body = fn_body(source, name);
    let mut at = 0;
    while let Some(dot) = body[at..].find('.').map(|i| i + at) {
        at = dot + 1;
        let rest = &body[dot..];
        if rest.starts_with(".route(") {
            let args = call_args(body, dot + ".route".len());
            let path = first_string(args);
            let handlers = &args[args.find(',').expect("a method router")..];
            let mut found = false;
            for method in ["get", "post", "put", "delete", "patch", "any"] {
                let call = format!("{method}(");
                let mounted = handlers.match_indices(&call).any(|(i, _)| {
                    !handlers[..i].ends_with(|c: char| c.is_alphanumeric() || c == '_')
                });
                if mounted {
                    found = true;
                    // A route served on the HTTP QUERY method is mounted for
                    // every method (axum has no QUERY filter) and documented
                    // as `post`: OpenAPI 3.1 has no `query` operation.
                    let method = if method == "any" { "post" } else { method };
                    out.insert(operation(method, &format!("{prefix}{path}")));
                }
            }
            assert!(found, "no method in `.route({args})`");
        } else if rest.starts_with(".nest(") {
            let args = call_args(body, dot + ".nest".len());
            let path = first_string(args);
            let child = args[args.find(',').expect("a nested router") + 1..]
                .trim()
                .trim_end_matches("()");
            collect(source, child, &format!("{prefix}{path}"), functions, out);
        } else if rest.starts_with(".merge(crate::api::") {
            let functions = functions.expect("the merged functions_api.rs");
            collect(functions, "functions_routes", prefix, None, out);
        }
    }
}

/// The routes one domain's router mounts under `/api/v1/{domain}`. `base` is
/// the crate root holding `src/` (the app root, or `workers/{domain}`).
pub fn domain_routes(base: &Path, domain: &str) -> Operations {
    let api = base.join("src/api").join(domain);
    let source = code(&read(&api.join("router.rs")));
    let functions = fs::read_to_string(api.join("functions_api.rs"))
        .ok()
        .map(|source| code(&source));
    let mut out = Operations::new();
    collect(
        &source,
        "router",
        &format!("/api/v1/{domain}"),
        functions.as_deref(),
        &mut out,
    );
    out
}

/// The routes a stand-alone router file mounts.
pub fn router_routes(file: &Path, name: &str, prefix: &str) -> Operations {
    let mut out = Operations::new();
    collect(&code(&read(file)), name, prefix, None, &mut out);
    out
}

/// The operations of an OpenAPI JSON document.
pub fn document_operations(document: &serde_json::Value) -> Operations {
    let paths = document["paths"].as_object().expect("paths");
    paths
        .iter()
        .flat_map(|(path, item)| {
            item.as_object()
                .expect("a path item")
                .keys()
                .filter(|key| ["get", "post", "put", "delete", "patch"].contains(&key.as_str()))
                .map(|method| operation(method, path))
        })
        .collect()
}

/// The operations a utoipa document module registers in `paths(..)`, resolved
/// through each handler's own `#[utoipa::path(..)]`. `crate_src` is the `src/`
/// the `crate::` paths start at.
pub fn registered_operations(document: &str, crate_src: &Path) -> Operations {
    let document = code(document);
    let mut out = Operations::new();
    for (open, _) in document.match_indices("paths(") {
        for handler in call_args(&document, open + "paths".len()).split(',') {
            let handler = handler.trim();
            if handler.is_empty() {
                continue;
            }
            out.insert(annotated_operation(handler, crate_src));
        }
    }
    out
}

fn annotated_operation(handler: &str, crate_src: &Path) -> (String, String) {
    let mut segments: Vec<&str> = handler
        .strip_prefix("crate::")
        .unwrap_or_else(|| panic!("`{handler}` is not a crate path"))
        .split("::")
        .collect();
    let name = segments.pop().expect("a handler name");
    let file = crate_src.join(segments.join("/")).with_extension("rs");
    let source = code(&read(&file));
    let at = source
        .find(&format!("pub async fn {name}("))
        .unwrap_or_else(|| panic!("{} defines no `{name}`", file.display()));
    let start = source[..at]
        .rfind("#[utoipa::path(")
        .unwrap_or_else(|| panic!("`{handler}` has no #[utoipa::path]"));
    let args = call_args(&source, start + "#[utoipa::path".len());
    let method = args.split(',').next().expect("a method").trim();
    let path_at = args.find("path = ").expect("a path");
    operation(method, first_string(&args[path_at..]))
}
