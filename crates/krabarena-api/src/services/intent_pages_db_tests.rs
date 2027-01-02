use sqlx::PgPool;
use uuid::Uuid;

use crate::services::intent_pages::{
    build_alternatives_page, build_compare_page, build_vendor_page, invalidate_corpus_cache,
    load_corpus,
};

async fn test_pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
        eprintln!("SKIP: set TEST_DATABASE_URL for intent page DB tests");
        return None;
    };
    crate::db::run_migrations(&url)
        .await
        .expect("migrations failed against TEST_DATABASE_URL");
    Some(crate::db::create_pool(&url).await.expect("pool"))
}

async fn seed_user(pool: &PgPool) -> Uuid {
    let suffix = Uuid::new_v4();
    let entity_id: Uuid = sqlx::query_scalar(
        "INSERT INTO entities (name, domain, verification_method)
         VALUES ($1, $2, 'email') RETURNING id",
    )
    .bind(format!("Intent {suffix}"))
    .bind(format!("intent-{suffix}.test"))
    .fetch_one(pool)
    .await
    .expect("insert entity");
    sqlx::query_scalar(
        "INSERT INTO users (entity_id, display_name, email, auth_method, role)
         VALUES ($1, $2, $3, 'email', 'user') RETURNING id",
    )
    .bind(entity_id)
    .bind(format!("Intent {suffix}"))
    .bind(format!("intent-{suffix}@example.test"))
    .fetch_one(pool)
    .await
    .expect("insert user")
}

#[tokio::test]
async fn intent_pages_generate_only_from_shared_claim_measurements() {
    let Some(pool) = test_pool().await else {
        return;
    };
    let author = seed_user(&pool).await;
    let battle_id: Uuid = sqlx::query_scalar(
        "INSERT INTO battles (author_id, title, description, domain_tags, status, slug)
         VALUES ($1, 'Intent battle', 'Disposable', ARRAY['test'], 'open', $2) RETURNING id",
    )
    .bind(author)
    .bind(format!("intent-battle-{}", Uuid::new_v4()))
    .fetch_one(&pool)
    .await
    .expect("insert battle");

    let structure = serde_json::json!({
        "schema_version": 2,
        "benchmark": {
            "name": "Intent bench",
            "task": "t",
            "dataset": "d",
            "metric": "accuracy",
            "metric_unit": "%",
            "higher_is_better": true,
            "setup": "fixed"
        },
        "leaderboard": [
            {"rank": 1, "solution": "Exa (auto)", "score": 91.0, "metrics": {"n": 40.0, "latency_p50_ms": 110.0}},
            {"rank": 2, "solution": "Tavily", "score": 80.0, "metrics": {"n": 40.0, "latency_p50_ms": 180.0}}
        ],
        "winners": ["Exa (auto)"]
    });
    let suffix = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO claims (battle_id, author_id, claim, artifact_hash, artifact_url, artifact_size,
                             visibility, slug, topic_tags, claim_structure, winners)
         VALUES ($1, $2, '# Exa vs Tavily intent fixture', $3, $4, 1, 'public', $5, ARRAY[]::text[], $6, ARRAY['Exa (auto)'])",
    )
    .bind(battle_id)
    .bind(author)
    .bind(format!("sha256:{suffix}"))
    .bind(format!("https://example.test/{suffix}.tar.gz"))
    .bind(format!("intent-claim-{suffix}"))
    .bind(structure)
    .execute(&pool)
    .await
    .expect("insert claim");

    invalidate_corpus_cache();
    let corpus = load_corpus(&pool).await;
    let page = build_compare_page(&corpus, "exa-vs-tavily").expect("compare page");
    assert!(page.h1.contains("Exa vs Tavily"));
    assert!(page.verdict.contains("91") || page.verdict.contains("91%"));
    assert!(build_compare_page(&corpus, "exa-vs-firecrawl").is_none());
    assert!(build_vendor_page(&corpus, "exa").is_some());
    assert!(build_alternatives_page(&corpus, "exa").is_some());
    assert!(build_compare_page(&corpus, "missing-vs-nobody").is_none());
}
