-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_distribution_base_tenant" ON "common"."distribution_base" ("platform_organization_id");
