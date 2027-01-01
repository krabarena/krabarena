-- Migration 087: in-place Claim text rewrite history.
--
-- Editors/admins can replace a published Claim's markdown body (and
-- optionally a README display override) without creating a successor
-- Claim. Measurement data stays on the original row: artifact hash,
-- artifact URL, claim_structure, winners, slug, and engagement
-- counters are not written by the rewrite path.
--
-- New table only: no ALTER on `claims`, so the cached-plan trap for
-- existing `SELECT * FROM claims` readers does not apply. The table
-- is read with explicit column lists. NEVER edit after it has run.

CREATE TABLE IF NOT EXISTS claim_text_revisions (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    claim_id UUID NOT NULL REFERENCES claims(id) ON DELETE CASCADE,
    editor_id UUID NOT NULL REFERENCES users(id),
    previous_claim TEXT NOT NULL,
    new_claim TEXT NOT NULL,
    previous_readme TEXT,
    new_readme TEXT,
    note TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS idx_claim_text_revisions_claim_created
    ON claim_text_revisions (claim_id, created_at DESC);
