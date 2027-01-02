-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_event_base_tenant" ON "common"."event_base" ("platform_organization_id");
