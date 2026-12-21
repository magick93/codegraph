//! One transaction per request in the generated HTTP plane (issue #1086).
//!
//! Every query/command handler method has a `*_in` twin that runs on the
//! request's unit of work (`crate::uow::Tx`, `templates/scaffold/uow.tera`).
//! [`thread_unit`] rewrites a rendered handler module so each handler opens
//! ONE unit, routes every query/command call through it, and commits once:
//!
//! - inside a handler body (a `fn` returning `Result<_, AppError>` whose body
//!   binds `let correlation_id = …;`), a call
//!   `state.{d}_{m}_{queries|commands}.{method}(args, <principal>)` becomes
//!   `….{method}_in(&unit, args)`; a command's trailing `correlation_id`
//!   argument goes too, since the unit's session carries it;
//! - the body after the `correlation_id` binding moves into an `async` block
//!   whose result decides the unit: `Ok` commits (a handler that writes) or
//!   releases (a read), `Err` and every early return drop the unit, which
//!   rolls it back.
//!
//! The pass runs on the RENDERED module, so templates and the Rust-rendered
//! blocks (service ops, guards, invariants, includes, decisions) are covered
//! by one rule. `bulk_create` keeps its per-item transactions.

/// The principal argument tail every query/command handler wrapper takes.
const PRINCIPAL: &str = ", api_key_info.api_key_id, api_key_info.organization_id, \
                         api_key_info.user_id, api_key_info.role.clone()";

/// Methods whose wrapper keeps its own transactions.
const KEEP_OWN_TRANSACTIONS: &[&str] = &["bulk_create"];

/// The unit's local names in a rewritten handler.
pub const UNIT: &str = "unit";

/// The parameter a composite step's `_exec_in` callable takes (issue #1104):
/// its caller's unit.
pub const STEP_UNIT_PARAM: &str = "unit: &crate::uow::Tx<'_>";

/// A composite's call into a step's `_exec_in` callable (issue #1104).
const STEP_CALL: &str = "_exec_in(&unit,";

/// Rewrite every handler of a rendered module onto one unit of work.
pub fn thread_unit(content: &str) -> String {
    let mut out = String::with_capacity(content.len() + 1024);
    let mut rest = content;
    while let Some(start) = next_fn(rest) {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let Some(end) = fn_end(rest) else {
            break;
        };
        out.push_str(&thread_fn(&rest[..end]));
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The offset of the next top-level `fn` item (`pub async fn`, `async fn`,
/// `pub(crate) async fn`) at the start of a line.
fn next_fn(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let item = line
            .strip_prefix("pub(crate) ")
            .or_else(|| line.strip_prefix("pub "))
            .unwrap_or(line);
        if item.starts_with("async fn ") {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// The end (exclusive, after the newline) of the `fn` item starting at 0:
/// its closing brace is the first line that is exactly `}`.
fn fn_end(text: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        offset += line.len();
        if line.trim_end_matches(['\n', '\r']) == "}" {
            return Some(offset);
        }
    }
    None
}

fn thread_fn(item: &str) -> String {
    let Some(open) = item.find(" {\n") else {
        return item.to_string();
    };
    let signature = &item[..open];
    let Some(ret) = signature.rsplit_once(") -> ").map(|(_, ret)| ret.trim()) else {
        return item.to_string();
    };
    if !ret.starts_with("Result<") || !ret.ends_with(", AppError>") {
        return item.to_string();
    }
    let body_start = open + " {\n".len();
    let Some(anchor) = correlation_binding(&item[body_start..]) else {
        return item.to_string();
    };
    let split = body_start + anchor;
    let (head, tail) = item.split_at(split);
    let Some(close) = tail.strip_suffix("}\n").or_else(|| tail.strip_suffix('}')) else {
        return item.to_string();
    };
    let (rewritten, calls) = rewrite_calls(close);
    // A composite service operation (issue #1104) runs its steps' `_exec_in`
    // callables on the unit it opens here.
    let composite = rewritten.contains(STEP_CALL);
    // A hand-written operation body (issue #1115) runs on the unit too, and
    // may write through it.
    let manual = rewritten.contains(crate::ddd::service_ops::render::MANUAL_CONTEXT);
    if calls == 0 && !rewritten.contains("unit.conn()") && !composite && !manual {
        return item.to_string();
    }
    if signature.contains(STEP_UNIT_PARAM) {
        // A composite step's callable runs on its caller's unit: it opens,
        // commits and releases nothing (issue #1104).
        let mut out = String::with_capacity(item.len());
        out.push_str(head);
        out.push_str(&rewritten);
        out.push_str("}\n");
        return out;
    }
    // A handler that writes, or queues work for after the commit (a case
    // domain-event signal), commits; a pure read releases.
    let writes = rewritten.contains("_commands.")
        || rewritten.contains("_commands\n")
        || rewritten.contains("unit.after_commit(")
        || composite
        || manual;
    let mut out = String::with_capacity(item.len() + 1024);
    out.push_str(head);
    out.push_str(
        "    // One transaction for the whole request (issue #1086): every query and\n\
         \x20   // command below runs on `unit`; an error or early return rolls it back.\n\
         \x20   let unit_db = state.uow_client().await\n\
         \x20       .map_err(|e| AppError::from_db_error(e).with_correlation_id(correlation_id))?;\n\
         \x20   let unit = unit_db.begin(crate::uow::Session::new(api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone(), correlation_id)).await\n\
         \x20       .map_err(|e| AppError::from_db_error(e).with_correlation_id(correlation_id))?;\n",
    );
    out.push_str(&format!("    let unit_result: {ret} = async {{\n"));
    for line in rewritten.split_inclusive('\n') {
        if line.trim().is_empty() {
            out.push_str(line);
        } else {
            out.push_str("    ");
            out.push_str(line);
        }
    }
    if !rewritten.ends_with('\n') {
        out.push('\n');
    }
    out.push_str("    }\n    .await;\n");
    out.push_str("    let value = unit_result?;\n");
    if writes {
        out.push_str(
            "    unit.commit().await\n\
             \x20       .map_err(|e| AppError::from_db_error(e).with_correlation_id(correlation_id))?;\n",
        );
    } else {
        out.push_str("    unit.release();\n");
    }
    out.push_str("    Ok(value)\n}\n");
    out
}

/// The offset just past the body's top-level `let correlation_id = …;`
/// statement (it may span lines).
fn correlation_binding(body: &str) -> Option<usize> {
    let mut offset = 0;
    let mut in_binding = false;
    for line in body.split_inclusive('\n') {
        if line.starts_with("    let correlation_id = ") {
            in_binding = true;
        }
        offset += line.len();
        if in_binding && line.trim_end().ends_with(';') {
            return Some(offset);
        }
    }
    None
}

/// Rewrite every principal-passing query/command call of `body`; returns the
/// rewritten text and the number of calls rewritten.
fn rewrite_calls(body: &str) -> (String, usize) {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut copied = 0;
    let mut count = 0;
    let mut search = 0;
    while let Some(found) = body[search..].find("state.") {
        let at = search + found;
        search = at + "state.".len();
        // `state.` must start an expression (not `self.state.` / `xstate.`).
        if at > 0
            && (bytes[at - 1].is_ascii_alphanumeric()
                || bytes[at - 1] == b'_'
                || bytes[at - 1] == b'.')
        {
            continue;
        }
        let field_start = at + "state.".len();
        let field_len = body[field_start..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(body.len() - field_start);
        let field = &body[field_start..field_start + field_len];
        if !(field.ends_with("_queries") || field.ends_with("_commands")) {
            continue;
        }
        let mut cursor = field_start + field_len;
        cursor += body[cursor..].len() - body[cursor..].trim_start().len();
        if !body[cursor..].starts_with('.') {
            continue;
        }
        let method_start = cursor + 1;
        let method_len = body[method_start..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(0);
        let method = &body[method_start..method_start + method_len];
        let paren = method_start + method_len;
        if method.is_empty()
            || !body[paren..].starts_with('(')
            || KEEP_OWN_TRANSACTIONS.contains(&method)
        {
            continue;
        }
        let Some(close) = matching_paren(body, paren) else {
            continue;
        };
        let args = &body[paren + 1..close];
        let flat: String = args.split_whitespace().collect::<Vec<_>>().join(" ");
        let principal = PRINCIPAL.split_whitespace().collect::<Vec<_>>().join(" ");
        let Some(cut) = flat.find(&principal) else {
            continue;
        };
        let mut before = flat[..cut].to_string();
        let after = &flat[cut + principal.len()..];
        if field.ends_with("_commands")
            && let Some(trimmed) = before.strip_suffix(", correlation_id")
        {
            before = trimmed.to_string();
        }
        let new_args = if before.is_empty() {
            format!("&{UNIT}{after}")
        } else {
            format!("&{UNIT}, {before}{after}")
        };
        out.push_str(&body[copied..method_start]);
        out.push_str(method);
        out.push_str("_in(");
        out.push_str(&new_args);
        out.push(')');
        copied = close + 1;
        search = copied;
        count += 1;
    }
    out.push_str(&body[copied..]);
    (out, count)
}

/// The index of the `)` closing the `(` at `open`, skipping string literals.
fn matching_paren(text: &str, open: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    let mut in_str = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if b == b'\\' {
                i += 1;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ: &str = "\
pub async fn get_by_id(
    State(state): State<AppState>,
    Extension(api_key_info): Extension<ApiKeyInfo>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, AppError> {
    let correlation_id = extract_correlation_id(&headers);
    let response = state.payroll_pay_run_queries.find_by_id(id, false, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await
        .map_err(|e| AppError::internal(e.to_string()))?
        .ok_or_else(|| AppError::not_found(\"PayRun not found\"))?;
    Ok(Json(serde_json::json!({ \"data\": response })))
}
";

    #[test]
    fn a_read_runs_on_one_unit_and_releases_it() {
        let out = thread_unit(READ);
        assert!(out.contains("let unit = unit_db.begin(crate::uow::Session::new(api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone(), correlation_id))"), "{out}");
        assert!(
            out.contains(".find_by_id_in(&unit, id, false).await"),
            "{out}"
        );
        assert!(!out.contains("find_by_id(id, false, api_key_info"), "{out}");
        assert!(
            out.contains("let unit_result: Result<Json<serde_json::Value>, AppError> = async {"),
            "{out}"
        );
        assert!(
            out.contains("    unit.release();\n    Ok(value)\n}\n"),
            "{out}"
        );
        assert!(!out.contains("unit.commit()"), "{out}");
    }

    #[test]
    fn a_write_drops_the_command_correlation_and_commits_once() {
        let src = "\
pub async fn update(
    State(state): State<AppState>,
    Extension(api_key_info): Extension<ApiKeyInfo>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let correlation_id = extract_correlation_id(&headers);
    state.payroll_pay_run_commands.update(id, body, domain_types::SourceContext::api(), correlation_id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await?;
    let response = state.payroll_pay_run_queries
        .find_by_id(id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone())
        .await?;
    Ok(Json(response))
}
";
        let out = thread_unit(src);
        assert!(
            out.contains(".update_in(&unit, id, body, domain_types::SourceContext::api()).await?"),
            "{out}"
        );
        assert!(
            out.contains("\n            .find_by_id_in(&unit, id)\n"),
            "{out}"
        );
        assert_eq!(out.matches("unit.commit()").count(), 1, "{out}");
        assert_eq!(out.matches("unit_db.begin(").count(), 1, "{out}");
    }

    #[test]
    fn bulk_create_and_unanchored_fns_keep_their_own_transactions() {
        let src = "\
pub async fn create(
    State(state): State<AppState>,
    Extension(api_key_info): Extension<ApiKeyInfo>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let correlation_id = extract_correlation_id(&headers);
    let result = state.common_task_commands.bulk_create(items, src, correlation_id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await;
    Ok(Json(result))
}

async fn helper(state: &AppState, api_key_info: &ApiKeyInfo) -> Result<(), String> {
    state.common_task_queries.find_by_id(id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await;
    Ok(())
}
";
        assert_eq!(thread_unit(src), src);
    }

    /// Issue #1104: a composite step's `_exec_in` runs on its caller's unit —
    /// its calls move onto `unit`, and it opens and commits nothing.
    #[test]
    fn a_step_callable_runs_on_its_callers_unit_without_committing() {
        let src = "\
pub async fn service_op_enrol_exec_in(
    unit: &crate::uow::Tx<'_>,
    state: AppState,
    api_key_info: ApiKeyInfo,
    headers: HeaderMap,
    body: Option<Json<serde_json::Value>>,
) -> Result<PersonResponse, AppError> {
    let correlation_id = extract_correlation_id(&headers);
    let id = state.hiring_person_commands.create(item, domain_types::SourceContext::api(), correlation_id, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone()).await?;
    Ok(response)
}
";
        let out = thread_unit(src);
        assert!(
            out.contains(".create_in(&unit, item, domain_types::SourceContext::api()).await?"),
            "{out}"
        );
        assert!(!out.contains("unit_db"), "{out}");
        assert!(
            !out.contains("unit.commit()") && !out.contains("unit.release()"),
            "{out}"
        );
        assert!(out.ends_with("    Ok(response)\n}\n"), "{out}");
    }

    /// Issue #1104: a composite calls only its steps' `_exec_in` callables —
    /// it still opens one unit and commits it once.
    #[test]
    fn a_composite_opens_one_unit_and_commits_its_steps() {
        let src = "\
pub async fn service_op_hire_exec(
    state: AppState,
    api_key_info: ApiKeyInfo,
    headers: HeaderMap,
    body: Option<Json<serde_json::Value>>,
) -> Result<axum::response::Response, AppError> {
    let correlation_id = extract_correlation_id(&headers);
    let step_enrol = service_op_enrol_exec_in(&unit, state.clone(), api_key_info.clone(), headers.clone(), None).await?;
    Ok(Json(step_enrol).into_response())
}
";
        let out = thread_unit(src);
        assert_eq!(out.matches("unit_db.begin(").count(), 1, "{out}");
        assert_eq!(out.matches("unit.commit()").count(), 1, "{out}");
    }

    #[test]
    fn a_function_without_a_handler_anchor_is_untouched() {
        let src = READ.replace(
            "    let correlation_id = extract_correlation_id(&headers);\n",
            "",
        );
        assert_eq!(thread_unit(&src), src);
    }
}
