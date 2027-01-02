-- Migration 093: record which shadow backend produced each run.
--
-- Additive only. `ADD COLUMN IF NOT EXISTS` with a constant default is
-- metadata-only on Postgres 11+. No `SELECT *` reader exists for
-- `review_shadow_runs`: persist, attach, and the admin list all name
-- columns explicitly (see migration 092). NEVER edit this file after
-- it has run.

ALTER TABLE review_shadow_runs
    ADD COLUMN IF NOT EXISTS backend TEXT NOT NULL DEFAULT 'openrouter';

CREATE INDEX IF NOT EXISTS idx_review_shadow_runs_backend_created
    ON review_shadow_runs (backend, created_at DESC);

-- Backend that produced the published verdict, and why the harness fell back.
ALTER TABLE review_shadow_runs
    ADD COLUMN IF NOT EXISTS live_backend TEXT,
    ADD COLUMN IF NOT EXISTS live_fallback_reason TEXT;
