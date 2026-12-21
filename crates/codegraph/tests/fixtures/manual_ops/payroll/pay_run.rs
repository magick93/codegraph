//! The service-ops compile gate's committed hand-written body (issue
//! #1115): it patches the pay run through the command plane and reads it
//! back, both on the request's unit of work, so the write commits with the
//! route's transaction (or rolls back with it).

use crate::api::payroll::pay_run_handler::ManualOpContext;
use crate::domain::payroll::pay_run::dto_response::PayRunResponse;
use crate::domain::payroll::pay_run::dto_update::UpdatePayRunRequest;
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
    let _ = (context.api_key_info, context.headers, context.correlation_id);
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
    context
        .state
        .payroll_pay_run_queries
        .find_by_id_in(context.unit, record.id, false)
        .await
        .map_err(|e| domain_error(e, "Failed to reload the pay run"))?
        .ok_or_else(|| AppError::not_found("PayRun not found"))
}
