-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_process_history_tenant" ON "common"."process_history" ("platform_organization_id");
