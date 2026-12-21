//! The worker wasm gate's committed hand-written body (issue #1115): it
//! reads the pay run again through the request's unit of work (the same
//! transaction and RLS session as the route's own load) and refuses a
//! missing row with a typed 4xx.

use crate::api::compensation::pay_run_handler::ManualOpContext;
use crate::domain::compensation::pay_run::dto_response::PayRunResponse;
use crate::error::AppError;

/// `PayRunService.calculate`.
pub async fn calculate(
    context: &ManualOpContext<'_, '_>,
    record: PayRunResponse,
    body: Option<serde_json::Value>,
) -> Result<PayRunResponse, AppError> {
    let _ = (context.api_key_info, context.headers, context.correlation_id, body);
    let reloaded = context
        .state
        .compensation_pay_run_queries
        .find_by_id_in(context.unit, record.id)
        .await
        .map_err(|e| AppError::from_domain_error(e.http_status(), e.to_string(), "Failed to reload"))?;
    reloaded.ok_or_else(|| AppError::not_found("PayRun not found"))
}
