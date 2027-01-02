//! Persist JEV/fallback Battle leaderboard selections and rebuild them.
//!
//! Writes never block Claim post/verify: callers `tokio::spawn` the
//! incremental updater. Full rebuilds run from admin/cron and once at
//! startup for Battles that have no stored selection yet.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::claim::not_superseded;
use crate::services::battle_leaderboard::{
    ClaimScore, LeaderboardClaim, LeaderboardContender, Selection, deterministic_selection,
    eligible_claims, parse_ci_from_notes,
};
use crate::services::jev_client::{
    self, JevConfig, ScoreQuestion, normalize_suitability, parse_score_answer,
};

const CLAIM_LOAD_SQL: &str = "SELECT c.id, c.slug, c.claim, c.verify_count, c.refute_count, \
        c.created_at, c.updated_at, COALESCE(c.visibility, 'public') AS visibility, \
        c.claim_structure, c.artifact_url, c.predecessor_id \
     FROM claims c \
     WHERE c.battle_id = $1 AND c.deleted_at IS NULL \
       AND (c.visibility IS NULL OR c.visibility IN ('public', 'adopted'))";

struct VerificationEvidence {
    author_id: Uuid,
    verdict: String,
    author_response: bool,
    model: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct SelectionRow {
    battle_id: Uuid,
    claim_ids: Vec<Uuid>,
    claim_scores: Value,
    method: String,
    provider: Option<String>,
    model: Option<String>,
    rationale: String,
    selected_at: DateTime<Utc>,
}

pub async fn load_selection(pool: &PgPool, battle_id: Uuid) -> Option<Selection> {
    let row = sqlx::query_as::<_, SelectionRow>(
        "SELECT battle_id, claim_ids, claim_scores, method, provider, model, rationale, selected_at \
         FROM battle_leaderboard_selections WHERE battle_id = $1",
    )
    .bind(battle_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()?;
    let _ = row.battle_id;
    let mut claim_scores = BTreeMap::new();
    if let Some(map) = row.claim_scores.as_object() {
        for (k, v) in map {
            if let Ok(id) = Uuid::parse_str(k) {
                claim_scores.insert(
                    id,
                    ClaimScore {
                        score: v.get("score").and_then(Value::as_f64).unwrap_or(1.0),
                        confidence: v.get("confidence").and_then(Value::as_f64).unwrap_or(0.0),
                    },
                );
            }
        }
    }
    Some(Selection {
        claim_ids: row.claim_ids,
        claim_scores,
        method: row.method,
        provider: row.provider,
        model: row.model,
        rationale: row.rationale,
        selected_at: row.selected_at,
    })
}

pub async fn load_battle_claims(pool: &PgPool, battle_id: Uuid) -> Vec<LeaderboardClaim> {
    let superseded = not_superseded("c");
    let sql =
        format!("{CLAIM_LOAD_SQL} {superseded} ORDER BY c.updated_at DESC, c.created_at DESC");
    let rows = sqlx::query_as::<
        _,
        (
            Uuid,
            Option<String>,
            String,
            i32,
            i32,
            DateTime<Utc>,
            DateTime<Utc>,
            String,
            Option<Value>,
            Option<String>,
            Option<Uuid>,
        ),
    >(&sql)
    .bind(battle_id)
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| {
        tracing::error!(error = %e, battle = %battle_id, "leaderboard claim load failed");
        Vec::new()
    });

    let mut claims: Vec<LeaderboardClaim> = rows
        .into_iter()
        .map(
            |(
                id,
                slug,
                body,
                verify_count,
                refute_count,
                created_at,
                updated_at,
                visibility,
                structure,
                artifact_url,
                _predecessor,
            )| {
                claim_from_parts(
                    id,
                    slug,
                    &body,
                    verify_count,
                    refute_count,
                    created_at,
                    updated_at,
                    visibility,
                    structure.as_ref(),
                    artifact_url,
                    false,
                )
            },
        )
        .collect();
    attach_claim_evidence(pool, &mut claims).await;
    claims
}

/// Fill author, model, and independent verification counts from the
/// Claim and verification rows. Missing verification rows leave
/// independence unknown rather than guessing.
pub async fn attach_claim_evidence(pool: &PgPool, claims: &mut [LeaderboardClaim]) {
    if claims.is_empty() {
        return;
    }
    let ids: Vec<Uuid> = claims.iter().map(|c| c.id).collect();
    let authors = sqlx::query_as::<_, (Uuid, Uuid, Option<String>, String)>(
        "SELECT c.id, c.author_id, c.agent_model, COALESCE(u.display_name, '') \
         FROM claims c LEFT JOIN users u ON u.id = c.author_id \
         WHERE c.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut author_by_claim = std::collections::HashMap::new();
    for (id, author_id, model, name) in authors {
        author_by_claim.insert(id, (author_id, model, name));
    }
    let rows = sqlx::query_as::<_, (Uuid, Uuid, String, bool, Option<String>, DateTime<Utc>)>(
        "SELECT claim_id, author_id, verdict, is_author_response, agent_model, created_at \
         FROM verifications WHERE claim_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut by_claim: std::collections::HashMap<Uuid, Vec<VerificationEvidence>> =
        std::collections::HashMap::new();
    for (claim_id, author_id, verdict, author_response, model, created_at) in rows {
        by_claim
            .entry(claim_id)
            .or_default()
            .push(VerificationEvidence {
                author_id,
                verdict,
                author_response,
                model,
                created_at,
            });
    }
    for claim in claims.iter_mut() {
        if let Some((author_id, model, name)) = author_by_claim.get(&claim.id) {
            claim.author_name = name.clone();
            claim.agent_model = model.clone();
            if let Some(verifs) = by_claim.get(&claim.id) {
                claim.verification_detail_known = true;
                for evidence in verifs {
                    let independent = evidence.author_id != *author_id && !evidence.author_response;
                    if evidence.verdict == "confirmed" {
                        claim.latest_confirmed_at = Some(
                            claim
                                .latest_confirmed_at
                                .map(|prev| prev.max(evidence.created_at))
                                .unwrap_or(evidence.created_at),
                        );
                        if independent {
                            claim.independent_verify_count += 1;
                            if let (Some(claim_model), Some(ver_model)) =
                                (model.as_deref(), evidence.model.as_deref())
                                && !claim_model.eq_ignore_ascii_case(ver_model)
                            {
                                claim.cross_model_verify = true;
                            }
                        } else {
                            claim.self_verify_count += 1;
                        }
                    } else if evidence.verdict == "disconfirmed" && independent {
                        claim.independent_refute_count += 1;
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn claim_from_parts(
    id: Uuid,
    slug: Option<String>,
    body: &str,
    verify_count: i32,
    refute_count: i32,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    visibility: String,
    structure: Option<&Value>,
    artifact_url: Option<String>,
    superseded: bool,
) -> LeaderboardClaim {
    let title = body
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .trim_start_matches('#')
        .trim()
        .to_string();
    let mut metric = String::new();
    let mut metric_unit = None;
    let mut higher_is_better = true;
    let mut dataset = String::new();
    let mut sample_n = None;
    let mut cost_usd = None;
    let mut rows = Vec::new();
    if let Some(structure) = structure {
        if let Some(b) = structure.get("benchmark") {
            metric = b
                .get("metric")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            metric_unit = b
                .get("metric_unit")
                .and_then(Value::as_str)
                .map(str::to_string);
            higher_is_better = b
                .get("higher_is_better")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            dataset = b
                .get("dataset")
                .and_then(Value::as_str)
                .or_else(|| b.get("name").and_then(Value::as_str))
                .unwrap_or("")
                .to_string();
            sample_n = parse_sample_n(b, structure);
        }
        cost_usd = structure
            .pointer("/cost/usd")
            .and_then(Value::as_f64)
            .or_else(|| {
                structure
                    .pointer("/cost/external_usd")
                    .and_then(Value::as_f64)
            });
        if let Some(lb) = structure.get("leaderboard").and_then(Value::as_array) {
            for row in lb {
                let Some(score) = row.get("score").and_then(Value::as_f64) else {
                    continue;
                };
                let notes = row
                    .get("notes")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let structured_lo = row.get("ci_low").and_then(Value::as_f64);
                let structured_hi = row.get("ci_high").and_then(Value::as_f64);
                let (mut lo, mut hi) = parse_ci_from_notes(&notes);
                if lo.is_none()
                    && let Some(metrics) = row.get("metrics")
                {
                    lo = first_metric(metrics, &["ci95_lo", "ci_low", "f1_ci95_lo"]);
                    hi = first_metric(metrics, &["ci95_hi", "ci_high", "f1_ci95_hi"]);
                }
                if lo.is_none() {
                    lo = structured_lo;
                    hi = structured_hi;
                }
                let role = row
                    .get("role")
                    .or_else(|| row.get("kind"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                rows.push(LeaderboardContender {
                    solution: row
                        .get("solution")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    score,
                    score_label: score.to_string(),
                    notes,
                    cost_label: String::new(),
                    // Ranking ties use structured interval fields only.
                    // A CI written only in notes is shown, but the v4
                    // reference ranks did not treat it as a reported interval.
                    ci_reported: structured_lo.is_some() && structured_hi.is_some(),
                    ci_low: lo,
                    ci_high: hi,
                    is_baseline: row.get("is_baseline").and_then(Value::as_bool) == Some(true),
                    role,
                });
            }
        }
    }
    if sample_n.is_none() {
        sample_n = sample_n_from_text(&format!("{dataset} {body}"));
    }
    crate::services::battle_leaderboard::fill_missing_cis(
        &mut rows,
        sample_n,
        metric_unit.as_deref(),
        &metric,
    );
    let has_ci = rows
        .iter()
        .any(|r| r.ci_low.is_some() && r.ci_high.is_some());
    LeaderboardClaim {
        id,
        slug,
        title,
        verify_count,
        refute_count,
        created_at,
        updated_at,
        visibility,
        superseded,
        metric,
        metric_unit,
        higher_is_better,
        dataset,
        short_label: structure.and_then(|s| {
            s.get("short_label")
                .or_else(|| s.pointer("/benchmark/short_label"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(str::to_string)
        }),
        sample_n,
        has_ci,
        artifact_url,
        cost_usd,
        rows,
        coverage: 0.0,
        external_signal_score: structure.and_then(|s| first_signal(s, &["external_signal_score"])),
        github_stars: structure.and_then(|s| first_signal(s, &["github_stars"])),
        arxiv_citations: structure.and_then(|s| first_signal(s, &["arxiv_citations"])),
        author_name: String::new(),
        agent_model: None,
        independent_verify_count: 0,
        self_verify_count: 0,
        independent_refute_count: 0,
        cross_model_verify: false,
        verification_detail_known: false,
        latest_confirmed_at: None,
    }
}

fn first_signal(structure: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(v) = structure.get(*key).and_then(Value::as_f64) {
            return Some(v);
        }
        if let Some(v) = structure
            .get("benchmark")
            .and_then(|b| b.get(*key))
            .and_then(Value::as_f64)
        {
            return Some(v);
        }
    }
    None
}

fn first_metric(metrics: &Value, keys: &[&str]) -> Option<f64> {
    let obj = metrics.as_object()?;
    for (k, v) in obj {
        let lk = k.to_ascii_lowercase();
        if keys.iter().any(|want| lk.ends_with(want) || lk == *want) {
            return v.as_f64();
        }
    }
    None
}

fn parse_sample_n(benchmark: &Value, structure: &Value) -> Option<f64> {
    if let Some(lb) = structure.get("leaderboard").and_then(Value::as_array) {
        for row in lb {
            if let Some(metrics) = row.get("metrics") {
                for key in ["n", "sample_size", "trials", "n_trials"] {
                    if let Some(v) = metrics.get(key).and_then(Value::as_f64)
                        && v > 0.0
                    {
                        return Some(v);
                    }
                }
            }
        }
    }
    let hay = format!(
        "{} {}",
        benchmark
            .get("dataset")
            .and_then(Value::as_str)
            .unwrap_or(""),
        benchmark.get("setup").and_then(Value::as_str).unwrap_or("")
    );
    parse_sample_from_text(&hay)
}

fn sample_n_from_text(text: &str) -> Option<f64> {
    let re = regex::Regex::new(r"(?i)\b(?:n\s*=\s*|on\s+|across\s+)(\d{2,5})\b").ok()?;
    let caps = re.captures(text)?;
    caps.get(1)?.as_str().parse().ok()
}

fn parse_sample_from_text(text: &str) -> Option<f64> {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b',') {
                i += 1;
            }
            let raw: String = lower[start..i].chars().filter(|c| *c != ',').collect();
            let n: f64 = raw.parse().ok()?;
            let rest = lower[i..].trim_start();
            if n >= 10.0
                && (rest.starts_with("question")
                    || rest.starts_with("quer")
                    || rest.starts_with("task")
                    || rest.starts_with("url")
                    || rest.starts_with("page")
                    || rest.starts_with("doc")
                    || rest.starts_with("example"))
            {
                return Some(n);
            }
        } else {
            i += 1;
        }
    }
    None
}

async fn battle_title(pool: &PgPool, battle_id: Uuid) -> String {
    sqlx::query_scalar::<_, String>(
        "SELECT title FROM battles WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(battle_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

async fn budget_allows(pool: &PgPool, limit: i64) -> bool {
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(calls, 0)::bigint FROM jev_call_budget WHERE day = (now() AT TIME ZONE 'utc')::date",
    )
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .unwrap_or(0);
    used < limit
}

async fn record_budget(pool: &PgPool, input_tokens: i64, cost: f64) {
    let _ = sqlx::query(
        "INSERT INTO jev_call_budget (day, calls, input_tokens, cost_usd) \
         VALUES ((now() AT TIME ZONE 'utc')::date, 1, $1, $2) \
         ON CONFLICT (day) DO UPDATE SET \
           calls = jev_call_budget.calls + 1, \
           input_tokens = jev_call_budget.input_tokens + EXCLUDED.input_tokens, \
           cost_usd = jev_call_budget.cost_usd + EXCLUDED.cost_usd",
    )
    .bind(input_tokens)
    .bind(cost)
    .execute(pool)
    .await;
}

async fn persist_selection(
    pool: &PgPool,
    battle_id: Uuid,
    selection: &Selection,
    candidate_scores: &Value,
    jev_answers: Option<&Value>,
) -> Result<(), sqlx::Error> {
    let mut scores = serde_json::Map::new();
    for (id, score) in &selection.claim_scores {
        scores.insert(
            id.to_string(),
            json!({"score": score.score, "confidence": score.confidence}),
        );
    }
    sqlx::query(
        "INSERT INTO battle_leaderboard_selections \
            (battle_id, claim_ids, claim_scores, candidate_scores, method, provider, model, rationale, jev_answers, rbp_p, selected_at, updated_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0.8, $10, now()) \
         ON CONFLICT (battle_id) DO UPDATE SET \
            claim_ids = EXCLUDED.claim_ids, \
            claim_scores = EXCLUDED.claim_scores, \
            candidate_scores = EXCLUDED.candidate_scores, \
            method = EXCLUDED.method, \
            provider = EXCLUDED.provider, \
            model = EXCLUDED.model, \
            rationale = EXCLUDED.rationale, \
            jev_answers = EXCLUDED.jev_answers, \
            rbp_p = EXCLUDED.rbp_p, \
            selected_at = EXCLUDED.selected_at, \
            updated_at = now()",
    )
    .bind(battle_id)
    .bind(&selection.claim_ids)
    .bind(Value::Object(scores))
    .bind(candidate_scores)
    .bind(&selection.method)
    .bind(&selection.provider)
    .bind(&selection.model)
    .bind(&selection.rationale)
    .bind(jev_answers)
    .bind(selection.selected_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// Full rebuild for one Battle. Uses JEV when configured and under
/// budget; otherwise stores the deterministic fallback.
pub async fn rebuild_battle(
    pool: &PgPool,
    http: &reqwest::Client,
    battle_id: Uuid,
) -> Result<Selection, String> {
    let title = battle_title(pool, battle_id).await;
    let slug = battle_slug(pool, battle_id).await;
    let claims = load_battle_claims(pool, battle_id).await;
    let config = JevConfig::from_env();
    let (selection, candidate_scores, answers) =
        select_claims(pool, http, &config, &title, &slug, &claims).await;
    persist_selection(
        pool,
        battle_id,
        &selection,
        &candidate_scores,
        answers.as_ref(),
    )
    .await
    .map_err(|e| e.to_string())?;
    persist_notes(pool, http, battle_id, &claims, &selection).await;
    Ok(selection)
}

async fn battle_slug(pool: &PgPool, battle_id: Uuid) -> String {
    sqlx::query_scalar::<_, Option<String>>("SELECT slug FROM battles WHERE id = $1")
        .bind(battle_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_default()
}

async fn select_claims(
    pool: &PgPool,
    http: &reqwest::Client,
    config: &JevConfig,
    battle_title: &str,
    battle_slug: &str,
    claims: &[LeaderboardClaim],
) -> (Selection, Value, Option<Value>) {
    let fallback = deterministic_selection(claims, battle_title);
    let mut eligible_owned: Vec<LeaderboardClaim> =
        eligible_claims(claims).into_iter().cloned().collect();
    let board = crate::services::battle_leaderboard::board_providers(
        &eligible_owned.iter().collect::<Vec<_>>(),
    );
    for claim in &mut eligible_owned {
        claim.coverage = crate::services::battle_leaderboard::claim_coverage(claim, &board);
    }
    let eligible: Vec<&LeaderboardClaim> = eligible_owned.iter().collect();
    if eligible.is_empty() {
        return (fallback, json!({}), None);
    }
    if !config.is_configured() || !budget_allows(pool, config.daily_limit).await {
        let scores = candidate_score_map(&fallback, claims, battle_title);
        return (fallback, scores, None);
    }

    match jev_score_claims(http, config, battle_title, battle_slug, &eligible).await {
        Ok((answers, usage_tokens, usage_cost, provider, model)) => {
            record_budget(pool, usage_tokens, usage_cost).await;
            tracing::info!(
                provider = %provider,
                model = %model,
                input_tokens = usage_tokens,
                cost_usd = usage_cost,
                claims = eligible.len(),
                "jev.leaderboard.scored"
            );
            let core = crate::services::battle_leaderboard::core_contenders(&eligible);
            let now = Utc::now();
            let mut candidate_scores = serde_json::Map::new();
            let mut scored_claims: Vec<(&LeaderboardClaim, f64)> = Vec::new();
            let mut confidence_by_id = BTreeMap::new();
            for claim in &eligible {
                let key = format!("claim_{}", claim.id);
                let parsed = answers.get(&key).and_then(parse_score_answer).unwrap_or(
                    crate::services::jev_client::ScoreAnswer {
                        score: 0.0,
                        confidence: 0.0,
                    },
                );
                // JEV scores are present: do not hard-drop on the regex relevance floor.
                let score = crate::services::battle_leaderboard::combined_shortlist_score(
                    claim,
                    &core,
                    parsed.score,
                    parsed.confidence,
                    now,
                );
                let leaders = crate::services::battle_leaderboard::core_coverage(claim, &core);
                candidate_scores.insert(
                    claim.id.to_string(),
                    json!({
                        "score": score,
                        "jev_score": parsed.score,
                        "confidence": parsed.confidence,
                        "coverage": claim.coverage,
                        "core_coverage": leaders,
                        "age_days": crate::services::battle_leaderboard::effective_age_days(claim, now).round() as i64,
                        "metric_family": crate::services::battle_leaderboard::metric_family(claim),
                    }),
                );
                confidence_by_id.insert(claim.id, parsed.confidence);
                scored_claims.push((*claim, score));
            }
            scored_claims
                .sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
            let shortlist: Vec<(&LeaderboardClaim, f64)> = scored_claims
                .iter()
                .copied()
                .take(crate::services::battle_leaderboard::SHORTLIST)
                .collect();
            let top = hybrid_top5(http, battle_title, battle_slug, &shortlist, &eligible).await;
            let mut claim_scores = BTreeMap::new();
            let mut claim_ids = Vec::new();
            for (claim, score) in top {
                claim_ids.push(claim.id);
                claim_scores.insert(
                    claim.id,
                    ClaimScore {
                        score,
                        confidence: confidence_by_id.get(&claim.id).copied().unwrap_or(0.0),
                    },
                );
            }
            let rationale = format!(
                "hybrid_jev_kimi_v4: JEV ({provider}/{model}) scored {} eligible Claims, kept a top-{} shortlist, then an anonymized relevance gate and listwise selection chose {} Claims. Freshness and age_days were included. When the listwise model is unavailable, the shortlist is reduced to one Claim per dataset.",
                eligible.len(),
                crate::services::battle_leaderboard::SHORTLIST,
                claim_ids.len()
            );
            (
                Selection {
                    claim_ids,
                    claim_scores,
                    method: "hybrid_jev_kimi_v4".into(),
                    provider: Some(provider),
                    model: Some(model),
                    rationale,
                    selected_at: Utc::now(),
                },
                Value::Object(candidate_scores),
                Some(Value::Object(answers)),
            )
        }
        Err(err) => {
            tracing::warn!(error = %err, "jev.leaderboard.fallback");
            let scores = candidate_score_map(&fallback, claims, battle_title);
            (fallback, scores, None)
        }
    }
}

async fn hybrid_top5<'a>(
    http: &reqwest::Client,
    battle_title: &str,
    battle_slug: &str,
    shortlist: &[(&'a LeaderboardClaim, f64)],
    eligible: &[&LeaderboardClaim],
) -> Vec<(&'a LeaderboardClaim, f64)> {
    let fallback = || crate::services::battle_leaderboard::pick_dataset_unique(shortlist, 5);
    if crate::services::kimi_client::openrouter_key().is_none() || shortlist.is_empty() {
        return fallback();
    }
    let labels = crate::services::battle_leaderboard::provider_label_map(eligible);
    let mut lines = vec![
        format!("Battle Question: {battle_title}"),
        "Candidates:".into(),
    ];
    for (i, (claim, _)) in shortlist.iter().enumerate() {
        let summary = crate::services::battle_leaderboard::anonymized_claim_summary(claim, &labels);
        let title = summary.get("title").and_then(Value::as_str).unwrap_or("");
        let age = crate::services::battle_leaderboard::effective_age_days(claim, Utc::now()).round()
            as i64;
        lines.push(format!(
            "[{}] title: {} | metric: {} | dataset: {} | age_days: {} | verification: {}",
            i + 1,
            title,
            claim.metric,
            claim.dataset.chars().take(120).collect::<String>(),
            age,
            crate::services::battle_leaderboard::verification_status(claim),
        ));
    }
    let gate = crate::services::kimi_client::chat_json(
        http,
        crate::services::kimi_client::KIMI_MODEL,
        crate::services::leaderboard_notes::RELEVANCE_GATE_PROMPT,
        &lines.join("\n"),
        2500,
    )
    .await;
    let mut passing: Vec<(&LeaderboardClaim, f64)> = shortlist.to_vec();
    if let Ok(parsed) = gate {
        let mut rejected = std::collections::HashSet::new();
        if let Some(checks) = parsed.get("checks").and_then(Value::as_array) {
            for check in checks {
                let idx = check.get("idx").and_then(Value::as_u64).unwrap_or(0) as usize;
                let relevant = check
                    .get("relevant")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                if !relevant && idx >= 1 && idx <= shortlist.len() {
                    rejected.insert(shortlist[idx - 1].0.id);
                }
            }
        }
        let kept: Vec<_> = shortlist
            .iter()
            .copied()
            .filter(|(claim, _)| !rejected.contains(&claim.id))
            .collect();
        if kept.len() >= 5 {
            passing = kept;
        }
    }
    let tiers = crate::services::battle_leaderboard::vertical_tiers_text(battle_slug);
    let mut list_lines = vec![
        format!("Battle: {battle_title}"),
        format!("Vertical Importance Tiers: {tiers}"),
        format!("Relevant Shortlist Candidates ({}):", passing.len()),
    ];
    for (i, (claim, _)) in passing.iter().enumerate() {
        let summary = crate::services::battle_leaderboard::anonymized_claim_summary(claim, &labels);
        let title = summary.get("title").and_then(Value::as_str).unwrap_or("");
        let age = crate::services::battle_leaderboard::effective_age_days(claim, Utc::now()).round()
            as i64;
        list_lines.push(format!(
            "[{}] {} | age={}d | n={:?} | CI={} | title: {} | metric: {} | dataset: {}",
            i + 1,
            crate::services::battle_leaderboard::verification_status(claim),
            age,
            claim.sample_n,
            if claim.has_ci { "yes" } else { "no" },
            title,
            claim.metric,
            claim.dataset,
        ));
    }
    let picked = crate::services::kimi_client::chat_json(
        http,
        crate::services::kimi_client::KIMI_MODEL,
        crate::services::leaderboard_notes::LISTWISE_PROMPT,
        &list_lines.join("\n"),
        5000,
    )
    .await;
    let mut chosen = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Ok(parsed) = picked
        && let Some(items) = parsed.get("selected").and_then(Value::as_array)
    {
        for item in items {
            let idx = item.get("idx").and_then(Value::as_u64).unwrap_or(0) as usize;
            if idx >= 1 && idx <= passing.len() && seen.insert(passing[idx - 1].0.id) {
                chosen.push(passing[idx - 1]);
            }
        }
    }
    for item in &passing {
        if chosen.len() >= 5 {
            break;
        }
        if seen.insert(item.0.id) {
            chosen.push(*item);
        }
    }
    if chosen.len() < 5 {
        return fallback();
    }
    chosen.truncate(5);
    chosen
}

async fn persist_notes(
    pool: &PgPool,
    http: &reqwest::Client,
    battle_id: Uuid,
    claims: &[LeaderboardClaim],
    selection: &Selection,
) {
    let names = Vec::new();
    let result = crate::services::battle_leaderboard::rank_providers(claims, selection, &names);
    let payload = crate::services::leaderboard_notes::notes_payload(claims, selection, &result);
    let sig = crate::services::leaderboard_notes::current_meta_sig(claims, selection);
    let previous = sqlx::query_as::<_, (Option<Value>, Option<Value>)>(
        "SELECT notes_json, notes_meta_sig FROM battle_leaderboard_selections WHERE battle_id = $1",
    )
    .bind(battle_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let (prev_notes, prev_sig) = previous.unwrap_or((None, None));
    let bundle = crate::services::leaderboard_notes::generate_notes(
        http,
        &payload,
        prev_notes.as_ref(),
        prev_sig.as_ref(),
        &sig,
    )
    .await;
    let _ = sqlx::query(
        "UPDATE battle_leaderboard_selections \
         SET notes_json = $2, notes_md = $3, notes_meta_sig = $4, updated_at = now() \
         WHERE battle_id = $1",
    )
    .bind(battle_id)
    .bind(&bundle.notes_json)
    .bind(&bundle.notes_md)
    .bind(&bundle.notes_meta_sig)
    .execute(pool)
    .await;
}

fn candidate_score_map(
    selection: &Selection,
    claims: &[LeaderboardClaim],
    battle_title: &str,
) -> Value {
    let mut map = serde_json::Map::new();
    let eligible = eligible_claims(claims);
    let board = crate::services::battle_leaderboard::board_providers(&eligible);
    for claim in eligible {
        let score = selection
            .claim_scores
            .get(&claim.id)
            .map(|s| s.score)
            .unwrap_or_else(|| {
                let core =
                    crate::services::battle_leaderboard::core_contenders(&eligible_claims(claims));
                crate::services::battle_leaderboard::deterministic_claim_score(
                    claim,
                    battle_title,
                    &board,
                    &core,
                )
            });
        map.insert(
            claim.id.to_string(),
            json!({"score": score, "confidence": 0.5}),
        );
    }
    Value::Object(map)
}

async fn jev_score_claims(
    http: &reqwest::Client,
    config: &JevConfig,
    battle_title: &str,
    battle_slug: &str,
    eligible: &[&LeaderboardClaim],
) -> Result<(serde_json::Map<String, Value>, i64, f64, String, String), String> {
    let labels = crate::services::battle_leaderboard::provider_label_map(eligible);
    let summaries: Vec<Value> = eligible
        .iter()
        .map(|c| crate::services::battle_leaderboard::anonymized_claim_summary(c, &labels))
        .collect();
    let core = crate::services::battle_leaderboard::anonymized_core_labels(
        &crate::services::battle_leaderboard::core_contenders(eligible),
        &labels,
    );
    let state = json!({
        "battle_question": battle_title,
        "task": "Score each candidate Claim for whether it should be one of the five Claims that decide this Battle leaderboard.",
        "core_contenders": core,
        "candidates": summaries,
        "age_days_by_claim": eligible.iter().map(|c| json!({
            "id": c.id,
            "age_days": crate::services::battle_leaderboard::effective_age_days(c, Utc::now()).round() as i64,
        })).collect::<Vec<_>>(),
    });
    let mut questions = serde_json::Map::new();
    for claim in eligible {
        let title = crate::services::battle_leaderboard::anonymized_claim_summary(claim, &labels)
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let age_days = crate::services::battle_leaderboard::effective_age_days(claim, Utc::now())
            .round() as i64;
        let q = ScoreQuestion::suitability(format!(
            "Score candidate Claim `{}` ({}) for the Battle `{}`. Reject off-category Claims. Give equal weight to agent-outcome metrics and classic ranking or retrieval metrics. Treat general-purpose and [CORE] verticals as core, and penalize [TIE_BREAKER] niches. Prefer fresher Claims (this Claim is age_days={}), higher sample size, a reported confidence interval, independent verification, and at least 67% core-contender coverage. Provider labels are anonymous. Vertical tiers: {}.",
            claim.id,
            title,
            battle_title,
            age_days,
            crate::services::battle_leaderboard::vertical_tiers_text(battle_slug)
        ));
        questions.insert(
            format!("claim_{}", claim.id),
            serde_json::to_value(q).unwrap(),
        );
    }
    let response = jev_client::decide(http, config, &state, &Value::Object(questions)).await?;
    Ok((
        response.answers,
        response.input_tokens,
        response.cost_usd,
        response.provider.as_str().to_string(),
        response.model,
    ))
}

/// Incremental update after a Claim post / verify / refute / supersede.
/// One cheap JEV call compares the changed Claim against the current
/// top 5. If JEV is unavailable, recompute the deterministic top 5.
pub async fn incremental_update(
    pool: &PgPool,
    http: &reqwest::Client,
    battle_id: Uuid,
    changed_claim_id: Uuid,
) -> Result<bool, String> {
    let title = battle_title(pool, battle_id).await;
    let claims = load_battle_claims(pool, battle_id).await;
    let current = load_selection(pool, battle_id).await;
    let config = JevConfig::from_env();

    let Some(current) = current else {
        rebuild_battle(pool, http, battle_id).await?;
        return Ok(true);
    };

    let eligible_ids: Vec<Uuid> = eligible_claims(&claims).iter().map(|c| c.id).collect();
    let selected_still_eligible = current.claim_ids.iter().all(|id| eligible_ids.contains(id));
    let changed_eligible = eligible_ids.contains(&changed_claim_id);

    if !config.is_configured() || !budget_allows(pool, config.daily_limit).await {
        let next = deterministic_selection(&claims, &title);
        let changed = next.claim_ids != current.claim_ids;
        if changed || !selected_still_eligible {
            persist_selection(
                pool,
                battle_id,
                &next,
                &candidate_score_map(&next, &claims, &title),
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
            return Ok(true);
        }
        return Ok(false);
    }

    let mut slate: Vec<&LeaderboardClaim> = current
        .claim_ids
        .iter()
        .filter_map(|id| claims.iter().find(|c| c.id == *id))
        .collect();
    if changed_eligible
        && !current.claim_ids.contains(&changed_claim_id)
        && let Some(changed) = claims.iter().find(|c| c.id == changed_claim_id)
    {
        slate.push(changed);
    }
    if slate.is_empty() {
        rebuild_battle(pool, http, battle_id).await?;
        return Ok(true);
    }

    let slug = battle_slug(pool, battle_id).await;
    match jev_score_claims(http, &config, &title, &slug, &slate).await {
        Ok((answers, tokens, cost, provider, model)) => {
            record_budget(pool, tokens, cost).await;
            tracing::info!(
                provider = %provider,
                model = %model,
                input_tokens = tokens,
                cost_usd = cost,
                battle_id = %battle_id,
                "jev.leaderboard.incremental"
            );
            let mut scored: Vec<(Uuid, ClaimScore)> = slate
                .iter()
                .map(|c| {
                    let key = format!("claim_{}", c.id);
                    let parsed = answers
                        .get(&key)
                        .and_then(parse_score_answer)
                        .map(|a| ClaimScore {
                            score: normalize_suitability(a.score),
                            confidence: a.confidence,
                        })
                        .unwrap_or(ClaimScore {
                            score: 0.0,
                            confidence: 0.0,
                        });
                    (c.id, parsed)
                })
                .collect();
            scored.sort_by(|a, b| {
                b.1.score
                    .partial_cmp(&a.1.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            let mut next_ids: Vec<Uuid> = scored.iter().take(5).map(|s| s.0).collect();
            // If a selected Claim dropped out of eligibility, fill from
            // stored candidate scores without a second JEV call.
            if next_ids.len() < 5 {
                if let Ok(Some(row)) = sqlx::query_scalar::<_, Value>(
                    "SELECT candidate_scores FROM battle_leaderboard_selections WHERE battle_id = $1",
                )
                .bind(battle_id)
                .fetch_optional(pool)
                .await
                {
                    let mut extras: Vec<(Uuid, f64)> = row
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(k, v)| {
                            let id = Uuid::parse_str(k).ok()?;
                            if next_ids.contains(&id) || !eligible_ids.contains(&id) {
                                return None;
                            }
                            Some((id, v.get("score").and_then(Value::as_f64).unwrap_or(0.0)))
                        })
                        .collect();
                    extras.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                    for (id, _) in extras {
                        if next_ids.len() >= 5 {
                            break;
                        }
                        next_ids.push(id);
                    }
                }
            }
            let changed = next_ids != current.claim_ids || !selected_still_eligible;
            if !changed {
                return Ok(false);
            }
            let mut claim_scores = BTreeMap::new();
            for (id, score) in scored {
                if next_ids.contains(&id) {
                    claim_scores.insert(id, score);
                }
            }
            let selection = Selection {
                claim_ids: next_ids,
                claim_scores,
                method: "jev".into(),
                provider: Some(provider.clone()),
                model: Some(model.clone()),
                rationale: format!(
                    "JEV ({provider}/{model}) compared the changed Claim with the current top 5 and updated the selection."
                ),
                selected_at: Utc::now(),
            };
            persist_selection(
                pool,
                battle_id,
                &selection,
                &Value::Object(answers.clone()),
                Some(&Value::Object(answers)),
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(true)
        }
        Err(err) => {
            tracing::warn!(error = %err, "jev.leaderboard.incremental_fallback");
            let next = deterministic_selection(&claims, &title);
            persist_selection(
                pool,
                battle_id,
                &next,
                &candidate_score_map(&next, &claims, &title),
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
            Ok(true)
        }
    }
}

pub async fn rebuild_all(pool: &PgPool, http: &reqwest::Client) -> (usize, usize) {
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM battles WHERE deleted_at IS NULL ORDER BY created_at")
            .fetch_all(pool)
            .await
            .unwrap_or_default();
    let mut ok = 0usize;
    let mut failed = 0usize;
    for id in ids {
        match rebuild_battle(pool, http, id).await {
            Ok(_) => ok += 1,
            Err(e) => {
                failed += 1;
                tracing::warn!(battle_id = %id, error = %e, "leaderboard rebuild failed");
            }
        }
    }
    (ok, failed)
}

pub async fn startup_rebuild_missing(pool: PgPool, http: reqwest::Client) {
    let jev_ready = crate::services::jev_client::JevConfig::from_env().is_configured();
    let ids: Vec<Uuid> = if jev_ready {
        sqlx::query_scalar(
            "SELECT b.id FROM battles b \
             LEFT JOIN battle_leaderboard_selections s ON s.battle_id = b.id \
             WHERE b.deleted_at IS NULL \
               AND (s.battle_id IS NULL OR s.method = 'deterministic') \
             ORDER BY b.created_at",
        )
        .fetch_all(&pool)
        .await
        .unwrap_or_default()
    } else {
        sqlx::query_scalar(
            "SELECT b.id FROM battles b \
             LEFT JOIN battle_leaderboard_selections s ON s.battle_id = b.id \
             WHERE b.deleted_at IS NULL AND s.battle_id IS NULL \
             ORDER BY b.created_at",
        )
        .fetch_all(&pool)
        .await
        .unwrap_or_default()
    };
    if ids.is_empty() {
        return;
    }
    tracing::info!(
        count = ids.len(),
        "leaderboard startup rebuild of missing selections"
    );
    for id in ids {
        if let Err(e) = rebuild_battle(&pool, &http, id).await {
            tracing::warn!(battle_id = %id, error = %e, "startup leaderboard rebuild failed");
        }
        invalidate_leaderboard_caches();
    }
}

pub fn spawn_incremental(state: crate::AppState, battle_id: Uuid, claim_id: Uuid) {
    tokio::spawn(async move {
        match incremental_update(&state.pool, &state.proxy_http, battle_id, claim_id).await {
            Ok(true) => {
                invalidate_leaderboard_caches();
                crate::routes::og::spawn_warm_battle_og_by_id(&state, battle_id);
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(?e, %battle_id, %claim_id, "incremental leaderboard update failed")
            }
        }
    });
}

pub fn invalidate_leaderboard_caches() {
    crate::web::html_cache::invalidate_all();
    crate::services::intent_pages::invalidate_corpus_cache();
}

/// Rank providers for one Battle using the stored (or deterministic)
/// selection. Used by compare verdicts so they read the same board.
pub async fn ranked_names_for_battle(pool: &PgPool, battle_id: Uuid) -> Vec<(String, u32, String)> {
    let title = battle_title(pool, battle_id).await;
    let claims = load_battle_claims(pool, battle_id).await;
    let selection = selection_for_render(pool, battle_id, &claims, &title).await;
    let result = crate::services::battle_leaderboard::rank_providers(&claims, &selection, &[]);
    result
        .ranked
        .into_iter()
        .map(|r| (r.name, r.rank, r.rank_label))
        .collect()
}

/// Store an externally computed top-5 selection (admin runner) and
/// leave RBP ranking to the next page/OG read.
pub async fn apply_external_selection(
    pool: &PgPool,
    battle_id: Uuid,
    claim_ids: Vec<Uuid>,
    claim_scores: BTreeMap<Uuid, ClaimScore>,
    rationale: String,
    provider: Option<String>,
    model: Option<String>,
) -> Result<Selection, String> {
    if claim_ids.is_empty() {
        return Err("claim_ids must not be empty".into());
    }
    if claim_ids.len() > 5 {
        return Err("at most 5 claim_ids are allowed".into());
    }
    let selection = Selection {
        claim_ids,
        claim_scores,
        method: "external".into(),
        provider,
        model,
        rationale,
        selected_at: Utc::now(),
    };
    persist_selection(pool, battle_id, &selection, &json!({}), None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(selection)
}

/// Preview-only selection override. Active only when
/// `KRAB_LEADERBOARD_PREVIEW_SELECTIONS` points at a JSON object of
/// Battle slug to `{ "picked_ids": [...] }`. Unset in production.
async fn preview_selection_override(
    pool: &PgPool,
    battle_id: Uuid,
    claims: &[LeaderboardClaim],
) -> Option<Selection> {
    let path = std::env::var("KRAB_LEADERBOARD_PREVIEW_SELECTIONS").ok()?;
    if path.trim().is_empty() {
        return None;
    }
    let slug = battle_slug(pool, battle_id).await;
    let raw = std::fs::read_to_string(path).ok()?;
    let parsed: Value = serde_json::from_str(&raw).ok()?;
    let ids = parsed.get(&slug)?.get("picked_ids")?.as_array()?;
    let mut claim_ids = Vec::new();
    let mut claim_scores = BTreeMap::new();
    for id in ids {
        let id = Uuid::parse_str(id.as_str()?).ok()?;
        if claims.iter().any(|c| c.id == id) {
            claim_ids.push(id);
            claim_scores.insert(
                id,
                ClaimScore {
                    score: 1.0,
                    confidence: 1.0,
                },
            );
        }
    }
    if claim_ids.is_empty() {
        return None;
    }
    Some(Selection {
        claim_ids,
        claim_scores,
        method: "preview_override".into(),
        provider: None,
        model: None,
        rationale: "Preview override of the v4 selected Claims.".into(),
        selected_at: Utc::now(),
    })
}

/// Resolve the selection used at render time: stored row if present,
/// otherwise an on-the-fly deterministic selection (no JEV on the GET).
pub async fn selection_for_render(
    pool: &PgPool,
    battle_id: Uuid,
    claims: &[LeaderboardClaim],
    battle_title: &str,
) -> Selection {
    if let Some(preview) = preview_selection_override(pool, battle_id, claims).await {
        return preview;
    }
    if let Some(stored) = load_selection(pool, battle_id).await {
        let eligible: Vec<Uuid> = eligible_claims(claims).iter().map(|c| c.id).collect();
        let still_ok = stored.claim_ids.iter().all(|id| eligible.contains(id));
        let respects_cap = stored.method == "hybrid_jev_kimi_v4"
            || stored.method == "deterministic"
            || crate::services::battle_leaderboard::stored_selection_respects_diversity(
                claims,
                &stored,
                battle_title,
            );
        if still_ok && respects_cap && !stored.claim_ids.is_empty() {
            return stored;
        }
    }
    deterministic_selection(claims, battle_title)
}
