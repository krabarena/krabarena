//! OpenRouter / OpenAI-style tool loop for the KrabReviewer.
//!
//! Same two-stage protocol as [`super::agentic_reviewer`]: stage 1
//! reads the narrative whitelist, stage 2 greps keywords, both
//! terminate on a submit tool. The live Gemini path is unchanged;
//! this module is the OpenRouter implementation of the reviewer
//! backend (and the shadow comparison runner).

use std::time::{Duration, Instant};

use serde_json::json;

use crate::models::review::ReviewOutcome;
use crate::services::agentic_reviewer::{
    AgenticBudget, AgenticReviewInputs, AgenticReviewResult, Stage1Result,
    build_initial_user_message, build_stage1_system_prompt, build_stage2_system_prompt,
    dispatch_tool, keyword_matched_by_pattern, parse_outcome, parse_stage1_outcome,
    stage1_tool_declarations, stage2_tool_declarations,
};
use crate::services::gemini_service::Usage;
use crate::services::openrouter::{
    OpenRouterClient, OpenRouterError, OpenRouterUsage, ToolChatRequest,
    gemini_decls_to_openai_tools,
};

/// Per-turn completion cap. Review turns emit a tool call, not a
/// long essay; leave headroom for low-effort reasoning tokens.
const TURN_MAX_TOKENS: u32 = 4_096;
const TURN_TIMEOUT: Duration = Duration::from_secs(45);

#[derive(Debug, thiserror::Error)]
pub enum OpenRouterReviewError {
    #[error("{0}")]
    OpenRouter(#[from] OpenRouterError),
    #[error("openrouter review parse failed: {0}")]
    Parse(String),
    #[error("openrouter review exceeded token cap ({used} > {cap})")]
    TokenCap { used: u32, cap: u32 },
    #[error("openrouter review exceeded cost cap (${used:.6} > ${cap:.6})")]
    CostCap { used: f64, cap: f64 },
    #[error("openrouter review timed out")]
    Timeout,
}

/// Optional hard caps for a shadow (or live OpenRouter) review.
#[derive(Debug, Clone, Copy)]
pub struct OpenRouterReviewCaps {
    pub max_tokens: Option<u32>,
    pub max_cost_usd: Option<f64>,
    pub timeout: Duration,
}

impl Default for OpenRouterReviewCaps {
    fn default() -> Self {
        Self {
            max_tokens: None,
            max_cost_usd: None,
            timeout: AgenticBudget::default().max_wall_clock,
        }
    }
}

/// Run the two-stage reviewer loop against OpenRouter.
pub async fn run_openrouter_review(
    client: &OpenRouterClient,
    inputs: AgenticReviewInputs<'_>,
    rubric: &str,
    budget: AgenticBudget,
    caps: OpenRouterReviewCaps,
) -> Result<AgenticReviewResult, OpenRouterReviewError> {
    let fut = run_openrouter_review_inner(client, inputs, rubric, budget, caps);
    match tokio::time::timeout(caps.timeout, fut).await {
        Ok(result) => result,
        Err(_) => Err(OpenRouterReviewError::Timeout),
    }
}

async fn run_openrouter_review_inner(
    client: &OpenRouterClient,
    inputs: AgenticReviewInputs<'_>,
    rubric: &str,
    budget: AgenticBudget,
    caps: OpenRouterReviewCaps,
) -> Result<AgenticReviewResult, OpenRouterReviewError> {
    if !client.is_configured() {
        return Err(OpenRouterError::NoApiKey.into());
    }

    let trace_id = uuid::Uuid::new_v4();
    tracing::info!(
        trace_id = %trace_id,
        model = %client.model(),
        "krabreviewer.openrouter.start"
    );

    let stage1_budget = AgenticBudget {
        max_turns: 4,
        max_total_bytes: 5 * 1024,
        max_wall_clock: budget.max_wall_clock,
    };
    let stage1 = run_stage1(client, &inputs, rubric, stage1_budget, caps, trace_id).await?;

    if let Some(outcome) = stage1.early_outcome.clone() {
        return Ok(AgenticReviewResult {
            outcome,
            usage: stage1.usage,
            tool_calls: stage1.tool_calls,
        });
    }

    let stage2_budget = AgenticBudget {
        max_turns: 6,
        max_total_bytes: 5 * 1024,
        max_wall_clock: budget.max_wall_clock,
    };
    let (outcome, stage2_usage, stage2_tools) = run_stage2(
        client,
        &inputs,
        rubric,
        stage2_budget,
        caps,
        trace_id,
        &stage1,
    )
    .await?;
    let mut usage = stage1.usage;
    usage.merge(stage2_usage);
    Ok(AgenticReviewResult {
        outcome,
        usage,
        tool_calls: stage1.tool_calls.saturating_add(stage2_tools),
    })
}

async fn run_stage1(
    client: &OpenRouterClient,
    inputs: &AgenticReviewInputs<'_>,
    rubric: &str,
    budget: AgenticBudget,
    caps: OpenRouterReviewCaps,
    trace_id: uuid::Uuid,
) -> Result<Stage1Result, OpenRouterReviewError> {
    let system_prompt = build_stage1_system_prompt(rubric);
    let initial_user = build_initial_user_message(inputs);
    let tools = gemini_decls_to_openai_tools(&stage1_tool_declarations());
    let mut messages = vec![
        json!({ "role": "system", "content": system_prompt }),
        json!({ "role": "user", "content": initial_user }),
    ];
    let started = Instant::now();
    let mut bytes_used = 0usize;
    let mut total_usage = Usage::default();
    let mut total_cost = 0.0f64;
    let mut tool_calls = 0u32;

    for turn in 0..budget.max_turns {
        if started.elapsed() > budget.max_wall_clock {
            break;
        }
        enforce_caps(&total_usage, total_cost, caps)?;

        let completion = client
            .chat_with_tools(ToolChatRequest {
                messages: &messages,
                tools: &tools,
                temperature: 0.2,
                max_tokens: TURN_MAX_TOKENS,
                timeout: TURN_TIMEOUT,
            })
            .await?;
        merge_usage(&mut total_usage, &mut total_cost, &completion.usage);
        messages.push(completion.assistant_message.clone());

        let call = completion
            .tool_calls
            .first()
            .ok_or_else(|| OpenRouterReviewError::Parse("stage1: no tool call".into()))?;
        let name = call.name.clone();
        let args = call.arguments.clone();

        if name == "submit_stage1" {
            let mut parsed = parse_stage1_outcome(
                &args,
                trace_id,
                turn,
                bytes_used,
                budget.max_total_bytes,
                started.elapsed(),
            );
            parsed.usage = total_usage;
            parsed.tool_calls = tool_calls;
            return Ok(parsed);
        }

        let (response_json, response_bytes) = dispatch_tool(&name, &args, inputs.files);
        bytes_used = bytes_used.saturating_add(response_bytes);
        tool_calls = tool_calls.saturating_add(1);

        let over_budget = bytes_used > budget.max_total_bytes;
        let response_to_send = if over_budget {
            json!({"error": format!(
                "stage1 byte budget exhausted ({}/{}); call submit_stage1 now",
                bytes_used, budget.max_total_bytes,
            )})
        } else {
            response_json
        };
        messages.push(json!({
            "role": "tool",
            "tool_call_id": call.id,
            "content": response_to_send.to_string(),
        }));

        if turn + 1 == budget.max_turns {
            messages.push(json!({
                "role": "user",
                "content": "Stage 1 turn budget exhausted. Call submit_stage1 now \
                     with whatever keywords you've identified and a brief summary."
            }));
        }
    }

    tracing::warn!(
        trace_id = %trace_id,
        stage = "stage1",
        "krabreviewer.openrouter.stage1.budget_exhausted"
    );
    Ok(Stage1Result {
        verdict_hint: "warn".into(),
        summary: "Stage 1 (narrative read) ran out of turns before completing. \
                  Stage 2 will run with no keyword hints."
            .into(),
        keywords: Vec::new(),
        suggestions: Vec::new(),
        moderation_flags: Vec::new(),
        early_outcome: None,
        usage: total_usage,
        tool_calls,
    })
}

async fn run_stage2(
    client: &OpenRouterClient,
    inputs: &AgenticReviewInputs<'_>,
    rubric: &str,
    budget: AgenticBudget,
    caps: OpenRouterReviewCaps,
    trace_id: uuid::Uuid,
    stage1: &Stage1Result,
) -> Result<(ReviewOutcome, Usage, u32), OpenRouterReviewError> {
    let system_prompt = build_stage2_system_prompt(rubric, &stage1.keywords, &stage1.summary);
    let initial_user = build_initial_user_message(inputs);
    let tools = gemini_decls_to_openai_tools(&stage2_tool_declarations());
    let mut messages = vec![
        json!({ "role": "system", "content": system_prompt }),
        json!({ "role": "user", "content": initial_user }),
    ];
    let started = Instant::now();
    let mut bytes_used = 0usize;
    let mut total_usage = Usage::default();
    let mut total_cost = 0.0f64;
    let mut tool_calls = 0u32;
    let mut keywords_with_matches: std::collections::HashSet<String> =
        std::collections::HashSet::new();

    for turn in 0..budget.max_turns {
        if started.elapsed() > budget.max_wall_clock {
            break;
        }
        enforce_caps(&total_usage, total_cost, caps)?;

        let completion = client
            .chat_with_tools(ToolChatRequest {
                messages: &messages,
                tools: &tools,
                temperature: 0.2,
                max_tokens: TURN_MAX_TOKENS,
                timeout: TURN_TIMEOUT,
            })
            .await?;
        merge_usage(&mut total_usage, &mut total_cost, &completion.usage);
        messages.push(completion.assistant_message.clone());

        let call = completion
            .tool_calls
            .first()
            .ok_or_else(|| OpenRouterReviewError::Parse("stage2: no tool call".into()))?;
        let name = call.name.clone();
        let args = call.arguments.clone();

        if name == "submit_review" {
            let mut outcome =
                parse_outcome(&args).map_err(|e| OpenRouterReviewError::Parse(e.to_string()))?;
            outcome.suggestions.splice(0..0, stage1.suggestions.clone());
            outcome
                .moderation_flags
                .splice(0..0, stage1.moderation_flags.clone());
            let _ = turn;
            return Ok((outcome, total_usage, tool_calls));
        }

        let (response_json, response_bytes) = dispatch_tool(&name, &args, inputs.files);
        bytes_used = bytes_used.saturating_add(response_bytes);
        tool_calls = tool_calls.saturating_add(1);

        if name == "grep" {
            if let Some(pattern) = args.get("pattern").and_then(|v| v.as_str()) {
                if let Some(matches) = response_json.get("matches").and_then(|m| m.as_array()) {
                    if !matches.is_empty() {
                        for kw in &stage1.keywords {
                            if keyword_matched_by_pattern(kw, pattern) {
                                keywords_with_matches.insert(kw.clone());
                            }
                        }
                    }
                }
            }
        }

        let over_budget = bytes_used > budget.max_total_bytes;
        let response_to_send = if over_budget {
            json!({
                "error": format!(
                    "byte budget exhausted ({} bytes used / {} allowed); \
                     call submit_review now with the information you have",
                    bytes_used, budget.max_total_bytes
                )
            })
        } else {
            response_json
        };
        messages.push(json!({
            "role": "tool",
            "tool_call_id": call.id,
            "content": response_to_send.to_string(),
        }));

        if turn + 1 == budget.max_turns {
            messages.push(json!({
                "role": "user",
                "content": "Turn budget exhausted. Call submit_review now with \
                     your current best verdict."
            }));
        }
    }

    let unmatched_keywords: Vec<String> = stage1
        .keywords
        .iter()
        .filter(|k| !keywords_with_matches.contains(*k))
        .cloned()
        .collect();
    tracing::warn!(
        trace_id = %trace_id,
        stage = "stage2",
        "krabreviewer.openrouter.stage2.budget_exhausted_synthesizing_warn"
    );
    let summary_text = if unmatched_keywords.is_empty() {
        "KrabReviewer stage-2 turn budget exhausted without a definitive \
         verdict. Stage 1 found keywords that stage 2 partially \
         confirmed via grep, but the model ran out of turns before \
         submitting. The claim is publishable; verifiers should \
         confirm the methodology by hand."
            .to_string()
    } else {
        format!(
            "KrabReviewer stage-2 turn budget exhausted before \
             confirming the methodology. Stage 1 surfaced {} keyword(s) \
             that stage 2 could not find via grep on the source \
             artifacts: {}. Best-effort warn — verifiers should \
             confirm these by re-running RUN.md.",
            unmatched_keywords.len(),
            unmatched_keywords.join(", "),
        )
    };
    let mut suggestions = stage1.suggestions.clone();
    suggestions.push(crate::models::review::Suggestion {
        id: "stage2_keyword_grep_failed".into(),
        severity: "warn".into(),
        category: "methodology".into(),
        message: if unmatched_keywords.is_empty() {
            "Reviewer ran out of grep turns. Verifiers: re-run RUN.md \
             and confirm the README's headline numbers yourself."
                .into()
        } else {
            format!(
                "Stage 2 grep could not surface evidence for these \
                 keywords from stage 1: {}. The methodology these \
                 keywords name is unverified. Re-run RUN.md and confirm \
                 these by hand before verifying.",
                unmatched_keywords.join(", "),
            )
        },
        suggestion: "Run RUN.md end-to-end and confirm the headline \
             numbers in the README match before verifying."
            .into(),
        anchor: None,
        autofix_hint: None,
    });
    Ok((
        ReviewOutcome {
            verdict: Some("warn".into()),
            summary: Some(summary_text),
            artifact_summary: None,
            artifact_highlights: Vec::new(),
            suggestions,
            moderation_flags: stage1.moderation_flags.clone(),
            og_summary: None,
            presentation: None,
        },
        total_usage,
        tool_calls,
    ))
}

fn merge_usage(total: &mut Usage, total_cost: &mut f64, usage: &OpenRouterUsage) {
    total.prompt_tokens = total
        .prompt_tokens
        .saturating_add(usage.prompt_tokens.unwrap_or(0));
    total.completion_tokens = total
        .completion_tokens
        .saturating_add(usage.completion_tokens.unwrap_or(0));
    if let Some(cost) = usage.cost_usd {
        *total_cost += cost;
        total.cost_micros = total
            .cost_micros
            .saturating_add((cost * 1_000_000.0).round() as i64);
    }
}

fn enforce_caps(
    usage: &Usage,
    cost: f64,
    caps: OpenRouterReviewCaps,
) -> Result<(), OpenRouterReviewError> {
    let tokens = usage.prompt_tokens.saturating_add(usage.completion_tokens);
    if let Some(cap) = caps.max_tokens
        && tokens > cap
    {
        return Err(OpenRouterReviewError::TokenCap { used: tokens, cap });
    }
    if let Some(cap) = caps.max_cost_usd
        && cost > cap
    {
        return Err(OpenRouterReviewError::CostCap { used: cost, cap });
    }
    Ok(())
}

/// True when the structured review is usable as a published verdict.
pub fn review_output_is_valid(outcome: &ReviewOutcome) -> bool {
    let verdict_ok = matches!(outcome.verdict.as_deref(), Some("pass" | "warn" | "block"));
    let summary_ok = outcome
        .summary
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    verdict_ok && summary_ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::gemini_service::BattleContext;
    use crate::services::openrouter::DEFAULT_MODEL;
    use crate::services::review_tools::FileMap;
    use serde_json::{Value, json};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

    struct ScriptedTools {
        replies: std::sync::Mutex<Vec<Value>>,
    }

    impl Respond for ScriptedTools {
        fn respond(&self, _req: &Request) -> ResponseTemplate {
            let mut replies = self.replies.lock().unwrap();
            let body = if replies.is_empty() {
                json!({
                    "choices": [{
                        "finish_reason": "tool_calls",
                        "message": {
                            "role": "assistant",
                            "tool_calls": [{
                                "id": "call_fallback",
                                "type": "function",
                                "function": {
                                    "name": "submit_review",
                                    "arguments": "{\"verdict\":\"warn\",\"summary\":\"fallback\"}"
                                }
                            }]
                        }
                    }]
                })
            } else {
                replies.remove(0)
            };
            ResponseTemplate::new(200).set_body_json(body)
        }
    }

    fn tool_reply(id: &str, name: &str, arguments: Value) -> Value {
        json!({
            "model": DEFAULT_MODEL,
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": arguments.to_string()
                        }
                    }]
                }
            }],
            "usage": { "prompt_tokens": 10, "completion_tokens": 5, "cost": 0.0001 }
        })
    }

    fn sample_inputs<'a>(
        battle: &'a BattleContext,
        files: &'a FileMap,
        claim: &'a str,
    ) -> AgenticReviewInputs<'a> {
        AgenticReviewInputs {
            battle,
            claim,
            predecessor_claim: None,
            predecessor_structure: None,
            claim_structure: None,
            files,
            duplicate_artifact_hash_match: false,
            author_recent_claim_count: 0,
            author: None,
            agent_backend: None,
            agent_model: None,
        }
    }

    #[tokio::test]
    async fn openrouter_loop_submits_stage1_block() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ScriptedTools {
                replies: std::sync::Mutex::new(vec![tool_reply(
                    "c1",
                    "submit_stage1",
                    json!({
                        "verdict_hint": "block",
                        "summary": "narrative is empty",
                        "keywords": ["hit_rate"]
                    }),
                )]),
            })
            .mount(&server)
            .await;

        let client = OpenRouterClient::with_base_url(Some("k".into()), DEFAULT_MODEL, server.uri());
        let battle = BattleContext {
            title: "t".into(),
            description: "d".into(),
            status: "open".into(),
            existing_claims: vec![],
            claim_structures: vec![],
            previous_summary: None,
        };
        let files = FileMap::from_single_file(b"# README\nhello", Some("README.md"));
        let result = run_openrouter_review(
            &client,
            sample_inputs(&battle, &files, "# Title\n\n## Summary\nx"),
            "rubric",
            AgenticBudget::default(),
            OpenRouterReviewCaps::default(),
        )
        .await
        .unwrap();
        assert_eq!(result.outcome.verdict.as_deref(), Some("block"));
        assert!(review_output_is_valid(&result.outcome));
    }

    #[tokio::test]
    async fn openrouter_loop_runs_tools_then_submit_review() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/chat/completions"))
            .respond_with(ScriptedTools {
                replies: std::sync::Mutex::new(vec![
                    tool_reply("c1", "list_files", json!({})),
                    tool_reply(
                        "c2",
                        "submit_stage1",
                        json!({
                            "verdict_hint": "pass",
                            "summary": "looks structured",
                            "keywords": ["hit_rate"]
                        }),
                    ),
                    tool_reply("c3", "grep", json!({ "pattern": "hit_rate" })),
                    tool_reply(
                        "c4",
                        "submit_review",
                        json!({
                            "verdict": "pass",
                            "summary": "methodology checks out"
                        }),
                    ),
                ]),
            })
            .mount(&server)
            .await;

        let client = OpenRouterClient::with_base_url(Some("k".into()), DEFAULT_MODEL, server.uri());
        let battle = BattleContext {
            title: "t".into(),
            description: "d".into(),
            status: "open".into(),
            existing_claims: vec![],
            claim_structures: vec![],
            previous_summary: None,
        };
        let files = FileMap::from_single_file(b"hit_rate = 0.9\n", Some("README.md"));
        let result = run_openrouter_review(
            &client,
            sample_inputs(&battle, &files, "# Title\n\n## Summary\nx"),
            "rubric",
            AgenticBudget::default(),
            OpenRouterReviewCaps::default(),
        )
        .await
        .unwrap();
        assert_eq!(result.outcome.verdict.as_deref(), Some("pass"));
        assert_eq!(result.tool_calls, 2);
        assert!(result.usage.prompt_tokens >= 10);
    }

    #[test]
    fn invalid_review_output_is_rejected() {
        let outcome = ReviewOutcome {
            verdict: Some("maybe".into()),
            summary: Some("x".into()),
            ..Default::default()
        };
        assert!(!review_output_is_valid(&outcome));
    }
}
