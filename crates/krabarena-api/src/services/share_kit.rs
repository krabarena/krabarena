//! Share-bar copy, citations, and embeddable Battle badges.
//!
//! All strings are derived from live leaderboard rows already shown on
//! the Battle / Claim pages. Nothing here invents scores.

use chrono::{DateTime, Utc};

/// One ranked row used by OG cards, markdown tables, and badges.
#[derive(Debug, Clone, PartialEq)]
pub struct ShareRow {
    pub rank: u32,
    pub name: String,
    pub metric_label: String,
    pub metric_value: Option<f64>,
}

/// Live snapshot for a Battle or Claim share surface.
#[derive(Debug, Clone)]
pub struct ShareSnapshot {
    pub kind: ShareKind,
    pub title: String,
    pub verdict: String,
    pub canonical_url: String,
    pub sample_label: String,
    pub metric_name: String,
    pub higher_is_better: bool,
    pub updated_at: DateTime<Utc>,
    pub rows: Vec<ShareRow>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Battle,
    Claim,
    Compare,
}

/// First number in a metric label (`"93.33%"` → `93.33`, `"0.6964"` → `0.6964`).
pub fn parse_metric_value(label: &str) -> Option<f64> {
    let trimmed = label.trim();
    let mut seen_digit = false;
    let mut buf = String::new();
    for c in trimmed.chars() {
        if c.is_ascii_digit() {
            seen_digit = true;
            buf.push(c);
        } else if (c == '.' && seen_digit && !buf.contains('.')) || (c == '-' && buf.is_empty()) {
            buf.push(c);
        } else if seen_digit {
            break;
        }
    }
    buf.parse().ok()
}

/// URL slug for a vendor name: lowercase ASCII, hyphen-separated.
pub fn vendor_slug(name: &str) -> String {
    let mut out = String::new();
    let mut pending_hyphen = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if pending_hyphen && !out.is_empty() {
                out.push('-');
            }
            pending_hyphen = false;
            out.push(c.to_ascii_lowercase());
        } else {
            pending_hyphen = true;
        }
    }
    out
}

/// Match a path vendor token against a leaderboard name.
pub fn vendor_matches(token: &str, name: &str) -> bool {
    let token = token.trim().trim_end_matches(".svg");
    if token.is_empty() {
        return false;
    }
    if name.eq_ignore_ascii_case(token) {
        return true;
    }
    vendor_slug(name) == vendor_slug(token)
}

/// `https://x.com/intent/post?text=…&url=…` with the verbatim verdict.
pub fn x_intent_url(verdict: &str, canonical_url: &str) -> String {
    format!(
        "https://x.com/intent/post?text={}&url={}",
        urlencoding::encode(verdict),
        urlencoding::encode(canonical_url)
    )
}

/// GitHub-flavoured markdown table of the visible leaderboard.
pub fn markdown_table(snapshot: &ShareSnapshot) -> String {
    let mut out = String::new();
    out.push_str(&format!("**{}**\n\n", snapshot.verdict.trim()));
    if snapshot.rows.is_empty() {
        out.push_str("_No measured leaderboard yet._\n");
    } else {
        out.push_str("| # | Provider | Main metric |\n| --- | --- | --- |\n");
        for row in &snapshot.rows {
            out.push_str(&format!(
                "| {} | {} | {} |\n",
                row.rank,
                escape_md_cell(&row.name),
                escape_md_cell(&row.metric_label)
            ));
        }
    }
    if !snapshot.sample_label.is_empty() {
        out.push_str(&format!("\n{}\n", snapshot.sample_label));
    }
    out.push_str(&format!("\nSource: {}\n", snapshot.canonical_url));
    out
}

fn escape_md_cell(s: &str) -> String {
    s.replace('|', "\\|")
}

/// Markdown citation: `[title](canonical url)`.
pub fn cite_markdown(title: &str, canonical_url: &str) -> String {
    format!("[{}]({})", title.replace(']', "\\]"), canonical_url)
}

/// BibTeX `@misc` entry for the permanent URL.
pub fn cite_bibtex(snapshot: &ShareSnapshot) -> String {
    let key = bibtex_key(snapshot);
    let year = snapshot.updated_at.format("%Y");
    format!(
        "@misc{{{key},\n  title = {{{}}},\n  howpublished = {{KrabArena}},\n  year = {{{year}}},\n  url = {{{}}},\n  note = {{{}}}\n}}",
        escape_bibtex(&snapshot.title),
        snapshot.canonical_url,
        escape_bibtex(&snapshot.verdict),
    )
}

fn bibtex_key(snapshot: &ShareSnapshot) -> String {
    let slug = snapshot
        .canonical_url
        .rsplit('/')
        .next()
        .unwrap_or("krabarena");
    let kind = match snapshot.kind {
        ShareKind::Battle => "battle",
        ShareKind::Claim => "claim",
        ShareKind::Compare => "compare",
    };
    format!("krabarena_{kind}_{}", vendor_slug(slug).replace('-', "_"))
}

fn escape_bibtex(s: &str) -> String {
    s.replace('\\', "\\textbackslash{}")
        .replace('{', "\\{")
        .replace('}', "\\}")
}

/// Short Battle label for the badge left side (`Web Access`).
pub fn battle_badge_label(title: &str) -> String {
    let stripped = title
        .trim()
        .trim_end_matches('?')
        .trim_start_matches("What is the best ")
        .trim_start_matches("What is the ")
        .trim();
    let label = if stripped.is_empty() {
        title.trim()
    } else {
        stripped
    };
    truncate_chars(label, 22)
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Shields-style SVG: `KrabArena Web Access | #1 0.6964 · 2026-12-29`.
pub fn badge_svg(battle_label: &str, rank: u32, metric_label: &str, date: DateTime<Utc>) -> String {
    let left = format!("KrabArena {}", battle_badge_label(battle_label));
    let right = format!("#{rank} {metric_label} · {}", date.format("%Y-%m-%d"));
    let left_w = badge_text_width(&left);
    let right_w = badge_text_width(&right);
    let width = left_w + right_w;
    let left_x = left_w as f64 / 2.0;
    let right_x = left_w as f64 + right_w as f64 / 2.0;
    format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="20" role="img" aria-label="{aria}">
  <title>{aria}</title>
  <linearGradient id="s" x2="0" y2="100%">
    <stop offset="0" stop-color="#fff" stop-opacity=".7"/>
    <stop offset=".1" stop-color="#aaa" stop-opacity=".1"/>
    <stop offset=".9" stop-opacity=".3"/>
    <stop offset="1" stop-opacity=".5"/>
  </linearGradient>
  <clipPath id="r"><rect width="{width}" height="20" rx="3" fill="#fff"/></clipPath>
  <g clip-path="url(#r)">
    <rect width="{left_w}" height="20" fill="#05070d"/>
    <rect x="{left_w}" width="{right_w}" height="20" fill="#f06827"/>
    <rect width="{width}" height="20" fill="url(#s)"/>
  </g>
  <g fill="#fff" text-anchor="middle" font-family="Verdana,Geneva,DejaVu Sans,sans-serif" font-size="11">
    <text x="{left_x:.1}" y="15" fill="#010101" fill-opacity=".3">{left_esc}</text>
    <text x="{left_x:.1}" y="14">{left_esc}</text>
    <text x="{right_x:.1}" y="15" fill="#010101" fill-opacity=".3">{right_esc}</text>
    <text x="{right_x:.1}" y="14">{right_esc}</text>
  </g>
</svg>
"##,
        aria = xml_escape(&format!("{left}: {right}")),
        left_esc = xml_escape(&left),
        right_esc = xml_escape(&right),
    )
}

fn badge_text_width(text: &str) -> u32 {
    // Verdana 11px is roughly 7px per character; pad like shields.io.
    (text.chars().count() as u32 * 7) + 10
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Markdown + HTML snippets a vendor can paste, linking to the Battle.
pub fn badge_markdown(badge_url: &str, battle_url: &str, alt: &str) -> String {
    format!("[![{alt}]({badge_url})]({battle_url})")
}

pub fn badge_html(badge_url: &str, battle_url: &str, alt: &str) -> String {
    format!(
        r#"<a href="{battle_url}"><img src="{badge_url}" alt="{alt}"></a>"#,
        alt = xml_escape(alt)
    )
}

/// Horizontal bar width in 0..=100 for a top-5 chart.
pub fn bar_percent(value: Option<f64>, values: &[Option<f64>], higher_is_better: bool) -> u32 {
    let nums: Vec<f64> = values
        .iter()
        .copied()
        .flatten()
        .filter(|v| v.is_finite())
        .collect();
    let Some(v) = value.filter(|v| v.is_finite()) else {
        return 8;
    };
    if nums.is_empty() {
        return 8;
    }
    let max = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let min = nums.iter().copied().fold(f64::INFINITY, f64::min);
    let score = if higher_is_better {
        if max <= 0.0 {
            0.0
        } else {
            (v / max).clamp(0.0, 1.0)
        }
    } else if min <= 0.0 && max <= 0.0 {
        0.0
    } else if (max - min).abs() < f64::EPSILON {
        1.0
    } else {
        ((max - v) / (max - min)).clamp(0.0, 1.0)
    };
    ((score * 100.0).round() as u32).clamp(8, 100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn sample_snapshot() -> ShareSnapshot {
        ShareSnapshot {
            kind: ShareKind::Battle,
            title: "What is the best Web Access API for AI Agents?".into(),
            verdict: "Microsoft Web IQ leads (0.6964).".into(),
            canonical_url: "https://krabarena.com/battles/web-access".into(),
            sample_label: "n = 50 URLs".into(),
            metric_name: "SearchDrift F1".into(),
            higher_is_better: true,
            updated_at: Utc.with_ymd_and_hms(2026, 12, 29, 0, 0, 0).unwrap(),
            rows: vec![
                ShareRow {
                    rank: 1,
                    name: "Microsoft Web IQ".into(),
                    metric_label: "0.6964".into(),
                    metric_value: Some(0.6964),
                },
                ShareRow {
                    rank: 2,
                    name: "Exa".into(),
                    metric_label: "0.6907".into(),
                    metric_value: Some(0.6907),
                },
            ],
        }
    }

    #[test]
    fn parse_metric_reads_plain_and_percent_labels() {
        assert_eq!(parse_metric_value("0.6964"), Some(0.6964));
        assert_eq!(parse_metric_value("93.33%"), Some(93.33));
        assert_eq!(parse_metric_value("  58.6 "), Some(58.6));
        assert_eq!(parse_metric_value("—"), None);
    }

    #[test]
    fn vendor_slug_and_match_cover_spaces_and_svg_suffix() {
        assert_eq!(vendor_slug("Microsoft Web IQ"), "microsoft-web-iq");
        assert!(vendor_matches("microsoft-web-iq.svg", "Microsoft Web IQ"));
        assert!(vendor_matches("Exa", "exa"));
        assert!(!vendor_matches("tavily", "Exa"));
    }

    #[test]
    fn x_intent_uses_post_endpoint_and_verbatim_verdict() {
        let url = x_intent_url(
            "Microsoft Web IQ leads (0.6964).",
            "https://krabarena.com/battles/web-access",
        );
        assert!(url.starts_with("https://x.com/intent/post?"));
        assert!(url.contains("Microsoft%20Web%20IQ%20leads"));
        assert!(url.contains("url=https%3A%2F%2Fkrabarena.com%2Fbattles%2Fweb-access"));
        assert!(!url.contains('#'));
    }

    #[test]
    fn markdown_table_lists_rank_provider_and_metric() {
        let md = markdown_table(&sample_snapshot());
        assert!(md.contains("| 1 | Microsoft Web IQ | 0.6964 |"));
        assert!(md.contains("n = 50 URLs"));
        assert!(md.contains("https://krabarena.com/battles/web-access"));
    }

    #[test]
    fn citation_helpers_emit_markdown_and_bibtex() {
        let snap = sample_snapshot();
        assert_eq!(
            cite_markdown(&snap.title, &snap.canonical_url),
            "[What is the best Web Access API for AI Agents?](https://krabarena.com/battles/web-access)"
        );
        let bib = cite_bibtex(&snap);
        assert!(bib.contains("@misc{krabarena_battle_web_access"));
        assert!(bib.contains("year = {2026}"));
        assert!(bib.contains(&snap.canonical_url));
    }

    #[test]
    fn badge_svg_carries_rank_metric_and_date() {
        let svg = badge_svg(
            "What is the best Web Access API for AI Agents?",
            1,
            "0.6964",
            Utc.with_ymd_and_hms(2026, 12, 29, 0, 0, 0).unwrap(),
        );
        assert!(svg.contains("KrabArena Web Access API for AI"));
        assert!(svg.contains("#1 0.6964 · 2026-12-29"));
        assert!(svg.starts_with("<svg "));
    }

    #[test]
    fn badge_label_strips_question_prefix() {
        assert_eq!(
            battle_badge_label("What is the best Web Access API for AI Agents?"),
            "Web Access API for AI…"
        );
    }

    #[test]
    fn bar_percent_scales_to_the_leader() {
        let values = [Some(0.70), Some(0.35)];
        assert_eq!(bar_percent(Some(0.70), &values, true), 100);
        assert_eq!(bar_percent(Some(0.35), &values, true), 50);
    }
}
