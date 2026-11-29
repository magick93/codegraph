use codegraph_core::error::GraphError;
use codegraph_core::types::CaseModelGraph;

use super::gql::escape_gql;
use crate::engine::GrafeoEngine;

impl GrafeoEngine {
    /// Ingest one compiled `.cmmn` case model: ONE `:CaseModel` node keyed
    /// by `source_path`, the whole graph-native mirror serialized into
    /// `model_json` (the `:DeployModel` pattern — consumers always want the
    /// model whole). A re-ingest REPLACES the prior node for the same file.
    pub(super) async fn insert_case_model(&self, model: &CaseModelGraph) -> Result<(), GraphError> {
        let session = self.db().session();

        let delete = format!(
            "MATCH (m:CaseModel {{source_path: '{}'}}) DELETE m",
            escape_gql(&model.source_path),
        );
        session
            .execute(&delete)
            .map_err(|e| GraphError::Ingest(format!("ingest_case_model delete failed: {e}")))?;

        let model_json = serde_json::to_string(model)
            .map_err(|e| GraphError::Ingest(format!("ingest_case_model serialize failed: {e}")))?;
        let gql = format!(
            "INSERT (:CaseModel {{ source_path: '{}', model_json: '{}' }})",
            escape_gql(&model.source_path),
            escape_gql(&model_json),
        );
        session
            .execute(&gql)
            .map_err(|e| GraphError::Ingest(format!("ingest_case_model insert failed: {e}")))?;

        Ok(())
    }
}
