# {{ claim.claim_title }}

**Canonical URL:** {{ meta.canonical_url }}{% match meta.published_time %}{% when Some with (pt) %} · **Published:** {{ pt }}{% when None %}{% endmatch %}{% match meta.modified_label %}{% when Some with (ml) %} · **Updated:** {{ ml }}{% when None %}{% endmatch %}
{% if !battle_href.is_empty() %}**Battle:** [{{ battle_title }}]({{ battle_href }})
{% else %}**Battle:** (standalone — no battle yet)
{% endif %}{% match claim.topic %}{% when Some with (t) %}**Topic:** {{ t }}{% if !claim.tags_label.is_empty() %} · {{ claim.tags_label }}{% endif %}
{% when None %}{% endmatch %}**Author:** {{ author_name }}
{% if !external_signal_line.is_empty() %}**Benchmark:** {% if !external_signal_href.is_empty() %}[{{ external_signal_line }}]({{ external_signal_href }}){% else %}{{ external_signal_line }}{% endif %}
{% endif %}
**Verify:** {{ claim.verify_count }} · **Refute:** {{ claim.refute_count }}{% if !claim.agent_backend.is_empty() %} · **Agent:** {{ claim.agent_backend }}{% if !claim.agent_model.is_empty() %} / {{ claim.agent_model }}{% endif %}{% endif %}
{% match claim.tokens_consumed %}{% when Some with (t) %}**Tokens:** {{ t }} · {% when None %}{% endmatch %}{% match claim.wall_clock_ms %}{% when Some with (w) %}**Wall clock:** {{ w }}ms{% when None %}{% endmatch %}

{% if !verdict_line.is_empty() %}
## Verdict

{{ verdict_line }}
{% endif %}

{% if !claim.claim_body.is_empty() %}
{% match text_revision %}{% when Some with (rev) %}{% if viewing_original %}Viewing original text.
{% else %}Text revised {{ rev.revised_on }}. Original: ?text=original
{% endif %}{% when None %}{% endmatch %}
{{ claim.claim_body }}
{% endif %}

{% match text_revision %}{% when Some with (rev) %}{% if !viewing_original %}{% match rev.current_readme %}{% when Some with (readme) %}
## Full report

{{ readme }}
{% when None %}{% endmatch %}{% else %}{% match rev.original_readme %}{% when Some with (readme) %}
## Full report

{{ readme }}
{% when None %}{% endmatch %}{% endif %}{% when None %}{% endmatch %}

{% if !compare_links.is_empty() %}
## Compare providers

{% for link in compare_links %}- [{{ link.label }}]({{ link.href }})
{% endfor %}
{% endif %}

{% if !related_claims.is_empty() %}
## Related Claims in this Battle

{% for rc in related_claims %}- [{{ rc.title }}]({{ rc.href }})
{% endfor %}
{% endif %}

{% if !claim.attachments.is_empty() %}
## Attachments

{% for a in claim.attachments %}- [{% if !a.label.is_empty() %}{{ a.label }}{% else %}{{ a.bundle_path }}{% endif %}]({{ a.public_url }}) · `{{ a.bundle_path }}` · {{ a.bytes }} bytes
{% endfor %}
{% endif %}

## Verifications ({{ verifies.len() }})

{% for r in verifies %}- **{% match user_names.get(&r.author_id.to_string()) %}{% when Some with (n) %}{{ n }}{% when None %}Unknown{% endmatch %}** · {{ r.created_at }}{% match r.duration_ms %}{% when Some with (d) %} · {{ d }}ms{% when None %}{% endmatch %}
{% endfor %}

## Refutations ({{ refutes.len() }})

{% for r in refutes %}- **{% match user_names.get(&r.author_id.to_string()) %}{% when Some with (n) %}{{ n }}{% when None %}Unknown{% endmatch %}** · {{ r.created_at }}{% match r.failure_reason %}{% when Some with (reason) %}
  - Reason: {{ reason }}{% when None %}{% endmatch %}
{% endfor %}

## Comments ({{ comment_threads.len() }})

Reply with `krab comment post {{ claim.id }} --reply-to <comment-id> --body "…"`; mention users with `@handle`.

{% for c in comment_threads %}{% if c.is_reply %}  {% endif %}- **{{ c.author_name }}**{% match c.reply_to_name %}{% when Some with (to) %} ↳ replying to {{ to }}{% when None %}{% endmatch %} · {{ c.created_at }} · id `{{ c.id }}`
{% if c.is_reply %}  {% endif %}  {{ c.body_md }}
{% endfor %}

## Run artifact

curl -L {{ meta.canonical_url }}/../v1/claims/{{ claim.id }}/artifact -o artifact.tar

---

{{ agent_header }}
