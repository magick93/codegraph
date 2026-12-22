//! The decisions compile gate's committed hand-written body (issue #1115,
//! item 3): it evaluates two decision services in process, the second
//! reading the first's output, and writes both results with one update on
//! the request's unit of work. Nothing is persisted between the two
//! evaluations.

use crate::api::payroll::pay_run_handler::ManualOpContext;
use crate::domain::payroll::decisions::services::{
    MeasureNoteInput, NoteForTotalInput, measure_note, note_for_total,
};
use crate::domain::payroll::pay_run::dto_response::PayRunResponse;
use crate::domain::payroll::pay_run::dto_update::UpdatePayRunRequest;
use crate::error::AppError;

fn domain_error(e: crate::domain::payroll::errors::PayrollError, what: &str) -> AppError {
    AppError::from_domain_error(e.http_status(), e.to_string(), what)
}

fn decision_error(e: crate::domain::payroll::decisions::services::DecisionError) -> AppError {
    AppError::validation(e.to_string(), Vec::new())
}

/// `PayRunService.calculate`: two chained decisions, one write.
pub async fn calculate(
    context: &ManualOpContext<'_, '_>,
    record: PayRunResponse,
    _body: Option<serde_json::Value>,
) -> Result<PayRunResponse, AppError> {
    let decided = note_for_total(&NoteForTotalInput {
        total: i64::from(record.total),
    })
    .map_err(decision_error)?;
    let measured = measure_note(&MeasureNoteInput {
        note: decided.note.clone(),
    })
    .map_err(decision_error)?;
    let patch: UpdatePayRunRequest =
        serde_json::from_value(serde_json::json!({ "note": decided.note, "total": measured.total }))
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
