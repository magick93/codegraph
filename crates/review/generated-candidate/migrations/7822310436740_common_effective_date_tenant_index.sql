-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_effective_date_tenant" ON "common"."effective_date" ("platform_organization_id");
