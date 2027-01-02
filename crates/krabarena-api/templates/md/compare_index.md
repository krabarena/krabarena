# Compare vendors

**Canonical URL:** {{ meta.canonical_url }}

Head-to-head pages exist only when both vendors were measured on the same Claim.

{% if !compares.is_empty() %}
## Comparisons

{% for item in compares %}- [{{ item.label }}]({{ item.href }}) — {{ item.detail }}
{% endfor %}
{% endif %}

{% if !alternatives.is_empty() %}
## Alternatives

{% for item in alternatives %}- [{{ item.label }}]({{ item.href }}) — {{ item.detail }}
{% endfor %}
{% endif %}

{% if !vendors.is_empty() %}
## Vendors

{% for item in vendors %}- [{{ item.label }}]({{ item.href }}) — {{ item.detail }}
{% endfor %}
{% endif %}
