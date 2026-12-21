//! The compile gate's committed body for a nested child entity (issue
//! #1115): the route loaded the line through the parent-scoped read.

use crate::api::payroll::pay_run_line_handler::ManualOpContext;
use crate::domain::payroll::pay_run_line::dto_response::PayRunLineResponse;
use crate::error::AppError;

/// `PayRunLineService.adjust`.
pub async fn adjust(
    _context: &ManualOpContext<'_, '_>,
    record: PayRunLineResponse,
    _body: Option<serde_json::Value>,
) -> Result<PayRunLineResponse, AppError> {
    Ok(record)
}
