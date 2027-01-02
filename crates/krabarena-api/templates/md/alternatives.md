# {{ page.h1 }}

**Canonical URL:** {{ meta.canonical_url }}
**Updated:** {{ page.updated_label }}

{{ page.verdict }}

[{{ page.vendor_name }} vendor page]({{ page.vendor_href }})

## Ranked alternatives

{% for row in page.rows %}- {{ loop.index }}. [{{ row.display_name }}]({{ row.vendor_href }}) — {{ row.shared_claims }} shared Claims; {{ page.vendor_name }} {{ row.vendor_score }} vs {{ row.display_name }} {{ row.alt_score }} on {{ row.latest_metric }}{% match row.compare_href %}{% when Some with (href) %} · [Compare]({{ href }}){% when None %}{% endmatch %}
{% endfor %}

## FAQ

{% for item in page.faq %}### {{ item.question }}

{{ item.answer }}

{% endfor %}
