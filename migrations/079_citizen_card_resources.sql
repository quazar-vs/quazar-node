-- Карточка гражданина (QZ-1): внешние доступы как отдельные слоты.
-- Эквивалент 015_citizen_resources.sql из successful707440/quazar-node,
-- но таблица citizen_card_resources: citizen_resources уже занята складом ключей (064).
-- Секреты в блокчейн не пишутся: в реестре только метаданные и имя слота хранилища.

CREATE TABLE IF NOT EXISTS citizen_card_resources (
    id TEXT PRIMARY KEY,
    citizen_id TEXT NOT NULL REFERENCES citizens(id) ON DELETE CASCADE,
    service TEXT NOT NULL,
    kind TEXT NOT NULL,
    external_id TEXT,
    title TEXT,
    handle TEXT,
    vault_slot TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending_verify',
    last_ok_at BIGINT,
    last_error TEXT,
    notified_dead_at BIGINT,
    created_at BIGINT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_citizen_card_resources_slot
    ON citizen_card_resources (citizen_id, service, vault_slot);

CREATE INDEX IF NOT EXISTS idx_citizen_card_resources_citizen
    ON citizen_card_resources (citizen_id);

CREATE INDEX IF NOT EXISTS idx_citizen_card_resources_status
    ON citizen_card_resources (status);
