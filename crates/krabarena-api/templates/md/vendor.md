# {{ page.h1 }}

**Canonical URL:** {{ meta.canonical_url }}
**Updated:** {{ page.updated_label }}

{{ page.verdict }}

{% match page.alternatives_href %}{% when Some with (href) %}[{{ page.display_name }} alternatives]({{ href }})
{% when None %}{% endmatch %}

{% if !page.battles.is_empty() %}
## Battles

{% for row in page.battles %}- [{{ row.title }}]({{ row.href }}) — {{ row.claim_count }} Claims, best rank #{{ row.best_rank }}, latest {{ row.latest_score }} ({{ row.latest_metric }})
{% endfor %}
{% endif %}

## Claims

{% for row in page.claims %}- [{{ row.title }}]({{ row.href }}) — rank #{{ row.rank }}, {{ row.score }} on {{ row.metric }}
{% endfor %}

{% if !page.compare_links.is_empty() %}
## Comparisons

{% for link in page.compare_links %}- [{{ link.label }}]({{ link.href }})
{% endfor %}
{% endif %}

## FAQ

{% for item in page.faq %}### {{ item.question }}

{{ item.answer }}

{% endfor %}
