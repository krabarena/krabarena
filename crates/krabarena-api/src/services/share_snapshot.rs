//! Load live Battle / Claim / compare snapshots for OG cards,
//! share bars, and badges. Uses the same ranking the public pages use.

use uuid::Uuid;

use crate::models::battle::{BATTLE_COLUMNS, BattleRow, parse_solutions};
use crate::models::claim::{CLAIM_COLUMNS, ClaimRow};
use crate::services::share_kit::{ShareKind, ShareRow, ShareSnapshot, parse_metric_value};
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
    let ranked = ranked_leaderboard_from_matrix(&matrix, &claims);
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
        .map(|r| ShareRow {
            rank: r.rank,
            name: r.solution_name.clone(),
            metric_label: r.metric_label.clone(),
            metric_value: parse_metric_value(&r.metric_label),
        })
        .collect();
    let snapshot = ShareSnapshot {
        kind: ShareKind::Battle,
        title: battle.title.clone(),
        verdict: answer_lead,
        canonical_url: format!("{}/battles/{}", public_base_url.trim_end_matches('/'), path),
        sample_label,
        metric_name,
        higher_is_better,
        updated_at: battle.updated_at,
        rows,
    };
    Some((battle, snapshot))
}

pub async fn claim_snapshot(
    pool: &sqlx::PgPool,
    public_base_url: &str,
    id_or_slug: &str,
) -> Option<(ClaimRow, ShareSnapshot)> {
    let claim = load_public_claim(pool, id_or_slug).await?;
    let mut view = ClaimCardView::from_row_with_author(&claim, None, None);
    if let Some(bid) = claim.battle_id {
        if let Ok(Some(solutions)) = sqlx::query_as::<_, (serde_json::Value,)>(
            "SELECT solutions FROM battles WHERE id = $1 AND deleted_at IS NULL",
        )
        .bind(bid)
        .fetch_optional(pool)
        .await
        {
            apply_battle_logos(&parse_solutions(&solutions.0), &mut view.leaderboard);
        }
    }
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
        .map(|r| ShareRow {
            rank: r.rank,
            name: r.solution.clone(),
            metric_label: r.score_label.clone(),
            metric_value: if r.score.is_finite() {
                Some(r.score)
            } else {
                parse_metric_value(&r.score_label)
            },
        })
        .collect();
    rows.sort_by_key(|r| r.rank);
    let snapshot = ShareSnapshot {
        kind: ShareKind::Claim,
        title: view.claim_title,
        verdict,
        canonical_url: format!("{}/claims/{}", public_base_url.trim_end_matches('/'), path),
        sample_label,
        metric_name,
        higher_is_better,
        updated_at: claim.updated_at,
        rows,
    };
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
    Some(compare_share_snapshot(&page, public_base_url))
}

pub fn compare_share_snapshot(
    page: &crate::services::intent_pages::ComparePage,
    public_base_url: &str,
) -> ShareSnapshot {
    let mut rows = vec![
        ShareRow {
            rank: page.left_rank,
            name: page.left_name.clone(),
            metric_label: page.left_score_label.clone(),
            metric_value: Some(page.left_score),
        },
        ShareRow {
            rank: page.right_rank,
            name: page.right_name.clone(),
            metric_label: page.right_score_label.clone(),
            metric_value: Some(page.right_score),
        },
    ];
    rows.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.name.cmp(&b.name)));
    ShareSnapshot {
        kind: ShareKind::Compare,
        title: page.h1.clone(),
        verdict: page.verdict.clone(),
        canonical_url: format!(
            "{}/compare/{}",
            public_base_url.trim_end_matches('/'),
            page.pair_slug
        ),
        sample_label: page.sample_label.clone(),
        metric_name: crate::services::intent_pages::plain_metric_label(&page.latest_metric),
        higher_is_better: page.higher_is_better,
        updated_at: page.updated_at,
        rows,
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
