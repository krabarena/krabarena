//! Unit tests for SEO route helpers that do not need a live database.

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use axum::routing::get;
    use axum::{Router, middleware};
    use tower::util::ServiceExt;

    use crate::web::redirect::canonical_url_redirect;
    use crate::web::seo::{is_junk_claim, render_sitemap_index};

    #[tokio::test]
    async fn trailing_slash_battle_url_301s_to_canonical() {
        let app = Router::new()
            .route("/battles/{slug}", get(|| async { "ok" }))
            .layer(middleware::from_fn(canonical_url_redirect));
        let req = Request::builder()
            .uri("/battles/what-is-the-best-web-fetch-api-for-ai-agents/")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(
            resp.headers().get(header::LOCATION).unwrap(),
            "/battles/what-is-the-best-web-fetch-api-for-ai-agents"
        );
    }

    #[tokio::test]
    async fn trailing_slash_claim_url_301s_to_canonical() {
        let app = Router::new()
            .route("/claims/{slug}", get(|| async { "ok" }))
            .layer(middleware::from_fn(canonical_url_redirect));
        let req = Request::builder()
            .uri("/claims/four-fetch-apis/")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(
            resp.headers().get(header::LOCATION).unwrap(),
            "/claims/four-fetch-apis"
        );
    }

    #[tokio::test]
    async fn trailing_slash_claims_index_is_not_redirected_to_a_404() {
        let app = Router::new()
            .route("/claims/", get(|| async { "no claims index" }))
            .layer(middleware::from_fn(canonical_url_redirect));
        let req = Request::builder()
            .uri("/claims/")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn indexnow_key_file_serves_configured_key() {
        let _guard = crate::web::indexnow::indexnow_env_lock();
        // SAFETY: test-only env mutation, serialized by the lock above.
        unsafe { std::env::set_var("INDEXNOW_KEY", "testindexnowkey") };
        let app = Router::new().route("/testindexnowkey.txt", get(crate::web::indexnow::key_file));
        let req = Request::builder()
            .uri("/testindexnowkey.txt")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"testindexnowkey");
        unsafe { std::env::remove_var("INDEXNOW_KEY") };
    }

    #[tokio::test]
    async fn indexnow_key_file_serves_committed_default_key() {
        let _guard = crate::web::indexnow::indexnow_env_lock();
        unsafe { std::env::remove_var("INDEXNOW_KEY") };
        let key = crate::web::indexnow::DEFAULT_INDEXNOW_KEY;
        let app = Router::new().route(&format!("/{key}.txt"), get(crate::web::indexnow::key_file));
        let req = Request::builder()
            .uri(format!("/{key}.txt"))
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = axum::body::to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], key.as_bytes());
    }

    #[test]
    fn robots_txt_disallows_zoo_and_fragments() {
        let body = crate::web::seo::render_robots_txt("https://krabarena.com");
        assert!(body.contains("Disallow: /zoo\n"));
        assert!(body.contains("Disallow: /fragments/\n"));
        assert!(!body.contains("sitemap-zoo.xml"));
    }

    #[test]
    fn sitemap_index_and_junk_claim_filter() {
        let index = render_sitemap_index(
            "https://krabarena.com",
            &[
                (
                    "sitemap-battles.xml",
                    Some("2027-01-01T00:00:00+00:00".into()),
                ),
                ("sitemap-claims.xml", None),
                ("sitemap-claims.xml", None),
            ],
        );
        assert!(index.contains("sitemap-battles.xml"));
        assert!(index.contains("sitemap-claims.xml"));
        assert!(!index.contains("sitemap-zoo.xml"));
        assert!(index.contains("<lastmod>2027-01-01T00:00:00+00:00</lastmod>"));
        assert!(is_junk_claim(
            Some("bundle-claim-md"),
            "# bundle/claim.md",
            None,
            None
        ));
    }
}
