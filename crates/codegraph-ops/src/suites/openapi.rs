//! What an app's OpenAPI document must hold (issue #1130). A 200 says
//! nothing: the Workers gateway answered one with a document that left out
//! every domain route.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::error::{OpsError, OpsResult};
use crate::suites::api::http_get_body;
use crate::suites::workers::gateway_binding;

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

/// What the caller knows about the app's routes.
#[derive(Debug, Default)]
pub(crate) struct Expected {
    /// `/api/{version}`, for `collection`.
    pub api_prefix: String,
    /// Domains that must have at least one path each.
    pub domains: Vec<String>,
    /// A `{domain}/{entity}` collection that can be listed and created in.
    pub collection: Option<String>,
    /// Probe only documented `GET`s. For a deployment the suite does not own.
    pub reads_only: bool,
}

/// Fetches `{base_url}/api-docs/openapi.json` and checks its contents.
/// `Ok` holds the number of operations, or everything wrong with them.
pub(crate) async fn check(
    base_url: &str,
    expected: &Expected,
) -> OpsResult<Result<usize, Vec<String>>> {
    let url = format!("{base_url}/api-docs/openapi.json");
    let (status, body) = http_get_body(&url, &[]).await?;
    if status != "200" {
        let line = body.lines().next().unwrap_or_default();
        return Ok(Err(vec![format!("{url} -> {status}: {line}")]));
    }
    let Ok(document) = serde_json::from_str::<Value>(&body) else {
        return Ok(Err(vec![format!("{url} is not JSON")]));
    };
    let mut problems = content_problems(&document, expected);
    let operations: Vec<_> = operations(&document)
        .into_iter()
        .filter(|(method, _)| !expected.reads_only || method == "GET")
        .collect();
    problems.extend(unmounted(base_url, &operations)?);
    Ok(if problems.is_empty() {
        Ok(operations.len())
    } else {
        Err(problems)
    })
}

/// Checks one domain's document: it lists that domain and nothing else.
pub(crate) async fn check_domain(
    base_url: &str,
    api_prefix: &str,
    domain: &str,
) -> OpsResult<Option<String>> {
    let url = format!("{base_url}/api-docs/{domain}/openapi.json");
    let (status, body) = http_get_body(&url, &[]).await?;
    if status != "200" {
        return Ok(Some(format!("{url} -> {status}")));
    }
    let document: Value = serde_json::from_str(&body).unwrap_or_default();
    let own = format!("{api_prefix}/{domain}/");
    let operations = operations(&document);
    let foreign = operations.iter().find(|(_, path)| !path.starts_with(&own));
    Ok(match foreign {
        _ if operations.is_empty() => Some(format!("{url} lists no operation")),
        Some((method, path)) => Some(format!("{url} lists {method} {path}")),
        None => None,
    })
}

/// `(METHOD, path)` of every operation.
fn operations(document: &Value) -> Vec<(String, String)> {
    document["paths"]
        .as_object()
        .into_iter()
        .flatten()
        .flat_map(|(path, item)| {
            METHODS
                .iter()
                .filter(|method| item.get(**method).is_some())
                .map(|method| (method.to_uppercase(), path.clone()))
        })
        .collect()
}

fn content_problems(document: &Value, expected: &Expected) -> Vec<String> {
    let operations = operations(document);
    let mut problems = Vec::new();
    if operations.is_empty() {
        problems.push("the OpenAPI document lists no operation".to_string());
    }
    for domain in &expected.domains {
        // `/api/{version}/{domain}/…`; a gateway names a domain by its binding.
        let listed = operations.iter().any(|(_, path)| {
            path.split('/')
                .nth(3)
                .is_some_and(|segment| gateway_binding(segment) == gateway_binding(domain))
        });
        if !listed {
            problems.push(format!("no path of the `{domain}` domain is listed"));
        }
    }
    if let Some(collection) = &expected.collection {
        let path = format!("{}/{collection}", expected.api_prefix);
        for method in ["GET", "POST"] {
            if !operations.contains(&(method.to_string(), path.clone())) {
                problems.push(format!("{method} {path} is served but not listed"));
            }
        }
    }
    let mut ids = BTreeSet::new();
    for item in document["paths"].as_object().into_iter().flatten() {
        for method in METHODS {
            if let Some(id) = item.1[method]["operationId"].as_str()
                && !ids.insert(id.to_string())
            {
                problems.push(format!("operationId `{id}` is used twice"));
            }
        }
    }
    problems
}

/// The operations whose path the app does not mount. Each is called without
/// credentials: a mounted route answers from its auth layer, while a path no
/// router knows gets axum's 404, which has no body.
fn unmounted(base_url: &str, operations: &[(String, String)]) -> OpsResult<Vec<String>> {
    if operations.is_empty() {
        return Ok(Vec::new());
    }
    let answers = run_curl(&curl_config(base_url, operations))?;
    if answers.len() != operations.len() {
        return Err(OpsError::Http(format!(
            "curl answered {} of {} probes of {base_url}",
            answers.len(),
            operations.len()
        )));
    }
    Ok(operations
        .iter()
        .zip(answers)
        .filter_map(|((method, path), answer)| {
            not_served(&answer).then(|| format!("{method} {path} is listed but answers {answer}"))
        })
        .collect())
}

/// `answer` is curl's `"{status} {body bytes}"`.
fn not_served(answer: &str) -> bool {
    let (status, size) = answer.split_once(' ').unwrap_or((answer, "0"));
    let status: u16 = status.parse().unwrap_or(0);
    status == 0 || status >= 500 || status == 405 || (status == 404 && size == "0")
}

/// One curl config with a transfer per operation, so a thousand probes share
/// a connection instead of a thousand processes.
fn curl_config(base_url: &str, operations: &[(String, String)]) -> String {
    operations
        .iter()
        .map(|(method, path)| {
            format!(
                "url = \"{base_url}{}\"\nrequest = \"{method}\"\noutput = \"/dev/null\"\n\
                 silent\nmax-time = 30\nwrite-out = \"%{{http_code}} %{{size_download}}\\n\"\n",
                fill_parameters(path)
            )
        })
        .collect::<Vec<_>>()
        .join("next\n")
}

/// Path parameters become the nil UUID, which no row has.
fn fill_parameters(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            if segment.starts_with('{') {
                "00000000-0000-0000-0000-000000000000"
            } else {
                segment
            }
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn run_curl(config: &str) -> OpsResult<Vec<String>> {
    let mut child = Command::new("curl")
        .args(["-K", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("curl's stdin is piped");
    let config = config.to_string();
    // Written from a thread: curl answers while it still reads.
    let writer = std::thread::spawn(move || stdin.write_all(config.as_bytes()));
    let output = child.wait_with_output()?;
    let _ = writer.join();
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn expected() -> Expected {
        Expected {
            api_prefix: "/api/v1".into(),
            domains: vec!["leave".into(), "billing".into()],
            collection: Some("leave/leave-request".into()),
            reads_only: false,
        }
    }

    #[test]
    fn a_document_without_the_domain_routes_fails() {
        // What the Workers gateway served before issue #1130.
        let document = json!({ "paths": {
            "/api/v1/auth/whoami": { "get": { "operationId": "whoami" } },
        }});
        let problems = content_problems(&document, &expected());
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(problems[0].contains("`leave`"), "{problems:?}");
        assert!(
            problems[2].contains("GET /api/v1/leave/leave-request"),
            "{problems:?}"
        );
    }

    #[test]
    fn a_complete_document_passes_and_a_repeated_id_fails() {
        let mut document = json!({ "paths": {
            "/api/v1/leave/leave-request": {
                "get": { "operationId": "a" }, "post": { "operationId": "b" }
            },
            "/api/v1/billing/invoice": { "get": { "operationId": "c" } },
        }});
        assert_eq!(
            content_problems(&document, &expected()),
            Vec::<String>::new()
        );
        document["paths"]["/api/v1/billing/invoice"]["get"]["operationId"] = "a".into();
        assert_eq!(
            content_problems(&document, &expected()),
            ["operationId `a` is used twice"]
        );
    }

    #[test]
    fn only_an_unrouted_answer_counts_as_not_served() {
        for served in ["401 88", "404 120", "200 2", "422 40"] {
            assert!(!not_served(served), "{served}");
        }
        for missing in ["404 0", "405 0", "500 90", "000 0"] {
            assert!(not_served(missing), "{missing}");
        }
    }

    #[test]
    fn probes_fill_every_path_parameter() {
        let config = curl_config(
            "http://127.0.0.1:1",
            &[("GET".into(), "/api/v1/a/{a_id}/b/{b_id}".into())],
        );
        assert!(!config.contains('{') || config.contains("%{http_code}"));
        assert_eq!(config.matches("00000000-0000").count(), 2);
    }
}
