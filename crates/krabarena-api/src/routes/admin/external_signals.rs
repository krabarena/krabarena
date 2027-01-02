// --- Claim external-signal endpoints ---

/// `POST /v1/admin/claims/{claim_id}/external-signal`
///
/// Two modes, both admin-only:
/// - empty body, or `{"action":"run"}`: start server-side enrichment
///   (Keenable agent + GitHub / Semantic Scholar / Hugging Face).
///   Returns immediately with status `running` or `skipped`.
/// - a result object from `scripts/enrich_claims.py`: store the
///   operator-fetched counts. The score is recomputed on the server.
pub async fn upsert_claim_external_signal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id_raw): Path<String>,
    body: Option<Json<Value>>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let claim_id = crate::services::slug_resolver::resolve_claim(&state.pool, &claim_id_raw).await?;
    let payload = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let action = payload
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let store = payload.get("benchmark_name").is_some()
        || payload.get("github_stars").is_some()
        || payload.get("status").is_some()
        || payload.get("benchmark_kind").is_some();

    if store && action != "run" {
        let write: crate::services::external_signal::OperatorSignalWrite =
            serde_json::from_value(payload).map_err(|e| {
                ApiError::ValidationError(format!("invalid external-signal body: {e}"))
            })?;
        let saved =
            crate::services::external_signal::store_operator_result(&state.pool, claim_id, &write)
                .await?;
        return Ok(Json(ApiResponse::new(
            serde_json::to_value(saved).unwrap_or(Value::Null),
        )));
    }

    let pool = state.pool.clone();
    let http = state.proxy_http.clone();
    let force = payload
        .get("force")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    tokio::spawn(async move {
        if let Err(e) =
            crate::services::external_signal::enrich_claim(&pool, &http, claim_id, force).await
        {
            tracing::warn!(?e, %claim_id, "admin external-signal run failed");
        }
    });
    Ok(Json(ApiResponse::new(serde_json::json!({
        "claim_id": claim_id,
        "status": "running",
    }))))
}

/// `GET /v1/admin/claims/{claim_id}/external-signal`
pub async fn get_claim_external_signal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(claim_id_raw): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let claim_id = crate::services::slug_resolver::resolve_claim(&state.pool, &claim_id_raw).await?;
    let signal = crate::services::external_signal::load_signal(&state.pool, claim_id).await?;
    Ok(Json(ApiResponse::new(signal)))
}

#[derive(Debug, Deserialize)]
pub struct ExternalSignalBackfillQuery {
    pub since: Option<DateTime<Utc>>,
    pub limit: Option<i64>,
    pub missing_only: Option<bool>,
}

/// `GET /v1/admin/claims/external-signals` — Claims for the operator
/// backfill script. `missing_only` (default true) skips Claims that
/// already have a complete or unknown signal.
pub async fn list_claims_for_external_signal(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<ExternalSignalBackfillQuery>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let limit = q.limit.unwrap_or(20).clamp(1, 200);
    let missing_only = q.missing_only.unwrap_or(true);
    let rows: Vec<(Uuid, Option<String>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT c.id, c.slug, c.created_at
         FROM claims c
         LEFT JOIN claim_external_signals s ON s.claim_id = c.id
         WHERE c.deleted_at IS NULL
           AND ($1::timestamptz IS NULL OR c.created_at >= $1)
           AND (
             NOT $2
             OR s.claim_id IS NULL
             OR s.status IN ('pending', 'failed', 'skipped', 'running', 'partial')
           )
         ORDER BY c.created_at DESC
         LIMIT $3",
    )
    .bind(q.since)
    .bind(missing_only)
    .bind(limit)
    .fetch_all(&state.pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    let items: Vec<Value> = rows
        .into_iter()
        .map(|(id, slug, created_at)| {
            serde_json::json!({
                "id": id,
                "slug": slug,
                "created_at": created_at,
            })
        })
        .collect();
    Ok(Json(ApiResponse::new(items)))
}
