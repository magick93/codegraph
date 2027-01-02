-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_candidate_application_process_history_tenant" ON "recruiting"."candidate_application_process_history" ("platform_organization_id");
