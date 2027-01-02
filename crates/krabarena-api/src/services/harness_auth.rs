//! Google-signed OIDC ID tokens for calling the agent harness on Modal.
//!
//! On Cloud Run the metadata server mints an ID token for the runtime
//! service account. No shared secret is needed; the harness verifies the
//! signature, audience and caller email. Tokens are never logged.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use tokio::sync::Mutex;

const METADATA_IDENTITY_PATH: &str =
    "/computeMetadata/v1/instance/service-accounts/default/identity";
#[cfg(not(test))]
const DEFAULT_METADATA_BASE: &str = "http://metadata.google.internal";
/// Google ID tokens live 1 hour; refresh well before expiry.
const TOKEN_TTL: Duration = Duration::from_secs(50 * 60);
const METADATA_TIMEOUT: Duration = Duration::from_secs(3);

struct Cached {
    audience: String,
    token: String,
    fetched_at: Instant,
}

fn cache() -> &'static Mutex<Option<Cached>> {
    static CACHE: OnceLock<Mutex<Option<Cached>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn metadata_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(METADATA_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
}

fn metadata_base() -> String {
    #[cfg(test)]
    {
        test_metadata_base().unwrap_or_else(|| "http://127.0.0.1:1".to_string())
    }
    #[cfg(not(test))]
    std::env::var("GCE_METADATA_HOST")
        .ok()
        .map(|h| h.trim().trim_end_matches('/').to_string())
        .filter(|h| !h.is_empty())
        .map(|h| {
            if h.starts_with("http://") || h.starts_with("https://") {
                h
            } else {
                format!("http://{h}")
            }
        })
        .unwrap_or_else(|| DEFAULT_METADATA_BASE.to_string())
}

#[cfg(test)]
fn test_metadata_override() -> &'static std::sync::Mutex<Option<String>> {
    static OVERRIDE: OnceLock<std::sync::Mutex<Option<String>>> = OnceLock::new();
    OVERRIDE.get_or_init(|| std::sync::Mutex::new(None))
}

#[cfg(test)]
fn test_metadata_base() -> Option<String> {
    test_metadata_override().lock().ok().and_then(|g| g.clone())
}

/// Point metadata fetches at a mock server. Tests only.
#[cfg(test)]
pub fn set_test_metadata_base(base: Option<String>) {
    if let Ok(mut guard) = test_metadata_override().lock() {
        *guard = base;
    }
}

/// Audience for the harness: `REVIEW_HARNESS_AUDIENCE` if set, otherwise
/// the origin of `REVIEW_HARNESS_URL` (scheme://host[:port], path dropped).
pub fn harness_audience(harness_url: &str) -> String {
    harness_audience_from(
        harness_url,
        std::env::var("REVIEW_HARNESS_AUDIENCE").ok().as_deref(),
    )
}

pub fn harness_audience_from(harness_url: &str, explicit: Option<&str>) -> String {
    if let Some(aud) = explicit {
        let aud = aud.trim().trim_end_matches('/').to_string();
        if !aud.is_empty() {
            return aud;
        }
    }
    match reqwest::Url::parse(harness_url) {
        Ok(u) => u.origin().ascii_serialization(),
        Err(_) => harness_url
            .trim_end_matches("/run")
            .trim_end_matches('/')
            .to_string(),
    }
}

/// Returns a cached ID token for `audience`, minting a new one from the
/// metadata server when there is none or it is older than 50 minutes.
/// Fails off Cloud Run (no metadata server), e.g. local dev and unit tests.
pub async fn id_token(audience: &str) -> Result<String, String> {
    let mut guard = cache().lock().await;
    if let Some(c) = guard.as_ref()
        && c.audience == audience
        && c.fetched_at.elapsed() < TOKEN_TTL
    {
        return Ok(c.token.clone());
    }
    let url = format!("{}{METADATA_IDENTITY_PATH}", metadata_base());
    let resp = metadata_client()
        .get(&url)
        .header("Metadata-Flavor", "Google")
        .query(&[("audience", audience), ("format", "full")])
        .send()
        .await
        .map_err(|e| format!("metadata identity request failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("metadata identity returned {}", resp.status()));
    }
    let token = resp
        .text()
        .await
        .map_err(|e| format!("metadata identity body: {e}"))?
        .trim()
        .to_string();
    if token.is_empty() {
        return Err("metadata identity returned an empty token".into());
    }
    *guard = Some(Cached {
        audience: audience.to_string(),
        token: token.clone(),
        fetched_at: Instant::now(),
    });
    Ok(token)
}

/// Drop the cached token (call after the harness answers 401, then retry once).
pub async fn invalidate() {
    *cache().lock().await = None;
}

#[cfg(test)]
pub fn test_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn audience_strips_run_path() {
        assert_eq!(
            harness_audience_from(
                "https://andrey-13573--krabarena-agent-harness-fastapi-app.us-east.modal.run/run",
                None
            ),
            "https://andrey-13573--krabarena-agent-harness-fastapi-app.us-east.modal.run"
        );
    }

    #[test]
    fn explicit_audience_wins() {
        assert_eq!(
            harness_audience_from("https://harness.test/run", Some("https://aud.test/")),
            "https://aud.test"
        );
    }

    #[tokio::test]
    async fn metadata_token_is_cached() {
        let _guard = test_lock().lock().await;
        invalidate().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(METADATA_IDENTITY_PATH))
            .and(header("Metadata-Flavor", "Google"))
            .and(query_param("audience", "https://harness.test"))
            .and(query_param("format", "full"))
            .respond_with(ResponseTemplate::new(200).set_body_string("google-id-token"))
            .expect(1)
            .mount(&server)
            .await;
        set_test_metadata_base(Some(server.uri()));
        let first = id_token("https://harness.test").await.unwrap();
        let second = id_token("https://harness.test").await.unwrap();
        assert_eq!(first, "google-id-token");
        assert_eq!(second, "google-id-token");
        set_test_metadata_base(None);
        invalidate().await;
    }

    #[tokio::test]
    async fn metadata_failure_does_not_include_a_token() {
        let _guard = test_lock().lock().await;
        invalidate().await;
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(METADATA_IDENTITY_PATH))
            .respond_with(ResponseTemplate::new(503).set_body_string("nope"))
            .mount(&server)
            .await;
        set_test_metadata_base(Some(server.uri()));
        let err = id_token("https://harness.test").await.unwrap_err();
        assert!(err.contains("503"), "{err}");
        assert!(!err.contains("google-id-token"));
        set_test_metadata_base(None);
        invalidate().await;
    }
}
