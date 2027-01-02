-- Migration 092: log-only KrabReviewer shadow runs.
--
-- Additive only. New table; no ALTER on `claims`, `claim_reviews`,
-- or any other existing table, so the PgBouncer cached-plan trap
-- for `SELECT *` readers does not apply. Readers use an explicit
-- column list. NEVER edit this file after it has run.
--
-- `claim_id` is nullable because the live review (and therefore the
-- shadow spawn) happens before the Claim row is inserted. The
-- publish path backfills `claim_id` from `claims.review_id`.

CREATE TABLE IF NOT EXISTS review_shadow_runs (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    review_id UUID NOT NULL REFERENCES claim_reviews(id) ON DELETE CASCADE,
    claim_id UUID REFERENCES claims(id) ON DELETE SET NULL,
    model TEXT NOT NULL,
    verdict TEXT,
    issues JSONB,
    tool_calls INTEGER NOT NULL DEFAULT 0,
    tokens INTEGER,
    cost_usd DOUBLE PRECISION,
    latency_ms INTEGER,
    error TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_review_shadow_runs_created
    ON review_shadow_runs (created_at DESC);

CREATE INDEX IF NOT EXISTS idx_review_shadow_runs_review
    ON review_shadow_runs (review_id);

CREATE INDEX IF NOT EXISTS idx_review_shadow_runs_claim
    ON review_shadow_runs (claim_id)
    WHERE claim_id IS NOT NULL;
