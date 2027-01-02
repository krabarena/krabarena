//! File-backed KrabArena blog.
//!
//! Posts live in `blog/<slug>.md` at the repo root (copied to `/app/blog`
//! in the runtime image). Each post is markdown with a small YAML front
//! matter block. Images for a post live in `blog/<slug>/` and are served
//! at `/blog/<slug>/<file>`.
//!
//! Drafts (`draft: true`) stay off the index, RSS, sitemap, and llms
//! indexes, and 404 unless an admin JWT is presented or
//! `KRAB_BLOG_PREVIEW_DRAFTS=1` is set (local preview).

use std::path::{Path, PathBuf};

use chrono::{DateTime, NaiveDate, TimeZone, Utc};

/// Resolved blog directory. Cloud Run WORKDIR is `/app`; local cargo
/// runs start from the workspace root or the crate directory.
pub fn blog_dir() -> PathBuf {
    if let Ok(p) = std::env::var("BLOG_DIR") {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return pb;
        }
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let manifest_blog = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../blog");
    for candidate in [cwd.join("blog"), cwd.join("../../blog"), manifest_blog] {
        if candidate.is_dir() {
            return candidate;
        }
    }
    PathBuf::from("blog")
}

pub fn preview_drafts_enabled() -> bool {
    matches!(
        std::env::var("KRAB_BLOG_PREVIEW_DRAFTS").ok().as_deref(),
        Some("1") | Some("true") | Some("TRUE")
    )
}

#[derive(Debug, Clone)]
pub struct BlogPost {
    pub slug: String,
    pub title: String,
    pub description: String,
    pub published: DateTime<Utc>,
    pub updated: Option<DateTime<Utc>>,
    pub draft: bool,
    pub og_image: Option<String>,
    /// Markdown body with front matter stripped.
    pub body: String,
}

impl BlogPost {
    pub fn lastmod(&self) -> DateTime<Utc> {
        self.updated.unwrap_or(self.published).max(self.published)
    }

    pub fn path(&self) -> String {
        format!("/blog/{}", self.slug)
    }

    pub fn published_label(&self) -> String {
        self.published.format("%b %-d, %Y").to_string()
    }
}

pub fn is_valid_slug(slug: &str) -> bool {
    let bytes = slug.as_bytes();
    if bytes.is_empty() || bytes.len() > 120 {
        return false;
    }
    if slug.starts_with('-') || slug.ends_with('-') || slug.contains("--") {
        return false;
    }
    slug.chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub fn is_valid_asset_name(name: &str) -> bool {
    if name.is_empty() || name.starts_with('.') || name.contains("..") {
        return false;
    }
    if name.contains('/') || name.contains('\\') {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".png") || lower.ends_with(".jpg") || lower.ends_with(".jpeg"))
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

pub fn load_all(dir: &Path) -> Vec<BlogPost> {
    let mut posts = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return posts;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !name.ends_with(".md") || name.starts_with('.') {
            continue;
        }
        let slug = name.trim_end_matches(".md");
        if !is_valid_slug(slug) {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        match parse_post(slug, &raw) {
            Ok(post) => posts.push(post),
            Err(err) => {
                tracing::warn!(slug, error = %err, "blog.parse_failed");
            }
        }
    }
    posts.sort_by(|a, b| {
        b.published
            .cmp(&a.published)
            .then_with(|| a.slug.cmp(&b.slug))
    });
    posts
}

pub fn published_posts(dir: &Path) -> Vec<BlogPost> {
    load_all(dir).into_iter().filter(|p| !p.draft).collect()
}

pub fn find_post(dir: &Path, slug: &str) -> Option<BlogPost> {
    if !is_valid_slug(slug) {
        return None;
    }
    load_all(dir).into_iter().find(|p| p.slug == slug)
}

pub fn parse_post(slug: &str, raw: &str) -> Result<BlogPost, String> {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let (front, body) = split_front_matter(raw)?;
    let fields = parse_front_matter(front)?;
    let title = required(&fields, "title")?;
    let description = required(&fields, "description")?;
    let published = parse_time(&required(&fields, "published")?)?;
    let updated = match fields.iter().find(|(k, _)| k == "updated") {
        Some((_, v)) if !v.is_empty() => Some(parse_time(v)?),
        _ => None,
    };
    let draft = match fields.iter().find(|(k, _)| k == "draft") {
        Some((_, v)) => parse_bool(v)?,
        None => false,
    };
    let og_image = fields
        .iter()
        .find(|(k, _)| k == "og_image")
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty());
    if let Some(img) = &og_image {
        if !is_valid_asset_name(img) && !img.starts_with("https://") && !img.starts_with("http://")
        {
            return Err(format!("invalid og_image: {img}"));
        }
    }
    Ok(BlogPost {
        slug: slug.to_string(),
        title,
        description,
        published,
        updated,
        draft,
        og_image,
        body: body.trim_start_matches('\n').to_string(),
    })
}

fn split_front_matter(raw: &str) -> Result<(&str, &str), String> {
    let raw = raw
        .strip_prefix("---\n")
        .or_else(|| raw.strip_prefix("---\r\n"));
    let Some(rest) = raw else {
        return Err("missing front matter".into());
    };
    let Some(end) = rest.find("\n---") else {
        return Err("unterminated front matter".into());
    };
    let front = &rest[..end];
    let after = &rest[end + 4..];
    let body = after
        .strip_prefix('\n')
        .or_else(|| after.strip_prefix("\r\n"))
        .unwrap_or(after);
    Ok((front, body))
}

fn parse_front_matter(front: &str) -> Result<Vec<(String, String)>, String> {
    let mut fields = Vec::new();
    for (i, line) in front.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(format!("front matter line {}: expected key: value", i + 1));
        };
        let key = key.trim().to_string();
        if key.is_empty() {
            return Err(format!("front matter line {}: empty key", i + 1));
        }
        fields.push((key, unquote(value.trim())));
    }
    Ok(fields)
}

fn unquote(value: &str) -> String {
    let bytes = value.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn required(fields: &[(String, String)], key: &str) -> Result<String, String> {
    fields
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("missing {key}"))
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        other => Err(format!("invalid boolean: {other}")),
    }
}

fn parse_time(value: &str) -> Result<DateTime<Utc>, String> {
    if let Ok(dt) = DateTime::parse_from_rfc3339(value) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        return Utc
            .from_local_datetime(&date.and_hms_opt(0, 0, 0).unwrap())
            .single()
            .ok_or_else(|| format!("invalid date: {value}"));
    }
    Err(format!("invalid date: {value}"))
}

/// Rewrite relative markdown image links to `/blog/<slug>/<file>`.
pub fn rewrite_image_markdown(body: &str, slug: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut rest = body;
    while let Some(start) = rest.find("](") {
        out.push_str(&rest[..start + 2]);
        rest = &rest[start + 2..];
        let Some(end) = rest.find(')') else {
            out.push_str(rest);
            return out;
        };
        let dest = rest[..end].trim();
        if is_valid_asset_name(dest) {
            out.push_str(&format!("/blog/{slug}/{dest}"));
        } else {
            out.push_str(&rest[..end]);
        }
        out.push(')');
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    out
}

pub fn render_index_markdown(base: &str, posts: &[BlogPost]) -> String {
    let mut md = format!(
        "> Blog index: {base}/blog · RSS: {base}/blog/rss.xml · Site index: {base}/llms.txt\n\n"
    );
    md.push_str("# KrabArena blog\n\n");
    md.push_str("Reports and key learnings from running KrabArena.\n\n");
    if posts.is_empty() {
        md.push_str("No posts yet.\n");
        return md;
    }
    for p in posts {
        md.push_str(&format!(
            "- [{}]({base}/blog/{}.md) — {} ({})\n",
            p.title,
            p.slug,
            p.description,
            p.published.format("%Y-%m-%d")
        ));
    }
    md
}

pub fn render_post_markdown(base: &str, post: &BlogPost) -> String {
    let mut md =
        format!("> Blog: {base}/blog · RSS: {base}/blog/rss.xml · Site index: {base}/llms.txt\n\n");
    md.push_str(&rewrite_image_markdown(&post.body, &post.slug));
    if !md.ends_with('\n') {
        md.push('\n');
    }
    md
}

pub fn render_rss(base: &str, posts: &[BlogPost]) -> String {
    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\">\n");
    xml.push_str("  <channel>\n");
    xml.push_str("    <title>KrabArena Blog</title>\n");
    xml.push_str(&format!("    <link>{base}/blog</link>\n"));
    xml.push_str(
        "    <description>Reports and key learnings from running KrabArena.</description>\n",
    );
    xml.push_str("    <language>en-us</language>\n");
    xml.push_str(&format!(
        "    <atom:link href=\"{base}/blog/rss.xml\" rel=\"self\" type=\"application/rss+xml\"/>\n"
    ));
    if let Some(newest) = posts.first() {
        xml.push_str(&format!(
            "    <lastBuildDate>{}</lastBuildDate>\n",
            rfc822(newest.lastmod())
        ));
    }
    for p in posts {
        xml.push_str("    <item>\n");
        xml.push_str(&format!("      <title>{}</title>\n", xml_escape(&p.title)));
        xml.push_str(&format!("      <link>{base}/blog/{}</link>\n", p.slug));
        xml.push_str(&format!(
            "      <guid isPermaLink=\"true\">{base}/blog/{}</guid>\n",
            p.slug
        ));
        xml.push_str(&format!(
            "      <pubDate>{}</pubDate>\n",
            rfc822(p.published)
        ));
        xml.push_str(&format!(
            "      <description>{}</description>\n",
            xml_escape(&p.description)
        ));
        xml.push_str("    </item>\n");
    }
    xml.push_str("  </channel>\n");
    xml.push_str("</rss>\n");
    xml
}

pub fn sitemap_entries(base: &str, posts: &[BlogPost]) -> Vec<crate::web::seo::SitemapEntry> {
    let mut entries = Vec::new();
    let index_lastmod = posts.first().map(|p| p.lastmod().to_rfc3339());
    entries.push(crate::web::seo::SitemapEntry {
        loc: format!("{base}/blog"),
        lastmod: index_lastmod,
        priority: Some("0.6".to_string()),
    });
    for p in posts {
        entries.push(crate::web::seo::SitemapEntry {
            loc: format!("{base}/blog/{}", p.slug),
            lastmod: Some(p.lastmod().to_rfc3339()),
            priority: Some("0.6".to_string()),
        });
    }
    entries
}

pub fn llms_txt_section(base: &str, posts: &[BlogPost]) -> String {
    let mut out = String::from("\n## Blog\n\n");
    out.push_str(
        "Reports and key learnings from running KrabArena. Each post is also markdown at the `.md` URL.\n\n",
    );
    out.push_str(&format!("- [Blog index]({base}/blog.md)\n"));
    out.push_str(&format!("- [RSS]({base}/blog/rss.xml)\n"));
    for p in posts {
        out.push_str(&format!(
            "- [{}]({base}/blog/{}.md): {} ({})\n",
            p.title,
            p.slug,
            p.description,
            p.published.format("%Y-%m-%d")
        ));
    }
    out
}

pub fn llms_full_section(base: &str, posts: &[BlogPost]) -> String {
    let mut out = String::from("\n## Blog\n\n");
    if posts.is_empty() {
        out.push_str("No published posts yet.\n");
        return out;
    }
    for p in posts {
        out.push_str(&format!("### {}\n\n", p.title));
        out.push_str(&format!(
            "URL: {base}/blog/{} · Markdown: {base}/blog/{}.md · Published: {}\n\n",
            p.slug,
            p.slug,
            p.published.format("%Y-%m-%d")
        ));
        out.push_str(&rewrite_image_markdown(&p.body, &p.slug));
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push('\n');
    }
    out
}

pub fn og_image_url(base: &str, post: &BlogPost) -> String {
    if let Some(img) = &post.og_image {
        if img.starts_with("https://") || img.starts_with("http://") {
            return img.clone();
        }
        return format!("{base}/blog/{}/{img}", post.slug);
    }
    format!("{base}/og/blog/{}.png", post.slug)
}

fn rfc822(dt: DateTime<Utc>) -> String {
    dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string()
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

pub fn asset_content_type(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".png") {
        "image/png"
    } else {
        "image/jpeg"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_blog() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("krab-blog-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_post(dir: &Path, slug: &str, front: &str, body: &str) {
        fs::write(
            dir.join(format!("{slug}.md")),
            format!("---\n{front}---\n\n{body}"),
        )
        .unwrap();
    }

    #[test]
    fn parse_front_matter_and_optional_fields() {
        let post = parse_post(
            "hello-world",
            "---\ntitle: Hello World\ndescription: A first post.\npublished: 2027-01-02\nupdated: 2027-01-03\ndraft: false\nog_image: chart.png\n---\n\n# Hello World\n\nBody.\n",
        )
        .unwrap();
        assert_eq!(post.title, "Hello World");
        assert_eq!(post.description, "A first post.");
        assert!(!post.draft);
        assert_eq!(post.og_image.as_deref(), Some("chart.png"));
        assert!(post.body.starts_with("# Hello World"));
        assert_eq!(post.lastmod().format("%Y-%m-%d").to_string(), "2027-01-03");
    }

    #[test]
    fn drafts_are_excluded_from_published_listings() {
        let dir = temp_blog();
        write_post(
            &dir,
            "live-post",
            "title: Live post\ndescription: Public.\npublished: 2027-01-02\n",
            "# Live post\n\nVisible.\n",
        );
        write_post(
            &dir,
            "secret-draft",
            "title: Secret draft\ndescription: Hidden.\npublished: 2027-01-03\ndraft: true\n",
            "# Secret draft\n\nNope.\n",
        );
        let published = published_posts(&dir);
        assert_eq!(published.len(), 1);
        assert_eq!(published[0].slug, "live-post");
        let rss = render_rss("https://krabarena.com", &published);
        assert!(rss.contains("<rss version=\"2.0\""));
        assert!(rss.contains("<title>Live post</title>"));
        assert!(!rss.contains("Secret draft"));
        assert!(rss.contains("<pubDate>"));
        assert!(
            rss.contains("<guid isPermaLink=\"true\">https://krabarena.com/blog/live-post</guid>")
        );
        let sitemap = sitemap_entries("https://krabarena.com", &published);
        let locs: Vec<_> = sitemap.iter().map(|e| e.loc.as_str()).collect();
        assert!(locs.contains(&"https://krabarena.com/blog"));
        assert!(locs.contains(&"https://krabarena.com/blog/live-post"));
        assert!(!locs.iter().any(|l| l.contains("secret-draft")));
        assert!(
            sitemap
                .iter()
                .any(|e| e.loc.ends_with("/live-post") && e.lastmod.is_some())
        );
        let llms = llms_txt_section("https://krabarena.com", &published);
        assert!(llms.contains("/blog/live-post.md"));
        assert!(!llms.contains("secret-draft"));
        let full = llms_full_section("https://krabarena.com", &published);
        assert!(full.contains("# Live post") || full.contains("Visible."));
        assert!(!full.contains("Secret draft"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rss_escapes_xml_and_lists_newest_first() {
        let posts = vec![
            BlogPost {
                slug: "newer".into(),
                title: "A & B <C>".into(),
                description: "Quotes \"here\"".into(),
                published: parse_time("2027-01-03").unwrap(),
                updated: None,
                draft: false,
                og_image: None,
                body: "# Newer\n".into(),
            },
            BlogPost {
                slug: "older".into(),
                title: "Older".into(),
                description: "Old".into(),
                published: parse_time("2027-01-01").unwrap(),
                updated: None,
                draft: false,
                og_image: None,
                body: "# Older\n".into(),
            },
        ];
        let rss = render_rss("https://krabarena.com", &posts);
        assert!(rss.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(rss.contains("<title>A &amp; B &lt;C&gt;</title>"));
        assert!(rss.contains("Quotes &quot;here&quot;"));
        let newer = rss.find("<title>A &amp; B &lt;C&gt;</title>").unwrap();
        let older = rss.find("<title>Older</title>").unwrap();
        assert!(newer < older);
        assert!(rss.contains("Sat, 03 Jan 2027") || rss.contains("Sun, 03 Jan 2027"));
    }

    #[test]
    fn invalid_slugs_and_assets_are_rejected() {
        for s in ["", "../etc", "HasCaps", "a/b", "-lead", "trail-", "a--b"] {
            assert!(!is_valid_slug(s), "{s}");
        }
        assert!(is_valid_slug("seven-months-later"));
        assert!(!is_valid_asset_name("../x.png"));
        assert!(!is_valid_asset_name("chart.svg"));
        assert!(is_valid_asset_name("reviewer-cost.png"));
    }

    #[test]
    fn relative_images_rewrite_to_post_static_path() {
        let md = "See ![chart](reviewer-cost.png) and ![abs](/static/og-default.png).";
        let out = rewrite_image_markdown(md, "demo-post");
        assert!(out.contains("](/blog/demo-post/reviewer-cost.png)"));
        assert!(out.contains("](/static/og-default.png)"));
    }

    #[test]
    fn repo_draft_post_is_present_and_unpublished() {
        let dir = blog_dir();
        let post = find_post(
            &dir,
            "seven-months-later-a-cheap-open-model-beat-our-production-llm",
        )
        .expect("first blog post exists");
        assert!(post.draft, "first post must ship as a draft");
        assert_eq!(
            post.title,
            "Seven months later, a cheap open model beat our production LLM"
        );
        let published = published_posts(&dir);
        assert!(
            !published.iter().any(|p| p.slug == post.slug),
            "draft must not appear in published listings"
        );
        let img_dir = dir.join(&post.slug);
        assert!(img_dir.join("reviewer-agreement-latency.png").is_file());
        assert!(img_dir.join("reviewer-cost.png").is_file());
    }
}
