-- Email application intake: recognized applications queued for the citizenship flow.
CREATE TABLE IF NOT EXISTS email_applications (
    id TEXT PRIMARY KEY,
    from_email TEXT NOT NULL,
    name TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    subject TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'new',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_email_applications_status
    ON email_applications (status);