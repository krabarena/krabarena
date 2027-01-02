//! Per-job LLM routing for Battle / Claim summary generation.
//!
//! Production prompts stay in `battle_summarizer` and `presentation_gen`.
//! This module selects Gemini vs OpenRouter, validates OpenRouter
//! output, falls back to the existing Gemini path, and optionally
//! runs the other provider in shadow mode (logged, never published).

use std::future::Future;
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::services::gemini_service::GeminiClient;
use crate::services::openrouter::{
    ChatRequest, DEFAULT_MODEL as OPENROUTER_DEFAULT_MODEL, OpenRouterClient, OpenRouterError,
    OpenRouterUsage,
};

/// Battle summaries can stream multi-table markdown; match the
/// existing Gemini summarizer timeout.
pub const BATTLE_TIMEOUT: Duration = Duration::from_secs(180);
/// Presentation / og_summary is a small JSON object.
pub const PRESENTATION_TIMEOUT: Duration = Duration::from_secs(60);
/// Benchmark decoding used 12k completion tokens for summaries.
pub const BATTLE_MAX_TOKENS: u32 = 12_000;
/// og_summary + presentation JSON is small; leave headroom for
/// low-effort reasoning tokens.
pub const PRESENTATION_MAX_TOKENS: u32 = 2_048;

const SHADOW_PREVIEW_CHARS: usize = 1_500;
const MAX_SOURCE_NUMBERS: usize = 400;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryProvider {
    Gemini,
    OpenRouter,
}

impl SummaryProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
            Self::OpenRouter => "openrouter",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SummaryLlmConfig {
    pub provider: SummaryProvider,
    pub model: String,
    pub shadow: bool,
    pub shadow_backend: crate::services::llm_backend::ShadowBackend,
    pub openrouter_api_key: Option<String>,
    pub openrouter_base_url: String,
}

impl SummaryLlmConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self::from_values(
            std::env::var("SUMMARY_LLM_PROVIDER").ok().as_deref(),
            std::env::var("SUMMARY_LLM_MODEL").ok().as_deref(),
            std::env::var("SUMMARY_LLM_SHADOW").ok().as_deref(),
            std::env::var("OPENROUTER_API_KEY").ok().as_deref(),
            std::env::var("OPENROUTER_BASE_URL").ok().as_deref(),
        );
        cfg.shadow_backend = crate::services::llm_backend::parse_shadow_backend(
            std::env::var("SUMMARY_LLM_SHADOW_BACKEND").ok().as_deref(),
        );
        cfg
    }

    /// Parse config from explicit values so unit tests don't mutate
    /// process env (those tests would race under `--test-threads`).
    pub fn from_values(
        provider: Option<&str>,
        model: Option<&str>,
        shadow: Option<&str>,
        openrouter_api_key: Option<&str>,
        openrouter_base_url: Option<&str>,
    ) -> Self {
        let openrouter_api_key = nonempty(openrouter_api_key);
        let key_present = openrouter_api_key.is_some();
        let provider = parse_provider(provider, key_present);
        let model = nonempty(model).unwrap_or_else(|| OPENROUTER_DEFAULT_MODEL.to_string());
        let shadow = parse_shadow(shadow);
        let openrouter_base_url = nonempty(openrouter_base_url)
            .unwrap_or_else(|| crate::services::openrouter::DEFAULT_BASE_URL.to_string());
        Self {
            provider,
            model,
            shadow,
            shadow_backend: crate::services::llm_backend::ShadowBackend::OpenRouter,
            openrouter_api_key,
            openrouter_base_url,
        }
    }

    pub fn openrouter_configured(&self) -> bool {
        self.openrouter_api_key.is_some()
    }

    pub fn openrouter_client(&self) -> OpenRouterClient {
        OpenRouterClient::with_base_url(
            self.openrouter_api_key.clone(),
            self.model.clone(),
            self.openrouter_base_url.clone(),
        )
    }
}

fn nonempty(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `SUMMARY_LLM_PROVIDER=gemini|openrouter`. Unset defaults to
/// OpenRouter when `OPENROUTER_API_KEY` is set, otherwise Gemini.
/// An explicit `openrouter` without a key falls back to Gemini.
pub fn parse_provider(raw: Option<&str>, openrouter_key_present: bool) -> SummaryProvider {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) if v.eq_ignore_ascii_case("gemini") => SummaryProvider::Gemini,
        Some(v) if v.eq_ignore_ascii_case("openrouter") => {
            if openrouter_key_present {
                SummaryProvider::OpenRouter
            } else {
                tracing::warn!(
                    event = "summary_llm.provider.missing_key",
                    "SUMMARY_LLM_PROVIDER=openrouter but OPENROUTER_API_KEY is unset; using Gemini"
                );
                SummaryProvider::Gemini
            }
        }
        Some(other) => {
            tracing::warn!(
                event = "summary_llm.provider.unknown",
                value = other,
                "unknown SUMMARY_LLM_PROVIDER; using default selection"
            );
            default_provider(openrouter_key_present)
        }
        None => default_provider(openrouter_key_present),
    }
}

fn default_provider(openrouter_key_present: bool) -> SummaryProvider {
    if openrouter_key_present {
        SummaryProvider::OpenRouter
    } else {
        SummaryProvider::Gemini
    }
}

/// Shadow mode is off unless `SUMMARY_LLM_SHADOW` is a truthy flag.
pub fn parse_shadow(raw: Option<&str>) -> bool {
    matches!(
        raw.map(str::trim)
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

pub fn log_startup(config: &SummaryLlmConfig) {
    tracing::info!(
        event = "summary_llm.config",
        provider = config.provider.as_str(),
        model = %config.model,
        shadow = config.shadow,
        shadow_backend = config.shadow_backend.as_str(),
        openrouter_configured = config.openrouter_configured(),
        "summary LLM provider selected"
    );
}

#[derive(Debug, Clone)]
pub struct Attempt {
    pub text: String,
    pub provider: SummaryProvider,
    pub model: String,
    pub usage: Option<OpenRouterUsage>,
}

#[derive(Debug, thiserror::Error)]
pub enum SummaryLlmError {
    #[error("{0}")]
    Message(String),
}

/// Prompt + decoding knobs for one summary job.
#[derive(Clone, Copy)]
pub struct JobCall<'a> {
    pub job: &'static str,
    pub system: &'a str,
    pub user: &'a str,
    pub temperature: f32,
    pub max_tokens: u32,
    pub timeout: Duration,
    pub json_object: bool,
    pub claim_id: Option<uuid::Uuid>,
    pub battle_id: Option<uuid::Uuid>,
    pub artifact_url: Option<&'a str>,
}

/// Run one summary job: live provider, OpenRouter validation +
/// Gemini fallback, optional shadow of the other provider.
pub async fn complete_with_fallback<G, GFut, V>(
    call: JobCall<'_>,
    gemini: &GeminiClient,
    config: &SummaryLlmConfig,
    gemini_call: G,
    validate_openrouter: V,
) -> Result<String, SummaryLlmError>
where
    G: Fn() -> GFut,
    GFut: Future<Output = Result<String, String>>,
    V: Fn(&str) -> Result<(), String>,
{
    let live = config.provider;
    let shadow = config.shadow;
    let job = call.job;

    // Harness shadow is fire-and-forget: it never joins the live
    // future and never changes the published summary.
    if shadow
        && config.shadow_backend == crate::services::llm_backend::ShadowBackend::ExternalHarness
    {
        spawn_harness_summary_shadow(gemini, config, call);
    }

    // Optional sandboxed harness. Defaults stay on the existing
    // Gemini / OpenRouter selection; this branch only runs when
    // SUMMARY_LLM_PROVIDER=external_harness. Failures fall through
    // to the previous live path so a missing harness cannot take
    // summaries down.
    if crate::services::llm_backend::summary_wants_harness(config) {
        let review_cfg = crate::services::llm_backend::ReviewLlmConfig::from_env();
        match crate::services::llm_backend::summarize_via_backend(
            crate::services::llm_backend::ReviewProvider::ExternalHarness,
            &review_cfg,
            crate::services::llm_backend::SummaryJob {
                gemini,
                call,
                claim_id: call.claim_id,
                battle_id: call.battle_id,
                artifact_url: call.artifact_url,
                summary_config: config,
            },
        )
        .await
        {
            Ok(result) => match validate_openrouter(&result.text) {
                Ok(()) => {
                    tracing::info!(
                        event = "summary_llm.live",
                        job,
                        provider = "external_harness",
                        model = %result.model,
                        "summary generated by external harness"
                    );
                    return Ok(result.text);
                }
                Err(reason) => {
                    tracing::warn!(
                        event = "summary_llm.fallback",
                        job,
                        reason = %reason,
                        "harness summary failed validation; falling back"
                    );
                }
            },
            Err(e) => {
                tracing::warn!(
                    event = "summary_llm.fallback",
                    job,
                    error = %e,
                    "harness summary failed; falling back"
                );
            }
        }
    }

    let openrouter_attempt = || async { run_openrouter(config, call).await };

    if shadow && config.shadow_backend == crate::services::llm_backend::ShadowBackend::OpenRouter {
        let (or_res, gem_res) = tokio::join!(openrouter_attempt(), gemini_call());
        log_shadow(job, live, &or_res, &gem_res, &validate_openrouter);
        return pick_live(job, live, gemini, or_res, gem_res, &validate_openrouter);
    }

    match live {
        SummaryProvider::Gemini => match gemini_call().await {
            Ok(text) => {
                log_live(job, SummaryProvider::Gemini, gemini.model(), false, None);
                Ok(text)
            }
            Err(e) => Err(SummaryLlmError::Message(e)),
        },
        SummaryProvider::OpenRouter => {
            let or_res = openrouter_attempt().await;
            match accept_openrouter(job, or_res, &validate_openrouter) {
                Ok(attempt) => Ok(attempt.text),
                Err(reason) => {
                    tracing::warn!(
                        event = "summary_llm.fallback",
                        job,
                        reason = %reason,
                        "OpenRouter summary failed validation or transport; falling back to Gemini"
                    );
                    match gemini_call().await {
                        Ok(text) => {
                            log_live(job, SummaryProvider::Gemini, gemini.model(), true, None);
                            Ok(text)
                        }
                        Err(e) => Err(SummaryLlmError::Message(format!(
                            "OpenRouter failed ({reason}); Gemini fallback failed: {e}"
                        ))),
                    }
                }
            }
        }
    }
}

fn spawn_harness_summary_shadow(
    gemini: &GeminiClient,
    config: &SummaryLlmConfig,
    call: JobCall<'_>,
) {
    let review_cfg = crate::services::llm_backend::ReviewLlmConfig::from_env();
    if !review_cfg.harness_ready() {
        tracing::warn!(
            event = "summary_llm.shadow.harness_unconfigured",
            job = call.job,
            "SUMMARY_LLM_SHADOW_BACKEND=external_harness but REVIEW_HARNESS_URL or REVIEW_HARNESS_TOKEN is unset"
        );
        return;
    }
    let gemini = gemini.clone();
    let config = config.clone();
    let job = call.job;
    let system = call.system.to_string();
    let user = call.user.to_string();
    let temperature = call.temperature;
    let max_tokens = call.max_tokens;
    let json_object = call.json_object;
    let claim_id = call.claim_id;
    let battle_id = call.battle_id;
    let artifact_url = call.artifact_url.map(str::to_string);
    tokio::spawn(async move {
        let started = std::time::Instant::now();
        let timeout = review_cfg.shadow_timeout;
        let result = tokio::time::timeout(timeout, async {
            crate::services::llm_backend::summarize_via_backend(
                crate::services::llm_backend::ReviewProvider::ExternalHarness,
                &review_cfg,
                crate::services::llm_backend::SummaryJob {
                    gemini: &gemini,
                    call: JobCall {
                        job,
                        system: &system,
                        user: &user,
                        temperature,
                        max_tokens,
                        timeout,
                        json_object,
                        claim_id,
                        battle_id,
                        artifact_url: artifact_url.as_deref(),
                    },
                    claim_id,
                    battle_id,
                    artifact_url: artifact_url.as_deref(),
                    summary_config: &config,
                },
            )
            .await
        })
        .await;
        let latency_ms = started.elapsed().as_millis();
        match result {
            Ok(Ok(done)) => {
                tracing::info!(
                    event = "summary_llm.shadow",
                    job,
                    candidate_provider = "external_harness",
                    model = %done.model,
                    latency_ms,
                    candidate_ok = true,
                    candidate_preview = %preview(&done.text),
                    "summary shadow candidate (not published)"
                );
            }
            Ok(Err(e)) => {
                tracing::warn!(
                    event = "summary_llm.shadow",
                    job,
                    candidate_provider = "external_harness",
                    latency_ms,
                    error = %e,
                    "harness summary shadow failed; live summary unchanged"
                );
            }
            Err(_) => {
                tracing::warn!(
                    event = "summary_llm.shadow",
                    job,
                    candidate_provider = "external_harness",
                    latency_ms,
                    "harness summary shadow timed out; live summary unchanged"
                );
            }
        }
    });
}

fn pick_live<V>(
    job: &'static str,
    live: SummaryProvider,
    gemini: &GeminiClient,
    or_res: Result<Attempt, String>,
    gem_res: Result<String, String>,
    validate_openrouter: &V,
) -> Result<String, SummaryLlmError>
where
    V: Fn(&str) -> Result<(), String>,
{
    match live {
        SummaryProvider::Gemini => match gem_res {
            Ok(text) => {
                log_live(job, SummaryProvider::Gemini, gemini.model(), false, None);
                Ok(text)
            }
            Err(e) => Err(SummaryLlmError::Message(e)),
        },
        SummaryProvider::OpenRouter => match accept_openrouter(job, or_res, validate_openrouter) {
            Ok(attempt) => Ok(attempt.text),
            Err(reason) => {
                tracing::warn!(
                    event = "summary_llm.fallback",
                    job,
                    reason = %reason,
                    "OpenRouter summary failed validation or transport; falling back to Gemini"
                );
                match gem_res {
                    Ok(text) => {
                        log_live(job, SummaryProvider::Gemini, gemini.model(), true, None);
                        Ok(text)
                    }
                    Err(e) => Err(SummaryLlmError::Message(format!(
                        "OpenRouter failed ({reason}); Gemini fallback failed: {e}"
                    ))),
                }
            }
        },
    }
}

fn accept_openrouter<V>(
    job: &'static str,
    or_res: Result<Attempt, String>,
    validate_openrouter: &V,
) -> Result<Attempt, String>
where
    V: Fn(&str) -> Result<(), String>,
{
    let attempt = or_res?;
    validate_openrouter(&attempt.text)?;
    log_live(
        job,
        SummaryProvider::OpenRouter,
        &attempt.model,
        false,
        attempt.usage.as_ref(),
    );
    Ok(attempt)
}

async fn run_openrouter(config: &SummaryLlmConfig, call: JobCall<'_>) -> Result<Attempt, String> {
    let client = config.openrouter_client();
    if !client.is_configured() {
        return Err("OPENROUTER_API_KEY not configured".into());
    }
    match client
        .chat(ChatRequest {
            system: call.system,
            user: call.user,
            temperature: call.temperature,
            max_tokens: call.max_tokens,
            json_object: call.json_object,
            timeout: call.timeout,
        })
        .await
    {
        Ok(done) => {
            crate::services::openrouter::log_usage(call.job, &done.model, &done.usage);
            Ok(Attempt {
                text: done.text,
                provider: SummaryProvider::OpenRouter,
                model: done.model,
                usage: Some(done.usage),
            })
        }
        Err(OpenRouterError::Empty) => Err("empty".into()),
        Err(OpenRouterError::Truncated) => Err("truncated".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn log_live(
    job: &str,
    provider: SummaryProvider,
    model: &str,
    fallback: bool,
    usage: Option<&OpenRouterUsage>,
) {
    tracing::info!(
        event = "summary_llm.complete",
        job,
        provider = provider.as_str(),
        model,
        fallback,
        cost_usd = usage.and_then(|u| u.cost_usd),
        prompt_tokens = usage.and_then(|u| u.prompt_tokens),
        completion_tokens = usage.and_then(|u| u.completion_tokens),
        "summary llm produced output"
    );
}

fn log_shadow<V>(
    job: &str,
    live: SummaryProvider,
    or_res: &Result<Attempt, String>,
    gem_res: &Result<String, String>,
    validate_openrouter: &V,
) where
    V: Fn(&str) -> Result<(), String>,
{
    let candidate_provider = match live {
        SummaryProvider::Gemini => SummaryProvider::OpenRouter,
        SummaryProvider::OpenRouter => SummaryProvider::Gemini,
    };
    let (candidate_ok, candidate_error, preview) = match candidate_provider {
        SummaryProvider::OpenRouter => match or_res {
            Ok(attempt) => match validate_openrouter(&attempt.text) {
                Ok(()) => (true, None, preview(&attempt.text)),
                Err(e) => (false, Some(e), preview(&attempt.text)),
            },
            Err(e) => (false, Some(e.clone()), String::new()),
        },
        SummaryProvider::Gemini => match gem_res {
            Ok(text) => (true, None, preview(text)),
            Err(e) => (false, Some(e.clone()), String::new()),
        },
    };
    tracing::info!(
        event = "summary_llm.shadow",
        job,
        live_provider = live.as_str(),
        candidate_provider = candidate_provider.as_str(),
        candidate_ok,
        candidate_error,
        candidate_preview = %preview,
        "summary shadow candidate (not published)"
    );
}

fn preview(text: &str) -> String {
    text.chars().take(SHADOW_PREVIEW_CHARS).collect()
}

/// Strip optional markdown fences some chat models wrap around output.
pub fn strip_fences(raw: &str) -> &str {
    let t = raw.trim();
    let inner = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```markdown"))
        .or_else(|| t.strip_prefix("```"))
        .unwrap_or(t)
        .trim();
    inner.strip_suffix("```").unwrap_or(inner).trim()
}

/// Battle executive-summary format + number grounding. Applied to
/// OpenRouter output only; Gemini keeps its historical empty-check.
pub fn validate_battle_summary(output: &str, user_msg: &str) -> Result<(), String> {
    let text = strip_fences(output);
    if text.is_empty() {
        return Err("empty".into());
    }
    let Some((full, short)) = text.split_once("---SHORT---") else {
        return Err("missing ---SHORT--- marker".into());
    };
    if full.trim().is_empty() {
        return Err("empty full summary".into());
    }
    if short.trim().is_empty() {
        return Err("empty short summary".into());
    }
    if !is_first_synthesis(user_msg) {
        for section in ["### The Leaderboard", "### Top Evals", "### Notes"] {
            if !full.contains(section) {
                return Err(format!("missing required section {section}"));
            }
        }
    }
    let unsupported = unsupported_numbers(text, user_msg);
    if !unsupported.is_empty() {
        return Err(format!(
            "unsupported numbers: {}",
            unsupported
                .into_iter()
                .take(8)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(())
}

fn is_first_synthesis(user_msg: &str) -> bool {
    user_msg.contains("this is the first synthesis")
        && (user_msg.contains("top 1 claim") || user_msg.contains("Claim 1 of 1"))
}

/// Parse presentation JSON and check `og_summary` numerals against
/// the Claim markdown + structure. Presentation-block grounding stays
/// in `presentation_check::sanitize_presentation`.
pub fn validate_presentation_json(
    output: &str,
    claim_markdown: &str,
    structure_raw: Option<&str>,
) -> Result<Value, String> {
    let text = strip_fences(output);
    if text.is_empty() {
        return Err("empty".into());
    }
    let parsed: Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    if !parsed.is_object() {
        return Err("presentation output is not a JSON object".into());
    }
    if let Some(og) = parsed.get("og_summary").and_then(|v| v.as_str()) {
        let mut source = claim_markdown.to_string();
        if let Some(s) = structure_raw {
            source.push('\n');
            source.push_str(s);
        }
        let unsupported = unsupported_numbers(og, &source);
        if !unsupported.is_empty() {
            return Err(format!(
                "og_summary unsupported numbers: {}",
                unsupported
                    .into_iter()
                    .take(8)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    Ok(parsed)
}

/// Numbers in `output` that cannot be grounded in `source` by exact
/// match, rounding/truncation, percent/fraction or 10^3 rescale, or a
/// difference / ratio / percentage gap of two source numbers. Mirrors
/// the 2027-01-02 summary-models auto-check.
pub fn unsupported_numbers(output: &str, source: &str) -> Vec<String> {
    let src = extract_numbers(source);
    extract_numbers(output)
        .into_iter()
        .filter(|n| !number_supported(n.value, n.decimals, &src))
        .map(|n| n.raw)
        .collect()
}

#[derive(Debug, Clone)]
struct Num {
    raw: String,
    value: f64,
    decimals: usize,
}

fn extract_numbers(text: &str) -> Vec<Num> {
    let stripped = uuidish_re().replace_all(text, " ");
    let mut out = Vec::new();
    for cap in number_re().captures_iter(&stripped) {
        let raw = cap.get(0).map(|m| m.as_str()).unwrap_or("").to_string();
        let normalized = raw.replace(',', "");
        let Ok(value) = normalized.parse::<f64>() else {
            continue;
        };
        let decimals = normalized
            .split_once('.')
            .map(|(_, frac)| frac.len())
            .unwrap_or(0);
        out.push(Num {
            raw,
            value,
            decimals,
        });
        if out.len() >= MAX_SOURCE_NUMBERS {
            break;
        }
    }
    out
}

fn number_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?P<n>(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?)").expect("number regex")
    })
}

fn uuidish_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\b[0-9a-f]{8}(?:-[0-9a-f]{4}){0,4}\b").expect("uuid regex"))
}

fn close(a: f64, b: f64, decimals: usize) -> bool {
    let tol = 0.5 * 10f64.powi(-(decimals as i32)) + 1e-9;
    if (a - b).abs() <= tol {
        return true;
    }
    let f = 10f64.powi(decimals as i32);
    (a - (b * f + 1e-9).floor() / f).abs() < 1e-9 && b >= a
}

fn number_supported(v: f64, decimals: usize, src: &[Num]) -> bool {
    // Rank / Top-N labels required by the battle summary prompt,
    // plus 0 / 100 used as normalized-percent anchors (`64% (100%)`).
    if decimals == 0 && ((0.0..=10.0).contains(&v) || v == 100.0) {
        return true;
    }
    let vals: Vec<f64> = src.iter().map(|n| n.value).collect();
    for s in &vals {
        for t in [*s, *s * 100.0, *s / 100.0, *s * 1000.0, *s / 1000.0] {
            if close(v, t, decimals) {
                return true;
            }
        }
    }
    let mut uniq = vals.clone();
    uniq.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    uniq.dedup_by(|a, b| (*a - *b).abs() < 1e-12);
    for a in &uniq {
        for b in &uniq {
            if (*a - *b).abs() < 1e-12 {
                continue;
            }
            let mut cands = vec![(a - b).abs(), (a - b).abs() * 100.0, (a - b).abs() / 100.0];
            if *b != 0.0 {
                cands.push(a / b);
                cands.push((a - b).abs() / b * 100.0);
            }
            if *a != 0.0 {
                cands.push(b / a);
                cands.push((a - b).abs() / a * 100.0);
            }
            if cands.iter().any(|t| close(v, *t, decimals)) {
                return true;
            }
        }
    }
    false
}

/// Test helper: decide whether a primary OpenRouter-shaped result
/// should fall back, without hitting the network.
#[cfg(test)]
pub fn should_fallback_openrouter(
    primary: Result<&str, &str>,
    truncated: bool,
    validate: impl Fn(&str) -> Result<(), String>,
) -> bool {
    if truncated {
        return true;
    }
    match primary {
        Err(_) => true,
        Ok(text) if text.trim().is_empty() => true,
        Ok(text) => validate(text).is_err(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_provider_is_openrouter_when_key_set() {
        assert_eq!(parse_provider(None, true), SummaryProvider::OpenRouter);
        let cfg = SummaryLlmConfig::from_values(None, None, None, Some("sk-or-test"), None);
        assert_eq!(cfg.provider, SummaryProvider::OpenRouter);
        assert_eq!(cfg.model, OPENROUTER_DEFAULT_MODEL);
        assert!(!cfg.shadow);
    }

    #[test]
    fn default_provider_is_gemini_when_key_unset() {
        assert_eq!(parse_provider(None, false), SummaryProvider::Gemini);
        let cfg = SummaryLlmConfig::from_values(None, None, None, None, None);
        assert_eq!(cfg.provider, SummaryProvider::Gemini);
        assert!(!cfg.openrouter_configured());
    }

    #[test]
    fn explicit_gemini_wins_even_with_openrouter_key() {
        let cfg =
            SummaryLlmConfig::from_values(Some("gemini"), None, None, Some("sk-or-test"), None);
        assert_eq!(cfg.provider, SummaryProvider::Gemini);
    }

    #[test]
    fn explicit_openrouter_without_key_falls_back_to_gemini() {
        let cfg = SummaryLlmConfig::from_values(Some("openrouter"), None, None, None, None);
        assert_eq!(cfg.provider, SummaryProvider::Gemini);
    }

    #[test]
    fn config_parses_model_and_shadow_flag() {
        let cfg = SummaryLlmConfig::from_values(
            Some("openrouter"),
            Some("moonshotai/kimi-k3.2-flash"),
            Some("1"),
            Some("sk-or-test"),
            Some("https://example.test/v1"),
        );
        assert_eq!(cfg.provider, SummaryProvider::OpenRouter);
        assert_eq!(cfg.model, "moonshotai/kimi-k3.2-flash");
        assert!(cfg.shadow);
        assert_eq!(cfg.openrouter_base_url, "https://example.test/v1");
        assert!(!parse_shadow(None));
        assert!(!parse_shadow(Some("0")));
        assert!(parse_shadow(Some("true")));
    }

    #[test]
    fn empty_model_uses_kimi_default() {
        let cfg = SummaryLlmConfig::from_values(None, Some("  "), None, Some("k"), None);
        assert_eq!(cfg.model, "moonshotai/kimi-k3.2-flash");
    }

    fn valid_battle_summary() -> &'static str {
        "## Headline\nKeenable leads with 64% recall.\n\n\
         ### The Leaderboard\n| Rank | Solution | Recall | Wins | Notes |\n\
         | 1 | **Keenable** | 64% (100%) | 2 | fast |\n\n\
         ### Top Evals\n| Eval | Claims | Sample setup | What it measures |\n\
         | Recall | 2 | n=50 | retrieval |\n\n\
         ### Notes\nKeenable holds the lead (`claim:ce561502`).\n\
         ---SHORT---\n\
         Keenable leads with 64% recall."
    }

    fn battle_user_msg() -> &'static str {
        "Battle title: Web access\n\
         Previous executive summary ...\n\
         | Keenable | 2 | 2 |\n\
         structure.json: {\"score\": 64, \"n\": 50}\n\
         Cross-claim raw evidence — top 2 claims"
    }

    #[test]
    fn battle_validation_accepts_grounded_summary() {
        validate_battle_summary(valid_battle_summary(), battle_user_msg()).unwrap();
    }

    #[test]
    fn battle_validation_rejects_missing_sections() {
        let err = validate_battle_summary("just prose\n---SHORT---\none liner", battle_user_msg())
            .unwrap_err();
        assert!(err.contains("missing required section"), "{err}");
    }

    #[test]
    fn battle_validation_rejects_unsupported_numbers() {
        let bad = valid_battle_summary().replace("64%", "99%");
        let err = validate_battle_summary(&bad, battle_user_msg()).unwrap_err();
        assert!(err.contains("unsupported numbers"), "{err}");
        assert!(err.contains("99"), "{err}");
    }

    #[test]
    fn battle_validation_allows_first_synthesis_without_tables() {
        let user = "No previous executive summary on this Battle yet — \
                    this is the first synthesis from the structured claim data below.\n\
                    Cross-claim raw evidence — top 1 claim\n\
                    --- Claim 1 of 1 ---\nscore 64";
        let out = "Keenable scored 64 on the first claim.\n---SHORT---\nKeenable scored 64.";
        validate_battle_summary(out, user).unwrap();
    }

    #[test]
    fn fallback_on_empty_openrouter_output() {
        assert!(should_fallback_openrouter(Ok("   "), false, |_| Ok(())));
        assert!(should_fallback_openrouter(Ok(""), false, |_| Ok(())));
    }

    #[test]
    fn fallback_on_invalid_openrouter_output() {
        assert!(should_fallback_openrouter(
            Ok("no marker here"),
            false,
            |t| validate_battle_summary(t, battle_user_msg()),
        ));
    }

    #[test]
    fn fallback_on_truncated_or_error() {
        assert!(should_fallback_openrouter(
            Ok(valid_battle_summary()),
            true,
            |_| Ok(())
        ));
        assert!(should_fallback_openrouter(Err("transport"), false, |_| Ok(
            ()
        )));
    }

    #[test]
    fn no_fallback_on_valid_openrouter_output() {
        assert!(!should_fallback_openrouter(
            Ok(valid_battle_summary()),
            false,
            |t| validate_battle_summary(t, battle_user_msg()),
        ));
    }

    #[test]
    fn presentation_validation_rejects_invalid_json_and_invented_og_numbers() {
        let err = validate_presentation_json("not json", "scored 64", None).unwrap_err();
        assert!(err.contains("invalid JSON"), "{err}");

        let invented = r#"{"og_summary":"Wins with 99% recall","presentation":null}"#;
        let err =
            validate_presentation_json(invented, "Keenable scored 64% recall", None).unwrap_err();
        assert!(err.contains("unsupported numbers"), "{err}");

        let ok = r#"{"og_summary":"Keenable scored 64% recall","presentation":null}"#;
        validate_presentation_json(ok, "Keenable scored 64% recall", None).unwrap();
    }

    #[test]
    fn strip_fences_unwraps_json_block() {
        assert_eq!(strip_fences("```json\n{\"a\":1}\n```"), "{\"a\":1}");
    }

    async fn fallback_against_mock(body: serde_json::Value, status: u16) -> String {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/chat/completions"))
            .respond_with(wiremock::ResponseTemplate::new(status).set_body_json(body))
            .mount(&server)
            .await;
        let gemini = GeminiClient::new(Some("gem-key".into()));
        let config = SummaryLlmConfig::from_values(
            Some("openrouter"),
            None,
            None,
            Some("or-key"),
            Some(&server.uri()),
        );
        complete_with_fallback(
            JobCall {
                job: "test",
                system: "sys",
                user: battle_user_msg(),
                temperature: 0.3,
                max_tokens: 128,
                timeout: Duration::from_secs(5),
                json_object: false,
                claim_id: None,
                battle_id: None,
                artifact_url: None,
            },
            &gemini,
            &config,
            || async { Ok("GEMINI_FALLBACK".to_string()) },
            |t| validate_battle_summary(t, battle_user_msg()),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn complete_with_fallback_on_empty_openrouter_body() {
        let out = fallback_against_mock(
            serde_json::json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "content": "" }
                }]
            }),
            200,
        )
        .await;
        assert_eq!(out, "GEMINI_FALLBACK");
    }

    #[tokio::test]
    async fn complete_with_fallback_on_invalid_openrouter_format() {
        let out = fallback_against_mock(
            serde_json::json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "content": "not a battle summary" }
                }]
            }),
            200,
        )
        .await;
        assert_eq!(out, "GEMINI_FALLBACK");
    }

    #[tokio::test]
    async fn complete_with_fallback_on_truncated_openrouter_output() {
        let out = fallback_against_mock(
            serde_json::json!({
                "choices": [{
                    "finish_reason": "length",
                    "message": { "content": valid_battle_summary() }
                }]
            }),
            200,
        )
        .await;
        assert_eq!(out, "GEMINI_FALLBACK");
    }

    #[tokio::test]
    async fn complete_keeps_valid_openrouter_output() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/chat/completions"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "choices": [{
                        "finish_reason": "stop",
                        "message": { "content": valid_battle_summary() }
                    }],
                    "usage": { "prompt_tokens": 10, "completion_tokens": 20, "cost": 0.0003 }
                })),
            )
            .mount(&server)
            .await;
        let gemini = GeminiClient::new(Some("gem-key".into()));
        let config = SummaryLlmConfig::from_values(
            Some("openrouter"),
            None,
            None,
            Some("or-key"),
            Some(&server.uri()),
        );
        let out = complete_with_fallback(
            JobCall {
                job: "test",
                system: "sys",
                user: battle_user_msg(),
                temperature: 0.3,
                max_tokens: 128,
                timeout: Duration::from_secs(5),
                json_object: false,
                claim_id: None,
                battle_id: None,
                artifact_url: None,
            },
            &gemini,
            &config,
            || async { Ok("GEMINI_FALLBACK".to_string()) },
            |t| validate_battle_summary(t, battle_user_msg()),
        )
        .await
        .unwrap();
        assert!(out.contains("### The Leaderboard"));
        assert_ne!(out, "GEMINI_FALLBACK");
    }
}
