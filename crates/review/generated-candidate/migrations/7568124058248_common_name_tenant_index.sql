-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_name_tenant" ON "common"."name" ("platform_organization_id");
