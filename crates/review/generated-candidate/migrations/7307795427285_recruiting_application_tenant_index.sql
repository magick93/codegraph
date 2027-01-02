-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_application_tenant" ON "recruiting"."application" ("platform_organization_id");
