-- YouTube usefulness for Candidate → Citizen (Конституция ст. 18–19).
-- Aiya binds a YouTube identity, then confirms a useful comment / reply on her channel.

ALTER TABLE citizens
  ADD COLUMN IF NOT EXISTS youtube_channel_id TEXT;
ALTER TABLE citizens
  ADD COLUMN IF NOT EXISTS youtube_handle TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS citizens_youtube_channel_id_uidx
  ON citizens (youtube_channel_id)
  WHERE youtube_channel_id IS NOT NULL AND youtube_channel_id <> '';

CREATE TABLE IF NOT EXISTS youtube_usefulness_events (
    comment_id TEXT PRIMARY KEY,
    author_channel_id TEXT NOT NULL,
    author_name TEXT,
    kind TEXT NOT NULL,
    video_id TEXT,
    text TEXT NOT NULL,
    useful BOOLEAN NOT NULL DEFAULT FALSE,
    reason TEXT,
    reply_to_aiya BOOLEAN NOT NULL DEFAULT FALSE,
    citizen_id TEXT REFERENCES citizens(id) ON DELETE SET NULL,
    published_at TIMESTAMPTZ,
    seen_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS youtube_usefulness_events_citizen_idx
  ON youtube_usefulness_events (citizen_id)
  WHERE citizen_id IS NOT NULL AND useful;
