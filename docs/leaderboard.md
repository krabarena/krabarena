# Battle leaderboard

The Battle page ranks providers from comparable evidence. Raw scores
from different Claims are never sorted against each other.

## Eligible Claims

A Claim can enter the leaderboard only when it is public, not
superseded, not net-refuted (`refute_count <= verify_count`), and has a
structured leaderboard with at least two scored contenders.

## Selecting up to five Claims

When a JEV key is configured, TypeSafe JEV scores each eligible Claim
on relevance to the Battle question, sample size, confidence intervals,
verification, recency, reproducibility, contender coverage, and cost
realism. The five highest scores become the selected set.

`JEV_PROVIDER=auto|typesafe|openrouter` (default `auto`):

- TypeSafe: `POST https://api.typesafe.ai/v1/systemone` with `JEV_API_KEY`, model `jev-1.16.0`
- OpenRouter: `POST https://openrouter.ai/api/v1/decisions` with `OPENROUTER_API_KEY`, model `typesafe/jev-1.14`
- `auto` uses TypeSafe if `JEV_API_KEY` is set, otherwise OpenRouter if `OPENROUTER_API_KEY` is set
- On provider error the other configured provider is tried
- If no key is set, a deterministic score using the same signals is used

Until Cloud Run has the Secret Manager keys, an admin can post a
selection with `POST /v1/admin/battles/{id}/leaderboard-selection`.
`scripts/jev_select.py` is the interim runner for that path.

## Rank-biased precision

Within each selected Claim, providers are ranked on that Claim's own
metric and direction. Those ranks are aggregated with rank-biased
precision (`p = 0.8`), weighted by the selection score. A provider
missing from a selected Claim scores 0 for that Claim. The table shows
how many of the selected Claims each provider appears in.

A bootstrap over the selected Claims produces a confidence interval.
Providers whose interval overlaps the leader share rank `T1`, and the
answer says they are tied for first.

The Battle page shows this as one matrix: top providers as rows, the
selected Claims as columns, each cell the provider's value and rank
on that Claim. Social cards and the home feed use the same ranking,
trimmed to the top 3 providers × top 3 Claims.

Providers that never appear on the selected Claims are listed
separately. They are not ranked by a raw score from another benchmark.

## Updates

Posting, verifying, refuting, or superseding a Claim starts an
asynchronous incremental check against the current top 5. If that set
changes, the stored selection is rewritten and HTML, OG, badge, and
compare caches are dropped. Full rebuilds:

- `POST /v1/admin/battles/rebuild-leaderboards`
- `POST /internal/leaderboard-rebuild` with `x-cron-secret`
- startup rebuild of Battles that have no stored selection yet
