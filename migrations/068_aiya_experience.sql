-- Aiya experience memory (действие → исход), projected from on-chain ExperienceRecorded.
-- Canon: память = блокчейн; learning is recorded on-chain, DB is a projection for fast recall.
CREATE TABLE IF NOT EXISTS aiya_experience (
    id TEXT PRIMARY KEY,
    action TEXT NOT NULL,
    resource_type TEXT,
    resource_id TEXT,
    input TEXT,
    outcome TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_aiya_experience_action
    ON aiya_experience (action);