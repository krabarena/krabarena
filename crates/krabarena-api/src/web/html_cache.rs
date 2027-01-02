//! In-process HTML cache for anonymous GETs of the public crawl surfaces.
//!
//! Home, `/battles`, Battle pages and Claim pages each do several Neon
//! round-trips and, on a Battle with a long proxy history, a heavy
//! aggregate. The rendered bytes are identical for every anonymous
//! viewer, so a short-TTL memo turns repeat hits into a memory copy.
//! Writes (Claim / Battle / verify / proxy) drop the cache so the next
//! GET rebuilds from the database.
//!
//! Cached HTML stores a nonce placeholder. Each response still gets a
//! fresh CSP nonce from `security_headers`, rewritten into the body on
//! the way out.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;

use crate::web::cookies;
use crate::web::negotiate::wants_markdown;
use crate::web::security_headers;

/// How long a cached anonymous page stays warm without a write.
/// Temperature chips and "3h ago" labels drift with the clock, so the
/// TTL stays short even when nothing was written.
const TTL: Duration = Duration::from_secs(30);
/// Cap so a crawler walking every slug cannot pin unbounded HTML in RAM.
const MAX_ENTRIES: usize = 256;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// Stand-in for the per-response CSP nonce inside a cached body.
pub const NONCE_PLACEHOLDER: &str = "__KRAB_CSP_NONCE__";

const CACHE_CONTROL: &str = "public, max-age=0, s-maxage=30, stale-while-revalidate=120";
const PRIVATE_CACHE_CONTROL: &str = "private, no-store";

#[derive(Clone)]
struct CachedPage {
    stored_at: Instant,
    status: StatusCode,
    content_type: HeaderValue,
    vary: Option<HeaderValue>,
    body: Vec<u8>,
}

struct HtmlCache {
    inner: Mutex<HashMap<String, CachedPage>>,
}

impl HtmlCache {
    fn new() -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
        }
    }

    fn get(&self, key: &str) -> Option<CachedPage> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match guard.get(key) {
            Some(entry) if entry.stored_at.elapsed() < TTL => Some(entry.clone()),
            Some(_) => {
                guard.remove(key);
                None
            }
            None => None,
        }
    }

    fn put(&self, key: String, page: CachedPage) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= MAX_ENTRIES && !guard.contains_key(&key) {
            if let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, v)| v.stored_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest);
            }
        }
        guard.insert(key, page);
    }

    fn clear(&self) {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

fn cache() -> &'static HtmlCache {
    static CACHE: OnceLock<HtmlCache> = OnceLock::new();
    CACHE.get_or_init(HtmlCache::new)
}

/// Drop every cached anonymous page. Called from write paths and from
/// the middleware on mutating requests.
pub fn invalidate_all() {
    cache().clear();
}

/// True for the anonymous crawl surfaces this cache covers.
pub fn is_cacheable_path(path: &str) -> bool {
    if path == "/" || path == "/battles" || path == "/battles.md" {
        return true;
    }
    if let Some(rest) = path.strip_prefix("/battles/") {
        return !rest.is_empty() && !rest.contains('/');
    }
    if path == "/claims/standalone" {
        return false;
    }
    if let Some(rest) = path.strip_prefix("/claims/") {
        return !rest.is_empty() && !rest.contains('/');
    }
    false
}

fn is_anonymous(headers: &HeaderMap) -> bool {
    if headers.get(header::AUTHORIZATION).is_some() {
        return false;
    }
    if headers.get("x-krabarena-token").is_some() {
        return false;
    }
    cookies::get_cookie(headers, cookies::SESSION).is_none()
}

fn cache_key(path: &str, query: Option<&str>, headers: &HeaderMap) -> String {
    let repr = if wants_markdown(headers) {
        "md"
    } else {
        "html"
    };
    let hx = headers
        .get("hx-request")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    format!("{path}?{}|{repr}|hx={hx}", query.unwrap_or(""))
}

fn stamp_public_cache(resp: &mut Response) {
    if resp.status().is_success() {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(CACHE_CONTROL),
        );
    }
}

fn stamp_private_cache(resp: &mut Response) {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(PRIVATE_CACHE_CONTROL),
    );
}

fn rewrite_nonce(body: &[u8], from: &str, to: &str) -> Vec<u8> {
    if from.is_empty() || from == to {
        return body.to_vec();
    }
    let text = String::from_utf8_lossy(body);
    if !text.contains(from) {
        return body.to_vec();
    }
    text.replace(from, to).into_bytes()
}

fn cached_response(page: CachedPage) -> Response {
    let nonce = security_headers::current_nonce().unwrap_or_default();
    let body = rewrite_nonce(&page.body, NONCE_PLACEHOLDER, &nonce);
    let mut resp = Response::new(Body::from(body));
    *resp.status_mut() = page.status;
    let headers = resp.headers_mut();
    headers.insert(header::CONTENT_TYPE, page.content_type);
    if let Some(vary) = page.vary {
        headers.insert(header::VARY, vary);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(CACHE_CONTROL),
    );
    headers.insert("x-krab-cache", HeaderValue::from_static("hit"));
    resp
}

/// Serve cached anonymous HTML when warm; otherwise render, store, and
/// stamp Cache-Control. Mutating requests and proxy calls drop the cache
/// before the handler runs so a following GET cannot see pre-write HTML.
pub async fn layer(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(str::to_string);
    let headers = req.headers().clone();

    let mutating = !matches!(method, Method::GET | Method::HEAD);
    let proxy_call = path.contains("/proxy/");
    if mutating || proxy_call {
        invalidate_all();
        crate::services::proxy_service::invalidate_all_proxy_info();
    }

    let cacheable = method == Method::GET
        && is_cacheable_path(&path)
        && is_anonymous(&headers)
        && headers.get("hx-request").is_none();

    if cacheable {
        let key = cache_key(&path, query.as_deref(), &headers);
        if let Some(page) = cache().get(&key) {
            crate::server_timing::record("html_cache", Instant::now());
            return cached_response(page);
        }

        let response = next.run(req).await;
        return store_and_stamp(key, response).await;
    }

    let mut response = next.run(req).await;
    if is_cacheable_path(&path) {
        stamp_private_cache(&mut response);
    }
    response
}

async fn store_and_stamp(key: String, response: Response) -> Response {
    let (parts, body) = response.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(b) => b,
        Err(_) => {
            return Response::from_parts(parts, Body::empty());
        }
    };

    let mut response = Response::from_parts(parts, Body::from(bytes.clone()));
    if response.status().is_success() {
        stamp_public_cache(&mut response);
        response
            .headers_mut()
            .insert("x-krab-cache", HeaderValue::from_static("miss"));

        if let Some(content_type) = response.headers().get(header::CONTENT_TYPE).cloned() {
            let nonce = security_headers::current_nonce().unwrap_or_default();
            let stored_body = if nonce.is_empty() {
                bytes.to_vec()
            } else {
                rewrite_nonce(&bytes, &nonce, NONCE_PLACEHOLDER)
            };
            cache().put(
                key,
                CachedPage {
                    stored_at: Instant::now(),
                    status: response.status(),
                    content_type,
                    vary: response.headers().get(header::VARY).cloned(),
                    body: stored_body,
                },
            );
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn cacheable_paths_are_the_crawl_surfaces() {
        assert!(is_cacheable_path("/"));
        assert!(is_cacheable_path("/battles"));
        assert!(is_cacheable_path("/battles.md"));
        assert!(is_cacheable_path(
            "/battles/what-is-the-best-web-access-api"
        ));
        assert!(is_cacheable_path("/battles/foo.md"));
        assert!(is_cacheable_path("/claims/some-claim"));
        assert!(!is_cacheable_path("/claims/standalone"));
        assert!(!is_cacheable_path("/agents"));
        assert!(!is_cacheable_path("/v1/battles"));
        assert!(!is_cacheable_path("/battles/foo/claims"));
        // OG cards and vendor badges set their own Cache-Control and
        // must not be frozen in the anonymous HTML memo.
        assert!(!is_cacheable_path("/og/battle/foo.png"));
        assert!(!is_cacheable_path("/og/claim/foo.png"));
        assert!(!is_cacheable_path("/og/compare/exa-vs-tavily.png"));
        assert!(!is_cacheable_path("/badge/battle/foo/exa.svg"));
    }

    #[test]
    fn nonce_rewrite_keeps_share_bar_og_and_badge_markup() {
        // Cached Battle HTML stores a nonce placeholder. Rewriting the
        // nonce on the way out must leave share / OG / badge URLs alone
        // — those values are page data, not per-request secrets.
        let rendered = concat!(
            r#"<meta property="og:image" content="https://krabarena.com/og/battle/web-access.png">"#,
            r#"<script type="application/ld+json" nonce="abc123">{}</script>"#,
            r#"<section data-share-bar>"#,
            r#"<a href="https://x.com/intent/post?text=Web%20IQ%20leads&amp;url=https%3A%2F%2Fkrabarena.com%2Fbattles%2Fweb-access">Share on X</a>"#,
            r#"<img src="/badge/battle/web-access/exa.svg" alt="Exa KrabArena badge">"#,
            r#"<pre>[![Exa](https://krabarena.com/badge/battle/web-access/exa.svg)](https://krabarena.com/battles/web-access)</pre>"#,
            r#"</section>"#,
        );
        let stored = rewrite_nonce(rendered.as_bytes(), "abc123", NONCE_PLACEHOLDER);
        let served = rewrite_nonce(&stored, NONCE_PLACEHOLDER, "fresh-nonce");
        let html = std::str::from_utf8(&served).unwrap();
        assert!(html.contains(r#"nonce="fresh-nonce""#));
        assert!(!html.contains("abc123"));
        assert!(!html.contains(NONCE_PLACEHOLDER));
        assert!(html.contains("https://krabarena.com/og/battle/web-access.png"));
        assert!(html.contains("https://x.com/intent/post?text=Web%20IQ%20leads"));
        assert!(html.contains("/badge/battle/web-access/exa.svg"));
        assert!(html.contains("data-share-bar"));
    }

    #[test]
    fn nonce_placeholder_round_trip() {
        let rendered = br#"<script nonce="abc123">{}</script>"#;
        let stored = rewrite_nonce(rendered, "abc123", NONCE_PLACEHOLDER);
        let served = rewrite_nonce(&stored, NONCE_PLACEHOLDER, "fresh-nonce");
        assert_eq!(
            std::str::from_utf8(&served).unwrap(),
            r#"<script nonce="fresh-nonce">{}</script>"#
        );
    }

    #[test]
    fn session_cookie_skips_anonymous_cache() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("ka_session=tok; ka_device=dev"),
        );
        assert!(!is_anonymous(&headers));
        let mut anon = HeaderMap::new();
        anon.insert(header::COOKIE, HeaderValue::from_static("ka_device=dev"));
        assert!(is_anonymous(&anon));
    }
}
