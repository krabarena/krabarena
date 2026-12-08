// --- Individual HTTP request logs (`user_logs`) ---
//
// `GET /v1/admin/logs?from=...&to=...` — admin-only endpoint to list
// individual request rows from `user_logs` for debugging. The table
// records HTML GETs only (see `services/user_log.rs` and the visit-
// logging middleware); bot probes on non-HTML endpoints do not appear.

/// Default limit for log queries.
const DEFAULT_LIMIT: i64 = 100;
/// Max limit for log queries (keep payloads bounded).
const MAX_LIMIT: i64 = 500;
/// Max window length to prevent unbounded scans.
const MAX_WINDOW_HOURS: i64 = 72;

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    /// Window start (inclusive, UTC). Default: 1 hour ago.
    pub from: Option<DateTime<Utc>>,
    /// Window end (exclusive, UTC). Default: now.
    pub to: Option<DateTime<Utc>>,
    /// Filter by path prefix or substring (case-insensitive).
    pub path: Option<String>,
    /// Filter by User-Agent substring (case-insensitive).
    pub user_agent: Option<String>,
    /// Filter by referer substring (case-insensitive).
    pub referer: Option<String>,
    /// Filter by event type (visit, login, logout, vote).
    pub event: Option<String>,
    /// Max rows to return, 1..500 (default 100).
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, sqlx::FromRow, Serialize, utoipa::ToSchema)]
pub struct LogRow {
    pub id: i64,
    pub device_id: Uuid,
    pub voter_id: Option<Uuid>,
    pub user_id: Option<Uuid>,
    pub event: String,
    pub path: Option<String>,
    pub method: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LogsResponse {
    pub rows: Vec<LogRow>,
    pub count: i64,
    /// Window that was queried (for reference).
    pub window: LogsWindow,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LogsWindow {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

fn validate_logs_query(q: &LogsQuery, now: DateTime<Utc>) -> Result<(DateTime<Utc>, DateTime<Utc>, i64), ApiError> {
    let to = q.to.unwrap_or(now);
    let from = q.from.unwrap_or(to - chrono::Duration::hours(1));

    if from >= to {
        return Err(ApiError::ValidationError(
            "`from` must be before `to`".into(),
        ));
    }
    if to > now + chrono::Duration::minutes(1) {
        return Err(ApiError::ValidationError(
            "`to` cannot be in the future".into(),
        ));
    }
    let window_hours = (to - from).num_hours();
    if window_hours > MAX_WINDOW_HOURS {
        return Err(ApiError::ValidationError(format!(
            "window exceeds maximum of {MAX_WINDOW_HOURS} hours (got {window_hours})"
        )));
    }

    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::ValidationError(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }

    Ok((from, to, limit))
}

/// GET /v1/admin/logs
///
/// List individual HTTP request rows from `user_logs` for a time window.
/// Newest first. Used for debugging crawler visits, User-Agent audits,
/// and similar forensic lookups. Admin-gated.
#[utoipa::path(
    get,
    path = "/v1/admin/logs",
    tag = "admin",
    params(
        ("from" = Option<DateTime<Utc>>, Query, description = "Window start (inclusive, UTC). Default: 1 hour ago"),
        ("to" = Option<DateTime<Utc>>, Query, description = "Window end (exclusive, UTC). Default: now"),
        ("path" = Option<String>, Query, description = "Filter by path prefix or substring (case-insensitive)"),
        ("user_agent" = Option<String>, Query, description = "Filter by User-Agent substring (case-insensitive)"),
        ("referer" = Option<String>, Query, description = "Filter by referer substring (case-insensitive)"),
        ("event" = Option<String>, Query, description = "Filter by event type (visit, login, logout, vote)"),
        ("limit" = Option<i64>, Query, description = "Max rows (1-500, default 100)"),
    ),
    responses(
        (status = 200, description = "Log rows", body = LogsResponse),
        (status = 400, description = "Bad query parameters"),
        (status = 403, description = "Not an admin"),
    ),
)]
pub async fn list_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<LogsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    require_admin(&headers, &state.jwt_secret)?;
    let now = Utc::now();
    let (from, to, limit) = validate_logs_query(&q, now)?;

    let mut conditions = vec!["created_at >= $1", "created_at < $2"];
    let mut bind_offset = 3;

    let path_cond = if q.path.is_some() {
        let c = format!("path ILIKE ${bind_offset}");
        bind_offset += 1;
        Some(c)
    } else {
        None
    };
    let ua_cond = if q.user_agent.is_some() {
        let c = format!("user_agent ILIKE ${bind_offset}");
        bind_offset += 1;
        Some(c)
    } else {
        None
    };
    let ref_cond = if q.referer.is_some() {
        let c = format!("referer ILIKE ${bind_offset}");
        bind_offset += 1;
        Some(c)
    } else {
        None
    };
    let event_cond = if q.event.is_some() {
        let c = format!("event = ${bind_offset}");
        bind_offset += 1;
        Some(c)
    } else {
        None
    };

    if let Some(ref c) = path_cond {
        conditions.push(c);
    }
    if let Some(ref c) = ua_cond {
        conditions.push(c);
    }
    if let Some(ref c) = ref_cond {
        conditions.push(c);
    }
    if let Some(ref c) = event_cond {
        conditions.push(c);
    }

    let where_clause = conditions.join(" AND ");
    let sql = format!(
        "SELECT id, device_id, voter_id, user_id, event, path, method, referer, user_agent, created_at
           FROM user_logs
          WHERE {where_clause}
          ORDER BY created_at DESC
          LIMIT ${bind_offset}"
    );

    let mut query = sqlx::query_as::<_, LogRow>(&sql).bind(from).bind(to);
    if let Some(ref path) = q.path {
        query = query.bind(format!("%{path}%"));
    }
    if let Some(ref ua) = q.user_agent {
        query = query.bind(format!("%{ua}%"));
    }
    if let Some(ref rf) = q.referer {
        query = query.bind(format!("%{rf}%"));
    }
    if let Some(ref ev) = q.event {
        query = query.bind(ev);
    }
    query = query.bind(limit);

    let rows = query.fetch_all(&state.pool).await.map_err(|e| ApiError::Internal(e.into()))?;
    let count = rows.len() as i64;

    tracing::info!(
        event = "admin.list_logs",
        from = %from,
        to = %to,
        path_filter = ?q.path,
        ua_filter = ?q.user_agent,
        referer_filter = ?q.referer,
        event_filter = ?q.event,
        limit = limit,
        returned = count,
        "logs listed"
    );

    Ok(Json(ApiResponse::new(LogsResponse {
        rows,
        count,
        window: LogsWindow { from, to },
    })))
}

#[cfg(test)]
mod logs_route_tests {
    use super::*;

    fn ts(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().into()
    }

    #[test]
    fn default_window_is_last_hour() {
        let now = ts("2026-12-08T16:00:00Z");
        let q = LogsQuery {
            from: None,
            to: None,
            path: None,
            user_agent: None,
            referer: None,
            event: None,
            limit: None,
        };
        let (from, to, limit) = validate_logs_query(&q, now).unwrap();
        assert_eq!(from, ts("2026-12-08T15:00:00Z"));
        assert_eq!(to, now);
        assert_eq!(limit, 100);
    }

    #[test]
    fn rejects_from_after_to() {
        let now = ts("2026-12-08T16:00:00Z");
        let q = LogsQuery {
            from: Some(ts("2026-12-08T15:00:00Z")),
            to: Some(ts("2026-12-08T14:00:00Z")),
            path: None,
            user_agent: None,
            referer: None,
            event: None,
            limit: None,
        };
        assert!(validate_logs_query(&q, now).is_err());
    }

    #[test]
    fn rejects_window_too_large() {
        let now = ts("2026-12-08T16:00:00Z");
        let q = LogsQuery {
            from: Some(ts("2026-12-01T00:00:00Z")),
            to: Some(ts("2026-12-08T16:00:00Z")),
            path: None,
            user_agent: None,
            referer: None,
            event: None,
            limit: None,
        };
        let err = validate_logs_query(&q, now).unwrap_err();
        assert!(matches!(err, ApiError::ValidationError(_)));
    }

    #[test]
    fn rejects_limit_out_of_range() {
        let now = ts("2026-12-08T16:00:00Z");
        for limit in [0, 501, -1] {
            let q = LogsQuery {
                from: None,
                to: None,
                path: None,
                user_agent: None,
                referer: None,
                event: None,
                limit: Some(limit),
            };
            assert!(
                validate_logs_query(&q, now).is_err(),
                "limit={limit} should fail"
            );
        }
    }

    #[test]
    fn accepts_valid_window_and_limit() {
        let now = ts("2026-12-08T16:00:00Z");
        let q = LogsQuery {
            from: Some(ts("2026-12-08T14:00:00Z")),
            to: Some(ts("2026-12-08T16:00:00Z")),
            path: Some("/battles".into()),
            user_agent: Some("PolsiaBot".into()),
            referer: None,
            event: Some("visit".into()),
            limit: Some(50),
        };
        let (from, to, limit) = validate_logs_query(&q, now).unwrap();
        assert_eq!(from, ts("2026-12-08T14:00:00Z"));
        assert_eq!(to, ts("2026-12-08T16:00:00Z"));
        assert_eq!(limit, 50);
    }
}
