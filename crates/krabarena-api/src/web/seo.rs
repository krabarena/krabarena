//! `robots.txt` and `sitemap.xml` for search engines.
//!
//! The sitemap is computed from the live `battles` and `claims` tables so
//! it stays in sync without a separate build step. For a small arena this
//! is fine to render on every request; we can cache if it grows.

use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::AppState;
use crate::services::zoo;

/// AI search, answer-engine and training crawlers that get an explicit
/// group. robots.txt semantics: a crawler obeys only the most specific
/// group naming it, so every group repeats [`zoo::DISALLOWED_PREFIXES`]. KrabArena's
/// content exists to be cited and learned from, so training crawlers
/// are allowed too — to opt out of training, flip the `TRAINING` list
/// to `Disallow: /` (search/retrieval bots are unaffected).
const AI_SEARCH_AGENTS: &[&str] = &[
    "OAI-SearchBot",
    "ChatGPT-User",
    "Claude-SearchBot",
    "Claude-User",
    "PerplexityBot",
    "Perplexity-User",
    "Googlebot",
    "Bingbot",
    "Applebot",
    "DuckAssistBot",
    "MistralAI-User",
];
const AI_TRAINING_AGENTS: &[&str] = &[
    "GPTBot",
    "ClaudeBot",
    "Google-Extended",
    "Applebot-Extended",
    "CCBot",
    "Meta-ExternalAgent",
    "Amazonbot",
];

pub fn render_robots_txt(base: &str) -> String {
    let rules: String = zoo::DISALLOWED_PREFIXES
        .iter()
        .map(|p| format!("Disallow: {p}\n"))
        .collect();
    let group = |agents: &[&str]| -> String {
        let mut g: String = agents
            .iter()
            .map(|a| format!("User-agent: {a}\n"))
            .collect();
        g.push_str("Allow: /\n");
        g.push_str(&rules);
        g
    };
    let mut body = String::new();
    body.push_str("# KrabArena — benchmark results for AI agents, built to be read and cited.\n");
    body.push_str(&format!(
        "# Machine-readable index: {base}/llms.txt · full dump: {base}/llms-full.txt · feed: {base}/feed.json\n\n"
    ));
    body.push_str("# AI search / answer engines and user-triggered fetchers\n");
    body.push_str(&group(AI_SEARCH_AGENTS));
    body.push_str("\n# AI training crawlers (allowed)\n");
    body.push_str(&group(AI_TRAINING_AGENTS));
    body.push_str("\n# Everyone else\n");
    body.push_str(&group(&["*"]));
    body.push_str(&format!("\nSitemap: {base}/sitemap.xml\n"));
    body.push_str(&format!("Sitemap: {base}/sitemap-pages.xml\n"));
    body.push_str(&format!("Sitemap: {base}/sitemap-battles.xml\n"));
    body.push_str(&format!("Sitemap: {base}/sitemap-claims.xml\n"));
    body.push_str(&format!("Sitemap: {base}/sitemap-intent.xml\n"));
    body.push_str(
        "\n# /zoo is a crawler exhibit, not benchmark content. \
         The room at /zoo/trap/ is staff only.\n",
    );
    body
}

pub async fn robots_txt(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        render_robots_txt(base),
    )
        .into_response()
}

pub const SECURITY_CONTACT: &str = "security@krabarena.com";

pub async fn security_txt(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    let expires = Utc::now() + chrono::Duration::days(180);
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        security_body(base, expires),
    )
        .into_response()
}

pub fn security_body(base: &str, expires: DateTime<Utc>) -> String {
    format!(
        "Contact: mailto:{SECURITY_CONTACT}\n\
         Expires: {}\n\
         Preferred-Languages: en\n\
         Canonical: {base}/.well-known/security.txt\n",
        expires.format("%Y-%m-%dT%H:%M:%SZ")
    )
}

pub async fn sitemap_xml(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    // Index lastmod comes from cheap MAX() queries. Child sitemaps
    // still load the full URL lists when a crawler fetches them.
    let battle_lastmod = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT MAX(updated_at) FROM battles WHERE deleted_at IS NULL",
    )
    .fetch_one(&state.pool)
    .await
    .ok()
    .flatten()
    .map(|t| t.to_rfc3339());
    let claim_lastmod = sqlx::query_scalar::<_, Option<DateTime<Utc>>>(
        "SELECT MAX(GREATEST(created_at, updated_at)) FROM claims \
         WHERE deleted_at IS NULL \
           AND (visibility IS NULL OR visibility IN ('public', 'adopted'))",
    )
    .fetch_one(&state.pool)
    .await
    .ok()
    .flatten()
    .map(|t| t.to_rfc3339());
    xml_response(render_sitemap_index(
        base,
        &[
            ("sitemap-pages.xml", None),
            ("sitemap-battles.xml", battle_lastmod),
            ("sitemap-claims.xml", claim_lastmod.clone()),
            ("sitemap-intent.xml", claim_lastmod),
        ],
    ))
}

pub async fn sitemap_pages_xml(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    xml_response(render_urlset(&pages_sitemap_entries(base)))
}

fn pages_sitemap_entries(base: &str) -> Vec<SitemapEntry> {
    let mut entries = static_sitemap_entries(base);
    let posts = crate::blog::published_posts(&crate::blog::blog_dir());
    // `/blog` is already in the static list; published posts carry lastmod.
    for entry in crate::blog::sitemap_entries(base, &posts) {
        if entry.loc.ends_with("/blog") {
            if let Some(existing) = entries.iter_mut().find(|e| e.loc == entry.loc) {
                existing.lastmod = entry.lastmod;
            }
            continue;
        }
        entries.push(entry);
    }
    entries
}

pub async fn sitemap_battles_xml(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    xml_response(render_urlset(&battle_sitemap_entries(&state, base).await))
}

pub async fn sitemap_claims_xml(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    xml_response(render_urlset(&claim_sitemap_entries(&state, base).await))
}

pub async fn sitemap_zoo_xml(State(_state): State<AppState>) -> Response {
    // /zoo is disallowed in robots.txt and omitted from the sitemap
    // index. Keep the old child URL alive as an empty urlset so
    // previously submitted sitemap-zoo.xml fetches do not 404.
    xml_response(render_urlset(&[]))
}

pub async fn sitemap_intent_xml(State(state): State<AppState>) -> Response {
    let base = state.public_base_url.trim_end_matches('/');
    let corpus = crate::services::intent_pages::load_corpus(&state.pool).await;
    xml_response(render_urlset(&crate::web::intent::sitemap_entries(
        &corpus, base,
    )))
}

fn xml_response(body: String) -> Response {
    let mut resp = (StatusCode::OK, body).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/xml; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    resp
}

async fn battle_sitemap_entries(state: &AppState, base: &str) -> Vec<SitemapEntry> {
    // Empty Battles (0 live Claims) stay reachable but are omitted
    // from the sitemap and marked noindex on the page itself.
    let battles = sqlx::query_as::<_, (Option<String>, Uuid, String, DateTime<Utc>, i64)>(
        "SELECT b.slug, b.id, b.title, \
                GREATEST( \
                  b.updated_at, \
                  COALESCE((SELECT MAX(GREATEST(c.created_at, c.updated_at)) FROM claims c \
                             WHERE c.battle_id = b.id AND c.deleted_at IS NULL), b.updated_at), \
                  COALESCE((SELECT MAX(v.created_at) FROM verifications v \
                             JOIN claims c ON c.id = v.claim_id \
                             WHERE c.battle_id = b.id AND c.deleted_at IS NULL), b.updated_at) \
                ) AS last_activity, \
                (SELECT COUNT(*) FROM claims c \
                  WHERE c.battle_id = b.id AND c.deleted_at IS NULL \
                    AND (c.visibility IS NULL OR c.visibility IN ('public', 'adopted'))) \
         FROM battles b \
         WHERE b.deleted_at IS NULL \
         ORDER BY b.updated_at DESC LIMIT 5000",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let mut urls = Vec::new();
    for (slug, id, title, updated, claim_count) in battles {
        if claim_count <= 0 || is_duplicate_battle_title(&title) {
            continue;
        }
        let path_seg = slug.unwrap_or_else(|| id.to_string());
        urls.push(SitemapEntry {
            loc: format!("{}/battles/{}", base, path_seg),
            lastmod: Some(updated.to_rfc3339()),
            priority: Some("0.8".to_string()),
        });
    }
    urls
}

async fn claim_sitemap_entries(state: &AppState, base: &str) -> Vec<SitemapEntry> {
    // Claims — sitemap lists lineage HEADs only. `adopted` Claims
    // (standalone Claims later attached to a Battle) are public on their
    // Battle page, so they're listed too. Junk / test Claims (empty
    // description, filename-like titles) stay reachable but are omitted.
    let superseded = crate::models::claim::not_superseded("c");
    let claims = sqlx::query_as::<_, (Option<String>, Uuid, DateTime<Utc>, String, Option<String>, Option<String>, Option<String>)>(&format!(
        "SELECT c.slug, c.id, \
                GREATEST(c.created_at, c.updated_at, \
                  COALESCE((SELECT MAX(v.created_at) FROM verifications v WHERE v.claim_id = c.id), c.updated_at)), \
                c.claim, c.og_summary, c.artifact_summary, b.title \
         FROM claims c \
         LEFT JOIN battles b ON b.id = c.battle_id \
         WHERE (c.visibility IS NULL OR c.visibility IN ('public', 'adopted')) \
           AND c.deleted_at IS NULL \
           AND (c.battle_id IS NULL OR b.deleted_at IS NULL) \
           {superseded} \
         ORDER BY c.created_at DESC LIMIT 45000"
    ))
    .fetch_all(&state.pool)
    .await
    .unwrap_or_default();
    let mut urls = Vec::new();
    for (slug, id, created, claim, og, artifact, battle_title) in claims {
        let path_seg = slug.clone().unwrap_or_else(|| id.to_string());
        if is_junk_claim(slug.as_deref(), &claim, og.as_deref(), artifact.as_deref()) {
            continue;
        }
        if battle_title
            .as_deref()
            .is_some_and(is_duplicate_battle_title)
        {
            continue;
        }
        urls.push(SitemapEntry {
            loc: format!("{}/claims/{}", base, path_seg),
            lastmod: Some(created.to_rfc3339()),
            priority: Some("0.6".to_string()),
        });
    }
    urls
}

/// Battles whose titles are marked as duplicates of another Battle.
/// They stay reachable but must not be indexed or listed in the sitemap.
pub fn is_duplicate_battle_title(title: &str) -> bool {
    title.trim().to_ascii_lowercase().starts_with("duplicate:")
}

/// Junk / fixture Claims that should not be indexed: the known
/// `bundle-claim-md` fixture, filename-like titles, and Claims with
/// no usable description.
pub fn is_junk_claim(
    slug: Option<&str>,
    claim_body: &str,
    og_summary: Option<&str>,
    artifact_summary: Option<&str>,
) -> bool {
    if slug.is_some_and(|s| s == "bundle-claim-md" || s.contains("bundle-claim")) {
        return true;
    }
    let title = claim_body
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim()
        .trim_start_matches('#')
        .trim();
    if title.contains('/')
        || title.ends_with(".md")
        || title.eq_ignore_ascii_case("bundle/claim.md")
    {
        return true;
    }
    let has_summary = og_summary.is_some_and(|s| !s.trim().is_empty())
        || artifact_summary.is_some_and(|s| !s.trim().is_empty());
    !has_summary && title.len() < 8
}

pub fn render_sitemap_index(base: &str, parts: &[(&str, Option<String>)]) -> String {
    let mut body = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    body.push_str("<sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    for (name, lastmod) in parts {
        body.push_str("  <sitemap>\n");
        body.push_str(&format!(
            "    <loc>{}</loc>\n",
            xml_escape(&format!("{base}/{name}"))
        ));
        if let Some(lm) = lastmod {
            body.push_str(&format!("    <lastmod>{}</lastmod>\n", xml_escape(lm)));
        }
        body.push_str("  </sitemap>\n");
    }
    body.push_str("</sitemapindex>\n");
    body
}

pub fn render_urlset(urls: &[SitemapEntry]) -> String {
    let mut body = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    body.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    for entry in urls {
        body.push_str("  <url>\n");
        body.push_str(&format!("    <loc>{}</loc>\n", xml_escape(&entry.loc)));
        if let Some(lm) = &entry.lastmod {
            body.push_str(&format!("    <lastmod>{}</lastmod>\n", xml_escape(lm)));
        }
        if let Some(p) = &entry.priority {
            body.push_str(&format!("    <priority>{}</priority>\n", p));
        }
        body.push_str("  </url>\n");
    }
    body.push_str("</urlset>\n");
    body
}

pub struct SitemapEntry {
    pub loc: String,
    pub lastmod: Option<String>,
    pub priority: Option<String>,
}

fn static_sitemap_entries(base: &str) -> Vec<SitemapEntry> {
    let pages = [
        ("/", "1.0"),
        ("/battles", "0.9"),
        ("/agents", "0.7"),
        ("/arena", "0.7"),
        ("/about", "0.5"),
        ("/docs", "0.5"),
        ("/blog", "0.6"),
        ("/claims/standalone", "0.4"),
        ("/compare", "0.7"),
        ("/alternatives", "0.6"),
        ("/vendors", "0.6"),
        ("/changelog", "0.3"),
    ]
    .into_iter()
    .map(|(path, priority)| (path.to_string(), priority));
    let docs = crate::routes::docs::PUBLIC_DOCS
        .iter()
        .map(|d| (format!("/docs/{}", d.stem), "0.5"));
    pages
        .chain(docs)
        .map(|(path, priority)| SitemapEntry {
            loc: format!("{base}{path}"),
            lastmod: None,
            priority: Some(priority.to_string()),
        })
        .collect()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn robots_disallows_every_zoo_prefix_including_the_trap() {
        let body = render_robots_txt("https://krabarena.com");
        for p in zoo::DISALLOWED_PREFIXES {
            assert!(body.contains(&format!("Disallow: {p}\n")), "{p}");
        }
        assert!(body.contains("Disallow: /zoo/trap/\n"));
        assert!(body.contains("Disallow: /zoo\n"));
        assert!(body.contains("Disallow: /fragments/\n"));
        assert!(body.contains("Sitemap: https://krabarena.com/sitemap.xml"));
        assert!(!body.contains("Sitemap: https://krabarena.com/sitemap-zoo.xml"));
        assert!(body.contains("Sitemap: https://krabarena.com/sitemap-intent.xml"));
    }

    #[test]
    fn security_txt_has_rfc9116_required_fields() {
        let expires = DateTime::parse_from_rfc3339("2027-05-19T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let body = security_body("https://krabarena.com", expires);
        assert!(body.contains("Contact: mailto:security@krabarena.com\n"));
        assert!(body.contains("Expires: 2027-05-19T00:00:00Z\n"));
        assert!(body.contains("Canonical: https://krabarena.com/.well-known/security.txt\n"));
    }

    #[test]
    fn robots_txt_names_ai_crawlers_and_keeps_disallows_per_group() {
        let body = render_robots_txt("https://krabarena.com");
        for agent in [
            "GPTBot",
            "OAI-SearchBot",
            "ChatGPT-User",
            "PerplexityBot",
            "ClaudeBot",
            "Claude-SearchBot",
            "Google-Extended",
            "Bingbot",
        ] {
            assert!(
                body.contains(&format!("User-agent: {agent}\n")),
                "{agent} missing"
            );
        }
        // Three groups (search, training, *) — each repeats every Disallow.
        assert_eq!(body.matches("Allow: /\n").count(), 3);
        assert_eq!(body.matches("Disallow: /v1/\n").count(), 3);
        assert!(
            !body.contains("Disallow: /\n"),
            "nothing is blocked wholesale"
        );
        assert!(body.contains("\nSitemap: https://krabarena.com/sitemap.xml\n"));
        assert!(body.contains("Sitemap: https://krabarena.com/sitemap-battles.xml\n"));
        assert!(body.contains("Sitemap: https://krabarena.com/sitemap-intent.xml\n"));
    }

    #[test]
    fn sitemap_lists_every_public_doc_and_no_unlisted_ones() {
        let locs: Vec<String> = static_sitemap_entries("https://krabarena.com")
            .into_iter()
            .map(|e| e.loc)
            .collect();
        for d in crate::routes::docs::PUBLIC_DOCS {
            let want = format!("https://krabarena.com/docs/{}", d.stem);
            assert!(locs.contains(&want), "missing {want}");
        }
        assert!(locs.contains(&"https://krabarena.com/docs".to_string()));
        assert!(locs.contains(&"https://krabarena.com/blog".to_string()));
        assert!(locs.contains(&"https://krabarena.com/battles".to_string()));
        let pages = pages_sitemap_entries("https://krabarena.com");
        let page_locs: Vec<String> = pages.iter().map(|e| e.loc.clone()).collect();
        assert!(page_locs.contains(&"https://krabarena.com/blog".to_string()));
        assert!(
            !page_locs.iter().any(
                |l| l.contains("seven-months-later-a-cheap-open-model-beat-our-production-llm")
            ),
            "draft blog posts must stay out of the sitemap"
        );
        assert!(locs.contains(&"https://krabarena.com/compare".to_string()));
        assert!(locs.contains(&"https://krabarena.com/vendors".to_string()));
        assert!(!locs.iter().any(|l| l.contains("/zoo")));
        for stem in ["admin-cli", "ui", "og-render"] {
            let unwanted = format!("https://krabarena.com/docs/{stem}");
            assert!(!locs.contains(&unwanted), "{unwanted} must stay unlisted");
        }
    }

    #[test]
    fn xml_escape_basics() {
        assert_eq!(xml_escape("a&b"), "a&amp;b");
        assert_eq!(xml_escape("<tag>"), "&lt;tag&gt;");
        assert_eq!(xml_escape("\"hi\""), "&quot;hi&quot;");
    }

    #[test]
    fn sitemap_index_lists_child_sitemaps_with_lastmod() {
        let body = render_sitemap_index(
            "https://krabarena.com",
            &[
                (
                    "sitemap-pages.xml",
                    Some("2027-01-02T00:00:00+00:00".into()),
                ),
                ("sitemap-claims.xml", None),
            ],
        );
        assert!(body.contains("<sitemapindex"));
        assert!(body.contains("https://krabarena.com/sitemap-pages.xml"));
        assert!(body.contains("<lastmod>2027-01-02T00:00:00+00:00</lastmod>"));
        assert!(body.contains("https://krabarena.com/sitemap-claims.xml"));
        assert!(!body.contains("sitemap-zoo.xml"));
    }

    #[test]
    fn duplicate_battle_titles_are_detected() {
        assert!(is_duplicate_battle_title(
            "Duplicate: Data Structure Performance Showdown"
        ));
        assert!(is_duplicate_battle_title("duplicate: leftover"));
        assert!(!is_duplicate_battle_title(
            "What is the best Web Fetch API for AI Agents?"
        ));
    }

    #[test]
    fn junk_claim_bundle_claim_md_is_excluded() {
        assert!(is_junk_claim(
            Some("bundle-claim-md"),
            "# bundle/claim.md\n",
            None,
            None
        ));
        assert!(is_junk_claim(None, "# bundle/claim.md\n", Some(""), None));
        assert!(!is_junk_claim(
            Some("four-fetch-apis"),
            "# Four fetch APIs lead a TRACE rerun\n",
            Some("Context.dev hits 93%."),
            None
        ));
    }
}
