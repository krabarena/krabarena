-- Migration 091: partial enrichment rows, secondary benchmarks, and
-- Keenable run accounting.
--
-- Additive columns on claim_external_signals. Existing rows stay
-- unchanged (NULL / previous status). The status check is widened to
-- allow `partial` so a row with a missing API count can be retried.
-- Readers use an explicit column list. NEVER edit this file after it
-- has run.

ALTER TABLE claim_external_signals
    ADD COLUMN IF NOT EXISTS benchmark_kind TEXT,
    ADD COLUMN IF NOT EXISTS secondary_benchmarks JSONB,
    ADD COLUMN IF NOT EXISTS stop_reason TEXT,
    ADD COLUMN IF NOT EXISTS cost_field TEXT,
    ADD COLUMN IF NOT EXISTS cost_dollars DOUBLE PRECISION;

ALTER TABLE claim_external_signals
    DROP CONSTRAINT IF EXISTS claim_external_signals_status_check;

ALTER TABLE claim_external_signals
    ADD CONSTRAINT claim_external_signals_status_check
    CHECK (status IN (
        'pending', 'running', 'complete', 'partial', 'unknown', 'failed', 'skipped'
    ));
