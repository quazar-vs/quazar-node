-- Link a processed email application to the created citizen.
ALTER TABLE email_applications
  ADD COLUMN IF NOT EXISTS citizen_id TEXT;