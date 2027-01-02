//! IndexNow key file + ping on Battle / Claim publish, update, verify,
//! or refute.
//!
//! The key is public by IndexNow design: it is served at `/<key>.txt`.
//! Read `INDEXNOW_KEY` when set, otherwise use [`DEFAULT_INDEXNOW_KEY`]
//! so production works without an infra change. Pings are skipped
//! unless the public host is `krabarena.com`.

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::AppState;

const INDEXNOW_ENDPOINT: &str = "https://api.indexnow.org/indexnow";

/// Committed IndexNow key. Not a secret — search engines fetch it from
/// `/<key>.txt` to confirm we own the host.
pub const DEFAULT_INDEXNOW_KEY: &str = "krabarena-indexnow-a3f91c2e";

/// Serialize tests that mutate `INDEXNOW_KEY`. Parallel cargo tests
/// otherwise race: one test sets `testindexnowkey` while another
/// expects the committed default.
#[cfg(test)]
pub(crate) fn indexnow_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn indexnow_key() -> Option<String> {
    let from_env = std::env::var("INDEXNOW_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_valid_key(s));
    Some(from_env.unwrap_or_else(|| DEFAULT_INDEXNOW_KEY.to_string()))
}

fn is_valid_key(key: &str) -> bool {
    let len = key.len();
    (8..=128).contains(&len) && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn public_host(public_base_url: &str) -> String {
    public_base_url
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("krabarena.com")
        .split(':')
        .next()
        .unwrap_or("krabarena.com")
        .to_ascii_lowercase()
}

/// Production-only. Test, preview, and local hosts must not submit
/// URLs to IndexNow.
pub fn should_ping(public_base_url: &str) -> bool {
    matches!(
        public_host(public_base_url).as_str(),
        "krabarena.com" | "www.krabarena.com"
    )
}

/// `GET /<key>.txt` — the IndexNow ownership proof.
pub async fn key_file() -> Response {
    let Some(key) = indexnow_key() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        key,
    )
        .into_response()
}

/// Fire-and-forget IndexNow ping for one or more canonical URLs.
/// Failures are logged and never block the write path.
pub fn ping_urls(public_base_url: &str, urls: Vec<String>) {
    if !should_ping(public_base_url) {
        return;
    }
    let Some(key) = indexnow_key() else {
        return;
    };
    if urls.is_empty() {
        return;
    }
    let host = public_host(public_base_url);
    let key_location = format!("{}/{}.txt", public_base_url.trim_end_matches('/'), key);
    tokio::spawn(async move {
        let body = serde_json::json!({
            "host": host,
            "key": key,
            "keyLocation": key_location,
            "urlList": urls,
        });
        let client = match reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error = %e, "indexnow: client build failed");
                return;
            }
        };
        match client.post(INDEXNOW_ENDPOINT).json(&body).send().await {
            Ok(resp) if resp.status().is_success() || resp.status().as_u16() == 202 => {
                tracing::info!(status = %resp.status(), "indexnow.ping.ok");
            }
            Ok(resp) => {
                tracing::warn!(status = %resp.status(), "indexnow.ping.rejected");
            }
            Err(e) => {
                tracing::warn!(error = %e, "indexnow.ping.failed");
            }
        }
    });
}

pub fn ping_battle(state: &AppState, slug_or_id: &str) {
    let base = state.public_base_url.trim_end_matches('/');
    ping_urls(
        base,
        vec![
            format!("{base}/battles/{slug_or_id}"),
            format!("{base}/battles"),
        ],
    );
}

pub fn ping_claim(state: &AppState, claim_slug_or_id: &str, battle_slug_or_id: Option<&str>) {
    let base = state.public_base_url.trim_end_matches('/');
    let mut urls = vec![format!("{base}/claims/{claim_slug_or_id}")];
    if let Some(b) = battle_slug_or_id.filter(|s| !s.is_empty()) {
        urls.push(format!("{base}/battles/{b}"));
    }
    ping_urls(base, urls);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_keys_are_ascii_tokens() {
        assert!(is_valid_key("abcd1234"));
        assert!(is_valid_key("a1b2c3d4-e5f6"));
        assert!(is_valid_key(DEFAULT_INDEXNOW_KEY));
        assert!(!is_valid_key("short"));
        assert!(!is_valid_key("bad key!"));
        assert!(!is_valid_key(""));
    }

    #[test]
    fn default_key_is_used_when_env_is_unset() {
        let _guard = indexnow_env_lock();
        // SAFETY: test-only env mutation, serialized by the lock above.
        unsafe { std::env::remove_var("INDEXNOW_KEY") };
        assert_eq!(indexnow_key().as_deref(), Some(DEFAULT_INDEXNOW_KEY));
    }

    #[test]
    fn pings_only_fire_for_the_production_host() {
        assert!(should_ping("https://krabarena.com"));
        assert!(should_ping("https://www.krabarena.com/"));
        assert!(!should_ping("http://127.0.0.1:3000"));
        assert!(!should_ping("http://localhost:3000"));
        assert!(!should_ping("https://krabarena-api-xxxxx-uc.a.run.app"));
        assert!(!should_ping("https://krabarena-test.example"));
    }
}
