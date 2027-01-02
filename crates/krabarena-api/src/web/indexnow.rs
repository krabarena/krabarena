//! IndexNow key file + ping on Battle / Claim publish or update.
//!
//! The key is read from `INDEXNOW_KEY` (never committed). When unset,
//! the key route 404s and pings are skipped. The key file is served at
//! `/<key>.txt` as required by the IndexNow protocol.

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::AppState;

const INDEXNOW_ENDPOINT: &str = "https://api.indexnow.org/indexnow";

pub fn indexnow_key() -> Option<String> {
    std::env::var("INDEXNOW_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| is_valid_key(s))
}

fn is_valid_key(key: &str) -> bool {
    let len = key.len();
    (8..=128).contains(&len) && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// `GET /<key>.txt` — the IndexNow ownership proof. The route is only
/// mounted when `INDEXNOW_KEY` is set.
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
    let Some(key) = indexnow_key() else {
        return;
    };
    if urls.is_empty() {
        return;
    }
    let host = public_base_url
        .trim_end_matches('/')
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .split('/')
        .next()
        .unwrap_or("krabarena.com")
        .split(':')
        .next()
        .unwrap_or("krabarena.com")
        .to_string();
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
        assert!(!is_valid_key("short"));
        assert!(!is_valid_key("bad key!"));
        assert!(!is_valid_key(""));
    }
}
