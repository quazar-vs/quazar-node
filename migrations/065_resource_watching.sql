-- Autonomous resource watching: Aiya monitors available resources (active + valid passport).
ALTER TABLE quazar_resources
  ADD COLUMN IF NOT EXISTS last_watch_at TIMESTAMPTZ;
ALTER TABLE quazar_resources
  ADD COLUMN IF NOT EXISTS watch_status TEXT NOT NULL DEFAULT 'pending';