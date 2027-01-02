-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_code_tenant" ON "common"."code" ("platform_organization_id");
