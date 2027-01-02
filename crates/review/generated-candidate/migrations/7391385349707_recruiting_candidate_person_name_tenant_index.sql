-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_candidate_person_name_tenant" ON "recruiting"."candidate_person_name" ("platform_organization_id");
