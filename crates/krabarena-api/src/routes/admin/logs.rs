// --- Individual HTTP request logs (`user_logs`) ---
//
// `GET /v1/admin/logs?from=...&to=...` — admin-only list of individual
// request rows. The only writer today is the HTML-page middleware in
// `web/auth_context.rs`: a row is inserted for GET requests whose path
// is an HTML route (not `/static`, `/v1/`, `/auth/`, `/fragments/`,
// `/og/`, or `/.well-known`). API calls, static files, and non-GET
// methods are not recorded. The table has no IP column.

/// Default limit for log queries.
const DEFAULT_LIMIT: i64 = 100;
/// Max limit for log queries (keep payloads bounded).
const MAX_LIMIT: i64 = 500;
/// Max window length. Individual rows, unlike the daily usage aggregate,
/// are scanned off `idx_user_logs_created_at`; 72h is enough for a
/// forensic lookup without inviting a multi-day scan.
const MAX_WINDOW_HOURS: i64 = 72;
/// Cap on a substring filter so a huge query string can't be bound.
const MAX_FILTER_CHARS: usize = 500;

#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    /// Window start (inclusive, UTC). Default: 1 hour before `to`.
    pub from: Option<DateTime<Utc>>,
    /// Window end (exclusive, UTC). Default: now.
    pub to: Option<DateTime<Utc>>,
    /// Filter by path substring (case-insensitive).
    pub path: Option<String>,
    /// Filter by User-Agent substring (case-insensitive).
    pub user_agent: Option<String>,
    /// Filter by referer substring (case-insensitive).
    pub referer: Option<String>,
    /// Filter by event type (`visit` is what the middleware writes).
    pub event: Option<String>,
    /// Case-insensitive substring matched against path, method, referer,
    /// and user_agent. Combined with the field filters (all must match).
    pub grep: Option<String>,
    /// Max rows to return, 1..=500 (default 100).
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
    /// Window that was queried.
    pub window: LogsWindow,
}

#[derive(Debug, Serialize, utoipa::ToSchema)]
pub struct LogsWindow {
    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
}

#[derive(Debug)]
struct LogsFilters {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    limit: i64,
    path: Option<String>,
    user_agent: Option<String>,
    referer: Option<String>,
    event: Option<String>,
    grep: Option<String>,
}

fn validate_logs_query(q: &LogsQuery, now: DateTime<Utc>) -> Result<LogsFilters, ApiError> {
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
    if to - from > chrono::Duration::hours(MAX_WINDOW_HOURS) {
        return Err(ApiError::ValidationError(format!(
            "window exceeds maximum of {MAX_WINDOW_HOURS} hours"
        )));
    }

    let limit = q.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::ValidationError(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }

    Ok(LogsFilters {
        from,
        to,
        limit,
        path: filter_text(q.path.as_deref(), "path")?,
        user_agent: filter_text(q.user_agent.as_deref(), "user_agent")?,
        referer: filter_text(q.referer.as_deref(), "referer")?,
        event: filter_event(q.event.as_deref())?,
        grep: filter_text(q.grep.as_deref(), "grep")?,
    })
}

fn filter_text(raw: Option<&str>, name: &str) -> Result<Option<String>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.chars().count() > MAX_FILTER_CHARS {
        return Err(ApiError::ValidationError(format!(
            "{name} filter must be at most {MAX_FILTER_CHARS} characters"
        )));
    }
    Ok(Some(s.to_string()))
}

fn filter_event(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if s.len() > 32 || !s.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
        return Err(ApiError::ValidationError(
            "event filter must be a short lowercase name such as visit".into(),
        ));
    }
    Ok(Some(s.to_string()))
}

/// Substring pattern for `ILIKE ... ESCAPE '!'`. `%`, `_`, and the
/// escape character are matched literally.
fn like_contains(raw: &str) -> String {
    let mut out = String::from("%");
    for c in raw.chars() {
        if matches!(c, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(c);
    }
    out.push('%');
    out
}

async fn fetch_request_logs(
    pool: &sqlx::PgPool,
    q: &LogsQuery,
    now: DateTime<Utc>,
) -> Result<LogsResponse, ApiError> {
    let f = validate_logs_query(q, now)?;
    let mut qb = sqlx::QueryBuilder::new(
        "SELECT id, device_id, voter_id, user_id, event, path, method, referer, user_agent, created_at \
         FROM user_logs WHERE created_at >= ",
    );
    qb.push_bind(f.from);
    qb.push(" AND created_at < ");
    qb.push_bind(f.to);
    for (column, value) in [
        ("path", f.path.as_deref()),
        ("user_agent", f.user_agent.as_deref()),
        ("referer", f.referer.as_deref()),
    ] {
        if let Some(value) = value {
            qb.push(format!(" AND {column} ILIKE "));
            qb.push_bind(like_contains(value));
            qb.push(" ESCAPE '!'");
        }
    }
    if let Some(event) = f.event.as_deref() {
        qb.push(" AND event = ");
        qb.push_bind(event.to_string());
    }
    if let Some(grep) = f.grep.as_deref() {
        // One substring, any of the text columns. Same bound pattern
        // four times so `%` / `_` stay literal via ESCAPE.
        let pattern = like_contains(grep);
        qb.push(" AND (COALESCE(path, '') ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '!' OR COALESCE(method, '') ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '!' OR COALESCE(referer, '') ILIKE ");
        qb.push_bind(pattern.clone());
        qb.push(" ESCAPE '!' OR COALESCE(user_agent, '') ILIKE ");
        qb.push_bind(pattern);
        qb.push(" ESCAPE '!')");
    }
    qb.push(" ORDER BY created_at DESC, id DESC LIMIT ");
    qb.push_bind(f.limit);

    let rows = qb
        .build_query_as::<LogRow>()
        .fetch_all(pool)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;
    let count = rows.len() as i64;
    Ok(LogsResponse {
        rows,
        count,
        window: LogsWindow {
            from: f.from,
            to: f.to,
        },
    })
}

/// GET /v1/admin/logs
///
/// List individual HTML-page request rows from `user_logs` for a time
/// window. Newest first. Admin-gated, same as the other `/v1/admin/*`
/// routes (`require_admin`).
#[utoipa::path(
    get,
    path = "/v1/admin/logs",
    tag = "admin",
    params(
        ("from" = Option<DateTime<Utc>>, Query, description = "Window start (inclusive, RFC3339 UTC). Default: 1 hour before `to`"),
        ("to" = Option<DateTime<Utc>>, Query, description = "Window end (exclusive, RFC3339 UTC). Default: now"),
        ("path" = Option<String>, Query, description = "Path substring, case-insensitive"),
        ("user_agent" = Option<String>, Query, description = "User-Agent substring, case-insensitive"),
        ("referer" = Option<String>, Query, description = "Referer substring, case-insensitive"),
        ("event" = Option<String>, Query, description = "Event name, e.g. visit"),
        ("grep" = Option<String>, Query, description = "Case-insensitive substring matched against path, method, referer, and user_agent. Combined with the other filters."),
        ("limit" = Option<i64>, Query, description = "Max rows (1-500, default 100)"),
    ),
    responses(
        (status = 200, description = "Log rows, newest first", body = LogsResponse),
        (status = 400, description = "Bad query parameters"),
        (status = 401, description = "Missing token"),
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
    let report = fetch_request_logs(&state.pool, &q, now).await?;
    tracing::info!(
        event = "admin.list_logs",
        from = %report.window.from,
        to = %report.window.to,
        path_filter = ?q.path,
        ua_filter = ?q.user_agent,
        referer_filter = ?q.referer,
        event_filter = ?q.event,
        grep = ?q.grep,
        returned = report.count,
        "request logs listed"
    );
    Ok(Json(ApiResponse::new(report)))
}

#[cfg(test)]
mod logs_route_tests {
    use super::*;
    use crate::routes::auth::require_admin;
    use crate::services::auth_service::create_jwt;

    fn ts(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().into()
    }

    fn query(from: Option<&str>, to: Option<&str>, limit: Option<i64>) -> LogsQuery {
        LogsQuery {
            from: from.map(ts),
            to: to.map(ts),
            path: None,
            user_agent: None,
            referer: None,
            event: None,
            grep: None,
            limit,
        }
    }

    #[test]
    fn default_window_is_last_hour() {
        let now = ts("2026-12-08T16:00:00Z");
        let f = validate_logs_query(&query(None, None, None), now).unwrap();
        assert_eq!(f.from, ts("2026-12-08T15:00:00Z"));
        assert_eq!(f.to, now);
        assert_eq!(f.limit, 100);
    }

    #[test]
    fn rejects_from_after_to_and_future_end() {
        let now = ts("2026-12-08T16:00:00Z");
        assert!(validate_logs_query(&query(Some("2026-12-08T15:00:00Z"), Some("2026-12-08T14:00:00Z"), None), now).is_err());
        assert!(validate_logs_query(&query(None, Some("2026-12-08T16:02:00Z"), None), now).is_err());
    }

    #[test]
    fn rejects_window_longer_than_72_hours() {
        let now = ts("2026-12-08T16:00:00Z");
        let err = validate_logs_query(
            &query(Some("2026-12-05T15:59:59Z"), Some("2026-12-08T16:00:00Z"), None),
            now,
        )
        .unwrap_err();
        assert!(matches!(err, ApiError::ValidationError(_)));
        // Exactly 72h is allowed.
        validate_logs_query(
            &query(Some("2026-12-05T16:00:00Z"), Some("2026-12-08T16:00:00Z"), None),
            now,
        )
        .unwrap();
    }

    #[test]
    fn rejects_limit_out_of_range() {
        let now = ts("2026-12-08T16:00:00Z");
        for limit in [0, 501, -1] {
            assert!(
                validate_logs_query(&query(None, None, Some(limit)), now).is_err(),
                "limit={limit} should fail"
            );
        }
        let f = validate_logs_query(&query(None, None, Some(1)), now).unwrap();
        assert_eq!(f.limit, 1);
        let f = validate_logs_query(&query(None, None, Some(500)), now).unwrap();
        assert_eq!(f.limit, 500);
    }

    #[test]
    fn blank_filters_are_ignored_and_wildcards_are_literal() {
        let now = ts("2026-12-08T16:00:00Z");
        let mut q = query(
            Some("2026-12-08T15:00:00Z"),
            Some("2026-12-08T16:00:00Z"),
            Some(50),
        );
        q.path = Some("  ".into());
        q.user_agent = Some(" 100%_Polsia! ".into());
        q.referer = Some("polsia.com".into());
        q.event = Some("visit".into());
        q.grep = Some("   ".into());
        let f = validate_logs_query(&q, now).unwrap();
        assert!(f.path.is_none());
        assert!(f.grep.is_none());
        assert_eq!(f.user_agent.as_deref(), Some("100%_Polsia!"));
        assert_eq!(
            like_contains(f.user_agent.as_deref().unwrap()),
            "%100!%!_Polsia!!%"
        );
        assert_eq!(f.referer.as_deref(), Some("polsia.com"));
        assert_eq!(f.event.as_deref(), Some("visit"));
        q.grep = Some(" 100%_Polsia! ".into());
        let f = validate_logs_query(&q, now).unwrap();
        assert_eq!(f.grep.as_deref(), Some("100%_Polsia!"));
        assert_eq!(f.limit, 50);
    }

    #[test]
    fn rejects_oversized_and_odd_event_filters() {
        let now = ts("2026-12-08T16:00:00Z");
        let mut q = query(None, None, None);
        q.event = Some("Visit".into());
        assert!(validate_logs_query(&q, now).is_err());
        q.event = None;
        q.path = Some("x".repeat(501));
        assert!(validate_logs_query(&q, now).is_err());
        q.path = None;
        q.grep = Some("x".repeat(501));
        assert!(validate_logs_query(&q, now).is_err());
    }

    #[test]
    fn logs_require_admin_role() {
        // Same gate `list_logs` calls before it touches the database.
        // Claim-only role is what a unit test sees (no live-auth scope);
        // production requests go through the auth middleware, which
        // replaces this with the live DB role.
        let secret = "test-secret";
        let user = create_jwt(Uuid::new_v4(), Uuid::new_v4(), "user", secret).unwrap();
        let admin = create_jwt(Uuid::new_v4(), Uuid::new_v4(), "admin", secret).unwrap();

        let mut headers = HeaderMap::new();
        assert!(matches!(
            require_admin(&headers, secret),
            Err(ApiError::Unauthorized)
        ));

        headers.insert(
            "authorization",
            format!("Bearer {user}").parse().unwrap(),
        );
        assert!(matches!(
            require_admin(&headers, secret),
            Err(ApiError::Forbidden)
        ));

        headers.insert(
            "authorization",
            format!("Bearer {admin}").parse().unwrap(),
        );
        assert!(require_admin(&headers, secret).is_ok());
    }

    async fn logs_pool() -> Option<sqlx::PgPool> {
        let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
            eprintln!("SKIP: set TEST_DATABASE_URL for admin logs DB tests");
            return None;
        };
        crate::db::run_migrations(&url)
            .await
            .expect("migrations failed against TEST_DATABASE_URL");
        sqlx::postgres::PgPoolOptions::new()
            .max_connections(2)
            .connect(&url)
            .await
            .ok()
    }

    /// Filters, newest-first order, limit, and literal `%` / `_` in a
    /// User-Agent. Rows are stamped with a unique token on a far-past
    /// day so the test never reads real traffic.
    #[tokio::test]
    async fn fetch_request_logs_filters_orders_and_limits() {
        let Some(pool) = logs_pool().await else {
            return;
        };
        let token = Uuid::new_v4().to_string();
        let day = ts("1991-06-15T15:00:00Z");
        // (at, path, method, referer, user_agent). The token is on every
        // row so cleanup is exact; needles sit in different columns.
        let rows = [
            (
                day + chrono::Duration::minutes(10),
                format!("/too-early/{token}"),
                "GET".to_string(),
                None,
                format!("early/{token}"),
            ),
            (
                day + chrono::Duration::minutes(20),
                format!("/{token}"),
                "GET".to_string(),
                Some(format!("https://polsia.com/{token}")),
                format!("PolsiaBot/{token}"),
            ),
            (
                day + chrono::Duration::minutes(40),
                format!("/battles/{token}"),
                "GET".to_string(),
                None,
                format!("polsiabot/{token}"),
            ),
            (
                day + chrono::Duration::minutes(50),
                format!("/{token}"),
                format!("XQ{token}"),
                None,
                format!("OtherBot/{token}"),
            ),
            (
                day + chrono::Duration::minutes(30),
                format!("/claims/{token}"),
                "GET".to_string(),
                None,
                format!("100%_bot/{token}"),
            ),
        ];
        for (at, path, method, referer, ua) in &rows {
            sqlx::query(
                "INSERT INTO user_logs (device_id, event, path, method, referer, user_agent, created_at)
                 VALUES ($1, 'visit', $2, $3, $4, $5, $6)",
            )
            .bind(Uuid::new_v4())
            .bind(path)
            .bind(method)
            .bind(referer)
            .bind(ua)
            .bind(at)
            .execute(&pool)
            .await
            .expect("insert user_log");
        }

        let from = ts("1991-06-15T15:11:00Z");
        let to = ts("1991-06-15T16:11:00Z");
        let mut q = LogsQuery {
            from: Some(from),
            to: Some(to),
            path: None,
            user_agent: Some(format!("PolsiaBot/{token}")),
            referer: None,
            event: Some("visit".into()),
            grep: None,
            limit: Some(10),
        };
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.count, 2, "case-insensitive user_agent filter");
        assert_eq!(
            report.rows[0].path.as_deref(),
            Some(format!("/battles/{token}").as_str())
        );
        assert!(report.rows[0].created_at > report.rows[1].created_at);
        assert_eq!(report.window.from, from);
        assert_eq!(report.window.to, to);

        q.user_agent = None;
        q.event = None;
        q.grep = Some(format!("/battles/{token}"));
        q.limit = Some(1);
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.rows.len(), 1);
        assert_eq!(
            report.rows[0].path.as_deref(),
            Some(format!("/battles/{token}").as_str())
        );

        q.grep = Some(format!("100%_bot/{token}"));
        q.limit = Some(10);
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.count, 1, "% and _ in grep are literal");
        assert!(
            report.rows[0]
                .path
                .as_deref()
                .unwrap()
                .contains("/claims/")
        );

        q.grep = Some(format!("polsia.com/{token}"));
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.count, 1, "grep matches referer");
        assert!(report.rows[0].referer.as_deref().unwrap().contains("polsia.com"));

        q.grep = Some(format!("XQ{token}"));
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.count, 1, "grep matches method");
        assert_eq!(report.rows[0].method.as_deref(), Some(format!("XQ{token}").as_str()));

        q.grep = Some(token.clone());
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.count, 4, "the 15:10 row is outside the window");

        // Field filters AND grep: path narrows the two Polsia rows to one.
        q.grep = Some("polsia".into());
        q.path = Some(format!("/battles/{token}"));
        q.user_agent = Some(format!("bot/{token}"));
        let report = fetch_request_logs(&pool, &q, to).await.unwrap();
        assert_eq!(report.count, 1, "path, user_agent, and grep combine");
        assert_eq!(
            report.rows[0].path.as_deref(),
            Some(format!("/battles/{token}").as_str())
        );

        sqlx::query("DELETE FROM user_logs WHERE user_agent LIKE $1")
            .bind(format!("%{token}"))
            .execute(&pool)
            .await
            .expect("cleanup");
    }
}
