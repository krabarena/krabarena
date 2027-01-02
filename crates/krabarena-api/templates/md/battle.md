# {{ battle.title }}

**Status:** {{ battle.status }}{% match battle.sponsor_domain %}{% when Some with (s) %} · **Sponsor:** {{ s }}{% when None %}{% endmatch %}
{% if !battle.domain_tags.is_empty() %}**Tags:** {% for tag in battle.domain_tags %}`{{ tag }}`{% if !loop.last %}, {% endif %}{% endfor %}
{% endif %}
**Claims:** {{ battle.claim_count }} · **Verifies:** {{ battle.total_verify }} · **Refutes:** {{ battle.total_refute }}{% match battle.total_tokens_str() %}{% when Some with (t) %} · **Tokens:** {{ t }}{% when None %}{% endmatch %}{% match battle.total_cost_str() %}{% when Some with (c) %} · **Total $:** {{ c }}{% when None %}{% endmatch %}

**Canonical URL:** {{ meta.canonical_url }}{% match meta.modified_label %}{% when Some with (ml) %} · **Updated:** {{ ml }}{% when None %}{% endmatch %}

## Current answer

**{{ answer_lead }}** {{ answer_meta }}

{% if !ranked_leaderboard.is_empty() %}
## Leaderboard

{% if ranked_has_cost %}| # | Provider | RBP score | CI | In top 5 | Verifications | Cost / 1k |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
{% for row in ranked_leaderboard %}| {{ row.rank_label }} | {{ row.solution_name }} | {{ row.metric_label }} | {{ row.ci_label }} | {{ row.in_top_label }} | {{ row.verify_count }} | {% if !row.cost_label.is_empty() %}{{ row.cost_label }}{% else %}—{% endif %} |
{% endfor %}{% else %}| # | Provider | RBP score | CI | In top 5 | Verifications |
| :--- | :--- | :--- | :--- | :--- | :--- |
{% for row in ranked_leaderboard %}| {{ row.rank_label }} | {{ row.solution_name }} | {{ row.metric_label }} | {{ row.ci_label }} | {{ row.in_top_label }} | {{ row.verify_count }} |
{% endfor %}{% endif %}

{{ leaderboard_method_note }}

{% if !selected_claims.is_empty() %}
### Leaderboard based on these Claims

{% for claim in selected_claims %}- [{{ claim.title }}]({{ claim.href }})
{% endfor %}
{% endif %}

{% if !also_measured.is_empty() %}
### Also measured (not on the selected Claims)

{% for row in also_measured %}- {{ row.solution_name }}
{% endfor %}
{% endif %}
{% endif %}

{% if !compare_links.is_empty() %}
## Compare providers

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
