-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_person_base_tenant" ON "common"."person_base" ("platform_organization_id");
