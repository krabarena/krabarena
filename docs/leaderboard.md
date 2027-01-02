# Battle leaderboard

The Battle page ranks providers from comparable evidence. Raw scores
from different Claims are never sorted against each other.

## Eligible Claims

A Claim can enter the leaderboard only when it is public, not
superseded, not net-refuted (`refute_count <= verify_count`), and has a
structured leaderboard with at least two scored contenders.

## Selecting up to five Claims

Refuted, net-refuted, and superseded Claims are excluded. Selection and
aggregation weights are declared before ranking:

- Verification status: independently verified 1.00, verified with unknown verifier 0.70, self-verified 0.55, unverified 0.25. A confirming verifier that used a different model adds 0.10.
- Successful reproductions: multiply by `1 + 0.20 × ln(1 + reproductions)`.
- Sample size, CI width, and bundle completeness each scale the weight.
- `external_signal_score` is used only when present.

Unverified Claims get the low weight and are not selected when at least five verified Claims remain.

The core contenders are the six providers that appear on the most
eligible Claims. A selected Claim should measure at least 70% of those
core contenders. Claims that miss a core contender are left out when
enough covering Claims exist.

Selection also asks whether the Claim measures the core thing the
Battle asks. On a search or access Battle that means search relevance
and answer quality first. Freshness is part of web search quality and
stays eligible when coverage passes. Latency and surprisal bits rank
lower unless the Battle asks for them. The five Claims stay diverse:
at most two from the same metric family or dataset. If too few verified
Claims exist in other relevant categories, the cap rises only as far as
needed to fill the board, and the selection note says so.

When a JEV key is configured, TypeSafe JEV scores each eligible Claim
on that question, plus sample size, confidence intervals, verification,
recency, reproducibility, and cost realism. The same coverage and
diversity rules then keep the final five. If a Claim carries an
external signal score, GitHub stars, or arXiv citations, selection uses
them. If those fields are absent, they are ignored.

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
precision (`p = 0.8`) with present-only Bayesian shrinkage (`m = 3`).
A provider missing from a selected Claim is not scored as 0. Claim
weights include freshness `0.25 + 0.75 × 0.5^(age_days/60)`, where age
is days since the latest of the Claim update and its latest confirmed
verification. Providers measured on only one selected Claim are listed
as insufficient coverage and are not ranked. Generic baselines are
shown as reference lines. The table shows how many of the selected
Claims each provider appears in.

Inside each Claim, each provider contributes one row: the best variant
on that Claim, using the same variant grouping as the top-10 rows. A
second variant cannot take its own rank or push other providers down.
Providers then use competition ranking (`1, 2, 2, 4`) on that Claim's
own metric and direction. The cell tooltip names the variant that was
kept. Two providers tie only when
their score difference is within the Claim's reported confidence
interval or standard error. A Wilson interval filled in for display
does not count as a reported interval. When no interval is reported,
they tie only when the difference is within `max(0.5 point, 1%
relative)`. A metric stored as a 0–1 rate uses 0.5 percentage point.
Ties are not chained: A tying B and B tying C does not make A tie C.
Providers share overall first place only when their RBP is within 10%
of the leader, and the answer says they are tied for first.

The Battle page shows a top-3 podium, then a heatmap matrix: top
providers as rows, the selected Claims as columns, each cell colored
by that provider's rank on that Claim. A phone shows the same ranks
as a compact row and a 5-square strip; expanding the row reveals the
values. Social cards and the home feed use the same ranking, trimmed
to the top 3 providers × top 3 Claims.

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
