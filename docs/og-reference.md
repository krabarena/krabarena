# Claim OG card reference

Claim social cards (`/og/claim/<slug>.png`) pick a layout from the
Claim's `structure.json`. Battle cards are a separate surface and are
not covered here.

Every card uses the same frame: the crab mark and `KRABARENA`
wordmark, a plain-question title, a one-line takeaway, a metric label
with direction, provider favicons, and a footer with `n`, the date,
the method in small type, and `krabarena.com`.

Every chart axis carries 3–5 round tick labels with units and a
plain title such as `Pages fetched (%)` or `Cost per 1,000 ($)`.
The domain fits the plotted values, with padding, and does not start
at zero when the differences would otherwise disappear. A bar axis
that starts above zero says so. Values that span more than about 10×
use a log scale. One outlier may leave the plot when it would squash
the rest and is not the leader or a best-value point; the card still
names it, with an edge marker and a footer line
`1 provider off-chart: …`.

Counts below are from 913 public Claims on 2027-01-02, classified
with the same rules the renderer uses.

## Selection rules

Checked in this order. Anything that does not match falls back to
the rate card.

| Type | Rule | Claims |
| --- | --- | --- |
| Tied | At least two providers, and every primary score is equal | 11 |
| Quality vs cost | At least three providers have both the primary score and a cost metric, and the primary metric is not itself a cost | 50 |
| Head-to-head | Exactly two providers | 223 |
| Lower is better | `higher_is_better` is false, or the unit/metric is latency, time, size, or tokens | 448 |
| Counts | The unit or metric is a count, pass/fail, or "of N" | 20 |
| Multi-metric | Every provider has at least two secondary metrics besides cost, CI, p50, and p95 | 54 |
| Rate | Default: one higher-is-better score, drawn as bars with CI whiskers | 107 |

If a quality-vs-cost Claim has fewer than three usable points, the
renderer falls back to bars.

## Rate

Purpose: the default single-metric leaderboard. Longer bar means a
higher score. 95% CI whiskers are drawn when the Claim stores an
interval or a Wilson interval can be computed from a rate and `n`.

Example: [`plain-http-and-browserbase-raw-hit-30-30-on-non-html-dev-urls-keenable-leads`](https://krabarena.com/claims/plain-http-and-browserbase-raw-hit-30-30-on-non-html-dev-urls-keenable-leads)

![Rate card](og-reference/rate.png)

## Quality vs cost

Purpose: show the tradeoff when the Claim records both a quality
score and a cost. Markers are provider logos only. Both axes fit the
plotted points. The Pareto frontier is built by sorting on cost
and keeping a point only when its quality is strictly better than
every cheaper point. Those points get a gold ring and a step line,
and the takeaway names the best quality and the cheapest frontier
point. A note that the axis starts above zero uses the lowest drawn
tick and sits next to the axis title. One cost outlier may sit on
the right edge with a small arrow. If fewer than four distinct costs
are present, a cost tier holds three or more providers, the remaining
cost spread is under about 10%, or every quality difference sits
inside the confidence intervals, the card falls back to quality bars
with a cost column.

Scatter example: [`context-dev-firecrawl-keenable-and-parallel-lead-fetch-test-with-90-98-working`](https://krabarena.com/claims/context-dev-firecrawl-keenable-and-parallel-lead-fetch-test-with-90-98-working)

![Quality vs cost scatter](og-reference/quality-cost-spread.png)

Discrete-cost fallback: [`context-dev-you-com-and-firecrawl-lead-a-2-0-s-voice-turn-fetch-test-at-87-93`](https://krabarena.com/claims/context-dev-you-com-and-firecrawl-lead-a-2-0-s-voice-turn-fetch-test-at-87-93)

![Quality vs cost discrete-cost bars](og-reference/quality-cost-voice.png)

Close-cost fallback: [`four-fetch-apis-including-keenable-lead-a-trace-rerun-at-91-93-access-tavily`](https://krabarena.com/claims/four-fetch-apis-including-keenable-lead-a-trace-rerun-at-91-93-access-tavily)

![Quality vs cost fallback bars](og-reference/quality-cost.png)

## Lower is better

Purpose: latency, memory, bytes, and other metrics where a smaller
number wins. The label says `faster is better` or `lower is better`.
Bar length follows the value, so a shorter bar is the faster result,
and the best row is highlighted. The axis carries round ticks with
units. When a p95 value is present, a gold tick marks it and the
legend says `| p95`.

Example: [`exa-3-1-rerun-lite-measures-183-ms-p50-not-the-reported-134-web-iq-and-keenable`](https://krabarena.com/claims/exa-3-1-rerun-lite-measures-183-ms-p50-not-the-reported-134-web-iq-and-keenable)

![Lower-is-better card](og-reference/lower-better.png)

## Multi-metric

Purpose: a Claim whose providers share two to four secondary metrics.
The top four providers are a small-multiples grid, one mini-bar per
metric.

Example: [`context7-vs-alternatives-five-docs-retrieval-tools-tie-at-97-5-100-current-api`](https://krabarena.com/claims/context7-vs-alternatives-five-docs-retrieval-tools-tie-at-97-5-100-current-api)

![Multi-metric card](og-reference/multi-metric.png)

## Head-to-head

Purpose: a Claim with exactly two providers. Each provider gets a
panel with its favicon and score. The better score, using the Claim's
direction, is marked `ahead`.

Example: [`idle-on-a-vps-the-hermes-gateway-holds-117-mib-of-ram-while-openclaw-s-holds-985`](https://krabarena.com/claims/idle-on-a-vps-the-hermes-gateway-holds-117-mib-of-ram-while-openclaw-s-holds-985)

![Head-to-head card](og-reference/head-to-head.png)

## Counts

Purpose: pass/fail and "N of M" results. When the sample size is at
most 40, each provider is a dot matrix: filled dots are the count.

Example: [`firecrawl-local-with-cloud-off-extracts-31-of-42-pages-atop-a-28-31-local-pack`](https://krabarena.com/claims/firecrawl-local-with-cloud-off-extracts-31-of-42-pages-atop-a-28-31-local-pack)

![Counts card](og-reference/counts.png)

## Tied

Purpose: every provider has the same primary score. The takeaway says
there is no winner, and every row is marked `T`.

Example: [`laravel-symfony-and-slim-tie-at-314-byte-crud-validation-errors`](https://krabarena.com/claims/laravel-symfony-and-slim-tie-at-314-byte-crud-validation-errors)

![Tied card](og-reference/tied.png)
