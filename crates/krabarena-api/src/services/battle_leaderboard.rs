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

/// Deterministic fallback when JEV is unavailable or over budget.
/// Higher is better. Uses verification, sample size, CI presence,
/// recency, contender coverage, artifact presence, and cost realism.
pub fn deterministic_claim_score(claim: &LeaderboardClaim, battle_title: &str) -> f64 {
    let mut score = 0.0;
    score += relevance(claim, battle_title) * 3.0;
    if claim.verify_count > 0 {
        score += 2.0 + (claim.verify_count as f64).ln_1p();
    }
    if let Some(n) = claim.sample_n {
        score += n.max(1.0).ln_1p();
    }
    if claim.has_ci {
        score += 1.0;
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

pub fn deterministic_selection(claims: &[LeaderboardClaim], battle_title: &str) -> Selection {
    let mut scored: Vec<(&LeaderboardClaim, f64)> = eligible_claims(claims)
        .into_iter()
        .map(|c| (c, deterministic_claim_score(c, battle_title)))
        .collect();
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.updated_at.cmp(&a.0.updated_at))
    });
    let mut claim_scores = BTreeMap::new();
    let mut claim_ids = Vec::new();
    let max = scored.first().map(|s| s.1).unwrap_or(1.0).max(1e-9);
    for (claim, raw) in scored.into_iter().take(TOP_CLAIMS) {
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
            "Deterministic fallback selected {} Claim{} by verification, sample size, confidence intervals, recency, contender coverage, and reproducibility.",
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

    let answer = answer_sentence(&ranked, selection, top_n);
    LeaderboardResult {
        ranked,
        also_measured: also,
        answer,
        selected: selected_links,
        method_note: method_note(selection, top_n),
    }
}

fn method_note(selection: &Selection, top_n: u32) -> String {
    format!(
        "Leaderboard based on {top_n} selected Claim{} using rank-biased precision (p = {RBP_P}). {}",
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
    let leader_lo = rows[0].ci_low;
    let leader_hi = rows[0].ci_high;
    let mut i = 0usize;
    let mut rank = 1u32;
    while i < rows.len() {
        let mut j = i;
        if i == 0 {
            while j + 1 < rows.len()
                && rows[j + 1].ci_low <= leader_hi
                && leader_lo <= rows[j + 1].ci_high
            {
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

fn answer_sentence(ranked: &[RankedProvider], selection: &Selection, top_n: u32) -> String {
    if ranked.is_empty() {
        return "No measured leader yet.".into();
    }
    let leaders: Vec<&RankedProvider> = ranked.iter().filter(|r| r.rank == 1).collect();
    let names: Vec<String> = leaders.iter().map(|r| r.name.clone()).collect();
    let claim_word = if top_n == 1 { "Claim" } else { "Claims" };
    let method = if selection.method == "jev" {
        "JEV-selected"
    } else {
        "selected"
    };
    if names.len() == 1 {
        format!(
            "{} leads on rank-biased precision across the {top_n} {method} {claim_word}.",
            names[0]
        )
    } else {
        format!(
            "{} are tied for first on rank-biased precision across the {top_n} {method} {claim_word}.",
            join_names(&names)
        )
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
        assert!(result.answer.contains("rank-biased precision"));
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
        assert!(result.answer.contains("tied for first"));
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
