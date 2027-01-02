-- Migration 090: record which API supplied a Claim's citation count.
--
-- Additive column on the table created by 089. Existing rows stay
-- unchanged (NULL). Readers of claim_external_signals use an explicit
-- column list; this table is not read with SELECT *. NEVER edit this
-- file after it has run.
--
-- Values written by enrichment: semantic_scholar, openalex.

ALTER TABLE claim_external_signals
    ADD COLUMN IF NOT EXISTS citation_source TEXT;
