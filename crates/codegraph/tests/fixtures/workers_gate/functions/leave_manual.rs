//! Hand-written functions of the leave domain (issue #1131), copied over the
//! generated stub by the manifest's `seed-manual-function` hook.
use axum::http::StatusCode;
use tokio_postgres::types::Type;

use super::{FunctionContext, ManualImpls};
use crate::db_client::TypedClient;

pub struct DefaultManualImpls;

#[async_trait::async_trait]
impl ManualImpls for DefaultManualImpls {
    async fn count_leave_requests(
        &self,
        ctx: &FunctionContext,
        title: String,
    ) -> Result<f64, String> {
        if title.is_empty() {
            return Err(ctx.refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "TITLE_REQUIRED",
                "title must not be empty",
            ));
        }
        // Stands for any unexpected error: its text belongs in the log only.
        if title == "fail" {
            return Err("internal detail: gate-secret".to_string());
        }
        let mut client = ctx.client().await?;
        let tx = client.transaction().await.map_err(|e| e.to_string())?;
        ctx.scope(&tx).await?;
        let row = tx
            .query_typed_one(
                "SELECT count(*)::float8 FROM leave.leave_request WHERE title = $1",
                &[(&title, Type::TEXT)],
            )
            .await
            .map_err(|e| e.to_string())?;
        tx.commit().await.map_err(|e| e.to_string())?;
        Ok(row.get(0))
    }
}
