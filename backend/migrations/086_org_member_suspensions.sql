CREATE TABLE IF NOT EXISTS org_member_suspensions (
    org_id TEXT NOT NULL REFERENCES organizations(id) ON DELETE CASCADE,
    user_id TEXT NOT NULL,
    role TEXT NOT NULL,
    display_name TEXT NOT NULL,
    identifier TEXT NOT NULL,
    suspended_by TEXT NOT NULL,
    suspended_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    clerk_detached BOOLEAN NOT NULL DEFAULT false,
    PRIMARY KEY (user_id, org_id)
);

ALTER TABLE org_member_suspensions ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON TABLE org_member_suspensions FROM PUBLIC;

ALTER TABLE pending_notifications ADD COLUMN IF NOT EXISTS recipient_user_id TEXT;
