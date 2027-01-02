//! JEV provider client: TypeSafe System One and OpenRouter Decisions.
//!
//! `JEV_PROVIDER=auto|typesafe|openrouter` (default `auto`):
//! - `typesafe` — `POST https://api.typesafe.ai/v1/systemone`, key `JEV_API_KEY`,
//!   default model `jev-1.16.0`
//! - `openrouter` — `POST https://openrouter.ai/api/v1/decisions`, key
//!   `OPENROUTER_API_KEY`, default model `typesafe/jev-1.14`
//! - `auto` — TypeSafe if `JEV_API_KEY` is set, else OpenRouter if
//!   `OPENROUTER_API_KEY` is set, else deterministic fallback
//!
//! On error the other configured provider is tried. Keys are never logged.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const TYPESAFE_MODEL: &str = "jev-1.16.0";
const OPENROUTER_MODEL: &str = "typesafe/jev-1.14";
const TYPESAFE_URL: &str = "https://api.typesafe.ai/v1/systemone";
const OPENROUTER_URL: &str = "https://openrouter.ai/api/v1/decisions";
const DEFAULT_DAILY_LIMIT: i64 = 500;
const USD_PER_INPUT_TOKEN: f64 = 0.042 / 1_000_000.0;
const MAX_ATTEMPTS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JevProvider {
    TypeSafe,
    OpenRouter,
}

impl JevProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TypeSafe => "typesafe",
            Self::OpenRouter => "openrouter",
        }
    }
}

#[derive(Debug, Clone)]
pub struct JevConfig {
    pub provider_pref: String,
    pub typesafe_key: Option<String>,
    pub openrouter_key: Option<String>,
    pub model_override: Option<String>,
    pub daily_limit: i64,
}

impl JevConfig {
    pub fn from_env() -> Self {
        let typesafe_key = env_nonempty("JEV_API_KEY");
        let openrouter_key = env_nonempty("OPENROUTER_API_KEY");
        let provider_pref = env_nonempty("JEV_PROVIDER").unwrap_or_else(|| "auto".into());
        let daily_limit = std::env::var("JEV_DAILY_CALL_LIMIT")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_DAILY_LIMIT);
        Self {
            provider_pref,
            typesafe_key,
            openrouter_key,
            model_override: env_nonempty("JEV_MODEL"),
            daily_limit,
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.provider_order().is_empty()
    }

    pub fn provider_order(&self) -> Vec<JevProvider> {
        let pref = self.provider_pref.to_ascii_lowercase();
        let mut order = Vec::new();
        match pref.as_str() {
            "typesafe" => {
                if self.typesafe_key.is_some() {
                    order.push(JevProvider::TypeSafe);
                }
                if self.openrouter_key.is_some() {
                    order.push(JevProvider::OpenRouter);
                }
            }
            "openrouter" => {
                if self.openrouter_key.is_some() {
                    order.push(JevProvider::OpenRouter);
                }
                if self.typesafe_key.is_some() {
                    order.push(JevProvider::TypeSafe);
                }
            }
            _ => {
                if self.typesafe_key.is_some() {
                    order.push(JevProvider::TypeSafe);
                }
                if self.openrouter_key.is_some() {
                    order.push(JevProvider::OpenRouter);
                }
            }
        }
        order
    }

    pub fn model_for(&self, provider: JevProvider) -> String {
        if let Some(model) = &self.model_override {
            return model.clone();
        }
        match provider {
            JevProvider::TypeSafe => TYPESAFE_MODEL.into(),
            JevProvider::OpenRouter => OPENROUTER_MODEL.into(),
        }
    }

    fn key_for(&self, provider: JevProvider) -> Option<&str> {
        match provider {
            JevProvider::TypeSafe => self.typesafe_key.as_deref(),
            JevProvider::OpenRouter => self.openrouter_key.as_deref(),
        }
    }
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Serialize)]
pub struct ScoreQuestion {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub instructions: String,
    pub criteria: Vec<String>,
}

impl ScoreQuestion {
    pub fn suitability(instructions: impl Into<String>) -> Self {
        Self {
            kind: "score",
            instructions: instructions.into(),
            criteria: vec![
                "Unsuitable: off-topic, unreproducible, or too thin to rank providers.".into(),
                "Weak: partial evidence, small sample, or poorly verified.".into(),
                "Usable: relevant measurement with a structured leaderboard.".into(),
                "Strong: relevant, adequately sampled, and independently checked.".into(),
                "Decisive: the best available evidence for this Battle question.".into(),
            ],
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct JevUsage {
    #[serde(default)]
    pub input_tokens: i64,
    #[serde(default)]
    pub output_tokens: i64,
    #[serde(default)]
    pub cost: f64,
}

impl JevUsage {
    pub fn estimated_cost_usd(&self) -> f64 {
        if self.cost > 0.0 {
            self.cost
        } else {
            self.input_tokens as f64 * USD_PER_INPUT_TOKEN
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct JevResponse {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub answers: serde_json::Map<String, Value>,
    #[serde(default)]
    pub usage: Option<JevUsage>,
}

#[derive(Debug, Clone)]
pub struct ScoreAnswer {
    pub score: f64,
    pub confidence: f64,
}

#[derive(Debug, Clone)]
pub struct NormalizedClaimScore {
    pub claim_id: String,
    pub score: f64,
    pub probability: f64,
    pub rationale: String,
}

#[derive(Debug, Clone)]
pub struct DecideOutcome {
    pub provider: JevProvider,
    pub model: String,
    pub answers: serde_json::Map<String, Value>,
    pub input_tokens: i64,
    pub cost_usd: f64,
}

pub fn parse_score_answer(value: &Value) -> Option<ScoreAnswer> {
    let score = value.get("score").and_then(Value::as_f64)?;
    let confidence = value
        .get("confidence")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    Some(ScoreAnswer { score, confidence })
}

pub fn normalize_suitability(score: f64) -> f64 {
    (score / 4.0).clamp(0.0, 1.0)
}

pub fn normalize_claim_scores(
    answers: &serde_json::Map<String, Value>,
) -> Vec<NormalizedClaimScore> {
    let mut out = Vec::new();
    for (key, value) in answers {
        let Some(claim_id) = key.strip_prefix("claim_") else {
            continue;
        };
        let Some(parsed) = parse_score_answer(value) else {
            continue;
        };
        let score = normalize_suitability(parsed.score);
        out.push(NormalizedClaimScore {
            claim_id: claim_id.to_string(),
            score,
            probability: parsed.confidence,
            rationale: format!(
                "suitability {:.2} (confidence {:.2})",
                score, parsed.confidence
            ),
        });
    }
    out
}

pub async fn decide(
    http: &reqwest::Client,
    config: &JevConfig,
    state: &Value,
    questions: &Value,
) -> Result<DecideOutcome, String> {
    let order = config.provider_order();
    if order.is_empty() {
        return Err("no JEV provider key is configured".into());
    }
    let mut last_err = String::new();
    for provider in order {
        match decide_one(http, config, provider, state, questions).await {
            Ok(outcome) => return Ok(outcome),
            Err(err) => {
                tracing::warn!(
                    provider = provider.as_str(),
                    error = %err,
                    "jev.provider_failed"
                );
                last_err = err;
            }
        }
    }
    Err(last_err)
}

async fn decide_one(
    http: &reqwest::Client,
    config: &JevConfig,
    provider: JevProvider,
    state: &Value,
    questions: &Value,
) -> Result<DecideOutcome, String> {
    let Some(api_key) = config.key_for(provider) else {
        return Err(format!("{} key is unset", provider.as_str()));
    };
    let model = config.model_for(provider);
    let url = match provider {
        JevProvider::TypeSafe => TYPESAFE_URL,
        JevProvider::OpenRouter => OPENROUTER_URL,
    };
    let body = json!({
        "model": model,
        "state": state,
        "questions": questions,
    });
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        let mut req = http
            .post(url)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Content-Type", "application/json")
            .json(&body);
        if provider == JevProvider::OpenRouter {
            req = req
                .header("HTTP-Referer", "https://krabarena.com")
                .header("X-Title", "KrabArena");
        }
        let response = req
            .send()
            .await
            .map_err(|e| format!("JEV request failed: {e}"))?;
        let status = response.status();
        if status.as_u16() == 429 && attempt < MAX_ATTEMPTS {
            let wait = retry_after_secs(response.headers()).unwrap_or(2 * attempt as u64);
            tracing::warn!(
                provider = provider.as_str(),
                attempt,
                wait_secs = wait,
                "jev.rate_limited"
            );
            tokio::time::sleep(Duration::from_secs(wait.min(30))).await;
            continue;
        }
        let text = response
            .text()
            .await
            .map_err(|e| format!("JEV response body failed: {e}"))?;
        if !status.is_success() {
            return Err(format!("JEV HTTP {status}"));
        }
        let parsed: JevResponse =
            serde_json::from_str(&text).map_err(|e| format!("JEV JSON parse failed: {e}"))?;
        let usage = parsed.usage.unwrap_or(JevUsage {
            input_tokens: 0,
            output_tokens: 0,
            cost: 0.0,
        });
        let resolved_model = if parsed.model.is_empty() {
            model
        } else {
            parsed.model
        };
        return Ok(DecideOutcome {
            provider,
            model: resolved_model,
            answers: parsed.answers,
            input_tokens: usage.input_tokens,
            cost_usd: usage.estimated_cost_usd(),
        });
    }
}

fn retry_after_secs(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_score_answer_reads_continuous_score_and_confidence() {
        let v = json!({
            "type": "score",
            "score": 3.2,
            "confidence": 0.81,
            "probabilities": {"3": 0.8, "4": 0.2}
        });
        let parsed = parse_score_answer(&v).unwrap();
        assert!((parsed.score - 3.2).abs() < 1e-9);
        assert!((normalize_suitability(3.2) - 0.8).abs() < 1e-9);
    }

    #[test]
    fn auto_prefers_typesafe_then_openrouter() {
        let cfg = JevConfig {
            provider_pref: "auto".into(),
            typesafe_key: Some("ts".into()),
            openrouter_key: Some("or".into()),
            model_override: None,
            daily_limit: 500,
        };
        assert_eq!(
            cfg.provider_order(),
            vec![JevProvider::TypeSafe, JevProvider::OpenRouter]
        );
        assert_eq!(cfg.model_for(JevProvider::TypeSafe), "jev-1.16.0");
        assert_eq!(cfg.model_for(JevProvider::OpenRouter), "typesafe/jev-1.14");
    }

    #[test]
    fn auto_without_keys_is_unconfigured() {
        let cfg = JevConfig {
            provider_pref: "auto".into(),
            typesafe_key: None,
            openrouter_key: None,
            model_override: None,
            daily_limit: 500,
        };
        assert!(!cfg.is_configured());
    }

    #[test]
    fn normalize_claim_scores_strips_prefix() {
        let mut answers = serde_json::Map::new();
        answers.insert(
            "claim_abc".into(),
            json!({"type":"score","score":4.0,"confidence":0.9}),
        );
        let rows = normalize_claim_scores(&answers);
        assert_eq!(rows[0].claim_id, "abc");
        assert!((rows[0].score - 1.0).abs() < 1e-9);
    }
}
