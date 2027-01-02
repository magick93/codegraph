-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_gender_code_list_tenant" ON "common"."gender_code_list" ("platform_organization_id");
