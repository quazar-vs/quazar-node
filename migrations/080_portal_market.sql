-- Portal market: republic needs visible to candidates (ст. 18–19).
-- Aya posts a need (e.g. comment under a video); a candidate takes it,
-- comments, Aiya grants citizenship and credits КВАЗИ.

CREATE TABLE IF NOT EXISTS market_tasks (
    id TEXT PRIMARY KEY,
    svod_code TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    video_id TEXT,
    video_url TEXT,
    reward_kvazi BIGINT NOT NULL DEFAULT 0 CHECK (reward_kvazi >= 0),
    qty_remaining BIGINT NOT NULL DEFAULT 1 CHECK (qty_remaining >= 0),
    grants_citizenship BOOLEAN NOT NULL DEFAULT TRUE,
    status TEXT NOT NULL DEFAULT 'open',
    created_by TEXT NOT NULL DEFAULT 'aiya',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ
);

CREATE INDEX IF NOT EXISTS market_tasks_open_idx
    ON market_tasks (status, created_at DESC)
    WHERE status = 'open';

CREATE TABLE IF NOT EXISTS market_claims (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL REFERENCES market_tasks(id) ON DELETE CASCADE,
    citizen_id TEXT NOT NULL REFERENCES citizens(id) ON DELETE CASCADE,
    candidate_id TEXT,
    email TEXT,
    token TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open',
    comment_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    completed_at TIMESTAMPTZ
);

CREATE UNIQUE INDEX IF NOT EXISTS market_claims_token_uidx
    ON market_claims (token);

CREATE UNIQUE INDEX IF NOT EXISTS market_claims_open_task_citizen_uidx
    ON market_claims (task_id, citizen_id)
    WHERE status = 'open';

CREATE INDEX IF NOT EXISTS market_claims_citizen_idx
    ON market_claims (citizen_id);

INSERT INTO svod_rewards (action, unit, reward)
VALUES ('comment', '1 комментарий', 5)
ON CONFLICT (action) DO NOTHING;
