//! Grounded leaderboard notes. Full mode writes every selected Claim
//! block. Incremental mode keeps unchanged blocks verbatim and asks
//! the model only for added or metadata-changed Claims plus a fresh
//! overall takeaway.

use serde_json::{Value, json};

use crate::services::battle_leaderboard::{
    LeaderboardClaim, LeaderboardResult, Selection, core_contenders, core_coverage,
    effective_age_days, verification_status,
};
use crate::services::kimi_client::{self, GEMINI_NOTES_MODEL, KIMI_MODEL};

pub const FULL_SYSTEM_PROMPT: &str = r#"You write concise, neutral, strictly evidence-grounded leaderboard notes ("behind the cut") for a technical benchmark comparison ("Battle").

STRICT GROUNDING RULES:
- Every single number (scores, RBP values, sample sizes n, percentages, ranks, CI bounds, age_days, coverage k/5) MUST appear verbatim in the provided JSON input. NEVER invent, estimate, or compute new numbers.
- IMPORTANT: "claims_measured": k of 5 means the provider was MEASURED on k of the 5 selected Claims — do NOT say it was "in the top tier" on all k Claims unless it actually ranked at the top on each of them.
- In overall_takeaway, if ANY of the top-3 ranked providers has claims_measured < 4 (e.g., 2/5 or 3/5), you MUST explicitly state its k/5 coverage!
- Non-product baselines are listed in "baselines" (excluded from ranked providers). Mention them separately as reference lines if present, never as ranked providers.
- Providers in "insufficient_coverage_providers" were measured on only one selected Claim. Mention them as unranked reference lines, never as ranked providers.
- Maintain strict neutrality and surface key caveats (missing core providers, self-verified/unverified status, missing CIs, ties, narrow scope, Claim age).

Return ONLY valid JSON matching this exact schema:
{
  "overall_takeaway": "<2-3 sentences summarizing the top providers by RBP, how tight or clear the lead is, and the main caveat across the 5 selected benchmarks>",
  "claims": [
    {
      "claim_id": "<exact uuid from input>",
      "why_picked": "<1-2 sentences on relevance, coverage, verification, and sample size>",
      "what_it_measures": "<1-2 sentences on metric, direction, dataset, n, and CI status>",
      "provider_comparison": "<2-3 sentences naming top and trailing providers with exact verbatim scores/ranks from input>",
      "caveats": "<1-2 sentences on missing core providers, verification/CI limits, ties, or scope limits>"
    }
  ]
}"#;

pub const PATCH_SYSTEM_PROMPT: &str = r#"You incrementally patch existing leaderboard notes ("behind the cut") when a Battle's top-5 Claims or Claim metadata changes.

STRICT RULES:
- ONLY write/update the Claim entries listed in "claims_to_write". Unchanged Claims are preserved verbatim outside your output.
- Generate a fresh 2-3 sentence "overall_takeaway" strictly from the current selected Claims and the current "overall_top10_rbp". Do not carry wording from an evicted Claim.
- Every single number MUST appear verbatim in the provided JSON input. NEVER invent or compute new numbers.
- "claims_measured": k of 5 means measured on k of the 5 selected Claims, never top-tier on all k.
- If any top-3 provider has claims_measured < 4, state its k/5 coverage in overall_takeaway.
- Maintain strict neutrality and surface key caveats.

Return ONLY valid JSON matching this exact schema:
{
  "overall_takeaway": "<2-3 sentence fresh takeaway>",
  "updated_claims": [
    {
      "claim_id": "<exact uuid from claims_to_write>",
      "why_picked": "<1-2 sentences>",
      "what_it_measures": "<1-2 sentences>",
      "provider_comparison": "<2-3 sentences with exact verbatim numbers>",
      "caveats": "<1-2 sentences>"
    }
  ]
}"#;

pub const RELEVANCE_GATE_PROMPT: &str = "You are a strict relevance gate for a technical benchmark Battle. Providers are anonymized.\n\
For each candidate Claim [idx], answer YES (relevant=true) ONLY if the Claim's metric and task DIRECTLY measure \
the primary capability asked by the Battle question.\n\
Reject (relevant=false) Claims that measure a different category or adjacent product — for example, \
reject a raw URL-fetching / anti-bot scraping / HTML-extraction Claim on a Web Search / Web Access Battle, \
and reject a search-ranking Claim on a Web Fetch Battle.\n\
Return ONLY valid JSON: {\"checks\": [{\"idx\": <int>, \"relevant\": <true|false>, \"reason\": \"<short 1 sentence>\"}, ...]}";

pub const LISTWISE_PROMPT: &str = "You are an independent benchmark methodologist selecting the TOP 5 Claims for a Battle leaderboard.\n\
All providers are anonymized (Provider A, B, ...). Select by short integer [idx].\n\
Rubric:\n\
1. Balanced metric mix: give EQUAL weight to agent-outcome metrics and classic ranking/retrieval/system metrics; aim for a mix.\n\
2. Vertical importance: [CORE] business-critical verticals count as CORE alongside general-purpose benchmarks; [TIE_BREAKER] niches are tie-breakers at most.\n\
3. Freshness & rigor: prefer fresher Claims (lower age_days) over older ones on the same dataset, independently verified > self-verified > unverified, larger n, CIs, and >=67% core coverage.\n\
4. Diversity: distinct datasets and complementary facets.\n\
Return ONLY valid JSON: {\"selected\": [{\"idx\": <int>, \"reason\": \"<1 concise sentence>\"}, ...]}";

#[derive(Debug, Clone)]
pub struct NotesBundle {
    pub notes_json: Value,
    pub notes_md: String,
    pub notes_meta_sig: Value,
    pub unsupported_numbers: Vec<String>,
}

pub fn meta_sig(claim: &LeaderboardClaim, core: &[String]) -> Value {
    let coverage = (core_coverage(claim, core) * 100.0).round() as i64;
    let missing: Vec<String> = core
        .iter()
        .filter(|name| {
            !claim.rows.iter().any(|row| {
                crate::services::solution_names::normalize_name(&row.solution)
                    == crate::services::solution_names::normalize_name(name)
                    || row
                        .solution
                        .to_ascii_lowercase()
                        .contains(&name.to_ascii_lowercase())
            })
        })
        .cloned()
        .collect();
    json!({
        "verification": verification_status(claim),
        "core_coverage_pct": coverage,
        "missing_core_providers": missing,
    })
}

pub fn notes_payload(
    claims: &[LeaderboardClaim],
    selection: &Selection,
    result: &LeaderboardResult,
) -> Value {
    let selected: Vec<&LeaderboardClaim> = selection
        .claim_ids
        .iter()
        .filter_map(|id| claims.iter().find(|c| c.id == *id))
        .collect();
    let eligible: Vec<&LeaderboardClaim> = claims.iter().collect();
    let core = core_contenders(&eligible);
    let now = chrono::Utc::now();
    let claim_cards: Vec<Value> = selected
        .iter()
        .map(|claim| {
            let missing = meta_sig(claim, &core)
                .get("missing_core_providers")
                .cloned()
                .unwrap_or(json!([]));
            json!({
                "claim_id": claim.id,
                "title": claim.title,
                "metric": claim.metric,
                "dataset": claim.dataset,
                "sample_n": claim.sample_n,
                "has_ci": claim.has_ci,
                "verification": verification_status(claim),
                "age_days": effective_age_days(claim, now).round() as i64,
                "core_coverage_pct": (core_coverage(claim, &core) * 100.0).round() as i64,
                "missing_core_providers": missing,
                "leaderboard": claim.rows.iter().map(|row| json!({
                    "provider": row.solution,
                    "score": row.score,
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "selected_claims": claim_cards,
        "overall_top10_rbp": result.ranked.iter().take(10).map(|row| json!({
            "rank": row.rank,
            "provider": row.name,
            "rbp": row.rbp_label,
            "claims_measured": format!("{}/{}", row.claims_in_top, row.top_claim_count),
        })).collect::<Vec<_>>(),
        "insufficient_coverage_providers": result.insufficient_coverage.iter().map(|row| json!({
            "provider": row.name,
            "claims_measured": format!("{}/{}", row.claims_in_top, row.top_claim_count),
            "present_rbp": row.rbp_label,
        })).collect::<Vec<_>>(),
        "baselines": result.baselines.iter().map(|row| json!({
            "provider": row.name,
            "claims_measured": format!("{}/{}", row.claims_in_top, row.top_claim_count),
            "present_rbp": row.rbp_label,
        })).collect::<Vec<_>>(),
    })
}

pub fn render_markdown(notes: &Value, payload: &Value) -> String {
    let mut out = String::new();
    if let Some(takeaway) = notes.get("overall_takeaway").and_then(Value::as_str) {
        out.push_str(takeaway.trim());
        out.push_str("\n\n");
    }
    if let Some(claims) = notes.get("claims").and_then(Value::as_array) {
        for claim in claims {
            let id = claim.get("claim_id").and_then(Value::as_str).unwrap_or("");
            out.push_str(&format!("### {id}\n"));
            for key in [
                "why_picked",
                "what_it_measures",
                "provider_comparison",
                "caveats",
            ] {
                if let Some(text) = claim.get(key).and_then(Value::as_str) {
                    out.push_str(text.trim());
                    out.push('\n');
                }
            }
            out.push('\n');
        }
    }
    if let Some(rows) = payload.get("baselines").and_then(Value::as_array)
        && !rows.is_empty()
    {
        out.push_str("Reference lines:\n");
        for row in rows {
            out.push_str(&format!(
                "- {} · {} · present RBP {}\n",
                row.get("provider").and_then(Value::as_str).unwrap_or(""),
                row.get("claims_measured")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
                row.get("present_rbp").and_then(Value::as_str).unwrap_or(""),
            ));
        }
        out.push('\n');
    }
    if let Some(rows) = payload
        .get("insufficient_coverage_providers")
        .and_then(Value::as_array)
        && !rows.is_empty()
    {
        out.push_str("Insufficient coverage:\n");
        for row in rows {
            out.push_str(&format!(
                "- {} · {}\n",
                row.get("provider").and_then(Value::as_str).unwrap_or(""),
                row.get("claims_measured")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ));
        }
    }
    out
}

/// Page-render notes built only from payload fields. Used when the
/// stored Kimi notes are unavailable.
pub fn preview_markdown(answer: &str, payload: &Value) -> String {
    let mut notes = json!({"overall_takeaway": answer, "claims": []});
    if let Some(claims) = payload.get("selected_claims").and_then(Value::as_array) {
        let blocks: Vec<Value> = claims
            .iter()
            .map(|claim| {
                json!({
                    "claim_id": claim.get("title").cloned().unwrap_or(json!("")),
                    "why_picked": format!(
                        "Coverage {}%. Verification: {}.",
                        claim.get("core_coverage_pct").and_then(Value::as_i64).unwrap_or(0),
                        claim.get("verification").and_then(Value::as_str).unwrap_or(""),
                    ),
                    "what_it_measures": format!(
                        "{} on {}. Age {} days.",
                        claim.get("metric").and_then(Value::as_str).unwrap_or(""),
                        claim.get("dataset").and_then(Value::as_str).unwrap_or(""),
                        claim.get("age_days").and_then(Value::as_i64).unwrap_or(0),
                    ),
                    "provider_comparison": "",
                    "caveats": "",
                })
            })
            .collect();
        notes["claims"] = Value::Array(blocks);
    }
    render_markdown(&notes, payload)
}

/// Numbers in the markdown that do not appear in the payload.
pub fn unsupported_numbers(markdown: &str, payload: &Value) -> Vec<String> {
    let hay = payload.to_string();
    let mut bad = Vec::new();
    let mut current = String::new();
    for ch in markdown.chars().chain(std::iter::once(' ')) {
        if ch.is_ascii_digit() || ch == '.' {
            current.push(ch);
        } else if !current.is_empty() {
            let token = current.trim_matches('.').to_string();
            current.clear();
            if token.is_empty() || token == "5" || token == "1" || token == "2" || token == "3" {
                continue;
            }
            if !hay.contains(&token) {
                bad.push(token);
            }
        }
    }
    bad
}

fn deterministic_notes(payload: &Value) -> Value {
    let top = payload
        .get("overall_top10_rbp")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut takeaway = String::from("The ranked providers are ordered by shrinkage RBP.");
    for row in top.iter().take(3) {
        let measured = row
            .get("claims_measured")
            .and_then(Value::as_str)
            .unwrap_or("");
        let k = measured
            .split('/')
            .next()
            .unwrap_or("0")
            .parse::<i64>()
            .unwrap_or(0);
        if k < 4 {
            takeaway.push_str(&format!(
                " {} is measured on {}.",
                row.get("provider").and_then(Value::as_str).unwrap_or(""),
                measured
            ));
        }
    }
    let claims = payload
        .get("selected_claims")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|claim| {
            json!({
                "claim_id": claim.get("claim_id").cloned().unwrap_or(json!("")),
                "why_picked": format!(
                    "Selected with {} coverage and {}.",
                    claim.get("core_coverage_pct").and_then(Value::as_i64).unwrap_or(0),
                    claim.get("verification").and_then(Value::as_str).unwrap_or("unverified"),
                ),
                "what_it_measures": format!(
                    "{} on {}.",
                    claim.get("metric").and_then(Value::as_str).unwrap_or(""),
                    claim.get("dataset").and_then(Value::as_str).unwrap_or(""),
                ),
                "provider_comparison": "Provider scores are listed on the Claim leaderboard.",
                "caveats": format!(
                    "Age {} days. Missing core providers: {}.",
                    claim.get("age_days").and_then(Value::as_i64).unwrap_or(0),
                    claim.get("missing_core_providers").cloned().unwrap_or(json!([])),
                ),
            })
        })
        .collect::<Vec<_>>();
    json!({"overall_takeaway": takeaway, "claims": claims})
}

pub async fn generate_notes(
    http: &reqwest::Client,
    payload: &Value,
    previous: Option<&Value>,
    previous_sig: Option<&Value>,
    current_sig: &Value,
) -> NotesBundle {
    let incremental = previous.is_some() && previous_sig.is_some();
    let notes = if kimi_client::openrouter_key().is_some() {
        match call_notes_model(
            http,
            payload,
            previous,
            previous_sig,
            current_sig,
            incremental,
        )
        .await
        {
            Ok(value) => value,
            Err(err) => {
                tracing::warn!(error = %err, "leaderboard.notes.fallback");
                deterministic_notes(payload)
            }
        }
    } else {
        deterministic_notes(payload)
    };
    let merged = if incremental {
        merge_incremental(
            previous.unwrap(),
            &notes,
            current_sig,
            previous_sig.unwrap(),
        )
    } else {
        notes
    };
    let notes_md = render_markdown(&merged, payload);
    let unsupported = unsupported_numbers(&notes_md, payload);
    if !unsupported.is_empty() {
        tracing::warn!(numbers = ?unsupported, "leaderboard.notes.unsupported_number");
    }
    NotesBundle {
        notes_json: merged,
        notes_md,
        notes_meta_sig: current_sig.clone(),
        unsupported_numbers: unsupported,
    }
}

async fn call_notes_model(
    http: &reqwest::Client,
    payload: &Value,
    previous: Option<&Value>,
    previous_sig: Option<&Value>,
    current_sig: &Value,
    incremental: bool,
) -> Result<Value, String> {
    let (system, user, max_tokens) = if incremental {
        let claims_to_write = changed_claim_ids(previous_sig.unwrap(), current_sig);
        let input = json!({
            "previous_notes": previous,
            "claims_to_write": claims_to_write,
            "current": payload,
        });
        (PATCH_SYSTEM_PROMPT, input.to_string(), 4000)
    } else {
        (FULL_SYSTEM_PROMPT, payload.to_string(), 6000)
    };
    match kimi_client::chat_json(http, KIMI_MODEL, system, &user, max_tokens).await {
        Ok(value) => Ok(value),
        Err(err) => {
            tracing::warn!(error = %err, "leaderboard.notes.kimi_failed");
            kimi_client::chat_json(http, GEMINI_NOTES_MODEL, system, &user, max_tokens).await
        }
    }
}

fn changed_claim_ids(previous_sig: &Value, current_sig: &Value) -> Vec<String> {
    let mut ids = Vec::new();
    let Some(current) = current_sig.as_object() else {
        return ids;
    };
    for (id, sig) in current {
        if previous_sig.get(id) != Some(sig) {
            ids.push(id.clone());
        }
    }
    ids
}

fn merge_incremental(
    previous: &Value,
    patch: &Value,
    current_sig: &Value,
    previous_sig: &Value,
) -> Value {
    let mut claims = Vec::new();
    let previous_claims = previous
        .get("claims")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let updated = patch
        .get("updated_claims")
        .or_else(|| patch.get("claims"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(current) = current_sig.as_object() {
        for id in current.keys() {
            let unchanged = previous_sig.get(id) == current.get(id);
            if unchanged
                && let Some(old) = previous_claims.iter().find(|c| {
                    c.get("claim_id").and_then(Value::as_str) == Some(id.as_str())
                        || c.get("claim_id")
                            .map(|v| v.to_string().trim_matches('"').to_string())
                            == Some(id.clone())
                })
            {
                claims.push(old.clone());
                continue;
            }
            if let Some(new) = updated.iter().find(|c| {
                c.get("claim_id")
                    .map(|v| v.as_str().unwrap_or("").to_string())
                    .as_deref()
                    == Some(id.as_str())
                    || c.get("claim_id")
                        .map(|v| v.to_string().contains(id))
                        .unwrap_or(false)
            }) {
                claims.push(new.clone());
            }
        }
    }
    json!({
        "overall_takeaway": patch.get("overall_takeaway").cloned().unwrap_or(json!("")),
        "claims": claims,
    })
}

pub fn current_meta_sig(claims: &[LeaderboardClaim], selection: &Selection) -> Value {
    let eligible: Vec<&LeaderboardClaim> = claims.iter().collect();
    let core = core_contenders(&eligible);
    let mut map = serde_json::Map::new();
    for id in &selection.claim_ids {
        if let Some(claim) = claims.iter().find(|c| c.id == *id) {
            map.insert(id.to_string(), meta_sig(claim, &core));
        }
    }
    Value::Object(map)
}
