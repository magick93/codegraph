-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_candidate_position_schedule_type_codes_tenant" ON "recruiting"."candidate_position_schedule_type_codes" ("platform_organization_id");
