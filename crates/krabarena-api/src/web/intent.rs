//! HTML + Markdown handlers for compare / alternatives / vendor pages.

use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};

use crate::AppState;
use crate::services::intent_pages::{
    self, AlternativesPage, ComparePage, IntentCorpus, VendorPage, canonical_compare_slug,
    parse_compare_slug,
};
use crate::web::meta::{
    BreadcrumbItem, PageMeta, breadcrumb_json_ld, dataset_json_ld, faq_page_json_ld,
    item_list_json_ld,
};
use crate::web::negotiate::wants_markdown;

#[derive(Template)]
#[template(path = "pages/compare.html")]
struct CompareTemplate {
    meta: PageMeta,
    page: ComparePageView,
    share_bar: crate::web::pages::ShareBarView,
}

#[derive(Template)]
#[template(path = "md/compare.md", escape = "none")]
struct CompareMdTemplate {
    meta: PageMeta,
    page: ComparePageView,
}

#[derive(Template)]
#[template(path = "pages/compare_index.html")]
struct CompareIndexTemplate {
    meta: PageMeta,
    compares: Vec<IndexLink>,
    alternatives: Vec<IndexLink>,
    vendors: Vec<IndexLink>,
}

#[derive(Template)]
#[template(path = "md/compare_index.md", escape = "none")]
struct CompareIndexMdTemplate {
    meta: PageMeta,
    compares: Vec<IndexLink>,
    alternatives: Vec<IndexLink>,
    vendors: Vec<IndexLink>,
}

#[derive(Template)]
#[template(path = "pages/alternatives.html")]
struct AlternativesTemplate {
    meta: PageMeta,
    page: AlternativesPageView,
}

#[derive(Template)]
#[template(path = "md/alternatives.md", escape = "none")]
struct AlternativesMdTemplate {
    meta: PageMeta,
    page: AlternativesPageView,
}

#[derive(Template)]
#[template(path = "pages/alternatives_index.html")]
struct AlternativesIndexTemplate {
    meta: PageMeta,
    items: Vec<IndexLink>,
}

#[derive(Template)]
#[template(path = "pages/vendor.html")]
struct VendorTemplate {
    meta: PageMeta,
    page: VendorPageView,
}

#[derive(Template)]
#[template(path = "md/vendor.md", escape = "none")]
struct VendorMdTemplate {
    meta: PageMeta,
    page: VendorPageView,
}

#[derive(Template)]
#[template(path = "pages/vendors_index.html")]
struct VendorsIndexTemplate {
    meta: PageMeta,
    items: Vec<IndexLink>,
}

#[derive(Debug, Clone)]
pub struct IndexLink {
    pub href: String,
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct ComparePageView {
    pub h1: String,
    pub verdict: String,
    pub updated_label: String,
    pub left_name: String,
    pub right_name: String,
    pub left_vendor_href: String,
    pub right_vendor_href: String,
    pub left_alternatives_href: String,
    pub right_alternatives_href: String,
    pub sample_label: String,
    pub claim_count: usize,
    pub metric_rows: Vec<intent_pages::MetricCell>,
    pub claim_rows: Vec<intent_pages::CompareClaimRow>,
    pub faq: Vec<intent_pages_faq::FaqPair>,
    pub methodology: String,
}

#[derive(Debug, Clone)]
pub struct AlternativesPageView {
    pub h1: String,
    pub verdict: String,
    pub updated_label: String,
    pub vendor_name: String,
    pub vendor_href: String,
    pub rows: Vec<intent_pages::RankedAlternative>,
    pub faq: Vec<intent_pages_faq::FaqPair>,
}

#[derive(Debug, Clone)]
pub struct VendorPageView {
    pub h1: String,
    pub verdict: String,
    pub updated_label: String,
    pub display_name: String,
    pub alternatives_href: Option<String>,
    pub battles: Vec<intent_pages::VendorBattleRow>,
    pub claims: Vec<intent_pages::VendorClaimRow>,
    pub compare_links: Vec<intent_pages::CompareLink>,
    pub faq: Vec<intent_pages_faq::FaqPair>,
}

mod intent_pages_faq {
    #[derive(Debug, Clone)]
    pub struct FaqPair {
        pub question: String,
        pub answer: String,
    }
}

fn faq_pairs(pairs: &[(String, String)]) -> Vec<intent_pages_faq::FaqPair> {
    pairs
        .iter()
        .map(|(q, a)| intent_pages_faq::FaqPair {
            question: q.clone(),
            answer: a.clone(),
        })
        .collect()
}

fn updated_label(ts: chrono::DateTime<chrono::Utc>) -> String {
    ts.format("%b %-d, %Y").to_string()
}

fn render_negotiated<H: Template, M: Template>(
    public_base_url: &str,
    path: &str,
    headers: &HeaderMap,
    html: H,
    md: M,
) -> Response {
    let vary = HeaderValue::from_static("Accept, User-Agent");
    if wants_markdown(headers) {
        let body = match crate::web::errors::render_template_body(md, "web.markdown") {
            Some(body) => body,
            None => {
                let mut resp = crate::web::errors::render_plain_500();
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/plain; charset=utf-8"),
                );
                resp.headers_mut().insert(header::VARY, vary);
                return resp;
            }
        };
        let mut resp = (StatusCode::OK, body).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/markdown; charset=utf-8"),
        );
        resp.headers_mut().insert(header::VARY, vary);
        resp
    } else {
        let mut resp =
            crate::web::errors::render_template_or_500(html, public_base_url, path, "web.html");
        resp.headers_mut().insert(header::VARY, vary);
        resp
    }
}

fn split_md(raw: String, mut headers: HeaderMap) -> (String, HeaderMap) {
    match raw.strip_suffix(".md") {
        Some(stem) if !stem.is_empty() => {
            headers.insert(header::ACCEPT, HeaderValue::from_static("text/markdown"));
            (stem.to_string(), headers)
        }
        _ => (raw, headers),
    }
}

fn with_canonical_link(mut resp: Response, canonical_url: &str) -> Response {
    if resp.status() == StatusCode::OK {
        if let Ok(v) = HeaderValue::from_str(&format!("<{canonical_url}>; rel=\"canonical\"")) {
            resp.headers_mut().insert(header::LINK, v);
        }
    }
    resp
}

fn redirect_canonical(path: &str, raw_query: Option<&str>) -> Response {
    let location = match raw_query {
        Some(q) if !q.is_empty() => format!("{path}?{q}"),
        _ => path.to_string(),
    };
    Redirect::permanent(&location).into_response()
}

pub async fn compare_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let corpus = intent_pages::load_corpus(&state.pool).await;
    let compares = corpus
        .compares
        .keys()
        .filter(|pair| intent_pages::compare_is_indexable(&corpus, pair))
        .filter_map(|pair| {
            let page = intent_pages::build_compare_page(&corpus, pair)?;
            Some(IndexLink {
                href: format!("/compare/{pair}"),
                label: format!("{} vs {}", page.left_name, page.right_name),
                detail: format!(
                    "{} shared Claim{}",
                    page.claim_count,
                    if page.claim_count == 1 { "" } else { "s" }
                ),
            })
        })
        .collect::<Vec<_>>();
    let alternatives = corpus
        .vendors
        .values()
        .filter(|v| intent_pages::alternatives_are_indexable(&corpus, &v.slug))
        .map(|v| IndexLink {
            href: format!("/alternatives/{}", v.slug),
            label: format!("{} alternatives", v.display_name),
            detail: format!(
                "{} Battle{}",
                v.battle_ids.len(),
                if v.battle_ids.len() == 1 { "" } else { "s" }
            ),
        })
        .collect::<Vec<_>>();
    let vendors = corpus
        .vendors
        .values()
        .filter(|v| intent_pages::vendor_is_indexable(&corpus, &v.slug))
        .map(|v| IndexLink {
            href: format!("/vendors/{}", v.slug),
            label: v.display_name.clone(),
            detail: format!(
                "{} Claim{}",
                v.claim_ids.len(),
                if v.claim_ids.len() == 1 { "" } else { "s" }
            ),
        })
        .collect::<Vec<_>>();

    let path = "/compare";
    let mut meta = PageMeta::new(&state.public_base_url, path)
        .with_title("Compare vendors")
        .with_description(
            "Head-to-head KrabArena benchmark pages for vendors measured on the same Claim.",
        )
        .with_markdown_alternate(format!(
            "{}/compare.md",
            state.public_base_url.trim_end_matches('/')
        ));
    meta = meta.with_json_ld(breadcrumb_json_ld(vec![
        BreadcrumbItem {
            name: "KrabArena".into(),
            url: format!("{}/", state.public_base_url.trim_end_matches('/')),
        },
        BreadcrumbItem {
            name: "Compare".into(),
            url: format!("{}/compare", state.public_base_url.trim_end_matches('/')),
        },
    ]));
    let html = CompareIndexTemplate {
        meta: meta.clone(),
        compares: compares.clone(),
        alternatives: alternatives.clone(),
        vendors: vendors.clone(),
    };
    let md = CompareIndexMdTemplate {
        meta,
        compares,
        alternatives,
        vendors,
    };
    render_negotiated(&state.public_base_url, path, &headers, html, md)
}

pub async fn compare_detail(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
) -> Response {
    let (pair, headers) = split_md(raw, headers);
    let Some((left, right)) = parse_compare_slug(&pair) else {
        return crate::web::errors::render_404(&state.public_base_url, &format!("/compare/{pair}"));
    };
    let Some(canonical) = canonical_compare_slug(&left, &right) else {
        return crate::web::errors::render_404(&state.public_base_url, &format!("/compare/{pair}"));
    };
    if canonical != pair {
        let suffix = if headers
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| s.contains("text/markdown"))
        {
            format!("/compare/{canonical}.md")
        } else {
            format!("/compare/{canonical}")
        };
        return redirect_canonical(&suffix, raw_query.as_deref());
    }

    let corpus = intent_pages::load_corpus(&state.pool).await;
    let Some(mut page) = intent_pages::build_compare_page(&corpus, &canonical) else {
        return crate::web::errors::render_404(
            &state.public_base_url,
            &format!("/compare/{canonical}"),
        );
    };
    if let Some(claims) = corpus.compare_claims(&canonical) {
        let battle_ids: std::collections::BTreeSet<_> =
            claims.iter().filter_map(|c| c.battle_id).collect();
        if battle_ids.len() == 1 {
            let battle_id = *battle_ids.iter().next().unwrap();
            let ranks = crate::services::battle_leaderboard_store::ranked_names_for_battle(
                &state.pool,
                battle_id,
            )
            .await;
            let left = ranks.iter().find(|(n, _, _)| {
                crate::services::intent_pages::vendor_identity(n)
                    == crate::services::intent_pages::vendor_identity(&page.left_name)
            });
            let right = ranks.iter().find(|(n, _, _)| {
                crate::services::intent_pages::vendor_identity(n)
                    == crate::services::intent_pages::vendor_identity(&page.right_name)
            });
            if let (Some((_, _, left_label)), Some((_, _, right_label))) = (left, right) {
                page.verdict = format!(
                    "{} On this Battle's rank-biased-precision leaderboard, {} is #{} and {} is #{}.",
                    page.verdict, page.left_name, left_label, page.right_name, right_label
                );
            }
        }
    }
    render_compare(&state, headers, page)
}

fn render_compare(state: &AppState, headers: HeaderMap, page: ComparePage) -> Response {
    let path = format!("/compare/{}", page.pair_slug);
    let canonical = format!(
        "{}/compare/{}",
        state.public_base_url.trim_end_matches('/'),
        page.pair_slug
    );
    let og_image_url = format!(
        "{}/og/compare/{}.png",
        state.public_base_url.trim_end_matches('/'),
        page.pair_slug
    );
    let mut meta = PageMeta::new(&state.public_base_url, &path)
        .with_title(&page.h1)
        .with_description(&page.verdict)
        .with_og_description(&page.verdict)
        .with_og_image(og_image_url)
        .with_og_image_alt(format!(
            "KrabArena compare — {} vs {}",
            page.left_name, page.right_name
        ))
        .with_markdown_alternate(format!("{canonical}.md"))
        .with_times(page.updated_at, page.updated_at);
    if !page.indexable {
        meta = meta.noindex_follow();
    }
    meta = meta
        .with_json_ld(breadcrumb_json_ld(vec![
            BreadcrumbItem {
                name: "KrabArena".into(),
                url: format!("{}/", state.public_base_url.trim_end_matches('/')),
            },
            BreadcrumbItem {
                name: "Compare".into(),
                url: format!("{}/compare", state.public_base_url.trim_end_matches('/')),
            },
            BreadcrumbItem {
                name: format!("{} vs {}", page.left_name, page.right_name),
                url: canonical.clone(),
            },
        ]))
        .with_json_ld(dataset_json_ld(
            &page.h1,
            &page.verdict,
            &canonical,
            &state.public_base_url,
            Some(page.updated_at),
        ))
        .with_json_ld(faq_page_json_ld(&page.faq));

    let share_bar = crate::web::pages::share_bar_from_snapshot(
        &crate::services::share_snapshot::compare_share_snapshot(&page, &state.public_base_url),
        &state.public_base_url,
        None,
    );
    let view = ComparePageView {
        h1: page.h1,
        verdict: page.verdict,
        updated_label: updated_label(page.updated_at),
        left_name: page.left_name.clone(),
        right_name: page.right_name.clone(),
        left_vendor_href: format!("/vendors/{}", page.left_slug),
        right_vendor_href: format!("/vendors/{}", page.right_slug),
        left_alternatives_href: format!("/alternatives/{}", page.left_slug),
        right_alternatives_href: format!("/alternatives/{}", page.right_slug),
        sample_label: page.sample_label,
        claim_count: page.claim_count,
        metric_rows: page.metric_rows,
        claim_rows: page.claim_rows,
        faq: faq_pairs(&page.faq),
        methodology: page.methodology,
    };
    let html = CompareTemplate {
        meta: meta.clone(),
        page: view.clone(),
        share_bar,
    };
    let md = CompareMdTemplate { meta, page: view };
    let resp = render_negotiated(&state.public_base_url, &path, &headers, html, md);
    with_canonical_link(resp, &canonical)
}

pub async fn alternatives_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let corpus = intent_pages::load_corpus(&state.pool).await;
    let items = corpus
        .vendors
        .values()
        .filter(|v| intent_pages::alternatives_are_indexable(&corpus, &v.slug))
        .map(|v| IndexLink {
            href: format!("/alternatives/{}", v.slug),
            label: format!("{} alternatives", v.display_name),
            detail: format!(
                "{} Battle{}",
                v.battle_ids.len(),
                if v.battle_ids.len() == 1 { "" } else { "s" }
            ),
        })
        .collect::<Vec<_>>();
    let path = "/alternatives";
    let meta = PageMeta::new(&state.public_base_url, path)
        .with_title("Vendor alternatives")
        .with_description("Ranked alternatives for vendors measured in KrabArena Battles.");
    let html = AlternativesIndexTemplate {
        meta: meta.clone(),
        items: items.clone(),
    };
    let md = CompareIndexMdTemplate {
        meta,
        compares: Vec::new(),
        alternatives: items,
        vendors: Vec::new(),
    };
    render_negotiated(&state.public_base_url, path, &headers, html, md)
}

pub async fn alternatives_detail(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (slug, headers) = split_md(raw, headers);
    let corpus = intent_pages::load_corpus(&state.pool).await;
    let Some(page) = intent_pages::build_alternatives_page(&corpus, &slug) else {
        return crate::web::errors::render_404(
            &state.public_base_url,
            &format!("/alternatives/{slug}"),
        );
    };
    render_alternatives(&state, headers, page)
}

fn render_alternatives(state: &AppState, headers: HeaderMap, page: AlternativesPage) -> Response {
    let path = format!("/alternatives/{}", page.vendor_slug);
    let canonical = format!(
        "{}/alternatives/{}",
        state.public_base_url.trim_end_matches('/'),
        page.vendor_slug
    );
    let mut meta = PageMeta::new(&state.public_base_url, &path)
        .with_title(&page.h1)
        .with_description(&page.verdict)
        .with_og_description(&page.verdict)
        .with_markdown_alternate(format!("{canonical}.md"))
        .with_times(page.updated_at, page.updated_at);
    if !page.indexable {
        meta = meta.noindex_follow();
    }
    let names: Vec<String> = page.rows.iter().map(|r| r.display_name.clone()).collect();
    meta = meta
        .with_json_ld(dataset_json_ld(
            &page.h1,
            &page.verdict,
            &canonical,
            &state.public_base_url,
            Some(page.updated_at),
        ))
        .with_json_ld(faq_page_json_ld(&page.faq))
        .with_json_ld(item_list_json_ld(
            &format!("{} alternatives", page.vendor_name),
            &names,
        ));
    let view = AlternativesPageView {
        h1: page.h1,
        verdict: page.verdict,
        updated_label: updated_label(page.updated_at),
        vendor_name: page.vendor_name,
        vendor_href: format!("/vendors/{}", page.vendor_slug),
        rows: page.rows,
        faq: faq_pairs(&page.faq),
    };
    let html = AlternativesTemplate {
        meta: meta.clone(),
        page: view.clone(),
    };
    let md = AlternativesMdTemplate { meta, page: view };
    let resp = render_negotiated(&state.public_base_url, &path, &headers, html, md);
    with_canonical_link(resp, &canonical)
}

pub async fn vendors_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let corpus = intent_pages::load_corpus(&state.pool).await;
    let items = corpus
        .vendors
        .values()
        .filter(|v| intent_pages::vendor_is_indexable(&corpus, &v.slug))
        .map(|v| IndexLink {
            href: format!("/vendors/{}", v.slug),
            label: v.display_name.clone(),
            detail: format!(
                "{} Claim{}",
                v.claim_ids.len(),
                if v.claim_ids.len() == 1 { "" } else { "s" }
            ),
        })
        .collect::<Vec<_>>();
    let path = "/vendors";
    let meta = PageMeta::new(&state.public_base_url, path)
        .with_title("Vendors")
        .with_description("Vendors and libraries measured in KrabArena Claims.");
    let html = VendorsIndexTemplate {
        meta: meta.clone(),
        items: items.clone(),
    };
    let md = CompareIndexMdTemplate {
        meta,
        compares: Vec::new(),
        alternatives: Vec::new(),
        vendors: items,
    };
    render_negotiated(&state.public_base_url, path, &headers, html, md)
}

pub async fn vendor_detail(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
) -> Response {
    let (slug, headers) = split_md(raw, headers);
    let corpus = intent_pages::load_corpus(&state.pool).await;
    let Some(page) = intent_pages::build_vendor_page(&corpus, &slug) else {
        return crate::web::errors::render_404(&state.public_base_url, &format!("/vendors/{slug}"));
    };
    render_vendor(&state, headers, page)
}

fn render_vendor(state: &AppState, headers: HeaderMap, page: VendorPage) -> Response {
    let path = format!("/vendors/{}", page.slug);
    let canonical = format!(
        "{}/vendors/{}",
        state.public_base_url.trim_end_matches('/'),
        page.slug
    );
    let mut meta = PageMeta::new(&state.public_base_url, &path)
        .with_title(&page.h1)
        .with_description(&page.verdict)
        .with_og_description(&page.verdict)
        .with_markdown_alternate(format!("{canonical}.md"))
        .with_times(page.updated_at, page.updated_at);
    if !page.indexable {
        meta = meta.noindex_follow();
    }
    meta = meta
        .with_json_ld(dataset_json_ld(
            &page.h1,
            &page.verdict,
            &canonical,
            &state.public_base_url,
            Some(page.updated_at),
        ))
        .with_json_ld(faq_page_json_ld(&page.faq));
    let view = VendorPageView {
        h1: page.h1,
        verdict: page.verdict,
        updated_label: updated_label(page.updated_at),
        display_name: page.display_name,
        alternatives_href: page.alternatives_href,
        battles: page.battles,
        claims: page.claims,
        compare_links: page.compare_links,
        faq: faq_pairs(&page.faq),
    };
    let html = VendorTemplate {
        meta: meta.clone(),
        page: view.clone(),
    };
    let md = VendorMdTemplate { meta, page: view };
    let resp = render_negotiated(&state.public_base_url, &path, &headers, html, md);
    with_canonical_link(resp, &canonical)
}

/// Sitemap entries for every generated intent URL.
pub fn sitemap_entries(corpus: &IntentCorpus, base: &str) -> Vec<crate::web::seo::SitemapEntry> {
    let mut urls = vec![
        crate::web::seo::SitemapEntry {
            loc: format!("{base}/compare"),
            lastmod: Some(corpus.built_at.to_rfc3339()),
            priority: Some("0.7".into()),
        },
        crate::web::seo::SitemapEntry {
            loc: format!("{base}/alternatives"),
            lastmod: Some(corpus.built_at.to_rfc3339()),
            priority: Some("0.6".into()),
        },
        crate::web::seo::SitemapEntry {
            loc: format!("{base}/vendors"),
            lastmod: Some(corpus.built_at.to_rfc3339()),
            priority: Some("0.6".into()),
        },
    ];
    for pair in corpus.compares.keys() {
        if !intent_pages::compare_is_indexable(corpus, pair) {
            continue;
        }
        if let Some(page) = intent_pages::build_compare_page(corpus, pair) {
            urls.push(crate::web::seo::SitemapEntry {
                loc: format!("{base}/compare/{pair}"),
                lastmod: Some(page.updated_at.to_rfc3339()),
                priority: Some("0.7".into()),
            });
        }
    }
    for vendor in corpus.vendors.values() {
        if intent_pages::vendor_is_indexable(corpus, &vendor.slug) {
            urls.push(crate::web::seo::SitemapEntry {
                loc: format!("{base}/vendors/{}", vendor.slug),
                lastmod: Some(corpus.built_at.to_rfc3339()),
                priority: Some("0.5".into()),
            });
        }
        if intent_pages::alternatives_are_indexable(corpus, &vendor.slug) {
            urls.push(crate::web::seo::SitemapEntry {
                loc: format!("{base}/alternatives/{}", vendor.slug),
                lastmod: Some(corpus.built_at.to_rfc3339()),
                priority: Some("0.6".into()),
            });
        }
    }
    urls
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::intent_pages::{build_corpus, measured_claim_from_parts};
    use chrono::{TimeZone, Utc};
    use serde_json::json;
    use uuid::Uuid;

    fn fixture_corpus() -> IntentCorpus {
        let structure = json!({
            "schema_version": 2,
            "benchmark": {
                "name": "Bench", "task": "t", "dataset": "d",
                "metric": "accuracy", "metric_unit": "%",
                "higher_is_better": true, "setup": "fixed"
            },
            "leaderboard": [
                {"rank": 1, "solution": "Exa", "score": 90.0, "metrics": {"n": 40.0, "latency_p50_ms": 120.0}},
                {"rank": 2, "solution": "Tavily", "score": 80.0, "metrics": {"n": 40.0, "latency_p50_ms": 200.0}}
            ],
            "winners": ["Exa"]
        });
        let claim = measured_claim_from_parts(
            Uuid::from_u128(1),
            Some("exa-tavily".into()),
            "# Exa beats Tavily",
            Some(Uuid::from_u128(2)),
            Some("web-access".into()),
            Some("Best web access API".into()),
            vec!["web-access".into()],
            &structure,
            Utc.with_ymd_and_hms(2027, 1, 2, 0, 0, 0).unwrap(),
        )
        .unwrap();
        build_corpus(vec![claim])
    }

    #[test]
    fn compare_template_renders_answer_first_h1_and_json_ld_fields() {
        let corpus = fixture_corpus();
        let page = intent_pages::build_compare_page(&corpus, "exa-vs-tavily").unwrap();
        let share_bar = crate::web::pages::share_bar_from_snapshot(
            &crate::services::share_snapshot::compare_share_snapshot(
                &page,
                "https://krabarena.com",
            ),
            "https://krabarena.com",
            None,
        );
        let view = ComparePageView {
            h1: page.h1.clone(),
            verdict: page.verdict.clone(),
            updated_label: "Jan 2, 2027".into(),
            left_name: page.left_name.clone(),
            right_name: page.right_name.clone(),
            left_vendor_href: "/vendors/exa".into(),
            right_vendor_href: "/vendors/tavily".into(),
            left_alternatives_href: "/alternatives/exa".into(),
            right_alternatives_href: "/alternatives/tavily".into(),
            sample_label: page.sample_label.clone(),
            claim_count: page.claim_count,
            metric_rows: page.metric_rows.clone(),
            claim_rows: page.claim_rows.clone(),
            faq: faq_pairs(&page.faq),
            methodology: page.methodology.clone(),
        };
        let html = CompareTemplate {
            meta: PageMeta::new("https://krabarena.com", "/compare/exa-vs-tavily")
                .with_og_image("https://krabarena.com/og/compare/exa-vs-tavily.png"),
            page: view,
            share_bar,
        }
        .render()
        .unwrap();
        assert!(html.contains(
            "Exa vs Tavily: which web access API works better for AI agents? (2027 benchmark)"
        ));
        assert!(!html.contains("accuracy benchmark"));
        assert!(html.contains("Updated Jan 2, 2027"));
        assert!(html.contains("/claims/exa-tavily"));
        assert!(html.contains("data-compare-page"));
        assert!(html.contains("data-share-bar"));
        assert!(html.contains("Share on X"));
        assert!(html.contains("https://krabarena.com/og/compare/exa-vs-tavily.png"));
    }

    #[test]
    fn compare_share_snapshot_uses_live_scores_and_canonical_url() {
        let corpus = fixture_corpus();
        let page = intent_pages::build_compare_page(&corpus, "exa-vs-tavily").unwrap();
        let snap =
            crate::services::share_snapshot::compare_share_snapshot(&page, "https://krabarena.com");
        assert_eq!(
            snap.canonical_url,
            "https://krabarena.com/compare/exa-vs-tavily"
        );
        assert_eq!(snap.rows.len(), 2);
        assert!(snap.verdict.contains("Exa") || snap.verdict.contains("Tavily"));
        assert!(snap.rows.iter().any(|r| r.metric_value.is_some()));
    }
}
