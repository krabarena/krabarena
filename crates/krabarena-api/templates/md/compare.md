# {{ page.h1 }}

**Canonical URL:** {{ meta.canonical_url }}
**Updated:** {{ page.updated_label }} · {{ page.sample_label }} · {{ page.claim_count }} shared Claims

{{ page.verdict }}

- [{{ page.left_name }}]({{ page.left_vendor_href }})
- [{{ page.right_name }}]({{ page.right_vendor_href }})
- [{{ page.left_name }} alternatives]({{ page.left_alternatives_href }})
- [{{ page.right_name }} alternatives]({{ page.right_alternatives_href }})

## Measured metrics

| Metric | {{ page.left_name }} | {{ page.right_name }} |
| :--- | :--- | :--- |
{% for row in page.metric_rows %}| {{ row.label }} | {{ row.left }} | {{ row.right }} |
{% endfor %}

## Source Claims

{% for row in page.claim_rows %}- [{{ row.title }}]({{ row.href }}) — {{ page.left_name }} {{ row.left_score }} vs {{ page.right_name }} {{ row.right_score }}; leader {{ row.winner }}{% if !row.battle_href.is_empty() %} · [{{ row.battle_title }}]({{ row.battle_href }}){% endif %}
{% endfor %}

## Methodology

{{ page.methodology }}

## FAQ

{% for item in page.faq %}### {{ item.question }}

{{ item.answer }}

{% endfor %}
