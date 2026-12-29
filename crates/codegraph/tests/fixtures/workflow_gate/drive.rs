//! The workflow legs of `statement_count_runtime_tests` (issue #1137), driven
//! over HTTP on every leg: a caller's mistake answers 404 or 409 with the
//! shared error body, and a transition that needs approval answers 202. The
//! gate then checks every answer against the document the app serves.
//!
//! `LeaveType` goes Draft -> Submitted (guard: `days > 0`) -> Approved or
//! Rejected, and an approved leave can be reopened (Approved -> Submitted).
//! Submitted -> Approved needs a team lead's approval, then a manager's.

use super::{data_id, http};

const CORRELATION: &str = "00000000-0000-4000-8000-00000000c0de";
const PENDING: &str = "pending_approval:Submitted->Approved";

struct Leave<'a> {
    url: String,
    api_key: &'a str,
}

impl<'a> Leave<'a> {
    async fn create(base: &str, api_key: &'a str, days: i32) -> Result<Self, String> {
        let body = format!(r#"{{"title":"leave","days":{days}}}"#);
        let (status, answer) = http("POST", &format!("{base}/leave"), api_key, Some(&body)).await;
        if status != 201 {
            return Err(format!("create leave answered {status}: {answer}"));
        }
        let url = format!("{base}/leave/{}", data_id(&answer));
        Ok(Self { url, api_key })
    }

    /// Run one workflow action; its answer must be `wanted`, and an error
    /// must carry the shared body with the request's correlation id.
    async fn act(
        &self,
        action: &str,
        target: Option<&str>,
        wanted: u16,
    ) -> Result<serde_json::Value, String> {
        let mut body = serde_json::json!({ "correlation_id": CORRELATION });
        if let Some(target) = target {
            body["target_state"] = target.into();
        }
        if action == "delegate" {
            body["to_actor_id"] = "00000000-0000-4000-8000-0000000000d1".into();
        }
        let url = format!("{}/actions/{action}", self.url);
        let (status, answer) = http("POST", &url, self.api_key, Some(&body.to_string())).await;
        let what = format!("{action} {}", target.unwrap_or_default());
        if status != wanted {
            return Err(format!("{what}: expected {wanted}, got {status}: {answer}"));
        }
        let value = serde_json::from_str(&answer).unwrap_or(serde_json::Value::Null);
        let code = match wanted {
            404 => "NOT_FOUND",
            409 => "CONFLICT",
            _ => return Ok(value),
        };
        if value["error"]["code"] != code || value["meta"]["correlation_id"] != CORRELATION {
            return Err(format!("{what}: not the shared error body: {answer}"));
        }
        Ok(value)
    }

    async fn decisions_answer(&self, wanted: u16) -> Result<(), String> {
        for action in ["approve", "reject", "delegate"] {
            self.act(action, None, wanted).await?;
        }
        Ok(())
    }

    /// Ask for Submitted -> Approved: accepted, and the first step waits.
    async fn ask_for_approval(&self) -> Result<(), String> {
        let accepted = self.act("transition", Some("Approved"), 202).await?;
        if accepted["data"]["current_state"] != PENDING
            || accepted["data"]["approval_state"] != "awaiting_step_1"
        {
            return Err(format!("the 202 must name the first step: {accepted}"));
        }
        Ok(())
    }

    /// Both steps approve: the record moves only after the second.
    async fn approve_twice(&self) -> Result<(), String> {
        self.act("approve", None, 200).await?;
        self.is_in(PENDING).await?;
        self.act("approve", None, 200).await?;
        self.is_in("Approved").await?;
        self.decisions_answer(409).await
    }

    async fn is_in(&self, state: &str) -> Result<(), String> {
        let (status, body) =
            http("GET", &format!("{}/workflow", self.url), self.api_key, None).await;
        let value: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        if status != 200 || value["data"]["current_state"] != state {
            return Err(format!("expected {state}, got {status}: {body}"));
        }
        Ok(())
    }
}

pub async fn drive(base: &str, api_key: &str) -> Result<(), String> {
    // A refused guard, on a record that never entered its workflow.
    let empty = Leave::create(base, api_key, 0).await?;
    empty.act("transition", Some("Submitted"), 409).await?;

    let leave = Leave::create(base, api_key, 3).await?;
    leave.decisions_answer(404).await?;
    leave.act("transition", Some("Approved"), 409).await?;
    leave.act("transition", Some("Submitted"), 200).await?;
    leave.decisions_answer(409).await?;

    leave.ask_for_approval().await?;
    leave.is_in(PENDING).await?;
    leave.act("transition", Some("Approved"), 409).await?;
    leave.act("delegate", None, 200).await?;

    // The manager rejects what the team lead approved. The record may ask
    // again, and the team lead must approve again.
    leave.act("approve", None, 200).await?;
    leave.is_in(PENDING).await?;
    leave.act("reject", None, 200).await?;
    leave.is_in("Submitted").await?;
    leave.decisions_answer(409).await?;
    leave.ask_for_approval().await?;
    leave.approve_twice().await?;

    // A reopened record needs both approvals once more.
    leave.act("transition", Some("Submitted"), 200).await?;
    leave.ask_for_approval().await?;
    leave.approve_twice().await?;

    leave.act("transition", Some("Submitted"), 200).await?;
    leave.act("transition", Some("Rejected"), 200).await?;
    leave.act("transition", Some("Submitted"), 409).await?;
    leave.decisions_answer(409).await?;
    Ok(())
}
