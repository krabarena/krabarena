-- Migration 088: stored Battle leaderboard Claim selections.
--
-- The public Battle leaderboard is no longer "newest Claim's raw
-- metric". A deterministic prefilter keeps eligible Claims, TypeSafe
-- JEV (or a deterministic fallback) picks up to five of them, and
-- providers are ranked by rank-biased precision across those Claims.
--
-- New tables only: no ALTER on `claims` or `battles`, so the
-- cached-plan trap for existing `SELECT *` readers does not apply.
-- Both tables are read with explicit column lists. Additive and
-- idempotent. NEVER edit after it has run.
--
-- `battle_leaderboard_selections` holds the current top-5 (or fewer)
-- Claim IDs for one Battle, the JEV/fallback scores, a constructed
-- rationale (JEV returns typed scores, not prose), the provider and
-- model that produced the selection, and the timestamp shown on the
-- Battle page.
--
-- `jev_call_budget` is a per-UTC-day counter so a runaway rebuild
-- cannot exceed `JEV_DAILY_CALL_LIMIT` (default 500). Token and cost
-- totals are logged from the Decisions API `usage` object; the API
-- key itself is never stored here.

CREATE TABLE IF NOT EXISTS battle_leaderboard_selections (
    battle_id UUID PRIMARY KEY REFERENCES battles(id) ON DELETE CASCADE,
    claim_ids UUID[] NOT NULL DEFAULT '{}',
    claim_scores JSONB NOT NULL DEFAULT '{}'::jsonb,
    candidate_scores JSONB NOT NULL DEFAULT '{}'::jsonb,
    method TEXT NOT NULL,
    provider TEXT,
    model TEXT,
    rationale TEXT NOT NULL DEFAULT '',
    jev_answers JSONB,
    rbp_p DOUBLE PRECISION NOT NULL DEFAULT 0.8,
    selected_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    notes_json JSONB,
    notes_md TEXT,
    notes_meta_sig JSONB
);

-- Vertical importance tiers, seeded from config/verticals/<slug>.json.
-- Read with an explicit column list. The weekly refresh updates
-- tiers_json and updated_at only.
CREATE TABLE IF NOT EXISTS battle_vertical_tiers (
    battle_id UUID PRIMARY KEY REFERENCES battles(id) ON DELETE CASCADE,
    version TEXT NOT NULL DEFAULT '',
    tiers_json JSONB NOT NULL DEFAULT '{}'::jsonb,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE IF NOT EXISTS jev_call_budget (
    day DATE PRIMARY KEY,
    calls INTEGER NOT NULL DEFAULT 0,
    input_tokens BIGINT NOT NULL DEFAULT 0,
    cost_usd DOUBLE PRECISION NOT NULL DEFAULT 0
);
