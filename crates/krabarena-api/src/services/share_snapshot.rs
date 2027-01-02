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
    ClaimCardView, apply_battle_logos, battle_answer_from_claims, claim_verdict_line,
    load_public_battle_claims, newest_measured_claim, ranked_leaderboard_from_matrix,
    sample_phrase, wins_matrix_from_claims,
};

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
    let mut ranked = ranked_leaderboard_from_matrix(&matrix, &claims);
    let patterns = crate::services::solution_names::load_vendor_patterns(pool)
        .await
        .unwrap_or_default();
    for row in &mut ranked {
        if row.logo_url.is_none() {
            row.logo_url = resolve_logo_url(&row.solution_name, &solutions, &patterns);
        }
    }
    let claim_count = claims.len() as i64;
    let verify_count: i64 = claims.iter().map(|c| c.verify_count as i64).sum();
    let updated_label = battle.updated_at.format("%b %-d, %Y").to_string();
    let (answer_lead, _, _) =
        battle_answer_from_claims(&claims, claim_count, verify_count, Some(&updated_label));
    let newest = newest_measured_claim(&claims);
    let higher_is_better = newest
        .and_then(|c| c.benchmark.as_ref())
        .map(|b| b.higher_is_better)
        .unwrap_or(true);
    let metric_name = newest
        .and_then(|c| c.benchmark.as_ref())
        .map(|b| b.metric.clone())
        .unwrap_or_default();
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
    let sample_label = sample_phrase(&view)
        .map(|s| format!("n = {s}"))
        .unwrap_or_default();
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
    let question_src = if battle_title.trim().is_empty() {
        view.claim_title.clone()
    } else {
        battle_title
    };
    let mut snapshot = ShareSnapshot {
        kind: ShareKind::Claim,
        title: view.claim_title,
        question: plain_question(ShareKind::Claim, &question_src, &metric_name),
        verdict,
        canonical_url: format!("{}/claims/{}", public_base_url.trim_end_matches('/'), path),
        sample_label,
        metric_name,
        higher_is_better,
        updated_at: claim.updated_at,
        rows,
    };
    enrich_rows(&mut snapshot);
    Some((claim, snapshot))
}

/// Live head-to-head snapshot for `/compare/<pair>` and its OG card.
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
        updated_at: page.updated_at,
        rows,
    };
    enrich_rows(&mut snapshot);
    snapshot
}

/// Resolve a provider logo without hotlinking at paint time.
/// Prefer a battle-curated self-hosted URL, then the vendor map, then
/// a Google S2 favicon URL that the OG route fetches and caches.
fn resolve_logo_url(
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
    lookup_vendor(name, patterns).map(|v| favicon_url(&v.domain))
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
