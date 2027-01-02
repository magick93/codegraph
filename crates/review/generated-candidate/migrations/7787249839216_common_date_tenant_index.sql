-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_date_tenant" ON "common"."date" ("platform_organization_id");
