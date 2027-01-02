//! Battle leaderboard: comparable Claim selection + rank-biased precision.
//!
//! Providers are never sorted by raw scores from different Claims.
//! Eligible Claims share a structured leaderboard, are public, not
//! superseded, and not net-refuted. Up to five Claims are selected
//! (JEV when configured, otherwise a deterministic score). Within each
//! selected Claim, providers are ranked on that Claim's own metric and
//! direction. Those ranks are aggregated with rank-biased precision
//! (RBP, p = 0.8), weighted by the selection score. A provider missing
//! from a selected Claim scores 0 for that Claim.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::solution_names::normalize_name;

pub const TOP_CLAIMS: usize = 5;
pub const RBP_P: f64 = 0.8;
const BOOTSTRAP_ROUNDS: usize = 200;

/// Compact Claim view used by selection and RBP. Built from either a
/// DB row or a Battle-page `ClaimCardView`.
#[derive(Debug, Clone)]
pub struct LeaderboardClaim {
    pub id: Uuid,
    pub slug: Option<String>,
    pub title: String,
    pub verify_count: i32,
    pub refute_count: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub visibility: String,
    pub superseded: bool,
    pub metric: String,
    pub metric_unit: Option<String>,
    pub higher_is_better: bool,
    pub dataset: String,
    pub sample_n: Option<f64>,
    pub has_ci: bool,
    pub artifact_url: Option<String>,
    pub cost_usd: Option<f64>,
    pub rows: Vec<LeaderboardContender>,
    /// Fraction of the board's providers measured on this Claim.
    pub coverage: f64,
    /// Optional external benchmark signal, filled by a separate job.
    /// Absent values are ignored during selection.
    pub external_signal_score: Option<f64>,
    pub github_stars: Option<f64>,
    pub arxiv_citations: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct LeaderboardContender {
    pub solution: String,
    pub score: f64,
    pub score_label: String,
    pub notes: String,
    pub cost_label: String,
    pub ci_low: Option<f64>,
    pub ci_high: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimScore {
    pub score: f64,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct Selection {
    pub claim_ids: Vec<Uuid>,
    pub claim_scores: BTreeMap<Uuid, ClaimScore>,
    pub method: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub rationale: String,
    pub selected_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct RankedProvider {
    pub rank: u32,
    pub rank_label: String,
    pub tied: bool,
    pub name: String,
    pub rbp: f64,
    pub rbp_label: String,
    pub ci_low: f64,
    pub ci_high: f64,
    pub ci_label: String,
    pub claims_in_top: u32,
    pub top_claim_count: u32,
    pub verify_count: i64,
    pub cost_label: String,
}

#[derive(Debug, Clone)]
pub struct LeaderboardResult {
    pub ranked: Vec<RankedProvider>,
    pub also_measured: Vec<RankedProvider>,
    pub answer: String,
    pub selected: Vec<SelectedClaimLink>,
    pub method_note: String,
}

#[derive(Debug, Clone)]
pub struct SelectedClaimLink {
    pub id: Uuid,
    pub title: String,
    pub href: String,
}

/// One selected Claim as a matrix column.
#[derive(Debug, Clone)]
pub struct MatrixColumn {
    pub id: Uuid,
    pub href: String,
    pub title: String,
    pub header: String,
    pub short_name: String,
    pub metric_label: String,
    pub direction: String,
    pub higher_is_better: bool,
    pub sample_label: String,
    pub date_label: String,
    pub rationale: String,
}

/// One provider × Claim cell.
#[derive(Debug, Clone)]
pub struct MatrixCell {
    pub present: bool,
    pub value_label: String,
    pub rank: u32,
    pub rank_label: String,
    pub is_best: bool,
    pub bar_pct: u8,
    pub sort_rank: u32,
    pub tooltip: String,
    pub ci_label: String,
}

/// Visual band for a rank inside one benchmark. Shared by the page
/// heatmap, the mobile rank strip, and the 3×3 card.
pub fn rank_tone(present: bool, rank: u32) -> &'static str {
    if !present || rank == 0 {
        "absent"
    } else if rank == 1 {
        "best"
    } else if rank <= 3 {
        "strong"
    } else if rank <= 6 {
        "mid"
    } else {
        "dim"
    }
}

/// One provider row of the combined leaderboard matrix.
#[derive(Debug, Clone)]
pub struct MatrixRow {
    pub rank: u32,
    pub rank_label: String,
    pub tied: bool,
    pub name: String,
    pub rbp: f64,
    pub rbp_label: String,
    pub rbp_bar_pct: u8,
    pub ci_low_pct: u8,
    pub ci_high_pct: u8,
    pub ci_label: String,
    pub in_top_label: String,
    pub cells: Vec<MatrixCell>,
}

#[derive(Debug, Clone, Default)]
pub struct LeaderboardMatrix {
    pub columns: Vec<MatrixColumn>,
    pub rows: Vec<MatrixRow>,
}

pub fn is_public_visibility(visibility: &str) -> bool {
    visibility.is_empty() || visibility == "public" || visibility == "adopted"
}

/// Deterministic prefilter: public, not superseded, not net-refuted,
/// structured leaderboard with at least two scored contenders.
pub fn eligible_claims(claims: &[LeaderboardClaim]) -> Vec<&LeaderboardClaim> {
    claims
        .iter()
        .filter(|c| {
            !c.superseded
                && is_public_visibility(&c.visibility)
                && c.refute_count <= c.verify_count
                && scored_contender_count(c) >= 2
        })
        .collect()
}

fn scored_contender_count(claim: &LeaderboardClaim) -> usize {
    claim
        .rows
        .iter()
        .filter(|r| r.score.is_finite() && !normalize_name(&r.solution).is_empty())
        .count()
}

/// Providers that show up on at least two eligible Claims, or the
/// most frequent providers when the Battle is still small.
pub fn board_providers(claims: &[&LeaderboardClaim]) -> HashSet<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for claim in claims {
        let mut seen = HashSet::new();
        for row in &claim.rows {
            let key = contender_key(&row.solution);
            if key.is_empty() || !seen.insert(key.clone()) {
                continue;
            }
            *counts.entry(key).or_default() += 1;
        }
    }
    let mut names: Vec<(String, usize)> = counts.into_iter().collect();
    names.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let frequent: HashSet<String> = names
        .iter()
        .filter(|(_, n)| *n >= 2)
        .map(|(name, _)| name.clone())
        .collect();
    if frequent.len() >= 3 {
        frequent
    } else {
        names.into_iter().take(10).map(|(name, _)| name).collect()
    }
}

/// Share of the board's providers that this Claim actually measured.
pub fn claim_coverage(claim: &LeaderboardClaim, board: &HashSet<String>) -> f64 {
    if board.is_empty() {
        return 1.0;
    }
    let hit = board
        .iter()
        .filter(|name| claim_covers(claim, name))
        .count();
    hit as f64 / board.len() as f64
}

fn contender_key(name: &str) -> String {
    crate::services::intent_pages::vendor_identity(name)
}

fn keys_match(provider: &str, core: &str) -> bool {
    provider == core
        || provider.starts_with(&format!("{core} "))
        || core.starts_with(&format!("{provider} "))
}

fn claim_covers(claim: &LeaderboardClaim, core: &str) -> bool {
    claim
        .rows
        .iter()
        .any(|r| r.score.is_finite() && keys_match(&contender_key(&r.solution), core))
}

/// The Battle's core contenders: the six providers that appear on the
/// most eligible Claims. Product SKUs collapse to one vendor key.
pub fn core_contenders(claims: &[&LeaderboardClaim]) -> Vec<String> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for claim in claims {
        let mut seen = HashSet::new();
        for row in &claim.rows {
            if !row.score.is_finite() {
                continue;
            }
            let key = contender_key(&row.solution);
            if key.is_empty() || !seen.insert(key.clone()) {
                continue;
            }
            *counts.entry(key).or_default() += 1;
        }
    }
    let mut names: Vec<(String, usize)> = counts.into_iter().collect();
    names.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    names.into_iter().take(6).map(|(name, _)| name).collect()
}

/// Share of the core contenders this Claim actually measured.
pub fn core_coverage(claim: &LeaderboardClaim, core: &[String]) -> f64 {
    if core.is_empty() {
        return 1.0;
    }
    let hit = core.iter().filter(|name| claim_covers(claim, name)).count();
    hit as f64 / core.len() as f64
}

/// Coarse metric family used to keep the selected set diverse.
pub fn metric_family(claim: &LeaderboardClaim) -> &'static str {
    let hay = format!("{} {} {}", claim.metric, claim.title, claim.dataset).to_ascii_lowercase();
    if hay.contains("ndcg") || hay.contains("mrr") || hay.contains("relevance") {
        "search_relevance"
    } else if hay.contains("surprisal") || hay.contains("entropy") || hay.contains("bits") {
        "surprisal"
    } else if hay.contains("fresh") {
        "freshness"
    } else if hay.contains("latency") || hay.contains("p50") || hay.contains("elapsed_ms") {
        "latency"
    } else if hay.contains("cost") || hay.contains("token") || hay.contains("price") {
        "cost"
    } else if hay.contains("answer")
        || hay.contains("accuracy")
        || hay.contains("recall")
        || hay.contains("hit@")
    {
        "answer_quality"
    } else if hay.contains("usable")
        || hay.contains("working")
        || hay.contains("success")
        || hay.contains("pass")
        || hay.contains("fidelity")
        || hay.contains("fetch")
        || hay.contains("extract")
    {
        "fetch_quality"
    } else {
        "other"
    }
}

fn dataset_key(claim: &LeaderboardClaim) -> String {
    let raw = if claim.dataset.trim().is_empty() {
        claim.metric.as_str()
    } else {
        claim.dataset.as_str()
    };
    raw.chars()
        .flat_map(|c| c.to_lowercase())
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .take(48)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// How directly this Claim measures the Battle question.
pub fn question_relevance(claim: &LeaderboardClaim, battle_title: &str) -> f64 {
    let title = battle_title.to_ascii_lowercase();
    let family = metric_family(claim);
    let asks_latency = title.contains("latency") || title.contains("fastest");
    let asks_fresh = title.contains("fresh");
    let fetch = title.contains("fetch");
    let search =
        !fetch && (title.contains("search") || title.contains("access") || title.contains("web"));
    match family {
        "search_relevance" | "answer_quality" if search => 1.0,
        "fetch_quality" if fetch => 1.0,
        "answer_quality" if fetch => 0.7,
        "latency" if asks_latency => 0.85,
        "freshness" if asks_fresh => 0.75,
        "latency" | "freshness" | "surprisal" | "cost" => 0.12,
        "search_relevance" | "answer_quality" => 0.55,
        "fetch_quality" => 0.4,
        _ => 0.28,
    }
}

fn external_bonus(claim: &LeaderboardClaim) -> f64 {
    let mut bonus = 0.0;
    if let Some(score) = claim.external_signal_score.filter(|v| v.is_finite()) {
        bonus += score.clamp(0.0, 1.0) * 2.0;
    }
    if let Some(stars) = claim.github_stars.filter(|v| v.is_finite() && *v > 0.0) {
        bonus += stars.ln_1p() * 0.15;
    }
    if let Some(cites) = claim.arxiv_citations.filter(|v| v.is_finite() && *v > 0.0) {
        bonus += cites.ln_1p() * 0.15;
    }
    bonus
}

/// Deterministic fallback when JEV is unavailable or over budget.
/// Higher is better. Uses question relevance, core-contender coverage,
/// verification, sample size, CI presence, recency, and reproducibility.
pub fn deterministic_claim_score(
    claim: &LeaderboardClaim,
    battle_title: &str,
    board: &HashSet<String>,
    core: &[String],
) -> f64 {
    let mut score = 0.0;
    score += question_relevance(claim, battle_title) * 6.0;
    score += relevance(claim, battle_title) * 1.5;
    if claim.verify_count > 0 {
        score += 2.0 + (claim.verify_count as f64).ln_1p();
    }
    if let Some(n) = claim.sample_n {
        score += n.max(1.0).ln_1p();
    }
    if claim.has_ci {
        score += 1.0;
    }
    let coverage = claim_coverage(claim, board);
    let leaders = core_coverage(claim, core);
    score += coverage * 2.0;
    score += leaders * 5.0;
    if coverage < 0.5 || leaders < 0.70 {
        score *= 0.25;
    }
    score += (scored_contender_count(claim) as f64).ln_1p();
    if claim.artifact_url.as_deref().is_some_and(|u| !u.is_empty()) {
        score += 0.75;
    }
    if claim
        .cost_usd
        .is_some_and(|c| c.is_finite() && c > 0.0 && c < 10_000.0)
    {
        score += 0.25;
    }
    let age_days = (Utc::now() - claim.updated_at).num_days().max(0) as f64;
    score += 1.0 / (1.0 + age_days / 30.0);
    score += external_bonus(claim);
    score
}

fn relevance(claim: &LeaderboardClaim, battle_title: &str) -> f64 {
    let hay = format!(
        "{} {} {}",
        claim.title.to_ascii_lowercase(),
        claim.metric.to_ascii_lowercase(),
        claim.dataset.to_ascii_lowercase()
    );
    let tokens: Vec<&str> = battle_title
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() > 3)
        .collect();
    if tokens.is_empty() {
        return 0.5;
    }
    let hits = tokens
        .iter()
        .filter(|t| hay.contains(&t.to_ascii_lowercase()))
        .count();
    hits as f64 / tokens.len() as f64
}

/// Claims that cover at least 70% of the core contenders. If that
/// leaves too few Claims, fall back to 50% so the board can still fill.
pub fn selection_pool<'a>(
    eligible: &[&'a LeaderboardClaim],
    core: &[String],
) -> Vec<&'a LeaderboardClaim> {
    selection_pool_for(eligible, core, "")
}

pub fn selection_pool_for<'a>(
    eligible: &[&'a LeaderboardClaim],
    core: &[String],
    battle_title: &str,
) -> Vec<&'a LeaderboardClaim> {
    let relevant = |claim: &LeaderboardClaim, floor: f64| {
        battle_title.is_empty() || question_relevance(claim, battle_title) >= floor
    };
    let strong: Vec<&LeaderboardClaim> = eligible
        .iter()
        .copied()
        .filter(|c| core_coverage(c, core) >= 0.70 && relevant(c, 0.5))
        .collect();
    if strong.len() >= 3 {
        return strong;
    }
    let relaxed: Vec<&LeaderboardClaim> = eligible
        .iter()
        .copied()
        .filter(|c| core_coverage(c, core) >= 0.50 && relevant(c, 0.3))
        .collect();
    if relaxed.is_empty() {
        eligible.to_vec()
    } else {
        relaxed
    }
}

/// Pick up to five Claims, preferring one Claim per metric family and
/// dataset, and allowing a second only when the board would otherwise
/// stay short.
pub fn pick_diverse(
    mut scored: Vec<(&LeaderboardClaim, f64)>,
    limit: usize,
) -> Vec<(&LeaderboardClaim, f64)> {
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.updated_at.cmp(&a.0.updated_at))
    });
    let mut picked: Vec<(&LeaderboardClaim, f64)> = Vec::new();
    for max_per_family in [1usize, 2usize] {
        for (claim, score) in &scored {
            if picked.len() >= limit {
                break;
            }
            if picked.iter().any(|(c, _)| c.id == claim.id) {
                continue;
            }
            let family = metric_family(claim);
            let dataset = dataset_key(claim);
            let family_n = picked
                .iter()
                .filter(|(c, _)| metric_family(c) == family)
                .count();
            let dataset_n = picked
                .iter()
                .filter(|(c, _)| dataset_key(c) == dataset && !dataset.is_empty())
                .count();
            if family_n >= max_per_family || dataset_n >= max_per_family {
                continue;
            }
            picked.push((*claim, *score));
        }
    }
    // If diversity left the board short, fill from the next relevant Claims.
    for (claim, score) in &scored {
        if picked.len() >= limit {
            break;
        }
        if picked.iter().any(|(c, _)| c.id == claim.id) {
            continue;
        }
        picked.push((*claim, *score));
    }
    picked
}

pub fn deterministic_selection(claims: &[LeaderboardClaim], battle_title: &str) -> Selection {
    let eligible = eligible_claims(claims);
    let board = board_providers(&eligible);
    let core = core_contenders(&eligible);
    let pool = selection_pool_for(&eligible, &core, battle_title);
    let scored: Vec<(&LeaderboardClaim, f64)> = pool
        .into_iter()
        .map(|c| (c, deterministic_claim_score(c, battle_title, &board, &core)))
        .collect();
    let picked = pick_diverse(scored, TOP_CLAIMS);
    let mut claim_scores = BTreeMap::new();
    let mut claim_ids = Vec::new();
    let max = picked.first().map(|s| s.1).unwrap_or(1.0).max(1e-9);
    for (claim, raw) in picked {
        claim_ids.push(claim.id);
        claim_scores.insert(
            claim.id,
            ClaimScore {
                score: (raw / max).clamp(0.05, 1.0),
                confidence: 0.5,
            },
        );
    }
    let rationale = if claim_ids.is_empty() {
        "No eligible Claims with a structured leaderboard.".to_string()
    } else {
        format!(
            "Deterministic fallback selected {} Claim{} that measure the Battle question, cover the core contenders, and avoid repeating one metric family or dataset.",
            claim_ids.len(),
            if claim_ids.len() == 1 { "" } else { "s" }
        )
    };
    Selection {
        claim_ids,
        claim_scores,
        method: "deterministic".into(),
        provider: None,
        model: None,
        rationale,
        selected_at: Utc::now(),
    }
}

pub fn compact_claim_summary(claim: &LeaderboardClaim) -> serde_json::Value {
    serde_json::json!({
        "id": claim.id,
        "title": claim.title,
        "metric": claim.metric,
        "metric_unit": claim.metric_unit,
        "higher_is_better": claim.higher_is_better,
        "dataset": truncate(&claim.dataset, 180),
        "sample_n": claim.sample_n,
        "has_ci": claim.has_ci,
        "verify_count": claim.verify_count,
        "refute_count": claim.refute_count,
        "contenders": scored_contender_count(claim),
        "coverage": (claim.coverage * 100.0).round() / 100.0,
        "metric_family": metric_family(claim),
        "external_signal_score": claim.external_signal_score,
        "github_stars": claim.github_stars,
        "arxiv_citations": claim.arxiv_citations,
        "updated_at": claim.updated_at.to_rfc3339(),
        "has_artifact": claim.artifact_url.as_deref().is_some_and(|u| !u.is_empty()),
        "cost_usd": claim.cost_usd,
        "superseded": claim.superseded,
    })
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>() + "…"
    }
}

/// Rank providers by RBP across the selected Claims.
pub fn rank_providers(
    claims: &[LeaderboardClaim],
    selection: &Selection,
    provider_names: &[(String, Vec<String>)],
) -> LeaderboardResult {
    let selected: Vec<&LeaderboardClaim> = selection
        .claim_ids
        .iter()
        .filter_map(|id| claims.iter().find(|c| c.id == *id))
        .collect();
    let selected_links: Vec<SelectedClaimLink> = selected
        .iter()
        .map(|c| SelectedClaimLink {
            id: c.id,
            title: c.title.clone(),
            href: format!(
                "/claims/{}",
                c.slug.clone().unwrap_or_else(|| c.id.to_string())
            ),
        })
        .collect();
    let top_n = selected.len() as u32;
    if selected.is_empty() {
        return LeaderboardResult {
            ranked: Vec::new(),
            also_measured: Vec::new(),
            answer: "No structured leaderboard yet.".into(),
            selected: selected_links,
            method_note: method_note(selection, 0),
        };
    }

    let weights: Vec<f64> = selected
        .iter()
        .map(|c| {
            selection
                .claim_scores
                .get(&c.id)
                .map(|s| s.score.max(0.05))
                .unwrap_or(1.0)
        })
        .collect();
    let weight_sum: f64 = weights.iter().sum::<f64>().max(1e-9);

    let mut names: Vec<(String, Vec<String>)> = provider_names.to_vec();
    if names.is_empty() {
        let mut seen = HashSet::new();
        for claim in claims {
            for row in &claim.rows {
                let key = normalize_name(&row.solution);
                if key.is_empty() || !seen.insert(key.clone()) {
                    continue;
                }
                names.push((row.solution.clone(), vec![row.solution.clone()]));
            }
        }
    }

    let mut scored: Vec<RankedProvider> = names
        .iter()
        .map(|(name, variants)| {
            let rbp = rbp_score(name, variants, &selected, &weights, weight_sum, RBP_P);
            let (claims_in_top, verify_count, cost_label) = coverage(name, variants, &selected);
            RankedProvider {
                rank: 0,
                rank_label: String::new(),
                tied: false,
                name: name.clone(),
                rbp,
                rbp_label: format!("{rbp:.3}"),
                ci_low: rbp,
                ci_high: rbp,
                ci_label: "—".into(),
                claims_in_top,
                top_claim_count: top_n,
                verify_count,
                cost_label,
            }
        })
        .collect();

    apply_bootstrap_ci(&mut scored, &selected, &weights, names.as_slice());
    scored.sort_by(|a, b| {
        b.rbp
            .partial_cmp(&a.rbp)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.claims_in_top.cmp(&a.claims_in_top))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut ranked = Vec::new();
    let mut also = Vec::new();
    for row in scored {
        if row.claims_in_top == 0 {
            also.push(row);
        } else {
            ranked.push(row);
        }
    }
    assign_tie_ranks(&mut ranked);
    for (i, row) in also.iter_mut().enumerate() {
        row.rank = (ranked.len() + i + 1) as u32;
        row.rank_label = "—".into();
    }

    let answer = answer_sentence(&ranked, top_n);
    LeaderboardResult {
        ranked,
        also_measured: also,
        answer,
        selected: selected_links,
        method_note: method_note(selection, top_n),
    }
}

/// Combined provider × selected-Claim matrix. Top `max_rows` ranked
/// providers; one column per selected Claim. Raw scores stay inside
/// their own Claim — the overall order is still RBP.
pub fn build_matrix(
    claims: &[LeaderboardClaim],
    selection: &Selection,
    result: &LeaderboardResult,
    provider_names: &[(String, Vec<String>)],
    max_rows: usize,
) -> LeaderboardMatrix {
    let selected: Vec<&LeaderboardClaim> = selection
        .claim_ids
        .iter()
        .filter_map(|id| claims.iter().find(|c| c.id == *id))
        .collect();
    if selected.is_empty() || result.ranked.is_empty() {
        return LeaderboardMatrix::default();
    }

    let columns: Vec<MatrixColumn> = selected
        .iter()
        .map(|claim| {
            let score = selection.claim_scores.get(&claim.id);
            MatrixColumn {
                id: claim.id,
                href: format!(
                    "/claims/{}",
                    claim.slug.clone().unwrap_or_else(|| claim.id.to_string())
                ),
                title: claim.title.clone(),
                header: column_header(claim),
                short_name: short_benchmark_name(claim),
                metric_label: if claim.metric.trim().is_empty() {
                    claim.title.clone()
                } else {
                    claim.metric.clone()
                },
                direction: if claim.higher_is_better {
                    "↑".into()
                } else {
                    "↓".into()
                },
                higher_is_better: claim.higher_is_better,
                sample_label: sample_label(claim),
                date_label: claim.updated_at.format("%b %-d, %Y").to_string(),
                rationale: claim_rationale(selection, score),
            }
        })
        .collect();

    let max_rbp = result
        .ranked
        .iter()
        .map(|r| r.rbp)
        .fold(0.0_f64, f64::max)
        .max(1e-9);
    let max_ci = result
        .ranked
        .iter()
        .map(|r| r.ci_high)
        .fold(max_rbp, f64::max)
        .max(1e-9);

    let rows = result
        .ranked
        .iter()
        .take(max_rows)
        .map(|provider| {
            let variants = provider_names
                .iter()
                .find(|(name, _)| name == &provider.name)
                .map(|(_, v)| v.as_slice())
                .unwrap_or(&[]);
            let cells = selected
                .iter()
                .map(|claim| cell_for(provider, variants, claim))
                .collect();
            MatrixRow {
                rank: provider.rank,
                rank_label: provider.rank_label.clone(),
                tied: provider.tied,
                name: provider.name.clone(),
                rbp: provider.rbp,
                rbp_label: provider.rbp_label.clone(),
                rbp_bar_pct: pct_of(provider.rbp, max_rbp),
                ci_low_pct: pct_of(provider.ci_low, max_ci),
                ci_high_pct: pct_of(provider.ci_high, max_ci),
                ci_label: provider.ci_label.clone(),
                in_top_label: format!("{}/{}", provider.claims_in_top, provider.top_claim_count),
                cells,
            }
        })
        .collect();

    LeaderboardMatrix { columns, rows }
}

fn cell_for(
    provider: &RankedProvider,
    variants: &[String],
    claim: &LeaderboardClaim,
) -> MatrixCell {
    let Some(row) = provider_row(&provider.name, variants, claim) else {
        return MatrixCell {
            present: false,
            value_label: "—".into(),
            rank: 0,
            rank_label: "—".into(),
            is_best: false,
            bar_pct: 0,
            sort_rank: 9999,
            tooltip: format!("Not measured on {}", claim.title),
            ci_label: String::new(),
        };
    };
    let ranks = claim_ranks(claim);
    let rank = ranks
        .get(&normalize_name(&row.solution))
        .copied()
        .unwrap_or(0);
    let value_label = crate::services::format_metric::format_metric_compact(
        row.score,
        claim.metric_unit.as_deref(),
        Some(claim.metric.as_str()).filter(|s| !s.is_empty()),
    );
    let mut tip = format!("{} · {}", value_label, claim.title);
    if let Some(n) = claim.sample_n {
        tip.push_str(&format!(" · n={}", trim_num(n)));
    }
    let ci_label = match (row.ci_low, row.ci_high) {
        (Some(lo), Some(hi)) => format!("[{}, {}]", trim_num(lo), trim_num(hi)),
        _ => String::new(),
    };
    if !ci_label.is_empty() {
        tip.push_str(&format!(" · CI {ci_label}"));
    }
    tip.push_str(&format!(" · {}", claim.updated_at.format("%b %-d, %Y")));
    MatrixCell {
        present: true,
        value_label,
        rank,
        rank_label: if rank == 0 {
            "—".into()
        } else {
            rank.to_string()
        },
        is_best: rank == 1,
        bar_pct: column_bar_pct(row.score, claim),
        sort_rank: if rank == 0 { 9999 } else { rank },
        tooltip: tip,
        ci_label,
    }
}

fn column_bar_pct(score: f64, claim: &LeaderboardClaim) -> u8 {
    let scores: Vec<f64> = claim
        .rows
        .iter()
        .map(|r| r.score)
        .filter(|s| s.is_finite())
        .collect();
    if scores.is_empty() {
        return 0;
    }
    let min = scores.iter().copied().fold(f64::INFINITY, f64::min);
    let max = scores.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if (max - min).abs() < 1e-12 {
        return 100;
    }
    let t = if claim.higher_is_better {
        (score - min) / (max - min)
    } else {
        (max - score) / (max - min)
    };
    ((t.clamp(0.0, 1.0) * 100.0).round() as u8).max(8)
}

fn pct_of(value: f64, max: f64) -> u8 {
    ((value / max).clamp(0.0, 1.0) * 100.0).round() as u8
}

pub fn column_header(claim: &LeaderboardClaim) -> String {
    let arrow = if claim.higher_is_better { "↑" } else { "↓" };
    format!("{} {}", short_benchmark_name(claim), arrow)
}

pub fn short_benchmark_name(claim: &LeaderboardClaim) -> String {
    let hay = format!(
        "{} {} {}",
        claim.metric,
        claim.title,
        claim.metric_unit.as_deref().unwrap_or("")
    )
    .to_ascii_lowercase();
    let mapped = if hay.contains("ndcg@10") || hay.contains("ndcg 10") {
        "nDCG@10 relevance"
    } else if hay.contains("ndcg") {
        "nDCG@5 relevance"
    } else if hay.contains("boilerplate") || hay.contains("marker") {
        "Boilerplate marks"
    } else if hay.contains("surprisal") || hay.contains("bits") {
        "Answer quality bits"
    } else if hay.contains("answer-rate") || hay.contains("answer rate gap") || hay.contains("gap")
    {
        "Answer-rate gap"
    } else if hay.contains("fresh") {
        "Freshness"
    } else if hay.contains("top-5")
        || hay.contains("top 5")
        || hay.contains("answer presence")
        || hay.contains("hit@5")
    {
        "Answer in top 5"
    } else if hay.contains("latency") || hay.contains("p50") {
        "p50 latency"
    } else if hay.contains("strict") && hay.contains("pass") {
        "Strict pass rate"
    } else if hay.contains("working-response") || hay.contains("working response") {
        "Working response"
    } else if hay.contains("in-budget") || hay.contains("in budget") {
        "In-budget rate"
    } else if hay.contains("pass rate") || hay.contains("access rate") || hay.contains("success") {
        "Success rate"
    } else if hay.contains("recall") {
        "Recall"
    } else if hay.contains("accuracy") {
        "Accuracy"
    } else {
        ""
    };
    let mut name = if mapped.is_empty() {
        fit_label(&claim.metric)
    } else {
        mapped.to_string()
    };
    if name.is_empty() {
        name = fit_label(claim.title.trim_start_matches('#').trim());
    }
    if mapped.is_empty() {
        let unit = short_unit(claim.metric_unit.as_deref());
        if !unit.is_empty()
            && !name
                .to_ascii_lowercase()
                .contains(&unit.to_ascii_lowercase())
            && name.chars().count() + unit.chars().count() < 22
        {
            name = format!("{name} {unit}");
        }
    }
    name
}

fn short_unit(unit: Option<&str>) -> String {
    let Some(unit) = unit.map(str::trim).filter(|u| !u.is_empty()) else {
        return String::new();
    };
    let lower = unit.to_ascii_lowercase();
    if lower == "%" || lower == "percent" {
        return "%".into();
    }
    if lower == "ms" {
        return "ms".into();
    }
    String::new()
}

fn fit_label(raw: &str) -> String {
    let mut text = raw.trim().trim_start_matches('#').trim().to_string();
    if text.contains('_') {
        text = humanize_metric(&text);
    }
    for sep in [':', '(', ',', ';'] {
        if let Some((head, _)) = text.split_once(sep) {
            let head = head.trim();
            if head.chars().count() >= 3 {
                text = head.to_string();
                break;
            }
        }
    }
    let stop = [
        "the", "a", "an", "of", "for", "from", "with", "and", "or", "to", "in", "on", "at",
    ];
    let mut words: Vec<&str> = text
        .split_whitespace()
        .filter(|w| {
            let lower = w.to_ascii_lowercase();
            !stop.contains(&lower.as_str())
                && !lower
                    .chars()
                    .all(|c| c.is_ascii_digit() || c == '.' || c == '%')
        })
        .collect();
    while words.len() > 1 && words.join(" ").chars().count() > 22 {
        words.pop();
    }
    let mut label = words.join(" ");
    if label.chars().count() > 22 {
        label = label.chars().take(22).collect();
    }
    label
}

fn humanize_metric(metric: &str) -> String {
    let trimmed = metric.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    trimmed
        .split(['_', '-'])
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn sample_label(claim: &LeaderboardClaim) -> String {
    match claim.sample_n {
        Some(n) => format!("n={}", trim_num(n)),
        None => String::new(),
    }
}

fn claim_rationale(selection: &Selection, score: Option<&ClaimScore>) -> String {
    let method = if selection.method == "jev" {
        "JEV"
    } else {
        "selection"
    };
    match score {
        Some(s) => format!(
            "{method} score {:.2} · confidence {:.2}. {}",
            s.score, s.confidence, selection.rationale
        ),
        None => selection.rationale.clone(),
    }
}

fn trim_num(n: f64) -> String {
    if (n - n.round()).abs() < 1e-9 {
        format!("{}", n.round() as i64)
    } else {
        format!("{n:.3}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

fn method_note(selection: &Selection, top_n: u32) -> String {
    format!(
        "Leaderboard based on {top_n} selected Claim{} using rank-biased precision (p = {RBP_P}). Inside each Claim, overlapping confidence intervals share a rank; a missing interval uses a Wilson range when the score is a rate with a known n. Providers share first place only when their RBP is within 10% of the leader. Claims that measure fewer than half of the board's providers rank lower in selection. {}",
        if top_n == 1 { "" } else { "s" },
        selection.rationale
    )
}

fn rbp_score(
    name: &str,
    variants: &[String],
    selected: &[&LeaderboardClaim],
    weights: &[f64],
    weight_sum: f64,
    p: f64,
) -> f64 {
    let mut total = 0.0;
    for (claim, weight) in selected.iter().zip(weights.iter()) {
        if let Some(rank) = provider_rank_in_claim(name, variants, claim) {
            let rbp_term = (1.0 - p) * p.powi(rank as i32 - 1);
            total += weight * rbp_term;
        }
    }
    total / weight_sum
}

fn coverage(name: &str, variants: &[String], selected: &[&LeaderboardClaim]) -> (u32, i64, String) {
    let mut claims_in_top = 0u32;
    let mut verify_count = 0i64;
    let mut cost_label = String::new();
    for claim in selected {
        if provider_row(name, variants, claim).is_some() {
            claims_in_top += 1;
            verify_count += claim.verify_count as i64;
            if cost_label.is_empty()
                && let Some(row) = provider_row(name, variants, claim)
                && !row.cost_label.is_empty()
            {
                cost_label = row.cost_label.clone();
            }
        }
    }
    (claims_in_top, verify_count, cost_label)
}

fn provider_row<'a>(
    name: &str,
    variants: &[String],
    claim: &'a LeaderboardClaim,
) -> Option<&'a LeaderboardContender> {
    claim.rows.iter().find(|r| {
        r.solution.eq_ignore_ascii_case(name)
            || variants.iter().any(|v| v.eq_ignore_ascii_case(&r.solution))
            || normalize_name(&r.solution) == normalize_name(name)
    })
}

fn provider_rank_in_claim(
    name: &str,
    variants: &[String],
    claim: &LeaderboardClaim,
) -> Option<u32> {
    let row = provider_row(name, variants, claim)?;
    if !row.score.is_finite() {
        return None;
    }
    let ranks = claim_ranks(claim);
    ranks.get(&normalize_name(&row.solution)).copied()
}

/// Dense ranks on the Claim's own metric. Overlapping CIs share a rank.
pub fn claim_ranks(claim: &LeaderboardClaim) -> HashMap<String, u32> {
    let mut rows: Vec<&LeaderboardContender> = claim
        .rows
        .iter()
        .filter(|r| r.score.is_finite() && !normalize_name(&r.solution).is_empty())
        .collect();
    rows.sort_by(|a, b| {
        let ord = a
            .score
            .partial_cmp(&b.score)
            .unwrap_or(std::cmp::Ordering::Equal);
        if claim.higher_is_better {
            ord.reverse()
        } else {
            ord
        }
    });
    let mut ranks = HashMap::new();
    let mut i = 0usize;
    while i < rows.len() {
        let mut j = i;
        while j + 1 < rows.len() && tied_on_claim(rows[i], rows[j + 1], claim.higher_is_better) {
            j += 1;
        }
        let rank = (i as u32) + 1;
        for row in &rows[i..=j] {
            ranks.insert(normalize_name(&row.solution), rank);
        }
        i = j + 1;
    }
    ranks
}

fn tied_on_claim(a: &LeaderboardContender, b: &LeaderboardContender, _higher: bool) -> bool {
    if (a.score - b.score).abs() < 1e-12 {
        return true;
    }
    match (a.ci_low, a.ci_high, b.ci_low, b.ci_high) {
        (Some(alo), Some(ahi), Some(blo), Some(bhi)) => alo <= bhi && blo <= ahi,
        _ => false,
    }
}

/// Fill a missing row interval with a Wilson 95% range when the score
/// is a rate and the Claim has a sample size.
pub fn fill_missing_cis(
    rows: &mut [LeaderboardContender],
    sample_n: Option<f64>,
    unit: Option<&str>,
    metric: &str,
) {
    let Some(n) = sample_n.filter(|n| *n >= 1.0) else {
        return;
    };
    if !looks_like_rate(unit, metric, rows) {
        return;
    }
    let percent_scale = rows.iter().any(|r| r.score > 1.0);
    for row in rows.iter_mut() {
        if row.ci_low.is_some() && row.ci_high.is_some() {
            continue;
        }
        let phat = if percent_scale {
            (row.score / 100.0).clamp(0.0, 1.0)
        } else {
            row.score.clamp(0.0, 1.0)
        };
        let (mut lo, mut hi) = wilson_interval(phat, n);
        if percent_scale {
            lo *= 100.0;
            hi *= 100.0;
        }
        row.ci_low = Some(lo);
        row.ci_high = Some(hi);
    }
}

fn looks_like_rate(unit: Option<&str>, metric: &str, rows: &[LeaderboardContender]) -> bool {
    let hay = format!("{} {}", unit.unwrap_or(""), metric).to_ascii_lowercase();
    if hay.contains('%')
        || hay.contains("percent")
        || hay.contains("rate")
        || hay.contains("accuracy")
        || hay.contains("recall")
        || hay.contains("success")
    {
        return true;
    }
    !rows.is_empty() && rows.iter().all(|r| r.score >= 0.0 && r.score <= 1.0)
}

fn wilson_interval(phat: f64, n: f64) -> (f64, f64) {
    let z = 1.96;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = phat + z2 / (2.0 * n);
    let margin = z * ((phat * (1.0 - phat) / n) + z2 / (4.0 * n * n)).sqrt();
    (
        ((center - margin) / denom).clamp(0.0, 1.0),
        ((center + margin) / denom).clamp(0.0, 1.0),
    )
}

fn apply_bootstrap_ci(
    rows: &mut [RankedProvider],
    selected: &[&LeaderboardClaim],
    weights: &[f64],
    names: &[(String, Vec<String>)],
) {
    if selected.len() < 2 {
        for row in rows.iter_mut() {
            row.ci_label = "—".into();
        }
        return;
    }
    let mut samples: HashMap<String, Vec<f64>> = HashMap::new();
    // Deterministic LCG so tests are stable.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for _ in 0..BOOTSTRAP_ROUNDS {
        let mut picked = Vec::with_capacity(selected.len());
        let mut picked_w = Vec::with_capacity(selected.len());
        for _ in 0..selected.len() {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            let idx = (state as usize) % selected.len();
            picked.push(selected[idx]);
            picked_w.push(weights[idx]);
        }
        let wsum: f64 = picked_w.iter().sum::<f64>().max(1e-9);
        for (name, variants) in names {
            let rbp = rbp_score(name, variants, &picked, &picked_w, wsum, RBP_P);
            samples.entry(name.clone()).or_default().push(rbp);
        }
    }
    for row in rows.iter_mut() {
        if let Some(vals) = samples.get_mut(&row.name) {
            vals.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let lo = percentile(vals, 0.025);
            let hi = percentile(vals, 0.975);
            row.ci_low = lo;
            row.ci_high = hi;
            row.ci_label = format!("[{lo:.3}, {hi:.3}]");
        }
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn assign_tie_ranks(rows: &mut [RankedProvider]) {
    if rows.is_empty() {
        return;
    }
    // Overall ties are a close RBP margin, not overlapping bootstrap
    // intervals. A 5-Claim bootstrap is wide enough to mark most of
    // the board T1, which hides a real leader.
    let leader = rows[0].rbp;
    let margin = (leader.abs() * 0.10).max(1e-9);
    let mut i = 0usize;
    let mut rank = 1u32;
    while i < rows.len() {
        let mut j = i;
        if i == 0 {
            while j + 1 < rows.len() && (leader - rows[j + 1].rbp) <= margin {
                j += 1;
            }
        } else {
            while j + 1 < rows.len() && (rows[j + 1].rbp - rows[i].rbp).abs() < 1e-9 {
                j += 1;
            }
        }
        let tied = j > i;
        for row in &mut rows[i..=j] {
            row.rank = rank;
            row.tied = tied && rank == 1;
            row.rank_label = if tied && rank == 1 {
                "T1".into()
            } else {
                rank.to_string()
            };
        }
        rank += (j - i + 1) as u32;
        i = j + 1;
    }
}

fn answer_sentence(ranked: &[RankedProvider], top_n: u32) -> String {
    if ranked.is_empty() {
        return "No measured leader yet.".into();
    }
    let leaders: Vec<&RankedProvider> = ranked.iter().filter(|r| r.rank == 1).collect();
    let names: Vec<String> = leaders.iter().map(|r| r.name.clone()).collect();
    let bench = if top_n == 1 {
        "benchmark".to_string()
    } else {
        format!("{top_n} strongest benchmarks")
    };
    if names.len() == 1 {
        format!("{} leads across the {bench}.", names[0])
    } else {
        format!("{} are tied for #1 across the {bench}.", join_names(&names))
    }
}

fn join_names(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        _ => {
            let (last, rest) = names.split_last().unwrap();
            format!("{} and {last}", rest.join(", "))
        }
    }
}

pub fn parse_ci_from_notes(notes: &str) -> (Option<f64>, Option<f64>) {
    let Some(idx) = notes.find("CI [") else {
        return (None, None);
    };
    let rest = &notes[idx + 4..];
    let Some(end) = rest.find(']') else {
        return (None, None);
    };
    let inner = rest[..end].trim();
    let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
    if parts.len() != 2 {
        return (None, None);
    }
    (parts[0].parse().ok(), parts[1].parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn claim(
        id: u128,
        higher: bool,
        metric: &str,
        rows: Vec<(&str, f64, &str)>,
    ) -> LeaderboardClaim {
        LeaderboardClaim {
            id: Uuid::from_u128(id),
            slug: Some(format!("claim-{id}")),
            title: format!("Claim {id}"),
            verify_count: 2,
            refute_count: 0,
            created_at: Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap(),
            updated_at: Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap(),
            visibility: "public".into(),
            superseded: false,
            metric: metric.into(),
            metric_unit: None,
            higher_is_better: higher,
            dataset: "n=50 queries".into(),
            sample_n: Some(50.0),
            has_ci: rows.iter().any(|r| r.2.contains("CI [")),
            artifact_url: Some("https://example/artifact".into()),
            cost_usd: Some(1.0),
            coverage: 0.0,
            external_signal_score: None,
            github_stars: None,
            arxiv_citations: None,
            rows: rows
                .into_iter()
                .map(|(name, score, notes)| {
                    let (lo, hi) = parse_ci_from_notes(notes);
                    LeaderboardContender {
                        solution: name.into(),
                        score,
                        score_label: score.to_string(),
                        notes: notes.into(),
                        cost_label: String::new(),
                        ci_low: lo,
                        ci_high: hi,
                    }
                })
                .collect(),
        }
    }

    #[test]
    fn mixed_raw_scores_do_not_outrank_rbp() {
        // Bug: Battle leaderboards sorted providers by raw values from
        // different Claims, so a 58.6 percent row beat a 0.69 F1 row.
        let f1 = claim(
            1,
            true,
            "F1",
            vec![
                ("Web IQ", 0.6964, "CI [0.629, 0.762]"),
                ("Exa", 0.6907, "CI [0.627, 0.754]"),
                ("Keenable", 0.6639, "CI [0.590, 0.734]"),
            ],
        );
        let pct = claim(
            2,
            true,
            "accuracy_pct",
            vec![
                ("Keenable", 91.0, ""),
                ("Exa", 88.0, ""),
                ("BrightData", 58.6, ""),
            ],
        );
        let claims = vec![f1, pct];
        let selection = deterministic_selection(&claims, "best web access API");
        let names = vec![
            ("Web IQ".into(), vec!["Web IQ".into()]),
            ("Exa".into(), vec!["Exa".into()]),
            ("Keenable".into(), vec!["Keenable".into()]),
            ("BrightData".into(), vec!["BrightData".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        let bright = result
            .ranked
            .iter()
            .find(|r| r.name == "BrightData")
            .unwrap();
        let keen = result.ranked.iter().find(|r| r.name == "Keenable").unwrap();
        assert!(
            keen.rbp > bright.rbp,
            "Keenable RBP {} should beat BrightData {} even though 58.6 > 0.69",
            keen.rbp,
            bright.rbp
        );
        assert!(!result.answer.contains("1%"));
        assert!(result.answer.contains("strongest benchmarks") || result.answer.contains("leads"));
    }

    #[test]
    fn refuted_and_superseded_claims_are_excluded() {
        let mut good = claim(1, true, "F1", vec![("A", 0.9, ""), ("B", 0.8, "")]);
        let mut refuted = claim(2, true, "F1", vec![("B", 0.99, ""), ("A", 0.1, "")]);
        refuted.refute_count = 3;
        refuted.verify_count = 0;
        let mut superseded = claim(3, true, "F1", vec![("B", 0.95, ""), ("A", 0.2, "")]);
        superseded.superseded = true;
        good.verify_count = 1;
        let claims = vec![good, refuted, superseded];
        let eligible = eligible_claims(&claims);
        assert_eq!(eligible.len(), 1);
        assert_eq!(eligible[0].id, Uuid::from_u128(1));
    }

    #[test]
    fn overlapping_bootstrap_ci_ties_the_leaders() {
        let c1 = claim(1, true, "acc", vec![("A", 0.90, ""), ("B", 0.89, "")]);
        let c2 = claim(2, true, "acc", vec![("B", 0.91, ""), ("A", 0.90, "")]);
        let claims = vec![c1, c2];
        let selection = deterministic_selection(&claims, "accuracy");
        let names = vec![
            ("A".into(), vec!["A".into()]),
            ("B".into(), vec!["B".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        assert_eq!(result.ranked[0].rank, 1);
        assert_eq!(result.ranked[1].rank, 1);
        assert_eq!(result.ranked[0].rank_label, "T1");
        assert!(
            result.answer.contains("tied for #1") || result.answer.contains("leads"),
            "{}",
            result.answer
        );
    }

    #[test]
    fn close_rbp_ties_only_the_leader_margin() {
        let c1 = claim(
            1,
            true,
            "acc",
            vec![("A", 1.0, ""), ("B", 0.2, ""), ("C", 0.1, "")],
        );
        let claims = vec![c1];
        let selection = deterministic_selection(&claims, "accuracy");
        let names = vec![
            ("A".into(), vec!["A".into()]),
            ("B".into(), vec!["B".into()]),
            ("C".into(), vec!["C".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        assert_eq!(result.ranked[0].name, "A");
        assert_eq!(result.ranked[0].rank_label, "1");
        assert!(!result.ranked[1].tied);
        assert!(result.ranked[1].rbp < result.ranked[0].rbp * 0.9);
    }

    #[test]
    fn short_headers_stay_plain_and_untruncated() {
        let mut c = claim(
            1,
            false,
            "Answer Rate gap: % of English Source questions answered minus % of non English",
            vec![("A", 1.0, ""), ("B", 0.5, "")],
        );
        c.metric_unit = Some("%".into());
        let header = column_header(&c);
        assert_eq!(header, "Answer-rate gap ↓");
        assert!(!header.contains('…'));
        assert!(!header.contains("% ↓") || header.matches('%').count() <= 1);
        assert!(short_benchmark_name(&c).chars().count() <= 22);
    }

    #[test]
    fn rank_tone_bands_follow_in_benchmark_rank() {
        assert_eq!(rank_tone(true, 1), "best");
        assert_eq!(rank_tone(true, 3), "strong");
        assert_eq!(rank_tone(true, 5), "mid");
        assert_eq!(rank_tone(true, 9), "dim");
        assert_eq!(rank_tone(false, 0), "absent");
    }

    #[test]
    fn sparse_claims_rank_below_wide_coverage() {
        let wide = claim(
            1,
            true,
            "accuracy",
            vec![
                ("A", 0.9, ""),
                ("B", 0.8, ""),
                ("C", 0.7, ""),
                ("D", 0.6, ""),
            ],
        );
        let sparse = claim(2, true, "freshness", vec![("A", 0.99, ""), ("Z", 0.1, "")]);
        let claims = vec![wide, sparse];
        let eligible = eligible_claims(&claims);
        let board = board_providers(&eligible);
        let core = core_contenders(&eligible);
        let wide_score = deterministic_claim_score(&claims[0], "accuracy", &board, &core);
        let sparse_score = deterministic_claim_score(&claims[1], "accuracy", &board, &core);
        assert!(
            wide_score > sparse_score,
            "wide {wide_score} should beat sparse {sparse_score}"
        );
    }

    #[test]
    fn selection_skips_claims_that_miss_core_contenders() {
        let rows = |missing: &str| {
            [
                "Exa",
                "Keenable",
                "Tavily",
                "Parallel",
                "You.com",
                "Firecrawl",
            ]
            .into_iter()
            .filter(|name| *name != missing)
            .map(|name| (name, 0.8, ""))
            .collect::<Vec<_>>()
        };
        let mut claims = Vec::new();
        for (i, metric) in [
            "ndcg",
            "answer accuracy",
            "answer presence",
            "recall",
            "hit@5",
        ]
        .into_iter()
        .enumerate()
        {
            claims.push(claim(i as u128 + 1, true, metric, rows("")));
        }
        claims.push(claim(
            9,
            true,
            "ndcg",
            vec![("Keenable", 0.99, ""), ("Context.dev", 0.9, "")],
        ));
        let selection =
            deterministic_selection(&claims, "What is the best Web Access API for AI Agents?");
        assert!(!selection.claim_ids.contains(&Uuid::from_u128(9)));
        assert!(!selection.claim_ids.is_empty());
    }

    #[test]
    fn selection_prefers_question_relevance_over_side_metrics() {
        let full = vec![
            ("Exa", 0.8, ""),
            ("Keenable", 0.7, ""),
            ("Tavily", 0.6, ""),
            ("Parallel", 0.5, ""),
            ("You.com", 0.4, ""),
            ("Firecrawl", 0.3, ""),
        ];
        let relevant = claim(1, true, "nDCG@5", full.clone());
        let side = claim(2, true, "mean answer-surprisal gain bits", full);
        let claims = vec![relevant, side];
        let selection =
            deterministic_selection(&claims, "What is the best Web Access API for AI Agents?");
        assert_eq!(selection.claim_ids[0], Uuid::from_u128(1));
    }

    #[test]
    fn selection_keeps_metric_families_diverse() {
        let full = |n: u128, metric: &str| {
            claim(
                n,
                true,
                metric,
                vec![
                    ("Exa", 0.8, ""),
                    ("Keenable", 0.7, ""),
                    ("Tavily", 0.6, ""),
                    ("Parallel", 0.5, ""),
                    ("You.com", 0.4, ""),
                    ("Firecrawl", 0.3, ""),
                ],
            )
        };
        let claims = vec![
            full(1, "nDCG@5"),
            full(2, "nDCG@10"),
            full(3, "answer accuracy"),
            full(4, "answer presence"),
            full(5, "recall"),
            full(6, "hit@1"),
        ];
        let selection =
            deterministic_selection(&claims, "What is the best Web Access API for AI Agents?");
        let families: Vec<_> = selection
            .claim_ids
            .iter()
            .map(|id| metric_family(claims.iter().find(|c| c.id == *id).unwrap()))
            .collect();
        let relevance = families
            .iter()
            .filter(|f| **f == "search_relevance")
            .count();
        assert!(relevance <= 2, "{families:?}");
    }

    #[test]
    fn external_signal_is_used_only_when_present() {
        let mut plain = claim(
            1,
            true,
            "accuracy",
            vec![("A", 0.9, ""), ("B", 0.8, ""), ("C", 0.7, "")],
        );
        let board = board_providers(&[&plain]);
        let core = core_contenders(&[&plain]);
        let before = deterministic_claim_score(&plain, "accuracy", &board, &core);
        plain.external_signal_score = Some(1.0);
        let after = deterministic_claim_score(&plain, "accuracy", &board, &core);
        assert!(after > before);
        plain.external_signal_score = None;
        let ignored = deterministic_claim_score(&plain, "accuracy", &board, &core);
        assert!((ignored - before).abs() < 1e-9);
    }

    #[test]
    fn matrix_keeps_each_provider_once_and_marks_best_cells() {
        let c1 = claim(
            1,
            true,
            "fetch_success",
            vec![("Keenable", 93.0, ""), ("Exa", 88.0, "")],
        );
        let mut c1 = c1;
        c1.metric_unit = Some("%".into());
        let c2 = claim(
            2,
            false,
            "p50_latency",
            vec![("Exa", 120.0, ""), ("Keenable", 180.0, "")],
        );
        let mut c2 = c2;
        c2.metric_unit = Some("ms".into());
        let claims = vec![c1, c2];
        let mut selection = deterministic_selection(&claims, "web fetch");
        selection.claim_ids = vec![Uuid::from_u128(1), Uuid::from_u128(2)];
        let names = vec![
            ("Keenable".into(), vec!["Keenable".into()]),
            ("Exa".into(), vec!["Exa".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        let matrix = build_matrix(&claims, &selection, &result, &names, 10);
        assert_eq!(matrix.columns.len(), 2);
        assert!(matrix.columns[0].header.contains('↑') || matrix.columns[1].header.contains('↑'));
        assert!(matrix.columns.iter().any(|c| c.header.contains('↓')));
        assert_eq!(matrix.rows.len(), 2);
        let names_seen: Vec<_> = matrix.rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names_seen.len(), 2);
        assert!(
            matrix
                .rows
                .iter()
                .any(|r| r.cells.iter().any(|c| c.is_best))
        );
        assert!(
            matrix
                .columns
                .iter()
                .all(|c| { !c.header.contains('…') && c.short_name.chars().count() <= 22 })
        );
    }

    #[test]
    fn column_headers_stay_short_when_metric_is_a_sentence() {
        let mut c = claim(
            1,
            true,
            "Accuracy (%): share of questions whose final answer matches",
            vec![("A", 1.0, ""), ("B", 0.5, "")],
        );
        c.metric_unit = Some("%".into());
        let header = column_header(&c);
        assert!(header.chars().count() <= 32, "{header}");
        assert!(header.contains('↑'));
        assert!(!header.contains("share of questions"));
    }

    #[test]
    fn absent_provider_gets_zero_for_that_claim() {
        let c1 = claim(1, true, "acc", vec![("A", 1.0, ""), ("B", 0.5, "")]);
        let c2 = claim(2, true, "acc", vec![("B", 1.0, ""), ("C", 0.5, "")]);
        let claims = vec![c1, c2];
        let mut selection = deterministic_selection(&claims, "accuracy");
        selection.claim_ids = vec![Uuid::from_u128(1), Uuid::from_u128(2)];
        let names = vec![
            ("A".into(), vec!["A".into()]),
            ("B".into(), vec!["B".into()]),
            ("C".into(), vec!["C".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        let a = result.ranked.iter().find(|r| r.name == "A").unwrap();
        let b = result.ranked.iter().find(|r| r.name == "B").unwrap();
        assert_eq!(a.claims_in_top, 1);
        assert_eq!(b.claims_in_top, 2);
        assert!(b.rbp > a.rbp);
    }

    #[test]
    fn lower_is_better_respects_metric_direction() {
        let c = claim(
            1,
            false,
            "latency_ms",
            vec![("Fast", 10.0, ""), ("Slow", 40.0, "")],
        );
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("fast"), Some(&1));
        assert_eq!(ranks.get("slow"), Some(&2));
    }
}
