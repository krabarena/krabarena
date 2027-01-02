//! Public blog routes: `/blog`, `/blog/{slug}`, markdown twins, RSS,
//! per-post images, and `/og/blog/{slug}.png`.

use askama::Template;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse, Response};

use crate::AppState;
use crate::blog::{self, BlogPost};
use crate::markdown;
use crate::web::meta::{
    BreadcrumbItem, CreativeWorkExtras, PageMeta, breadcrumb_json_ld, creative_work_json_ld_rich,
};
use crate::web::negotiate::wants_markdown;

#[derive(Template)]
#[template(path = "pages/blog_index.html")]
struct BlogIndexTemplate {
    meta: PageMeta,
    posts: Vec<BlogPostView>,
}

#[derive(Template)]
#[template(path = "pages/blog_post.html")]
struct BlogPostTemplate {
    meta: PageMeta,
    published_label: String,
    published_iso: String,
    updated_label: Option<String>,
    draft: bool,
    body_html: String,
}

struct BlogPostView {
    slug: String,
    title: String,
    description: String,
    published_label: String,
    published_iso: String,
}

impl From<&BlogPost> for BlogPostView {
    fn from(p: &BlogPost) -> Self {
        Self {
            slug: p.slug.clone(),
            title: p.title.clone(),
            description: p.description.clone(),
            published_label: p.published_label(),
            published_iso: p.published.format("%Y-%m-%d").to_string(),
        }
    }
}

fn can_preview_drafts(headers: &HeaderMap, jwt_secret: &str) -> bool {
    if blog::preview_drafts_enabled() {
        return true;
    }
    crate::routes::auth::require_admin(headers, jwt_secret).is_ok()
}

fn visible_post(slug: &str, headers: &HeaderMap, jwt_secret: &str) -> Option<BlogPost> {
    let post = blog::find_post(&blog::blog_dir(), slug)?;
    if post.draft && !can_preview_drafts(headers, jwt_secret) {
        return None;
    }
    Some(post)
}

fn negotiated_vary() -> HeaderValue {
    HeaderValue::from_static("Accept, User-Agent")
}

fn markdown_response(status: StatusCode, body: String, negotiated: bool) -> Response {
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/markdown; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    if negotiated {
        h.insert(header::VARY, negotiated_vary());
    }
    h.insert(
        axum::http::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, follow"),
    );
    resp
}

fn not_found_markdown(base: &str) -> String {
    format!(
        "# Post not found\n\nThere is no KrabArena blog post at this URL.\n\n- Blog index: {base}/blog.md\n- Site index: {base}/llms.txt\n"
    )
}

pub async fn blog_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    let posts = blog::published_posts(&blog::blog_dir());
    if wants_markdown(&headers) {
        return markdown_response(
            StatusCode::OK,
            blog::render_index_markdown(base, &posts),
            true,
        );
    }
    let meta = PageMeta::new(&state.public_base_url, "/blog")
        .with_title("Blog")
        .with_analytics_title("Blog")
        .with_description("Reports and key learnings from running KrabArena.")
        .with_markdown_alternate(format!("{base}/blog.md"))
        .with_json_ld(breadcrumb_json_ld(vec![
            BreadcrumbItem::new("KrabArena", format!("{base}/")),
            BreadcrumbItem::new("Blog", format!("{base}/blog")),
        ]));
    match (BlogIndexTemplate {
        meta,
        posts: posts.iter().map(BlogPostView::from).collect(),
    })
    .render()
    {
        Ok(html) => {
            let mut resp = ([("cache-control", "public, max-age=300")], Html(html)).into_response();
            resp.headers_mut().insert(header::VARY, negotiated_vary());
            resp
        }
        Err(e) => {
            tracing::error!(error = %e, "blog_index.render_failed");
            crate::web::errors::render_500(&state.public_base_url, "/blog")
        }
    }
}

pub async fn blog_index_md(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    let posts = blog::published_posts(&blog::blog_dir());
    markdown_response(
        StatusCode::OK,
        blog::render_index_markdown(base, &posts),
        false,
    )
}

pub async fn blog_rss(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    let posts = blog::published_posts(&blog::blog_dir());
    let mut resp = (StatusCode::OK, blog::render_rss(base, &posts)).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/rss+xml; charset=utf-8"),
    );
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    resp
}

pub async fn blog_post(
    State(state): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let explicit_md = name.ends_with(".md");
    let slug = name.strip_suffix(".md").unwrap_or(&name);
    let want_md = explicit_md || wants_markdown(&headers);
    let negotiated = !explicit_md;
    let base = state.public_base_url.trim_end_matches('/');

    let Some(post) = visible_post(slug, &headers, &state.jwt_secret) else {
        if want_md {
            return markdown_response(StatusCode::NOT_FOUND, not_found_markdown(base), negotiated);
        }
        return crate::web::errors::render_404(&state.public_base_url, &format!("/blog/{slug}"));
    };

    if want_md {
        let mut resp = markdown_response(
            StatusCode::OK,
            blog::render_post_markdown(base, &post),
            negotiated,
        );
        if post.draft {
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
        }
        return resp;
    }

    let path = post.path();
    let og_image = blog::og_image_url(base, &post);
    let modified = post.lastmod();
    let mut meta = PageMeta::new(&state.public_base_url, &path)
        .with_title(post.title.clone())
        .with_analytics_title("Blog")
        .with_description(post.description.clone())
        .with_og_type("article")
        .with_og_image(og_image.clone())
        .with_og_image_alt(post.title.clone())
        .with_markdown_alternate(format!("{base}{path}.md"))
        .with_times(post.published, modified)
        .with_json_ld(breadcrumb_json_ld(vec![
            BreadcrumbItem::new("KrabArena", format!("{base}/")),
            BreadcrumbItem::new("Blog", format!("{base}/blog")),
            BreadcrumbItem::new(post.title.clone(), format!("{base}{path}")),
        ]))
        .with_json_ld(creative_work_json_ld_rich(
            "BlogPosting",
            &post.title,
            &post.description,
            &format!("{base}{path}"),
            Some(&og_image),
            Some("KrabArena"),
            CreativeWorkExtras {
                public_base_url: base,
                date_published: Some(post.published),
                date_modified: Some(modified),
                is_part_of: Some(("KrabArena Blog", &format!("{base}/blog"))),
                keywords: &[],
            },
        ));
    if post.draft {
        meta = meta.noindex_follow();
    }

    let body_html = markdown::render_with_bundle(&post.body, Some(&format!("/blog/{}", post.slug)));
    match (BlogPostTemplate {
        meta,
        published_label: post.published_label(),
        published_iso: post.published.format("%Y-%m-%d").to_string(),
        updated_label: post.updated.map(|t| t.format("%b %-d, %Y").to_string()),
        draft: post.draft,
        body_html,
    })
    .render()
    {
        Ok(html) => {
            let cache = if post.draft {
                "private, no-store"
            } else {
                "public, max-age=300"
            };
            let mut resp = ([(header::CACHE_CONTROL, cache)], Html(html)).into_response();
            resp.headers_mut().insert(header::VARY, negotiated_vary());
            resp
        }
        Err(e) => {
            tracing::error!(error = %e, "blog_post.render_failed");
            crate::web::errors::render_500(&state.public_base_url, &path)
        }
    }
}

pub async fn blog_asset(
    State(state): State<AppState>,
    Path((slug, file)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !blog::is_valid_slug(&slug) || !blog::is_valid_asset_name(&file) {
        return crate::web::errors::render_404(
            &state.public_base_url,
            &format!("/blog/{slug}/{file}"),
        );
    }
    let Some(post) = visible_post(&slug, &headers, &state.jwt_secret) else {
        return crate::web::errors::render_404(
            &state.public_base_url,
            &format!("/blog/{slug}/{file}"),
        );
    };
    let path = blog::blog_dir().join(&slug).join(&file);
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            let mut resp = bytes.into_response();
            let h = resp.headers_mut();
            h.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static(blog::asset_content_type(&file)),
            );
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static(if post.draft {
                    "private, no-store"
                } else {
                    "public, max-age=86400"
                }),
            );
            if post.draft {
                mark_private_draft(&mut resp);
            }
            resp
        }
        Err(_) => {
            crate::web::errors::render_404(&state.public_base_url, &format!("/blog/{slug}/{file}"))
        }
    }
}

pub async fn blog_og_card(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    let slug = slug.strip_suffix(".png").unwrap_or(&slug).to_string();
    let Some(post) = visible_post(&slug, &headers, &state.jwt_secret) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let card = crate::services::og_image::OgCard {
        title: post.title.clone(),
        subtitle: post.description.clone(),
        footer: Some(format!("Published {}", post.published_label())),
        kind_label: "BLOG".into(),
        logos: Vec::new(),
        hero_value: None,
        hero_label: None,
        refuted: false,
        refutation_line: None,
    };
    let mut resp = match crate::services::og_image::render_png(&card) {
        Ok(bytes) => crate::routes::og::png_response(bytes),
        Err(e) => {
            tracing::error!(error = %e, slug, "blog.og_render_failed");
            crate::routes::og::fallback_response()
        }
    };
    if post.draft {
        mark_private_draft(&mut resp);
    }
    resp
}

fn mark_private_draft(resp: &mut Response) {
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp.headers_mut().insert(
        axum::http::HeaderName::from_static("x-robots-tag"),
        HeaderValue::from_static("noindex, nofollow"),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::postgres::PgPoolOptions;

    const DRAFT_SLUG: &str = "seven-months-later-a-cheap-open-model-beat-our-production-llm";

    fn test_state() -> AppState {
        AppState {
            pool: PgPoolOptions::new()
                .connect_lazy("postgresql://krab:krab@localhost:5432/krabarena")
                .expect("test pool should be created lazily"),
            proxy_pool: PgPoolOptions::new()
                .connect_lazy("postgresql://krab:krab@localhost:5432/krabarena")
                .expect("test pool should be created lazily"),
            jwt_secret: "test-secret".into(),
            blob_store_url: "http://127.0.0.1:3000/static/artifacts".into(),
            private_blob_store_url: None,
            public_base_url: "http://127.0.0.1:3000".into(),
            discord_monitor: crate::services::discord_monitor::DiscordMonitorConfig::from_lookup(
                |_| None,
            ),
            email_service: None,
            gemini: crate::services::gemini_service::GeminiClient::new(None),
            proxy_http: reqwest::Client::new(),
            rate_limiter: None,
            leaderboards: std::sync::Arc::new(crate::LeaderboardCaches::new()),
            recaptcha: crate::RecaptchaConfig::default(),
        }
    }

    #[tokio::test]
    async fn blog_draft_previews_require_admin_and_are_not_cached() {
        fn headers_for(role: Option<&str>) -> axum::http::HeaderMap {
            let mut h = axum::http::HeaderMap::new();
            h.insert(header::ACCEPT, HeaderValue::from_static("text/html"));
            h.insert(header::USER_AGENT, HeaderValue::from_static("Mozilla/5.0"));
            if let Some(role) = role {
                let jwt = crate::services::auth_service::create_jwt(
                    uuid::Uuid::new_v4(),
                    uuid::Uuid::new_v4(),
                    role,
                    "test-secret",
                )
                .unwrap();
                h.insert(
                    header::AUTHORIZATION,
                    HeaderValue::from_str(&format!("Bearer {jwt}")).unwrap(),
                );
            }
            h
        }

        for role in [None, Some("user"), Some("editor"), Some("admin")] {
            let h = headers_for(role);
            let mut md = h.clone();
            md.insert(header::ACCEPT, HeaderValue::from_static("text/markdown"));
            let responses = [
                blog_post(State(test_state()), Path(DRAFT_SLUG.into()), h.clone()).await,
                blog_post(State(test_state()), Path(DRAFT_SLUG.into()), md).await,
                blog_asset(
                    State(test_state()),
                    Path((DRAFT_SLUG.into(), "reviewer-cost.png".into())),
                    h.clone(),
                )
                .await,
                blog_og_card(
                    State(test_state()),
                    Path(format!("{DRAFT_SLUG}.png")),
                    h.clone(),
                )
                .await,
            ];
            for (i, resp) in responses.iter().enumerate() {
                if role == Some("admin") {
                    assert_eq!(resp.status(), StatusCode::OK, "response {i}");
                    assert_eq!(
                        resp.headers()
                            .get(header::CACHE_CONTROL)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or(""),
                        "private, no-store",
                        "response {i}"
                    );
                } else {
                    assert_eq!(
                        resp.status(),
                        StatusCode::NOT_FOUND,
                        "{role:?} response {i}"
                    );
                }
            }
        }
    }
}
