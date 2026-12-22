//! The service-ops compile gate's committed hand-written body (issue
//! #1115): it patches the pay run through the command plane, adds N lines
//! with one all-or-nothing bulk create, and runs two generated operations
//! (a `save` delegation and a child's) through their `_in` callables. All of
//! it is on the request's unit of work, so it commits with the route's
//! transaction (or rolls back with it).

use crate::api::payroll::pay_run_handler::{ManualOpContext, service_op_archive_in};
use crate::api::payroll::pay_run_line_handler::service_op_reprice_in;
use crate::domain::payroll::pay_run::dto_response::PayRunResponse;
use crate::domain::payroll::pay_run::dto_update::UpdatePayRunRequest;
use crate::domain::payroll::pay_run_line::dto_create::CreatePayRunLineRequest;
use crate::error::AppError;

fn domain_error(e: crate::domain::payroll::errors::PayrollError, what: &str) -> AppError {
    AppError::from_domain_error(e.http_status(), e.to_string(), what)
}

/// `PayRunService.approve`: a hand-written calculation.
pub async fn approve(
    context: &ManualOpContext<'_, '_>,
    record: PayRunResponse,
    body: Option<serde_json::Value>,
) -> Result<PayRunResponse, AppError> {
    let bonus = body
        .as_ref()
        .and_then(|value| value.get("bonus"))
        .and_then(serde_json::Value::as_i64)
        .unwrap_or(0);
    if bonus < 0 {
        return Err(AppError::validation("`bonus` must not be negative", Vec::new()));
    }
    let patch: UpdatePayRunRequest =
        serde_json::from_value(serde_json::json!({ "total": i64::from(record.total) + bonus }))
            .map_err(|e| AppError::validation(e.to_string(), Vec::new()))?;
    context
        .state
        .payroll_pay_run_commands
        .update_in(context.unit, record.id, patch, domain_types::SourceContext::api())
        .await
        .map_err(|e| domain_error(e, "Failed to save the pay run"))?;
    let items = (1..=3)
        .map(|n| serde_json::from_value(serde_json::json!({ "line_id": format!("L{n}") })))
        .collect::<Result<Vec<CreatePayRunLineRequest>, _>>()
        .map_err(|e| AppError::validation(e.to_string(), Vec::new()))?;
    let lines = context
        .state
        .payroll_pay_run_line_commands
        .create_all_in(context.unit, items, record.id, domain_types::SourceContext::api())
        .await
        .map_err(|e| domain_error(e, "Failed to add the lines"))?;
    for line in &lines {
        service_op_reprice_in(
            context.unit,
            context.state,
            context.api_key_info,
            context.headers,
            record.id,
            line.id,
            Some(serde_json::json!({ "notes": "priced" })),
        )
        .await?;
    }
    service_op_archive_in(
        context.unit,
        context.state,
        context.api_key_info,
        context.headers,
        record.id,
        Some(serde_json::json!({ "note": format!("{} lines", lines.len()) })),
    )
    .await
}
