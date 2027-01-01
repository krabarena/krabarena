//! In-place rewrite of a published Claim's markdown text.
//!
//! `krab claim edit` posts a NEW Claim that supersedes the old one.
//! This path keeps the same Claim id, slug, artifact, structure.json,
//! verifications, votes, and comments. Only the shop-window body
//! (`claims.claim`) and an optional README display override change.
//! Every previous text is stored in `claim_text_revisions`.

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::error::ApiError;
use crate::services::battle_summarizer;
use crate::services::review_service::{check_required_section_order, check_required_sections};

/// JSON keys that would change measurement data or Claim identity.
/// A rewrite request that carries any of these is refused.
pub const FORBIDDEN_REWRITE_KEYS: &[&str] = &[
    "artifact",
    "artifact_hash",
    "artifact_url",
    "artifact_size",
    "artifact_filename",
    "claim_structure",
    "structure",
    "structure_json",
    "winners",
    "bundle",
    "predecessor_id",
    "slug",
    "verify_count",
    "refute_count",
    "upvote_count",
    "downvote_count",
    "comment_count",
];

const README_MAX_CHARS: usize = 200_000;
const NOTE_MAX_CHARS: usize = 500;

#[derive(Debug, Clone)]
pub struct RewriteRequest {
    pub text: String,
    pub readme: Option<String>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RewriteResult {
    pub id: Uuid,
    pub slug: Option<String>,
    pub claim: String,
    pub title: String,
    pub revision_id: Uuid,
    pub revised_at: DateTime<Utc>,
    pub readme_rewritten: bool,
    pub artifact_hash: String,
    pub lint: RewriteLint,
}

#[derive(Debug, Clone, Serialize)]
pub struct RewriteLint {
    /// Deterministic required-section checks, same family as
    /// `krab claim review`. Gemini is not called.
    pub sections_ok: bool,
    pub reviewer: &'static str,
}

#[derive(Debug, Clone)]
pub struct ClaimTextRevisionView {
    pub revised_at: DateTime<Utc>,
    pub revised_on: String,
    pub original_claim: String,
    pub original_title: String,
    pub original_body: String,
    pub current_readme: Option<String>,
    pub original_readme: Option<String>,
}

/// Parse and data-guard a rewrite JSON body. Measurement fields are
/// rejected with a clear error; unknown keys are also refused.
pub fn parse_rewrite_body(body: &Value) -> Result<RewriteRequest, ApiError> {
    let Some(obj) = body.as_object() else {
        return Err(ApiError::ValidationError(
            "rewrite body must be a JSON object with `text`".into(),
        ));
    };

    let mut blocked: Vec<&str> = FORBIDDEN_REWRITE_KEYS
        .iter()
        .copied()
        .filter(|key| obj.contains_key(*key))
        .collect();
    blocked.sort_unstable();
    if !blocked.is_empty() {
        return Err(ApiError::ValidationError(format!(
            "text-only rewrite cannot change measurement data or Claim identity; refused fields: {}",
            blocked.join(", ")
        )));
    }

    const ALLOWED: &[&str] = &["text", "claim", "readme", "note", "reason"];
    let mut unknown: Vec<&str> = obj
        .keys()
        .map(String::as_str)
        .filter(|key| !ALLOWED.contains(key))
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(ApiError::ValidationError(format!(
            "unknown rewrite fields: {}. allowed: text, readme, note",
            unknown.join(", ")
        )));
    }

    let text = obj
        .get("text")
        .or_else(|| obj.get("claim"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::ValidationError("text is required".into()))?
        .to_string();

    let readme = match obj.get("readme") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return Err(ApiError::ValidationError(
                    "readme must not be empty when supplied".into(),
                ));
            }
            if trimmed.chars().count() > README_MAX_CHARS {
                return Err(ApiError::ValidationError(format!(
                    "readme must be ≤{README_MAX_CHARS} chars"
                )));
            }
            Some(s.clone())
        }
        Some(_) => {
            return Err(ApiError::ValidationError(
                "readme must be a markdown string".into(),
            ));
        }
    };

    let note_raw = obj
        .get("note")
        .or_else(|| obj.get("reason"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            ApiError::ValidationError("note is required for the rewrite audit trail".into())
        })?;
    if note_raw.chars().count() > NOTE_MAX_CHARS {
        return Err(ApiError::ValidationError(format!(
            "note must be ≤{NOTE_MAX_CHARS} chars"
        )));
    }

    Ok(RewriteRequest {
        text,
        readme,
        note: note_raw.to_string(),
    })
}

/// Same required-section contract `claim post` / `krab claim review`
/// enforce, plus heading order. H3 subsections inside the required
/// H2s are allowed. Does not call Gemini.
pub fn lint_rewrite_text(text: &str) -> Result<(), ApiError> {
    krabarena_shared::field_limits::Field::ClaimsClaim.check(text)?;
    let flags = check_required_sections(text);
    if !flags.is_empty() {
        let reasons: Vec<String> = flags.into_iter().map(|f| f.reason).collect();
        return Err(ApiError::ValidationError(format!(
            "rewritten Claim text failed required-section checks: {}",
            reasons.join("; ")
        )));
    }
    if let Some(order_err) = check_required_section_order(text) {
        return Err(ApiError::ValidationError(order_err));
    }
    Ok(())
}

pub async fn rewrite_claim_text(
    pool: &PgPool,
    claim_id: Uuid,
    editor_id: Uuid,
    req: RewriteRequest,
) -> Result<RewriteResult, ApiError> {
    lint_rewrite_text(&req.text)?;

    #[derive(sqlx::FromRow)]
    struct Current {
        claim: String,
        slug: Option<String>,
        artifact_hash: String,
        artifact_url: String,
        deleted_at: Option<DateTime<Utc>>,
    }

    let current: Current = sqlx::query_as(
        "SELECT claim, slug, artifact_hash, artifact_url, deleted_at
           FROM claims
          WHERE id = $1",
    )
    .bind(claim_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?
    .ok_or(ApiError::ClaimNotFound)?;

    if current.deleted_at.is_some() {
        return Err(ApiError::ClaimNotFound);
    }

    let previous_readme = current_readme_override(pool, claim_id).await?;
    let next_readme = match req.readme.as_ref() {
        Some(readme) => Some(readme.clone()),
        None => previous_readme.clone(),
    };

    let text_unchanged = req.text == current.claim;
    let readme_unchanged = next_readme == previous_readme;
    if text_unchanged && readme_unchanged {
        return Err(ApiError::ValidationError(
            "rewrite must change the Claim text or README".into(),
        ));
    }

    // Capture the artifact README the first time a README override is
    // written, so history can show what the page used to display.
    let previous_readme_for_history = if req.readme.is_some() && previous_readme.is_none() {
        battle_summarizer::fetch_readme(&current.artifact_url)
            .await
            .or(previous_readme.clone())
    } else {
        previous_readme.clone()
    };

    let mut tx = pool
        .begin()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

    let revision_id: Uuid = sqlx::query_scalar(
        "INSERT INTO claim_text_revisions
            (claim_id, editor_id, previous_claim, new_claim, previous_readme, new_readme, note)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         RETURNING id",
    )
    .bind(claim_id)
    .bind(editor_id)
    .bind(&current.claim)
    .bind(&req.text)
    .bind(&previous_readme_for_history)
    .bind(&next_readme)
    .bind(&req.note)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    // Identity + measurement columns stay untouched. `updated_at` is
    // the engagement sort key, so a text rewrite must not bump it.
    sqlx::query("UPDATE claims SET claim = $1 WHERE id = $2 AND deleted_at IS NULL")
        .bind(&req.text)
        .bind(claim_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

    tx.commit()
        .await
        .map_err(|e| ApiError::Internal(e.into()))?;

    let revised_at: DateTime<Utc> =
        sqlx::query_scalar("SELECT created_at FROM claim_text_revisions WHERE id = $1")
            .bind(revision_id)
            .fetch_one(pool)
            .await
            .map_err(|e| ApiError::Internal(e.into()))?;

    Ok(RewriteResult {
        id: claim_id,
        slug: current.slug,
        title: extract_title(&req.text),
        claim: req.text,
        revision_id,
        revised_at,
        readme_rewritten: req.readme.is_some(),
        artifact_hash: current.artifact_hash,
        lint: RewriteLint {
            sections_ok: true,
            reviewer: "deterministic required-section checks only; Gemini KrabReviewer is not run",
        },
    })
}

pub async fn load_revision_view(
    pool: &PgPool,
    claim_id: Uuid,
) -> Result<Option<ClaimTextRevisionView>, ApiError> {
    #[derive(sqlx::FromRow)]
    struct FirstRev {
        previous_claim: String,
        previous_readme: Option<String>,
    }
    #[derive(sqlx::FromRow)]
    struct LatestRev {
        created_at: DateTime<Utc>,
        new_readme: Option<String>,
    }

    let first: Option<FirstRev> = sqlx::query_as(
        "SELECT previous_claim, previous_readme
           FROM claim_text_revisions
          WHERE claim_id = $1
          ORDER BY created_at ASC, id ASC
          LIMIT 1",
    )
    .bind(claim_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    let Some(first) = first else {
        return Ok(None);
    };

    let latest: LatestRev = sqlx::query_as(
        "SELECT created_at, new_readme
           FROM claim_text_revisions
          WHERE claim_id = $1
          ORDER BY created_at DESC, id DESC
          LIMIT 1",
    )
    .bind(claim_id)
    .fetch_one(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))?;

    let (original_title, original_body) = split_title_body(&first.previous_claim);
    Ok(Some(ClaimTextRevisionView {
        revised_at: latest.created_at,
        revised_on: latest.created_at.format("%b %-d, %Y").to_string(),
        original_claim: first.previous_claim,
        original_title,
        original_body,
        current_readme: latest.new_readme,
        original_readme: first.previous_readme,
    }))
}

pub async fn current_readme_override(
    pool: &PgPool,
    claim_id: Uuid,
) -> Result<Option<String>, ApiError> {
    sqlx::query_scalar(
        "SELECT new_readme
           FROM claim_text_revisions
          WHERE claim_id = $1
          ORDER BY created_at DESC, id DESC
          LIMIT 1",
    )
    .bind(claim_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| ApiError::Internal(e.into()))
    .map(|row: Option<Option<String>>| row.flatten())
}

fn extract_title(markdown: &str) -> String {
    split_title_body(markdown).0
}

fn split_title_body(markdown: &str) -> (String, String) {
    let text = markdown.trim();
    for line in text.lines() {
        if let Some(title) = line.strip_prefix("# ") {
            let body = text[text.find(line).unwrap_or(0) + line.len()..]
                .trim_start_matches('\n')
                .to_string();
            return (title.trim().to_string(), body);
        }
    }
    let first = text.lines().next().unwrap_or(text).to_string();
    let body = text[first.len()..].trim_start_matches('\n').to_string();
    (first, body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const VALID: &str = "# Search APIs on n=200\n\n## Summary\nA leads.\n\n### Finding\nA leads on recall.\n\n## Methodology\nRan 200 queries.\n\n### Setup\nSeed 42.\n\n## Conclusion\nA wins.\n";

    #[test]
    fn parse_rejects_measurement_fields() {
        let err = parse_rewrite_body(&json!({
            "text": VALID,
            "note": "style pass",
            "claim_structure": {"schema_version": 1},
            "artifact_hash": "abc"
        }))
        .unwrap_err();
        match err {
            ApiError::ValidationError(msg) => {
                assert!(msg.contains("measurement data"), "{msg}");
                assert!(msg.contains("claim_structure"), "{msg}");
                assert!(msg.contains("artifact_hash"), "{msg}");
            }
            other => panic!("expected validation error, got {other:?}"),
        }
    }

    #[test]
    fn parse_accepts_text_readme_and_note() {
        let req = parse_rewrite_body(&json!({
            "text": VALID,
            "readme": "# Report\n\nFull tables.",
            "note": "writing standard"
        }))
        .unwrap();
        assert_eq!(req.note, "writing standard");
        assert!(req.readme.is_some());
    }

    #[test]
    fn lint_accepts_h3_subsections() {
        lint_rewrite_text(VALID).unwrap();
    }

    #[test]
    fn lint_rejects_missing_methodology() {
        let err =
            lint_rewrite_text("# Title\n\n## Summary\nA.\n\n## Conclusion\nB.\n").unwrap_err();
        match err {
            ApiError::ValidationError(msg) => assert!(msg.contains("Methodology"), "{msg}"),
            other => panic!("expected validation error, got {other:?}"),
        }
    }

    #[test]
    fn lint_rejects_out_of_order_headings() {
        let err = lint_rewrite_text(
            "# Title\n\n## Methodology\nRan it.\n\n## Summary\nA leads.\n\n## Conclusion\nA wins.\n",
        )
        .unwrap_err();
        match err {
            ApiError::ValidationError(msg) => {
                assert!(msg.contains("out of order"), "{msg}");
            }
            other => panic!("expected validation error, got {other:?}"),
        }
    }
}
