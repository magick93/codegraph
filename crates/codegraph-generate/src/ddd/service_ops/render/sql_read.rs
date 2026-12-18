//! The checked-SQL read service-op arm (issue #977): a service op that
//! delegates to a DD10 `sql "<path>"` repository operation.
//!
//! Each finder parameter decodes from the JSON request body by its authored
//! name (a missing or mistyped value is a 422 naming the parameter), the
//! query plane runs the finder inside the request's RLS session, and the
//! returned DTO(s) answer in `data`. A single-row finder answers 404 when
//! the query returns no row.

use super::super::types::{EvaluatePlan, ServiceOpRoute, SqlReadPlan};
use super::domain_error;

/// The `evaluate` arm (issue #980): evaluate the invoked decision services
/// over the loaded record with the body laid over it — the update arm's own
/// decision splice — then build the returned DTO from the outputs and the
/// record. Nothing is written.
pub(super) fn evaluate_block(op: &ServiceOpRoute, plan: &EvaluatePlan) -> String {
    let facts = &op.render_facts;
    let mut block = String::from(concat!(
        "    // Decision evaluation (issue #980): the invoked `.dmn` services are\n",
        "    // evaluated over the loaded record with the body laid over it, and the\n",
        "    // returned DTO is built from their outputs and the record. Nothing is\n",
        "    // written.\n",
        "    let mut value = body.map(|axum::Json(v)| v).unwrap_or_else(|| serde_json::json!({}));\n",
    ));
    block.push_str(&crate::ddd::decisions::render_decision_block(
        &facts.domain,
        &facts.entity_table,
        &op.decision_calls,
        op.render_facts.pipelined_reads,
        op.gather.is_some(),
    ));
    block.push_str(&format!(
        concat!(
            "    // A member bound to a decision output reads the evaluated value; every\n",
            "    // other member reads the stored record (never the request body).\n",
            "    let record = serde_json::to_value(&response).unwrap_or_default();\n",
            "    let mut view = serde_json::Map::new();\n",
            "    for (key, from_decision) in [{keys}] {{\n",
            "        let item = if from_decision {{ value.get(key) }} else {{ record.get(key) }};\n",
            "        if let Some(item) = item {{\n",
            "            view.insert(key.to_string(), item.clone());\n",
            "        }}\n",
            "    }}\n",
            "    let result: {types}::dto::{module}::{dto} = serde_json::from_value(serde_json::Value::Object(view)).map_err(|e| AppError {{\n",
            "        status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,\n",
            "        code: \"DECISION_RESULT_FAILED\",\n",
            "        message: format!(\"the decision outputs do not fill `{dto}`: {{e}}\"),\n",
            "        details: None,\n",
            "        correlation_id: Some(correlation_id),\n",
            "    }})?;\n",
            "    Ok(axum::Json(serde_json::json!({{\n",
            "        \"data\": result,\n",
            "        \"meta\": {{ \"correlation_id\": correlation_id.to_string() }}\n",
            "    }})).into_response())",
        ),
        types = facts.domain_types_crate,
        module = plan.module,
        dto = plan.dto,
        keys = plan
            .wire_keys
            .iter()
            .map(|k| {
                let from_decision = op
                    .decision_calls
                    .iter()
                    .flat_map(|call| &call.outputs)
                    .any(|(_, _, wire)| wire == k);
                format!("({k:?}, {from_decision})")
            })
            .collect::<Vec<_>>()
            .join(", "),
    ));
    block
}

/// The `sql_read` arm. No record load precedes it (the route is
/// collection-level).
pub(super) fn sql_read_block(op: &ServiceOpRoute, plan: &SqlReadPlan) -> String {
    let facts = &op.render_facts;
    let mut block = format!(
        concat!(
            "    // Checked SQL read model (issue #977): `{repository}.{operation}`, a DD10\n",
            "    // checked-SQL repository operation, served on the HTTP QUERY method.\n",
            "    // Parameters bind by name from the JSON body; the query runs inside the\n",
            "    // request's RLS session.\n",
            "    let args = body.map(|axum::Json(value)| value).unwrap_or_else(|| serde_json::json!({{}}));\n",
        ),
        repository = plan.repository,
        operation = plan.operation,
    );
    for param in &plan.params {
        block.push_str(&format!(
            concat!(
                "    let {local}: {ty} = serde_json::from_value(args.get({wire:?}).cloned().unwrap_or_default())\n",
                "        .map_err(|e| AppError::validation(\n",
                "            \"Invalid query parameter\",\n",
                "            vec![crate::error::FieldError {{ field: {wire:?}.to_string(), message: e.to_string() }}],\n",
                "        ).with_correlation_id(correlation_id))?;\n",
            ),
            local = param.local,
            ty = param.rust_type,
            wire = param.wire,
        ));
    }
    let args = plan
        .params
        .iter()
        .map(|param| format!("{}, ", param.local))
        .collect::<String>();
    block.push_str(&format!(
        concat!(
            "    let rows = state.{domain}_{table}_queries\n",
            "        .{finder}({args}api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone())\n",
            "        .await\n",
            "        .map_err(|e: {domain_error}| {{\n",
            "            AppError::from_domain_error(e.http_status(), e.to_string(), \"Failed to run {repository}.{operation}\")\n",
            "                .with_correlation_id(correlation_id)\n",
            "        }})?;\n",
        ),
        domain = facts.domain,
        table = facts.entity_table,
        finder = plan.finder,
        args = args,
        domain_error = domain_error(facts),
        repository = plan.repository,
        operation = plan.operation,
    ));
    if !plan.returns_many {
        block.push_str(&format!(
            "    let rows = rows.ok_or_else(|| AppError::not_found(\"{repository}.{operation} returned no row\").with_correlation_id(correlation_id))?;\n",
            repository = plan.repository,
            operation = plan.operation,
        ));
    }
    block.push_str(concat!(
        "    Ok(axum::Json(serde_json::json!({\n",
        "        \"data\": rows,\n",
        "        \"meta\": { \"correlation_id\": correlation_id.to_string() }\n",
        "    })).into_response())",
    ));
    block
}

#[cfg(test)]
mod tests {
    use crate::ddd::service_ops::render::{render_execution_block, test_support};
    use crate::ddd::service_ops::types::{ExecutionKind, SqlReadParam, SqlReadPlan};

    fn plan(returns_many: bool) -> SqlReadPlan {
        SqlReadPlan {
            repository: "EmploymentRepository".to_string(),
            operation: "historyFor".to_string(),
            finder: "history_for".to_string(),
            params: vec![
                SqlReadParam {
                    wire: "workerId".to_string(),
                    local: "worker_id".to_string(),
                    rust_type: "String".to_string(),
                },
                SqlReadParam {
                    wire: "periodStart".to_string(),
                    local: "period_start".to_string(),
                    rust_type: "chrono::NaiveDate".to_string(),
                },
            ],
            returns_many,
            module: "employment".to_string(),
            dto: "EmploymentHistory".to_string(),
        }
    }

    fn block(returns_many: bool) -> String {
        render_execution_block(&test_support::route(
            "EmploymentService",
            "historyFor",
            test_support::matrix_facts(),
            ExecutionKind::SqlRead {
                plan: plan(returns_many),
            },
            false,
        ))
    }

    #[test]
    fn binds_each_parameter_by_name_and_calls_the_query_plane() {
        let block = block(true);
        assert!(
            block.contains(
                "let worker_id: String = serde_json::from_value(args.get(\"workerId\").cloned().unwrap_or_default())"
            ),
            "{block}"
        );
        assert!(
            block.contains("let period_start: chrono::NaiveDate ="),
            "{block}"
        );
        assert!(
            block.contains(
                ".history_for(worker_id, period_start, api_key_info.api_key_id, api_key_info.organization_id, api_key_info.user_id, api_key_info.role.clone())"
            ),
            "{block}"
        );
        assert!(block.contains("field: \"workerId\".to_string()"), "{block}");
        assert!(!block.contains("not_found"), "{block}");
        assert!(block.ends_with("})).into_response())"), "{block}");
    }

    #[test]
    fn a_single_row_read_answers_404_without_a_row() {
        assert!(block(false).contains("let rows = rows.ok_or_else(|| AppError::not_found("));
    }
}
