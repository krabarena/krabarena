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
    /// Self-hosted or battle-curated logo URL. Renderers fetch and
    /// cache this server-side; they never hotlink at paint time.
    pub logo_url: Option<String>,
    pub logo_initials: String,
    pub logo_color: String,
    /// 95% CI in the same units as `metric_value`, when known.
    pub ci_low: Option<f64>,
    pub ci_high: Option<f64>,
    /// True when this row's CI overlaps the leader's CI.
    pub tied: bool,
    /// Cost metric from the Claim row, when present (`$/1k`, USD, …).
    pub cost: Option<f64>,
    pub cost_label: String,
    /// p95 companion for a latency/size primary metric.
    pub p95: Option<f64>,
    /// Up to four secondary metrics for the small-multiples card.
    pub extras: Vec<(String, f64, String)>,
}

impl ShareRow {
    pub fn new(
        rank: u32,
        name: impl Into<String>,
        metric_label: impl Into<String>,
        metric_value: Option<f64>,
    ) -> Self {
        let name = name.into();
        Self {
            rank,
            logo_initials: initials_for(&name),
            logo_color: color_for(&name),
            name,
            metric_label: metric_label.into(),
            metric_value,
            logo_url: None,
            ci_low: None,
            ci_high: None,
            tied: false,
            cost: None,
            cost_label: String::new(),
            p95: None,
            extras: Vec::new(),
        }
    }
}

fn is_cost_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("cost") || k.contains("usd") || k.contains("price")
}

fn is_ci_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("ci95") || k.ends_with("_ci") || k.contains("ci_low") || k.contains("ci_high")
}

/// Choose a Claim card layout from the measured structure.
/// Tied scores win first, then quality+cost, then the other shapes.
/// Anything ambiguous falls back to the rate bars.
pub fn classify_claim_card(snapshot: &ShareSnapshot) -> ClaimCardKind {
    let rows = &snapshot.rows;
    if rows.len() < 2 {
        return ClaimCardKind::Rate;
    }
    let scores: Vec<f64> = rows.iter().filter_map(|r| r.metric_value).collect();
    if scores.len() == rows.len() && scores.iter().all(|s| (s - scores[0]).abs() < 1e-9) {
        return ClaimCardKind::Tied;
    }
    let cost_points = rows
        .iter()
        .filter(|r| r.cost.is_some() && r.metric_value.is_some())
        .count();
    let primary_is_cost = is_cost_key(&snapshot.metric_name) || is_cost_key(&snapshot.metric_unit);
    if cost_points >= 3 && !primary_is_cost {
        return ClaimCardKind::QualityCost;
    }
    if rows.len() == 2 {
        return ClaimCardKind::HeadToHead;
    }
    let unit = snapshot.metric_unit.to_ascii_lowercase();
    let metric = snapshot.metric_name.to_ascii_lowercase();
    let lower_unit = matches!(
        unit.as_str(),
        "ms" | "s" | "seconds" | "ns" | "bytes" | "kb" | "kib" | "mb" | "mib" | "tokens"
    ) || metric.contains("latency")
        || metric.contains("p50")
        || metric.contains("bytes");
    if !snapshot.higher_is_better || lower_unit {
        return ClaimCardKind::LowerBetter;
    }
    if unit.contains("count")
        || unit.contains("of ")
        || metric.contains("malicious")
        || metric.contains("out of")
        || metric.contains("passed")
    {
        return ClaimCardKind::Counts;
    }
    let extra_counts: Vec<usize> = rows.iter().map(|r| r.extras.len()).collect();
    if extra_counts.iter().all(|n| *n >= 2) {
        return ClaimCardKind::MultiMetric;
    }
    ClaimCardKind::Rate
}

/// Pull cost, p95, CI, and secondary metrics from `structure.json`.
pub fn attach_claim_metrics(snapshot: &mut ShareSnapshot, structure: &serde_json::Value) {
    let Some(lb) = structure.get("leaderboard").and_then(|v| v.as_array()) else {
        snapshot.card_kind = classify_claim_card(snapshot);
        return;
    };
    for row in &mut snapshot.rows {
        let Some(src) = lb.iter().find(|item| {
            item.get("solution")
                .and_then(|v| v.as_str())
                .is_some_and(|name| {
                    vendor_matches(&row.name, name) || name.eq_ignore_ascii_case(&row.name)
                })
        }) else {
            continue;
        };
        let metrics = src.get("metrics").and_then(|v| v.as_object());
        if let Some(metrics) = metrics {
            if row.ci_low.is_none() {
                let lo = metrics
                    .get("ci95_lo")
                    .or_else(|| metrics.get("ci95_low"))
                    .or_else(|| metrics.get("ci95_low_pct"))
                    .and_then(|v| v.as_f64());
                let hi = metrics
                    .get("ci95_hi")
                    .or_else(|| metrics.get("ci95_high"))
                    .or_else(|| metrics.get("ci95_high_pct"))
                    .and_then(|v| v.as_f64());
                if let (Some(lo), Some(hi)) = (lo, hi) {
                    row.ci_low = Some(lo);
                    row.ci_high = Some(hi);
                }
            }
            if let Some((key, value)) = metrics
                .iter()
                .find(|(k, v)| is_cost_key(k) && v.as_f64().is_some())
            {
                if let Some(v) = value.as_f64() {
                    row.cost = Some(v);
                    row.cost_label = format_cost(v, key);
                }
            }
            if let Some((_, value)) = metrics
                .iter()
                .find(|(k, _)| k.to_ascii_lowercase().contains("p95"))
            {
                row.p95 = value.as_f64();
            }
            let mut extras: Vec<(String, f64, String)> = metrics
                .iter()
                .filter(|(k, v)| {
                    v.as_f64().is_some()
                        && !is_cost_key(k)
                        && !is_ci_key(k)
                        && !k.to_ascii_lowercase().contains("p95")
                        && !k.to_ascii_lowercase().contains("p50")
                })
                .filter_map(|(k, v)| {
                    let n = v.as_f64()?;
                    Some((human_metric_key(k), n, format_extra(n, k)))
                })
                .collect();
            extras.sort_by(|a, b| a.0.cmp(&b.0));
            extras.truncate(4);
            row.extras = extras;
        }
    }
    snapshot.card_kind = classify_claim_card(snapshot);
}

fn human_metric_key(key: &str) -> String {
    key.replace('_', " ")
}

fn format_cost(value: f64, key: &str) -> String {
    if key.to_ascii_lowercase().contains("1k") || key.contains("1000") {
        format!("${value:.2}/1k")
    } else if value < 0.01 {
        format!("${value:.4}")
    } else {
        format!("${value:.2}")
    }
}

fn format_extra(value: f64, key: &str) -> String {
    let k = key.to_ascii_lowercase();
    if k.contains("pct") || k.contains("rate") || k.ends_with("_pct") {
        format!("{value:.1}%")
    } else if k.contains("ms") {
        format!("{value:.0} ms")
    } else if value.abs() >= 100.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.2}")
    }
}

/// Which Claim OG layout to draw. Battle and Compare cards ignore this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimCardKind {
    Rate,
    QualityCost,
    LowerBetter,
    MultiMetric,
    HeadToHead,
    Counts,
    Tied,
}

impl ClaimCardKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rate => "rate",
            Self::QualityCost => "quality-cost",
            Self::LowerBetter => "lower-better",
            Self::MultiMetric => "multi-metric",
            Self::HeadToHead => "head-to-head",
            Self::Counts => "counts",
            Self::Tied => "tied",
        }
    }
}

/// Live snapshot for a Battle or Claim share surface.
#[derive(Debug, Clone)]
pub struct ShareSnapshot {
    pub kind: ShareKind,
    pub title: String,
    /// Plain-language question shown as the card headline.
    pub question: String,
    pub verdict: String,
    pub canonical_url: String,
    pub sample_label: String,
    pub metric_name: String,
    pub higher_is_better: bool,
    pub metric_unit: String,
    pub card_kind: ClaimCardKind,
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
    badge_svg_ranked(battle_label, &format!("#{rank}"), metric_label, date)
}

pub fn badge_svg_ranked(
    battle_label: &str,
    rank_label: &str,
    metric_label: &str,
    date: DateTime<Utc>,
) -> String {
    let left = format!("KrabArena {}", battle_badge_label(battle_label));
    let right = format!("{rank_label} {metric_label} · {}", date.format("%Y-%m-%d"));
    let crab_w = 20u32;
    let left_w = badge_text_width(&left) + crab_w;
    let right_w = badge_text_width(&right);
    let width = left_w + right_w;
    let left_x = crab_w as f64 + (left_w - crab_w) as f64 / 2.0;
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
  {crab}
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
        crab = crate::services::og_brand::badge_crab_svg(),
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

/// Two-letter initials for a missing-logo fallback chip.
pub fn initials_for(name: &str) -> String {
    let mut chars = name.chars().filter(|c| c.is_ascii_alphanumeric());
    match (chars.next(), chars.next()) {
        (Some(a), Some(b)) => format!("{}{}", a.to_ascii_uppercase(), b.to_ascii_uppercase()),
        (Some(a), None) => a.to_ascii_uppercase().to_string(),
        _ => "?".into(),
    }
}

/// Deterministic chip colour from the provider name.
pub fn color_for(name: &str) -> String {
    const PALETTE: [&str; 8] = [
        "#c2410c", "#0f766e", "#1d4ed8", "#7c3aed", "#b45309", "#be123c", "#047857", "#0369a1",
    ];
    let idx = name
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_add(b as usize))
        % PALETTE.len();
    PALETTE[idx].to_string()
}

/// Parse a stored CI such as `[91.1, 95.6]` or `CI [91.1, 95.6]`.
pub fn parse_ci_pair(text: &str) -> Option<(f64, f64)> {
    let start = text.find('[')?;
    let rest = &text[start + 1..];
    let end = rest.find(']')?;
    let inner = &rest[..end];
    let mut parts = inner.split(',');
    let lo: f64 = parts.next()?.trim().parse().ok()?;
    let hi: f64 = parts.next()?.trim().parse().ok()?;
    if lo.is_finite() && hi.is_finite() && lo <= hi {
        Some((lo, hi))
    } else {
        None
    }
}

/// Sample size from labels like `n = 450 URLs` or `450 URLs`.
pub fn sample_n(label: &str) -> Option<u32> {
    let lower = label.to_ascii_lowercase();
    // Claim counts are not a trial size. Only treat a number as n when
    // the label names URLs, queries, pages, or an explicit n=.
    let usable = lower.contains("url")
        || lower.contains("quer")
        || lower.contains("page")
        || lower.contains("sample")
        || lower.contains(" of ")
        || lower.contains("n=")
        || lower.contains("n =");
    if !usable {
        return None;
    }
    let mut digits = String::new();
    for c in label.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else if !digits.is_empty() {
            break;
        }
    }
    digits.parse().ok().filter(|n| *n > 0)
}

/// True when the metric is a binomial rate (percent or 0–1 access/accuracy).
pub fn looks_like_rate(metric_name: &str, metric_label: &str, value: f64) -> bool {
    let blob = format!("{metric_name} {metric_label}").to_ascii_lowercase();
    let named = blob.contains('%')
        || blob.contains("rate")
        || blob.contains("access")
        || blob.contains("accuracy")
        || blob.contains("success")
        || blob.contains("hit@");
    named && value.is_finite() && value >= 0.0 && (value <= 1.0 || value <= 100.0)
}

/// Wilson score 95% interval. `value` may be a percent (0–100) or a
/// proportion (0–1); the returned bounds use the same scale.
pub fn wilson_interval(value: f64, n: u32, as_percent: bool) -> Option<(f64, f64)> {
    if n == 0 || !value.is_finite() {
        return None;
    }
    let p = if as_percent { value / 100.0 } else { value };
    if !(0.0..=1.0).contains(&p) {
        return None;
    }
    let n = n as f64;
    let z = 1.96;
    let z2 = z * z;
    let denom = 1.0 + z2 / n;
    let center = (p + z2 / (2.0 * n)) / denom;
    let margin = z * ((p * (1.0 - p) / n) + z2 / (4.0 * n * n)).sqrt() / denom;
    let lo = (center - margin).clamp(0.0, 1.0);
    let hi = (center + margin).clamp(0.0, 1.0);
    if as_percent {
        Some((lo * 100.0, hi * 100.0))
    } else {
        Some((lo, hi))
    }
}

pub fn intervals_overlap(a: (f64, f64), b: (f64, f64)) -> bool {
    a.0 <= b.1 && b.0 <= a.1
}

/// Fill missing CIs (stored first, else Wilson for rates) and mark ties.
pub fn enrich_rows(snapshot: &mut ShareSnapshot) {
    let n = sample_n(&snapshot.sample_label);
    for row in &mut snapshot.rows {
        if row.ci_low.is_some() && row.ci_high.is_some() {
            continue;
        }
        if let Some((lo, hi)) = parse_ci_pair(&row.metric_label) {
            row.ci_low = Some(lo);
            row.ci_high = Some(hi);
            continue;
        }
        let Some(value) = row.metric_value else {
            continue;
        };
        if let Some(n) = n
            && looks_like_rate(&snapshot.metric_name, &row.metric_label, value)
        {
            let as_percent = row.metric_label.contains('%') || value > 1.0;
            if let Some((lo, hi)) = wilson_interval(value, n, as_percent) {
                row.ci_low = Some(lo);
                row.ci_high = Some(hi);
            }
        }
    }
    let leader = snapshot
        .rows
        .iter()
        .find(|r| r.rank == 1)
        .or(snapshot.rows.first());
    let Some(leader) = leader else {
        return;
    };
    let leader_ci = match (leader.ci_low, leader.ci_high) {
        (Some(lo), Some(hi)) => Some((lo, hi)),
        _ => None,
    };
    let leader_name = leader.name.clone();
    for row in &mut snapshot.rows {
        row.tied = match (leader_ci, row.ci_low, row.ci_high) {
            (Some(lead), Some(lo), Some(hi)) => {
                row.name == leader_name || intervals_overlap(lead, (lo, hi))
            }
            _ => false,
        };
    }
}

/// Plain-language question for the card headline.
pub fn plain_question(kind: ShareKind, title: &str, metric_name: &str) -> String {
    let trimmed = title.trim();
    if kind == ShareKind::Compare {
        return trimmed.to_string();
    }
    let subject = trimmed
        .trim_end_matches('?')
        .trim_start_matches("What is the best ")
        .trim_start_matches("What is the ")
        .trim();
    let metric = metric_name.to_ascii_lowercase();
    if metric.contains("access") || metric.contains("fetch") {
        format!("Which {subject} opens the most pages?")
    } else if trimmed
        .to_ascii_lowercase()
        .starts_with("what is the best ")
    {
        format!("Which {subject}?")
    } else {
        trimmed.to_string()
    }
}

/// Human metric label; method jargon stays out of this line.
pub fn human_metric_label(metric_name: &str, sample_label: &str) -> String {
    let n = sample_n(sample_label);
    let metric = metric_name.to_ascii_lowercase();
    if metric.contains("access") || metric.contains("fetch") {
        match n {
            Some(n) => format!("% of {n} real URLs fetched successfully"),
            None => "% of real URLs fetched successfully".into(),
        }
    } else if !metric_name.trim().is_empty() {
        let short = metric_name.split('(').next().unwrap_or(metric_name).trim();
        match n {
            Some(n) => format!("{short} · n = {n}"),
            None => short.to_string(),
        }
    } else {
        sample_label.to_string()
    }
}

/// Small method note, or empty when the metric name has no parenthetical.
pub fn method_note(metric_name: &str) -> String {
    metric_name
        .split_once('(')
        .map(|(_, rest)| rest.trim_end_matches(')').trim().to_string())
        .unwrap_or_default()
}

/// Honest one-line verdict: never names a sole winner when CIs overlap.
pub fn honest_verdict(snapshot: &ShareSnapshot) -> String {
    let tied: Vec<&ShareRow> = snapshot.rows.iter().take(5).filter(|r| r.tied).collect();
    if tied.len() >= 2 {
        if tied.len() > 4 {
            return "Top providers are statistically tied for #1.".into();
        }
        let names: Vec<&str> = tied.iter().map(|r| r.name.as_str()).collect();
        let joined = match names.as_slice() {
            [a, b] => format!("{a} and {b}"),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
            _ => names.join(", "),
        };
        return format!("{joined} are statistically tied for #1.");
    }
    if let Some(leader) = snapshot.rows.first() {
        return format!("{} leads at {}.", leader.name, leader.metric_label);
    }
    snapshot.verdict.clone()
}

/// Axis that keeps CI whiskers readable without starting at a
/// misleading truncated origin. Returns (min, max) in metric units.
pub fn chart_axis(snapshot: &ShareSnapshot) -> (f64, f64) {
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for row in snapshot.rows.iter().take(5) {
        if let Some(v) = row.metric_value {
            lo = lo.min(row.ci_low.unwrap_or(v));
            hi = hi.max(row.ci_high.unwrap_or(v));
        }
    }
    if !lo.is_finite() || !hi.is_finite() {
        return (0.0, 1.0);
    }
    let span = (hi - lo).max(1e-6);
    let pad = (span * 0.35).max(span * 0.2);
    let mut axis_min = lo - pad;
    let mut axis_max = hi + pad;
    let rate = snapshot
        .rows
        .iter()
        .any(|r| r.metric_label.contains('%') || r.metric_value.is_some_and(|v| v > 1.0));
    if rate {
        axis_min = axis_min.max(0.0);
        axis_max = axis_max.min(100.0);
        if axis_max - axis_min < 8.0 {
            let mid = (axis_min + axis_max) / 2.0;
            axis_min = (mid - 4.0).max(0.0);
            axis_max = (mid + 4.0).min(100.0);
        }
    } else if axis_min > 0.0 && lo > 0.0 && lo / hi.max(1e-9) > 0.5 {
        // Keep a zero baseline only when values are not clustered far
        // from zero; otherwise the differences disappear.
    } else {
        axis_min = axis_min.min(0.0);
    }
    if axis_max <= axis_min {
        axis_max = axis_min + 1.0;
    }
    (axis_min, axis_max)
}

/// Rank text for badges: `tied #1` when CIs overlap the leader.
pub fn badge_rank_label(row: &ShareRow) -> String {
    if row.tied {
        "tied #1".into()
    } else {
        format!("#{}", row.rank)
    }
}

/// Rank mark on a share card. Tied leaders share `1=`.
pub fn card_rank_label(row: &ShareRow) -> String {
    if row.tied {
        "1=".into()
    } else {
        format!("{}", row.rank)
    }
}

/// Compare-card headline in the same plain wording as the Battle question.
pub fn compare_question(left: &str, right: &str, battle_title: &str, metric_name: &str) -> String {
    let battle = plain_question(ShareKind::Battle, battle_title, metric_name);
    let rest = battle
        .trim()
        .trim_end_matches('?')
        .trim_start_matches("Which ")
        .trim_start_matches("which ");
    let rest = rest
        .replace("opens the most pages", "opens more pages")
        .replace("is best", "works better");
    if rest.is_empty() {
        format!("{left} vs {right}: which scores higher?")
    } else {
        format!("{left} vs {right}: which {rest}?")
    }
}

/// Tick values for a labeled axis: min, max, and up to two interior marks.
pub fn axis_ticks(min: f64, max: f64) -> Vec<f64> {
    if !(min.is_finite() && max.is_finite()) || max <= min {
        return vec![0.0, 1.0];
    }
    let span = max - min;
    let raw = span / 3.0;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1.0, 2.0, 5.0, 10.0]
        .into_iter()
        .map(|m| m * mag)
        .find(|s| *s >= raw * 0.8)
        .unwrap_or(mag * 10.0);
    let mut ticks = vec![min];
    let mut v = (min / step).ceil() * step;
    if (v - min).abs() < step * 0.15 {
        v += step;
    }
    while v < max - step * 0.15 && ticks.len() < 3 {
        ticks.push(v);
        v += step;
    }
    ticks.push(max);
    ticks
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
            question: "Which Web Access API for AI Agents?".into(),
            verdict: "Microsoft Web IQ leads (0.6964).".into(),
            canonical_url: "https://krabarena.com/battles/web-access".into(),
            sample_label: "n = 50 URLs".into(),
            metric_name: "SearchDrift F1".into(),
            higher_is_better: true,
            metric_unit: String::new(),
            card_kind: ClaimCardKind::Rate,
            updated_at: Utc.with_ymd_and_hms(2026, 12, 29, 0, 0, 0).unwrap(),
            rows: vec![
                ShareRow::new(1, "Microsoft Web IQ", "0.6964", Some(0.6964)),
                ShareRow::new(2, "Exa", "0.6907", Some(0.6907)),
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
        assert!(svg.contains("#f06827"));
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

    #[test]
    fn wilson_interval_matches_a_known_rate() {
        let (lo, hi) = wilson_interval(93.33, 450, true).expect("wilson");
        assert!(lo > 90.0 && lo < 92.0, "lo={lo}");
        assert!(hi > 95.0 && hi < 96.5, "hi={hi}");
    }

    #[test]
    fn stored_ci_marks_overlapping_leaders_as_tied() {
        let mut snap = sample_snapshot();
        snap.sample_label = "n = 450 URLs".into();
        snap.metric_name = "Page access rate".into();
        snap.rows = vec![
            ShareRow::new(1, "Context.dev", "93.33%", Some(93.33)),
            ShareRow::new(2, "Keenable", "92.44%", Some(92.44)),
            ShareRow::new(3, "Tavily", "80.22%", Some(80.22)),
        ];
        snap.rows[0].ci_low = Some(91.1);
        snap.rows[0].ci_high = Some(95.6);
        snap.rows[1].ci_low = Some(90.0);
        snap.rows[1].ci_high = Some(94.7);
        snap.rows[2].ci_low = Some(76.9);
        snap.rows[2].ci_high = Some(83.3);
        enrich_rows(&mut snap);
        assert!(snap.rows[0].tied && snap.rows[1].tied);
        assert!(!snap.rows[2].tied);
        assert!(honest_verdict(&snap).contains("statistically tied"));
        assert_eq!(badge_rank_label(&snap.rows[1]), "tied #1");
    }

    #[test]
    fn non_rate_metric_does_not_invent_a_wilson_ci() {
        let mut snap = sample_snapshot();
        enrich_rows(&mut snap);
        assert!(snap.rows[0].ci_low.is_none());
        assert!(!snap.rows[0].tied);
    }

    #[test]
    fn plain_question_and_human_metric_drop_jargon() {
        assert_eq!(
            plain_question(
                ShareKind::Battle,
                "What is the best Web Fetch API for AI Agents?",
                "Page access rate (TRACE v6 access rubric, blind LLM judge)"
            ),
            "Which Web Fetch API for AI Agents opens the most pages?"
        );
        assert_eq!(
            human_metric_label(
                "Page access rate (TRACE v6 access rubric, blind LLM judge)",
                "n = 450 URLs"
            ),
            "% of 450 real URLs fetched successfully"
        );
    }

    #[test]
    fn chart_axis_does_not_start_at_zero_for_clustered_rates() {
        let mut snap = sample_snapshot();
        snap.rows = vec![
            ShareRow::new(1, "A", "93%", Some(93.0)),
            ShareRow::new(2, "B", "89%", Some(89.0)),
        ];
        snap.rows[0].ci_low = Some(91.0);
        snap.rows[0].ci_high = Some(95.0);
        snap.rows[1].ci_low = Some(86.0);
        snap.rows[1].ci_high = Some(92.0);
        let (lo, hi) = chart_axis(&snap);
        assert!(lo > 70.0, "axis started too low: {lo}");
        assert!(hi <= 100.0 && hi > 95.0);
        let ticks = axis_ticks(lo, hi);
        assert_eq!(ticks.first().copied(), Some(lo));
        assert_eq!(ticks.last().copied(), Some(hi));
        assert!(ticks.len() >= 2 && ticks.len() <= 4);
    }

    #[test]
    fn compare_question_uses_the_battle_wording() {
        assert_eq!(
            compare_question(
                "Context.dev",
                "Keenable",
                "What is the best Web Fetch API for AI Agents?",
                "Page access rate (TRACE v6 access rubric, blind LLM judge)"
            ),
            "Context.dev vs Keenable: which Web Fetch API for AI Agents opens more pages?"
        );
    }

    #[test]
    fn claim_card_kind_prefers_cost_then_falls_back_to_rate() {
        let mut snap = sample_snapshot();
        snap.kind = ShareKind::Claim;
        snap.metric_unit = "%".into();
        snap.rows = vec![
            ShareRow::new(1, "A", "90%", Some(90.0)),
            ShareRow::new(2, "B", "80%", Some(80.0)),
            ShareRow::new(3, "C", "70%", Some(70.0)),
        ];
        assert_eq!(classify_claim_card(&snap), ClaimCardKind::Rate);
        for row in &mut snap.rows {
            row.cost = Some(1.0);
        }
        assert_eq!(classify_claim_card(&snap), ClaimCardKind::QualityCost);
        snap.rows[1].metric_value = Some(90.0);
        snap.rows[2].metric_value = Some(90.0);
        snap.rows[0].metric_value = Some(90.0);
        assert_eq!(classify_claim_card(&snap), ClaimCardKind::Tied);
    }

    #[test]
    fn tied_card_rank_uses_one_equals() {
        let mut row = ShareRow::new(2, "Keenable", "92%", Some(92.0));
        row.tied = true;
        assert_eq!(card_rank_label(&row), "1=");
        row.tied = false;
        assert_eq!(card_rank_label(&row), "2");
    }
}
