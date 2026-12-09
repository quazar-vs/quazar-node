-- Governance mechanisms to satisfy the Constitution:
-- ст. 27.3 Founder veto (until 2036); ст. 13.2/13.3 node consensus ≥51%;
-- ст. 24 mobilization; ст. 15.2 activity tracking; ст. 6.3 adopted laws on-chain.

CREATE TABLE IF NOT EXISTS founder_vetoes (
    id TEXT PRIMARY KEY,
    target_type TEXT NOT NULL,
    target_id TEXT NOT NULL,
    reason TEXT NOT NULL DEFAULT '',
    vetoed_by TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_founder_vetoes_target
    ON founder_vetoes (target_type, target_id);

CREATE TABLE IF NOT EXISTS registry_confirmations (
    change_id TEXT NOT NULL,
    node_id TEXT NOT NULL,
    confirmed_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (change_id, node_id)
);

CREATE TABLE IF NOT EXISTS republic_state (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE citizens
  ADD COLUMN IF NOT EXISTS last_activity_at TIMESTAMPTZ;