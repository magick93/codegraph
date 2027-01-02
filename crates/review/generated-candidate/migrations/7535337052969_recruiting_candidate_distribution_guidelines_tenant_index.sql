-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_candidate_distribution_guidelines_tenant" ON "recruiting"."candidate_distribution_guidelines" ("platform_organization_id");
