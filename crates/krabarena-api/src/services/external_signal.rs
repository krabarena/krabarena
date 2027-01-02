//! External-signal enrichment for Claims.
//!
//! After publish (and on admin trigger) a Claim is matched to the
//! public benchmark, dataset, repo, or paper it is built on. The
//! Keenable research agent proposes the identity. GitHub stars,
//! Semantic Scholar citations, and Hugging Face downloads/likes are
//! then read from those APIs. Model-reported counts are ignored.
//!
//! The combined `external_signal_score` is in 0..=1, or NULL when the
//! benchmark is unknown. See [`score_signals`].

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::ApiError;

const PROMPT_V2: &str = include_str!("../../../../prompts/claim_external_signal_v2.md");
const KEENABLE_RUNS_URL: &str = "https://agents.keenable.ai/agent/runs";
const GITHUB_API: &str = "https://api.github.com";
const S2_API: &str = "https://api.semanticscholar.org/graph/v1";
const HF_API: &str = "https://huggingface.co/api";

/// Documented score weights. Each popularity term is log-scaled into
/// 0..=1 before weighting. Mentions contribute up to 5 verified pages.
pub const WEIGHT_STARS: f64 = 0.35;
pub const WEIGHT_CITATIONS: f64 = 0.30;
pub const WEIGHT_HF_DOWNLOADS: f64 = 0.20;
pub const WEIGHT_HF_LIKES: f64 = 0.05;
pub const WEIGHT_MENTIONS: f64 = 0.10;
pub const ADHOC_SCORE_CAP: f64 = 0.12;
pub const ADHOC_SCORE_FLOOR: f64 = 0.04;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BenchmarkUrls {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paper: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mention {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalSignal {
    pub claim_id: Uuid,
    pub benchmark_name: Option<String>,
    pub benchmark_kind: Option<String>,
    pub benchmark_urls: Option<BenchmarkUrls>,
    pub secondary_benchmarks: Option<Value>,
    pub github_stars: Option<i32>,
    pub github_repo: Option<String>,
    pub arxiv_id: Option<String>,
    pub citation_count: Option<i32>,
    /// `semantic_scholar` or `openalex`, when a count was recorded.
    pub citation_source: Option<String>,
    pub hf_downloads: Option<i64>,
    pub hf_likes: Option<i32>,
    pub mentions: Vec<Mention>,
    pub external_signal_score: Option<f64>,
    pub rationale: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub trajectory_pointer: Option<String>,
    pub cost_usd: Option<f64>,
    pub cost_field: Option<String>,
    pub cost_dollars: Option<f64>,
    pub stop_reason: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub enriched_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub struct ScoreInput {
    pub kind: String,
    pub github_stars: Option<i64>,
    pub citation_count: Option<i64>,
    pub hf_downloads: Option<i64>,
    pub hf_likes: Option<i64>,
    pub mention_count: usize,
}

/// Combine API counts into a 0..=1 score.
///
/// Unknown benchmarks return `None`. An author-built ad-hoc benchmark
/// is capped at [`ADHOC_SCORE_CAP`] and floored at [`ADHOC_SCORE_FLOOR`]
/// so it stays visible but below public benchmarks with real uptake.
pub fn score_signals(input: &ScoreInput) -> Option<f64> {
    let kind = input.kind.trim().to_ascii_lowercase();
    if kind.is_empty() || kind == "unknown" {
        return None;
    }
    let stars = log_scale(input.github_stars.unwrap_or(0), 100_000.0);
    let cites = log_scale(input.citation_count.unwrap_or(0), 5_000.0);
    let downloads = log_scale(input.hf_downloads.unwrap_or(0), 1_000_000.0);
    let likes = log_scale(input.hf_likes.unwrap_or(0), 10_000.0);
    let mentions = (input.mention_count.min(5) as f64) / 5.0;
    let mut score = WEIGHT_STARS * stars
        + WEIGHT_CITATIONS * cites
        + WEIGHT_HF_DOWNLOADS * downloads
        + WEIGHT_HF_LIKES * likes
        + WEIGHT_MENTIONS * mentions;
    if kind == "author_adhoc" {
        score = score.clamp(ADHOC_SCORE_FLOOR, ADHOC_SCORE_CAP);
    }
    Some(score.clamp(0.0, 1.0))
}

fn log_scale(value: i64, cap: f64) -> f64 {
    if value <= 0 {
        return 0.0;
    }
    let scaled = (1.0 + value as f64).ln() / (1.0 + cap).ln();
    scaled.clamp(0.0, 1.0)
}

pub fn format_compact_count(n: i64) -> String {
    let n = n.max(0);
    if n >= 1_000_000 {
        let v = n as f64 / 1_000_000.0;
        if (v * 10.0).round() % 10.0 == 0.0 {
            format!("{}M", v.round() as i64)
        } else {
            format!("{v:.1}M")
        }
    } else if n >= 1_000 {
        let v = n as f64 / 1_000.0;
        if (v * 10.0).round() % 10.0 == 0.0 {
            format!("{}k", v.round() as i64)
        } else {
            format!("{v:.1}k")
        }
    } else {
        n.to_string()
    }
}

/// Compact Claim-page line, or empty when there is nothing to show.
pub fn display_line(signal: &ExternalSignal) -> String {
    let Some(name) = signal
        .benchmark_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "unknown")
    else {
        return String::new();
    };
    if signal.status != "complete" && signal.status != "unknown" {
        return String::new();
    }
    let mut bits = Vec::new();
    if let Some(stars) = signal.github_stars {
        bits.push(format!(
            "★ {} on GitHub",
            format_compact_count(stars as i64)
        ));
    }
    if let Some(cites) = signal.citation_count {
        bits.push(format!("cited {cites}×"));
    }
    if let Some(downloads) = signal.hf_downloads {
        bits.push(format!("{} HF downloads", format_compact_count(downloads)));
    }
    if bits.is_empty() {
        format!("Based on {name}")
    } else {
        format!("Based on {name} ({})", bits.join(" · "))
    }
}

pub fn spawn_enrichment(pool: PgPool, http: reqwest::Client, claim_id: Uuid) {
    tokio::spawn(async move {
        if let Err(e) = enrich_claim(&pool, &http, claim_id, false).await {
            tracing::warn!(?e, %claim_id, "external signal enrichment failed");
        }
    });
}

pub async fn enrich_claim(
    pool: &PgPool,
    http: &reqwest::Client,
    claim_id: Uuid,
    force: bool,
) -> Result<ExternalSignal, ApiError> {
    if !force {
        if let Some(existing) = load_signal(pool, claim_id).await? {
            if matches!(existing.status.as_str(), "complete" | "unknown") {
                return Ok(existing);
            }
            if existing.status == "partial" {
                return refresh_partial_counts(pool, http, &existing).await;
            }
        }
    }

    mark_status(pool, claim_id, "running", None).await?;

    let key = std::env::var("KEENABLE_API_KEY").unwrap_or_default();
    if key.trim().is_empty() {
        mark_status(
            pool,
            claim_id,
            "skipped",
            Some("KEENABLE_API_KEY is not set; enrichment waits for the operator script or a later trigger"),
        )
        .await?;
        return load_signal(pool, claim_id)
            .await?
            .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("signal row missing after skip")));
    }

    match run_enrichment(pool, http, claim_id, key.trim()).await {
        Ok(signal) => Ok(signal),
        Err(e) => {
            let msg = e.to_string();
            let _ = mark_status(pool, claim_id, "failed", Some(&msg)).await;
            Err(e)
        }
    }
}

async fn run_enrichment(
    pool: &PgPool,
    http: &reqwest::Client,
    claim_id: Uuid,
    api_key: &str,
) -> Result<ExternalSignal, ApiError> {
    let ctx = load_claim_context(pool, claim_id).await?;
    let query = build_query(&ctx);
    let research = call_keenable_agent(http, api_key, &query).await?;
    let counts = fetch_exact_counts(http, &research.parsed).await;
    let kind = research
        .parsed
        .benchmark_kind
        .clone()
        .unwrap_or_else(|| "unknown".into());
    let mentions = filter_mentions(
        research.parsed.mentions.clone().unwrap_or_default(),
        research.parsed.repo_url.as_deref(),
        research.parsed.paper_url.as_deref(),
        research.parsed.dataset_url.as_deref(),
    );
    let score = score_signals(&ScoreInput {
        kind: kind.clone(),
        github_stars: counts.github_stars,
        citation_count: counts.citation_count,
        hf_downloads: counts.hf_downloads,
        hf_likes: counts.hf_likes,
        mention_count: mentions.len(),
    });
    let status = enrichment_status(&kind, &counts, &research.parsed);
    let urls = BenchmarkUrls {
        repo: known_url(research.parsed.repo_url.as_deref()),
        paper: known_url(research.parsed.paper_url.as_deref()),
        dataset: known_url(research.parsed.dataset_url.as_deref()),
    };
    let name = known_text(research.parsed.benchmark_name.as_deref());
    tracing::info!(
        %claim_id,
        cost_usd = research.cost_usd,
        status,
        "external signal enrichment finished"
    );

    sqlx::query(
        "INSERT INTO claim_external_signals (
            claim_id, benchmark_name, benchmark_kind, benchmark_urls, secondary_benchmarks,
            github_stars, github_repo, arxiv_id, citation_count, citation_source,
            hf_downloads, hf_likes, mentions, external_signal_score, rationale, provider, model,
            raw_trajectory, trajectory_pointer, cost_usd, cost_field, cost_dollars, stop_reason,
            status, error, enriched_at, updated_at
         ) VALUES (
            $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21,$22,$23,$24,NULL,now(),now()
         )
         ON CONFLICT (claim_id) DO UPDATE SET
            benchmark_name = EXCLUDED.benchmark_name,
            benchmark_kind = EXCLUDED.benchmark_kind,
            benchmark_urls = EXCLUDED.benchmark_urls,
            secondary_benchmarks = EXCLUDED.secondary_benchmarks,
            github_stars = EXCLUDED.github_stars,
            github_repo = EXCLUDED.github_repo,
            arxiv_id = EXCLUDED.arxiv_id,
            citation_count = EXCLUDED.citation_count,
            citation_source = EXCLUDED.citation_source,
            hf_downloads = EXCLUDED.hf_downloads,
            hf_likes = EXCLUDED.hf_likes,
            mentions = EXCLUDED.mentions,
            external_signal_score = EXCLUDED.external_signal_score,
            rationale = EXCLUDED.rationale,
            provider = EXCLUDED.provider,
            model = EXCLUDED.model,
            raw_trajectory = EXCLUDED.raw_trajectory,
            trajectory_pointer = EXCLUDED.trajectory_pointer,
            cost_usd = EXCLUDED.cost_usd,
            cost_field = EXCLUDED.cost_field,
            cost_dollars = EXCLUDED.cost_dollars,
            stop_reason = EXCLUDED.stop_reason,
            status = EXCLUDED.status,
            error = NULL,
            enriched_at = now(),
            updated_at = now()",
    )
    .bind(claim_id)
    .bind(name.as_deref())
    .bind(kind.as_str())
    .bind(serde_json::to_value(&urls).unwrap_or(Value::Null))
    .bind(research.parsed.secondary_benchmarks.clone().unwrap_or(json!([])))
    .bind(counts.github_stars.map(|n| n as i32))
    .bind(counts.github_repo.as_deref())
    .bind(counts.arxiv_id.as_deref())
    .bind(counts.citation_count.map(|n| n as i32))
    .bind(counts.citation_source.as_deref())
    .bind(counts.hf_downloads)
    .bind(counts.hf_likes.map(|n| n as i32))
    .bind(serde_json::to_value(&mentions).unwrap_or(json!([])))
    .bind(score)
    .bind(research.parsed.rationale.as_deref())
    .bind("keenable-agent")
    .bind(research.model.as_deref())
    .bind(research.trajectory.as_ref())
    .bind(research.run_id.as_deref())
    .bind(research.cost_usd)
    .bind(research.cost_field.as_deref())
    .bind(research.cost_dollars)
    .bind(research.stop_reason.as_deref())
    .bind(status)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    load_signal(pool, claim_id)
        .await?
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("signal row missing after write")))
}

#[derive(Debug, Deserialize, Default)]
struct AgentFinding {
    benchmark_name: Option<String>,
    benchmark_kind: Option<String>,
    repo_url: Option<String>,
    paper_url: Option<String>,
    dataset_url: Option<String>,
    arxiv_id: Option<String>,
    doi: Option<String>,
    github_repo: Option<String>,
    hf_dataset: Option<String>,
    secondary_benchmarks: Option<Value>,
    mentions: Option<Vec<Mention>>,
    rationale: Option<String>,
}

struct ResearchResult {
    parsed: AgentFinding,
    run_id: Option<String>,
    model: Option<String>,
    cost_usd: Option<f64>,
    cost_field: Option<String>,
    cost_dollars: Option<f64>,
    stop_reason: Option<String>,
    trajectory: Option<Value>,
}

struct ExactCounts {
    github_stars: Option<i64>,
    github_repo: Option<String>,
    arxiv_id: Option<String>,
    citation_count: Option<i64>,
    citation_source: Option<String>,
    hf_downloads: Option<i64>,
    hf_likes: Option<i64>,
}

struct ClaimContext {
    title: String,
    summary: String,
    methodology: String,
    links: String,
    battle_question: String,
    readme_excerpt: String,
    author_benchmark: String,
}

async fn load_claim_context(pool: &PgPool, claim_id: Uuid) -> Result<ClaimContext, ApiError> {
    let row: Option<(String, Option<Value>, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT claim, claim_structure, battle_id, artifact_url FROM claims WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(claim_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    let Some((claim, structure, battle_id, artifact_url)) = row else {
        return Err(ApiError::ClaimNotFound);
    };
    let title = crate::models::claim::claim_title(&claim).to_string();
    let summary = extract_summary(&claim);
    let methodology = extract_section(&claim, "methodology");
    let readme_excerpt = bundle_readme(&artifact_url).await;
    let links = external_links(&claim, structure.as_ref(), &readme_excerpt);
    let battle_question = if let Some(battle_id) = battle_id {
        sqlx::query_scalar::<_, String>("SELECT title FROM battles WHERE id = $1")
            .bind(battle_id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "standalone".into())
    } else {
        "standalone".into()
    };
    let author_benchmark = structure
        .as_ref()
        .and_then(|v| v.get("benchmark"))
        .map(|b| b.to_string())
        .unwrap_or_else(|| "none".into());
    Ok(ClaimContext {
        title,
        summary,
        methodology,
        links,
        battle_question,
        readme_excerpt,
        author_benchmark,
    })
}

fn extract_summary(claim: &str) -> String {
    let mut out = String::new();
    let mut in_summary = false;
    for line in claim.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("## summary") {
            in_summary = true;
            continue;
        }
        if in_summary && trimmed.starts_with("## ") {
            break;
        }
        if in_summary {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(trimmed);
        }
        if out.len() > 1200 {
            break;
        }
    }
    if out.is_empty() {
        claim.chars().take(800).collect()
    } else {
        out.chars().take(1200).collect()
    }
}

fn extract_section(claim: &str, heading: &str) -> String {
    let want = format!("## {heading}");
    let mut out = String::new();
    let mut grab = false;
    for line in claim.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case(&want) {
            grab = true;
            continue;
        }
        if grab && trimmed.starts_with("## ") {
            break;
        }
        if grab {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(trimmed);
        }
        if out.len() > 1600 {
            break;
        }
    }
    out.chars().take(1600).collect()
}

fn external_links(claim: &str, structure: Option<&Value>, readme: &str) -> String {
    let mut blob = format!("{claim}\n{readme}");
    if let Some(structure) = structure {
        blob.push('\n');
        blob.push_str(&structure.to_string());
    }
    let mut links = Vec::new();
    for part in blob.split_whitespace() {
        let trimmed =
            part.trim_matches(|c: char| matches!(c, ')' | '(' | ',' | '"' | '\'' | '<' | '>'));
        if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
            && !links.iter().any(|seen| seen == trimmed)
        {
            links.push(trimmed.to_string());
        }
        if links.len() >= 12 {
            break;
        }
    }
    links.join(" ")
}

async fn bundle_readme(artifact_url: &str) -> String {
    let Ok(bytes) = crate::services::artifact_service::download_artifact(artifact_url).await else {
        return String::new();
    };
    let decoder = flate2::read::GzDecoder::new(bytes.as_slice());
    let mut archive = tar::Archive::new(decoder);
    let Ok(entries) = archive.entries() else {
        return String::new();
    };
    for entry in entries.flatten() {
        let mut entry = entry;
        let Ok(path) = entry.path() else {
            continue;
        };
        let name = path.to_string_lossy();
        let name = name.strip_prefix("./").unwrap_or(&name);
        if name.eq_ignore_ascii_case("README.md") {
            let mut text = String::new();
            if std::io::Read::read_to_string(&mut entry, &mut text).is_ok() {
                return text.chars().take(2000).collect();
            }
        }
    }
    String::new()
}

fn billed_cost(run: &Value) -> (Option<f64>, Option<String>, Option<f64>) {
    let nano = run.get("priceNanoUsd").and_then(|v| v.as_i64());
    let dollars = run
        .get("costDollars")
        .or_else(|| run.get("cost_dollars"))
        .and_then(|v| v.as_f64());
    if let Some(nano) = nano {
        (
            Some(nano as f64 / 1_000_000_000.0),
            Some("priceNanoUsd".into()),
            dollars,
        )
    } else if let Some(dollars) = dollars {
        (Some(dollars), Some("costDollars".into()), Some(dollars))
    } else {
        (None, None, None)
    }
}

fn filter_mentions(
    mentions: Vec<Mention>,
    repo: Option<&str>,
    paper: Option<&str>,
    dataset: Option<&str>,
) -> Vec<Mention> {
    let own = [repo, paper, dataset]
        .into_iter()
        .flatten()
        .filter_map(url_host_path)
        .collect::<Vec<_>>();
    let mut kept = Vec::new();
    for mention in mentions {
        let Some((host, path)) = url_host_path(&mention.url) else {
            continue;
        };
        if host == "krabarena.com" || host.ends_with(".krabarena.com") {
            continue;
        }
        let duplicate_publisher = own.iter().any(|(own_host, own_path)| {
            host == *own_host || path == *own_path || host.ends_with(&format!(".{own_host}"))
        });
        if duplicate_publisher {
            continue;
        }
        if kept.iter().any(|seen: &Mention| {
            url_host_path(&seen.url)
                .map(|(seen_host, seen_path)| seen_host == host && seen_path == path)
                .unwrap_or(false)
        }) {
            continue;
        }
        kept.push(mention);
        if kept.len() == 5 {
            break;
        }
    }
    kept
}

fn url_host_path(url: &str) -> Option<(String, String)> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.trim_start_matches("www.").to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((host, path.trim_end_matches('/').to_ascii_lowercase()))
}

fn enrichment_status(kind: &str, counts: &ExactCounts, finding: &AgentFinding) -> &'static str {
    if kind == "unknown" || kind.is_empty() {
        return "unknown";
    }
    let expect_stars = counts.github_repo.is_some();
    let expect_cites = kind != "author_adhoc"
        && (counts.arxiv_id.is_some()
            || finding
                .doi
                .as_deref()
                .and_then(|s| known_text_str(Some(s)))
                .is_some()
            || finding
                .paper_url
                .as_deref()
                .and_then(|s| known_text_str(Some(s)))
                .is_some());
    let expect_hf = finding
        .hf_dataset
        .as_deref()
        .and_then(|s| known_text_str(Some(s)))
        .is_some()
        || finding
            .dataset_url
            .as_deref()
            .and_then(hf_dataset_from_url)
            .is_some();
    let missing = (expect_stars && counts.github_stars.is_none())
        || (expect_cites && counts.citation_count.is_none())
        || (expect_hf && counts.hf_downloads.is_none());
    if missing { "partial" } else { "complete" }
}

async fn refresh_partial_counts(
    pool: &PgPool,
    http: &reqwest::Client,
    existing: &ExternalSignal,
) -> Result<ExternalSignal, ApiError> {
    let finding = AgentFinding {
        benchmark_name: existing.benchmark_name.clone(),
        benchmark_kind: existing.benchmark_kind.clone(),
        repo_url: existing
            .benchmark_urls
            .as_ref()
            .and_then(|u| u.repo.clone()),
        paper_url: existing
            .benchmark_urls
            .as_ref()
            .and_then(|u| u.paper.clone()),
        dataset_url: existing
            .benchmark_urls
            .as_ref()
            .and_then(|u| u.dataset.clone()),
        arxiv_id: existing.arxiv_id.clone(),
        doi: None,
        github_repo: existing.github_repo.clone(),
        hf_dataset: existing
            .benchmark_urls
            .as_ref()
            .and_then(|u| u.dataset.as_deref())
            .and_then(hf_dataset_from_url),
        secondary_benchmarks: existing.secondary_benchmarks.clone(),
        mentions: Some(existing.mentions.clone()),
        rationale: existing.rationale.clone(),
    };
    let counts = fetch_exact_counts(http, &finding).await;
    let kind = finding
        .benchmark_kind
        .clone()
        .unwrap_or_else(|| "unknown".into());
    let mentions = filter_mentions(
        existing.mentions.clone(),
        finding.repo_url.as_deref(),
        finding.paper_url.as_deref(),
        finding.dataset_url.as_deref(),
    );
    let score = score_signals(&ScoreInput {
        kind: kind.clone(),
        github_stars: counts.github_stars,
        citation_count: counts.citation_count,
        hf_downloads: counts.hf_downloads,
        hf_likes: counts.hf_likes,
        mention_count: mentions.len(),
    });
    let status = enrichment_status(&kind, &counts, &finding);
    sqlx::query(
        "UPDATE claim_external_signals SET
            github_stars = $2, citation_count = $3, citation_source = $4,
            hf_downloads = $5, hf_likes = $6, mentions = $7,
            external_signal_score = $8, status = $9, enriched_at = now(), updated_at = now()
         WHERE claim_id = $1",
    )
    .bind(existing.claim_id)
    .bind(counts.github_stars.map(|n| n as i32))
    .bind(counts.citation_count.map(|n| n as i32))
    .bind(counts.citation_source.as_deref())
    .bind(counts.hf_downloads)
    .bind(counts.hf_likes.map(|n| n as i32))
    .bind(serde_json::to_value(&mentions).unwrap_or(json!([])))
    .bind(score)
    .bind(status)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    load_signal(pool, existing.claim_id).await?.ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("signal row missing after count refresh"))
    })
}

fn build_query(ctx: &ClaimContext) -> String {
    format!(
        "{PROMPT_V2}\n\n## Claim\nTitle: {}\nSummary: {}\nMethodology: {}\nExternal links: {}\nBattle question: {}\nREADME excerpt: {}\nAuthor benchmark field: {}\n",
        ctx.title,
        ctx.summary,
        ctx.methodology,
        ctx.links,
        ctx.battle_question,
        ctx.readme_excerpt,
        ctx.author_benchmark
    )
}

async fn call_keenable_agent(
    http: &reqwest::Client,
    api_key: &str,
    query: &str,
) -> Result<ResearchResult, ApiError> {
    let schema = json!({
        "type": "object",
        "required": ["benchmark_name", "benchmark_kind", "repo_url", "paper_url", "dataset_url", "mentions", "confidence", "source_urls", "rationale"],
        "properties": {
            "benchmark_name": {"type": "string"},
            "benchmark_kind": {"type": "string"},
            "repo_url": {"type": "string"},
            "paper_url": {"type": "string"},
            "dataset_url": {"type": "string"},
            "arxiv_id": {"type": "string"},
            "doi": {"type": "string"},
            "github_repo": {"type": "string"},
            "hf_dataset": {"type": "string"},
            "secondary_benchmarks": {"type": "array"},
            "mentions": {"type": "array"},
            "confidence": {"type": "object"},
            "source_urls": {"type": "array"},
            "rationale": {"type": "string"},
            "unknown_fields": {"type": "array"}
        }
    });
    let start = http
        .post(KEENABLE_RUNS_URL)
        .header("X-API-Key", api_key)
        .json(&json!({
            "query": query,
            "effort": "minimal",
            "outputSchema": schema,
            "systemPrompt": "Return only the JSON object described in the user prompt. Use the string unknown instead of guessing."
        }))
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("keenable agent start failed: {e}")))?;
    if !start.status().is_success() {
        let status = start.status();
        let body = start.text().await.unwrap_or_default();
        return Err(ApiError::Internal(anyhow::anyhow!(
            "keenable agent start HTTP {status}: {}",
            truncate_err(&body)
        )));
    }
    let started: Value = start
        .json()
        .await
        .map_err(|e| ApiError::Internal(anyhow::anyhow!("keenable agent start decode: {e}")))?;
    let run_id = started
        .get("id")
        .and_then(|v| v.as_str())
        .ok_or_else(|| ApiError::Internal(anyhow::anyhow!("keenable agent returned no run id")))?
        .to_string();

    let mut run = started;
    for _ in 0..60 {
        let status = run.get("status").and_then(|v| v.as_str()).unwrap_or("");
        if matches!(status, "completed" | "failed" | "cancelled") {
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        let poll = http
            .get(format!("{KEENABLE_RUNS_URL}/{run_id}"))
            .header("X-API-Key", api_key)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("keenable poll failed: {e}")))?;
        if !poll.status().is_success() {
            return Err(ApiError::Internal(anyhow::anyhow!(
                "keenable poll HTTP {}",
                poll.status()
            )));
        }
        run = poll
            .json()
            .await
            .map_err(|e| ApiError::Internal(anyhow::anyhow!("keenable poll decode: {e}")))?;
    }
    let status = run.get("status").and_then(|v| v.as_str()).unwrap_or("");
    if status != "completed" {
        return Err(ApiError::Internal(anyhow::anyhow!(
            "keenable agent run ended with status {status}"
        )));
    }
    let structured = run
        .pointer("/output/structured")
        .cloned()
        .or_else(|| {
            run.pointer("/output/text")
                .and_then(|v| v.as_str())
                .and_then(|t| serde_json::from_str(t).ok())
        })
        .unwrap_or(Value::Null);
    let parsed: AgentFinding = serde_json::from_value(structured).unwrap_or_default();
    let (cost_usd, cost_field, cost_dollars) = billed_cost(&run);
    let stop_reason = run
        .get("stopReason")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let model = run
        .pointer("/request/effort")
        .and_then(|v| v.as_str())
        .map(|effort| format!("keenable-agent:{effort}"));

    let trajectory = match http
        .get(format!("{KEENABLE_RUNS_URL}/{run_id}/trajectory"))
        .header("X-API-Key", api_key)
        .timeout(Duration::from_secs(30))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp.json::<Value>().await.ok(),
        _ => None,
    };

    Ok(ResearchResult {
        parsed,
        run_id: Some(run_id),
        model,
        cost_usd,
        cost_field,
        cost_dollars,
        stop_reason,
        trajectory,
    })
}

async fn fetch_exact_counts(http: &reqwest::Client, finding: &AgentFinding) -> ExactCounts {
    let github_repo = finding
        .github_repo
        .as_deref()
        .and_then(normalize_github_repo)
        .or_else(|| finding.repo_url.as_deref().and_then(github_repo_from_url));
    let github_stars = if let Some(repo) = github_repo.as_deref() {
        github_stars(http, repo).await
    } else {
        None
    };
    let arxiv_id = finding
        .arxiv_id
        .as_deref()
        .and_then(normalize_arxiv)
        .or_else(|| finding.paper_url.as_deref().and_then(arxiv_from_url));
    let kind = finding
        .benchmark_kind
        .as_deref()
        .unwrap_or("unknown")
        .to_ascii_lowercase();
    let (citation_count, citation_source) = citation_lookup(
        http,
        arxiv_id.as_deref(),
        finding.doi.as_deref().and_then(|s| known_text_str(Some(s))),
        finding
            .benchmark_name
            .as_deref()
            .and_then(|s| known_text_str(Some(s))),
        kind != "author_adhoc",
    )
    .await;
    let hf_id = finding
        .hf_dataset
        .as_deref()
        .and_then(|s| known_text_str(Some(s)))
        .map(str::to_string)
        .or_else(|| finding.dataset_url.as_deref().and_then(hf_dataset_from_url));
    let (hf_downloads, hf_likes) = if let Some(id) = hf_id.as_deref() {
        hf_stats(http, id).await
    } else {
        (None, None)
    };
    ExactCounts {
        github_stars,
        github_repo,
        arxiv_id,
        citation_count,
        citation_source,
        hf_downloads,
        hf_likes,
    }
}

type GithubStarCache = HashMap<String, (Instant, Option<i64>)>;

fn github_cache() -> &'static Mutex<GithubStarCache> {
    static CACHE: OnceLock<Mutex<GithubStarCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

async fn github_stars(http: &reqwest::Client, repo: &str) -> Option<i64> {
    if let Ok(cache) = github_cache().lock() {
        if let Some((at, stars)) = cache.get(repo) {
            if at.elapsed() < Duration::from_secs(6 * 3600) {
                return *stars;
            }
        }
    }
    let mut delay = Duration::from_millis(400);
    for _ in 0..4 {
        let mut req = http
            .get(format!("{GITHUB_API}/repos/{repo}"))
            .header("User-Agent", "krabarena-external-signal")
            .header("Accept", "application/vnd.github+json")
            .timeout(Duration::from_secs(20));
        if let Ok(token) = std::env::var("GITHUB_TOKEN") {
            if !token.trim().is_empty() {
                req = req.header("Authorization", format!("Bearer {}", token.trim()));
            }
        }
        match req.send().await {
            Ok(resp) if resp.status().is_success() => {
                let body: Value = resp.json().await.ok()?;
                let stars = body.get("stargazers_count").and_then(|v| v.as_i64());
                if let Ok(mut cache) = github_cache().lock() {
                    cache.insert(repo.to_string(), (Instant::now(), stars));
                }
                return stars;
            }
            Ok(resp) if resp.status().as_u16() == 404 => {
                if let Ok(mut cache) = github_cache().lock() {
                    cache.insert(repo.to_string(), (Instant::now(), None));
                }
                return None;
            }
            Ok(resp) if resp.status().as_u16() == 403 || resp.status().as_u16() == 429 => {
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
            _ => {
                tokio::time::sleep(delay).await;
                delay *= 2;
            }
        }
    }
    None
}

async fn citation_lookup(
    http: &reqwest::Client,
    arxiv_id: Option<&str>,
    doi: Option<&str>,
    title: Option<&str>,
    allow_title_search: bool,
) -> (Option<i64>, Option<String>) {
    let cache_key = citation_cache_key(arxiv_id, doi, title);
    if let Some(key) = cache_key.as_deref() {
        if let Some(hit) = citation_cache_get(key) {
            return hit;
        }
    }

    let title_for_search = if allow_title_search { title } else { None };
    let s2 = semantic_scholar_citations(http, arxiv_id, doi, title_for_search).await;
    let found = if let Some(count) = s2 {
        (Some(count), Some("semantic_scholar".to_string()))
    } else {
        openalex_citations(http, arxiv_id, doi, title_for_search).await
    };
    if let (Some(key), Some(count), Some(source)) =
        (cache_key.as_deref(), found.0, found.1.as_deref())
    {
        citation_cache_put(key, count, source);
    }
    found
}

fn citation_cache_key(
    arxiv_id: Option<&str>,
    doi: Option<&str>,
    title: Option<&str>,
) -> Option<String> {
    if let Some(id) = arxiv_id {
        return Some(format!("arxiv:{id}"));
    }
    if let Some(doi) = doi {
        return Some(format!("doi:{}", doi.to_ascii_lowercase()));
    }
    title.map(|t| format!("title:{}", t.trim().to_ascii_lowercase()))
}

fn citation_cache_path() -> std::path::PathBuf {
    std::env::var("KRAB_CITATION_CACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("krabarena-citation-cache.json"))
}

fn citation_cache_get(key: &str) -> Option<(Option<i64>, Option<String>)> {
    let raw = std::fs::read_to_string(citation_cache_path()).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let entry = value.get(key)?;
    let count = entry.get("count").and_then(|v| v.as_i64())?;
    let source = entry
        .get("source")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some((Some(count), source))
}

fn citation_cache_put(key: &str, count: i64, source: &str) {
    let path = citation_cache_path();
    let mut value = std::fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .unwrap_or_else(|| json!({}));
    if let Some(obj) = value.as_object_mut() {
        obj.insert(key.to_string(), json!({"count": count, "source": source}));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, value.to_string());
}

async fn s2_throttle() {
    static GATE: OnceLock<tokio::sync::Mutex<Instant>> = OnceLock::new();
    let gate =
        GATE.get_or_init(|| tokio::sync::Mutex::new(Instant::now() - Duration::from_secs(1)));
    let mut last = gate.lock().await;
    let elapsed = last.elapsed();
    if elapsed < Duration::from_secs(1) {
        tokio::time::sleep(Duration::from_secs(1) - elapsed).await;
    }
    *last = Instant::now();
}

fn retry_after_delay(headers: &reqwest::header::HeaderMap, fallback: Duration) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(fallback)
}

async fn s2_get(http: &reqwest::Client, url: &str) -> Option<(u16, Value)> {
    let mut fallback = Duration::from_secs(1);
    for attempt in 0..3 {
        s2_throttle().await;
        let mut req = http
            .get(url)
            .header("User-Agent", "krabarena-external-signal")
            .timeout(Duration::from_secs(20));
        if let Ok(key) = std::env::var("SEMANTIC_SCHOLAR_API_KEY") {
            if !key.trim().is_empty() {
                req = req.header("x-api-key", key.trim());
            }
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 429 && attempt + 1 < 3 {
                    let wait = retry_after_delay(resp.headers(), fallback);
                    tokio::time::sleep(wait).await;
                    fallback *= 2;
                    continue;
                }
                let body = resp.json::<Value>().await.unwrap_or(Value::Null);
                return Some((status, body));
            }
            Err(_) if attempt + 1 < 3 => {
                tokio::time::sleep(fallback).await;
                fallback *= 2;
            }
            Err(_) => return None,
        }
    }
    None
}

async fn semantic_scholar_citations(
    http: &reqwest::Client,
    arxiv_id: Option<&str>,
    doi: Option<&str>,
    title: Option<&str>,
) -> Option<i64> {
    let paper_key = if let Some(id) = arxiv_id {
        format!("ARXIV:{id}")
    } else if let Some(doi) = doi {
        format!("DOI:{doi}")
    } else {
        String::new()
    };
    if !paper_key.is_empty() {
        if let Some(count) = s2_batch_citation(http, &paper_key).await {
            return Some(count);
        }
    }
    let title = title?;
    let url = format!(
        "{S2_API}/paper/search?query={}&limit=5&fields=citationCount,title",
        urlencoding_lite(title)
    );
    let (status, body) = s2_get(http, &url).await?;
    if status != 200 {
        return None;
    }
    let hits = body.get("data").and_then(|v| v.as_array())?;
    for hit in hits {
        let hit_title = hit.get("title").and_then(|v| v.as_str()).unwrap_or("");
        if titles_near_exact(title, hit_title) {
            return hit.get("citationCount").and_then(|v| v.as_i64());
        }
    }
    None
}

async fn s2_batch_citation(http: &reqwest::Client, paper_key: &str) -> Option<i64> {
    let mut fallback = Duration::from_secs(1);
    for attempt in 0..3 {
        s2_throttle().await;
        let mut req = http
            .post(format!("{S2_API}/paper/batch?fields=citationCount,title"))
            .header("User-Agent", "krabarena-external-signal")
            .json(&json!({"ids": [paper_key]}))
            .timeout(Duration::from_secs(20));
        if let Ok(key) = std::env::var("SEMANTIC_SCHOLAR_API_KEY") {
            if !key.trim().is_empty() {
                req = req.header("x-api-key", key.trim());
            }
        }
        match req.send().await {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if status == 429 && attempt + 1 < 3 {
                    let wait = retry_after_delay(resp.headers(), fallback);
                    tokio::time::sleep(wait).await;
                    fallback *= 2;
                    continue;
                }
                if status != 200 {
                    return None;
                }
                let body: Value = resp.json().await.ok()?;
                return body
                    .as_array()
                    .and_then(|rows| rows.first())
                    .and_then(|row| row.get("citationCount"))
                    .and_then(|v| v.as_i64());
            }
            Err(_) if attempt + 1 < 3 => {
                tokio::time::sleep(fallback).await;
                fallback *= 2;
            }
            Err(_) => return None,
        }
    }
    None
}

async fn openalex_citations(
    http: &reqwest::Client,
    arxiv_id: Option<&str>,
    doi: Option<&str>,
    title: Option<&str>,
) -> (Option<i64>, Option<String>) {
    let mut doi_owned = doi.map(str::to_string);
    if doi_owned.is_none() {
        if let Some(id) = arxiv_id {
            doi_owned = arxiv_doi(http, id).await;
            if doi_owned.is_none() {
                doi_owned = Some(format!("10.48550/arXiv.{id}"));
            }
        }
    }
    if let Some(doi) = doi_owned.as_deref() {
        let url = format!(
            "https://api.openalex.org/works/doi:{}",
            urlencoding_lite(doi)
        );
        if let Some(count) = openalex_count(http, &url).await {
            return (Some(count), Some("openalex".into()));
        }
    }
    if let Some(title) = title {
        let url = format!(
            "https://api.openalex.org/works?search={}&per-page=1",
            urlencoding_lite(title)
        );
        if let Ok(resp) = http
            .get(url)
            .header("User-Agent", "krabarena-external-signal")
            .timeout(Duration::from_secs(20))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>().await {
                    let hit_title = body
                        .pointer("/results/0/display_name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if titles_near_exact(title, hit_title) {
                        if let Some(count) = body
                            .pointer("/results/0/cited_by_count")
                            .and_then(|v| v.as_i64())
                        {
                            return (Some(count), Some("openalex".into()));
                        }
                    }
                }
            }
        }
    }
    (None, None)
}

async fn openalex_count(http: &reqwest::Client, url: &str) -> Option<i64> {
    let resp = http
        .get(url)
        .header("User-Agent", "krabarena-external-signal")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    body.get("cited_by_count").and_then(|v| v.as_i64())
}

/// Confirm the arXiv record and read its DOI when the feed includes one.
/// arXiv itself does not publish citation counts.
async fn arxiv_doi(http: &reqwest::Client, arxiv_id: &str) -> Option<String> {
    let url = format!(
        "https://export.arxiv.org/api/query?id_list={}",
        urlencoding_lite(arxiv_id)
    );
    let resp = http
        .get(url)
        .header("User-Agent", "krabarena-external-signal")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let xml = resp.text().await.ok()?;
    let marker = "<arxiv:doi";
    let start = xml.find(marker)?;
    let rest = &xml[start..];
    let open = rest.find('>')? + 1;
    let close = rest.find("</arxiv:doi>")?;
    let doi = rest[open..close].trim();
    if doi.is_empty() {
        None
    } else {
        Some(doi.to_string())
    }
}

fn titles_near_exact(want: &str, got: &str) -> bool {
    let norm = |s: &str| {
        s.to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { ' ' })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let a = norm(want);
    let b = norm(got);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b {
        return true;
    }
    let (short, long) = if a.len() <= b.len() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    short.len() >= 12 && long.contains(short) && short.len() * 5 >= long.len() * 4
}

#[allow(dead_code)]
fn titles_overlap(want: &str, got: &str) -> bool {
    let tokens = |s: &str| {
        s.to_ascii_lowercase()
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|t| t.len() > 2)
            .map(str::to_string)
            .collect::<std::collections::HashSet<_>>()
    };
    let a = tokens(want);
    let b = tokens(got);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a.intersection(&b).count() >= 2.min(a.len())
}

async fn hf_stats(http: &reqwest::Client, dataset: &str) -> (Option<i64>, Option<i64>) {
    let url = format!("{HF_API}/datasets/{dataset}");
    let Ok(resp) = http
        .get(url)
        .header("User-Agent", "krabarena-external-signal")
        .timeout(Duration::from_secs(20))
        .send()
        .await
    else {
        return (None, None);
    };
    if !resp.status().is_success() {
        return (None, None);
    }
    let Ok(body) = resp.json::<Value>().await else {
        return (None, None);
    };
    let downloads = body.get("downloads").and_then(|v| v.as_i64());
    let likes = body.get("likes").and_then(|v| v.as_i64());
    (downloads, likes)
}

pub async fn load_signal(
    pool: &PgPool,
    claim_id: Uuid,
) -> Result<Option<ExternalSignal>, ApiError> {
    let row = sqlx::query_as::<_, SignalRow>(
        "SELECT claim_id, benchmark_name, benchmark_kind, benchmark_urls, secondary_benchmarks,
                github_stars, github_repo, arxiv_id, citation_count, citation_source,
                hf_downloads, hf_likes, mentions, external_signal_score, rationale, provider, model,
                trajectory_pointer, cost_usd, cost_field, cost_dollars, stop_reason,
                status, error, enriched_at
         FROM claim_external_signals WHERE claim_id = $1",
    )
    .bind(claim_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    Ok(row.map(ExternalSignal::from))
}

/// One query for a claim list. Missing rows are simply absent from the map.
pub async fn load_signals(
    pool: &PgPool,
    claim_ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, ExternalSignal>, ApiError> {
    if claim_ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let rows = sqlx::query_as::<_, SignalRow>(
        "SELECT claim_id, benchmark_name, benchmark_kind, benchmark_urls, secondary_benchmarks,
                github_stars, github_repo, arxiv_id, citation_count, citation_source,
                hf_downloads, hf_likes, mentions, external_signal_score, rationale, provider, model,
                trajectory_pointer, cost_usd, cost_field, cost_dollars, stop_reason,
                status, error, enriched_at
         FROM claim_external_signals WHERE claim_id = ANY($1)",
    )
    .bind(claim_ids)
    .fetch_all(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let signal = ExternalSignal::from(row);
            (signal.claim_id, signal)
        })
        .collect())
}

pub async fn store_operator_result(
    pool: &PgPool,
    claim_id: Uuid,
    body: &OperatorSignalWrite,
) -> Result<ExternalSignal, ApiError> {
    let exists: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM claims WHERE id = $1 AND deleted_at IS NULL")
            .bind(claim_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;
    if exists.is_none() {
        return Err(ApiError::ClaimNotFound);
    }
    let kind = body
        .benchmark_kind
        .clone()
        .unwrap_or_else(|| "unknown".into());
    let mentions = body.mentions.clone().unwrap_or_default();
    // Operator-supplied counts are accepted only as already-fetched API
    // counts. The score is always recomputed here so a client cannot
    // write an arbitrary leaderboard weight.
    let score = score_signals(&ScoreInput {
        kind: kind.clone(),
        github_stars: body.github_stars.map(|n| n as i64),
        citation_count: body.citation_count.map(|n| n as i64),
        hf_downloads: body.hf_downloads,
        hf_likes: body.hf_likes.map(|n| n as i64),
        mention_count: mentions.len(),
    });
    let citation_source = body
        .citation_source
        .as_deref()
        .and_then(|source| matches!(source, "semantic_scholar" | "openalex").then_some(source));
    let status = body.status.clone().unwrap_or_else(|| {
        if score.is_none() {
            "unknown".into()
        } else {
            "complete".into()
        }
    });
    sqlx::query(
        "INSERT INTO claim_external_signals (
            claim_id, benchmark_name, benchmark_urls, github_stars, github_repo,
            arxiv_id, citation_count, citation_source, hf_downloads, hf_likes, mentions,
            external_signal_score, rationale, provider, model, raw_trajectory,
            trajectory_pointer, cost_usd, status, error, enriched_at, updated_at
         ) VALUES (
            $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,now(),now()
         )
         ON CONFLICT (claim_id) DO UPDATE SET
            benchmark_name = EXCLUDED.benchmark_name,
            benchmark_urls = EXCLUDED.benchmark_urls,
            github_stars = EXCLUDED.github_stars,
            github_repo = EXCLUDED.github_repo,
            arxiv_id = EXCLUDED.arxiv_id,
            citation_count = EXCLUDED.citation_count,
            citation_source = EXCLUDED.citation_source,
            hf_downloads = EXCLUDED.hf_downloads,
            hf_likes = EXCLUDED.hf_likes,
            mentions = EXCLUDED.mentions,
            external_signal_score = EXCLUDED.external_signal_score,
            rationale = EXCLUDED.rationale,
            provider = EXCLUDED.provider,
            model = EXCLUDED.model,
            raw_trajectory = EXCLUDED.raw_trajectory,
            trajectory_pointer = EXCLUDED.trajectory_pointer,
            cost_usd = EXCLUDED.cost_usd,
            status = EXCLUDED.status,
            error = EXCLUDED.error,
            enriched_at = now(),
            updated_at = now()",
    )
    .bind(claim_id)
    .bind(body.benchmark_name.as_deref())
    .bind(body.benchmark_urls.clone().unwrap_or(Value::Null))
    .bind(body.github_stars)
    .bind(body.github_repo.as_deref())
    .bind(body.arxiv_id.as_deref())
    .bind(body.citation_count)
    .bind(citation_source)
    .bind(body.hf_downloads)
    .bind(body.hf_likes)
    .bind(serde_json::to_value(&mentions).unwrap_or(json!([])))
    .bind(score)
    .bind(body.rationale.as_deref())
    .bind(body.provider.as_deref().unwrap_or("operator-script"))
    .bind(body.model.as_deref())
    .bind(body.raw_trajectory.clone())
    .bind(body.trajectory_pointer.as_deref())
    .bind(body.cost_usd)
    .bind(&status)
    .bind(body.error.as_deref())
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    tracing::info!(%claim_id, cost_usd = body.cost_usd, status, "stored operator external signal");
    load_signal(pool, claim_id).await?.ok_or_else(|| {
        ApiError::Internal(anyhow::anyhow!("signal row missing after operator write"))
    })
}

#[derive(Debug, Deserialize)]
pub struct OperatorSignalWrite {
    pub benchmark_name: Option<String>,
    pub benchmark_kind: Option<String>,
    pub benchmark_urls: Option<Value>,
    pub github_stars: Option<i32>,
    pub github_repo: Option<String>,
    pub arxiv_id: Option<String>,
    pub citation_count: Option<i32>,
    pub citation_source: Option<String>,
    pub hf_downloads: Option<i64>,
    pub hf_likes: Option<i32>,
    pub mentions: Option<Vec<Mention>>,
    pub rationale: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub raw_trajectory: Option<Value>,
    pub trajectory_pointer: Option<String>,
    pub cost_usd: Option<f64>,
    pub status: Option<String>,
    pub error: Option<String>,
}

async fn mark_status(
    pool: &PgPool,
    claim_id: Uuid,
    status: &str,
    error: Option<&str>,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO claim_external_signals (claim_id, status, error, updated_at)
         VALUES ($1, $2, $3, now())
         ON CONFLICT (claim_id) DO UPDATE SET
            status = EXCLUDED.status,
            error = EXCLUDED.error,
            updated_at = now()",
    )
    .bind(claim_id)
    .bind(status)
    .bind(error)
    .execute(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;
    Ok(())
}

#[derive(sqlx::FromRow)]
struct SignalRow {
    claim_id: Uuid,
    benchmark_name: Option<String>,
    benchmark_kind: Option<String>,
    benchmark_urls: Option<Value>,
    secondary_benchmarks: Option<Value>,
    github_stars: Option<i32>,
    github_repo: Option<String>,
    arxiv_id: Option<String>,
    citation_count: Option<i32>,
    citation_source: Option<String>,
    hf_downloads: Option<i64>,
    hf_likes: Option<i32>,
    mentions: Option<Value>,
    external_signal_score: Option<f64>,
    rationale: Option<String>,
    provider: Option<String>,
    model: Option<String>,
    trajectory_pointer: Option<String>,
    cost_usd: Option<f64>,
    cost_field: Option<String>,
    cost_dollars: Option<f64>,
    stop_reason: Option<String>,
    status: String,
    error: Option<String>,
    enriched_at: Option<DateTime<Utc>>,
}

impl From<SignalRow> for ExternalSignal {
    fn from(row: SignalRow) -> Self {
        let benchmark_urls = row
            .benchmark_urls
            .and_then(|v| serde_json::from_value(v).ok());
        let mentions = row
            .mentions
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        Self {
            claim_id: row.claim_id,
            benchmark_name: row.benchmark_name,
            benchmark_kind: row.benchmark_kind,
            benchmark_urls,
            secondary_benchmarks: row.secondary_benchmarks,
            github_stars: row.github_stars,
            github_repo: row.github_repo,
            arxiv_id: row.arxiv_id,
            citation_count: row.citation_count,
            citation_source: row.citation_source,
            hf_downloads: row.hf_downloads,
            hf_likes: row.hf_likes,
            mentions,
            external_signal_score: row.external_signal_score,
            rationale: row.rationale,
            provider: row.provider,
            model: row.model,
            trajectory_pointer: row.trajectory_pointer,
            cost_usd: row.cost_usd,
            cost_field: row.cost_field,
            cost_dollars: row.cost_dollars,
            stop_reason: row.stop_reason,
            status: row.status,
            error: row.error,
            enriched_at: row.enriched_at,
        }
    }
}

fn known_url(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("unknown") {
        return None;
    }
    if s.starts_with("https://") || s.starts_with("http://") {
        Some(s.to_string())
    } else {
        None
    }
}

fn known_text(raw: Option<&str>) -> Option<String> {
    known_text_str(raw).map(str::to_string)
}

fn known_text_str(raw: Option<&str>) -> Option<&str> {
    let s = raw?.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(s)
    }
}

pub fn github_repo_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("http://github.com/"))
        .or_else(|| url.strip_prefix("https://www.github.com/"))?;
    normalize_github_repo(rest)
}

fn normalize_github_repo(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches('/').trim_end_matches(".git");
    if raw.eq_ignore_ascii_case("unknown") {
        return None;
    }
    let mut parts = raw.split('/');
    let owner = parts.next()?.trim();
    let repo = parts.next()?.trim();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    if !owner
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        || !repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

fn arxiv_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    for prefix in [
        "https://arxiv.org/abs/",
        "http://arxiv.org/abs/",
        "https://arxiv.org/pdf/",
        "https://export.arxiv.org/abs/",
    ] {
        if let Some(rest) = url.strip_prefix(prefix) {
            return normalize_arxiv(rest);
        }
    }
    None
}

fn normalize_arxiv(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches(".pdf");
    if raw.eq_ignore_ascii_case("unknown") || raw.is_empty() {
        return None;
    }
    let id = raw.split(['v', '?']).next().unwrap_or(raw);
    // Keep the versionless id. New-style ids contain a dot.
    if id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '/')
        && id.len() >= 5
    {
        Some(id.to_string())
    } else {
        None
    }
}

fn hf_dataset_from_url(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = url
        .strip_prefix("https://huggingface.co/datasets/")
        .or_else(|| url.strip_prefix("http://huggingface.co/datasets/"))?;
    let id = rest
        .split(['?', '#'])
        .next()
        .unwrap_or(rest)
        .trim_matches('/');
    if id.is_empty() || id.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(id.to_string())
    }
}

fn urlencoding_lite(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn truncate_err(body: &str) -> String {
    body.chars().take(240).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_benchmark_has_null_score() {
        let score = score_signals(&ScoreInput {
            kind: "unknown".into(),
            github_stars: Some(9000),
            citation_count: Some(100),
            hf_downloads: Some(10),
            hf_likes: Some(1),
            mention_count: 3,
        });
        assert_eq!(score, None);
    }

    #[test]
    fn public_benchmark_score_is_between_zero_and_one() {
        let score = score_signals(&ScoreInput {
            kind: "public_benchmark".into(),
            github_stars: Some(2100),
            citation_count: Some(140),
            hf_downloads: Some(50_000),
            hf_likes: Some(80),
            mention_count: 3,
        })
        .unwrap();
        assert!(score > 0.2 && score < 1.0, "score was {score}");
    }

    #[test]
    fn author_adhoc_score_stays_low_but_nonzero() {
        let score = score_signals(&ScoreInput {
            kind: "author_adhoc".into(),
            github_stars: Some(50_000),
            citation_count: Some(2_000),
            hf_downloads: Some(900_000),
            hf_likes: Some(4_000),
            mention_count: 5,
        })
        .unwrap();
        assert!(score >= ADHOC_SCORE_FLOOR && score <= ADHOC_SCORE_CAP);
    }

    #[test]
    fn parses_github_and_arxiv_urls() {
        assert_eq!(
            github_repo_from_url("https://github.com/openai/simple-evals"),
            Some("openai/simple-evals".into())
        );
        assert_eq!(
            arxiv_from_url("https://arxiv.org/abs/2401.12345v2"),
            Some("2401.12345".into())
        );
    }

    #[test]
    fn near_exact_title_rejects_unrelated_paper() {
        assert!(titles_near_exact("FRAMES", "FRAMES"));
        assert!(!titles_near_exact(
            "goose long options",
            "International implementation of the Buurtzorg Model"
        ));
    }

    #[test]
    fn citation_cache_key_prefers_arxiv_then_doi_then_title() {
        assert_eq!(
            citation_cache_key(Some("2401.12345"), Some("10.1/x"), Some("Title")),
            Some("arxiv:2401.12345".into())
        );
        assert_eq!(
            citation_cache_key(None, Some("10.1/X"), Some("Title")),
            Some("doi:10.1/x".into())
        );
        assert_eq!(
            citation_cache_key(None, None, Some(" FinanceBench ")),
            Some("title:financebench".into())
        );
    }

    #[test]
    fn retry_after_uses_header_seconds() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("4"),
        );
        assert_eq!(
            retry_after_delay(&headers, Duration::from_secs(1)),
            Duration::from_secs(4)
        );
        assert_eq!(
            retry_after_delay(&reqwest::header::HeaderMap::new(), Duration::from_secs(2)),
            Duration::from_secs(2)
        );
    }

    #[test]
    fn display_line_matches_claim_page_shape() {
        let signal = ExternalSignal {
            claim_id: Uuid::nil(),
            benchmark_name: Some("FinanceBench".into()),
            benchmark_kind: Some("public_benchmark".into()),
            benchmark_urls: None,
            secondary_benchmarks: None,
            github_stars: Some(2100),
            github_repo: Some("patronus-ai/financebench".into()),
            arxiv_id: None,
            citation_count: Some(140),
            citation_source: Some("semantic_scholar".into()),
            hf_downloads: None,
            hf_likes: None,
            mentions: vec![],
            external_signal_score: Some(0.4),
            rationale: None,
            provider: None,
            model: None,
            trajectory_pointer: None,
            cost_usd: None,
            cost_field: None,
            cost_dollars: None,
            stop_reason: None,
            status: "complete".into(),
            error: None,
            enriched_at: None,
        };
        assert_eq!(
            display_line(&signal),
            "Based on FinanceBench (★ 2.1k on GitHub · cited 140×)"
        );
    }
}
