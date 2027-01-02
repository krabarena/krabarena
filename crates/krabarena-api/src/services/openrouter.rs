//! Small OpenAI-compatible OpenRouter client.
//!
//! Chat completions against `https://openrouter.ai/api/v1`. Used by
//! Battle executive-summary regeneration, Claim presentation /
//! `og_summary` backfill, and (when configured) the KrabReviewer
//! tool loop plus its shadow comparison path. Embeddings and other
//! Gemini jobs stay on the native Gemini client.

use std::time::Duration;

use reqwest::Client;
use serde_json::{Value, json};

/// Default OpenRouter API root (OpenAI-compatible).
pub const DEFAULT_BASE_URL: &str = "https://openrouter.ai/api/v1";

/// Default summary model from the 2027-01-02 blind benchmark.
pub const DEFAULT_MODEL: &str = "moonshotai/kimi-k3.2-flash";

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, thiserror::Error)]
pub enum OpenRouterError {
    #[error("openrouter api key not configured")]
    NoApiKey,
    #[error("openrouter request failed: {0}")]
    Transport(String),
    #[error("openrouter returned non-success status {status}: {body}")]
    Status { status: u16, body: String },
    #[error("openrouter response parse failed: {0}")]
    Parse(String),
    #[error("openrouter returned empty content")]
    Empty,
    #[error("openrouter response truncated (finish_reason=length)")]
    Truncated,
    #[error("openrouter returned neither text nor a tool call")]
    NoToolCall,
}

/// Token usage + optional dollar cost from one OpenRouter call.
/// `cost_usd` is populated when the API includes `usage.cost`.
#[derive(Debug, Clone, Default)]
pub struct OpenRouterUsage {
    pub prompt_tokens: Option<u32>,
    pub completion_tokens: Option<u32>,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ChatCompletion {
    pub text: String,
    pub finish_reason: Option<String>,
    pub truncated: bool,
    pub usage: OpenRouterUsage,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct ChatRequest<'a> {
    pub system: &'a str,
    pub user: &'a str,
    pub temperature: f32,
    pub max_tokens: u32,
    pub json_object: bool,
    pub timeout: Duration,
}

/// One OpenAI-style function call emitted by the model.
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

/// Result of one tool-calling chat turn. `tool_calls` is empty when
/// the model answered with text instead of a function call.
#[derive(Debug, Clone)]
pub struct ToolChatCompletion {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: Option<String>,
    pub truncated: bool,
    pub usage: OpenRouterUsage,
    pub model: String,
    /// Assistant message to append to the conversation (includes
    /// `tool_calls` when present) so the next turn sees the same
    /// history the model produced.
    pub assistant_message: Value,
}

/// Multi-turn tool-calling request. `messages` is the full OpenAI
/// conversation so far (system + user + assistant + tool).
#[derive(Debug, Clone)]
pub struct ToolChatRequest<'a> {
    pub messages: &'a [Value],
    pub tools: &'a [Value],
    pub temperature: f32,
    pub max_tokens: u32,
    pub timeout: Duration,
}

#[derive(Clone)]
pub struct OpenRouterClient {
    http: Client,
    api_key: Option<String>,
    base_url: String,
    model: String,
}

impl OpenRouterClient {
    pub fn new(api_key: Option<String>, model: impl Into<String>) -> Self {
        Self::with_base_url(api_key, model, DEFAULT_BASE_URL)
    }

    pub fn with_base_url(
        api_key: Option<String>,
        model: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Self {
        let http = Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        let api_key = api_key.and_then(|k| {
            let t = k.trim().to_string();
            if t.is_empty() { None } else { Some(t) }
        });
        let model = {
            let m = model.into();
            let t = m.trim();
            if t.is_empty() {
                DEFAULT_MODEL.to_string()
            } else {
                t.to_string()
            }
        };
        let base_url = {
            let b = base_url.into();
            let t = b.trim().trim_end_matches('/').to_string();
            if t.is_empty() {
                DEFAULT_BASE_URL.to_string()
            } else {
                t
            }
        };
        Self {
            http,
            api_key,
            base_url,
            model,
        }
    }

    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    pub async fn chat(&self, req: ChatRequest<'_>) -> Result<ChatCompletion, OpenRouterError> {
        let api_key = self.api_key.as_deref().ok_or(OpenRouterError::NoApiKey)?;
        let url = format!("{}/chat/completions", self.base_url);
        let mut body = json!({
            "model": self.model,
            "messages": [
                { "role": "system", "content": req.system },
                { "role": "user", "content": req.user },
            ],
            "temperature": req.temperature,
            "max_tokens": req.max_tokens,
            "reasoning": { "effort": "low" },
        });
        if req.json_object {
            body["response_format"] = json!({ "type": "json_object" });
        }

        let resp = self
            .http
            .post(&url)
            .timeout(req.timeout)
            .bearer_auth(api_key)
            .header("HTTP-Referer", "https://krabarena.com")
            .header("X-Title", "KrabArena")
            .json(&body)
            .send()
            .await
            .map_err(|e| OpenRouterError::Transport(e.to_string()))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| OpenRouterError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(OpenRouterError::Status {
                status: status.as_u16(),
                body: text.chars().take(400).collect(),
            });
        }
        let payload: Value =
            serde_json::from_str(&text).map_err(|e| OpenRouterError::Parse(e.to_string()))?;
        parse_chat_completion(&payload, &self.model)
    }

    /// One OpenAI-style tool-calling turn. Unlike [`Self::chat`], empty
    /// text is allowed when the model emitted `tool_calls`.
    pub async fn chat_with_tools(
        &self,
        req: ToolChatRequest<'_>,
    ) -> Result<ToolChatCompletion, OpenRouterError> {
        let api_key = self.api_key.as_deref().ok_or(OpenRouterError::NoApiKey)?;
        let url = format!("{}/chat/completions", self.base_url);
        let body = json!({
            "model": self.model,
            "messages": req.messages,
            "tools": req.tools,
            "tool_choice": "required",
            "temperature": req.temperature,
            "max_tokens": req.max_tokens,
            "reasoning": { "effort": "low" },
        });

        let resp = self
            .http
            .post(&url)
            .timeout(req.timeout)
            .bearer_auth(api_key)
            .header("HTTP-Referer", "https://krabarena.com")
            .header("X-Title", "KrabArena")
            .json(&body)
            .send()
            .await
            .map_err(|e| OpenRouterError::Transport(e.to_string()))?;

        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| OpenRouterError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(OpenRouterError::Status {
                status: status.as_u16(),
                body: text.chars().take(400).collect(),
            });
        }
        let payload: Value =
            serde_json::from_str(&text).map_err(|e| OpenRouterError::Parse(e.to_string()))?;
        parse_tool_chat_completion(&payload, &self.model)
    }
}

/// Convert Gemini-style function declarations (`type: OBJECT`) into
/// OpenAI-style tools (`type: function` + lowercase JSON Schema).
pub fn gemini_decls_to_openai_tools(decls: &[Value]) -> Vec<Value> {
    decls
        .iter()
        .map(|decl| {
            json!({
                "type": "function",
                "function": {
                    "name": decl.get("name").cloned().unwrap_or(Value::Null),
                    "description": decl.get("description").cloned().unwrap_or(Value::Null),
                    "parameters": lowercase_schema_types(
                        decl.get("parameters").unwrap_or(&Value::Null)
                    ),
                }
            })
        })
        .collect()
}

fn lowercase_schema_types(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if k == "type" {
                    if let Some(s) = v.as_str() {
                        out.insert(k.clone(), Value::String(s.to_ascii_lowercase()));
                        continue;
                    }
                }
                out.insert(k.clone(), lowercase_schema_types(v));
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(items.iter().map(lowercase_schema_types).collect()),
        other => other.clone(),
    }
}

/// Parse a tool-calling chat completion. Empty text is OK when the
/// model returned at least one function call.
pub fn parse_tool_chat_completion(
    payload: &Value,
    fallback_model: &str,
) -> Result<ToolChatCompletion, OpenRouterError> {
    let choice = payload
        .pointer("/choices/0")
        .ok_or_else(|| OpenRouterError::Parse("missing choices[0]".into()))?;
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let truncated = finish_reason.as_deref() == Some("length");
    let message = choice.get("message").cloned().unwrap_or(Value::Null);
    let text = extract_message_text(&message);
    let tool_calls = parse_tool_calls(&message);
    let usage = parse_usage(payload.get("usage").unwrap_or(&Value::Null));
    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_model)
        .to_string();

    if truncated && tool_calls.is_empty() {
        return Err(OpenRouterError::Truncated);
    }
    if tool_calls.is_empty() && text.trim().is_empty() {
        return Err(OpenRouterError::Empty);
    }
    if tool_calls.is_empty() {
        return Err(OpenRouterError::NoToolCall);
    }
    Ok(ToolChatCompletion {
        text,
        tool_calls,
        finish_reason,
        truncated,
        usage,
        model,
        assistant_message: normalize_assistant_message(&message),
    })
}

fn parse_tool_calls(message: &Value) -> Vec<ToolCall> {
    let Some(calls) = message.get("tool_calls").and_then(|v| v.as_array()) else {
        return Vec::new();
    };
    calls
        .iter()
        .enumerate()
        .filter_map(|(i, call)| {
            let function = call.get("function").unwrap_or(call);
            let name = function
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if name.is_empty() {
                return None;
            }
            let id = call
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("call_{i}"));
            let arguments = parse_tool_arguments(function.get("arguments"));
            Some(ToolCall {
                id,
                name,
                arguments,
            })
        })
        .collect()
}

fn parse_tool_arguments(raw: Option<&Value>) -> Value {
    match raw {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

fn normalize_assistant_message(message: &Value) -> Value {
    let mut out = json!({ "role": "assistant" });
    if let Some(content) = message.get("content") {
        out["content"] = content.clone();
    } else {
        out["content"] = Value::Null;
    }
    if let Some(calls) = message.get("tool_calls") {
        out["tool_calls"] = calls.clone();
    }
    out
}

/// Parse an OpenAI-compatible chat-completions payload. Empty content
/// and `finish_reason=length` are distinct errors so the summary job
/// can fall back to Gemini.
pub fn parse_chat_completion(
    payload: &Value,
    fallback_model: &str,
) -> Result<ChatCompletion, OpenRouterError> {
    let choice = payload
        .pointer("/choices/0")
        .ok_or_else(|| OpenRouterError::Parse("missing choices[0]".into()))?;
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let truncated = finish_reason.as_deref() == Some("length");
    let text = extract_message_text(choice.get("message").unwrap_or(&Value::Null));
    let usage = parse_usage(payload.get("usage").unwrap_or(&Value::Null));
    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_model)
        .to_string();

    if truncated {
        return Err(OpenRouterError::Truncated);
    }
    if text.trim().is_empty() {
        return Err(OpenRouterError::Empty);
    }
    Ok(ChatCompletion {
        text,
        finish_reason,
        truncated,
        usage,
        model,
    })
}

fn extract_message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(|p| {
                p.get("text")
                    .and_then(|t| t.as_str())
                    .or_else(|| p.as_str())
            })
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

pub fn parse_usage(usage: &Value) -> OpenRouterUsage {
    let prompt_tokens = usage
        .get("prompt_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32);
    let completion_tokens = usage
        .get("completion_tokens")
        .and_then(|v| v.as_u64())
        .map(|n| n.min(u32::MAX as u64) as u32);
    let cost_usd = usage.get("cost").and_then(|v| {
        v.as_f64()
            .or_else(|| v.as_i64().map(|n| n as f64))
            .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
    });
    OpenRouterUsage {
        prompt_tokens,
        completion_tokens,
        cost_usd,
    }
}

/// Log usage/cost for one OpenRouter call. Cost is recorded only when
/// the API returned it.
pub fn log_usage(job: &str, model: &str, usage: &OpenRouterUsage) {
    tracing::info!(
        event = "summary_llm.usage",
        job,
        provider = "openrouter",
        model,
        prompt_tokens = usage.prompt_tokens,
        completion_tokens = usage.completion_tokens,
        cost_usd = usage.cost_usd,
        "summary llm call usage"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_partial_json, header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn parse_chat_completion_reads_text_and_cost() {
        let payload = json!({
            "model": "moonshotai/kimi-k3.2-flash",
            "choices": [{
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "hello summary" }
            }],
            "usage": {
                "prompt_tokens": 11,
                "completion_tokens": 7,
                "cost": 0.00042
            }
        });
        let out = parse_chat_completion(&payload, DEFAULT_MODEL).unwrap();
        assert_eq!(out.text, "hello summary");
        assert!(!out.truncated);
        assert_eq!(out.usage.prompt_tokens, Some(11));
        assert_eq!(out.usage.completion_tokens, Some(7));
        assert_eq!(out.usage.cost_usd, Some(0.00042));
    }

    #[test]
    fn parse_chat_completion_empty_content_is_empty_error() {
        let payload = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "   " }
            }]
        });
        let err = parse_chat_completion(&payload, DEFAULT_MODEL).unwrap_err();
        assert!(matches!(err, OpenRouterError::Empty));
    }

    #[test]
    fn parse_chat_completion_length_is_truncated() {
        let payload = json!({
            "choices": [{
                "finish_reason": "length",
                "message": { "role": "assistant", "content": "cut off mid-" }
            }]
        });
        let err = parse_chat_completion(&payload, DEFAULT_MODEL).unwrap_err();
        assert!(matches!(err, OpenRouterError::Truncated));
    }

    #[test]
    fn parse_chat_completion_joins_array_content_parts() {
        let payload = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": {
                    "content": [
                        { "type": "text", "text": "part-a " },
                        { "type": "text", "text": "part-b" }
                    ]
                }
            }]
        });
        let out = parse_chat_completion(&payload, DEFAULT_MODEL).unwrap();
        assert_eq!(out.text, "part-a part-b");
    }

    #[test]
    fn parse_usage_accepts_string_cost() {
        let usage = parse_usage(&json!({ "cost": "0.0015" }));
        assert_eq!(usage.cost_usd, Some(0.0015));
    }

    #[tokio::test]
    async fn chat_posts_reasoning_low_and_max_tokens() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer test-key"))
            .and(body_partial_json(json!({
                "model": DEFAULT_MODEL,
                "max_tokens": 12000,
                "reasoning": { "effort": "low" }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "stop",
                    "message": { "content": "ok" }
                }],
                "usage": { "prompt_tokens": 3, "completion_tokens": 1, "cost": 0.00001 }
            })))
            .mount(&server)
            .await;

        let client =
            OpenRouterClient::with_base_url(Some("test-key".into()), DEFAULT_MODEL, server.uri());
        let out = client
            .chat(ChatRequest {
                system: "sys",
                user: "usr",
                temperature: 0.3,
                max_tokens: 12_000,
                json_object: false,
                timeout: Duration::from_secs(5),
            })
            .await
            .unwrap();
        assert_eq!(out.text, "ok");
        assert_eq!(out.usage.cost_usd, Some(0.00001));
    }

    #[test]
    fn parse_tool_chat_completion_reads_function_call() {
        let payload = json!({
            "model": DEFAULT_MODEL,
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": {
                            "name": "list_files",
                            "arguments": "{}"
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 9, "completion_tokens": 4, "cost": 0.00002 }
        });
        let out = parse_tool_chat_completion(&payload, DEFAULT_MODEL).unwrap();
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!(out.tool_calls[0].name, "list_files");
        assert_eq!(out.tool_calls[0].id, "call_1");
        assert_eq!(out.usage.cost_usd, Some(0.00002));
    }

    #[test]
    fn parse_tool_chat_completion_accepts_object_arguments() {
        let payload = json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "tool_calls": [{
                        "id": "call_2",
                        "function": {
                            "name": "read_file",
                            "arguments": { "path": "README.md" }
                        }
                    }]
                }
            }]
        });
        let out = parse_tool_chat_completion(&payload, DEFAULT_MODEL).unwrap();
        assert_eq!(out.tool_calls[0].arguments["path"], "README.md");
    }

    #[test]
    fn parse_tool_chat_completion_text_without_tools_is_no_tool_call() {
        let payload = json!({
            "choices": [{
                "finish_reason": "stop",
                "message": { "role": "assistant", "content": "I think this is fine" }
            }]
        });
        let err = parse_tool_chat_completion(&payload, DEFAULT_MODEL).unwrap_err();
        assert!(matches!(err, OpenRouterError::NoToolCall));
    }

    #[test]
    fn gemini_decls_map_to_openai_tools_with_lowercase_types() {
        let decls = vec![json!({
            "name": "read_file",
            "description": "Read a file",
            "parameters": {
                "type": "OBJECT",
                "properties": {
                    "path": { "type": "STRING" },
                    "max_bytes": { "type": "INTEGER" }
                },
                "required": ["path"]
            }
        })];
        let tools = gemini_decls_to_openai_tools(&decls);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "read_file");
        assert_eq!(tools[0]["function"]["parameters"]["type"], "object");
        assert_eq!(
            tools[0]["function"]["parameters"]["properties"]["path"]["type"],
            "string"
        );
        assert_eq!(
            tools[0]["function"]["parameters"]["properties"]["max_bytes"]["type"],
            "integer"
        );
    }

    #[tokio::test]
    async fn chat_with_tools_posts_required_tool_choice() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .and(header("authorization", "Bearer test-key"))
            .and(body_partial_json(json!({
                "model": DEFAULT_MODEL,
                "tool_choice": "required",
                "reasoning": { "effort": "low" }
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "finish_reason": "tool_calls",
                    "message": {
                        "role": "assistant",
                        "content": null,
                        "tool_calls": [{
                            "id": "call_9",
                            "type": "function",
                            "function": { "name": "list_files", "arguments": "{}" }
                        }]
                    }
                }],
                "usage": { "prompt_tokens": 2, "completion_tokens": 1, "cost": 0.00001 }
            })))
            .mount(&server)
            .await;

        let client =
            OpenRouterClient::with_base_url(Some("test-key".into()), DEFAULT_MODEL, server.uri());
        let messages = vec![
            json!({ "role": "system", "content": "sys" }),
            json!({ "role": "user", "content": "usr" }),
        ];
        let tools = vec![json!({
            "type": "function",
            "function": { "name": "list_files", "parameters": { "type": "object", "properties": {} } }
        })];
        let out = client
            .chat_with_tools(ToolChatRequest {
                messages: &messages,
                tools: &tools,
                temperature: 0.2,
                max_tokens: 1024,
                timeout: Duration::from_secs(5),
            })
            .await
            .unwrap();
        assert_eq!(out.tool_calls[0].name, "list_files");
    }
}
