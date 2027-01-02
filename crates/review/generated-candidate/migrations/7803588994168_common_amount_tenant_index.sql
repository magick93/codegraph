-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_amount_tenant" ON "common"."amount" ("platform_organization_id");
