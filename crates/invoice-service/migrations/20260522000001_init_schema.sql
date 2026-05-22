-- initial schema for the invoice and payment service.
--
-- all money columns are bigint cents. no floats anywhere.
-- all ids are uuid (v7 produced at the application layer for time ordering).
-- all timestamps are timestamptz, always utc.

CREATE EXTENSION IF NOT EXISTS citext;

-- ---------------------------------------------------------------------------
-- tenant root
-- ---------------------------------------------------------------------------
CREATE TABLE businesses (
    id          UUID        PRIMARY KEY,
    name        TEXT        NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- ---------------------------------------------------------------------------
-- api keys
--   prefix is the public, indexed lookup column.
--   secret_hash is sha256(secret) (32 bytes). plaintext secret is never stored.
-- ---------------------------------------------------------------------------
CREATE TABLE api_keys (
    id            UUID        PRIMARY KEY,
    business_id   UUID        NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    prefix        TEXT        NOT NULL,
    secret_hash   BYTEA       NOT NULL,
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_used_at  TIMESTAMPTZ,
    revoked_at    TIMESTAMPTZ,
    CONSTRAINT api_keys_secret_hash_len_chk CHECK (octet_length(secret_hash) = 32)
);

-- partial unique on prefix for active keys keeps revoked keys out of the lookup index.
CREATE UNIQUE INDEX api_keys_prefix_active_uq
    ON api_keys (prefix)
    WHERE revoked_at IS NULL;

CREATE INDEX api_keys_business_idx
    ON api_keys (business_id);

-- ---------------------------------------------------------------------------
-- customers
-- ---------------------------------------------------------------------------
CREATE TABLE customers (
    id           UUID        PRIMARY KEY,
    business_id  UUID        NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    name         TEXT        NOT NULL,
    email        CITEXT      NOT NULL,
    created_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at   TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX customers_business_created_idx
    ON customers (business_id, created_at DESC);

-- ---------------------------------------------------------------------------
-- invoices
--   status is denormalised here (rather than derived from payment_attempts)
--   so list queries do not pay a join cost. allowed values constrained in db.
-- ---------------------------------------------------------------------------
CREATE TABLE invoices (
    id             UUID        PRIMARY KEY,
    business_id    UUID        NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    customer_id    UUID        NOT NULL REFERENCES customers(id)  ON DELETE RESTRICT,
    status         TEXT        NOT NULL,
    currency       TEXT        NOT NULL DEFAULT 'USD',
    total_cents    BIGINT      NOT NULL,
    due_date       DATE,
    created_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    finalized_at   TIMESTAMPTZ,
    CONSTRAINT invoices_status_chk
        CHECK (status IN ('open', 'paid', 'void', 'uncollectible')),
    CONSTRAINT invoices_currency_chk
        CHECK (currency = 'USD'),
    CONSTRAINT invoices_total_cents_chk
        CHECK (total_cents >= 0)
);

CREATE INDEX invoices_business_status_idx
    ON invoices (business_id, status, created_at DESC);

CREATE INDEX invoices_business_customer_idx
    ON invoices (business_id, customer_id);

-- ---------------------------------------------------------------------------
-- line items (immutable post invoice creation in this version)
-- ---------------------------------------------------------------------------
CREATE TABLE line_items (
    id                  UUID   PRIMARY KEY,
    invoice_id          UUID   NOT NULL REFERENCES invoices(id) ON DELETE CASCADE,
    position            INT    NOT NULL,
    description         TEXT   NOT NULL,
    quantity            INT    NOT NULL,
    unit_amount_cents   BIGINT NOT NULL,
    CONSTRAINT line_items_quantity_chk         CHECK (quantity > 0),
    CONSTRAINT line_items_unit_amount_chk      CHECK (unit_amount_cents >= 0),
    CONSTRAINT line_items_position_chk         CHECK (position >= 0)
);

CREATE INDEX line_items_invoice_position_idx
    ON line_items (invoice_id, position);

-- ---------------------------------------------------------------------------
-- payment attempts
--   idempotency_key is denormalised onto the row so the reconciler can ship
--   the same key back to the psp on retry without joining idempotency_keys.
-- ---------------------------------------------------------------------------
CREATE TABLE payment_attempts (
    id                UUID        PRIMARY KEY,
    invoice_id        UUID        NOT NULL REFERENCES invoices(id) ON DELETE CASCADE,
    idempotency_key   TEXT        NOT NULL,
    amount_cents      BIGINT      NOT NULL,
    status            TEXT        NOT NULL,
    psp_ref           TEXT,
    error_code        TEXT,
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT payment_attempts_status_chk
        CHECK (status IN ('pending', 'succeeded', 'failed')),
    CONSTRAINT payment_attempts_amount_chk
        CHECK (amount_cents >= 0)
);

CREATE INDEX payment_attempts_invoice_status_idx
    ON payment_attempts (invoice_id, status);

-- partial index used by the reconciler to find stuck pending attempts.
CREATE INDEX payment_attempts_pending_idx
    ON payment_attempts (created_at)
    WHERE status = 'pending';

-- ---------------------------------------------------------------------------
-- idempotency keys
--   composite pk (business_id, key) gives per tenant scope and lines up for
--   future partitioning.
-- ---------------------------------------------------------------------------
CREATE TABLE idempotency_keys (
    business_id      UUID        NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    key              TEXT        NOT NULL,
    request_hash     BYTEA       NOT NULL,
    request_method   TEXT        NOT NULL,
    request_path     TEXT        NOT NULL,
    status           TEXT        NOT NULL,
    response_status  SMALLINT,
    response_body    JSONB,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now(),
    completed_at     TIMESTAMPTZ,
    PRIMARY KEY (business_id, key),
    CONSTRAINT idempotency_keys_status_chk
        CHECK (status IN ('in_progress', 'completed')),
    CONSTRAINT idempotency_keys_hash_len_chk
        CHECK (octet_length(request_hash) = 32)
);

-- partial index used to ttl stale in progress rows.
CREATE INDEX idempotency_keys_in_progress_idx
    ON idempotency_keys (created_at)
    WHERE status = 'in_progress';

-- ---------------------------------------------------------------------------
-- webhook endpoints
--   signing_secret is 32 random bytes generated server side at endpoint
--   creation. returned to the caller exactly once.
-- ---------------------------------------------------------------------------
CREATE TABLE webhook_endpoints (
    id              UUID        PRIMARY KEY,
    business_id     UUID        NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    url             TEXT        NOT NULL,
    signing_secret  BYTEA       NOT NULL,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT now(),
    disabled_at     TIMESTAMPTZ,
    CONSTRAINT webhook_endpoints_secret_len_chk
        CHECK (octet_length(signing_secret) = 32)
);

CREATE INDEX webhook_endpoints_business_active_idx
    ON webhook_endpoints (business_id)
    WHERE disabled_at IS NULL;

-- ---------------------------------------------------------------------------
-- webhook events (immutable outbox)
-- ---------------------------------------------------------------------------
CREATE TABLE webhook_events (
    id           UUID        PRIMARY KEY,
    business_id  UUID        NOT NULL REFERENCES businesses(id) ON DELETE CASCADE,
    event_type   TEXT        NOT NULL,
    payload      JSONB       NOT NULL,
    occurred_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT webhook_events_type_chk
        CHECK (event_type IN ('invoice.created', 'invoice.paid', 'invoice.payment_failed'))
);

CREATE INDEX webhook_events_business_occurred_idx
    ON webhook_events (business_id, occurred_at DESC);

-- ---------------------------------------------------------------------------
-- webhook deliveries (one row per event x endpoint, dispatched by worker)
-- ---------------------------------------------------------------------------
CREATE TABLE webhook_deliveries (
    id                UUID        PRIMARY KEY,
    event_id          UUID        NOT NULL REFERENCES webhook_events(id)    ON DELETE CASCADE,
    endpoint_id       UUID        NOT NULL REFERENCES webhook_endpoints(id) ON DELETE CASCADE,
    status            TEXT        NOT NULL DEFAULT 'pending',
    attempts          INT         NOT NULL DEFAULT 0,
    next_attempt_at   TIMESTAMPTZ NOT NULL DEFAULT now(),
    last_status_code  INT,
    last_error        TEXT,
    response_body     TEXT,
    delivered_at      TIMESTAMPTZ,
    CONSTRAINT webhook_deliveries_status_chk
        CHECK (status IN ('pending', 'succeeded', 'failed', 'exhausted'))
);

-- partial index = the worker queue. `for update skip locked` runs on this set.
CREATE INDEX webhook_deliveries_queue_idx
    ON webhook_deliveries (next_attempt_at)
    WHERE status = 'pending';

CREATE INDEX webhook_deliveries_event_idx
    ON webhook_deliveries (event_id);
