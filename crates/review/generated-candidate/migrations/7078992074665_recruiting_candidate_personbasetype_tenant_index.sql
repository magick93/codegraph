-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_candidate_personbasetype_tenant" ON "recruiting"."candidate_personbasetype" ("platform_organization_id");
