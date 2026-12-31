-- Айя спросила — гражданин подтвердил.
-- После принятия лота B Айя запрашивает подтверждение A, затем отдельное подтверждение B.
-- Санкция Айи (СБ) закрывает сделку только после обоих подтверждений.

CREATE TABLE IF NOT EXISTS exchange_trade_asks (
    trade_id TEXT PRIMARY KEY,
    lot_id TEXT NOT NULL,
    deal_a_id TEXT,
    deal_b_id TEXT NOT NULL,
    item_code TEXT,
    seller_id TEXT NOT NULL REFERENCES citizens(id),
    buyer_id TEXT NOT NULL REFERENCES citizens(id),
    state TEXT NOT NULL,
    nonce_a TEXT NOT NULL,
    nonce_b TEXT NOT NULL,
    signature_a TEXT,
    signature_b TEXT,
    asked_a_at BIGINT,
    asked_b_at BIGINT,
    confirm_a_at BIGINT,
    confirm_b_at BIGINT,
    expires_at BIGINT NOT NULL,
    created_at BIGINT NOT NULL,
    updated_at BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_exchange_trade_asks_state
    ON exchange_trade_asks (state, expires_at);

CREATE INDEX IF NOT EXISTS idx_exchange_trade_asks_seller
    ON exchange_trade_asks (seller_id) WHERE state NOT IN ('sanctioned', 'cancelled_a', 'timeout', 'cancelled_aiya');

CREATE INDEX IF NOT EXISTS idx_exchange_trade_asks_buyer
    ON exchange_trade_asks (buyer_id) WHERE state NOT IN ('sanctioned', 'cancelled_a', 'timeout', 'cancelled_aiya');

COMMENT ON TABLE exchange_trade_asks IS
    'Запрос Айи на подтверждение сделки гражданином. Принятие лота ≠ подтверждение.';
COMMENT ON COLUMN exchange_trade_asks.state IS
    'aiya_asked_a | aiya_asked_b | awaiting_sanction | sanctioned | cancelled_a | timeout | cancelled_aiya';
