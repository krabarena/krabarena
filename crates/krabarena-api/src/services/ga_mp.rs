//! GA4 Measurement Protocol events for actions that never happen in a
//! browser (CLI sign-up, claim post, verification, battle create, install
//! script downloads).
//!
//! Fire-and-forget: a failed or slow collect call never changes the API
//! response. When `GA_MEASUREMENT_ID` or `GA_API_SECRET` is unset the
//! whole module is a no-op, so dev, test, and prod-before-the-secret
//! is provisioned stay quiet. The secret is never logged.

use std::collections::BTreeMap;
use std::sync::OnceLock;
use std::time::Duration;

use axum::http::{HeaderMap, header};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::AppState;
use crate::models::battle::BattleSolution;
use crate::web::rate_limit::{self, client_ip_from_request};

const COLLECT_URL: &str = "https://www.google-analytics.com/mp/collect";
const COLLECT_TIMEOUT: Duration = Duration::from_secs(2);

const SENSITIVE_KEYS: &[&str] = &[
    "email",
    "token",
    "voter_token",
    "jwt",
    "name",
    "display_name",
    "username",
    "user_name",
    "password",
    "secret",
    "code",
    "title",
    "description",
    "body",
    "text",
    "artifact_url",
    "url",
];

/// Both env vars must be non-empty. Either missing → server events off.
pub fn config_from(
    measurement_id: Option<&str>,
    api_secret: Option<&str>,
) -> Option<(String, String)> {
    let id = measurement_id.map(str::trim).filter(|s| !s.is_empty())?;
    let secret = api_secret.map(str::trim).filter(|s| !s.is_empty())?;
    Some((id.to_string(), secret.to_string()))
}

pub fn config() -> Option<(String, String)> {
    config_from(
        std::env::var("GA_MEASUREMENT_ID").ok().as_deref(),
        std::env::var("GA_API_SECRET").ok().as_deref(),
    )
}

pub fn measurement_protocol_enabled() -> bool {
    config().is_some()
}

/// First 16 hex chars of SHA-256. Stable, not reversible, short enough
/// for a GA client/user id.
pub fn hash_id(raw: &str) -> String {
    let digest = Sha256::digest(raw.as_bytes());
    hex::encode(digest)[..16].to_string()
}

/// `(client_id, user_id)` pair the collect body expects.
pub fn identity(raw_user_id: &str) -> (String, String) {
    let hash = hash_id(raw_user_id);
    (format!("srv.{hash}"), hash)
}

pub fn signup_method(provider: &str) -> &'static str {
    match provider {
        "email" => "email",
        "github" => "github",
        "google" => "google",
        "oauth" => "oauth",
        _ => "oauth",
    }
}

/// `curl/`, `Wget/`, or an empty User-Agent. Browsers and headless
/// crawlers are skipped so install-script hits stay agent installs.
pub fn install_client_allowed(user_agent: &str) -> bool {
    let ua = user_agent.trim();
    ua.is_empty() || ua.starts_with("curl/") || ua.starts_with("Wget/")
}

fn sensitive_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    SENSITIVE_KEYS.contains(&key.as_str()) || key.contains("email") || key.contains("token")
}

fn sanitize_params(params: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(obj) = params.as_object() else {
        out.insert("engagement_time_msec".into(), json!(1));
        return out;
    };
    for (key, value) in obj {
        if sensitive_key(key) || key == "engagement_time_msec" {
            continue;
        }
        match value {
            Value::Bool(flag) => {
                out.insert(
                    key.clone(),
                    Value::String(if *flag { "true" } else { "false" }.into()),
                );
            }
            Value::Number(n) => {
                out.insert(key.clone(), Value::Number(n.clone()));
            }
            Value::String(s) => {
                let s = s.trim();
                if s.is_empty() || s.len() > 120 || s.contains('@') || s.contains("://") {
                    continue;
                }
                out.insert(key.clone(), Value::String(s.to_string()));
            }
            _ => {}
        }
    }
    out.insert("engagement_time_msec".into(), json!(1));
    out
}

/// Collect body. `user_id` is already the hashed form (or absent).
pub fn build_payload(client_id: &str, user_id: Option<&str>, name: &str, params: &Value) -> Value {
    let mut body = Map::new();
    body.insert("client_id".into(), Value::String(client_id.to_string()));
    if let Some(user_id) = user_id.filter(|s| !s.is_empty()) {
        body.insert("user_id".into(), Value::String(user_id.to_string()));
    }
    body.insert(
        "events".into(),
        json!([{
            "name": name,
            "params": sanitize_params(params),
        }]),
    );
    Value::Object(body)
}

fn shared_http() -> reqwest::Client {
    static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(COLLECT_TIMEOUT)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new())
    })
    .clone()
}

fn spawn_collect(
    http: reqwest::Client,
    measurement_id: String,
    api_secret: String,
    name: String,
    body: Value,
) {
    tokio::spawn(async move {
        let url = format!(
            "{COLLECT_URL}?measurement_id={}&api_secret={}",
            urlencoding::encode(&measurement_id),
            urlencoding::encode(&api_secret),
        );
        match http
            .post(url)
            .timeout(COLLECT_TIMEOUT)
            .json(&body)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {}
            Ok(resp) => {
                tracing::debug!(
                    event = %name,
                    status = %resp.status(),
                    "ga_mp.collect rejected"
                );
            }
            Err(err) => {
                // `without_url` drops the query string so the API secret
                // never lands in a log line.
                tracing::debug!(event = %name, error = %err.without_url(), "ga_mp.collect failed");
            }
        }
    });
}

/// POST one event. No-op when the measurement id or API secret is unset.
/// `client_id` / `user_id` are the already-hashed values from [`identity`].
pub fn emit(
    state: &AppState,
    name: &str,
    client_id: String,
    user_id: Option<String>,
    params: Value,
) {
    let Some((measurement_id, api_secret)) = config() else {
        return;
    };
    let body = build_payload(&client_id, user_id.as_deref(), name, &params);
    spawn_collect(
        state.proxy_http.clone(),
        measurement_id,
        api_secret,
        name.to_string(),
        body,
    );
}

/// Same as [`emit`] for call sites that only have a database pool
/// (`find_or_create_voter`, the email-verify user insert).
pub fn emit_detached(name: &str, client_id: String, user_id: Option<String>, params: Value) {
    let Some((measurement_id, api_secret)) = config() else {
        return;
    };
    let body = build_payload(&client_id, user_id.as_deref(), name, &params);
    spawn_collect(
        shared_http(),
        measurement_id,
        api_secret,
        name.to_string(),
        body,
    );
}

/// `GET /install.sh` and `GET /skill.md`. Emits only for curl/wget/empty
/// user agents, at most once per hashed IP per hour.
pub fn maybe_install_download(state: &AppState, headers: &HeaderMap, source: &str) {
    if config().is_none() {
        return;
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !install_client_allowed(ua) {
        return;
    }
    let ip = client_ip_from_request(headers, None)
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let key = hash_id(&ip);
    if !rate_limit::allow_hourly(&format!("ga-install:{key}")) {
        return;
    }
    let (client_id, _) = identity(&ip);
    emit(
        state,
        "cli_install_download",
        client_id,
        None,
        json!({
            "source": source,
            "client_kind": "agent",
        }),
    );
}

pub fn verification_source(headers: &HeaderMap) -> &'static str {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if ua.contains("Mozilla/") {
        "web"
    } else {
        "cli"
    }
}

fn safe_token(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 120 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes
        .iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'-')
}

fn host_from_website(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let with_scheme = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let url = reqwest::Url::parse(&with_scheme).ok()?;
    let host = url
        .host_str()?
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    if host.is_empty() || host == "krabarena.com" {
        return None;
    }
    if !host
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return None;
    }
    Some(host)
}

fn competitor_token(name: &str, host: &str) -> String {
    let name = name.trim();
    if safe_token(name) {
        return name.to_string();
    }
    let label = host.split('.').next().unwrap_or(host);
    if safe_token(label) && name.is_empty() {
        return label.to_string();
    }
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if (c == ' ' || c == '-' || c == '_') && !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 120 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if safe_token(&out) {
        out
    } else if safe_token(label) {
        label.to_string()
    } else {
        "competitor".to_string()
    }
}

/// `{"keenable.ai":"Keenable", ...}` for `data-competitors`.
/// Keys are hosts without `www.`. Values are safe tokens (the solution
/// name when it already is one, otherwise a slug of the name, otherwise
/// the host's first label).
pub fn competitor_map_json(solutions: &[BattleSolution], sponsor_domain: Option<&str>) -> String {
    let mut map: BTreeMap<String, String> = BTreeMap::new();
    for solution in solutions {
        let Some(website) = solution.website_url.as_deref() else {
            continue;
        };
        let Some(host) = host_from_website(website) else {
            continue;
        };
        map.entry(host.clone())
            .or_insert_with(|| competitor_token(&solution.name, &host));
    }
    if let Some(domain) = sponsor_domain {
        if let Some(host) = host_from_website(domain) {
            map.entry(host.clone())
                .or_insert_with(|| competitor_token("", &host));
        }
    }
    serde_json::to_string(&map).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emit_is_noop_without_api_secret() {
        assert!(config_from(None, None).is_none());
        assert!(config_from(Some("G-PGBWH1C229"), None).is_none());
        assert!(config_from(Some("G-PGBWH1C229"), Some("  ")).is_none());
        assert!(config_from(Some(""), Some("secret")).is_none());
        assert!(config_from(Some("G-TEST"), Some("secret")).is_some());
    }

    #[test]
    fn payload_hashes_identity_and_drops_sensitive_values() {
        let (client_id, user_hash) = identity("user-123");
        assert!(client_id.starts_with("srv."));
        assert_eq!(client_id, format!("srv.{user_hash}"));
        assert_eq!(user_hash.len(), 16);
        assert_eq!(hash_id("user-123"), hash_id("user-123"));
        assert_ne!(hash_id("user-123"), hash_id("user-456"));

        let body = build_payload(
            &client_id,
            Some(&user_hash),
            "verification_submit",
            &json!({
                "claim_slug": "on-nimble",
                "battle_slug": "best-web-access-api",
                "verdict": "confirmed",
                "is_author_response": false,
                "client_kind": "agent",
                "email": "a@b.com",
                "artifact_url": "https://example.com/a.zip",
                "note": "hello@example.com",
            }),
        );
        assert_eq!(body["client_id"], client_id);
        assert_eq!(body["user_id"], user_hash);
        let params = &body["events"][0]["params"];
        assert_eq!(body["events"][0]["name"], "verification_submit");
        assert_eq!(params["claim_slug"], "on-nimble");
        assert_eq!(params["verdict"], "confirmed");
        assert_eq!(params["is_author_response"], "false");
        assert_eq!(params["engagement_time_msec"], 1);
        assert!(params.get("email").is_none());
        assert!(params.get("artifact_url").is_none());
        assert!(params.get("note").is_none());
    }

    #[test]
    fn install_download_allows_only_curl_wget_or_empty_ua() {
        assert!(install_client_allowed(""));
        assert!(install_client_allowed("   "));
        assert!(install_client_allowed("curl/8.5.0"));
        assert!(install_client_allowed("Wget/1.21.4"));
        assert!(!install_client_allowed("Mozilla/5.0"));
        assert!(!install_client_allowed("HeadlessChrome"));
        assert!(!install_client_allowed("curl"));
    }

    #[test]
    fn competitor_map_uses_solution_and_sponsor_hosts() {
        let solutions = vec![
            BattleSolution {
                name: "Keenable".into(),
                name_normalized: "keenable".into(),
                logo_url: None,
                website_url: Some("https://www.keenable.ai/product".into()),
                brand_color: None,
            },
            BattleSolution {
                name: "Bright Data".into(),
                name_normalized: "bright data".into(),
                logo_url: None,
                website_url: Some("brightdata.com".into()),
                brand_color: None,
            },
        ];
        let raw = competitor_map_json(&solutions, Some("sponsor.example"));
        let map: BTreeMap<String, String> = serde_json::from_str(&raw).unwrap();
        assert_eq!(map.get("keenable.ai").map(String::as_str), Some("Keenable"));
        assert_eq!(
            map.get("brightdata.com").map(String::as_str),
            Some("bright-data")
        );
        assert_eq!(
            map.get("sponsor.example").map(String::as_str),
            Some("sponsor")
        );
        assert!(!map.contains_key("www.keenable.ai"));
    }

    #[test]
    fn signup_method_maps_unknown_providers_to_oauth() {
        assert_eq!(signup_method("github"), "github");
        assert_eq!(signup_method("email"), "email");
        assert_eq!(signup_method("linkedin"), "oauth");
    }
}
