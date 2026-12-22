//! The statement-count gate's hand-written bodies (issue #1115): one
//! calculation, run inside its request (`prepare`) and in the background
//! (`calculate`). It creates N sibling records with one all-or-nothing bulk
//! create, runs a generated operation on one of them, then writes the run's
//! contained lists, its total and its next state with one generated
//! operation. Everything is on the caller's unit of work.
//!
//! The request body's `mode` makes it misbehave after its first write.

use crate::api::time::run_handler::{ManualOpContext, service_op_finish_in};
use crate::api::time::tax_handler::service_op_settle_in;
use crate::domain::time::errors::TimeError;
use crate::domain::time::run::dto_response::RunResponse;
use crate::domain::time::tax::dto_create::CreateTaxRequest;
use crate::error::AppError;

fn domain_error(e: TimeError, what: &str) -> AppError {
    AppError::from_domain_error(e.http_status(), e.to_string(), what)
}

async fn run(
    context: &ManualOpContext<'_, '_>,
    record: RunResponse,
    body: Option<serde_json::Value>,
) -> Result<RunResponse, AppError> {
    let input = body.unwrap_or_default();
    let count = input["count"].as_i64().unwrap_or(2);
    let mode = input["mode"].as_str().unwrap_or_default();

    let mut items = (0..count)
        .map(|n| {
            serde_json::from_value(serde_json::json!({
                "run_id": record.id, "label": format!("tax-{n}"), "amount": 1,
            }))
        })
        .collect::<Result<Vec<CreateTaxRequest>, _>>()
        .map_err(|e| AppError::validation(e.to_string(), Vec::new()))?;
    if mode == "bad-item" {
        // The last item names a run that does not exist.
        items.push(
            serde_json::from_value(serde_json::json!({
                "run_id": uuid::Uuid::from_u128(1), "label": "orphan", "amount": 1,
            }))
            .map_err(|e| AppError::validation(e.to_string(), Vec::new()))?,
        );
    }
    let taxes = context
        .state
        .time_tax_commands
        .create_all_in(context.unit, items, domain_types::SourceContext::api())
        .await
        .map_err(|e| domain_error(e, "Failed to create the taxes"))?;
    match mode {
        "refuse" => return Err(AppError::validation("the run has no hours", Vec::new())),
        "crash" => return Err(AppError::internal("secret detail")),
        "slow" => sleep().await,
        _ => {}
    }
    if let Some(first) = taxes.first() {
        service_op_settle_in(
            context.unit,
            context.state,
            context.api_key_info,
            context.headers,
            first.id,
            Some(serde_json::json!({ "label": "settled" })),
        )
        .await?;
    }
    let slips: Vec<serde_json::Value> = (0..count)
        .map(|n| {
            serde_json::json!({
                "employee": format!("e{n}"), "net": 10,
                "lines": [{ "code": "pay", "amount": 11 }, { "code": "tax", "amount": -1 }],
            })
        })
        .collect();
    service_op_finish_in(
        context.unit,
        context.state,
        context.api_key_info,
        context.headers,
        record.id,
        Some(serde_json::json!({ "total": taxes.len(), "slips": slips })),
    )
    .await
}

#[cfg(not(target_arch = "wasm32"))]
async fn sleep() {
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
}

#[cfg(target_arch = "wasm32")]
async fn sleep() {}

/// `RunService.prepare`: in the request.
pub async fn prepare(
    context: &ManualOpContext<'_, '_>,
    record: RunResponse,
    body: Option<serde_json::Value>,
) -> Result<RunResponse, AppError> {
    run(context, record, body).await
}

/// `RunService.calculate`: in the background, under the caller's session.
pub async fn calculate(
    context: &ManualOpContext<'_, '_>,
    record: RunResponse,
    body: Option<serde_json::Value>,
) -> Result<RunResponse, AppError> {
    run(context, record, body).await
}
