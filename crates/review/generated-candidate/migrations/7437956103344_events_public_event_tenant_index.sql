-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_public_event_tenant" ON "events"."public_event" ("platform_organization_id");
