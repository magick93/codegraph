-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_candidate_distribution_guidelines_distributionbaset_89a221e" ON "recruiting"."candidate_distribution_guidelines_distributionbasetype" ("platform_organization_id");
