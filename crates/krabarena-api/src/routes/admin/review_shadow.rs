/// `GET /v1/admin/review-shadow?limit=&backend=` — live vs shadow verdicts.
///
/// Admin-only. Lists recent `review_shadow_runs` joined to the live
/// `claim_reviews` row so an operator can compare the published
/// Gemini verdict with the log-only shadow backend.

#[derive(Debug, Deserialize)]
pub struct ReviewShadowQuery {
    pub limit: Option<i64>,
    pub backend: Option<String>,
}

/// GET /v1/admin/review-shadow
pub async fn list_review_shadow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ReviewShadowQuery>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let limit = q.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return Err(ApiError::ValidationError(
            "limit must be between 1 and 200".into(),
        ));
    }
    let backend = q
        .backend
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(b) = backend
        && b != "openrouter"
        && b != "external_harness"
        && b != "gemini"
        && b != "none"
    {
        return Err(ApiError::ValidationError(
            "backend must be openrouter, external_harness, gemini, or none".into(),
        ));
    }
    let items = crate::services::review_shadow::list_comparisons(&state.pool, limit, backend)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    Ok(Json(ApiResponse::new(serde_json::json!({
        "items": items,
        "limit": limit,
        "backend": backend,
    }))))
}
