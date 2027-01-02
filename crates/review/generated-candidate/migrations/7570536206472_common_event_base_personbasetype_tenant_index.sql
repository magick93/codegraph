-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_event_base_personbasetype_tenant" ON "common"."event_base_personbasetype" ("platform_organization_id");
