//! Admin and cron entry points for Battle leaderboard rebuilds.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::AppState;
use crate::envelope::ApiResponse;
use crate::error::ApiError;
use crate::routes::auth::require_admin;
use crate::services::battle_leaderboard::ClaimScore;
use crate::services::battle_leaderboard_store::{
    apply_external_selection, invalidate_leaderboard_caches, rebuild_all, rebuild_battle,
};
use crate::services::discord_monitor::is_authorized_cron_request;
use crate::services::slug_resolver;

pub async fn rebuild_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(battle_id_raw): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let battle_id = slug_resolver::resolve_battle(&state.pool, &battle_id_raw).await?;
    let selection = rebuild_battle(&state.pool, &state.proxy_http, battle_id)
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!(e)))?;
    invalidate_leaderboard_caches();
    crate::routes::og::spawn_warm_battle_og_by_id(&state, battle_id);
    Ok(Json(ApiResponse::new(json!({
        "battle_id": battle_id,
        "claim_ids": selection.claim_ids,
        "method": selection.method,
        "provider": selection.provider,
        "model": selection.model,
        "rationale": selection.rationale,
    }))))
}

pub async fn rebuild_all_admin(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let (ok, failed) = rebuild_all(&state.pool, &state.proxy_http).await;
    invalidate_leaderboard_caches();
    Ok(Json(ApiResponse::new(json!({
        "rebuilt": ok,
        "failed": failed,
    }))))
}

pub async fn rebuild_all_cron(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let provided = headers.get("x-cron-secret").and_then(|v| v.to_str().ok());
    if !is_authorized_cron_request(&state.discord_monitor, provided) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let pool = state.pool.clone();
    let http = state.proxy_http.clone();
    tokio::spawn(async move {
        let (ok, failed) = rebuild_all(&pool, &http).await;
        invalidate_leaderboard_caches();
        tracing::info!(ok, failed, "cron leaderboard rebuild finished");
    });
    (StatusCode::ACCEPTED, Json(json!({"status": "started"}))).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ExternalSelectionRequest {
    pub claim_ids: Vec<Uuid>,
    #[serde(default)]
    pub scores: std::collections::BTreeMap<String, ExternalScore>,
    pub rationale: String,
    pub provider: Option<String>,
    pub model: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ExternalScore {
    pub score: f64,
    #[serde(default)]
    pub confidence: f64,
    #[serde(default)]
    pub probability: Option<f64>,
}

pub async fn set_selection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(battle_id_raw): Path<String>,
    Json(req): Json<ExternalSelectionRequest>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let battle_id = slug_resolver::resolve_battle(&state.pool, &battle_id_raw).await?;
    let mut scores = std::collections::BTreeMap::new();
    for id in &req.claim_ids {
        let key = id.to_string();
        let entry = req.scores.get(&key);
        scores.insert(
            *id,
            ClaimScore {
                score: entry.map(|s| s.score).unwrap_or(1.0),
                confidence: entry
                    .map(|s| s.probability.unwrap_or(s.confidence))
                    .unwrap_or(0.0),
            },
        );
    }
    let selection = apply_external_selection(
        &state.pool,
        battle_id,
        req.claim_ids,
        scores,
        req.rationale,
        req.provider,
        req.model,
    )
    .await
    .map_err(ApiError::ValidationError)?;
    invalidate_leaderboard_caches();
    crate::routes::og::spawn_warm_battle_og_by_id(&state, battle_id);
    Ok(Json(ApiResponse::new(json!({
        "battle_id": battle_id,
        "claim_ids": selection.claim_ids,
        "method": selection.method,
        "provider": selection.provider,
        "model": selection.model,
        "rationale": selection.rationale,
    }))))
}
