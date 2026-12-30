use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// Shared metadata included in all API JSON responses.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Meta {
    /// Correlation ID for request tracing.
    pub correlation_id: String,
}

/// `meta` of an operation with a hand-written body.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct OperationMeta {
    /// Correlation ID for request tracing.
    pub correlation_id: String,
    /// The operation that ran.
    pub op: String,
}

/// `meta` of a background operation.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct JobMeta {
    /// Correlation ID for request tracing.
    pub correlation_id: String,
    /// The operation the job runs.
    pub op: String,
    /// The job's ID.
    pub job_id: uuid::Uuid,
    /// Where to read the job's status; also sent as `Location`.
    pub status_url: String,
}

/// The answer of an operation that leaves no record to return.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct DoneEnvelope {
    pub data: Done,
}

#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct Done {
    pub ok: bool,
}

/// A value whose type the model does not name.
#[derive(Debug, Clone, Serialize, Deserialize, ToSchema)]
pub struct ValueEnvelope {
    pub data: serde_json::Value,
    pub meta: Meta,
}
