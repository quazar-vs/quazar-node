-- Citizen communication channels: Aiya replies via the channel the citizen uses.
CREATE TABLE IF NOT EXISTS citizen_channels (
    citizen_id TEXT PRIMARY KEY REFERENCES citizens(id) ON DELETE CASCADE,
    last_channel TEXT NOT NULL DEFAULT 'chat',
    contact TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);