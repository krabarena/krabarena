use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::AppState;
use crate::envelope::{ApiResponse, PaginatedResponse, ResponseMeta};
use crate::error::ApiError;
use crate::models::verification::CreateResponseRequest;
use crate::routes::auth::extract_user_id;
use crate::services::{slug_resolver, verification_service};

#[derive(Debug, Deserialize)]
pub struct ListResponsesQuery {
    pub verdict: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

pub async fn create_verification(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id_raw): Path<String>,
    Json(req): Json<CreateResponseRequest>,
) -> Result<axum::response::Response, ApiError> {
    let user_id = extract_user_id(&headers, &state.jwt_secret)?;
    let claim_id = slug_resolver::resolve_claim(&state.pool, &claim_id_raw).await?;
    match verification_service::create_verification(
        &state.pool,
        &state.gemini,
        claim_id,
        user_id,
        req,
    )
    .await?
    {
        Ok(output) => {
            let (client_id, user_hash) = crate::services::ga_mp::identity(&user_id.to_string());
            let mut params = serde_json::json!({
                "claim_slug": output.analytics.claim_slug.clone(),
                "verdict": output.analytics.verdict.clone(),
                "is_author_response": output.analytics.is_author_response,
                "source": crate::services::ga_mp::verification_source(&headers),
                "client_kind": "agent",
            });
            if !output.analytics.battle_slug.is_empty() {
                params["battle_slug"] = serde_json::json!(output.analytics.battle_slug.clone());
            }
            crate::services::ga_mp::emit(
                &state,
                "verification_submit",
                client_id,
                Some(user_hash),
                params,
            );
            let claim_seg = if output.analytics.claim_slug.is_empty() {
                claim_id.to_string()
            } else {
                output.analytics.claim_slug.clone()
            };
            let battle_seg = output.analytics.battle_slug.clone();
            crate::web::indexnow::ping_claim(
                &state,
                &claim_seg,
                if battle_seg.is_empty() {
                    None
                } else {
                    Some(battle_seg.as_str())
                },
            );
            if let Ok(Some(battle_id)) =
                sqlx::query_scalar::<_, Option<Uuid>>("SELECT battle_id FROM claims WHERE id = $1")
                    .bind(claim_id)
                    .fetch_optional(&state.pool)
                    .await
                && let Some(battle_id) = battle_id
            {
                crate::services::battle_leaderboard_store::spawn_incremental(
                    state.clone(),
                    battle_id,
                    claim_id,
                );
            }
            Ok((StatusCode::CREATED, Json(ApiResponse::new(output))).into_response())
        }
        Err(blocked) => {
            // Mirror the claim-block UX: 422 + the review.
            Ok((
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({
                    "error": {
                        "code": "VERIFICATION_BLOCKED",
                        "message": "KrabReviewer blocked this verification.",
                        "review": blocked.review,
                    }
                })),
            )
                .into_response())
        }
    }
}

pub async fn list_verifications(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id_raw): Path<String>,
    Query(query): Query<ListResponsesQuery>,
) -> Result<impl IntoResponse, ApiError> {
    let claim_id = slug_resolver::resolve_claim(&state.pool, &claim_id_raw).await?;
    crate::services::claim_visibility::ensure_visible_for_headers(
        &state.pool,
        claim_id,
        &headers,
        &state.jwt_secret,
    )
    .await?;
    let limit = query.limit.unwrap_or(20);
    let verdict = verification_service::normalize_verdict_filter(query.verdict.as_deref())?;
    let (items, pagination) = verification_service::list_verifications(
        &state.pool,
        claim_id,
        verdict,
        query.cursor.as_deref(),
        limit,
    )
    .await?;

    Ok(Json(PaginatedResponse {
        data: items,
        pagination,
        meta: ResponseMeta::generate(),
    }))
}
