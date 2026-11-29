-- Unify all function-runners under the single Aiya entity: extend the function kinds.
-- The separate processes (lawyer/crypto/watcher/svyaznoy) are functions of Aiya, not agents.
ALTER TABLE algonism_agents
    DROP CONSTRAINT IF EXISTS algonism_agents_agent_kind_check;
ALTER TABLE algonism_agents
    ADD CONSTRAINT algonism_agents_agent_kind_check
    CHECK (agent_kind IN ('secretary', 'sb', 'exchange', 'lawyer', 'crypto', 'watcher', 'svyaznoy'));