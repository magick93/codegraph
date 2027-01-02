-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_identifier_tenant" ON "common"."identifier" ("platform_organization_id");
