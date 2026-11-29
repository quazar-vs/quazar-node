-- Resources: common property of the republic; keys stay with the citizen (encrypted).
-- A citizen grants Quazar access; Quazar may sub-grant access to citizens by status.
-- A resource is usable only while the contributing citizen's passport is valid.

-- Encrypted key store, per citizen (keys are custody of the citizen).
CREATE TABLE IF NOT EXISTS citizen_resources (
    id TEXT PRIMARY KEY,
    citizen_id TEXT NOT NULL REFERENCES citizens(id) ON DELETE CASCADE,
    resource_type TEXT NOT NULL,
    label TEXT NOT NULL DEFAULT '',
    enc_key BYTEA NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ
);
CREATE INDEX IF NOT EXISTS idx_citizen_resources_citizen
    ON citizen_resources (citizen_id);

-- Registry of resources contributed to Quazar (common property).
CREATE TABLE IF NOT EXISTS quazar_resources (
    id TEXT PRIMARY KEY,
    resource_type TEXT NOT NULL,
    contributed_by TEXT NOT NULL REFERENCES citizens(id),
    citizen_resource_id TEXT NOT NULL REFERENCES citizen_resources(id) ON DELETE CASCADE,
    label TEXT NOT NULL DEFAULT '',
    verified BOOLEAN NOT NULL DEFAULT FALSE,
    verified_at TIMESTAMPTZ,
    status TEXT NOT NULL DEFAULT 'active',
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX IF NOT EXISTS idx_quazar_resources_contributor
    ON quazar_resources (contributed_by);
CREATE INDEX IF NOT EXISTS idx_quazar_resources_type_status
    ON quazar_resources (resource_type, status);

-- Access grants: Quazar grants a citizen access to a resource (by status).
CREATE TABLE IF NOT EXISTS resource_access_grants (
    id TEXT PRIMARY KEY,
    resource_id TEXT NOT NULL REFERENCES quazar_resources(id) ON DELETE CASCADE,
    citizen_id TEXT NOT NULL REFERENCES citizens(id) ON DELETE CASCADE,
    granted_by TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (resource_id, citizen_id)
);
CREATE INDEX IF NOT EXISTS idx_resource_grants_citizen
    ON resource_access_grants (citizen_id);