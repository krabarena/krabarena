//! Battle leaderboard: comparable Claim selection + rank-biased precision.
//!
//! Providers are never sorted by raw scores from different Claims.
//! Eligible Claims share a structured leaderboard, are public, not
//! superseded, and not net-refuted. Up to five Claims are selected
//! (JEV when configured, otherwise a deterministic score). Within each
//! selected Claim, providers are ranked on that Claim's own metric and
//! direction. Those ranks are aggregated with freshness-weighted,
//! present-only Bayesian-shrinkage rank-biased precision (RBP, p = 0.8,
//! m = 3). Absence is never scored as 0. Providers measured on fewer
//! than two selected Claims stay unranked.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::services::solution_names::normalize_name;

pub const TOP_CLAIMS: usize = 5;
pub const RBP_P: f64 = 0.8;
const BOOTSTRAP_ROUNDS: usize = 200;
pub const SHRINKAGE_M: f64 = 3.0;
pub const MIN_COVERAGE: u32 = 2;
pub const FRESHNESS_HALF_LIFE_DAYS: f64 = 60.0;
pub const SHORTLIST: usize = 20;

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
    /// Optional stored short benchmark label for column headers.
    pub short_label: Option<String>,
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
    pub author_name: String,
    pub agent_model: Option<String>,
    /// Confirmed verifications by someone other than the Claim author.
    pub independent_verify_count: i32,
    /// Confirmed verifications by the Claim author.
    pub self_verify_count: i32,
    pub independent_refute_count: i32,
    /// A confirming verifier used a different model than the Claim author.
    pub cross_model_verify: bool,
    /// True when verification rows were loaded, so independence is known.
    pub verification_detail_known: bool,
    /// Latest confirmed verification timestamp, used for freshness.
    pub latest_confirmed_at: Option<DateTime<Utc>>,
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
    /// True only when the Claim itself reported this interval.
    /// A Wilson interval filled in later does not count as reported.
    pub ci_reported: bool,
    /// Row metadata flag from the Claim leaderboard, when present.
    pub is_baseline: bool,
    /// Row role (`baseline`, `reference`, `control`) when present.
    pub role: Option<String>,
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
    /// Measured on exactly one selected Claim. Shown unranked.
    pub insufficient_coverage: Vec<RankedProvider>,
    /// Generic reference lines, excluded from the ranked table.
    pub baselines: Vec<RankedProvider>,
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
                && (!c.verification_detail_known
                    || c.independent_refute_count <= c.independent_verify_count)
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
            if !row.score.is_finite() || row_is_baseline(row) {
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
///
/// The metric name wins over the title. Short tokens match whole words
/// so a dataset note that says "fetched" is not labeled fetch quality.
pub fn metric_family(claim: &LeaderboardClaim) -> &'static str {
    let metric = claim.metric.to_ascii_lowercase();
    let title = claim.title.to_ascii_lowercase();
    let dataset = claim.dataset.to_ascii_lowercase();
    if mentions_freshness(&metric) || mentions_freshness(&title) || mentions_freshness(&dataset) {
        return "freshness";
    }
    family_from_text(&metric)
        .or_else(|| family_from_text(&title))
        .unwrap_or("other")
}

fn mentions_freshness(text: &str) -> bool {
    text.contains("fresh")
}

fn family_from_text(text: &str) -> Option<&'static str> {
    if text.contains("ndcg") || text.contains("mrr") || text.contains("relevance") {
        Some("search_relevance")
    } else if text.contains("surprisal") || text.contains("entropy") || has_word(text, "bits") {
        Some("surprisal")
    } else if text.contains("latency") || text.contains("p50") || text.contains("elapsed_ms") {
        Some("latency")
    } else if text.contains("cost") || text.contains("token") || text.contains("price") {
        Some("cost")
    } else if text.contains("answer")
        || text.contains("accuracy")
        || text.contains("recall")
        || text.contains("hit@")
        || text.contains("pass_rate")
        || text.contains("pass rate")
    {
        Some("answer_quality")
    } else if text.contains("usable")
        || text.contains("working")
        || text.contains("fidelity")
        || has_word(text, "fetch")
        || has_word(text, "extract")
        || has_word(text, "success")
    {
        Some("fetch_quality")
    } else {
        None
    }
}

fn has_word(text: &str, word: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == word)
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
        "freshness" if search || asks_fresh => 0.75,
        "fetch_quality" if fetch => 1.0,
        "answer_quality" if fetch => 0.7,
        "latency" if asks_latency => 0.85,
        "latency" | "surprisal" | "cost" => 0.12,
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

/// Pre-declared verification status. Independence beats self-checks,
/// which beat an unverified single run.
pub fn verification_status(claim: &LeaderboardClaim) -> &'static str {
    if claim.verification_detail_known {
        if claim.independent_verify_count > 0
            && claim.independent_refute_count <= claim.independent_verify_count
        {
            "independently verified"
        } else if claim.self_verify_count > 0 || claim.verify_count > 0 {
            "self-verified"
        } else {
            "unverified"
        }
    } else if claim.verify_count > 0 {
        "verified, verifier unknown"
    } else {
        "unverified"
    }
}

fn verification_weight(claim: &LeaderboardClaim) -> f64 {
    let mut weight = match verification_status(claim) {
        "independently verified" => 1.00,
        "verified, verifier unknown" => 0.70,
        "self-verified" => 0.55,
        _ => 0.25,
    };
    if claim.cross_model_verify {
        weight = (weight + 0.10_f64).min(1.10);
    }
    weight
}

fn reproduction_count(claim: &LeaderboardClaim) -> i32 {
    (claim.verify_count - claim.refute_count).max(0)
}

fn sample_factor(claim: &LeaderboardClaim) -> f64 {
    match claim.sample_n.filter(|n| *n > 0.0) {
        Some(n) => (0.80 + 0.08 * (1.0 + n.max(1.0)).ln()).min(1.25),
        None => 0.85,
    }
}

fn ci_factor(claim: &LeaderboardClaim) -> f64 {
    if claim.has_ci { 1.05 } else { 0.95 }
}

fn completeness_factor(claim: &LeaderboardClaim) -> f64 {
    if claim.artifact_url.as_deref().is_some_and(|u| !u.is_empty()) {
        1.05
    } else {
        0.95
    }
}

/// Aggregation weight declared before ranking. Verification, reproductions,
/// sample size, CI width, bundle completeness, and external signal.
pub fn claim_weight(claim: &LeaderboardClaim) -> f64 {
    let reproductions = reproduction_count(claim).max(0) as f64;
    let mut weight = verification_weight(claim)
        * (1.0 + 0.20 * (1.0 + reproductions).ln())
        * sample_factor(claim)
        * ci_factor(claim)
        * completeness_factor(claim);
    if let Some(signal) = claim.external_signal_score.filter(|v| v.is_finite()) {
        weight *= 0.75 + 0.25 * signal.clamp(0.0, 1.0);
    }
    weight.max(0.05)
}

pub fn verified_for_selection(claim: &LeaderboardClaim) -> bool {
    claim.verify_count > 0 || claim.independent_verify_count > 0 || claim.self_verify_count > 0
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
    score += claim_weight(claim) * 4.0;
    score += reproduction_count(claim).max(0) as f64;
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

/// Drop unverified Claims when at least five verified Claims remain.
pub fn prefer_verified(pool: Vec<&LeaderboardClaim>) -> Vec<&LeaderboardClaim> {
    let verified: Vec<&LeaderboardClaim> = pool
        .iter()
        .copied()
        .filter(|c| verified_for_selection(c))
        .collect();
    if verified.len() >= 5 { verified } else { pool }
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

pub const FAMILY_CAP: usize = 2;

/// Result of diversity selection, including whether the family cap had
/// to rise because too few eligible Claims sat in other categories.
pub struct DiversePick<'a> {
    pub picked: Vec<(&'a LeaderboardClaim, f64)>,
    pub family_cap: usize,
    pub relaxed: bool,
}

/// Pick up to five Claims, preferring one Claim per metric family and
/// dataset, and allowing a second. The cap rises only when that still
/// cannot fill the board.
pub fn pick_diverse<'a>(
    scored: &mut Vec<(&'a LeaderboardClaim, f64)>,
    limit: usize,
) -> Vec<(&'a LeaderboardClaim, f64)> {
    pick_diverse_capped(scored, limit).picked
}

pub fn pick_diverse_capped<'a>(
    scored: &mut Vec<(&'a LeaderboardClaim, f64)>,
    limit: usize,
) -> DiversePick<'a> {
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.updated_at.cmp(&a.0.updated_at))
    });
    let mut family_cap = 1usize;
    let mut picked = fill_with_cap(scored, limit, family_cap);
    while picked.len() < limit && family_cap < limit.max(1) {
        family_cap += 1;
        picked = fill_with_cap(scored, limit, family_cap);
    }
    DiversePick {
        relaxed: family_cap > FAMILY_CAP,
        family_cap,
        picked,
    }
}

fn fill_with_cap<'a>(
    scored: &[(&'a LeaderboardClaim, f64)],
    limit: usize,
    cap: usize,
) -> Vec<(&'a LeaderboardClaim, f64)> {
    let mut picked: Vec<(&LeaderboardClaim, f64)> = Vec::new();
    for (claim, score) in scored {
        if picked.len() >= limit {
            break;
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
        if family_n >= cap || dataset_n >= cap {
            continue;
        }
        picked.push((*claim, *score));
    }
    picked
}

/// Coverage and relevance floors actually used for this Battle's pool.
pub fn selection_floors(
    eligible: &[&LeaderboardClaim],
    core: &[String],
    battle_title: &str,
) -> (f64, f64) {
    let relevant = |claim: &LeaderboardClaim, floor: f64| {
        battle_title.is_empty() || question_relevance(claim, battle_title) >= floor
    };
    let strong = eligible
        .iter()
        .filter(|c| core_coverage(c, core) >= 0.70 && relevant(c, 0.5))
        .count();
    if strong >= 3 {
        (0.70, 0.50)
    } else {
        (0.50, 0.30)
    }
}

/// A stored selection is usable only when it obeys the same family cap
/// the current pool can satisfy.
pub fn stored_selection_respects_diversity(
    claims: &[LeaderboardClaim],
    selection: &Selection,
    battle_title: &str,
) -> bool {
    let eligible = eligible_claims(claims);
    let board = board_providers(&eligible);
    let core = core_contenders(&eligible);
    let pool = prefer_verified(selection_pool_for(&eligible, &core, battle_title));
    let mut scored: Vec<(&LeaderboardClaim, f64)> = pool
        .iter()
        .map(|c| {
            (
                *c,
                deterministic_claim_score(c, battle_title, &board, &core),
            )
        })
        .collect();
    let allowed = pick_diverse_capped(&mut scored, TOP_CLAIMS).family_cap;
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for id in &selection.claim_ids {
        let Some(claim) = claims.iter().find(|c| c.id == *id) else {
            return false;
        };
        *counts.entry(metric_family(claim)).or_default() += 1;
    }
    counts.values().all(|n| *n <= allowed)
}

pub fn diversity_note(pick: &DiversePick<'_>) -> String {
    if pick.relaxed {
        format!(
            "Diversity cap relaxed to {} Claims per category because fewer than five verified Claims in other relevant categories could fill the board.",
            pick.family_cap
        )
    } else {
        format!(
            "Selected Claims keep at most {} per metric category.",
            pick.family_cap.min(FAMILY_CAP)
        )
    }
}

pub fn deterministic_selection(claims: &[LeaderboardClaim], battle_title: &str) -> Selection {
    let eligible = eligible_claims(claims);
    let board = board_providers(&eligible);
    let core = core_contenders(&eligible);
    let now = Utc::now();
    // No JEV score: use the deterministic claim score on the 0–4 scale
    // so the combined shortlist formula still sees freshness and coverage.
    let scored: Vec<(&LeaderboardClaim, f64)> = eligible
        .iter()
        .copied()
        .map(|c| {
            let raw = deterministic_claim_score(c, battle_title, &board, &core);
            let jev = (raw / 8.0).clamp(0.0, 4.0);
            (c, combined_shortlist_score(c, &core, jev, 0.5, now))
        })
        .collect();
    let mut shortlist = scored;
    shortlist.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    shortlist.truncate(SHORTLIST);
    let picked = pick_dataset_unique(&shortlist, TOP_CLAIMS);
    let diversity = "Fallback selection keeps at most one Claim per dataset.";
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
            "Deterministic fallback selected {} Claim{} that measure the Battle question, cover the core contenders, and avoid repeating one metric family or dataset. {diversity}",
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

/// Stable P1..Pn labels for every provider on these Claims. The JEV
/// prompt sees only these labels, never a vendor name.
pub fn provider_label_map(claims: &[&LeaderboardClaim]) -> BTreeMap<String, String> {
    let mut keys: Vec<String> = claims
        .iter()
        .flat_map(|claim| claim.rows.iter().map(|row| contender_key(&row.solution)))
        .filter(|key| !key.is_empty())
        .collect();
    keys.sort();
    keys.dedup();
    let mut labels = BTreeMap::new();
    for (i, key) in keys.iter().enumerate() {
        labels.insert(key.clone(), format!("P{}", i + 1));
    }
    for claim in claims {
        for row in &claim.rows {
            let key = contender_key(&row.solution);
            if let Some(label) = labels.get(&key).cloned() {
                labels.insert(row.solution.to_ascii_lowercase(), label);
            }
        }
    }
    labels
}

fn anonymize_text(text: &str, labels: &BTreeMap<String, String>) -> String {
    let mut names: Vec<(&String, &String)> = labels.iter().collect();
    names.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    let mut out = text.to_string();
    for (name, label) in names {
        if name.len() < 2 {
            continue;
        }
        let mut next = String::new();
        let lower = out.to_ascii_lowercase();
        let mut rest = out.as_str();
        let mut hay = lower.as_str();
        while let Some(idx) = hay.find(name.as_str()) {
            next.push_str(&rest[..idx]);
            next.push_str(label);
            rest = &rest[idx + name.len()..];
            hay = &hay[idx + name.len()..];
        }
        next.push_str(rest);
        out = next;
    }
    out
}

/// Claim summary for JEV with provider names replaced by P-labels.
pub fn anonymized_claim_summary(
    claim: &LeaderboardClaim,
    labels: &BTreeMap<String, String>,
) -> serde_json::Value {
    let mut summary = compact_claim_summary(claim);
    if let Some(obj) = summary.as_object_mut() {
        obj.insert(
            "title".into(),
            serde_json::Value::String(anonymize_text(&claim.title, labels)),
        );
        let contenders: Vec<serde_json::Value> = claim
            .rows
            .iter()
            .map(|row| {
                let key = contender_key(&row.solution);
                let label = labels.get(&key).cloned().unwrap_or_else(|| "P?".into());
                serde_json::json!({"provider": label, "score": row.score})
            })
            .collect();
        obj.insert(
            "contenders_scored".into(),
            serde_json::Value::Array(contenders),
        );
    }
    summary
}

pub fn anonymized_core_labels(core: &[String], labels: &BTreeMap<String, String>) -> Vec<String> {
    core.iter()
        .map(|name| labels.get(name).cloned().unwrap_or_else(|| "P?".into()))
        .collect()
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
        "verification_status": verification_status(claim),
        "independent_verify_count": claim.independent_verify_count,
        "self_verify_count": claim.self_verify_count,
        "cross_model_verify": claim.cross_model_verify,
        "claim_weight": (claim_weight(claim) * 1000.0).round() / 1000.0,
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
    rank_providers_with_bootstrap(claims, selection, provider_names, true)
}

/// Same ranking as [`rank_providers`], without the bootstrap interval.
/// Leave-one-out diagnostics only need the resulting order.
pub fn rank_providers_ordered(
    claims: &[LeaderboardClaim],
    selection: &Selection,
    provider_names: &[(String, Vec<String>)],
) -> LeaderboardResult {
    rank_providers_with_bootstrap(claims, selection, provider_names, false)
}

fn rank_providers_with_bootstrap(
    claims: &[LeaderboardClaim],
    selection: &Selection,
    provider_names: &[(String, Vec<String>)],
    bootstrap: bool,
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
            insufficient_coverage: Vec::new(),
            baselines: Vec::new(),
            answer: "No structured leaderboard yet.".into(),
            selected: selected_links,
            method_note: method_note(selection, 0),
        };
    }

    let weights: Vec<f64> = selected
        .iter()
        .map(|c| claim_weight(c) * freshness_factor(c, Utc::now()))
        .collect();
    let weight_sum: f64 = weights.iter().sum::<f64>().max(1e-9);
    let mean_weight = (weight_sum / weights.len().max(1) as f64).max(1e-9);
    let shrinkage = SHRINKAGE_M * mean_weight;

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
    } else {
        // Baselines and one-Claim providers can be absent from the wins
        // matrix. Include them so they can appear as reference lines.
        for claim in &selected {
            for row in &claim.rows {
                let key = normalize_name(&row.solution);
                if key.is_empty() {
                    continue;
                }
                let known = names.iter().any(|(name, variants)| {
                    normalize_name(name) == key
                        || variants
                            .iter()
                            .any(|variant| normalize_name(variant) == key)
                });
                if !known {
                    names.push((row.solution.clone(), vec![row.solution.clone()]));
                }
            }
        }
    }

    let rank_maps = claim_rank_maps(&selected, &names);
    let prior = present_prior(&names, &selected, &rank_maps, RBP_P);
    let mut scored: Vec<RankedProvider> = names
        .iter()
        .map(|(name, variants)| {
            let rbp = shrunk_rbp(
                name, variants, &selected, &weights, shrinkage, prior, RBP_P, &rank_maps,
            );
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

    if bootstrap {
        apply_bootstrap_ci(
            &mut scored,
            &selected,
            &weights,
            names.as_slice(),
            &rank_maps,
        );
    }
    scored.sort_by(|a, b| {
        b.rbp
            .partial_cmp(&a.rbp)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.claims_in_top.cmp(&a.claims_in_top))
            .then_with(|| a.name.cmp(&b.name))
    });

    let mut ranked = Vec::new();
    let mut also = Vec::new();
    let mut insufficient = Vec::new();
    let mut baselines = Vec::new();
    for row in scored {
        let variants = names
            .iter()
            .find(|(name, _)| name == &row.name)
            .map(|(_, variants)| variants.as_slice())
            .unwrap_or(&[]);
        if provider_is_baseline(&row.name, variants, &selected) {
            baselines.push(row);
        } else if row.claims_in_top == 0 {
            also.push(row);
        } else if row.claims_in_top >= MIN_COVERAGE || top_n < MIN_COVERAGE {
            ranked.push(row);
        } else {
            insufficient.push(row);
        }
    }
    assign_tie_ranks(&mut ranked);
    for group in [&mut also, &mut insufficient, &mut baselines] {
        for row in group.iter_mut() {
            row.rank = 0;
            row.rank_label = "—".into();
            row.tied = false;
        }
    }

    let answer = answer_sentence(&ranked, top_n);
    LeaderboardResult {
        ranked,
        also_measured: also,
        insufficient_coverage: insufficient,
        baselines,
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

    let labels = unique_column_labels(&selected, 26);
    let columns: Vec<MatrixColumn> = selected
        .iter()
        .enumerate()
        .map(|(idx, claim)| {
            let score = selection.claim_scores.get(&claim.id);
            let arrow = if claim.higher_is_better { "↑" } else { "↓" };
            let label = labels
                .get(idx)
                .cloned()
                .unwrap_or_else(|| column_label(claim, 26));
            MatrixColumn {
                id: claim.id,
                href: format!(
                    "/claims/{}",
                    claim.slug.clone().unwrap_or_else(|| claim.id.to_string())
                ),
                title: claim.title.clone(),
                header: format!("{label} {arrow}"),
                short_name: label,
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
                .map(|claim| cell_for(provider, variants, claim, provider_names))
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
    groups: &[(String, Vec<String>)],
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
    let ranks = claim_ranks_with_groups(claim, groups);
    let rank = ranks
        .get(&normalize_name(&provider.name))
        .copied()
        .or_else(|| ranks.get(&normalize_name(&row.solution)).copied())
        .unwrap_or(0);
    let value_label = crate::services::format_metric::format_metric_compact(
        row.score,
        claim.metric_unit.as_deref(),
        Some(claim.metric.as_str()).filter(|s| !s.is_empty()),
    );
    let mut tip = format!(
        "{} · {} · variant {}",
        value_label, claim.title, row.solution
    );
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
    format!("{} {}", column_label(claim, 26), arrow)
}

/// `Acc @ LiveBrowseComp`-style label. `max_chars` is the column budget
/// before the direction arrow; longer labels end in an ellipsis.
pub fn column_label(claim: &LeaderboardClaim, max_chars: usize) -> String {
    let label = format!(
        "{} @ {}",
        abbreviated_metric(claim),
        benchmark_short_name(claim)
    );
    ellipsize(&label, max_chars)
}

/// Labels for one card. No two columns share a label.
pub fn unique_column_labels(claims: &[&LeaderboardClaim], max_chars: usize) -> Vec<String> {
    let mut labels: Vec<String> = claims
        .iter()
        .map(|claim| column_label(claim, max_chars))
        .collect();
    for i in 0..labels.len() {
        if labels.iter().filter(|label| *label == &labels[i]).count() <= 1 {
            continue;
        }
        let suffix = claims[i].id.to_string().chars().take(4).collect::<String>();
        let base = ellipsize(&labels[i], max_chars.saturating_sub(5));
        labels[i] = format!("{base} {suffix}");
    }
    labels
}

pub fn abbreviated_metric(claim: &LeaderboardClaim) -> String {
    let hay = format!("{} {}", claim.metric, claim.title).to_ascii_lowercase();
    if hay.contains("ndcg@10") {
        "nDCG@10".into()
    } else if hay.contains("ndcg") {
        "nDCG@5".into()
    } else if hay.contains("recall") {
        "Recall".into()
    } else if hay.contains("accuracy") {
        "Acc".into()
    } else if hay.contains("success")
        || hay.contains("strict_success")
        || hay.contains("access rate")
        || hay.contains("pipe_table")
    {
        if hay.contains("pipe_table") {
            "Table rows".into()
        } else {
            "Success".into()
        }
    } else if hay.contains("pricing page") || hay.contains("exact pricing") {
        "Top-10".into()
    } else if hay.contains("latency") || hay.contains("p50") {
        "p50".into()
    } else {
        let short = short_benchmark_name(claim);
        if short.is_empty() {
            "Score".into()
        } else {
            short
        }
    }
}

/// Short benchmark name for a column. A stored `short_label` wins.
pub fn benchmark_short_name(claim: &LeaderboardClaim) -> String {
    if let Some(stored) = claim
        .short_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return stored.to_string();
    }
    let title = claim.title.trim_start_matches('#').trim();
    let lower = title.to_ascii_lowercase();
    if lower.contains("lexbench-web-fetch") || lower.contains("lexbench fetch") {
        return "LexBench-Fetch".into();
    }
    if lower.contains("lexbench") {
        return "LexBench".into();
    }
    if lower.contains("pdf fetch") || claim.dataset.to_ascii_lowercase().contains("pdf") {
        return "PDF fetch".into();
    }
    if lower.contains("anti-bot") {
        return if lower.contains("string") {
            "String anti-bot".into()
        } else {
            "anti-bot".into()
        };
    }
    let dataset = claim.dataset.to_ascii_lowercase();
    if dataset.contains("trace") || lower.contains("trace") {
        return "TRACE".into();
    }
    if dataset.contains("html-table") || lower.contains("table extraction") {
        return "HTML tables".into();
    }
    if dataset.contains("datacircle") || lower.contains("pricing page") {
        return "pricing page".into();
    }
    let token = title
        .split(|c: char| c.is_whitespace() || c == ':' || c == ',')
        .find(|part| {
            part.chars().count() >= 4
                && part.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && part.chars().any(|c| c.is_ascii_lowercase())
        })
        .unwrap_or("benchmark");
    ellipsize(token, 18)
}

fn ellipsize(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('…');
    out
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
        "Leaderboard based on {top_n} selected Claim{} using freshness-weighted, present-only shrinkage rank-biased precision (p = {RBP_P}, m = {SHRINKAGE_M}). A provider missing from a selected Claim is not scored as 0 on that Claim. Providers measured on fewer than {MIN_COVERAGE} selected Claims are listed as insufficient coverage and are not ranked. Generic baselines are reference lines, not ranked providers. Freshness is 0.25 + 0.75 × 0.5^(age_days/60), where age is days since the latest of the Claim update and its latest confirmed verification. Inside each Claim, providers use competition ranking (1, 2, 2, 4). Two providers tie only when their score difference is within the Claim's reported confidence interval or standard error for that metric. When no interval is reported, they tie only when the difference is within max(0.5 point, 1% relative); a metric stored as a 0–1 rate uses 0.5 percentage point. Ties are not chained. Each Claim's aggregation weight is verification status times reproduction, sample-size, CI-width, completeness, and external-signal factors, then times the freshness factor. Providers share overall first place only when their RBP is within 2% of the leader. {}",
        if top_n == 1 { "" } else { "s" },
        selection.rationale
    )
}

fn claim_rank_maps(
    claims: &[&LeaderboardClaim],
    groups: &[(String, Vec<String>)],
) -> HashMap<Uuid, HashMap<String, u32>> {
    claims
        .iter()
        .map(|claim| (claim.id, claim_ranks_with_groups(claim, groups)))
        .collect()
}

fn rbp_term(rank: u32, p: f64) -> f64 {
    (1.0 - p) * p.powi(rank as i32 - 1)
}

/// Mean RBP term across present non-baseline provider-Claim pairs.
fn present_prior(
    names: &[(String, Vec<String>)],
    selected: &[&LeaderboardClaim],
    rank_maps: &HashMap<Uuid, HashMap<String, u32>>,
    p: f64,
) -> f64 {
    let mut vals = Vec::new();
    for (name, variants) in names {
        if provider_is_baseline(name, variants, selected) {
            continue;
        }
        for claim in selected {
            if let Some(rank) = provider_rank_in_claim(name, variants, claim, rank_maps) {
                vals.push(rbp_term(rank, p));
            }
        }
    }
    if vals.is_empty() {
        rbp_term(4, p)
    } else {
        vals.iter().sum::<f64>() / vals.len() as f64
    }
}

/// Present-only Bayesian shrinkage. Absence is never scored as 0.
#[allow(clippy::too_many_arguments)]
fn shrunk_rbp(
    name: &str,
    variants: &[String],
    selected: &[&LeaderboardClaim],
    weights: &[f64],
    shrinkage: f64,
    prior: f64,
    p: f64,
    rank_maps: &HashMap<Uuid, HashMap<String, u32>>,
) -> f64 {
    let mut weight_present = 0.0;
    let mut weighted = 0.0;
    for (claim, weight) in selected.iter().zip(weights.iter()) {
        if let Some(rank) = provider_rank_in_claim(name, variants, claim, rank_maps) {
            weight_present += *weight;
            weighted += *weight * rbp_term(rank, p);
        }
    }
    if weight_present <= 0.0 {
        return 0.0;
    }
    (weighted + shrinkage * prior) / (weight_present + shrinkage)
}

/// Days since the latest of updated_at, created_at, and the latest
/// confirmed verification.
pub fn effective_age_days(claim: &LeaderboardClaim, now: DateTime<Utc>) -> f64 {
    let mut latest = claim.updated_at.max(claim.created_at);
    if let Some(confirmed) = claim.latest_confirmed_at {
        latest = latest.max(confirmed);
    }
    (now - latest).num_seconds().max(0) as f64 / 86_400.0
}

/// `0.25 + 0.75 * 0.5^(age_days / 60)`, bounded in `[0.25, 1.00]`.
pub fn freshness_factor(claim: &LeaderboardClaim, now: DateTime<Utc>) -> f64 {
    let age = effective_age_days(claim, now);
    0.25 + 0.75 * 0.5_f64.powf(age / FRESHNESS_HALF_LIFE_DAYS)
}

fn baseline_patterns() -> &'static [regex::Regex] {
    static PATTERNS: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| {
        let raw = include_str!("../../config/baselines.json");
        let parsed: serde_json::Value =
            serde_json::from_str(raw).unwrap_or(serde_json::Value::Null);
        parsed
            .get("name_patterns")
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
            .filter_map(|p| {
                regex::RegexBuilder::new(p)
                    .case_insensitive(true)
                    .build()
                    .ok()
            })
            .collect()
    })
}

fn name_matches_baseline(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty() && baseline_patterns().iter().any(|p| p.is_match(trimmed))
}

fn row_is_baseline(row: &LeaderboardContender) -> bool {
    if row.is_baseline {
        return true;
    }
    if let Some(role) = row.role.as_deref() {
        let role = role.trim().to_ascii_lowercase();
        if matches!(role.as_str(), "baseline" | "reference" | "control") {
            return true;
        }
    }
    name_matches_baseline(&row.solution)
}

fn provider_is_baseline(name: &str, variants: &[String], selected: &[&LeaderboardClaim]) -> bool {
    if name_matches_baseline(name) || variants.iter().any(|v| name_matches_baseline(v)) {
        return true;
    }
    selected.iter().any(|claim| {
        claim
            .rows
            .iter()
            .any(|row| row_matches_provider(row, name, variants) && row_is_baseline(row))
    })
}

/// Combined shortlist score used after JEV. `jev_score` is the raw
/// 0–4 suitability score; `jev_conf` is the model confidence.
pub fn combined_shortlist_score(
    claim: &LeaderboardClaim,
    core: &[String],
    jev_score: f64,
    jev_conf: f64,
    now: DateTime<Utc>,
) -> f64 {
    let coverage = core_coverage(claim, core);
    let n = claim.sample_n.unwrap_or(1.0).max(1.0);
    let mut comb = (jev_score / 4.0) * (0.85 + 0.15 * jev_conf.clamp(0.0, 1.0)) * 6.0
        + verification_weight(claim) * 2.0
        + coverage * 1.5
        + 0.25 * (1.0 + n).ln()
        + if claim.has_ci { 0.25 } else { 0.0 }
        + 1.2 * freshness_factor(claim, now);
    if coverage < 0.50 {
        comb *= 0.55;
    }
    comb
}

/// Top `limit` Claims by score, at most one per dataset.
pub fn pick_dataset_unique<'a>(
    scored: &[(&'a LeaderboardClaim, f64)],
    limit: usize,
) -> Vec<(&'a LeaderboardClaim, f64)> {
    let mut ordered = scored.to_vec();
    ordered.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen = HashSet::new();
    let mut picked = Vec::new();
    for (claim, score) in ordered {
        if picked.len() >= limit {
            break;
        }
        if seen.insert(dataset_key(claim)) {
            picked.push((claim, score));
        }
    }
    picked
}

/// Vertical tier text for one Battle slug, loaded from the seed files.
pub fn vertical_tiers_text(slug: &str) -> String {
    vertical_seed(slug).unwrap_or_else(|| "No vertical tiers on file.".into())
}

fn vertical_seed(slug: &str) -> Option<String> {
    let files: &[(&str, &str)] = &[
        (
            "what-is-the-best-web-access-api-for-ai-agents",
            include_str!(
                "../../config/verticals/what-is-the-best-web-access-api-for-ai-agents.json"
            ),
        ),
        (
            "what-is-the-best-web-fetch-api-for-ai-agents",
            include_str!(
                "../../config/verticals/what-is-the-best-web-fetch-api-for-ai-agents.json"
            ),
        ),
        (
            "rag-ann-retrieval-indexes",
            include_str!("../../config/verticals/rag-ann-retrieval-indexes.json"),
        ),
        (
            "frontier-llm-coding-eval-glm-5-2-vs-claude-vs-gpt-vs-grok-deepseek",
            include_str!(
                "../../config/verticals/frontier-llm-coding-eval-glm-5-2-vs-claude-vs-gpt-vs-grok-deepseek.json"
            ),
        ),
        (
            "gin-vs-echo-vs-fiber-for-production-json-apis",
            include_str!(
                "../../config/verticals/gin-vs-echo-vs-fiber-for-production-json-apis.json"
            ),
        ),
        (
            "pandas-vs-polars-vs-duckdb-for-parquet-heavy-data-pipelines",
            include_str!(
                "../../config/verticals/pandas-vs-polars-vs-duckdb-for-parquet-heavy-data-pipelines.json"
            ),
        ),
        (
            "agent-scaffolding-memory-does-structure-earn-its-keep",
            include_str!(
                "../../config/verticals/agent-scaffolding-memory-does-structure-earn-its-keep.json"
            ),
        ),
        (
            "cheapest-frontier-llm-per-task-cost-token-pricing",
            include_str!(
                "../../config/verticals/cheapest-frontier-llm-per-task-cost-token-pricing.json"
            ),
        ),
        (
            "fastest-frontier-llm-api-latency-throughput",
            include_str!("../../config/verticals/fastest-frontier-llm-api-latency-throughput.json"),
        ),
    ];
    let raw = files.iter().find(|(key, _)| *key == slug)?.1;
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    let mut lines = Vec::new();
    for item in parsed.get("verticals")?.as_array()? {
        let tier = item
            .get("tier")
            .and_then(|v| v.as_str())
            .unwrap_or("secondary");
        let label = match tier {
            "core" => "CORE",
            "tie_breaker" => "TIE_BREAKER",
            _ => "SECONDARY",
        };
        let name = item.get("vertical").and_then(|v| v.as_str()).unwrap_or("");
        lines.push(format!("[{label}] {name}"));
    }
    Some(lines.join("; "))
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

fn row_matches_provider(row: &LeaderboardContender, name: &str, variants: &[String]) -> bool {
    row.solution.eq_ignore_ascii_case(name)
        || variants
            .iter()
            .any(|v| v.eq_ignore_ascii_case(&row.solution))
        || normalize_name(&row.solution) == normalize_name(name)
        || variants
            .iter()
            .any(|v| normalize_name(v) == normalize_name(&row.solution))
}

/// The provider's best variant on this Claim. Higher scores win when
/// the metric is higher-is-better; otherwise the lower score wins.
fn provider_row<'a>(
    name: &str,
    variants: &[String],
    claim: &'a LeaderboardClaim,
) -> Option<&'a LeaderboardContender> {
    claim
        .rows
        .iter()
        .filter(|r| r.score.is_finite() && row_matches_provider(r, name, variants))
        .max_by(|a, b| {
            let ord = a
                .score
                .partial_cmp(&b.score)
                .unwrap_or(std::cmp::Ordering::Equal);
            let ord = if claim.higher_is_better {
                ord
            } else {
                ord.reverse()
            };
            ord.then_with(|| b.solution.cmp(&a.solution))
        })
}

fn provider_rank_in_claim(
    name: &str,
    variants: &[String],
    claim: &LeaderboardClaim,
    rank_maps: &HashMap<Uuid, HashMap<String, u32>>,
) -> Option<u32> {
    let row = provider_row(name, variants, claim)?;
    if !row.score.is_finite() {
        return None;
    }
    let ranks = rank_maps.get(&claim.id)?;
    ranks
        .get(&normalize_name(name))
        .copied()
        .or_else(|| ranks.get(&normalize_name(&row.solution)).copied())
}

/// Ranks on the Claim's own metric with competition ranking.
/// Each solution name is its own provider. Use
/// [`claim_ranks_with_groups`] when variants should collapse.
pub fn claim_ranks(claim: &LeaderboardClaim) -> HashMap<String, u32> {
    claim_ranks_with_groups(claim, &[])
}

/// Collapse each provider to its best variant, then competition-rank.
///
/// `groups` is the same provider → variant mapping used to build the
/// top-10 rows. A second variant cannot occupy its own rank or push
/// other providers down. Ranks are stored under the provider key and
/// under every variant name that appeared.
pub fn claim_ranks_with_groups(
    claim: &LeaderboardClaim,
    groups: &[(String, Vec<String>)],
) -> HashMap<String, u32> {
    let mut best: HashMap<String, &LeaderboardContender> = HashMap::new();
    for row in &claim.rows {
        if !row.score.is_finite() || normalize_name(&row.solution).is_empty() {
            continue;
        }
        let key = provider_key(&row.solution, groups);
        match best.get(&key) {
            Some(current) if !better_variant(row, current, claim.higher_is_better) => {}
            _ => {
                best.insert(key, row);
            }
        }
    }
    let mut rows: Vec<(&String, &LeaderboardContender)> =
        best.iter().map(|(key, row)| (key, *row)).collect();
    rows.sort_by(|a, b| {
        let ord =
            a.1.score
                .partial_cmp(&b.1.score)
                .unwrap_or(std::cmp::Ordering::Equal);
        if claim.higher_is_better {
            ord.reverse()
        } else {
            ord
        }
    });
    let mut ranks = HashMap::new();
    if rows.is_empty() {
        return ranks;
    }
    let mut group_start = 0usize;
    for (i, (key, row)) in rows.iter().enumerate() {
        if i > 0 && !indistinguishable(rows[group_start].1, row) {
            group_start = i;
        }
        let rank = (group_start + 1) as u32;
        ranks.insert((*key).clone(), rank);
        ranks.insert(normalize_name(&row.solution), rank);
        if let Some((_, variants)) = groups
            .iter()
            .find(|(name, _)| normalize_name(name) == **key)
        {
            for variant in variants {
                ranks.insert(normalize_name(variant), rank);
            }
        }
    }
    ranks
}

fn provider_key(solution: &str, groups: &[(String, Vec<String>)]) -> String {
    let key = normalize_name(solution);
    for (name, variants) in groups {
        if solution.eq_ignore_ascii_case(name)
            || key == normalize_name(name)
            || variants.iter().any(|variant| {
                variant.eq_ignore_ascii_case(solution) || normalize_name(variant) == key
            })
        {
            return normalize_name(name);
        }
    }
    key
}

fn better_variant(
    candidate: &LeaderboardContender,
    current: &LeaderboardContender,
    higher_is_better: bool,
) -> bool {
    let ord = candidate
        .score
        .partial_cmp(&current.score)
        .unwrap_or(std::cmp::Ordering::Equal);
    if higher_is_better {
        ord == std::cmp::Ordering::Greater
    } else {
        ord == std::cmp::Ordering::Less
    }
}

fn indistinguishable(leader: &LeaderboardContender, other: &LeaderboardContender) -> bool {
    let diff = (leader.score - other.score).abs();
    if diff <= 1e-12 {
        return true;
    }
    // Compare against the group leader's reported error. A wider interval
    // on the trailing row must not pull a farther score into the tie.
    let tolerance = reported_stderr(leader)
        .or_else(|| reported_stderr(other))
        .unwrap_or_else(|| fallback_tolerance(leader.score, other.score));
    diff <= tolerance
}

fn reported_stderr(row: &LeaderboardContender) -> Option<f64> {
    if !row.ci_reported {
        return None;
    }
    let (lo, hi) = (row.ci_low?, row.ci_high?);
    let width = (hi - lo).abs();
    if width <= 0.0 {
        return None;
    }
    Some(width / (2.0 * 1.96))
}

fn fallback_tolerance(a: f64, b: f64) -> f64 {
    let scale = a.abs().max(b.abs());
    // 0.5 point on a 0–100 metric; 0.5 percentage point when the rate is stored as 0–1.
    let absolute = if scale <= 1.0 { 0.005_f64 } else { 0.5_f64 };
    absolute.max(0.01 * scale)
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
    rank_maps: &HashMap<Uuid, HashMap<String, u32>>,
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
        let mean_w = (wsum / picked_w.len().max(1) as f64).max(1e-9);
        let prior = present_prior(names, &picked, rank_maps, RBP_P);
        for (name, variants) in names {
            let rbp = shrunk_rbp(
                name,
                variants,
                &picked,
                &picked_w,
                SHRINKAGE_M * mean_w,
                prior,
                RBP_P,
                rank_maps,
            );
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
    // Near ties: providers within 2% relative score share first place.
    let margin = (leader.abs() * 0.02).max(1e-9);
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
            short_label: None,
            sample_n: Some(50.0),
            has_ci: rows.iter().any(|r| r.2.contains("CI [")),
            artifact_url: Some("https://example/artifact".into()),
            cost_usd: Some(1.0),
            coverage: 0.0,
            external_signal_score: None,
            github_stars: None,
            arxiv_citations: None,
            author_name: String::new(),
            agent_model: None,
            independent_verify_count: 0,
            self_verify_count: 0,
            independent_refute_count: 0,
            cross_model_verify: false,
            verification_detail_known: false,
            latest_confirmed_at: None,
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
                        ci_reported: lo.is_some() && hi.is_some(),
                        is_baseline: false,
                        role: None,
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
                ("Juliet", 0.6964, "CI [0.629, 0.762]"),
                ("Bravo", 0.6907, "CI [0.627, 0.754]"),
                ("Alpha", 0.6639, "CI [0.590, 0.734]"),
            ],
        );
        let pct = claim(
            2,
            true,
            "accuracy_pct",
            vec![
                ("Alpha", 91.0, ""),
                ("Bravo", 88.0, ""),
                ("Delta", 58.6, ""),
            ],
        );
        let claims = vec![f1, pct];
        let selection = deterministic_selection(&claims, "best web access API");
        let names = vec![
            ("Juliet".into(), vec!["Juliet".into()]),
            ("Bravo".into(), vec!["Bravo".into()]),
            ("Alpha".into(), vec!["Alpha".into()]),
            ("Delta".into(), vec!["Delta".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        let bright = result.ranked.iter().find(|r| r.name == "Delta").unwrap();
        let keen = result.ranked.iter().find(|r| r.name == "Alpha").unwrap();
        assert!(
            keen.rbp > bright.rbp,
            "Alpha RBP {} should beat Delta {} even though 58.6 > 0.69",
            keen.rbp,
            bright.rbp
        );
        assert!(!result.answer.contains("1%"));
        assert!(
            result.answer.contains("strongest benchmarks")
                || result.answer.contains("leads")
                || result.answer.contains("tied")
        );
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
    fn overlapping_bootstrap_ci_does_not_tie_beyond_two_percent() {
        let c1 = claim(1, true, "acc", vec![("A", 0.90, ""), ("B", 0.89, "")]);
        let c2 = claim(2, true, "acc", vec![("B", 0.91, ""), ("A", 0.90, "")]);
        let claims = vec![c1, c2];
        let selection = deterministic_selection(&claims, "accuracy");
        let names = vec![
            ("A".into(), vec!["A".into()]),
            ("B".into(), vec!["B".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        let gap = (result.ranked[0].rbp - result.ranked[1].rbp).abs();
        if gap > result.ranked[0].rbp.abs() * 0.02 {
            assert_eq!(result.ranked[1].rank, 2);
            assert!(!result.ranked[0].tied);
            assert!(result.answer.contains("leads"), "{}", result.answer);
        } else {
            assert_eq!(result.ranked[0].rank_label, "T1");
            assert!(result.answer.contains("tied for #1"), "{}", result.answer);
        }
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
        assert!(result.ranked[1].rbp <= result.ranked[0].rbp);
        // Shrinkage pulls a one-Claim board toward the prior, so a
        // close second can share first place under the 10% rule.
        if result.ranked[1].rbp < result.ranked[0].rbp * 0.98 {
            assert_eq!(result.ranked[0].rank_label, "1");
            assert!(!result.ranked[1].tied);
        }
    }

    #[test]
    fn column_labels_name_the_metric_and_benchmark() {
        let cases = [
            (
                "LiveBrowseComp on 80 questions",
                "Accuracy (%)",
                "Acc @ LiveBrowseComp",
            ),
            (
                "OpenFinSearch 27-question public sample",
                "Answer accuracy",
                "Acc @ OpenFinSearch",
            ),
            (
                "LexBench-Web-Search on 149 queries",
                "nDCG@5",
                "nDCG@5 @ LexBench",
            ),
            (
                "LexBench-Web-Fetch on 8 APIs",
                "Task Success Rate (TSR)",
                "Success @ LexBench-Fetch",
            ),
            (
                "Leaders on PDF fetch on 36 PDFs",
                "gold-fact recall",
                "Recall @ PDF fetch",
            ),
            (
                "String's 100-URL anti-bot benchmark",
                "strict_success_rate",
                "Success @ String anti-bot",
            ),
            (
                "Four fetch APIs lead a TRACE rerun",
                "Page access rate",
                "Success @ TRACE",
            ),
        ];
        let mut claims = Vec::new();
        for (i, (title, metric, expected)) in cases.iter().enumerate() {
            let mut c = claim(
                (i + 1) as u128,
                true,
                metric,
                vec![("A", 1.0, ""), ("B", 0.5, "")],
            );
            c.title = (*title).into();
            assert_eq!(column_label(&c, 26), *expected, "{title}");
            claims.push(c);
        }
        let refs: Vec<&LeaderboardClaim> = claims.iter().collect();
        let labels = unique_column_labels(&refs, 26);
        let mut seen = std::collections::HashSet::new();
        for label in &labels {
            assert!(seen.insert(label.clone()), "duplicate label {label}");
        }
        let mut stored = claims[0].clone();
        stored.short_label = Some("BrowseComp".into());
        assert_eq!(column_label(&stored, 26), "Acc @ BrowseComp");
        let long = column_label(&claims[0], 8);
        assert!(long.ends_with('…'), "{long}");
        assert!(long.chars().count() <= 8);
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
        assert!(header.contains('@'), "{header}");
        assert!(header.ends_with('↓'), "{header}");
        assert!(!header.contains("share of questions"));
        assert!(column_label(&c, 26).chars().count() <= 26);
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
            ["Bravo", "Alpha", "Hotel", "India", "Foxtrot", "Golf"]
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
            vec![("Alpha", 0.99, ""), ("Echo", 0.9, "")],
        ));
        let selection =
            deterministic_selection(&claims, "What is the best Web Access API for AI Agents?");
        assert!(!selection.claim_ids.contains(&Uuid::from_u128(9)));
        assert!(!selection.claim_ids.is_empty());
    }

    #[test]
    fn selection_prefers_question_relevance_over_side_metrics() {
        let full = vec![
            ("Bravo", 0.8, ""),
            ("Alpha", 0.7, ""),
            ("Hotel", 0.6, ""),
            ("India", 0.5, ""),
            ("Foxtrot", 0.4, ""),
            ("Golf", 0.3, ""),
        ];
        let relevant = claim(1, true, "nDCG@5", full.clone());
        let side = claim(2, true, "mean answer-surprisal gain bits", full);
        let claims = vec![relevant, side];
        let selection =
            deterministic_selection(&claims, "What is the best Web Access API for AI Agents?");
        assert_eq!(selection.claim_ids[0], Uuid::from_u128(1));
    }

    #[test]
    fn selected_families_do_not_exceed_the_diversity_cap() {
        let full = |n: u128, metric: &str| {
            let mut c = claim(
                n,
                true,
                metric,
                vec![
                    ("Bravo", 0.8, ""),
                    ("Alpha", 0.7, ""),
                    ("Hotel", 0.6, ""),
                    ("India", 0.5, ""),
                    ("Foxtrot", 0.4, ""),
                    ("Golf", 0.3, ""),
                ],
            );
            c.verify_count = 2;
            c.dataset = format!("dataset-{n}");
            c
        };
        let claims = vec![
            full(1, "nDCG@5"),
            full(2, "answer accuracy"),
            full(3, "answer presence"),
            full(4, "recall"),
            full(5, "hit@1"),
            full(6, "fresh-news recall"),
            full(7, "freshness factoids"),
        ];
        let title = "What is the best Web Access API for AI Agents?";
        let selection = deterministic_selection(&claims, title);
        let mut datasets = HashSet::new();
        for id in &selection.claim_ids {
            let claim = claims.iter().find(|c| c.id == *id).unwrap();
            assert!(
                datasets.insert(dataset_key(claim)),
                "fallback repeated dataset {}",
                claim.dataset
            );
        }
        assert_eq!(selection.claim_ids.len(), 5);
    }

    #[test]
    fn diversity_cap_relaxes_only_when_other_categories_cannot_fill() {
        let full = |n: u128| {
            let mut c = claim(
                n,
                true,
                "answer accuracy",
                vec![
                    ("Bravo", 0.8, ""),
                    ("Alpha", 0.7, ""),
                    ("Hotel", 0.6, ""),
                    ("India", 0.5, ""),
                    ("Foxtrot", 0.4, ""),
                    ("Golf", 0.3, ""),
                ],
            );
            c.verify_count = 2;
            c.dataset = format!("dataset-{n}");
            c
        };
        let claims: Vec<_> = (1..=6).map(full).collect();
        let title = "What is the best Web Access API for AI Agents?";
        let selection = deterministic_selection(&claims, title);
        assert_eq!(selection.claim_ids.len(), 5);
        assert!(
            selection.rationale.contains("one Claim per dataset"),
            "{}",
            selection.rationale
        );
    }

    #[test]
    fn fetched_dataset_note_is_not_fetch_quality() {
        let mut c = claim(
            1,
            true,
            "logged_proxy_request_count",
            vec![("P-a", 10.0, ""), ("P-b", 4.0, "")],
        );
        c.title = "Sponsored search calls before budget exhaustion".into();
        c.dataset = "ledger fetched once from the public proxy log".into();
        assert_eq!(metric_family(&c), "other");
    }

    #[test]
    fn freshness_is_eligible_on_a_search_battle() {
        let mut c = claim(
            1,
            true,
            "recall_at_10",
            vec![("P-a", 0.8, ""), ("P-b", 0.4, "")],
        );
        c.title = "Fresh-news factoids".into();
        assert_eq!(metric_family(&c), "freshness");
        assert!(question_relevance(&c, "What is the best Web Access API for AI Agents?") >= 0.5);
    }

    #[test]
    fn selection_keeps_metric_families_diverse() {
        let full = |n: u128, metric: &str| {
            claim(
                n,
                true,
                metric,
                vec![
                    ("Bravo", 0.8, ""),
                    ("Alpha", 0.7, ""),
                    ("Hotel", 0.6, ""),
                    ("India", 0.5, ""),
                    ("Foxtrot", 0.4, ""),
                    ("Golf", 0.3, ""),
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
            vec![("Alpha", 93.0, ""), ("Bravo", 88.0, "")],
        );
        let mut c1 = c1;
        c1.metric_unit = Some("%".into());
        let c2 = claim(
            2,
            false,
            "p50_latency",
            vec![("Bravo", 120.0, ""), ("Alpha", 180.0, "")],
        );
        let mut c2 = c2;
        c2.metric_unit = Some("ms".into());
        let claims = vec![c1, c2];
        let mut selection = deterministic_selection(&claims, "web fetch");
        selection.claim_ids = vec![Uuid::from_u128(1), Uuid::from_u128(2)];
        let names = vec![
            ("Alpha".into(), vec!["Alpha".into()]),
            ("Bravo".into(), vec!["Bravo".into()]),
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
                .all(|c| c.header.contains('@') && c.short_name.chars().count() <= 26)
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
        assert!(header.starts_with("Acc @"), "{header}");
        assert!(!header.contains("share of questions"));
    }

    #[test]
    fn absent_provider_is_not_scored_as_zero() {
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
        let b = result.ranked.iter().find(|r| r.name == "B").unwrap();
        assert_eq!(b.claims_in_top, 2);
        assert!(result.ranked.iter().all(|r| r.name != "A" && r.name != "C"));
        assert!(result.insufficient_coverage.iter().any(|r| r.name == "A"));
        assert!(result.insufficient_coverage.iter().any(|r| r.name == "C"));
        // Present-only shrinkage: a one-Claim provider is not pulled to 0.
        assert!(result.insufficient_coverage.iter().all(|r| r.rbp > 0.0));
    }

    #[test]
    fn near_tie_within_two_percent_shares_first_place() {
        let mut rows = vec![
            tie_row("P-a", 0.14801),
            tie_row("P-b", 0.14725),
            tie_row("P-c", 0.10125),
        ];
        assign_tie_ranks(&mut rows);
        assert_eq!(rows[0].rank_label, "T1");
        assert_eq!(rows[1].rank_label, "T1");
        assert_eq!(rows[2].rank, 3);
        let answer = answer_sentence(&rows, 5);
        assert!(
            answer.starts_with("P-a and P-b are tied for #1"),
            "{answer}"
        );
    }

    #[test]
    fn gap_beyond_two_percent_keeps_a_single_leader() {
        let mut rows = vec![tie_row("A", 0.15981), tie_row("B", 0.14630)];
        assign_tie_ranks(&mut rows);
        assert_eq!(rows[0].rank_label, "1");
        assert!(!rows[0].tied);
        assert_eq!(rows[1].rank_label, "2");
        assert!(answer_sentence(&rows, 5).starts_with("A leads"));
    }

    fn tie_row(name: &str, rbp: f64) -> RankedProvider {
        RankedProvider {
            rank: 0,
            rank_label: String::new(),
            tied: false,
            name: name.into(),
            rbp,
            rbp_label: format!("{rbp:.3}"),
            ci_low: rbp,
            ci_high: rbp,
            ci_label: "—".into(),
            claims_in_top: 5,
            top_claim_count: 5,
            verify_count: 0,
            cost_label: String::new(),
        }
    }

    #[test]
    fn freshness_halves_the_decay_term_at_sixty_days() {
        let mut c = claim(1, true, "acc", vec![("A", 1.0, ""), ("B", 0.5, "")]);
        let now = c.updated_at + chrono::Duration::days(60);
        let fresh = freshness_factor(&c, c.updated_at);
        let aged = freshness_factor(&c, now);
        assert!((fresh - 1.0).abs() < 1e-9);
        assert!((aged - (0.25 + 0.75 * 0.5)).abs() < 1e-6);
        c.latest_confirmed_at = Some(now);
        assert!((freshness_factor(&c, now) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn generic_baseline_is_excluded_from_the_ranked_table() {
        let c1 = claim(
            1,
            true,
            "acc",
            vec![("A", 1.0, ""), ("B", 0.8, ""), ("curl", 0.2, "")],
        );
        let c2 = claim(
            2,
            true,
            "acc",
            vec![("A", 0.9, ""), ("B", 0.7, ""), ("curl", 0.1, "")],
        );
        let claims = vec![c1, c2];
        let mut selection = deterministic_selection(&claims, "accuracy");
        selection.claim_ids = vec![Uuid::from_u128(1), Uuid::from_u128(2)];
        let names = vec![
            ("A".into(), vec!["A".into()]),
            ("B".into(), vec!["B".into()]),
            ("curl".into(), vec!["curl".into()]),
        ];
        let result = rank_providers(&claims, &selection, &names);
        assert!(result.ranked.iter().all(|r| r.name != "curl"));
        assert!(result.baselines.iter().any(|r| r.name == "curl"));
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

    #[test]
    fn reported_stderr_ties_only_a_gap_inside_that_error() {
        let mut c = claim(
            1,
            true,
            "accuracy",
            vec![
                ("Best", 0.95, "CI [0.90, 0.98]"),
                ("Near", 0.93, "CI [0.88, 0.96]"),
                ("Far", 0.80, "CI [0.74, 0.86]"),
            ],
        );
        c.sample_n = None;
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("best"), Some(&1));
        assert_eq!(ranks.get("near"), Some(&1));
        assert_eq!(ranks.get("far"), Some(&3));
    }

    #[test]
    fn no_ci_uses_point_tolerance_not_exact_order() {
        let mut c = claim(
            1,
            true,
            "score",
            vec![("A", 0.91, ""), ("B", 0.90, ""), ("C", 0.70, "")],
        );
        c.sample_n = None;
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("a"), Some(&1));
        assert_eq!(ranks.get("b"), Some(&2));
        assert_eq!(ranks.get("c"), Some(&3));
    }

    #[test]
    fn no_ci_rate_gap_beyond_tolerance_is_not_a_tie() {
        let mut close = claim(
            1,
            true,
            "success rate",
            vec![("A", 0.80, ""), ("B", 0.78, "")],
        );
        close.sample_n = Some(20.0);
        let close_ranks = claim_ranks(&close);
        assert_eq!(close_ranks.get("a"), Some(&1));
        assert_eq!(close_ranks.get("b"), Some(&2));

        let mut far = claim(
            2,
            true,
            "success rate",
            vec![("A", 0.90, ""), ("B", 0.40, "")],
        );
        far.sample_n = Some(80.0);
        let far_ranks = claim_ranks(&far);
        assert_eq!(far_ranks.get("a"), Some(&1));
        assert_eq!(far_ranks.get("b"), Some(&2));
    }

    #[test]
    fn competition_ranking_skips_the_tied_place() {
        let c = claim(
            1,
            true,
            "score",
            vec![
                ("A", 10.0, ""),
                ("B", 8.0, ""),
                ("C", 8.0, ""),
                ("D", 6.0, ""),
            ],
        );
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("a"), Some(&1));
        assert_eq!(ranks.get("b"), Some(&2));
        assert_eq!(ranks.get("c"), Some(&2));
        assert_eq!(ranks.get("d"), Some(&4));
    }

    #[test]
    fn best_variant_is_the_only_row_ranked_for_a_provider() {
        let c = claim(
            1,
            true,
            "score",
            vec![
                ("A pro", 95.0, ""),
                ("A realtime", 92.0, ""),
                ("B", 91.0, ""),
                ("C", 88.0, ""),
            ],
        );
        let groups = vec![
            ("A".into(), vec!["A pro".into(), "A realtime".into()]),
            ("B".into(), vec!["B".into()]),
            ("C".into(), vec!["C".into()]),
        ];
        let ranks = claim_ranks_with_groups(&c, &groups);
        assert_eq!(ranks.get("a"), Some(&1));
        assert_eq!(ranks.get("b"), Some(&2));
        assert_eq!(ranks.get("c"), Some(&3));
        assert_eq!(ranks.get("a pro"), Some(&1));
        assert_eq!(ranks.get("a realtime"), Some(&1));
    }

    #[test]
    fn ties_are_not_chained_through_a_neighbor() {
        // 100 ~ 99.4 and 99.4 ~ 98.8, but 100 and 98.8 differ by more than 1%.
        let c = claim(
            1,
            true,
            "score",
            vec![("A", 100.0, ""), ("B", 99.4, ""), ("C", 98.8, "")],
        );
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("a"), Some(&1));
        assert_eq!(ranks.get("b"), Some(&1));
        assert_eq!(ranks.get("c"), Some(&3));
    }

    #[test]
    fn access_ndcg_point_values_are_not_one_bucket() {
        let c = claim(
            1,
            true,
            "nDCG@5",
            vec![
                ("P1", 95.38, ""),
                ("P2", 91.61, ""),
                ("P3", 88.3, ""),
                ("P4", 87.54, ""),
                ("P5", 85.16, ""),
                ("P6", 77.71, ""),
                ("P7", 76.59, ""),
                ("P8", 75.42, ""),
                ("P9", 69.34, ""),
            ],
        );
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("p1"), Some(&1));
        assert_eq!(ranks.get("p2"), Some(&2));
        // 88.3 and 87.54 differ by 0.76, inside the 1% fallback band.
        assert_eq!(ranks.get("p3"), Some(&3));
        assert_eq!(ranks.get("p4"), Some(&3));
        assert_eq!(ranks.get("p5"), Some(&5));
        assert_eq!(ranks.get("p6"), Some(&6));
        assert_eq!(ranks.get("p7"), Some(&7));
        assert_eq!(ranks.get("p8"), Some(&8));
        assert_eq!(ranks.get("p9"), Some(&9));
        let distinct: std::collections::HashSet<u32> = ranks.values().copied().collect();
        assert!(distinct.len() >= 8, "{ranks:?}");
    }

    #[test]
    fn fetch_working_response_point_values_get_distinct_ranks() {
        let c = claim(
            1,
            true,
            "working response",
            vec![
                ("P1", 97.8, ""),
                ("P2", 93.9, ""),
                ("P3", 90.0, ""),
                ("P4", 84.4, ""),
                ("P5", 76.7, ""),
                ("P6", 72.2, ""),
                ("P7", 70.0, ""),
                ("P8", 61.1, ""),
            ],
        );
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("p1"), Some(&1));
        assert_eq!(ranks.get("p2"), Some(&2));
        assert_eq!(ranks.get("p3"), Some(&3));
        assert_eq!(ranks.get("p4"), Some(&4));
        assert_eq!(ranks.get("p5"), Some(&5));
        assert_eq!(ranks.get("p6"), Some(&6));
        assert_eq!(ranks.get("p7"), Some(&7));
        assert_eq!(ranks.get("p8"), Some(&8));
    }

    #[test]
    fn filled_wilson_interval_does_not_widen_a_tie() {
        let mut c = claim(
            1,
            true,
            "success rate",
            vec![("A", 90.0, ""), ("B", 70.0, "")],
        );
        c.sample_n = Some(20.0);
        fill_missing_cis(&mut c.rows, c.sample_n, Some("%"), &c.metric);
        assert!(c.rows.iter().all(|r| r.ci_low.is_some() && !r.ci_reported));
        let ranks = claim_ranks(&c);
        assert_eq!(ranks.get("a"), Some(&1));
        assert_eq!(ranks.get("b"), Some(&2));
    }

    fn battle_fixture(kind: &str) -> (Vec<LeaderboardClaim>, &'static str) {
        let providers = ["P-a", "P-b", "P-c", "P-d", "P-e", "P-f"];
        let metrics: &[&str] = match kind {
            "search" => &[
                "nDCG@5",
                "answer accuracy",
                "answer presence",
                "recall",
                "hit@1",
            ],
            "fetch" => &[
                "success rate",
                "working response",
                "fact recall",
                "structure fidelity",
                "pass rate",
            ],
            _ => &["accuracy", "answer presence", "recall"],
        };
        let mut claims = Vec::new();
        for (i, metric) in metrics.iter().enumerate() {
            let rows = providers
                .iter()
                .enumerate()
                .filter(|(j, _)| (i + j) % 5 != 0)
                .map(|(j, name)| {
                    let score = 0.55 + ((i * 3 + j * 5) % 40) as f64 / 100.0;
                    (*name, score, "")
                })
                .collect();
            let mut c = claim(i as u128 + 1, true, metric, rows);
            c.verify_count = 1 + (i as i32 % 3);
            c.sample_n = Some(40.0 + i as f64 * 10.0);
            claims.push(c);
        }
        let title = match kind {
            "fetch" => "What is the best fetch API?",
            "search" => "What is the best search API?",
            _ => "What is the best access API?",
        };
        (claims, title)
    }

    fn rank_signature(claims: &[LeaderboardClaim], title: &str) -> Vec<(String, String)> {
        let selection = deterministic_selection(claims, title);
        let names: Vec<(String, Vec<String>)> = claims
            .iter()
            .flat_map(|c| c.rows.iter().map(|r| r.solution.clone()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|name| (name.clone(), vec![name]))
            .collect();
        let result = rank_providers(claims, &selection, &names);
        result
            .ranked
            .iter()
            .map(|r| (r.name.clone(), format!("{:.6}", r.rbp)))
            .collect()
    }

    fn rename_providers(
        claims: &[LeaderboardClaim],
        map: &[(&str, &str)],
    ) -> Vec<LeaderboardClaim> {
        claims
            .iter()
            .cloned()
            .map(|mut claim| {
                for row in &mut claim.rows {
                    if let Some((_, to)) = map.iter().find(|(from, _)| *from == row.solution) {
                        row.solution = (*to).to_string();
                    }
                }
                claim
            })
            .collect()
    }

    #[test]
    fn provider_blind_permutation_preserves_ranking() {
        let map = [
            ("P-a", "tok-19"),
            ("P-b", "tok-03"),
            ("P-c", "tok-77"),
            ("P-d", "tok-11"),
            ("P-e", "tok-42"),
            ("P-f", "tok-08"),
        ];
        for kind in ["search", "fetch", "access"] {
            let (claims, title) = battle_fixture(kind);
            let before = rank_signature(&claims, title);
            let renamed = rename_providers(&claims, &map);
            let after = rank_signature(&renamed, title);
            let mapped: Vec<(String, String)> = before
                .iter()
                .map(|(name, score)| {
                    let to = map.iter().find(|(from, _)| from == name).unwrap().1;
                    (to.to_string(), score.clone())
                })
                .collect();
            assert_eq!(mapped, after, "{kind}");
        }
    }

    #[test]
    fn swapping_two_provider_values_swaps_their_ranks() {
        let (mut claims, title) = battle_fixture("search");
        for claim in &mut claims {
            for name in ["P-a", "P-b"] {
                if !claim.rows.iter().any(|r| r.solution == name) {
                    claim.rows.push(LeaderboardContender {
                        solution: name.into(),
                        score: 0.5,
                        score_label: "0.5".into(),
                        notes: String::new(),
                        cost_label: String::new(),
                        ci_low: None,
                        ci_high: None,
                        ci_reported: false,
                        is_baseline: false,
                        role: None,
                    });
                }
            }
            let i = claim.rows.iter().position(|r| r.solution == "P-a").unwrap();
            let j = claim.rows.iter().position(|r| r.solution == "P-b").unwrap();
            let score = claim.rows[i].score;
            claim.rows[i].score = claim.rows[j].score;
            claim.rows[j].score = score;
        }
        let (mut original, _) = battle_fixture("search");
        for claim in &mut original {
            for name in ["P-a", "P-b"] {
                if !claim.rows.iter().any(|r| r.solution == name) {
                    claim.rows.push(LeaderboardContender {
                        solution: name.into(),
                        score: 0.5,
                        score_label: "0.5".into(),
                        notes: String::new(),
                        cost_label: String::new(),
                        ci_low: None,
                        ci_high: None,
                        ci_reported: false,
                        is_baseline: false,
                        role: None,
                    });
                }
            }
        }
        let before = rank_signature(&original, title);
        let after = rank_signature(&claims, title);
        let rank_of =
            |sig: &[(String, String)], name: &str| sig.iter().position(|(n, _)| n == name).unwrap();
        assert_eq!(rank_of(&before, "P-a"), rank_of(&after, "P-b"));
        assert_eq!(rank_of(&before, "P-b"), rank_of(&after, "P-a"));
    }

    #[test]
    fn author_identity_does_not_change_claim_weight() {
        let mut plain = claim(
            1,
            true,
            "accuracy",
            vec![("P-a", 0.9, ""), ("P-b", 0.8, "")],
        );
        let baseline = claim_weight(&plain);
        plain.author_name = "KrabArena".into();
        assert!((claim_weight(&plain) - baseline).abs() < 1e-12);
        plain.author_name = "other-author".into();
        assert!((claim_weight(&plain) - baseline).abs() < 1e-12);
    }

    #[test]
    fn self_verification_is_not_independent() {
        let mut claim = claim(
            1,
            true,
            "accuracy",
            vec![("P-a", 0.9, ""), ("P-b", 0.8, "")],
        );
        claim.verification_detail_known = true;
        claim.verify_count = 2;
        claim.self_verify_count = 2;
        claim.independent_verify_count = 0;
        assert_eq!(verification_status(&claim), "self-verified");
        claim.independent_verify_count = 1;
        assert_eq!(verification_status(&claim), "independently verified");
    }

    #[test]
    fn jev_summary_anonymizes_provider_labels() {
        let (claims, _) = battle_fixture("search");
        let refs: Vec<&LeaderboardClaim> = claims.iter().collect();
        let labels = provider_label_map(&refs);
        let summary = anonymized_claim_summary(&claims[0], &labels);
        let text = summary.to_string();
        assert!(!text.contains("P-a"));
        assert!(text.contains("P1") || text.contains("\"provider\""));
        let core = anonymized_core_labels(&core_contenders(&refs), &labels);
        assert!(core.iter().all(|label| label.starts_with('P')));
    }

    #[test]
    fn scoring_sources_stay_provider_blind() {
        // The denylist lives in scripts/lint_leaderboard_vendors.py so this
        // fixture does not itself name a vendor. Here we only require that
        // selection and ranking ignore the author label.
        let mut claim = claim(
            1,
            true,
            "accuracy",
            vec![("P-a", 0.9, ""), ("P-b", 0.7, "")],
        );
        let before = claim_weight(&claim);
        claim.author_name = "platform".into();
        assert!((claim_weight(&claim) - before).abs() < 1e-12);
    }
}
