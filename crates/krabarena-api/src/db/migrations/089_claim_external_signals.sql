-- Migration 089: external popularity / credibility signals for the
-- benchmark a Claim is built on.
--
-- Additive only. New table; no ALTER on `claims` or any other existing
-- table, so the PgBouncer cached-plan trap for `SELECT *` readers does
-- not apply. Existing rows are untouched. Readers use an explicit
-- column list. NEVER edit this file after it has run.
--
-- Open PR #84 (cursor/fix-battle-leaderboard-ranking-ae84) already
-- claims migration 088, so this file is 089.
--
-- `external_signal_score` is NULL when the underlying benchmark is
-- unknown. A known author-built ad-hoc benchmark gets a low but
-- nonzero score. Counts come only from GitHub, Semantic Scholar, and
-- Hugging Face — never from the research model's own numbers.

CREATE TABLE IF NOT EXISTS claim_external_signals (
    claim_id UUID PRIMARY KEY REFERENCES claims(id) ON DELETE CASCADE,
    benchmark_name TEXT,
    benchmark_urls JSONB,
    github_stars INTEGER,
    github_repo TEXT,
    arxiv_id TEXT,
    citation_count INTEGER,
    hf_downloads BIGINT,
    hf_likes INTEGER,
    mentions JSONB,
    external_signal_score DOUBLE PRECISION,
    rationale TEXT,
    provider TEXT,
    model TEXT,
    raw_trajectory JSONB,
    trajectory_pointer TEXT,
    cost_usd DOUBLE PRECISION,
    status TEXT NOT NULL DEFAULT 'pending',
    error TEXT,
    enriched_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    CONSTRAINT claim_external_signals_score_range
        CHECK (
            external_signal_score IS NULL
            OR (external_signal_score >= 0 AND external_signal_score <= 1)
        ),
    CONSTRAINT claim_external_signals_status_check
        CHECK (status IN ('pending', 'running', 'complete', 'unknown', 'failed', 'skipped'))
);

CREATE INDEX IF NOT EXISTS idx_claim_external_signals_score
    ON claim_external_signals (external_signal_score DESC NULLS LAST);

CREATE INDEX IF NOT EXISTS idx_claim_external_signals_status
    ON claim_external_signals (status, updated_at DESC);
