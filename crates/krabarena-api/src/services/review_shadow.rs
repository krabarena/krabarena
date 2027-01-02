//! Log-only shadow reviewer.
//!
//! After the live review returns, optionally re-run the review on
//! `REVIEW_LLM_SHADOW_BACKEND` (`openrouter` or `external_harness`).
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
use crate::services::gemini_service::{BattleContext, GeminiClient};
use crate::services::llm_backend::{
    ExternalHarnessBackend, GeminiBackend, LlmBackend, ReviewJob, ReviewLlmConfig, ShadowBackend,
};
use crate::services::review_tools::FileMap;

/// Owned snapshot so the shadow task can outlive the request.
#[derive(Clone)]
pub struct ShadowSnapshot {
    pub review_id: Uuid,
    pub live_verdict: String,
    pub live_model: String,
    pub live_backend: &'static str,
    pub live_fallback_reason: Option<String>,
    pub gemini: Option<GeminiClient>,
    pub claim_id: Option<Uuid>,
    pub battle_id: Option<Uuid>,
    pub artifact_url: Option<String>,
    pub artifact_bytes: Vec<u8>,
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
    if !config.shadow || sample >= config.shadow_rate {
        return false;
    }
    match config.shadow_backend {
        ShadowBackend::OpenRouter => config.openrouter_configured(),
        ShadowBackend::ExternalHarness => config.harness_ready(),
        ShadowBackend::Gemini => true,
    }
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
    let backend = config.shadow_backend.as_str();
    let model = match (config.shadow_backend, snapshot.gemini.as_ref()) {
        (ShadowBackend::Gemini, Some(client)) => client.model().to_string(),
        _ => shadow_model_name(config),
    };
    let result = match config.shadow_backend {
        ShadowBackend::OpenRouter => run_openrouter_shadow(config, &snapshot).await,
        ShadowBackend::ExternalHarness => run_harness_shadow(config, &snapshot).await,
        ShadowBackend::Gemini => run_gemini_shadow(config, &snapshot).await,
    };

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
                snapshot.claim_id,
                backend,
                &model,
                ok.outcome.verdict.as_deref(),
                Some(issues),
                ok.tool_calls as i32,
                Some(tokens),
                cost_usd,
                latency_ms,
                None,
                snapshot.live_backend,
                snapshot.live_fallback_reason.as_deref(),
            )
            .await?;
            tracing::info!(
                event = "review_shadow.complete",
                review_id = %snapshot.review_id,
                live_verdict = %snapshot.live_verdict,
                shadow_verdict = ok.outcome.verdict.as_deref().unwrap_or(""),
                backend,
                model = %model,
                tool_calls = ok.tool_calls,
                latency_ms,
                "shadow review stored"
            );
            Ok(())
        }
        Err(e) => {
            persist(
                pool,
                snapshot.review_id,
                snapshot.claim_id,
                backend,
                &model,
                None,
                None,
                0,
                None,
                None,
                latency_ms,
                Some(e.clone()),
                snapshot.live_backend,
                snapshot.live_fallback_reason.as_deref(),
            )
            .await?;
            Err(e)
        }
    }
}

fn shadow_model_name(config: &ReviewLlmConfig) -> String {
    match config.shadow_backend {
        ShadowBackend::OpenRouter => config.shadow_model.clone(),
        ShadowBackend::Gemini => std::env::var("GEMINI_MODEL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| crate::services::gemini_service::DEFAULT_MODEL.to_string()),
        ShadowBackend::ExternalHarness => {
            if config.shadow_model.contains('/') {
                config.shadow_model.clone()
            } else {
                "moonshotai/kimi-k3.2-flash".into()
            }
        }
    }
}

async fn run_openrouter_shadow(
    config: &ReviewLlmConfig,
    snapshot: &ShadowSnapshot,
) -> Result<crate::services::agentic_reviewer::AgenticReviewResult, String> {
    let client = config.openrouter_client(&config.shadow_model);
    let inputs = review_inputs(snapshot);
    run_openrouter_review(
        &client,
        inputs,
        &snapshot.rubric,
        AgenticBudget::default(),
        config.shadow_caps(),
    )
    .await
    .map_err(|e| e.to_string())
}

/// Call the harness with a hard timeout. Used by the shadow spawn and
/// by unit tests that assert a timeout cannot rewrite the live verdict.
pub async fn run_harness_shadow(
    config: &ReviewLlmConfig,
    snapshot: &ShadowSnapshot,
) -> Result<crate::services::agentic_reviewer::AgenticReviewResult, String> {
    let url = config
        .harness_url
        .as_deref()
        .ok_or_else(|| "REVIEW_HARNESS_URL is unset".to_string())?;
    if config.harness_token.is_none() {
        return Err("REVIEW_HARNESS_TOKEN is unset".into());
    }
    let model = shadow_model_name(config);
    let backend = ExternalHarnessBackend::new(url, config.harness_token.clone(), model)
        .with_timeout(config.shadow_timeout);
    let files: Vec<String> = snapshot
        .files
        .list_files()
        .into_iter()
        .map(|f| f.path)
        .collect();
    let gemini = GeminiClient::new(None);
    let job = ReviewJob {
        gemini: &gemini,
        inputs: review_inputs(snapshot),
        rubric: &snapshot.rubric,
        budget: AgenticBudget::default(),
        claim_id: snapshot.claim_id,
        battle_id: snapshot.battle_id,
        artifact_url: snapshot.artifact_url.as_deref(),
        artifact_bytes: Some(snapshot.artifact_bytes.as_slice()),
        artifact_files: &files,
    };
    match tokio::time::timeout(config.shadow_timeout, backend.review(job)).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "harness shadow timed out after {}s",
            config.shadow_timeout.as_secs()
        )),
    }
}

async fn run_gemini_shadow(
    config: &ReviewLlmConfig,
    snapshot: &ShadowSnapshot,
) -> Result<crate::services::agentic_reviewer::AgenticReviewResult, String> {
    let gemini = snapshot
        .gemini
        .as_ref()
        .ok_or_else(|| "Gemini client is unavailable for shadow review".to_string())?;
    let backend = GeminiBackend::new(gemini.model().to_string());
    let job = ReviewJob {
        gemini,
        inputs: review_inputs(snapshot),
        rubric: &snapshot.rubric,
        budget: AgenticBudget::default(),
        claim_id: snapshot.claim_id,
        battle_id: snapshot.battle_id,
        artifact_url: snapshot.artifact_url.as_deref(),
        artifact_bytes: None,
        artifact_files: &[],
    };
    match tokio::time::timeout(config.shadow_timeout, backend.review(job)).await {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!(
            "Gemini shadow timed out after {}s",
            config.shadow_timeout.as_secs()
        )),
    }
}

/// Keep the published backend recorded even when no shadow review runs.
pub fn spawn_live_audit(pool: PgPool, snapshot: ShadowSnapshot) {
    tokio::spawn(async move {
        if let Err(e) = persist(
            &pool,
            snapshot.review_id,
            snapshot.claim_id,
            "none",
            "",
            None,
            None,
            0,
            None,
            None,
            0,
            None,
            snapshot.live_backend,
            snapshot.live_fallback_reason.as_deref(),
        )
        .await
        {
            tracing::warn!(
                event = "review_shadow.failed",
                error = %e,
                "could not store published review backend"
            );
        }
    });
}

fn review_inputs<'a>(snapshot: &'a ShadowSnapshot) -> AgenticReviewInputs<'a> {
    AgenticReviewInputs {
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
    claim_id_hint: Option<Uuid>,
    backend: &str,
    model: &str,
    verdict: Option<&str>,
    issues: Option<Value>,
    tool_calls: i32,
    tokens: Option<i32>,
    cost_usd: Option<f64>,
    latency_ms: i32,
    error: Option<String>,
    live_backend: &str,
    live_fallback_reason: Option<&str>,
) -> Result<(), String> {
    let claim_id: Option<Uuid> = if claim_id_hint.is_some() {
        claim_id_hint
    } else {
        sqlx::query_scalar("SELECT id FROM claims WHERE review_id = $1 LIMIT 1")
            .bind(review_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?
    };

    sqlx::query(
        r#"
        INSERT INTO review_shadow_runs (
            review_id, claim_id, backend, model, verdict, issues,
            tool_calls, tokens, cost_usd, latency_ms, error,
            live_backend, live_fallback_reason
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
        "#,
    )
    .bind(review_id)
    .bind(claim_id)
    .bind(backend)
    .bind(model)
    .bind(verdict)
    .bind(issues)
    .bind(tool_calls)
    .bind(tokens)
    .bind(cost_usd)
    .bind(latency_ms)
    .bind(error)
    .bind(live_backend)
    .bind(live_fallback_reason)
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
    pub backend: String,
    pub live_backend: Option<String>,
    pub live_fallback_reason: Option<String>,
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
    backend: Option<&str>,
) -> Result<Vec<ShadowComparisonRow>, sqlx::Error> {
    sqlx::query_as::<_, ShadowComparisonRow>(
        r#"
        SELECT
            s.id,
            s.review_id,
            COALESCE(s.claim_id, c.id) AS claim_id,
            s.backend,
            s.live_backend,
            s.live_fallback_reason,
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
        WHERE ($2::text IS NULL OR s.backend = $2)
        ORDER BY s.created_at DESC
        LIMIT $1
        "#,
    )
    .bind(limit)
    .bind(backend)
    .fetch_all(pool)
    .await
}

/// Test helper: a harness failure or timeout leaves the live verdict.
pub fn live_after_shadow_error(live: &str, _shadow_error: &str) -> String {
    published_verdict(live, None).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::llm_backend::ReviewLlmConfigValues;
    use crate::services::review_tools::FileMap;
    use std::time::Duration;
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_snapshot() -> ShadowSnapshot {
        ShadowSnapshot {
            review_id: Uuid::nil(),
            live_verdict: "pass".into(),
            live_model: "gemini".into(),
            live_backend: "gemini",
            live_fallback_reason: None,
            gemini: None,
            claim_id: None,
            battle_id: None,
            artifact_url: Some("https://storage.googleapis.com/bucket/sha256:abc".into()),
            artifact_bytes: b"bundle-bytes".to_vec(),
            battle: BattleContext {
                title: "t".into(),
                description: "d".into(),
                status: "open".into(),
                existing_claims: vec![],
                claim_structures: vec![],
                previous_summary: None,
            },
            claim: "# Title\n\n## Summary\nhello".into(),
            predecessor_claim: None,
            predecessor_structure: None,
            claim_structure: Some("{}".into()),
            files: FileMap::from_single_file(b"readme", Some("README.md")),
            author: None,
            agent_backend: None,
            agent_model: None,
            author_recent_claim_count: 0,
            rubric: "r".into(),
        }
    }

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
    fn shadow_harness_backend_needs_url_and_token() {
        let ready = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_backend: Some("external_harness"),
            harness_url: Some("https://harness.test/run"),
            harness_token: Some("tok"),
            ..Default::default()
        });
        assert!(should_run_shadow(&ready, 0.0));
        assert!(!should_run_shadow(&ready, 1.0));

        let url_only = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_backend: Some("external_harness"),
            harness_url: Some("https://harness.test/run"),
            openrouter_api_key: Some("k"),
            ..Default::default()
        });
        assert!(
            !should_run_shadow(&url_only, 0.0),
            "harness shadow must not fall back to the OpenRouter loop"
        );
    }

    #[test]
    fn shadow_never_changes_live_verdict() {
        assert_eq!(published_verdict("pass", Some("block")), "pass");
        assert_eq!(published_verdict("warn", None), "warn");
    }

    #[tokio::test]
    async fn harness_shadow_posts_bundle_and_claim_fields() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run"))
            .and(body_partial_json(serde_json::json!({
                "job": "review",
                "artifact_url": "https://storage.googleapis.com/bucket/sha256:abc",
                "files": ["README.md"]
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "verdict": "warn",
                "summary": "harness shadow",
                "suggestions": [],
                "moderation_flags": [],
                "usage": { "prompt_tokens": 2, "completion_tokens": 1, "cost_usd": 0.002 }
            })))
            .mount(&server)
            .await;

        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_backend: Some("external_harness"),
            harness_url: Some(&format!("{}/run", server.uri())),
            harness_token: Some("tok"),
            shadow_timeout_secs: Some("5"),
            ..Default::default()
        });
        let result = run_harness_shadow(&cfg, &sample_snapshot()).await.unwrap();
        assert_eq!(result.outcome.verdict.as_deref(), Some("warn"));
        assert_eq!(
            live_after_shadow_error("pass", "unused"),
            "pass",
            "shadow verdict must not replace the live one"
        );
    }

    #[tokio::test]
    async fn harness_failure_does_not_affect_live_review() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run"))
            .respond_with(ResponseTemplate::new(503).set_body_string("down"))
            .mount(&server)
            .await;
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_backend: Some("external_harness"),
            harness_url: Some(&format!("{}/run", server.uri())),
            harness_token: Some("tok"),
            shadow_timeout_secs: Some("5"),
            ..Default::default()
        });
        let err = run_harness_shadow(&cfg, &sample_snapshot())
            .await
            .unwrap_err();
        assert!(err.contains("503"), "{err}");
        assert_eq!(live_after_shadow_error("pass", &err), "pass");
    }

    #[tokio::test]
    async fn harness_timeout_does_not_affect_live_review() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(2))
                    .set_body_json(serde_json::json!({
                        "verdict": "block",
                        "summary": "too late",
                        "suggestions": [],
                        "moderation_flags": []
                    })),
            )
            .mount(&server)
            .await;
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_backend: Some("external_harness"),
            harness_url: Some(&format!("{}/run", server.uri())),
            harness_token: Some("tok"),
            shadow_timeout_secs: Some("1"),
            ..Default::default()
        });
        let started = Instant::now();
        let err = run_harness_shadow(&cfg, &sample_snapshot())
            .await
            .unwrap_err();
        assert!(
            err.contains("timed out") || err.contains("timeout") || err.contains("error"),
            "{err}"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "timeout must fire before the delayed harness response"
        );
        assert_eq!(live_after_shadow_error("warn", &err), "warn");
    }
}
