//! OpenRouter chat client for the anonymized relevance gate, listwise
//! top-5 selection, and leaderboard notes.
//!
//! Primary model: `moonshotai/kimi-k3.2-flash`. Notes fall back to
//! `~google/gemini-pro-latest` when Kimi is unavailable. The key is
//! never logged. Missing `OPENROUTER_API_KEY` returns an error so the
//! caller can use the deterministic fallback.

use serde_json::{Value, json};

const OPENROUTER_CHAT: &str = "https://openrouter.ai/api/v1/chat/completions";
pub const KIMI_MODEL: &str = "moonshotai/kimi-k3.2-flash";
pub const GEMINI_NOTES_MODEL: &str = "~google/gemini-pro-latest";

pub fn openrouter_key() -> Option<String> {
    std::env::var("OPENROUTER_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// One JSON chat completion. `temperature` is fixed at 0 and reasoning
/// effort at `low`, matching the v4 selection and notes prompts.
pub async fn chat_json(
    http: &reqwest::Client,
    model: &str,
    system: &str,
    user: &str,
    max_tokens: u32,
) -> Result<Value, String> {
    let key = openrouter_key().ok_or_else(|| "OPENROUTER_API_KEY unset".to_string())?;
    let body = json!({
        "model": model,
        "temperature": 0.0,
        "max_tokens": max_tokens,
        "reasoning": {"effort": "low"},
        "response_format": {"type": "json_object"},
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user}
        ]
    });
    let response = http
        .post(OPENROUTER_CHAT)
        .bearer_auth(key)
        .json(&body)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let status = response.status();
    let payload: Value = response.json().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        return Err(format!("openrouter {status}"));
    }
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| "openrouter response missing content".to_string())?;
    parse_json_object(content)
}

fn parse_json_object(content: &str) -> Result<Value, String> {
    let trimmed = content.trim();
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Ok(value);
    }
    let start = trimmed
        .find('{')
        .ok_or_else(|| "no json object".to_string())?;
    let end = trimmed
        .rfind('}')
        .ok_or_else(|| "no json object".to_string())?;
    serde_json::from_str(&trimmed[start..=end]).map_err(|e| e.to_string())
}
