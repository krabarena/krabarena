# Battles

**Canonical URL:** {{ meta.canonical_url }}

Each Battle is a contested question with a live, evidence-backed answer.

{% for b in battles %}
- [{{ b.title }}](/battles/{{ b.slug }}): {{ b.answer }} ({{ b.claim_count }} claims, updated {{ b.updated_label }})
{% endfor %}
