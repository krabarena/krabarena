//! Embeddable Battle badges: `/badge/battle/{slug}/{vendor}.svg`.
//!
//! Always reads live leaderboard data. Cache for a few minutes so a
//! vendor README stays reasonably fresh without hitting the DB on
//! every image load.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;

use crate::AppState;
use crate::services::share_kit::{badge_rank_label, badge_svg, badge_svg_ranked, vendor_matches};
use crate::services::share_snapshot::battle_snapshot;

/// `GET /badge/battle/{slug}/{vendor}.svg`
pub async fn battle_vendor_badge(
    State(state): State<AppState>,
    Path((slug, vendor)): Path<(String, String)>,
) -> Response {
    let vendor = vendor.trim_end_matches(".svg");
    let Some((battle, snapshot)) =
        battle_snapshot(&state.pool, &state.public_base_url, &slug).await
    else {
        return not_found();
    };
    let Some(row) = snapshot
        .rows
        .iter()
        .find(|r| vendor_matches(vendor, &r.name))
    else {
        return not_found();
    };
    let svg = badge_svg_ranked(
        &battle.title,
        &badge_rank_label(row),
        &row.metric_label,
        snapshot.updated_at,
    );
    svg_response(svg, StatusCode::OK)
}

fn svg_response(svg: String, status: StatusCode) -> Response {
    let mut resp = Response::new(Body::from(svg));
    *resp.status_mut() = status;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml; charset=utf-8"),
    );
    // Live rank badges: a few minutes of CDN/browser cache, then
    // revalidate. 404s stay shorter so a newly ranked vendor is not
    // stuck as "unranked".
    let cache = if status == StatusCode::OK {
        "public, max-age=180, stale-while-revalidate=600"
    } else {
        "public, max-age=30"
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    resp
}

fn not_found() -> Response {
    svg_response(
        badge_svg("KrabArena", 0, "unranked", chrono::Utc::now()),
        StatusCode::NOT_FOUND,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_ok_and_missing_use_short_public_cache() {
        let ok = svg_response("<svg></svg>".into(), StatusCode::OK);
        assert_eq!(
            ok.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=180, stale-while-revalidate=600")
        );
        let missing = svg_response("<svg></svg>".into(), StatusCode::NOT_FOUND);
        assert_eq!(
            missing
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("public, max-age=30")
        );
    }
}
