-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_currency_code_list_tenant" ON "common"."currency_code_list" ("platform_organization_id");
