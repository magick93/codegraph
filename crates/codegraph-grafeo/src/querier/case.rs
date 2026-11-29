use codegraph_core::error::GraphError;
use codegraph_core::types::CaseModelGraph;

use super::query::query_gql;
use crate::conversions::RowReader;
use crate::engine::GrafeoEngine;

impl GrafeoEngine {
    pub(super) async fn query_case_models(&self) -> Result<Vec<CaseModelGraph>, GraphError> {
        // ONE node per model, whole: `model_json` is the exact
        // `CaseModelGraph` that was ingested, so read-back is a deserialize
        // plus the source_path sort (no reassembly).
        let result = query_gql(
            self,
            "MATCH (m:CaseModel) \
             RETURN m.source_path AS source_path, m.model_json AS model_json",
        )?;
        let reader = RowReader::from_columns(&result.columns);
        let mut models: Vec<CaseModelGraph> = Vec::new();
        for row in &result.rows {
            let source_path = reader.get_string(row, "source_path")?;
            let model_json = reader.get_string(row, "model_json")?;
            let model: CaseModelGraph = serde_json::from_str(&model_json).map_err(|e| {
                GraphError::Query(format!(
                    "case model '{source_path}' has unreadable model_json: {e}"
                ))
            })?;
            models.push(model);
        }
        models.sort_by(|a, b| a.source_path.cmp(&b.source_path));
        Ok(models)
    }
}

#[cfg(test)]
mod round_trip_tests {
    //! Issue #873: pins the storage contract — one `:CaseModel` node per
    //! file read back WHOLE, models sorted by `source_path` regardless of
    //! ingest order, and a re-ingest of the same source path REPLACING the
    //! prior model (upsert, not duplicate).

    use super::*;
    use codegraph_core::traits::{GraphIngestor, GraphQuerier};

    fn model(source_path: &str, case: &str) -> CaseModelGraph {
        serde_json::from_str(
            format!(
                r#"{{
                    "source_path": "{source_path}",
                    "design_imports": [
                        {{"source": "support.ddd", "alias": "support"}}
                    ],
                    "cases": [{{
                        "name": "{case}",
                        "description": "a desk case",
                        "definition_json": "{{}}",
                        "definition_hash": "0123456789abcdef",
                        "roles": [{{"name": "triage", "actor": "Agent"}}],
                        "case_file": [
                            {{"name": "ticket", "type_name": "Ticket", "lower": 1, "upper": 1}}
                        ],
                        "plan_items": [{{
                            "name": "ReviewTicket",
                            "kind": "task",
                            "performer": "triage",
                            "children": [],
                            "required": false
                        }}],
                        "ordinal": 0
                    }}]
                }}"#
            )
            .as_str(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn models_come_back_whole_and_sorted_by_source_path() {
        let engine = GrafeoEngine::in_memory().unwrap();

        engine
            .ingest_case_model(&model("model/zoo.cmmn", "Zoo"))
            .await
            .unwrap();
        engine
            .ingest_case_model(&model("model/alpha.cmmn", "Alpha"))
            .await
            .unwrap();

        let loaded = engine.get_case_models().await.unwrap();
        assert_eq!(
            loaded
                .iter()
                .map(|m| m.source_path.as_str())
                .collect::<Vec<_>>(),
            vec!["model/alpha.cmmn", "model/zoo.cmmn"],
            "models sorted lexicographically by source_path"
        );
        assert_eq!(loaded[0], model("model/alpha.cmmn", "Alpha"));
        assert_eq!(loaded[1], model("model/zoo.cmmn", "Zoo"));
    }

    #[tokio::test]
    async fn reingesting_a_source_path_replaces_the_prior_model() {
        let engine = GrafeoEngine::in_memory().unwrap();
        engine
            .ingest_case_model(&model("model/svc.cmmn", "Svc"))
            .await
            .unwrap();
        engine
            .ingest_case_model(&model("model/svc.cmmn", "Renamed"))
            .await
            .unwrap();

        let loaded = engine.get_case_models().await.unwrap();
        assert_eq!(loaded.len(), 1, "upsert by source_path, no duplicate");
        assert_eq!(loaded[0].cases[0].name, "Renamed");
    }
}
