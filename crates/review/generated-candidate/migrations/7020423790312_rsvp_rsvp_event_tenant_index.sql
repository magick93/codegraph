-- The org-isolation policies filter every read by tenant (issue #1166).
CREATE INDEX IF NOT EXISTS "idx_rsvp_event_tenant" ON "rsvp"."rsvp_event" ("platform_organization_id");
