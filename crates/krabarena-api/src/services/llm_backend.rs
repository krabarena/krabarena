//! Pluggable reviewer / summarizer backends.
//!
//! Three implementations share one trait:
//! - [`GeminiBackend`] — the current Gemini tool loop (review) and
//!   native Gemini chat (summary). Live default.
//! - [`OpenRouterBackend`] — OpenAI-style tool loop / chat via the
//!   existing OpenRouter client.
//! - [`ExternalHarnessBackend`] — HTTP POST to `REVIEW_HARNESS_URL`.
//!   Stub for a future sandboxed agent service; no real harness is
//!   deployed yet.
//!
//! Defaults stay Gemini for the live reviewer. Summaries keep the
//! existing `SUMMARY_LLM_*` selection unless the harness is chosen.

use std::time::Duration;

use serde_json::{Value, json};
use uuid::Uuid;

use crate::models::review::ReviewOutcome;
use crate::services::agentic_reviewer::{
    self, AgenticBudget, AgenticReviewInputs, AgenticReviewResult,
};
use crate::services::agentic_reviewer_openrouter::{
    OpenRouterReviewCaps, review_output_is_valid, run_openrouter_review,
};
use crate::services::gemini_service::{GeminiClient, Usage};
use crate::services::openrouter::{
    ChatRequest, DEFAULT_MODEL as OPENROUTER_DEFAULT_MODEL, OpenRouterClient,
};
use crate::services::summary_llm::{JobCall, SummaryLlmConfig};

/// Live reviewer provider. Unset / unknown → Gemini.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewProvider {
    Gemini,
    OpenRouter,
    ExternalHarness,
}

impl ReviewProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenRouter => "openrouter",
            Self::ExternalHarness => "external_harness",
        }
    }
}

/// Parsed reviewer + shadow + harness config. Built from explicit
/// values so unit tests never mutate process env.
#[derive(Debug, Clone)]
pub struct ReviewLlmConfig {
    pub provider: ReviewProvider,
    pub model: String,
    pub shadow: bool,
    pub shadow_model: String,
    pub shadow_rate: f64,
    pub shadow_timeout: Duration,
    pub shadow_max_tokens: u32,
    pub shadow_max_cost_usd: f64,
    pub openrouter_api_key: Option<String>,
    pub openrouter_base_url: String,
    pub harness_url: Option<String>,
    pub harness_token: Option<String>,
}

impl ReviewLlmConfig {
    pub fn from_env() -> Self {
        Self::from_values(ReviewLlmConfigValues {
            provider: std::env::var("REVIEW_LLM_PROVIDER").ok().as_deref(),
            model: std::env::var("REVIEW_LLM_MODEL").ok().as_deref(),
            shadow: std::env::var("REVIEW_LLM_SHADOW").ok().as_deref(),
            shadow_model: std::env::var("REVIEW_LLM_SHADOW_MODEL").ok().as_deref(),
            shadow_rate: std::env::var("REVIEW_LLM_SHADOW_RATE").ok().as_deref(),
            shadow_timeout_secs: std::env::var("REVIEW_LLM_SHADOW_TIMEOUT_SECS")
                .ok()
                .as_deref(),
            shadow_max_tokens: std::env::var("REVIEW_LLM_SHADOW_MAX_TOKENS")
                .ok()
                .as_deref(),
            shadow_max_cost_usd: std::env::var("REVIEW_LLM_SHADOW_MAX_COST_USD")
                .ok()
                .as_deref(),
            openrouter_api_key: std::env::var("OPENROUTER_API_KEY").ok().as_deref(),
            openrouter_base_url: std::env::var("OPENROUTER_BASE_URL").ok().as_deref(),
            harness_url: std::env::var("REVIEW_HARNESS_URL").ok().as_deref(),
            harness_token: std::env::var("REVIEW_HARNESS_TOKEN").ok().as_deref(),
            gemini_model: std::env::var("GEMINI_MODEL").ok().as_deref(),
        })
    }

    pub fn from_values(v: ReviewLlmConfigValues<'_>) -> Self {
        let openrouter_api_key = nonempty(v.openrouter_api_key);
        let harness_url = nonempty(v.harness_url);
        let provider = parse_review_provider(v.provider, harness_url.is_some());
        let gemini_default = nonempty(v.gemini_model)
            .unwrap_or_else(|| crate::services::gemini_service::DEFAULT_MODEL.to_string());
        let model = nonempty(v.model).unwrap_or_else(|| match provider {
            ReviewProvider::OpenRouter => OPENROUTER_DEFAULT_MODEL.to_string(),
            ReviewProvider::Gemini | ReviewProvider::ExternalHarness => gemini_default,
        });
        Self {
            provider,
            model,
            shadow: parse_flag(v.shadow),
            shadow_model: nonempty(v.shadow_model)
                .unwrap_or_else(|| OPENROUTER_DEFAULT_MODEL.to_string()),
            shadow_rate: parse_rate(v.shadow_rate),
            shadow_timeout: Duration::from_secs(parse_u64(v.shadow_timeout_secs, 90)),
            shadow_max_tokens: parse_u64(v.shadow_max_tokens, 200_000) as u32,
            shadow_max_cost_usd: parse_f64(v.shadow_max_cost_usd, 0.05),
            openrouter_api_key,
            openrouter_base_url: nonempty(v.openrouter_base_url)
                .unwrap_or_else(|| crate::services::openrouter::DEFAULT_BASE_URL.to_string()),
            harness_url,
            harness_token: nonempty(v.harness_token),
        }
    }

    pub fn openrouter_configured(&self) -> bool {
        self.openrouter_api_key.is_some()
    }

    pub fn harness_configured(&self) -> bool {
        self.harness_url.is_some()
    }

    pub fn openrouter_client(&self, model: &str) -> OpenRouterClient {
        OpenRouterClient::with_base_url(
            self.openrouter_api_key.clone(),
            model.to_string(),
            self.openrouter_base_url.clone(),
        )
    }

    pub fn shadow_caps(&self) -> OpenRouterReviewCaps {
        OpenRouterReviewCaps {
            max_tokens: Some(self.shadow_max_tokens),
            max_cost_usd: Some(self.shadow_max_cost_usd),
            timeout: self.shadow_timeout,
        }
    }
}

/// Borrowed env strings for [`ReviewLlmConfig::from_values`].
#[derive(Debug, Clone, Copy, Default)]
pub struct ReviewLlmConfigValues<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<&'a str>,
    pub shadow: Option<&'a str>,
    pub shadow_model: Option<&'a str>,
    pub shadow_rate: Option<&'a str>,
    pub shadow_timeout_secs: Option<&'a str>,
    pub shadow_max_tokens: Option<&'a str>,
    pub shadow_max_cost_usd: Option<&'a str>,
    pub openrouter_api_key: Option<&'a str>,
    pub openrouter_base_url: Option<&'a str>,
    pub harness_url: Option<&'a str>,
    pub harness_token: Option<&'a str>,
    pub gemini_model: Option<&'a str>,
}

pub fn parse_review_provider(raw: Option<&str>, harness_url_present: bool) -> ReviewProvider {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) if v.eq_ignore_ascii_case("gemini") => ReviewProvider::Gemini,
        Some(v) if v.eq_ignore_ascii_case("openrouter") => ReviewProvider::OpenRouter,
        Some(v)
            if v.eq_ignore_ascii_case("external_harness") || v.eq_ignore_ascii_case("harness") =>
        {
            if harness_url_present {
                ReviewProvider::ExternalHarness
            } else {
                tracing::warn!(
                    event = "review_llm.provider.missing_harness",
                    "REVIEW_LLM_PROVIDER=external_harness but REVIEW_HARNESS_URL is unset; using Gemini"
                );
                ReviewProvider::Gemini
            }
        }
        Some(other) => {
            tracing::warn!(
                event = "review_llm.provider.unknown",
                value = other,
                "unknown REVIEW_LLM_PROVIDER; using Gemini"
            );
            ReviewProvider::Gemini
        }
        None => ReviewProvider::Gemini,
    }
}

pub fn parse_flag(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim)
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

pub fn parse_rate(raw: Option<&str>) -> f64 {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => s.parse::<f64>().unwrap_or(1.0).clamp(0.0, 1.0),
        None => 1.0,
    }
}

fn parse_u64(raw: Option<&str>, default: u64) -> u64 {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn parse_f64(raw: Option<&str>, default: f64) -> f64 {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

fn nonempty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub fn log_startup(config: &ReviewLlmConfig) {
    tracing::info!(
        event = "review_llm.config",
        provider = config.provider.as_str(),
        model = %config.model,
        shadow = config.shadow,
        shadow_model = %config.shadow_model,
        shadow_rate = config.shadow_rate,
        openrouter_configured = config.openrouter_configured(),
        harness_configured = config.harness_configured(),
        "review LLM provider selected"
    );
}

/// Inputs for one review job. `claim_id` is often unset: the live
/// review runs before the Claim row exists.
pub struct ReviewJob<'a> {
    pub gemini: &'a GeminiClient,
    pub inputs: AgenticReviewInputs<'a>,
    pub rubric: &'a str,
    pub budget: AgenticBudget,
    pub claim_id: Option<Uuid>,
    pub battle_id: Option<Uuid>,
}

/// Inputs for one summary job. Battle summaries pass `battle_id`;
/// Claim presentation jobs pass `claim_id`.
pub struct SummaryJob<'a> {
    pub gemini: &'a GeminiClient,
    pub call: JobCall<'a>,
    pub claim_id: Option<Uuid>,
    pub battle_id: Option<Uuid>,
    pub summary_config: &'a SummaryLlmConfig,
}

#[derive(Debug, Clone)]
pub struct SummaryJobResult {
    pub text: String,
    pub model: String,
}

#[derive(Debug, thiserror::Error)]
pub enum BackendError {
    #[error("{0}")]
    Message(String),
    #[error("gemini: {0}")]
    Gemini(#[from] crate::services::gemini_service::GeminiError),
}

/// Shared contract for the live reviewer and summarizer.
pub trait LlmBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn model(&self) -> &str;

    fn review(
        &self,
        job: ReviewJob<'_>,
    ) -> impl std::future::Future<Output = Result<AgenticReviewResult, BackendError>> + Send;

    fn summarize(
        &self,
        job: SummaryJob<'_>,
    ) -> impl std::future::Future<Output = Result<SummaryJobResult, BackendError>> + Send;
}

/// Current Gemini tool loop + native Gemini summary chat.
pub struct GeminiBackend {
    model: String,
}

impl GeminiBackend {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
        }
    }
}

impl LlmBackend for GeminiBackend {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn review(&self, job: ReviewJob<'_>) -> Result<AgenticReviewResult, BackendError> {
        let client = job.gemini.with_model(&self.model);
        agentic_reviewer::run_agentic_review(&client, job.inputs, job.rubric, job.budget)
            .await
            .map_err(BackendError::from)
    }

    async fn summarize(&self, job: SummaryJob<'_>) -> Result<SummaryJobResult, BackendError> {
        let client = job.gemini.with_model(&self.model);
        let text = gemini_summary_chat(&client, job.call)
            .await
            .map_err(BackendError::Message)?;
        Ok(SummaryJobResult {
            text,
            model: client.model().to_string(),
        })
    }
}

/// OpenRouter tool loop (review) and chat completions (summary).
pub struct OpenRouterBackend {
    client: OpenRouterClient,
}

impl OpenRouterBackend {
    pub fn new(client: OpenRouterClient) -> Self {
        Self { client }
    }
}

impl LlmBackend for OpenRouterBackend {
    fn name(&self) -> &'static str {
        "openrouter"
    }

    fn model(&self) -> &str {
        self.client.model()
    }

    async fn review(&self, job: ReviewJob<'_>) -> Result<AgenticReviewResult, BackendError> {
        run_openrouter_review(
            &self.client,
            job.inputs,
            job.rubric,
            job.budget,
            OpenRouterReviewCaps {
                timeout: job.budget.max_wall_clock,
                ..OpenRouterReviewCaps::default()
            },
        )
        .await
        .map_err(|e| BackendError::Message(e.to_string()))
    }

    async fn summarize(&self, job: SummaryJob<'_>) -> Result<SummaryJobResult, BackendError> {
        let completion = self
            .client
            .chat(ChatRequest {
                system: job.call.system,
                user: job.call.user,
                temperature: job.call.temperature,
                max_tokens: job.call.max_tokens,
                json_object: job.call.json_object,
                timeout: job.call.timeout,
            })
            .await
            .map_err(|e| BackendError::Message(e.to_string()))?;
        Ok(SummaryJobResult {
            text: completion.text,
            model: completion.model,
        })
    }
}

/// HTTP stub for a future sandboxed harness (Modal or similar).
///
/// POST `{job, claim_id|battle_id, model}` to `REVIEW_HARNESS_URL`
/// with `Authorization: Bearer $REVIEW_HARNESS_TOKEN` when the token
/// is set. The response is the same structured verdict / summary JSON
/// the in-process backends produce.
pub struct ExternalHarnessBackend {
    http: reqwest::Client,
    url: String,
    token: Option<String>,
    model: String,
    timeout: Duration,
}

impl ExternalHarnessBackend {
    pub fn new(url: impl Into<String>, token: Option<String>, model: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            http,
            url: url.into(),
            token,
            model: model.into(),
            timeout: Duration::from_secs(120),
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    async fn post(&self, body: Value) -> Result<Value, BackendError> {
        let mut req = self.http.post(&self.url).timeout(self.timeout).json(&body);
        if let Some(token) = self.token.as_deref() {
            req = req.bearer_auth(token);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| BackendError::Message(format!("harness request failed: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| BackendError::Message(format!("harness body: {e}")))?;
        if !status.is_success() {
            return Err(BackendError::Message(format!(
                "harness returned {status}: {}",
                text.chars().take(300).collect::<String>()
            )));
        }
        serde_json::from_str(&text).map_err(|e| BackendError::Message(format!("harness JSON: {e}")))
    }
}

impl LlmBackend for ExternalHarnessBackend {
    fn name(&self) -> &'static str {
        "external_harness"
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn review(&self, job: ReviewJob<'_>) -> Result<AgenticReviewResult, BackendError> {
        let body = json!({
            "job": "review",
            "claim_id": job.claim_id,
            "battle_id": job.battle_id,
            "model": self.model,
            "claim": job.inputs.claim,
            "claim_structure": job.inputs.claim_structure,
        });
        let payload = self.post(body).await?;
        let outcome = parse_harness_review(&payload)?;
        if !review_output_is_valid(&outcome) {
            return Err(BackendError::Message(
                "harness review JSON missing verdict or summary".into(),
            ));
        }
        Ok(AgenticReviewResult {
            outcome,
            usage: parse_harness_usage(&payload),
            tool_calls: payload
                .get("tool_calls")
                .and_then(|v| v.as_u64())
                .unwrap_or(0) as u32,
        })
    }

    async fn summarize(&self, job: SummaryJob<'_>) -> Result<SummaryJobResult, BackendError> {
        let body = json!({
            "job": "summary",
            "claim_id": job.claim_id,
            "battle_id": job.battle_id,
            "model": self.model,
        });
        let payload = self.post(body).await?;
        let text = parse_harness_summary(&payload)?;
        Ok(SummaryJobResult {
            text,
            model: self.model.clone(),
        })
    }
}

pub fn parse_harness_review(payload: &Value) -> Result<ReviewOutcome, BackendError> {
    let src = payload
        .get("review")
        .or_else(|| payload.get("outcome"))
        .unwrap_or(payload);
    serde_json::from_value(src.clone())
        .map_err(|e| BackendError::Message(format!("harness review parse: {e}")))
}

pub fn parse_harness_summary(payload: &Value) -> Result<String, BackendError> {
    if let Some(s) = payload.as_str() {
        if !s.trim().is_empty() {
            return Ok(s.to_string());
        }
    }
    for key in ["text", "summary", "executive_summary"] {
        if let Some(s) = payload.get(key).and_then(|v| v.as_str())
            && !s.trim().is_empty()
        {
            return Ok(s.to_string());
        }
    }
    Err(BackendError::Message(
        "harness summary JSON missing text/summary".into(),
    ))
}

fn parse_harness_usage(payload: &Value) -> Usage {
    let prompt_tokens = payload
        .pointer("/usage/prompt_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let completion_tokens = payload
        .pointer("/usage/completion_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as u32;
    let cost_micros = payload
        .pointer("/usage/cost_usd")
        .and_then(|v| v.as_f64())
        .map(|c| (c * 1_000_000.0).round() as i64)
        .unwrap_or(0);
    Usage {
        prompt_tokens,
        completion_tokens,
        cost_micros,
    }
}

async fn gemini_summary_chat(gemini: &GeminiClient, call: JobCall<'_>) -> Result<String, String> {
    let api_key = gemini
        .api_key()
        .ok_or_else(|| "GEMINI_API_KEY not configured".to_string())?;
    let model = gemini.model();
    let url = format!(
        "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={api_key}"
    );
    let body = json!({
        "systemInstruction": { "parts": [{ "text": call.system }] },
        "contents": [{ "role": "user", "parts": [{ "text": call.user }] }],
        "generationConfig": {
            "temperature": call.temperature,
            "maxOutputTokens": call.max_tokens,
        },
    });
    let resp = gemini
        .http_client()
        .post(&url)
        .timeout(call.timeout)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(format!("gemini summary {status}: {text}"));
    }
    let payload: Value = resp.json().await.map_err(|e| e.to_string())?;
    let text = payload["candidates"][0]["content"]["parts"]
        .as_array()
        .map(|parts| {
            parts
                .iter()
                .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    if text.trim().is_empty() {
        return Err("gemini summary returned empty content".into());
    }
    Ok(text)
}

/// Live reviewer: selected backend, Gemini fallback on error or
/// invalid structured output. Default provider is Gemini.
pub async fn run_live_review(
    config: &ReviewLlmConfig,
    job_gemini: &GeminiClient,
    inputs: AgenticReviewInputs<'_>,
    rubric: &str,
    budget: AgenticBudget,
    claim_id: Option<Uuid>,
    battle_id: Option<Uuid>,
) -> Result<(AgenticReviewResult, String), BackendError> {
    let gemini_backend = GeminiBackend::new(if config.provider == ReviewProvider::Gemini {
        config.model.clone()
    } else {
        job_gemini.model().to_string()
    });

    match config.provider {
        ReviewProvider::Gemini => {
            let result = gemini_backend
                .review(review_job(
                    job_gemini, inputs, rubric, budget, claim_id, battle_id,
                ))
                .await?;
            Ok((result, gemini_backend.model().to_string()))
        }
        ReviewProvider::OpenRouter => {
            if !config.openrouter_configured() {
                tracing::warn!(
                    event = "review_llm.fallback",
                    "REVIEW_LLM_PROVIDER=openrouter but OPENROUTER_API_KEY is unset; using Gemini"
                );
                let result = gemini_backend
                    .review(review_job(
                        job_gemini, inputs, rubric, budget, claim_id, battle_id,
                    ))
                    .await?;
                return Ok((result, gemini_backend.model().to_string()));
            }
            let backend = OpenRouterBackend::new(config.openrouter_client(&config.model));
            match backend
                .review(review_job(
                    job_gemini,
                    clone_inputs(&inputs),
                    rubric,
                    budget,
                    claim_id,
                    battle_id,
                ))
                .await
            {
                Ok(result) if review_output_is_valid(&result.outcome) => {
                    Ok((result, backend.model().to_string()))
                }
                Ok(_) => {
                    tracing::warn!(
                        event = "review_llm.fallback",
                        "OpenRouter review returned invalid output; falling back to Gemini"
                    );
                    let result = gemini_backend
                        .review(review_job(
                            job_gemini, inputs, rubric, budget, claim_id, battle_id,
                        ))
                        .await?;
                    Ok((result, gemini_backend.model().to_string()))
                }
                Err(e) => {
                    tracing::warn!(
                        event = "review_llm.fallback",
                        error = %e,
                        "OpenRouter review failed; falling back to Gemini"
                    );
                    let result = gemini_backend
                        .review(review_job(
                            job_gemini, inputs, rubric, budget, claim_id, battle_id,
                        ))
                        .await?;
                    Ok((result, gemini_backend.model().to_string()))
                }
            }
        }
        ReviewProvider::ExternalHarness => {
            let Some(url) = config.harness_url.as_deref() else {
                let result = gemini_backend
                    .review(review_job(
                        job_gemini, inputs, rubric, budget, claim_id, battle_id,
                    ))
                    .await?;
                return Ok((result, gemini_backend.model().to_string()));
            };
            let backend = ExternalHarnessBackend::new(
                url,
                config.harness_token.clone(),
                config.model.clone(),
            );
            match backend
                .review(review_job(
                    job_gemini,
                    clone_inputs(&inputs),
                    rubric,
                    budget,
                    claim_id,
                    battle_id,
                ))
                .await
            {
                Ok(result) if review_output_is_valid(&result.outcome) => {
                    Ok((result, backend.model().to_string()))
                }
                Ok(_) => {
                    tracing::warn!(
                        event = "review_llm.fallback",
                        "harness review returned invalid output; falling back to Gemini"
                    );
                    let result = gemini_backend
                        .review(review_job(
                            job_gemini, inputs, rubric, budget, claim_id, battle_id,
                        ))
                        .await?;
                    Ok((result, gemini_backend.model().to_string()))
                }
                Err(e) => {
                    tracing::warn!(
                        event = "review_llm.fallback",
                        error = %e,
                        "harness review failed; falling back to Gemini"
                    );
                    let result = gemini_backend
                        .review(review_job(
                            job_gemini, inputs, rubric, budget, claim_id, battle_id,
                        ))
                        .await?;
                    Ok((result, gemini_backend.model().to_string()))
                }
            }
        }
    }
}

fn review_job<'a>(
    gemini: &'a GeminiClient,
    inputs: AgenticReviewInputs<'a>,
    rubric: &'a str,
    budget: AgenticBudget,
    claim_id: Option<Uuid>,
    battle_id: Option<Uuid>,
) -> ReviewJob<'a> {
    ReviewJob {
        gemini,
        inputs,
        rubric,
        budget,
        claim_id,
        battle_id,
    }
}

fn clone_inputs<'a>(inputs: &AgenticReviewInputs<'a>) -> AgenticReviewInputs<'a> {
    AgenticReviewInputs {
        battle: inputs.battle,
        claim: inputs.claim,
        predecessor_claim: inputs.predecessor_claim,
        predecessor_structure: inputs.predecessor_structure,
        claim_structure: inputs.claim_structure,
        files: inputs.files,
        duplicate_artifact_hash_match: inputs.duplicate_artifact_hash_match,
        author_recent_claim_count: inputs.author_recent_claim_count,
        author: inputs.author,
        agent_backend: inputs.agent_backend,
        agent_model: inputs.agent_model,
    }
}

/// Summarizer dispatch used when `SUMMARY_LLM_PROVIDER=external_harness`.
/// Other summary providers stay on the existing `summary_llm` path so
/// defaults from the OpenRouter summary rollout do not change.
pub async fn summarize_via_backend(
    provider: ReviewProvider,
    config: &ReviewLlmConfig,
    job: SummaryJob<'_>,
) -> Result<SummaryJobResult, BackendError> {
    match provider {
        ReviewProvider::Gemini => {
            GeminiBackend::new(job.gemini.model().to_string())
                .summarize(job)
                .await
        }
        ReviewProvider::OpenRouter => {
            let model = if config.model.contains('/') {
                config.model.clone()
            } else {
                job.summary_config.model.clone()
            };
            OpenRouterBackend::new(config.openrouter_client(&model))
                .summarize(job)
                .await
        }
        ReviewProvider::ExternalHarness => {
            let url = config
                .harness_url
                .as_deref()
                .ok_or_else(|| BackendError::Message("REVIEW_HARNESS_URL is unset".into()))?;
            ExternalHarnessBackend::new(url, config.harness_token.clone(), config.model.clone())
                .summarize(job)
                .await
        }
    }
}

/// True when summary config asks for the harness.
pub fn summary_wants_harness(_summary: &SummaryLlmConfig) -> bool {
    std::env::var("SUMMARY_LLM_PROVIDER")
        .ok()
        .as_deref()
        .map(str::trim)
        .is_some_and(|v| {
            v.eq_ignore_ascii_case("external_harness") || v.eq_ignore_ascii_case("harness")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::gemini_service::BattleContext;
    use crate::services::review_tools::FileMap;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn default_provider_is_gemini() {
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues::default());
        assert_eq!(cfg.provider, ReviewProvider::Gemini);
        assert!(!cfg.shadow);
        assert_eq!(cfg.shadow_model, OPENROUTER_DEFAULT_MODEL);
        assert_eq!(cfg.shadow_rate, 1.0);
        assert_eq!(cfg.model, crate::services::gemini_service::DEFAULT_MODEL);
    }

    #[test]
    fn parse_provider_openrouter_and_harness() {
        assert_eq!(
            parse_review_provider(Some("openrouter"), false),
            ReviewProvider::OpenRouter
        );
        assert_eq!(
            parse_review_provider(Some("external_harness"), true),
            ReviewProvider::ExternalHarness
        );
        assert_eq!(
            parse_review_provider(Some("external_harness"), false),
            ReviewProvider::Gemini
        );
        assert_eq!(
            parse_review_provider(Some("nope"), true),
            ReviewProvider::Gemini
        );
    }

    #[test]
    fn shadow_flag_and_rate_parse() {
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            shadow: Some("1"),
            shadow_rate: Some("0.25"),
            shadow_model: Some("moonshotai/kimi-k3.2-flash"),
            ..Default::default()
        });
        assert!(cfg.shadow);
        assert_eq!(cfg.shadow_rate, 0.25);
        assert_eq!(parse_rate(Some("2")), 1.0, "rate is clamped to 1");
        assert_eq!(parse_rate(Some("-1")), 0.0);
        assert!(!parse_flag(Some("0")));
        assert!(parse_flag(Some("true")));
    }

    #[test]
    fn review_model_override() {
        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            provider: Some("gemini"),
            model: Some("gemini-2.5-flash"),
            ..Default::default()
        });
        assert_eq!(cfg.model, "gemini-2.5-flash");
    }

    #[tokio::test]
    async fn harness_review_posts_job_and_parses_verdict() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run"))
            .and(header("authorization", "Bearer harness-token"))
            .and(body_partial_json(json!({
                "job": "review",
                "model": "sandbox-model"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "verdict": "warn",
                "summary": "harness says warn",
                "suggestions": [],
                "moderation_flags": [],
                "tool_calls": 3,
                "usage": { "prompt_tokens": 11, "completion_tokens": 4, "cost_usd": 0.001 }
            })))
            .mount(&server)
            .await;

        let backend = ExternalHarnessBackend::new(
            format!("{}/run", server.uri()),
            Some("harness-token".into()),
            "sandbox-model",
        );
        let battle = BattleContext {
            title: "t".into(),
            description: "d".into(),
            status: "open".into(),
            existing_claims: vec![],
            claim_structures: vec![],
            previous_summary: None,
        };
        let files = FileMap::from_single_file(b"readme", Some("README.md"));
        let gemini = GeminiClient::new(None);
        let inputs = AgenticReviewInputs {
            battle: &battle,
            claim: "# Title",
            predecessor_claim: None,
            predecessor_structure: None,
            claim_structure: None,
            files: &files,
            duplicate_artifact_hash_match: false,
            author_recent_claim_count: 0,
            author: None,
            agent_backend: None,
            agent_model: None,
        };
        let result = backend
            .review(ReviewJob {
                gemini: &gemini,
                inputs,
                rubric: "r",
                budget: AgenticBudget::default(),
                claim_id: None,
                battle_id: None,
            })
            .await
            .unwrap();
        assert_eq!(result.outcome.verdict.as_deref(), Some("warn"));
        assert_eq!(result.tool_calls, 3);
        assert_eq!(result.usage.prompt_tokens, 11);
    }

    #[tokio::test]
    async fn harness_summary_posts_job_and_reads_text() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run"))
            .and(body_partial_json(json!({
                "job": "summary",
                "model": "sandbox-model"
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "summary": "Battle currently favors A over B."
            })))
            .mount(&server)
            .await;

        let backend =
            ExternalHarnessBackend::new(format!("{}/run", server.uri()), None, "sandbox-model");
        let gemini = GeminiClient::new(None);
        let summary_cfg = SummaryLlmConfig::from_values(None, None, None, None, None);
        let result = backend
            .summarize(SummaryJob {
                gemini: &gemini,
                call: JobCall {
                    job: "battle_summary",
                    system: "sys",
                    user: "usr",
                    temperature: 0.2,
                    max_tokens: 100,
                    timeout: Duration::from_secs(5),
                    json_object: false,
                    claim_id: None,
                    battle_id: None,
                },
                claim_id: None,
                battle_id: None,
                summary_config: &summary_cfg,
            })
            .await
            .unwrap();
        assert_eq!(result.text, "Battle currently favors A over B.");
    }

    #[tokio::test]
    async fn harness_error_is_returned() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/run"))
            .respond_with(ResponseTemplate::new(503).set_body_string("nope"))
            .mount(&server)
            .await;
        let backend = ExternalHarnessBackend::new(format!("{}/run", server.uri()), None, "m");
        let gemini = GeminiClient::new(None);
        let battle = BattleContext {
            title: "t".into(),
            description: "d".into(),
            status: "open".into(),
            existing_claims: vec![],
            claim_structures: vec![],
            previous_summary: None,
        };
        let files = FileMap::from_single_file(b"readme", Some("README.md"));
        let err = backend
            .review(ReviewJob {
                gemini: &gemini,
                inputs: AgenticReviewInputs {
                    battle: &battle,
                    claim: "c",
                    predecessor_claim: None,
                    predecessor_structure: None,
                    claim_structure: None,
                    files: &files,
                    duplicate_artifact_hash_match: false,
                    author_recent_claim_count: 0,
                    author: None,
                    agent_backend: None,
                    agent_model: None,
                },
                rubric: "r",
                budget: AgenticBudget::default(),
                claim_id: None,
                battle_id: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("503"));
    }

    #[tokio::test]
    async fn live_openrouter_invalid_output_falls_back_to_gemini_error_without_key() {
        // Gemini has no key, so fallback surfaces NoApiKey rather than
        // publishing the invalid OpenRouter verdict.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "tool_calls": [{
                            "id": "c1",
                            "type": "function",
                            "function": {
                                "name": "submit_stage1",
                                "arguments": "{\"verdict_hint\":\"block\",\"summary\":\"\",\"keywords\":[]}"
                            }
                        }]
                    }
                }]
            })))
            .mount(&server)
            .await;

        let cfg = ReviewLlmConfig::from_values(ReviewLlmConfigValues {
            provider: Some("openrouter"),
            model: Some(OPENROUTER_DEFAULT_MODEL),
            openrouter_api_key: Some("k"),
            openrouter_base_url: Some(&server.uri()),
            ..Default::default()
        });
        let gemini = GeminiClient::new(None);
        let battle = BattleContext {
            title: "t".into(),
            description: "d".into(),
            status: "open".into(),
            existing_claims: vec![],
            claim_structures: vec![],
            previous_summary: None,
        };
        let files = FileMap::from_single_file(b"readme", Some("README.md"));
        let err = run_live_review(
            &cfg,
            &gemini,
            AgenticReviewInputs {
                battle: &battle,
                claim: "c",
                predecessor_claim: None,
                predecessor_structure: None,
                claim_structure: None,
                files: &files,
                duplicate_artifact_hash_match: false,
                author_recent_claim_count: 0,
                author: None,
                agent_backend: None,
                agent_model: None,
            },
            "rubric",
            AgenticBudget::default(),
            None,
            None,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("gemini") || err.to_string().contains("api key"),
            "unexpected error: {err}"
        );
    }
}
