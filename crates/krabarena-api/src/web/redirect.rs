//! 301-redirect legacy `krabarena.org` traffic to `krabarena.com`.
//!
//! The apex canonical flipped on 2026-05-22 (see CHANGELOG 0.10.0).
//! `.org` lives on permanently as a 301 source so the installer
//! one-liner, existing OAuth redirect URIs, prior blog posts, and
//! Mailgun unsubscribe links keep working without breaking SEO.
//!
//! The middleware is registered near the outermost edge of
//! `build_router` (just inside `web::security_headers`, which wraps it
//! so even the 308 carries hardening headers) so it short-circuits
//! before any handler matches a path. Subdomains other than `www`
//! (e.g. `mg.krabarena.org`, Mailgun's CNAME) don't terminate on this
//! LB and never reach this code.

use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};

pub async fn redirect_org_to_com(req: Request, next: Next) -> Response {
    if let Some(target) = legacy_target(req.headers().get(header::HOST)) {
        let path_and_query = req
            .uri()
            .path_and_query()
            .map(|pq| pq.as_str())
            .unwrap_or("/");
        let location = format!("https://{}{}", target, path_and_query);
        return Redirect::permanent(&location).into_response();
    }
    next.run(req).await
}

/// 301 trailing-slash HTML URLs to the canonical no-slash form, and
/// send `www` / explicit `:443` hosts to `https://krabarena.com`
/// without a port. HTTP→HTTPS with `:443` in Location is issued by
/// Google Frontend before the request reaches this process; this
/// middleware covers every request that does arrive here.
pub async fn canonical_url_redirect(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let query = req.uri().query();
    if let Some(location) = trailing_slash_target(path, query) {
        return moved_permanently(&location);
    }
    if let Some(location) = canonical_host_target(
        req.headers().get(header::HOST),
        req.headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok()),
        path,
        query,
    ) {
        return moved_permanently(&location);
    }
    next.run(req).await
}

fn moved_permanently(location: &str) -> Response {
    let mut resp = StatusCode::MOVED_PERMANENTLY.into_response();
    if let Ok(v) = axum::http::HeaderValue::from_str(location) {
        resp.headers_mut().insert(header::LOCATION, v);
    }
    resp
}

fn trailing_slash_target(path: &str, query: Option<&str>) -> Option<String> {
    if path.len() <= 1 || !path.ends_with('/') {
        return None;
    }
    // Only canonicalise public Battle / Claim URLs. Other trailing-slash
    // routes (`/docs/api/`, `/zoo/`, `/static/demo/`) keep their own
    // handlers.
    // `/claims/` has no index page (`/claims` 404s), so only the
    // `/battles` index and slug/UUID detail URLs are canonicalised.
    let canonical = path == "/battles/"
        || path.starts_with("/battles/")
        || (path.starts_with("/claims/") && path != "/claims/");
    if !canonical {
        return None;
    }
    let trimmed = path.trim_end_matches('/');
    Some(match query {
        Some(q) if !q.is_empty() => format!("{trimmed}?{q}"),
        _ => trimmed.to_string(),
    })
}

fn canonical_host_target(
    host_header: Option<&axum::http::HeaderValue>,
    forwarded_proto: Option<&str>,
    path: &str,
    query: Option<&str>,
) -> Option<String> {
    let raw = host_header?.to_str().ok()?;
    let (host, port) = match raw.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
        _ => (raw, None),
    };
    let host = host.to_ascii_lowercase();
    let www = host == "www.krabarena.com" || host == "www.krabarena.org";
    let default_https_port = port == Some("443")
        && (host == "krabarena.com"
            || host == "www.krabarena.com"
            || host == "krabarena.org"
            || host == "www.krabarena.org");
    let http = forwarded_proto.is_some_and(|p| p.eq_ignore_ascii_case("http"))
        && (host == "krabarena.com" || host == "www.krabarena.com");
    if !(www || default_https_port || http) {
        return None;
    }
    let path_and_query = match query {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.to_string(),
    };
    Some(format!("https://krabarena.com{path_and_query}"))
}

fn legacy_target(host_header: Option<&axum::http::HeaderValue>) -> Option<&'static str> {
    let raw = host_header?.to_str().ok()?;
    let host = raw.split(':').next().unwrap_or(raw).to_ascii_lowercase();
    match host.as_str() {
        "krabarena.org" => Some("krabarena.com"),
        "www.krabarena.org" => Some("www.krabarena.com"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn h(s: &str) -> HeaderValue {
        HeaderValue::from_str(s).unwrap()
    }

    #[test]
    fn apex_org_redirects_to_com() {
        assert_eq!(
            legacy_target(Some(&h("krabarena.org"))),
            Some("krabarena.com")
        );
    }

    #[test]
    fn www_org_redirects_to_www_com() {
        assert_eq!(
            legacy_target(Some(&h("www.krabarena.org"))),
            Some("www.krabarena.com")
        );
    }

    #[test]
    fn host_with_port_still_matches() {
        assert_eq!(
            legacy_target(Some(&h("krabarena.org:443"))),
            Some("krabarena.com")
        );
    }

    #[test]
    fn mixed_case_host_matches() {
        assert_eq!(
            legacy_target(Some(&h("Krabarena.ORG"))),
            Some("krabarena.com")
        );
    }

    #[test]
    fn com_host_passes_through() {
        assert_eq!(legacy_target(Some(&h("krabarena.com"))), None);
        assert_eq!(legacy_target(Some(&h("www.krabarena.com"))), None);
    }

    #[test]
    fn unknown_subdomain_passes_through() {
        // mg.krabarena.org is Mailgun's MX/CNAME — doesn't terminate on this LB.
        assert_eq!(legacy_target(Some(&h("mg.krabarena.org"))), None);
        assert_eq!(legacy_target(Some(&h("api.krabarena.org"))), None);
    }

    #[test]
    fn missing_host_passes_through() {
        assert_eq!(legacy_target(None), None);
    }

    #[test]
    fn trailing_slash_redirects_to_canonical_path() {
        assert_eq!(
            trailing_slash_target("/battles/foo/", None).as_deref(),
            Some("/battles/foo")
        );
        assert_eq!(
            trailing_slash_target("/claims/bar/", Some("utm=1")).as_deref(),
            Some("/claims/bar?utm=1")
        );
        assert_eq!(trailing_slash_target("/", None), None);
        assert_eq!(trailing_slash_target("/battles/foo", None), None);
        assert_eq!(trailing_slash_target("/static/demo/", None), None);
        assert_eq!(trailing_slash_target("/docs/api/", None), None);
        assert_eq!(
            trailing_slash_target("/battles/", None).as_deref(),
            Some("/battles")
        );
        assert_eq!(trailing_slash_target("/claims/", None), None);
        // Canonical no-slash URLs must not redirect again.
        assert_eq!(trailing_slash_target("/battles", None), None);
        assert_eq!(trailing_slash_target("/claims/bar", None), None);
    }

    #[test]
    fn www_and_port_443_redirect_without_port() {
        assert_eq!(
            canonical_host_target(Some(&h("www.krabarena.com")), None, "/battles/x", None)
                .as_deref(),
            Some("https://krabarena.com/battles/x")
        );
        assert_eq!(
            canonical_host_target(Some(&h("krabarena.com:443")), None, "/", None).as_deref(),
            Some("https://krabarena.com/")
        );
        assert_eq!(
            canonical_host_target(Some(&h("krabarena.com")), Some("http"), "/about", None)
                .as_deref(),
            Some("https://krabarena.com/about")
        );
        assert_eq!(
            canonical_host_target(Some(&h("krabarena.com")), Some("https"), "/", None),
            None
        );
        assert_eq!(
            canonical_host_target(Some(&h("localhost:3000")), None, "/", None),
            None
        );
    }

    /// Full middleware exercise — drives a request through a
    /// minimal router that has `redirect_org_to_com` attached and
    /// asserts the response carries the right status + Location.
    ///
    /// Pins the response code to **308** (PERMANENT_REDIRECT). This
    /// is what `Redirect::permanent()` actually emits per RFC 7538
    /// (not 301). The `redirect_e2e` tests against live prod assert
    /// the same thing — together they catch both client-visible
    /// changes (axum upgrades that alter the default code) and
    /// server-side behaviour drift.
    #[tokio::test]
    async fn middleware_emits_308_with_location_for_legacy_org() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode, header};
        use axum::routing::get;
        use axum::{Router, middleware};
        use tower::util::ServiceExt;

        let app = Router::new()
            .route("/whatever", get(|| async { "should not reach" }))
            .layer(middleware::from_fn(redirect_org_to_com));

        let req = Request::builder()
            .uri("/whatever?cb=1")
            .header(header::HOST, "krabarena.org")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            resp.headers().get(header::LOCATION).unwrap(),
            "https://krabarena.com/whatever?cb=1"
        );
    }

    #[tokio::test]
    async fn middleware_passes_through_com_host() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode, header};
        use axum::routing::get;
        use axum::{Router, middleware};
        use tower::util::ServiceExt;

        let app = Router::new()
            .route("/whatever", get(|| async { "served" }))
            .layer(middleware::from_fn(redirect_org_to_com));

        let req = Request::builder()
            .uri("/whatever")
            .header(header::HOST, "krabarena.com")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
    }
}
