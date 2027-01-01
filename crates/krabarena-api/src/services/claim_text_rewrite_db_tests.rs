//! DB-backed tests for in-place Claim text rewrite.
//!
//! Opt-in via `TEST_DATABASE_URL` like the other DB tests; without it
//! each test returns immediately so `cargo test --workspace` stays
//! green on a laptop with no Postgres.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::util::ServiceExt;
use uuid::Uuid;

use crate::services::auth_service::create_jwt;
use crate::services::claim_text_rewrite::{self, RewriteRequest};
use crate::{AppState, LeaderboardCaches, RecaptchaConfig, services};

const ORIGINAL: &str = "# Original title\n\n## Summary\nOld summary.\n\n## Methodology\nOld method.\n\n## Conclusion\nOld close.\n";
const REWRITTEN: &str = "# Revised title with the same numbers\n\n## Summary\nNew summary, same scores.\n\n### Finding\nThe ranking did not change.\n\n## Methodology\nSame harness, rewritten prose.\n\n### Setup\nSeed 42.\n\n## Conclusion\nSame winner.\n";

async fn test_pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("SKIP: set TEST_DATABASE_URL for claim text rewrite DB tests");
        return None;
    };
    crate::db::run_migrations(&url)
        .await
        .expect("migrations failed against TEST_DATABASE_URL");
    Some(crate::db::create_pool(&url).await.expect("pool"))
}

fn test_state(pool: PgPool) -> AppState {
    AppState {
        proxy_pool: pool.clone(),
        pool,
        jwt_secret: "rewrite-test-secret".into(),
        blob_store_url: "http://127.0.0.1:9/static/artifacts".into(),
        private_blob_store_url: None,
        public_base_url: "http://127.0.0.1:3000".into(),
        discord_monitor: services::discord_monitor::DiscordMonitorConfig::from_lookup(|_| None),
        email_service: None,
        gemini: services::gemini_service::GeminiClient::new(None),
        proxy_http: reqwest::Client::new(),
        rate_limiter: None,
        leaderboards: Arc::new(LeaderboardCaches::new()),
        recaptcha: RecaptchaConfig::default(),
    }
}

async fn seed_user(pool: &PgPool, role: &str) -> (Uuid, Uuid) {
    let suffix = Uuid::new_v4();
    let entity_id: Uuid = sqlx::query_scalar(
        "INSERT INTO entities (name, domain, verification_method)
         VALUES ($1, $2, 'email') RETURNING id",
    )
    .bind(format!("Rewrite {suffix}"))
    .bind(format!("rewrite-{suffix}.test"))
    .fetch_one(pool)
    .await
    .expect("insert entity");
    let user_id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (entity_id, display_name, email, auth_method, role)
         VALUES ($1, $2, $3, 'email', $4) RETURNING id",
    )
    .bind(entity_id)
    .bind(format!("Rewrite {suffix}"))
    .bind(format!("rewrite-{suffix}@example.test"))
    .bind(role)
    .fetch_one(pool)
    .await
    .expect("insert user");
    (user_id, entity_id)
}

async fn seed_claim(pool: &PgPool, author: Uuid) -> (Uuid, String, String) {
    let battle_id: Uuid = sqlx::query_scalar(
        "INSERT INTO battles (author_id, title, description, domain_tags, status, slug)
         VALUES ($1, 'Rewrite battle', 'Disposable', ARRAY['test'], 'open', $2) RETURNING id",
    )
    .bind(author)
    .bind(format!("rewrite-battle-{}", Uuid::new_v4()))
    .fetch_one(pool)
    .await
    .expect("insert battle");

    let slug = format!("rewrite-claim-{}", Uuid::new_v4());
    let artifact_hash = format!("sha256:{}", Uuid::new_v4());
    let structure = json!({
        "schema_version": 1,
        "benchmark": {
            "name": "Rewrite bench",
            "task": "t",
            "dataset": "d",
            "metric": "score",
            "higher_is_better": true,
            "setup": "seed=42"
        },
        "leaderboard": [{"rank": 1, "solution": "A", "score": 91.5}],
        "winners": ["A"]
    });
    let claim_id: Uuid = sqlx::query_scalar(
        "INSERT INTO claims (battle_id, author_id, claim, artifact_hash, artifact_url, artifact_size,
                             visibility, slug, topic_tags, claim_structure, winners, verify_count, refute_count)
         VALUES ($1, $2, $3, $4, $5, 12, 'public', $6, ARRAY[]::text[], $7, ARRAY['A'], 2, 1)
         RETURNING id",
    )
    .bind(battle_id)
    .bind(author)
    .bind(ORIGINAL)
    .bind(&artifact_hash)
    .bind(format!("https://example.test/{slug}.tar.gz"))
    .bind(&slug)
    .bind(&structure)
    .fetch_one(pool)
    .await
    .expect("insert claim");
    (claim_id, slug, artifact_hash)
}

async fn seed_verification(pool: &PgPool, claim_id: Uuid, author: Uuid) {
    sqlx::query(
        "INSERT INTO verifications (claim_id, author_id, verdict, environment, output_hash, duration_ms)
         VALUES ($1, $2, 'confirmed', 'test', 'abc', 10)",
    )
    .bind(claim_id)
    .bind(author)
    .execute(pool)
    .await
    .expect("insert verification");
}

fn app(pool: PgPool) -> axum::Router {
    axum::Router::new()
        .route(
            "/v1/admin/claims/{claim_id}/rewrite",
            post(crate::routes::admin::rewrite_claim),
        )
        .with_state(test_state(pool))
}

async fn post_rewrite(
    pool: PgPool,
    claim: &str,
    token: Option<&str>,
    body: Value,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(format!("/v1/admin/claims/{claim}/rewrite"))
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let response = app(pool)
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let json =
        serde_json::from_slice(&bytes).unwrap_or(json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json)
}

#[tokio::test]
async fn rewrite_requires_editor_or_admin() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let (author, _) = seed_user(&pool, "user").await;
    let (claim_id, _, _) = seed_claim(&pool, author).await;
    let (editor, editor_entity) = seed_user(&pool, "editor").await;
    let (admin, admin_entity) = seed_user(&pool, "admin").await;

    let user_token = create_jwt(author, Uuid::new_v4(), "user", "rewrite-test-secret").unwrap();
    let (status, _) = post_rewrite(
        pool.clone(),
        &claim_id.to_string(),
        Some(&user_token),
        json!({"text": REWRITTEN, "note": "nope"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _) = post_rewrite(
        pool.clone(),
        &claim_id.to_string(),
        None,
        json!({"text": REWRITTEN, "note": "nope"}),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let editor_token = create_jwt(editor, editor_entity, "editor", "rewrite-test-secret").unwrap();
    let (status, body) = post_rewrite(
        pool.clone(),
        &claim_id.to_string(),
        Some(&editor_token),
        json!({"text": REWRITTEN, "note": "editor rewrite"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (claim_id2, _, _) = seed_claim(&pool, author).await;
    let admin_token = create_jwt(admin, admin_entity, "admin", "rewrite-test-secret").unwrap();
    let (status, body) = post_rewrite(
        pool,
        &claim_id2.to_string(),
        Some(&admin_token),
        json!({"text": REWRITTEN, "note": "admin rewrite"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn rewrite_refuses_measurement_fields_and_keeps_artifact() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let (author, _) = seed_user(&pool, "user").await;
    let (admin, admin_entity) = seed_user(&pool, "admin").await;
    let (claim_id, slug, artifact_hash) = seed_claim(&pool, author).await;
    let token = create_jwt(admin, admin_entity, "admin", "rewrite-test-secret").unwrap();

    let (status, body) = post_rewrite(
        pool.clone(),
        &claim_id.to_string(),
        Some(&token),
        json!({
            "text": REWRITTEN,
            "note": "trying to sneak data",
            "claim_structure": {"schema_version": 1},
            "artifact_hash": "sha256:changed"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let message = body.to_string();
    assert!(message.contains("measurement data"), "{message}");

    let row: (String, String, Option<String>, Option<Value>) = sqlx::query_as(
        "SELECT claim, artifact_hash, slug, claim_structure FROM claims WHERE id = $1",
    )
    .bind(claim_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.0, ORIGINAL);
    assert_eq!(row.1, artifact_hash);
    assert_eq!(row.2.as_deref(), Some(slug.as_str()));
    assert_eq!(row.3.unwrap()["leaderboard"][0]["score"], 91.5);
}

#[tokio::test]
async fn rewrite_keeps_history_verifications_slug_and_counts() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let (author, _) = seed_user(&pool, "user").await;
    let (admin, admin_entity) = seed_user(&pool, "admin").await;
    let (claim_id, slug, artifact_hash) = seed_claim(&pool, author).await;
    seed_verification(&pool, claim_id, author).await;
    let token = create_jwt(admin, admin_entity, "admin", "rewrite-test-secret").unwrap();

    let before: (i32, i32, DateTimeHolder) =
        sqlx::query_as("SELECT verify_count, refute_count, updated_at FROM claims WHERE id = $1")
            .bind(claim_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    let (status, body) = post_rewrite(
        pool.clone(),
        &slug,
        Some(&token),
        json!({"text": REWRITTEN, "note": "writing standard", "readme": "# Report\n\nRewritten appendix."}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["id"], claim_id.to_string());
    assert_eq!(body["data"]["slug"], slug);
    assert_eq!(body["data"]["artifact_hash"], artifact_hash);

    let after: (
        String,
        String,
        Option<String>,
        i32,
        i32,
        DateTimeHolder,
        i64,
    ) = sqlx::query_as(
        "SELECT c.claim, c.artifact_hash, c.slug, c.verify_count, c.refute_count, c.updated_at,
                (SELECT COUNT(*) FROM verifications v WHERE v.claim_id = c.id)
           FROM claims c WHERE c.id = $1",
    )
    .bind(claim_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(after.0, REWRITTEN);
    assert_eq!(after.1, artifact_hash);
    assert_eq!(after.2.as_deref(), Some(slug.as_str()));
    assert_eq!(after.3, before.0);
    assert_eq!(after.4, before.1);
    assert_eq!(after.5, before.2);
    assert_eq!(after.6, 1);

    let history: (String, String, Option<String>, String) = sqlx::query_as(
        "SELECT previous_claim, new_claim, new_readme, note
           FROM claim_text_revisions WHERE claim_id = $1",
    )
    .bind(claim_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(history.0, ORIGINAL);
    assert_eq!(history.1, REWRITTEN);
    assert_eq!(
        history.2.as_deref(),
        Some("# Report\n\nRewritten appendix.")
    );
    assert_eq!(history.3, "writing standard");

    let view = claim_text_rewrite::load_revision_view(&pool, claim_id)
        .await
        .unwrap()
        .expect("revision view");
    assert_eq!(view.original_claim, ORIGINAL);
    assert!(view.revised_on.contains(','));
}

#[tokio::test]
async fn rewrite_rejects_missing_or_out_of_order_sections() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let (author, _) = seed_user(&pool, "user").await;
    let (admin, admin_entity) = seed_user(&pool, "admin").await;
    let (claim_id, _, _) = seed_claim(&pool, author).await;
    let token = create_jwt(admin, admin_entity, "admin", "rewrite-test-secret").unwrap();

    let (status, body) = post_rewrite(
        pool.clone(),
        &claim_id.to_string(),
        Some(&token),
        json!({
            "text": "# Title\n\n## Summary\nA.\n\n## Conclusion\nB.\n",
            "note": "missing methodology"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = post_rewrite(
        pool.clone(),
        &claim_id.to_string(),
        Some(&token),
        json!({
            "text": "# Title\n\n## Conclusion\nB.\n\n## Summary\nA.\n\n## Methodology\nM.\n",
            "note": "out of order"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("out of order"), "{body}");

    let claim: String = sqlx::query_scalar("SELECT claim FROM claims WHERE id = $1")
        .bind(claim_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(claim, ORIGINAL);
}

type DateTimeHolder = chrono::DateTime<chrono::Utc>;

#[tokio::test]
async fn service_rewrite_does_not_create_a_successor_claim() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let (author, _) = seed_user(&pool, "user").await;
    let (admin, _) = seed_user(&pool, "admin").await;
    let (claim_id, slug, _) = seed_claim(&pool, author).await;

    claim_text_rewrite::rewrite_claim_text(
        &pool,
        claim_id,
        admin,
        RewriteRequest {
            text: REWRITTEN.into(),
            readme: None,
            note: "in place".into(),
        },
    )
    .await
    .unwrap();

    let successors: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM claims WHERE predecessor_id = $1")
            .bind(claim_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(successors, 0);
    let still: Option<String> = sqlx::query_scalar("SELECT slug FROM claims WHERE id = $1")
        .bind(claim_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(still.as_deref(), Some(slug.as_str()));
}
