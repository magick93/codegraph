-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_pay_run_tenant" ON "compensation"."pay_run" ("platform_organization_id");
