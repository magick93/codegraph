-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_string_type_array_tenant" ON "common"."string_type_array" ("platform_organization_id");
