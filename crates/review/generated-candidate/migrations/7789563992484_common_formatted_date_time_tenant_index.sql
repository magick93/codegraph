-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_formatted_date_time_tenant" ON "common"."formatted_date_time" ("platform_organization_id");
