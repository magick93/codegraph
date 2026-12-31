//! `TaskService.gradeEach`: the decision op `grade` on many tasks. The body
//! names them (`{"tasks": [{"id", "body"}]}`); each one's answer lands in the
//! loaded task's memo, in the order asked: its grade, or the code it was
//! refused with.

use crate::api::time::task_handler::{ManualOpContext, service_op_rename_in, service_ops_grade_in};
use crate::domain::time::task::dto_response::TaskResponse;
use crate::error::AppError;

pub async fn grade_each(
    context: &ManualOpContext<'_, '_>,
    record: TaskResponse,
    body: Option<serde_json::Value>,
) -> Result<TaskResponse, AppError> {
    let asked = body.unwrap_or_default();
    let items = asked["tasks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| {
            let id = task["id"].as_str().and_then(|id| id.parse().ok())?;
            Some((id, Some(task["body"].clone()).filter(|b| !b.is_null())))
        })
        .collect();
    let answers = service_ops_grade_in(
        context.unit,
        context.state,
        context.api_key_info,
        context.headers,
        items,
    )
    .await?;
    let memo: Vec<String> = answers
        .into_iter()
        .map(|answer| match answer {
            Ok(task) => task.grade.unwrap_or_default(),
            Err(e) => e.code.to_string(),
        })
        .collect();
    service_op_rename_in(
        context.unit,
        context.state,
        context.api_key_info,
        context.headers,
        record.id,
        Some(serde_json::json!({ "memo": memo.join(",") })),
    )
    .await
}
