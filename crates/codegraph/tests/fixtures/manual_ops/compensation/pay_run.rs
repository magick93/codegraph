//! The worker wasm gate's committed hand-written body (issue #1115). On the
//! request's unit of work (the same transaction and RLS session as the
//! route's own load) it reads the pay run again, reads a many-row
//! checked-SQL read model, and evaluates a decision service in process
//! with what it read. A missing row is a typed 4xx.

use crate::api::compensation::pay_run_handler::ManualOpContext;
use crate::domain::compensation::decisions::services::{NoteForNameInput, note_for_name};
use crate::domain::compensation::pay_run::dto_response::PayRunResponse;
use crate::error::AppError;

/// `PayRunService.calculate`.
pub async fn calculate(
    context: &ManualOpContext<'_, '_>,
    record: PayRunResponse,
    body: Option<serde_json::Value>,
) -> Result<PayRunResponse, AppError> {
    let _ = (context.api_key_info, context.headers, context.correlation_id, body);
    let queries = &context.state.compensation_pay_run_queries;
    let reloaded = queries
        .find_by_id_in(context.unit, record.id)
        .await
        .map_err(|e| AppError::from_domain_error(e.http_status(), e.to_string(), "Failed to reload"))?
        .ok_or_else(|| AppError::not_found("PayRun not found"))?;
    // Item 2: every label sharing the run's prefix, many rows.
    let labels = queries
        .labels_for_in(context.unit, format!("{}%", reloaded.name))
        .await
        .map_err(|e| AppError::from_domain_error(e.http_status(), e.to_string(), "Failed to read labels"))?;
    // Item 3: the decision, evaluated in process; nothing is persisted.
    let decided = note_for_name(&NoteForNameInput {
        name: reloaded.name.clone(),
        line_count: i64::try_from(labels.len()).unwrap_or(i64::MAX),
    })
    .map_err(|e| AppError::validation(e.to_string(), Vec::new()))?;
    let _ = decided.notes;
    Ok(reloaded)
}
