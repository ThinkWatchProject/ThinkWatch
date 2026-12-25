-- 2026-12-25: durable retry queue for gateway usage rows while ClickHouse is unavailable.

BEGIN;

CREATE TABLE IF NOT EXISTS gateway_usage_outbox (
    id              TEXT PRIMARY KEY,
    payload         JSONB NOT NULL,
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_gateway_usage_outbox_next_attempt
    ON gateway_usage_outbox(next_attempt_at);

COMMIT;
