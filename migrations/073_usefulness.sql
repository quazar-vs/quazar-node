-- Usefulness evidence for citizenship (ст. 18-19): citizenship follows demonstrated
-- usefulness (promotion of Quazar — YouTube comment / like), which Aiya must see.
ALTER TABLE citizenship_applications
  ADD COLUMN IF NOT EXISTS usefulness_type TEXT;
ALTER TABLE citizenship_applications
  ADD COLUMN IF NOT EXISTS usefulness_ref TEXT;
ALTER TABLE citizenship_applications
  ADD COLUMN IF NOT EXISTS usefulness_verified_at TIMESTAMPTZ;