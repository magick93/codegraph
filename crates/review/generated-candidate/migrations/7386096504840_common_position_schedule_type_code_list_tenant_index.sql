-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_position_schedule_type_code_list_tenant" ON "common"."position_schedule_type_code_list" ("platform_organization_id");
