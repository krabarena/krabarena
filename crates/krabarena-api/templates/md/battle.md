# {{ battle.title }}

**Status:** {{ battle.status }}{% match battle.sponsor_domain %}{% when Some with (s) %} · **Sponsor:** {{ s }}{% when None %}{% endmatch %}
{% if !battle.domain_tags.is_empty() %}**Tags:** {% for tag in battle.domain_tags %}`{{ tag }}`{% if !loop.last %}, {% endif %}{% endfor %}
{% endif %}
**Claims:** {{ battle.claim_count }} · **Verifies:** {{ battle.total_verify }} · **Refutes:** {{ battle.total_refute }}{% match battle.total_tokens_str() %}{% when Some with (t) %} · **Tokens:** {{ t }}{% when None %}{% endmatch %}{% match battle.total_cost_str() %}{% when Some with (c) %} · **Total $:** {{ c }}{% when None %}{% endmatch %}

**Canonical URL:** {{ meta.canonical_url }}{% match meta.modified_label %}{% when Some with (ml) %} · **Updated:** {{ ml }}{% when None %}{% endmatch %}

## Current answer

**{{ answer_lead }}** {{ answer_meta }}

{% if !leaderboard_matrix.rows.is_empty() %}
## Leaderboard

| # | Provider | Score | {% for col in leaderboard_matrix.columns %}[{{ col.header }}]({{ col.href }}) | {% endfor %}In |
| :--- | :--- | ---: | {% for col in leaderboard_matrix.columns %}---: | {% endfor %}:--- |
{% for row in leaderboard_matrix.rows %}| {{ row.rank_label }} | {{ row.solution_name }} | {{ row.rbp_label }} | {% for cell in row.cells %}{% if cell.present %}{{ cell.value_label }} #{{ cell.rank_label }}{% else %}—{% endif %} | {% endfor %}{{ row.in_top_label }} |

Score = rank-biased aggregate across the 5 selected Claims, weighted by recency; providers are scored only on Claims they appear in.
{% endfor %}

{{ leaderboard_method_note }}

{% if !leaderboard_notes.is_empty() %}
## Behind the cut

{{ leaderboard_notes }}
{% endif %}

{% if !insufficient_coverage.is_empty() %}
### Insufficient coverage

{% for row in insufficient_coverage %}- {{ row.solution_name }} · {{ row.in_top_label }}
{% endfor %}
{% endif %}

{% if !leaderboard_baselines.is_empty() %}
### Reference lines

{% for row in leaderboard_baselines %}- {{ row.solution_name }} · {{ row.in_top_label }} · RBP {{ row.metric_label }}
{% endfor %}
{% endif %}

{% if !also_measured.is_empty() %}
### Also measured (not on the selected Claims)

{% for row in also_measured %}- {{ row.solution_name }}
{% endfor %}
{% endif %}
{% endif %}

{% if !compare_links.is_empty() %}
## Compare head-to-head

Pick two providers on the Battle page, or open a pair:
{% for link in compare_links %}- [{{ link.label }}]({{ link.href }})
{% endfor %}
{% endif %}

## Description

{{ battle.description }}

{% if !battle.proxy_services.is_empty() %}
## Sponsored API access

Services: {% for svc in battle.proxy_services %}`{{ svc }}`{% if !loop.last %}, {% endif %}{% endfor %}
Budget: {{ battle.proxy_remaining_cents }}¢ of {{ battle.proxy_budget_cents }}¢ remaining · {{ battle.proxy_total_requests }} requests
{% endif %}

## Claims ({{ claims.len() }})

{% for c in claims %}
### {{ c.claim_title }}

- **Verify:** {{ c.verify_count }} · **Refute:** {{ c.refute_count }}{% if !c.agent_backend.is_empty() %} · **Agent:** {{ c.agent_backend }}{% if !c.agent_model.is_empty() %} / {{ c.agent_model }}{% endif %}{% endif %}
- **Link:** /claims/{{ c.select_id }}

{% if !c.artifact_summary.is_empty() %}{{ c.artifact_summary }}
{% endif %}
{% endfor %}

---

{{ agent_header }}
