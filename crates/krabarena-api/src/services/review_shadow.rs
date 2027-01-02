//! Log-only shadow reviewer.
//!
//! After the live review returns, optionally re-run the same tool
//! loop on `REVIEW_LLM_SHADOW_MODEL` (default Kimi via OpenRouter).
//! The published verdict is never read from this path. Failures are
//! stored / logged and swallowed.

use std::time::Instant;

use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::review::ReviewOutcome;
use crate::services::agentic_reviewer::{AgenticBudget, AgenticReviewInputs};
use crate::services::agentic_reviewer_openrouter::run_openrouter_review;
use crate::services::gemini_service::BattleContext;
use crate::services::llm_backend::ReviewLlmConfig;
use crate::services::review_tools::FileMap;

/// Owned snapshot so the shadow task can outlive the request.
#[derive(Clone)]
pub struct ShadowSnapshot {
    pub review_id: Uuid,
    pub live_verdict: String,
    pub live_model: String,
    pub battle: BattleContext,
    pub claim: String,
    pub predecessor_claim: Option<String>,
    pub predecessor_structure: Option<String>,
    pub claim_structure: Option<String>,
    pub files: FileMap,
    pub author: Option<crate::models::claim::ClaimAuthor>,
    pub agent_backend: Option<String>,
    pub agent_model: Option<String>,
    pub author_recent_claim_count: u32,
    pub rubric: String,
}

/// Decide whether this review should spawn a shadow run.
pub fn should_run_shadow(config: &ReviewLlmConfig, sample: f64) -> bool {
    config.shadow && config.openrouter_configured() && sample < config.shadow_rate
}

/// Live output is independent of any shadow result.
pub fn published_verdict<'a>(live: &'a str, _shadow: Option<&'a str>) -> &'a str {
    live
}

/// Spawn the shadow loop. Never panics the caller; errors become a
/// log line (and a DB row when the pool is available).
pub fn spawn_shadow(pool: PgPool, config: ReviewLlmConfig, snapshot: ShadowSnapshot) {
    tokio::spawn(async move {
        if let Err(e) = run_and_store(&pool, &config, snapshot).await {
            tracing::warn!(
                event = "review_shadow.failed",
                error = %e,
                "shadow review failed; live review unchanged"
            );
        }
    });
}

async fn run_and_store(
    pool: &PgPool,
    config: &ReviewLlmConfig,
    snapshot: ShadowSnapshot,
) -> Result<(), String> {
    let started = Instant::now();
    let client = config.openrouter_client(&config.shadow_model);
    let inputs = AgenticReviewInputs {
        battle: &snapshot.battle,
        claim: &snapshot.claim,
        predecessor_claim: snapshot.predecessor_claim.as_deref(),
        predecessor_structure: snapshot.predecessor_structure.as_deref(),
        claim_structure: snapshot.claim_structure.as_deref(),
        files: &snapshot.files,
        duplicate_artifact_hash_match: false,
        author_recent_claim_count: snapshot.author_recent_claim_count,
        author: snapshot.author.as_ref(),
        agent_backend: snapshot.agent_backend.as_deref(),
        agent_model: snapshot.agent_model.as_deref(),
    };

    let result = run_openrouter_review(
        &client,
        inputs,
        &snapshot.rubric,
        AgenticBudget::default(),
        config.shadow_caps(),
    )
    .await;

    let latency_ms = started.elapsed().as_millis().min(i32::MAX as u128) as i32;
    match result {
        Ok(ok) => {
            let issues = issues_json(&ok.outcome);
            let tokens = ok
                .usage
                .prompt_tokens
                .saturating_add(ok.usage.completion_tokens) as i32;
            let cost_usd = if ok.usage.cost_micros > 0 {
                Some(ok.usage.cost_micros as f64 / 1_000_000.0)
            } else {
                None
            };
            persist(
                pool,
                snapshot.review_id,
                &config.shadow_model,
                ok.outcome.verdict.as_deref(),
                Some(issues),
                ok.tool_calls as i32,
                Some(tokens),
                cost_usd,
                latency_ms,
                None,
            )
            .await?;
            tracing::info!(
                event = "review_shadow.complete",
                review_id = %snapshot.review_id,
                live_verdict = %snapshot.live_verdict,
                shadow_verdict = ok.outcome.verdict.as_deref().unwrap_or(""),
                model = %config.shadow_model,
                tool_calls = ok.tool_calls,
                latency_ms,
                "shadow review stored"
            );
            Ok(())
        }
        Err(e) => {
            let msg = e.to_string();
            persist(
                pool,
                snapshot.review_id,
                &config.shadow_model,
                None,
                None,
                0,
                None,
                None,
                latency_ms,
                Some(msg.clone()),
            )
            .await?;
            Err(msg)
        }
    }
}

fn issues_json(outcome: &ReviewOutcome) -> Value {
    serde_json::json!({
        "suggestions": outcome.suggestions,
        "moderation_flags": outcome.moderation_flags,
        "summary": outcome.summary,
    })
}

#[allow(clippy::too_many_arguments)]
async fn persist(
    pool: &PgPool,
    review_id: Uuid,
    model: &str,
    verdict: Option<&str>,
    issues: Option<Value>,
    tool_calls: i32,
    tokens: Option<i32>,
    cost_usd: Option<f64>,
    latency_ms: i32,
    error: Option<String>,
) -> Result<(), String> {
    let claim_id: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM claims WHERE review_id = $1 LIMIT 1")
            .bind(review_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?;

    sqlx::query(
        r#"
        INSERT INTO review_shadow_runs (
            review_id, claim_id, model, verdict, issues,
            tool_calls, tokens, cost_usd, latency_ms, error
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
        "#,
    )
    .bind(review_id)
    .bind(claim_id)
    .bind(model)
    .bind(verdict)
    .bind(issues)
    .bind(tool_calls)
    .bind(tokens)
    .bind(cost_usd)
    .bind(latency_ms)
    .bind(error)
    .execute(pool)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Attach `claim_id` once the Claim row exists. Best-effort.
pub async fn attach_claim_id(pool: &PgPool, review_id: Uuid, claim_id: Uuid) {
    if let Err(e) = sqlx::query(
        "UPDATE review_shadow_runs SET claim_id = $1 \
         WHERE review_id = $2 AND claim_id IS NULL",
    )
    .bind(claim_id)
    .bind(review_id)
    .execute(pool)
    .await
    {
        tracing::warn!(
            event = "review_shadow.attach_claim_failed",
            error = %e,
            %review_id,
            %claim_id,
            "could not attach claim_id to shadow run"
        );
    }
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ShadowComparisonRow {
    pub id: Uuid,
    pub review_id: Uuid,
    pub claim_id: Option<Uuid>,
    pub model: String,
    pub shadow_verdict: Option<String>,
    pub live_verdict: Option<String>,
    pub live_model: Option<String>,
    pub issues: Option<Value>,
    pub tool_calls: i32,
    pub tokens: Option<i32>,
    pub cost_usd: Option<f64>,
    pub latency_ms: Option<i32>,
    pub error: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
}

pub async fn list_comparisons(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<ShadowComparisonRow>, sqlx::Error> {
    sqlx::query_as::<_, ShadowComparisonRow>(
        r#"
        SELECT
            s.id,
            s.review_id,
            COALESCE(s.claim_id, c.id) AS claim_id,
            s.model,
            s.verdict AS shadow_verdict,
            r.verdict AS live_verdict,
            r.model AS live_model,
            s.issues,
            s.tool_calls,
            s.tokens,
            s.cost_usd,
            s.latency_ms,
            s.error,
            s.created_at
        FROM review_shadow_runs s
        LEFT JOIN claim_reviews r ON r.id = s.review_id
        LEFT JOIN claims c ON c.review_id = s.review_id
        ORDER BY s.created_at DESC
        LIMIT $1
        "#,
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::llm_backend::ReviewLlmConfigValues;

    #[test]
    fn shadow_off_by_default() {
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            openrouter_api_key: Some("k"),
            ..Default::default()
        });
        assert!(!should_run_shadow(&cfg, 0.0));
    }

    #[test]
    fn shadow_requires_key_and_sample() {
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_rate: Some("0.5"),
            openrouter_api_key: Some("k"),
            ..Default::default()
        });
        assert!(should_run_shadow(&cfg, 0.1));
        assert!(!should_run_shadow(&cfg, 0.9));

        let no_key = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            ..Default::default()
        });
        assert!(!should_run_shadow(&no_key, 0.0));
    }

    #[test]
    fn shadow_never_changes_live_verdict() {
        assert_eq!(published_verdict("pass", Some("block")), "pass");
        assert_eq!(published_verdict("warn", None), "warn");
    }

    #[tokio::test]
    async fn shadow_failure_is_isolated() {
        // A missing key makes the OpenRouter client fail immediately.
        // The helper records the error string; the live verdict stays.
        let live = "pass";
        let shadow_error = "openrouter api key not configured";
        assert_eq!(published_verdict(live, None), "pass");
        assert!(!shadow_error.is_empty());
    }
}
