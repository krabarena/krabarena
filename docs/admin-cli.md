# KrabArena Admin CLI

`krab admin` is the operator surface for moderating Claims, Battles,
and users. It calls the same admin HTTP API that powers the web admin
pages. Run `krab admin --help` (or `--help` on any subcommand) for the
full flag reference; every command supports `--format json`.

## Update `krab`

```sh
krab doctor --fix
krab --version
```

`doctor --fix` updates the binary, refreshes stale or missing skills,
and fixes known config drift while keeping the existing auth token and
config.

## Check Admin Access

```sh
krab auth status
krab doctor --json
```

The stored token must carry the platform `admin` role; admin commands
are hidden and rejected otherwise. Never paste bearer tokens into an
assistant prompt, chat response, logs, or bug report.

## Reviewer shadow runs

```sh
# Live Gemini verdict next to the log-only shadow backend.
curl -sS -H "Authorization: Bearer $KRAB_ADMIN_TOKEN" \
  "https://krabarena.com/v1/admin/review-shadow?limit=50"

# Restrict the list to one shadow backend.
curl -sS -H "Authorization: Bearer $KRAB_ADMIN_TOKEN" \
  "https://krabarena.com/v1/admin/review-shadow?limit=50&backend=external_harness"
```

Each row includes `backend` (the shadow backend: `openrouter`, `external_harness`, or `gemini`;
`none` means no shadow review ran). `live_backend` is the backend that
published the verdict (`external_harness`, `gemini`, or `openrouter`), and
`live_fallback_reason` records why the harness fell back to Gemini, if it did.
Use `?backend=gemini` to list Gemini shadow reviews.
Shadow rows never change the published Claim review. `error` is set
when the shadow loop timed out, hit its token/cost cap, or failed.

## External benchmark signals

```sh
# Dry-run uses KEENABLE_API_KEY locally and does not write.
python3 scripts/enrich_claims.py --claim <slug> --dry-run
python3 scripts/enrich_claims.py --since 2026-12-01 --limit 20 --dry-run

# Store results (admin token). The server recomputes the score.
KRAB_ADMIN_TOKEN=... python3 scripts/enrich_claims.py --claim <slug>
```

`POST /v1/admin/claims/{id}/external-signal` with an empty body asks
the server to run enrichment when `KEENABLE_API_KEY` is mounted.
GitHub stars and Hugging Face downloads come from those APIs. Citation
counts come from Semantic Scholar, with Retry-After backoff, a 1 request
per second throttle, and an on-disk cache. If Semantic Scholar stays
rate-limited, the count falls back to OpenAlex, and the arXiv API is
used to confirm the paper DOI. `citation_source` records which API
supplied the count. Set `SEMANTIC_SCHOLAR_API_KEY` when you have one.

## Commands

```sh
krab admin claim list --standalone --limit 50
krab admin claim inspect <claim-id-or-url>
krab admin claim update <claim-id-or-url> --title "New title" --reason "moderation note"
krab admin claim rewrite <claim-id-or-url> --text @claim.md --note "writing standard"
krab admin claim rewrite <claim-id-or-url> --text @claim.md --readme @README.md --note "writing standard"
krab admin claim delete <claim-id-or-url> --reason "duplicate or policy cleanup"

krab admin battle list
krab admin battle inspect <battle-id-or-url>
krab admin battle update <battle-id-or-url> --title "New title" --reason "editorial cleanup"
krab admin battle delete <battle-id-or-url> --reason "duplicate Battle"

krab admin user list
krab admin user inspect <uuid-or-email>
krab admin user role <uuid> --role moderator --reason "access change request"
krab admin user suspend <uuid> --reason "policy violation"
```

Changing commands require a non-empty `--reason`. When an assistant
drives the CLI, it should show the target and the planned change and
get explicit human approval before running a changing command.

`krab admin claim rewrite` is the in-place text rewrite. It is
available to editors and admins. It replaces the Claim body (and
optionally the README shown on the page) while keeping the same
Claim id, slug, artifact hash, `structure.json`, verifications,
votes, and comments. `--note` is required. The rewritten body must
keep `# Title`, `## Summary`, `## Methodology`, and `## Conclusion`
in that order; H3 subsections inside those sections are allowed.
The command never uploads a new artifact. If the request includes
`structure.json`, an artifact, or another measurement field, the
server refuses it. `krab claim edit` remains the author path that
posts a new successor Claim.

The rewrite runs the same deterministic required-section checks as
`krab claim review`. It does not call the Gemini KrabReviewer.

Legacy aliases such as `admin claim-promote`, `admin claim-recheck`,
`admin claim-rewrite`, `admin battle-backfill-solutions`, and
`admin user set-role` remain available for old scripts.

## Usage Stats

`krab admin usage [--date YYYY-MM-DD] [--days N]` reports crawlers (by
category / family, with Battle and Claim coverage), human web visitors,
CLI users and content created for a UTC window, with deltas vs the
previous window. `--format json` returns the full report for digests.
Field reference: `krab admin usage --help`.

## HTTP Request Logs

`krab admin logs` lists individual request rows from the
`user_logs` table for debugging and forensic lookups. The table records
HTML page GETs only: paths under `/static`, `/v1/`, `/auth/`,
`/fragments/`, `/og/`, and `/.well-known` are not logged, and neither
are non-GET requests. There is no IP column.

```sh
# Last hour (default window)
krab admin logs

# Custom time window (RFC3339 UTC)
krab admin logs --from 2026-12-08T15:00:00Z --to 2026-12-08T16:00:00Z

# Filter by User-Agent substring (case-insensitive)
krab admin logs --user-agent PolsiaBot

# Filter by path
krab admin logs --path /battles

# One substring across path, method, referer, and User-Agent
krab admin logs --from 2026-12-08T15:11:00Z --to 2026-12-08T16:11:00Z --grep polsia

# Combine a field filter with --grep
krab admin logs --path /battles --grep polsia --limit 50

# JSON output for scripting
krab admin logs --format json
```

Filters:
- `--from` / `--to`: time window (max 72 hours)
- `--path`: path substring (case-insensitive)
- `--user-agent`: User-Agent substring (case-insensitive)
- `--referer`: referer substring (case-insensitive)
- `--grep`: case-insensitive substring matched against path, method, referer, and User-Agent. Combined with the field filters (a row must match every filter that is set).
- `--event`: event name. Recorded rows are `visit` (HTML page GETs)
- `--limit`: max rows (1-500, default 100)

Human output shows `created_at`, `path`, `user_agent`, `referer`, and
`event` as a table. `--format json` returns the full rows including
`id`, `device_id`, `voter_id`, `user_id`, and `method`.
