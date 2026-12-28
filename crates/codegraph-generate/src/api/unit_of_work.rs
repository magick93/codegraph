//! One transaction per request in the generated HTTP plane (issue #1086).
//!
//! A handler's queries and commands run on the request's unit of work: the
//! templates and the Rust-rendered blocks call the `*_in(&unit, …)` methods
//! (`crate::uow::Tx`, `templates/scaffold/uow.tera`). [`thread_unit`] gives
//! each handler that names `unit` the code that opens and ends it.
//!
//! A handler is a `fn` returning `Result<_, AppError>` whose body binds
//! `let correlation_id = …;`. What follows that binding moves into an
//! `async` block whose result decides the unit: `Ok` commits (a handler that
//! writes) or releases (a read); `Err` and every early return drop the unit,
//! which rolls it back.
//!
//! `bulk_create` keeps its per-item transactions, so it is called without
//! the unit.

/// The parameter a composite step's `_exec_in` callable takes (issue #1104):
/// its caller's unit.
pub const STEP_UNIT_PARAM: &str = "unit: &crate::uow::Tx<'_>";

/// A composite's call into a step's `_exec_in` callable (issue #1104).
const STEP_CALL: &str = "_exec_in(&unit,";

/// Open and end the unit of every handler of a rendered module that names it.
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
    let Some(body) = tail.strip_suffix("}\n").or_else(|| tail.strip_suffix('}')) else {
        return item.to_string();
    };
    // A composite service operation (issue #1104) runs its steps' `_exec_in`
    // callables on the unit it opens here.
    let composite = body.contains(STEP_CALL);
    // A hand-written operation body (issue #1115) runs on the unit too, and
    // may write through it.
    let manual = body.contains(crate::ddd::service_ops::render::MANUAL_CONTEXT);
    let names_unit = body.contains("(&unit") || body.contains("unit.conn()") || manual;
    // A composite step's callable runs on its caller's unit (issue #1104).
    if !names_unit || signature.contains(STEP_UNIT_PARAM) {
        return item.to_string();
    }
    // A handler that writes, or queues work for after the commit (a case
    // domain-event signal), commits; a pure read releases.
    let writes = body.contains("_commands.")
        || body.contains("_commands\n")
        || body.contains("unit.after_commit(")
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
    for line in body.split_inclusive('\n') {
        if line.trim().is_empty() {
            out.push_str(line);
        } else {
            out.push_str("    ");
            out.push_str(line);
        }
    }
    if !body.ends_with('\n') {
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
    let response = state.payroll_pay_run_queries.find_by_id_in(&unit, id, false).await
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
    fn a_write_commits_once() {
        let src = "\
pub async fn update(
    State(state): State<AppState>,
    Extension(api_key_info): Extension<ApiKeyInfo>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, AppError> {
    let correlation_id = extract_correlation_id(&headers);
    state.payroll_pay_run_commands.update_in(&unit, id, body, domain_types::SourceContext::api()).await?;
    let response = state.payroll_pay_run_queries
        .find_by_id_in(&unit, id)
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
    let id = state.hiring_person_commands.create_in(&unit, item, domain_types::SourceContext::api()).await?;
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
