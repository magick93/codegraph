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
    //! prior model (upsert, not duplicate). The fixture carries every
    //! epic #872 B1 mirror field (owning module, version, requires +
    //! requiresRef, emits, emission, subscriptions, actorRef, the case-file
    //! design, executeRef/invokesRef, entry on-parts incl. the CM2
    //! transition/domain-event arms), so the whole-model JSON round-trip
    //! pins them.

    use super::*;
    use codegraph_core::traits::{GraphIngestor, GraphQuerier};

    fn model(source_path: &str, case: &str) -> CaseModelGraph {
        serde_json::from_str(
            format!(
                r#"{{
                    "source_path": "{source_path}",
                    "cases": [{{
                        "name": "{case}",
                        "module": "desk",
                        "source": "support.cmmn",
                        "design_imports": [
                            {{"source": "support.ddd", "alias": "support"}}
                        ],
                        "description": "a desk case",
                        "version": "1.0.0",
                        "requires": "RaiseRefund",
                        "requires_ref": {{"name": "RaiseRefund", "declared_in": "Agent"}},
                        "emits": [{{"name": "TicketResolved", "contract": "support.evt", "ref_json": "{{\"name\":\"TicketResolved\"}}"}}],
                        "emission_json": "{{\"publication\":\"transactionalOutbox\"}}",
                        "subscriptions": [{{
                            "event": {{"name": "TicketRaised", "ref_json": "{{}}"}},
                            "items": ["ReviewTicket"]
                        }}],
                        "definition_json": "{{}}",
                        "definition_hash": "0123456789abcdef",
                        "roles": [{{
                            "name": "triage",
                            "actor": "Agent",
                            "actor_ref": {{"name": "Agent", "declared_in": "SupportDesk"}}
                        }}],
                        "case_file": [{{
                            "name": "ticket",
                            "type_name": "Ticket",
                            "lower": 1,
                            "upper": 1,
                            "design": {{"module": "desk", "stereotype": "entity", "aggregate_root": true, "by_identity": true}}
                        }}],
                        "plan_items": [{{
                            "name": "ReviewTicket",
                            "kind": "task",
                            "performer": "triage",
                            "requires": "ReadTicket",
                            "entry": [{{
                                "on_parts": [
                                    {{"type": "transition", "value": {{"item": "ticket", "trigger": "resolve", "machine": "state", "from": ["Open"], "to": "Resolved", "sole_entry": true}}}},
                                    {{"type": "domainEvent", "value": {{"item": "ticket", "event": {{"name": "RefundRequested", "ref_json": "{{}}"}}, "operations": ["TicketService.raiseRefund"]}}}}
                                ],
                                "when": "decision == null"
                            }}],
                            "children": [],
                            "required": false
                        }}, {{
                            "name": "AssessRefund",
                            "kind": "service",
                            "execute": "support.TicketService.raiseRefund",
                            "execute_ref": {{"service": "SupportDesk.desk.TicketService", "module": "desk", "operation": "raiseRefund"}},
                            "invokes_ref": {{"service": "AssessRefund", "contract": "support.dmn", "version": "1.0.0"}},
                            "required": true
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
        // The fixture's keys land on real fields (a misspelt key would be
        // silently ignored on both sides of the equality above).
        let case = &loaded[0].cases[0];
        assert_eq!(case.module, "desk");
        assert_eq!(case.version.as_deref(), Some("1.0.0"));
        assert!(case.requires_ref.is_some() && case.emission_json.is_some());
        assert_eq!((case.emits.len(), case.subscriptions.len()), (1, 1));
        assert!(case.roles[0].actor_ref.is_some() && case.case_file[0].design.is_some());
        assert_eq!(case.plan_items[0].entry[0].on_parts.len(), 2);
        assert!(
            case.plan_items[1].execute_ref.is_some() && case.plan_items[1].invokes_ref.is_some()
        );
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
