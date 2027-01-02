//! Load live Battle / Claim / compare snapshots for OG cards,
//! share bars, and badges. Uses the same ranking the public pages use.

use uuid::Uuid;

use crate::models::battle::{BATTLE_COLUMNS, BattleRow, parse_solutions};
use crate::models::claim::{CLAIM_COLUMNS, ClaimRow};
use crate::services::share_kit::{
    ShareKind, ShareRow, ShareSnapshot, enrich_rows, parse_ci_pair, parse_metric_value,
    plain_question,
};
use crate::web::pages::{
    ClaimCardView, LeaderboardMatrixView, apply_battle_logos, battle_rbp_leaderboard,
    claim_verdict_line, load_public_battle_claims, newest_measured_claim, sample_phrase,
    wins_matrix_from_claims,
};

pub async fn battle_matrix_snapshot(
    pool: &sqlx::PgPool,
    id_or_slug: &str,
) -> Option<(BattleRow, LeaderboardMatrixView)> {
    let battle = load_battle(pool, id_or_slug).await?;
    let claims_with_author = load_public_battle_claims(pool, battle.id).await;
    let solutions = parse_solutions(&battle.solutions);
    let matrix = wins_matrix_from_claims(
        &claims_with_author,
        &solutions,
        battle.presentation_config.as_ref(),
    );
    let board = battle_rbp_leaderboard(pool, battle.id, &battle.title, &matrix).await;
    Some((battle, board.matrix))
}

pub async fn battle_snapshot(
    pool: &sqlx::PgPool,
    public_base_url: &str,
    id_or_slug: &str,
) -> Option<(BattleRow, ShareSnapshot)> {
    let battle = load_battle(pool, id_or_slug).await?;
    let claims_with_author = load_public_battle_claims(pool, battle.id).await;
    let solutions = parse_solutions(&battle.solutions);
    let matrix = wins_matrix_from_claims(
        &claims_with_author,
        &solutions,
        battle.presentation_config.as_ref(),
    );
    let mut claims: Vec<ClaimCardView> = claims_with_author
        .iter()
        .map(|c| {
            ClaimCardView::from_row_with_author(
                &c.row,
                c.author_display_name.as_deref(),
                c.author_avatar_url.clone(),
            )
        })
        .collect();
    for claim in claims.iter_mut() {
        apply_battle_logos(&solutions, &mut claim.leaderboard);
    }
    let board = battle_rbp_leaderboard(pool, battle.id, &battle.title, &matrix).await;
    let mut ranked = board.ranked;
    let answer_lead = board.answer;
    let patterns = crate::services::solution_names::load_vendor_patterns(pool)
        .await
        .unwrap_or_default();
    for row in &mut ranked {
        if row.logo_url.is_none() {
            row.logo_url = resolve_logo_url(&row.solution_name, &solutions, &patterns);
        }
    }
    let claim_count = claims.len() as i64;
    let _verify_count: i64 = claims.iter().map(|c| c.verify_count as i64).sum();
    let newest = newest_measured_claim(&claims);
    let higher_is_better = true;
    let metric_name = "rank-biased precision".to_string();
    let sample_label = newest
        .and_then(sample_phrase)
        .map(|s| format!("n = {s}"))
        .unwrap_or_else(|| {
            if claim_count == 0 {
                String::new()
            } else if claim_count == 1 {
                "n = 1 Claim".into()
            } else {
                format!("n = {claim_count} Claims")
            }
        });
    let path = battle.slug.clone().unwrap_or_else(|| battle.id.to_string());
    let rows = ranked
        .iter()
        .map(|r| {
            let mut row = ShareRow::new(
                r.rank,
                r.solution_name.clone(),
                r.metric_label.clone(),
                parse_metric_value(&r.metric_label),
            );
            row.logo_url = r.logo_url.clone();
            row.logo_initials = r.logo_initials.clone();
            row.logo_color = r.logo_color.clone();
            if row.logo_url.is_none() {
                row.logo_url = resolve_logo_url(&row.name, &solutions, &patterns);
            }
            if let Some((lo, hi)) = parse_ci_pair(&r.ci_label) {
                row.ci_low = Some(lo);
                row.ci_high = Some(hi);
            }
            row
        })
        .collect();
    let mut snapshot = ShareSnapshot {
        kind: ShareKind::Battle,
        title: battle.title.clone(),
        question: plain_question(ShareKind::Battle, &battle.title, &metric_name),
        verdict: answer_lead,
        canonical_url: format!("{}/battles/{}", public_base_url.trim_end_matches('/'), path),
        sample_label,
        metric_name,
        higher_is_better,
        metric_unit: String::new(),
        card_kind: crate::services::share_kit::ClaimCardKind::Rate,
        updated_at: battle.updated_at,
        rows,
    };
    enrich_rows(&mut snapshot);
    Some((battle, snapshot))
}

pub async fn claim_snapshot(
    pool: &sqlx::PgPool,
    public_base_url: &str,
    id_or_slug: &str,
) -> Option<(ClaimRow, ShareSnapshot)> {
    let claim = load_public_claim(pool, id_or_slug).await?;
    let mut view = ClaimCardView::from_row_with_author(&claim, None, None);
    let mut battle_title = String::new();
    if let Some(bid) = claim.battle_id {
        if let Ok(Some((solutions, title))) = sqlx::query_as::<_, (serde_json::Value, String)>(
            "SELECT solutions, title FROM battles WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(bid)
        .fetch_optional(pool)
        .await
        {
            apply_battle_logos(&parse_solutions(&solutions), &mut view.leaderboard);
            battle_title = title;
        }
    }
    let patterns = crate::services::solution_names::load_vendor_patterns(pool)
        .await
        .unwrap_or_default();
    crate::web::pages::apply_vendor_logo_fallback(&patterns, &mut view.leaderboard);
    let verdict = claim_verdict_line(&view);
    let higher_is_better = view
        .benchmark
        .as_ref()
        .map(|b| b.higher_is_better)
        .unwrap_or(true);
    let metric_name = view
        .benchmark
        .as_ref()
        .map(|b| b.metric.clone())
        .unwrap_or_default();
    let sample_label = claim_sample_label(&view, claim.claim_structure.as_ref());
    let path = claim.slug.clone().unwrap_or_else(|| claim.id.to_string());
    let mut rows: Vec<ShareRow> = view
        .leaderboard
        .iter()
        .map(|r| {
            let mut row = ShareRow::new(
                r.rank,
                r.solution.clone(),
                r.score_label.clone(),
                if r.score.is_finite() {
                    Some(r.score)
                } else {
                    parse_metric_value(&r.score_label)
                },
            );
            row.logo_url = r.logo_url.clone();
            row.logo_initials = r.logo_initials.clone();
            row.logo_color = r.logo_color.clone();
            if row.logo_url.is_none() {
                row.logo_url = resolve_logo_url(&row.name, &[], &patterns);
            }
            if let Some((lo, hi)) = parse_ci_pair(&r.notes) {
                row.ci_low = Some(lo);
                row.ci_high = Some(hi);
            }
            row
        })
        .collect();
    rows.sort_by_key(|r| r.rank);
    let question = if battle_title.trim().is_empty() {
        view.claim_title.clone()
    } else {
        battle_title
    };
    let mut snapshot = ShareSnapshot {
        kind: ShareKind::Claim,
        title: view.claim_title,
        question,
        verdict,
        canonical_url: format!("{}/claims/{}", public_base_url.trim_end_matches('/'), path),
        sample_label,
        metric_name,
        higher_is_better,
        metric_unit: view
            .benchmark
            .as_ref()
            .and_then(|b| b.metric_unit.clone())
            .unwrap_or_default(),
        card_kind: crate::services::share_kit::ClaimCardKind::Rate,
        updated_at: claim.updated_at,
        rows,
    };
    enrich_rows(&mut snapshot);
    if let Some(structure) = claim.claim_structure.as_ref() {
        crate::services::share_kit::attach_claim_metrics(&mut snapshot, structure);
    } else {
        snapshot.card_kind = crate::services::share_kit::classify_claim_card(&snapshot);
    }
    Some((claim, snapshot))
}

/// One Claim row on a Compare OG card.
#[derive(Debug, Clone)]
pub struct CompareOgRow {
    pub benchmark: String,
    pub metric: String,
    pub direction: String,
    pub left_label: String,
    pub right_label: String,
    pub left_value: f64,
    pub right_value: f64,
    /// `left`, `right`, or `tie`.
    pub outcome: String,
}

/// Head-to-head Compare card across the Claims two providers share in one Battle.
#[derive(Debug, Clone)]
pub struct CompareOgCard {
    pub question: String,
    pub summary: String,
    pub left_name: String,
    pub right_name: String,
    pub left_logo: Option<String>,
    pub right_logo: Option<String>,
    pub rows: Vec<CompareOgRow>,
    pub footer: String,
    pub canonical_url: String,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// Live head-to-head card for `/og/compare/<pair>`.
pub async fn compare_og_card(
    pool: &sqlx::PgPool,
    public_base_url: &str,
    pair: &str,
) -> Option<CompareOgCard> {
    let key = pair.trim_end_matches(".png");
    let (left_slug, right_slug) = crate::services::intent_pages::parse_compare_slug(key)?;
    let canonical = crate::services::intent_pages::canonical_compare_slug(&left_slug, &right_slug)?;
    let corpus = crate::services::intent_pages::load_corpus(pool).await;
    let claims = corpus.compare_claims(&canonical)?;
    if claims.is_empty() {
        return None;
    }
    let left = corpus.vendor_by_slug(&left_slug)?;
    let right = corpus.vendor_by_slug(&right_slug)?;

    // One Battle: the Battle where these two share the most Claims.
    // Ties go to the Battle of the newest shared Claim.
    let mut by_battle: std::collections::BTreeMap<
        String,
        Vec<&crate::services::intent_pages::MeasuredClaim>,
    > = std::collections::BTreeMap::new();
    for claim in &claims {
        let key = claim
            .battle_slug
            .clone()
            .or_else(|| claim.battle_id.map(|id| id.to_string()))
            .unwrap_or_else(|| "standalone".into());
        by_battle.entry(key).or_default().push(*claim);
    }
    let newest_battle = claims[0]
        .battle_slug
        .clone()
        .or_else(|| claims[0].battle_id.map(|id| id.to_string()))
        .unwrap_or_else(|| "standalone".into());
    let battle_key = by_battle
        .iter()
        .max_by(|a, b| {
            a.1.len()
                .cmp(&b.1.len())
                .then_with(|| (a.0 == &newest_battle).cmp(&(b.0 == &newest_battle)))
        })
        .map(|(k, _)| k.clone())?;
    let battle_claims = by_battle.get(&battle_key)?;
    let battle_title = battle_claims
        .iter()
        .find_map(|c| c.battle_title.clone())
        .unwrap_or_default();
    let metric_for_title = battle_claims
        .first()
        .map(|c| c.metric.clone())
        .unwrap_or_default();

    let mut left_wins = 0usize;
    let mut right_wins = 0usize;
    let mut ties = 0usize;
    let mut rows = Vec::new();
    for claim in battle_claims.iter() {
        let Some(lr) = crate::services::intent_pages::row_for(claim, &left.identity) else {
            continue;
        };
        let Some(rr) = crate::services::intent_pages::row_for(claim, &right.identity) else {
            continue;
        };
        let outcome = crate::services::intent_pages::compare_claim_outcome(claim, lr, rr);
        match outcome {
            "left" => left_wins += 1,
            "right" => right_wins += 1,
            _ => ties += 1,
        }
        if rows.len() < 5 {
            let benchmark = short_benchmark(if claim.benchmark_name.trim().is_empty() {
                &claim.title
            } else {
                &claim.benchmark_name
            });
            rows.push(CompareOgRow {
                benchmark,
                metric: crate::services::intent_pages::plain_metric_label(&claim.metric),
                direction: if claim.higher_is_better {
                    "higher wins".into()
                } else {
                    "lower wins".into()
                },
                left_label: crate::services::format_metric::format_metric_compact(
                    lr.score,
                    claim.metric_unit.as_deref(),
                    Some(&claim.metric),
                ),
                right_label: crate::services::format_metric::format_metric_compact(
                    rr.score,
                    claim.metric_unit.as_deref(),
                    Some(&claim.metric),
                ),
                left_value: lr.score,
                right_value: rr.score,
                outcome: outcome.to_string(),
            });
        }
    }
    if rows.is_empty() {
        return None;
    }
    let summary = format!(
        "{} wins {}, {} wins {}, {} tie{}",
        left.display_name,
        left_wins,
        right.display_name,
        right_wins,
        ties,
        if ties == 1 { "" } else { "s" }
    );
    let shown = rows.len();
    let total = left_wins + right_wins + ties;
    let footer = if total > shown {
        format!("{shown} of {total} shared Claims")
    } else {
        format!("{total} shared Claim{}", if total == 1 { "" } else { "s" })
    };
    let patterns = crate::services::solution_names::load_vendor_patterns(pool)
        .await
        .unwrap_or_default();
    let solutions = if let Some(battle_id) = battle_claims.iter().find_map(|c| c.battle_id) {
        sqlx::query_as::<_, (serde_json::Value,)>(
            "SELECT solutions FROM battles WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(battle_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .map(|(raw,)| parse_solutions(&raw))
        .unwrap_or_default()
    } else {
        Vec::new()
    };
    Some(CompareOgCard {
        question: crate::services::share_kit::compare_question(
            &left.display_name,
            &right.display_name,
            &battle_title,
            &metric_for_title,
        ),
        summary,
        left_logo: resolve_logo_url(&left.display_name, &solutions, &patterns),
        right_logo: resolve_logo_url(&right.display_name, &solutions, &patterns),
        left_name: left.display_name.clone(),
        right_name: right.display_name.clone(),
        rows,
        footer,
        canonical_url: format!(
            "{}/compare/{}",
            public_base_url.trim_end_matches('/'),
            canonical
        ),
        updated_at: battle_claims
            .iter()
            .map(|c| c.updated_at)
            .max()
            .unwrap_or_else(chrono::Utc::now),
    })
}

/// Live head-to-head snapshot for the Compare page share bar.
pub async fn compare_snapshot(
    pool: &sqlx::PgPool,
    public_base_url: &str,
    pair: &str,
) -> Option<ShareSnapshot> {
    let key = pair.trim_end_matches(".png");
    let (left, right) = crate::services::intent_pages::parse_compare_slug(key)?;
    let canonical = crate::services::intent_pages::canonical_compare_slug(&left, &right)?;
    let corpus = crate::services::intent_pages::load_corpus(pool).await;
    let page = crate::services::intent_pages::build_compare_page(&corpus, &canonical)?;
    let mut snapshot = compare_share_snapshot(&page, public_base_url);
    if let Some(claims) = corpus.compare_claims(&canonical)
        && let Some(latest) = claims.first()
        && let Some((_, claim_snap)) = claim_snapshot(pool, public_base_url, &latest.slug).await
    {
        if crate::services::share_kit::sample_n(&claim_snap.sample_label).is_some() {
            snapshot.sample_label = claim_snap.sample_label.clone();
        }
        if !claim_snap.metric_name.is_empty() {
            snapshot.metric_name = claim_snap.metric_name.clone();
        }
        for row in &mut snapshot.rows {
            if let Some(src) = claim_snap.rows.iter().find(|r| {
                crate::services::share_kit::vendor_matches(&row.name, &r.name)
                    || crate::services::intent_pages::vendor_identity(&r.name)
                        == crate::services::intent_pages::vendor_identity(&row.name)
            }) {
                row.ci_low = src.ci_low;
                row.ci_high = src.ci_high;
                if row.logo_url.is_none() {
                    row.logo_url = src.logo_url.clone();
                }
            }
        }
        crate::services::share_kit::enrich_rows(&mut snapshot);
    }
    if let Ok(patterns) = crate::services::solution_names::load_vendor_patterns(pool).await {
        for row in &mut snapshot.rows {
            if row.logo_url.is_none() {
                row.logo_url = resolve_logo_url(&row.name, &[], &patterns);
            }
        }
    }
    Some(snapshot)
}

pub fn compare_share_snapshot(
    page: &crate::services::intent_pages::ComparePage,
    public_base_url: &str,
) -> ShareSnapshot {
    let mut rows = vec![
        ShareRow::new(
            page.left_rank,
            page.left_name.clone(),
            page.left_score_label.clone(),
            Some(page.left_score),
        ),
        ShareRow::new(
            page.right_rank,
            page.right_name.clone(),
            page.right_score_label.clone(),
            Some(page.right_score),
        ),
    ];
    rows.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.name.cmp(&b.name)));
    let mut snapshot = ShareSnapshot {
        kind: ShareKind::Compare,
        title: page.h1.clone(),
        question: crate::services::share_kit::compare_question(
            &page.left_name,
            &page.right_name,
            page.claim_rows
                .first()
                .map(|r| r.battle_title.as_str())
                .unwrap_or(page.h1.as_str()),
            &page.latest_metric,
        ),
        verdict: page.verdict.clone(),
        canonical_url: format!(
            "{}/compare/{}",
            public_base_url.trim_end_matches('/'),
            page.pair_slug
        ),
        sample_label: page.sample_label.clone(),
        metric_name: page.latest_metric.clone(),
        higher_is_better: page.higher_is_better,
        metric_unit: String::new(),
        card_kind: crate::services::share_kit::ClaimCardKind::Rate,
        updated_at: page.updated_at,
        rows,
    };
    enrich_rows(&mut snapshot);
    snapshot
}

fn short_benchmark(name: &str) -> String {
    let cut = name.split([':', ',', '—']).next().unwrap_or(name).trim();
    if cut.chars().count() <= 36 {
        cut.to_string()
    } else {
        let mut out: String = cut.chars().take(35).collect();
        out.push('…');
        out
    }
}

fn claim_sample_label(
    view: &crate::web::pages::ClaimCardView,
    structure: Option<&serde_json::Value>,
) -> String {
    let mut hay = String::new();
    if let Some(b) = view.benchmark.as_ref() {
        hay.push_str(&b.dataset);
        hay.push(' ');
        hay.push_str(&b.name);
    }
    if let Some(structure) = structure {
        if let Some(dataset) = structure
            .pointer("/benchmark/dataset")
            .and_then(|v| v.as_str())
        {
            hay.push(' ');
            hay.push_str(dataset);
        }
    }
    for row in &view.leaderboard {
        hay.push(' ');
        hay.push_str(&row.notes);
    }
    crate::services::share_kit::sample_label_from_text(&hay).unwrap_or_default()
}

/// Resolve a provider logo without hotlinking at paint time.
/// Prefer a battle-curated self-hosted URL, then the vendor map, then
/// a Google S2 favicon URL that the OG route fetches and caches.
pub(crate) fn resolve_logo_url(
    name: &str,
    solutions: &[crate::models::battle::BattleSolution],
    patterns: &[crate::services::solution_names::CompiledVendor],
) -> Option<String> {
    use crate::services::solution_names::{
        is_self_hosted_logo, lookup_vendor, lookup_vendor_logo, normalize_name,
    };
    let key = normalize_name(name);
    if !key.is_empty() {
        if let Some(url) = solutions.iter().find_map(|s| {
            let url = s.logo_url.as_deref()?;
            if !is_self_hosted_logo(url) {
                return None;
            }
            let sol = s.name_normalized.as_str();
            if sol == key || sol.starts_with(&key) || key.starts_with(sol) {
                Some(url.to_string())
            } else {
                None
            }
        }) {
            return Some(url);
        }
        if let Some(url) = solutions.iter().find_map(|s| {
            let site = s.website_url.as_deref()?;
            let sol = s.name_normalized.as_str();
            if sol == key || sol.starts_with(&key) || key.starts_with(sol) {
                domain_from_url(site).map(|d| favicon_url(&d))
            } else {
                None
            }
        }) {
            return Some(url);
        }
    }
    if let Some(resolved) = lookup_vendor_logo(name, patterns) {
        return Some(resolved.url);
    }
    if let Some(vendor) = lookup_vendor(name, patterns) {
        return Some(favicon_url(&vendor.domain));
    }
    vendor_domain_mentioned(name, patterns)
        .or_else(|| static_vendor_domain(name).map(str::to_string))
        .map(|domain| favicon_url(&domain))
}

fn static_vendor_domain(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    const VENDORS: &[(&str, &str)] = &[
        ("keenable", "keenable.ai"),
        ("firecrawl", "firecrawl.dev"),
        ("jina", "jina.ai"),
        ("tinyfish", "tinyfish.ai"),
        ("browserbase", "browserbase.com"),
        ("context.dev", "context.dev"),
        ("contextdev", "context.dev"),
        ("tavily", "tavily.com"),
        ("you.com", "you.com"),
        ("exa", "exa.ai"),
    ];
    VENDORS
        .iter()
        .find(|(stem, _)| lower.contains(stem))
        .map(|(_, domain)| *domain)
}

/// Match a vendor when the solution name carries a variant suffix,
/// such as `Keenable realtime` or `Browserbase raw+trafilatura`.
fn vendor_domain_mentioned(
    name: &str,
    patterns: &[crate::services::solution_names::CompiledVendor],
) -> Option<String> {
    let lower = name.to_ascii_lowercase();
    patterns.iter().find_map(|vendor| {
        let stem = vendor.domain.split('.').next().unwrap_or("");
        if stem.len() >= 4 && lower.contains(stem) {
            Some(vendor.domain.clone())
        } else {
            None
        }
    })
}

fn favicon_url(domain: &str) -> String {
    format!(
        "https://www.google.com/s2/favicons?domain={}&sz=64",
        urlencoding::encode(domain)
    )
}

fn domain_from_url(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split('/').next()?.split(':').next()?.trim();
    if host.is_empty() {
        None
    } else {
        Some(host.trim_start_matches("www.").to_string())
    }
}

async fn load_battle(pool: &sqlx::PgPool, id_or_slug: &str) -> Option<BattleRow> {
    let key = id_or_slug.trim_end_matches(".png");
    let by_id =
        format!("SELECT {BATTLE_COLUMNS} FROM battles WHERE id = $1 AND deleted_at IS NULL");
    let by_slug =
        format!("SELECT {BATTLE_COLUMNS} FROM battles WHERE slug = $1 AND deleted_at IS NULL");
    if let Ok(uuid) = key.parse::<Uuid>() {
        sqlx::query_as::<_, BattleRow>(&by_id)
            .bind(uuid)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
    } else {
        sqlx::query_as::<_, BattleRow>(&by_slug)
            .bind(key)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
    }
}

async fn load_public_claim(pool: &sqlx::PgPool, id_or_slug: &str) -> Option<ClaimRow> {
    let key = id_or_slug.trim_end_matches(".png");
    let by_id = format!("SELECT {CLAIM_COLUMNS} FROM claims WHERE id = $1 AND deleted_at IS NULL");
    let by_slug =
        format!("SELECT {CLAIM_COLUMNS} FROM claims WHERE slug = $1 AND deleted_at IS NULL");
    let claim = if let Ok(uuid) = key.parse::<Uuid>() {
        sqlx::query_as::<_, ClaimRow>(&by_id)
            .bind(uuid)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
    } else {
        sqlx::query_as::<_, ClaimRow>(&by_slug)
            .bind(key)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
    }?;
    if crate::services::claim_visibility::is_public(claim.visibility.as_deref()) {
        Some(claim)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::solution_names::CompiledVendor;
    use regex::Regex;

    fn vendor(pattern: &str, domain: &str) -> CompiledVendor {
        CompiledVendor {
            regex: Regex::new(&format!("(?i){pattern}")).unwrap(),
            domain: domain.into(),
            stored_url: None,
            brand_color: None,
        }
    }

    #[test]
    fn variant_names_resolve_vendor_favicons() {
        // Bug: "Keenable realtime", "Firecrawl scrape", and
        // "Browserbase raw+trafilatura" rendered as letter tiles.
        let patterns = vec![
            vendor(r"^keenable\b", "keenable.ai"),
            vendor(r"^exa\b", "exa.ai"),
        ];
        for (name, domain) in [
            ("Keenable realtime", "keenable.ai"),
            ("Firecrawl scrape", "firecrawl.dev"),
            ("Firecrawl maxAge=0 (diag.)", "firecrawl.dev"),
            ("Jina Reader", "jina.ai"),
            ("TinyFish", "tinyfish.ai"),
            ("Browserbase raw+trafilatura", "browserbase.com"),
        ] {
            let url = resolve_logo_url(name, &[], &patterns).expect(name);
            assert!(
                url.contains(domain),
                "{name} resolved to {url}, expected {domain}"
            );
        }
    }
}
