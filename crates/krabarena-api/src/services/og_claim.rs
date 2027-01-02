//! Claim OG cards for the non-rate layouts.
//!
//! The single-metric rate card stays in `og_share`. Every other Claim
//! type lands here and reuses the shared brand header.

use fontdue::{Font, FontSettings};
use std::sync::OnceLock;
use tiny_skia::{Color, Paint, Pixmap, Transform};

use crate::services::og_brand::{BRAND_ACCENT, draw_brand_header};
use crate::services::og_image::{OG_HEIGHT, OG_WIDTH, blit_rgba, decode_logo_to_rgba};
use crate::services::share_kit::{ClaimCardKind, ShareSnapshot, method_note, sample_n};

const FONT_BOLD: &[u8] = include_bytes!("../../static/fonts/Inter-Bold.ttf");
const FONT_MEDIUM: &[u8] = include_bytes!("../../static/fonts/Inter-Medium.ttf");
const FONT_REGULAR: &[u8] = include_bytes!("../../static/fonts/Inter-Regular.ttf");
const FONT_BLACK: &[u8] = include_bytes!("../../static/fonts/Inter-Black.ttf");

const BG: [u8; 3] = [0x05, 0x07, 0x0d];
const INK: [u8; 3] = [0xea, 0xff, 0xf1];
const MUTED: [u8; 3] = [0x9f, 0xd8, 0xb4];
const TRACK: [u8; 3] = [0x16, 0x32, 0x4a];
const GOLD: [u8; 3] = [0xff, 0xd2, 0x3d];

fn font(bytes: &'static [u8]) -> Font {
    Font::from_bytes(bytes, FontSettings::default()).expect("font")
}
fn bold() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| font(FONT_BOLD))
}
fn medium() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| font(FONT_MEDIUM))
}
fn regular() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| font(FONT_REGULAR))
}
fn black() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| font(FONT_BLACK))
}

pub fn render_claim_variant(
    snapshot: &ShareSnapshot,
    logos: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, String> {
    let mut pixmap =
        Pixmap::new(OG_WIDTH, OG_HEIGHT).ok_or_else(|| "alloc OG pixmap failed".to_string())?;
    pixmap.fill(Color::from_rgba8(BG[0], BG[1], BG[2], 255));
    draw_brand_header(
        &mut pixmap,
        "CLAIM",
        |px, size, x, baseline, color, text| {
            draw_text(px, bold(), size, x, baseline, color, text);
        },
    );

    let headline = {
        let question = snapshot.question.trim();
        let lines = wrap(black(), 28.0, question, 1100.0, 3);
        if question.is_empty() || lines.len() > 2 {
            snapshot.title.clone()
        } else {
            question.to_string()
        }
    };
    let mut y = 96.0;
    for line in wrap(black(), 28.0, &headline, 1100.0, 2) {
        draw_text(&mut pixmap, black(), 28.0, 48.0, y, INK, &line);
        y += 34.0;
    }
    let takeaway = takeaway(snapshot);
    draw_text(
        &mut pixmap,
        medium(),
        18.0,
        48.0,
        y + 6.0,
        BRAND_ACCENT,
        &trunc(medium(), 18.0, &takeaway, 1100.0),
    );
    y += 30.0;
    let direction = direction_label(snapshot);
    draw_text(
        &mut pixmap,
        regular(),
        15.0,
        48.0,
        y + 4.0,
        MUTED,
        &trunc(regular(), 15.0, &direction, 1100.0),
    );
    y += 28.0;

    match snapshot.card_kind {
        ClaimCardKind::QualityCost => draw_quality_cost(&mut pixmap, snapshot, logos, y),
        ClaimCardKind::LowerBetter => draw_lower_better(&mut pixmap, snapshot, logos, y),
        ClaimCardKind::MultiMetric => draw_multi(&mut pixmap, snapshot, logos, y),
        ClaimCardKind::HeadToHead => draw_h2h(&mut pixmap, snapshot, logos, y),
        ClaimCardKind::Counts => draw_counts(&mut pixmap, snapshot, logos, y),
        ClaimCardKind::Tied => draw_tied(&mut pixmap, snapshot, logos, y),
        ClaimCardKind::Rate => {}
    }

    let mut footer = if snapshot.sample_label.is_empty() {
        snapshot.updated_at.format("%Y-%m-%d").to_string()
    } else {
        format!(
            "{}  ·  {}",
            snapshot.sample_label,
            snapshot.updated_at.format("%Y-%m-%d")
        )
    };
    let method = method_note(&snapshot.metric_name);
    if !method.is_empty() {
        footer = format!("{footer}  ·  {method}");
    }
    if let Some(note) = offchart_footer(snapshot) {
        footer = format!("{footer}  ·  {note}");
    }
    draw_text(
        &mut pixmap,
        regular(),
        14.0,
        48.0,
        598.0,
        MUTED,
        &trunc(regular(), 14.0, &footer, 900.0),
    );
    draw_text(
        &mut pixmap,
        medium(),
        18.0,
        1000.0,
        598.0,
        INK,
        "krabarena.com",
    );
    crate::services::og_image::encode_png(&pixmap)
}

fn takeaway(snapshot: &ShareSnapshot) -> String {
    match snapshot.card_kind {
        ClaimCardKind::Tied => {
            let score = snapshot
                .rows
                .first()
                .map(|r| r.metric_label.as_str())
                .unwrap_or("");
            format!("No winner — every provider scored {score}.")
        }
        ClaimCardKind::QualityCost if quality_cost_fallback(snapshot) => {
            quality_cost_fallback_takeaway(snapshot)
        }
        ClaimCardKind::QualityCost => frontier_takeaway(snapshot),
        ClaimCardKind::HeadToHead => {
            let a = &snapshot.rows[0];
            let b = snapshot.rows.get(1);
            match b {
                Some(b)
                    if a.metric_value
                        .zip(b.metric_value)
                        .is_some_and(|(av, bv)| (av - bv).abs() < 1e-9) =>
                {
                    format!("Tie — both scored {}.", a.metric_label)
                }
                Some(b) if snapshot.higher_is_better => {
                    if a.metric_value > b.metric_value {
                        format!(
                            "{} leads {} to {}.",
                            crate::services::share_kit::display_provider_name(&a.name),
                            a.metric_label,
                            b.metric_label
                        )
                    } else {
                        format!(
                            "{} leads {} to {}.",
                            crate::services::share_kit::display_provider_name(&b.name),
                            b.metric_label,
                            a.metric_label
                        )
                    }
                }
                Some(b) => {
                    if a.metric_value <= b.metric_value {
                        format!(
                            "{} is ahead, {} vs {}.",
                            crate::services::share_kit::display_provider_name(&a.name),
                            a.metric_label,
                            b.metric_label
                        )
                    } else {
                        format!(
                            "{} is ahead, {} vs {}.",
                            crate::services::share_kit::display_provider_name(&b.name),
                            b.metric_label,
                            a.metric_label
                        )
                    }
                }
                None => snapshot.verdict.clone(),
            }
        }
        ClaimCardKind::MultiMetric => multi_metric_takeaway(snapshot),
        _ => {
            if let Some(leader) = snapshot.rows.first() {
                format!(
                    "{} leads at {}.",
                    crate::services::share_kit::display_provider_name(&leader.name),
                    leader.metric_label
                )
            } else {
                snapshot.verdict.clone()
            }
        }
    }
}

fn multi_metric_takeaway(snapshot: &ShareSnapshot) -> String {
    let rows: Vec<&crate::services::share_kit::ShareRow> = snapshot.rows.iter().take(4).collect();
    let vals: Vec<f64> = rows.iter().filter_map(|r| r.metric_value).collect();
    let tied = vals.len() >= 2 && vals.iter().all(|v| (v - vals[0]).abs() < 1e-6);
    if !tied {
        return snapshot
            .rows
            .first()
            .map(|leader| {
                format!(
                    "{} leads at {}.",
                    crate::services::share_kit::display_provider_name(&leader.name),
                    leader.metric_label
                )
            })
            .unwrap_or_else(|| snapshot.verdict.clone());
    }
    let hit = rows
        .first()
        .map(|r| r.metric_label.as_str())
        .unwrap_or("the same score");
    let count = rows.len();
    let all = if count == 4 {
        "All four".to_string()
    } else {
        format!("All {count}")
    };
    if let Some((key, lower)) = next_differentiating_metric(snapshot, &rows) {
        let mut scored: Vec<(&crate::services::share_kit::ShareRow, f64)> = rows
            .iter()
            .filter_map(|r| r.extras.iter().find(|e| e.0 == key).map(|e| (*r, e.1)))
            .collect();
        scored.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        if let (Some(best), Some(next)) = (
            if lower { scored.first() } else { scored.last() },
            if lower {
                scored.get(1)
            } else {
                scored.iter().rev().nth(1)
            },
        ) {
            let name = crate::services::share_kit::display_provider_name(&best.0.name);
            let metric = crate::web::frontier_chart::humanize_metric_key(&key).to_ascii_lowercase();
            let verb = if lower { "fewest" } else { "highest" };
            return format!(
                "{all} hit {hit}; {name} uses the {verb} {metric} ({} vs {}+).",
                compact_number(best.1),
                compact_number(next.1)
            );
        }
    }
    format!("{all} hit {hit}.")
}

fn next_differentiating_metric(
    snapshot: &ShareSnapshot,
    rows: &[&crate::services::share_kit::ShareRow],
) -> Option<(String, bool)> {
    let first = rows.first()?;
    for extra in &first.extras {
        if extra_matches_headline(&extra.0, &snapshot.metric_name) {
            continue;
        }
        let vals: Vec<f64> = rows
            .iter()
            .filter_map(|r| r.extras.iter().find(|e| e.0 == extra.0).map(|e| e.1))
            .collect();
        if vals.len() == rows.len() && vals.iter().any(|v| (v - vals[0]).abs() > 1e-6) {
            return Some((extra.0.clone(), metric_lower_better(&extra.0)));
        }
    }
    None
}

fn compact_number(value: f64) -> String {
    let n = value.round() as i64;
    let raw = n.abs().to_string();
    let mut out = String::new();
    for (i, c) in raw.chars().enumerate() {
        if i > 0 && (raw.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

fn direction_label(snapshot: &ShareSnapshot) -> String {
    let metric = crate::web::frontier_chart::humanize_metric_key(
        snapshot
            .metric_name
            .split('(')
            .next()
            .unwrap_or(&snapshot.metric_name)
            .trim(),
    );
    let metric = metric.as_str();
    let dir = if snapshot.card_kind == ClaimCardKind::LowerBetter {
        if snapshot.metric_unit.eq_ignore_ascii_case("ms")
            || snapshot
                .metric_name
                .to_ascii_lowercase()
                .contains("latency")
        {
            "faster is better"
        } else {
            "lower is better"
        }
    } else if snapshot.higher_is_better {
        "higher is better"
    } else {
        "lower is better"
    };
    if snapshot.metric_unit.is_empty() {
        format!("{metric} · {dir}")
    } else {
        format!("{metric} · {} · {dir}", snapshot.metric_unit)
    }
}

fn quality_cost_fallback(snapshot: &ShareSnapshot) -> bool {
    let pairs: Vec<(usize, f64)> = snapshot
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.cost?)))
        .collect();
    if pairs.len() < 3 {
        return false;
    }
    // Scatter needs a real cost axis. Fewer than 4 distinct prices, or
    // four prices with a stacked tier of 3+ providers, becomes bars.
    let distinct = distinct_cost_count(&pairs);
    if distinct < 4 || (distinct <= 4 && max_cost_tier_size(&pairs) >= 3) {
        return true;
    }
    let protected = quality_cost_protected(snapshot);
    let outlier = crate::services::share_kit::cost_cluster_outlier(&pairs, &protected);
    let costs: Vec<f64> = pairs
        .iter()
        .filter(|(i, _)| Some(*i) != outlier)
        .map(|(_, c)| *c)
        .filter(|c| *c > 0.0)
        .collect();
    if costs.len() >= 2 {
        let lo = costs.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = costs.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        if lo > 0.0 && (hi - lo) / lo < 0.10 {
            return true;
        }
    }
    quality_within_ci(snapshot)
}

fn max_cost_tier_size(pairs: &[(usize, f64)]) -> usize {
    let mut counts = std::collections::BTreeMap::<i64, usize>::new();
    for (_, cost) in pairs {
        *counts.entry((cost * 100.0).round() as i64).or_default() += 1;
    }
    counts.values().copied().max().unwrap_or(0)
}

fn distinct_cost_count(pairs: &[(usize, f64)]) -> usize {
    let mut cents: Vec<i64> = pairs
        .iter()
        .map(|(_, cost)| (cost * 100.0).round() as i64)
        .collect();
    cents.sort_unstable();
    cents.dedup();
    cents.len()
}

fn quality_cost_fallback_takeaway(snapshot: &ShareSnapshot) -> String {
    let mut rows: Vec<&crate::services::share_kit::ShareRow> = snapshot
        .rows
        .iter()
        .filter(|r| r.cost.is_some() && r.metric_value.is_some())
        .collect();
    if rows.is_empty() {
        return snapshot.verdict.clone();
    }
    rows.sort_by(|a, b| {
        a.cost
            .partial_cmp(&b.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let cheapest_cost = rows[0].cost.unwrap_or(0.0);
    let cheapest = rows
        .iter()
        .filter(|r| (r.cost.unwrap_or(0.0) - cheapest_cost).abs() < 0.005)
        .max_by(|a, b| {
            a.metric_value
                .partial_cmp(&b.metric_value)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .copied();
    let best = rows.iter().copied().max_by(|a, b| {
        a.metric_value
            .partial_cmp(&b.metric_value)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    match (cheapest, best) {
        (Some(cheap), Some(best)) if discrete_cost_axis(snapshot) => {
            format!(
                "Cheapest tier: {} {} at {}; best tier: {} {} at {}.",
                crate::services::share_kit::display_provider_name(&cheap.name),
                cheap.metric_label,
                cheap.cost_label,
                crate::services::share_kit::display_provider_name(&best.name),
                best.metric_label,
                best.cost_label
            )
        }
        (Some(cheap), _) => format!(
            "Quality tied; {} is cheapest at {}.",
            crate::services::share_kit::display_provider_name(&cheap.name),
            cheap.cost_label
        ),
        _ => snapshot.verdict.clone(),
    }
}

fn cost_pairs(snapshot: &ShareSnapshot) -> Vec<(usize, f64)> {
    snapshot
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.cost?)))
        .collect()
}

fn discrete_cost_axis(snapshot: &ShareSnapshot) -> bool {
    let pairs = cost_pairs(snapshot);
    let distinct = distinct_cost_count(&pairs);
    distinct < 4 || (distinct <= 4 && max_cost_tier_size(&pairs) >= 3)
}

fn frontier_takeaway(snapshot: &ShareSnapshot) -> String {
    let front = pareto(snapshot);
    let best = front.iter().copied().max_by(|a, b| {
        snapshot.rows[*a]
            .metric_value
            .partial_cmp(&snapshot.rows[*b].metric_value)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let cheap = front.iter().copied().min_by(|a, b| {
        snapshot.rows[*a]
            .cost
            .partial_cmp(&snapshot.rows[*b].cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                snapshot.rows[*b]
                    .metric_value
                    .partial_cmp(&snapshot.rows[*a].metric_value)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    match (best, cheap) {
        (Some(best), Some(cheap)) => format!(
            "Best quality: {} {} at {}; cheapest: {} {} at {}.",
            shown_name(snapshot, best),
            snapshot.rows[best].metric_label,
            snapshot.rows[best].cost_label,
            shown_name(snapshot, cheap),
            snapshot.rows[cheap].metric_label,
            snapshot.rows[cheap].cost_label
        ),
        _ => snapshot.verdict.clone(),
    }
}

fn quality_cost_protected(snapshot: &ShareSnapshot) -> Vec<usize> {
    let mut protected = pareto(snapshot);
    if let Some(leader) = snapshot
        .rows
        .iter()
        .enumerate()
        .max_by(|a, b| {
            a.1.metric_value
                .partial_cmp(&b.1.metric_value)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(i, _)| i)
    {
        protected.push(leader);
    }
    protected
}

fn quality_within_ci(snapshot: &ShareSnapshot) -> bool {
    let rows: Vec<&crate::services::share_kit::ShareRow> = snapshot
        .rows
        .iter()
        .filter(|r| r.metric_value.is_some() && r.ci_low.is_some() && r.ci_high.is_some())
        .collect();
    if rows.len() < 3
        || rows.len()
            != snapshot
                .rows
                .iter()
                .filter(|r| r.metric_value.is_some())
                .count()
    {
        return false;
    }
    for (i, a) in rows.iter().enumerate() {
        for b in rows.iter().skip(i + 1) {
            let (Some(alo), Some(ahi), Some(blo), Some(bhi)) =
                (a.ci_low, a.ci_high, b.ci_low, b.ci_high)
            else {
                return false;
            };
            if ahi < blo || bhi < alo {
                return false;
            }
        }
    }
    true
}

fn draw_quality_cost(
    pixmap: &mut Pixmap,
    snapshot: &ShareSnapshot,
    logos: &[Option<Vec<u8>>],
    top: f32,
) {
    if quality_cost_fallback(snapshot) {
        draw_quality_cost_bars(pixmap, snapshot, logos, top);
        return;
    }
    let points: Vec<(usize, f64, f64)> = snapshot
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.cost?, r.metric_value?)))
        .collect();
    if points.len() < 3 {
        draw_lower_better(pixmap, snapshot, logos, top);
        return;
    }
    let left = 150.0;
    let right = 980.0;
    let bottom = 500.0;
    let chart_top = top + 36.0;
    let front = pareto(snapshot);
    let protected = quality_cost_protected(snapshot);
    let cost_pairs: Vec<(usize, f64)> = points.iter().map(|(i, c, _)| (*i, *c)).collect();
    let outlier = crate::services::share_kit::cost_cluster_outlier(&cost_pairs, &protected);
    let plotted_costs: Vec<f64> = points
        .iter()
        .filter(|(i, _, _)| Some(*i) != outlier)
        .map(|p| p.1)
        .collect();
    let plotted_quals: Vec<f64> = points
        .iter()
        .filter(|(i, _, _)| Some(*i) != outlier)
        .map(|p| p.2)
        .collect();
    let cmin_raw = plotted_costs.iter().copied().fold(f64::INFINITY, f64::min);
    let cmax_raw = plotted_costs
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let positive: Vec<f64> = plotted_costs.iter().copied().filter(|c| *c > 0.0).collect();
    let log = plotted_costs.iter().all(|c| *c > 0.0)
        && crate::services::share_kit::span_needs_log(&positive);
    let cpad =
        ((cmax_raw - cmin_raw) * 0.08).max(if log { cmin_raw.max(0.01) * 0.08 } else { 0.02 });
    let cmin = if log {
        (cmin_raw - cpad).max(1e-6)
    } else {
        (cmin_raw - cpad).max(0.0)
    };
    let cmax = cmax_raw + cpad;
    let mut qmin = plotted_quals.iter().copied().fold(f64::INFINITY, f64::min);
    let mut qmax = plotted_quals
        .iter()
        .copied()
        .fold(f64::NEG_INFINITY, f64::max);
    let qpad = ((qmax - qmin) * 0.10).max(if qmax <= 2.0 { 0.02 } else { 0.4 });
    let raw_qmin = qmin;
    qmin -= qpad;
    qmax += qpad;
    if raw_qmin >= 0.0 {
        qmin = qmin.max(0.0);
    }
    let x_of = |c: f64| {
        let t = if log {
            (c.max(1e-6).ln() - cmin.max(1e-6).ln()) / (cmax.ln() - cmin.max(1e-6).ln()).max(1e-9)
        } else {
            (c - cmin) / (cmax - cmin).max(1e-9)
        };
        left + (right - left) * t.clamp(0.0, 1.0) as f32
    };
    fill(pixmap, left, chart_top, 1.0, bottom - chart_top, TRACK);
    fill(pixmap, left, bottom, right - left, 1.0, TRACK);
    let x_ticks = if log {
        crate::services::share_kit::log_axis_ticks(cmin, cmax)
    } else {
        crate::services::share_kit::axis_ticks(cmin, cmax)
    };
    for tick in x_ticks {
        let x = x_of(tick);
        fill(pixmap, x, bottom, 1.0, 6.0, MUTED);
        let label = if tick >= 10.0 {
            format!("${tick:.0}")
        } else {
            format!("${tick:.2}")
        };
        let w = text_width(regular(), 12.0, &label);
        draw_text(
            pixmap,
            regular(),
            12.0,
            x - w / 2.0,
            bottom + 18.0,
            MUTED,
            &label,
        );
    }
    let y_unit = if snapshot.metric_unit.contains('%')
        || snapshot.rows.iter().any(|r| r.metric_label.contains('%'))
    {
        "%"
    } else {
        snapshot.metric_unit.as_str()
    };
    let data_qmin = plotted_quals.iter().copied().fold(f64::INFINITY, f64::min);
    let mut y_ticks = crate::services::share_kit::axis_ticks(qmin, qmax);
    let snapped = crate::services::share_kit::snap_axis_min_to_tick(qmin, data_qmin, &y_ticks);
    if (snapped - qmin).abs() > 1e-9 {
        qmin = snapped;
        y_ticks = crate::services::share_kit::axis_ticks(qmin, qmax);
    }
    let y_of = |q: f64| {
        let t = (q - qmin) / (qmax - qmin).max(1e-9);
        bottom - (bottom - chart_top) * t as f32
    };
    for tick in y_ticks.iter().copied() {
        let y = y_of(tick);
        fill(pixmap, left - 6.0, y, 6.0, 1.0, MUTED);
        let label = if y_unit == "%" {
            format!("{tick:.0}%")
        } else if qmax <= 2.0 {
            format!("{tick:.2}")
        } else if y_unit.is_empty() {
            format!("{tick:.0}")
        } else {
            format!("{tick:.1}")
        };
        draw_text(pixmap, regular(), 12.0, 78.0, y + 4.0, MUTED, &label);
    }
    let cost_metric = if snapshot.rows.iter().any(|r| r.cost_label.contains("/1k")) {
        "cost_usd_per_1000"
    } else {
        "cost"
    };
    let x_title = crate::services::share_kit::plain_axis_title(cost_metric, "$");
    draw_text(
        pixmap,
        regular(),
        13.0,
        left,
        bottom + 36.0,
        MUTED,
        &x_title,
    );
    let y_title = crate::services::share_kit::plain_axis_title(&snapshot.metric_name, y_unit);
    draw_text(
        pixmap,
        regular(),
        12.0,
        48.0,
        chart_top - 18.0,
        MUTED,
        &y_title,
    );
    let mut better_x = 48.0 + text_width(regular(), 12.0, &y_title) + 18.0;
    if let Some(note) = crate::services::share_kit::axis_origin_note_from_ticks(&y_ticks, y_unit) {
        let note_x = 48.0 + text_width(regular(), 12.0, &y_title) + 12.0;
        draw_text(
            pixmap,
            regular(),
            12.0,
            note_x,
            chart_top - 18.0,
            MUTED,
            &note,
        );
        better_x = note_x + text_width(regular(), 12.0, &note) + 16.0;
    }
    line(
        pixmap,
        better_x + 12.0,
        chart_top - 8.0,
        better_x,
        chart_top - 20.0,
        GOLD,
    );
    line(
        pixmap,
        better_x,
        chart_top - 20.0,
        better_x + 8.0,
        chart_top - 20.0,
        GOLD,
    );
    line(
        pixmap,
        better_x,
        chart_top - 20.0,
        better_x,
        chart_top - 12.0,
        GOLD,
    );
    draw_text(
        pixmap,
        bold(),
        13.0,
        better_x + 16.0,
        chart_top - 12.0,
        GOLD,
        "better",
    );

    let mut ordered = front.clone();
    ordered.retain(|i| Some(*i) != outlier);
    ordered.sort_by(|a, b| {
        snapshot.rows[*a]
            .cost
            .partial_cmp(&snapshot.rows[*b].cost)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    for pair in ordered.windows(2) {
        let a = &snapshot.rows[pair[0]];
        let b = &snapshot.rows[pair[1]];
        if let (Some(ca), Some(qa), Some(cb), Some(qb)) =
            (a.cost, a.metric_value, b.cost, b.metric_value)
        {
            let (x0, y0, x1, y1) = (x_of(ca), y_of(qa), x_of(cb), y_of(qb));
            line(pixmap, x0, y0, x1, y0, BRAND_ACCENT);
            line(pixmap, x1, y0, x1, y1, BRAND_ACCENT);
        }
    }

    let logo = 40.0;
    let mut marks: Vec<(usize, f32, f32, bool)> = points
        .iter()
        .map(|(i, cost, qual)| {
            let edge = outlier == Some(*i);
            let x = if edge { 1122.0 } else { x_of(*cost) };
            let y = y_of(*qual);
            (*i, x, y, edge)
        })
        .collect();
    repel_logos(
        &mut marks,
        logo * 1.45,
        left + 28.0,
        right - 28.0,
        chart_top + 28.0,
        bottom - 28.0,
    );
    for (i, x, y, edge) in &marks {
        let ring = if front.contains(i) {
            GOLD
        } else {
            [0x2a, 0x4a, 0x3c]
        };
        fill(
            pixmap,
            *x - logo / 2.0 - 3.0,
            *y - logo / 2.0 - 3.0,
            logo + 6.0,
            logo + 6.0,
            ring,
        );
        draw_logo(
            pixmap,
            logos.get(*i).and_then(|b| b.as_deref()),
            *x - logo / 2.0,
            *y - logo / 2.0,
            logo,
            &snapshot.rows[*i],
        );
        if *edge {
            // Park the outlier in the right gutter so it cannot sit on a
            // plotted logo. The footer still names the provider.
            draw_text(pixmap, bold(), 16.0, right + 10.0, *y + 5.0, GOLD, "→");
            let value = format!(
                "{} {}",
                snapshot.rows[*i].cost_label, snapshot.rows[*i].metric_label
            );
            let lw = text_width(bold(), 11.0, &value);
            let lx = (*x - lw / 2.0).clamp(right + 28.0, 1192.0 - lw);
            let ly = *y + logo / 2.0 + 14.0;
            if ly < bottom - 2.0 {
                draw_text(pixmap, bold(), 11.0, lx, ly, GOLD, &value);
            }
        }
    }
}

fn repel_logos(
    marks: &mut [(usize, f32, f32, bool)],
    min_dist: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
) {
    // Same-cost columns get deterministic vertical slots before pairwise nudges.
    let mut order: Vec<usize> = (0..marks.len()).filter(|i| !marks[*i].3).collect();
    order.sort_by(|a, b| {
        marks[*a]
            .1
            .partial_cmp(&marks[*b].1)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for idx in order {
        if let Some(group) = groups.last_mut()
            && (marks[idx].1 - marks[group[0]].1).abs() < min_dist
        {
            group.push(idx);
        } else {
            groups.push(vec![idx]);
        }
    }
    for group in groups {
        if group.len() < 2 {
            continue;
        }
        let mut group = group;
        group.sort_by(|a, b| {
            marks[*a]
                .2
                .partial_cmp(&marks[*b].2)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let mid = group.iter().map(|i| marks[*i].2).sum::<f32>() / group.len() as f32;
        let start = mid - min_dist * (group.len() as f32 - 1.0) / 2.0;
        for (slot, idx) in group.iter().enumerate() {
            marks[*idx].2 = (start + slot as f32 * min_dist).clamp(top, bottom);
        }
    }
    for _ in 0..32 {
        let mut moved = false;
        for i in 0..marks.len() {
            if marks[i].3 {
                continue;
            }
            for j in (i + 1)..marks.len() {
                if marks[j].3 {
                    continue;
                }
                let dx = marks[j].1 - marks[i].1;
                let dy = marks[j].2 - marks[i].2;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist >= min_dist {
                    continue;
                }
                let (ux, uy) = if dist < 0.5 {
                    (0.0, 1.0)
                } else {
                    (dx / dist, dy / dist)
                };
                let push = (min_dist - dist.max(0.5)) / 2.0 + 0.5;
                marks[i].1 = (marks[i].1 - ux * push).clamp(left, right);
                marks[i].2 = (marks[i].2 - uy * push).clamp(top, bottom);
                marks[j].1 = (marks[j].1 + ux * push).clamp(left, right);
                marks[j].2 = (marks[j].2 + uy * push).clamp(top, bottom);
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
}

fn draw_quality_cost_bars(
    pixmap: &mut Pixmap,
    snapshot: &ShareSnapshot,
    logos: &[Option<Vec<u8>>],
    top: f32,
) {
    let mut rows: Vec<(usize, &crate::services::share_kit::ShareRow)> =
        snapshot.rows.iter().enumerate().collect();
    rows.sort_by(|a, b| {
        a.1.cost
            .partial_cmp(&b.1.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(
                b.1.metric_value
                    .partial_cmp(&a.1.metric_value)
                    .unwrap_or(std::cmp::Ordering::Equal),
            )
    });
    rows.truncate(10);
    let vals: Vec<f64> = rows.iter().filter_map(|(_, r)| r.metric_value).collect();
    let raw_min = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let raw_max = vals.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let pad = ((raw_max - raw_min) * 0.15).max(1.0);
    let mut axis_min = (raw_min - pad).max(0.0);
    let axis_max = raw_max + pad;
    let mut ticks = crate::services::share_kit::axis_ticks(axis_min, axis_max);
    let snapped = crate::services::share_kit::snap_axis_min_to_tick(axis_min, raw_min, &ticks);
    if (snapped - axis_min).abs() > 1e-9 {
        axis_min = snapped;
        ticks = crate::services::share_kit::axis_ticks(axis_min, axis_max);
    }
    let bar_x = 340.0;
    let bar_w = 520.0;
    let compact = rows.len() > 6;
    let row_h = if compact { 34.0 } else { 48.0 };
    let logo_size = if compact { 24.0 } else { 32.0 };
    let name_size = if compact { 14.0 } else { 16.0 };
    for (slot, (i, row)) in rows.iter().enumerate() {
        let y = top + 8.0 + slot as f32 * row_h;
        draw_logo(
            pixmap,
            logos.get(*i).and_then(|b| b.as_deref()),
            48.0,
            y + if compact { 4.0 } else { 8.0 },
            logo_size,
            row,
        );
        let name = shown_name(snapshot, *i);
        draw_text(
            pixmap,
            medium(),
            name_size,
            90.0,
            y + if compact { 22.0 } else { 30.0 },
            INK,
            &trunc(medium(), name_size, &name, 230.0),
        );
        fill(
            pixmap,
            bar_x,
            y + if compact { 10.0 } else { 16.0 },
            bar_w,
            if compact { 14.0 } else { 18.0 },
            TRACK,
        );
        if let Some(v) = row.metric_value {
            let frac = bar_frac(v, axis_min, axis_max, false);
            fill(
                pixmap,
                bar_x,
                y + if compact { 10.0 } else { 16.0 },
                (bar_w * frac).max(2.0),
                if compact { 14.0 } else { 18.0 },
                BRAND_ACCENT,
            );
        }
        draw_text(
            pixmap,
            bold(),
            if compact { 13.0 } else { 15.0 },
            880.0,
            y + if compact { 22.0 } else { 30.0 },
            INK,
            &row.metric_label,
        );
        if !row.cost_label.is_empty() {
            draw_text(
                pixmap,
                medium(),
                if compact { 12.0 } else { 14.0 },
                1000.0,
                y + if compact { 22.0 } else { 30.0 },
                MUTED,
                &row.cost_label,
            );
        }
    }
    let axis_y = top + 8.0 + rows.len() as f32 * row_h + 4.0;
    fill(pixmap, bar_x, axis_y, bar_w, 1.0, TRACK);
    let unit = if snapshot.rows.iter().any(|r| r.metric_label.contains('%')) {
        "%"
    } else {
        snapshot.metric_unit.as_str()
    };
    for tick in ticks.iter().copied() {
        let x = bar_x + bar_w * bar_frac(tick, axis_min, axis_max, false);
        let label = if unit == "%" {
            format!("{tick:.0}%")
        } else {
            format!("{tick:.0}")
        };
        draw_text(
            pixmap,
            regular(),
            12.0,
            x - 10.0,
            axis_y + 16.0,
            MUTED,
            &label,
        );
    }
    let title = crate::services::share_kit::plain_axis_title(&snapshot.metric_name, unit);
    draw_text(pixmap, regular(), 12.0, bar_x, axis_y + 32.0, MUTED, &title);
    if let Some(note) = crate::services::share_kit::axis_origin_note_from_ticks(&ticks, unit) {
        let note_x = bar_x + text_width(regular(), 12.0, &title) + 16.0;
        draw_text(pixmap, regular(), 12.0, note_x, axis_y + 32.0, MUTED, &note);
    }
    draw_text(
        pixmap,
        regular(),
        12.0,
        1000.0,
        axis_y + 16.0,
        MUTED,
        "cost",
    );
}

fn bar_frac(value: f64, min: f64, max: f64, log: bool) -> f32 {
    if log && value > 0.0 && min > 0.0 && max > min {
        (((value.ln() - min.ln()) / (max.ln() - min.ln())).clamp(0.0, 1.0)) as f32
    } else if max > min {
        (((value - min) / (max - min)).clamp(0.0, 1.0)) as f32
    } else {
        0.0
    }
}

fn offchart_footer(snapshot: &ShareSnapshot) -> Option<String> {
    let pairs: Vec<(usize, f64)> = snapshot
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.cost.or(r.metric_value)?)))
        .collect();
    let leader = snapshot.rows.first().map(|_| 0usize);
    let protected: Vec<usize> = leader.into_iter().chain(pareto(snapshot)).collect();
    if snapshot.card_kind == ClaimCardKind::QualityCost && quality_cost_fallback(snapshot) {
        return None;
    }
    let idx = if snapshot.card_kind == ClaimCardKind::QualityCost {
        crate::services::share_kit::cost_cluster_outlier(&pairs, &protected)?
    } else {
        crate::services::share_kit::offchart_outlier(&pairs, &protected)?
    };
    let row = snapshot.rows.get(idx)?;
    let value = if row.cost_label.is_empty() {
        row.metric_label.clone()
    } else {
        format!("{}, {}", row.cost_label, row.metric_label)
    };
    Some(format!(
        "1 provider off-chart: {} → {value}",
        shown_name(snapshot, idx)
    ))
}

fn shown_name(snapshot: &ShareSnapshot, i: usize) -> String {
    let names: Vec<String> = snapshot.rows.iter().map(|r| r.name.clone()).collect();
    crate::services::share_kit::display_provider_names(&names)
        .get(i)
        .cloned()
        .unwrap_or_else(|| {
            snapshot
                .rows
                .get(i)
                .map(|r| r.name.clone())
                .unwrap_or_default()
        })
}

fn pareto(snapshot: &ShareSnapshot) -> Vec<usize> {
    // Skyline: sort by cost, keep a point only when its quality is
    // strictly better than every cheaper-or-equal point.
    let mut pts: Vec<(usize, f64, f64)> = snapshot
        .rows
        .iter()
        .enumerate()
        .filter_map(|(i, row)| Some((i, row.cost?, row.metric_value?)))
        .collect();
    pts.sort_by(|a, b| {
        a.1.partial_cmp(&b.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then({
                if snapshot.higher_is_better {
                    b.2.partial_cmp(&a.2)
                } else {
                    a.2.partial_cmp(&b.2)
                }
                .unwrap_or(std::cmp::Ordering::Equal)
            })
    });
    let mut out = Vec::new();
    let mut best: Option<f64> = None;
    for (i, _, q) in pts {
        let keep = match best {
            None => true,
            Some(prev) if snapshot.higher_is_better => q > prev,
            Some(prev) => q < prev,
        };
        if keep {
            out.push(i);
            best = Some(q);
        }
    }
    out
}

fn draw_lower_better(
    pixmap: &mut Pixmap,
    snapshot: &ShareSnapshot,
    logos: &[Option<Vec<u8>>],
    top: f32,
) {
    let best = snapshot
        .rows
        .iter()
        .take(5)
        .filter_map(|r| r.metric_value)
        .fold(f64::INFINITY, f64::min);
    let best_idx = snapshot
        .rows
        .iter()
        .take(5)
        .position(|r| r.metric_value.is_some_and(|v| (v - best).abs() < 1e-9));
    let pairs: Vec<(usize, f64)> = snapshot
        .rows
        .iter()
        .take(5)
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.p95.or(r.metric_value)?)))
        .collect();
    let protected: Vec<usize> = best_idx.into_iter().collect();
    let outlier = crate::services::share_kit::offchart_outlier(&pairs, &protected);
    let plotted: Vec<f64> = pairs
        .iter()
        .filter(|(i, _)| Some(*i) != outlier)
        .map(|(_, v)| *v)
        .collect();
    let log = crate::services::share_kit::span_needs_log(&plotted);
    let raw_min = plotted.iter().copied().fold(f64::INFINITY, f64::min);
    let raw_max = plotted.iter().copied().fold(0.0, f64::max).max(1e-9);
    let clustered = raw_min > 0.0 && raw_min / raw_max > 0.7;
    let (axis_min, axis_max) = if log {
        ((raw_min * 0.8).max(1e-6), raw_max * 1.15)
    } else if clustered {
        let pad = (raw_max - raw_min).max(raw_max * 0.08) * 0.2;
        ((raw_min - pad).max(0.0), raw_max + pad)
    } else {
        (0.0, raw_max * 1.08)
    };
    let row_h = 52.0;
    let bar_x = 330.0;
    let bar_w = 560.0;
    let unit = if snapshot.metric_unit.is_empty() {
        ""
    } else {
        snapshot.metric_unit.as_str()
    };
    let axis_y = top + 16.0;
    let ticks = if log {
        crate::services::share_kit::log_axis_ticks(axis_min, axis_max)
    } else {
        crate::services::share_kit::axis_ticks(axis_min, axis_max)
    };
    for tick in ticks.iter().copied() {
        let frac = bar_frac(tick, axis_min, axis_max, log);
        let x = bar_x + bar_w * frac;
        let label = if unit.is_empty() {
            format!("{tick:.0}")
        } else {
            format!("{tick:.0} {unit}")
        };
        draw_text(pixmap, regular(), 12.0, x - 12.0, axis_y, MUTED, &label);
    }
    let title = crate::services::share_kit::plain_axis_title(&snapshot.metric_name, unit);
    draw_text(pixmap, regular(), 12.0, bar_x, axis_y + 14.0, MUTED, &title);
    if let Some(note) = crate::services::share_kit::axis_origin_note_from_ticks(&ticks, unit) {
        let note_x = bar_x + text_width(regular(), 12.0, &title) + 16.0;
        draw_text(pixmap, regular(), 12.0, note_x, axis_y + 14.0, MUTED, &note);
    }
    if snapshot.rows.iter().any(|r| r.p95.is_some()) {
        draw_text(pixmap, regular(), 12.0, 980.0, axis_y, GOLD, "| p95");
    }
    for (i, row) in snapshot.rows.iter().take(5).enumerate() {
        let y = top + 40.0 + i as f32 * row_h;
        draw_logo(
            pixmap,
            logos.get(i).and_then(|b| b.as_deref()),
            48.0,
            y + 8.0,
            28.0,
            row,
        );
        let name = shown_name(snapshot, i);
        draw_text(
            pixmap,
            medium(),
            18.0,
            88.0,
            y + 28.0,
            INK,
            &trunc(medium(), 18.0, &name, 220.0),
        );
        fill(pixmap, bar_x, y + 16.0, bar_w, 18.0, TRACK);
        let is_best = row.metric_value.is_some_and(|v| (v - best).abs() < 1e-9);
        if outlier == Some(i) {
            draw_text(
                pixmap,
                bold(),
                14.0,
                bar_x,
                y + 30.0,
                GOLD,
                &format!("→ {}", row.metric_label),
            );
        } else if let Some(v) = row.metric_value {
            let frac = bar_frac(v, axis_min, axis_max, log);
            let color = if is_best { GOLD } else { BRAND_ACCENT };
            if frac > 0.0 {
                fill(
                    pixmap,
                    bar_x,
                    y + 16.0,
                    (bar_w * frac).max(2.0),
                    18.0,
                    color,
                );
            }
            if let Some(p95) = row.p95 {
                let px = bar_x + bar_w * bar_frac(p95, axis_min, axis_max, log);
                fill(pixmap, px, y + 10.0, 2.0, 30.0, GOLD);
            }
        }
        draw_text(
            pixmap,
            bold(),
            16.0,
            910.0,
            y + 30.0,
            if is_best { GOLD } else { INK },
            &row.metric_label,
        );
    }
}

fn draw_multi(pixmap: &mut Pixmap, snapshot: &ShareSnapshot, logos: &[Option<Vec<u8>>], top: f32) {
    let rows: Vec<_> = snapshot.rows.iter().take(4).collect();
    let mut columns: Vec<(String, String, bool)> = vec![(
        snapshot.metric_name.clone(),
        column_header(
            &snapshot.metric_name,
            &snapshot.metric_unit,
            !snapshot.higher_is_better,
        ),
        !snapshot.higher_is_better,
    )];
    if let Some(first) = rows.first() {
        for extra in &first.extras {
            if columns.len() >= 4 {
                break;
            }
            if extra_matches_headline(&extra.0, &snapshot.metric_name) {
                continue;
            }
            let lower = metric_lower_better(&extra.0);
            columns.push((extra.0.clone(), column_header(&extra.0, "", lower), lower));
        }
    }
    let col_w = 200.0;
    for (mi, (_, header, _)) in columns.iter().enumerate() {
        let x = 250.0 + mi as f32 * col_w;
        draw_text(
            pixmap,
            regular(),
            12.0,
            x,
            top + 8.0,
            MUTED,
            &trunc(regular(), 12.0, header, 190.0),
        );
        let (cmin, cmax, log) = column_domain(snapshot, mi, &columns[mi].0);
        let ticks = if log {
            crate::services::share_kit::log_axis_ticks(cmin.max(1e-6), cmax)
        } else {
            crate::services::share_kit::axis_ticks(cmin, cmax)
        };
        let shown: Vec<f64> = if ticks.len() > 3 {
            vec![ticks[0], ticks[ticks.len() / 2], ticks[ticks.len() - 1]]
        } else {
            ticks
        };
        let scale = shown
            .iter()
            .map(|t| format_tick(*t))
            .collect::<Vec<_>>()
            .join(" · ");
        draw_text(
            pixmap,
            regular(),
            10.0,
            x,
            top + 20.0,
            MUTED,
            &trunc(regular(), 10.0, &scale, 180.0),
        );
    }
    for (ri, row) in rows.iter().enumerate() {
        let y = top + 32.0 + ri as f32 * 72.0;
        let idx = snapshot
            .rows
            .iter()
            .position(|r| r.name == row.name)
            .unwrap_or(ri);
        draw_logo(
            pixmap,
            logos.get(idx).and_then(|b| b.as_deref()),
            48.0,
            y + 10.0,
            28.0,
            row,
        );
        let name = shown_name(snapshot, idx);
        draw_text(
            pixmap,
            medium(),
            15.0,
            84.0,
            y + 30.0,
            INK,
            &trunc(medium(), 15.0, &name, 150.0),
        );
        for (mi, (key, _, lower)) in columns.iter().enumerate() {
            let (value, label) = if mi == 0 {
                (row.metric_value.unwrap_or(0.0), row.metric_label.clone())
            } else if let Some(extra) = row.extras.iter().find(|e| e.0 == *key) {
                (extra.1, extra.2.clone())
            } else {
                continue;
            };
            let x = 250.0 + mi as f32 * col_w;
            let best = column_best(snapshot, mi, key, *lower);
            let is_best = (value - best).abs() < 1e-6;
            let (cmin, cmax, log) = column_domain(snapshot, mi, &columns[mi].0);
            if value.abs() > 1e-9 {
                fill(pixmap, x, y + 16.0, 120.0, 12.0, TRACK);
                let frac = bar_frac(value.abs(), cmin, cmax, log);
                fill(
                    pixmap,
                    x,
                    y + 16.0,
                    (120.0 * frac).max(2.0),
                    12.0,
                    if is_best { GOLD } else { BRAND_ACCENT },
                );
            }
            draw_text(
                pixmap,
                bold(),
                12.0,
                x,
                y + 46.0,
                if is_best { GOLD } else { INK },
                &label,
            );
        }
    }
}

fn column_header(key: &str, unit: &str, lower: bool) -> String {
    let name = crate::web::frontier_chart::humanize_metric_key(key);
    let unit = if !unit.is_empty() {
        unit.to_string()
    } else {
        let k = key.to_ascii_lowercase();
        if k.contains("pct") || k.contains("rate") || k.contains("percent") {
            "%".into()
        } else if k.contains("ms") {
            "ms".into()
        } else if k.contains("token") {
            "tokens".into()
        } else {
            String::new()
        }
    };
    let arrow = if lower { "↓" } else { "↑" };
    if unit.is_empty()
        || name
            .to_ascii_lowercase()
            .contains(&unit.to_ascii_lowercase())
    {
        format!("{name} {arrow}")
    } else {
        format!("{name} ({unit}) {arrow}")
    }
}

fn extra_matches_headline(extra: &str, headline: &str) -> bool {
    let a = extra.to_ascii_lowercase().replace(['_', ' '], "");
    let b = headline
        .split('(')
        .next()
        .unwrap_or(headline)
        .to_ascii_lowercase()
        .replace(['_', ' '], "");
    !a.is_empty() && (a == b || b.contains(&a) || a.contains(&b))
}

fn metric_lower_better(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("token")
        || k.contains("stale")
        || k.contains("latency")
        || k.contains("cost")
        || k.contains("error")
        || k.contains("fail")
        || k.contains("ms")
}

fn column_best(snapshot: &ShareSnapshot, mi: usize, key: &str, lower: bool) -> f64 {
    let vals: Vec<f64> = snapshot
        .rows
        .iter()
        .take(4)
        .filter_map(|r| {
            if mi == 0 {
                r.metric_value
            } else {
                r.extras.iter().find(|e| e.0 == key).map(|e| e.1)
            }
        })
        .collect();
    if lower {
        vals.into_iter().fold(f64::INFINITY, f64::min)
    } else {
        vals.into_iter().fold(f64::NEG_INFINITY, f64::max)
    }
}

fn column_domain(snapshot: &ShareSnapshot, mi: usize, key: &str) -> (f64, f64, bool) {
    let vals: Vec<f64> = snapshot
        .rows
        .iter()
        .take(4)
        .filter_map(|r| {
            if mi == 0 {
                r.metric_value.map(f64::abs)
            } else {
                r.extras.iter().find(|e| e.0 == key).map(|e| e.1.abs())
            }
        })
        .collect();
    let log = crate::services::share_kit::span_needs_log(&vals);
    let raw_min = vals.iter().copied().fold(f64::INFINITY, f64::min);
    let raw_max = vals.iter().copied().fold(0.0, f64::max).max(1e-9);
    if vals.iter().all(|v| (v - raw_max).abs() < 1e-6) {
        (0.0, raw_max.max(1.0), false)
    } else if log {
        ((raw_min * 0.8).max(1e-6), raw_max * 1.1, true)
    } else if raw_min.is_finite() && raw_min > 0.0 && raw_min / raw_max > 0.7 {
        let pad = (raw_max - raw_min).max(raw_max * 0.05) * 0.2;
        ((raw_min - pad).max(0.0), raw_max + pad, false)
    } else {
        (0.0, raw_max.max(1.0), false)
    }
}

fn format_tick(v: f64) -> String {
    if v >= 100.0 || (v - v.round()).abs() < 0.05 {
        format!("{:.0}", v.round())
    } else if v >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn draw_h2h(pixmap: &mut Pixmap, snapshot: &ShareSnapshot, logos: &[Option<Vec<u8>>], top: f32) {
    for (i, row) in snapshot.rows.iter().take(2).enumerate() {
        let x = 80.0 + i as f32 * 560.0;
        let winner = is_h2h_winner(snapshot, i);
        fill(
            pixmap,
            x,
            top + 20.0,
            500.0,
            280.0,
            if winner { [0x1a, 0x28, 0x22] } else { TRACK },
        );
        draw_logo(
            pixmap,
            logos.get(i).and_then(|b| b.as_deref()),
            x + 24.0,
            top + 44.0,
            48.0,
            row,
        );
        draw_text(
            pixmap,
            bold(),
            26.0,
            x + 88.0,
            top + 78.0,
            INK,
            &trunc(
                bold(),
                26.0,
                &crate::services::share_kit::display_provider_name(&row.name),
                380.0,
            ),
        );
        draw_text(
            pixmap,
            black(),
            48.0,
            x + 24.0,
            top + 180.0,
            if winner { GOLD } else { INK },
            &row.metric_label,
        );
        if winner {
            draw_text(
                pixmap,
                medium(),
                16.0,
                x + 24.0,
                top + 230.0,
                BRAND_ACCENT,
                "ahead",
            );
        }
    }
    let vals: Vec<f64> = snapshot
        .rows
        .iter()
        .take(2)
        .filter_map(|r| r.metric_value)
        .collect();
    if vals.len() == 2 {
        let log = crate::services::share_kit::span_needs_log(&vals);
        let raw_min = vals.iter().copied().fold(f64::INFINITY, f64::min);
        let raw_max = vals.iter().copied().fold(0.0, f64::max).max(1e-9);
        let (axis_min, axis_max) = if log {
            ((raw_min * 0.8).max(1e-6), raw_max * 1.15)
        } else {
            (0.0, raw_max * 1.08)
        };
        let bar_x = 80.0;
        let bar_w = 1040.0;
        let y = top + 320.0;
        fill(pixmap, bar_x, y, bar_w, 1.0, TRACK);
        let ticks = if log {
            crate::services::share_kit::log_axis_ticks(axis_min, axis_max)
        } else {
            crate::services::share_kit::axis_ticks(axis_min, axis_max)
        };
        let unit = snapshot.metric_unit.as_str();
        for tick in ticks {
            let x = bar_x + bar_w * bar_frac(tick, axis_min, axis_max, log);
            let label = if unit.is_empty() {
                format_tick(tick)
            } else {
                format!("{} {unit}", format_tick(tick))
            };
            draw_text(pixmap, regular(), 12.0, x - 10.0, y + 16.0, MUTED, &label);
        }
        let title = if unit.is_empty() {
            crate::services::share_kit::plain_axis_title(&snapshot.metric_name, unit)
        } else {
            format!("Score ({unit})")
        };
        draw_text(
            pixmap,
            regular(),
            12.0,
            bar_x + 80.0,
            y + 34.0,
            MUTED,
            &title,
        );
        for (i, row) in snapshot.rows.iter().take(2).enumerate() {
            if let Some(v) = row.metric_value {
                let x = bar_x + bar_w * bar_frac(v, axis_min, axis_max, log);
                fill(
                    pixmap,
                    x,
                    y - 8.0,
                    3.0,
                    16.0,
                    if i == 0 { GOLD } else { BRAND_ACCENT },
                );
            }
        }
    }
}

fn is_h2h_winner(snapshot: &ShareSnapshot, i: usize) -> bool {
    let Some(a) = snapshot.rows.first().and_then(|r| r.metric_value) else {
        return false;
    };
    let Some(b) = snapshot.rows.get(1).and_then(|r| r.metric_value) else {
        return false;
    };
    if (a - b).abs() < 1e-9 {
        return false;
    }
    let first_wins = if snapshot.higher_is_better {
        a > b
    } else {
        a < b
    };
    if i == 0 { first_wins } else { !first_wins }
}

fn draw_counts(pixmap: &mut Pixmap, snapshot: &ShareSnapshot, logos: &[Option<Vec<u8>>], top: f32) {
    let n = sample_n(&snapshot.sample_label)
        .or_else(|| sample_n(&snapshot.metric_unit))
        .or_else(|| sample_n(&snapshot.metric_name));
    let row_h = 58.0;
    for (i, row) in snapshot.rows.iter().take(5).enumerate() {
        let y = top + i as f32 * row_h;
        draw_logo(
            pixmap,
            logos.get(i).and_then(|b| b.as_deref()),
            48.0,
            y + 8.0,
            28.0,
            row,
        );
        draw_text(
            pixmap,
            medium(),
            18.0,
            88.0,
            y + 28.0,
            INK,
            &trunc(medium(), 16.0, &shown_name(snapshot, i), 280.0),
        );
        if let (Some(total), Some(v)) = (n.filter(|n| *n <= 40), row.metric_value) {
            let total = total.min(40);
            let filled = v.round().clamp(0.0, total as f64) as u32;
            for d in 0..total {
                let dx = 360.0 + (d % 20) as f32 * 16.0;
                let dy = y + 8.0 + (d / 20) as f32 * 16.0;
                let color = if d < filled { BRAND_ACCENT } else { TRACK };
                fill(pixmap, dx, dy, 12.0, 12.0, color);
            }
        } else if let (Some(total), Some(v)) = (n, row.metric_value) {
            fill(pixmap, 390.0, y + 16.0, 500.0, 18.0, TRACK);
            let frac = (v / total as f64).clamp(0.0, 1.0) as f32;
            fill(
                pixmap,
                390.0,
                y + 16.0,
                (500.0 * frac).max(2.0),
                18.0,
                BRAND_ACCENT,
            );
        } else {
            fill(pixmap, 390.0, y + 16.0, 500.0, 18.0, TRACK);
        }
        draw_text(
            pixmap,
            bold(),
            16.0,
            980.0,
            y + 30.0,
            INK,
            &row.metric_label,
        );
    }
    if let Some(total) = n {
        let axis_y = top + snapshot.rows.len().min(5) as f32 * 58.0 + 8.0;
        let bar_x = 390.0;
        let bar_w = 500.0;
        for tick in crate::services::share_kit::axis_ticks(0.0, total as f64) {
            let x = bar_x + bar_w * (tick / total as f64) as f32;
            let label = format_tick(tick);
            draw_text(pixmap, regular(), 12.0, x - 6.0, axis_y, MUTED, &label);
        }
        draw_text(
            pixmap,
            regular(),
            12.0,
            bar_x,
            axis_y + 16.0,
            MUTED,
            "Pages extracted",
        );
    }
}

fn value_for_axis(snapshot: &ShareSnapshot) -> f64 {
    snapshot
        .rows
        .first()
        .and_then(|r| r.metric_value)
        .unwrap_or(0.0)
}

fn draw_tied(pixmap: &mut Pixmap, snapshot: &ShareSnapshot, logos: &[Option<Vec<u8>>], top: f32) {
    let row_h = 58.0;
    for (i, row) in snapshot.rows.iter().take(5).enumerate() {
        let y = top + i as f32 * row_h;
        draw_text(pixmap, bold(), 18.0, 48.0, y + 28.0, GOLD, "T");
        draw_logo(
            pixmap,
            logos.get(i).and_then(|b| b.as_deref()),
            78.0,
            y + 8.0,
            28.0,
            row,
        );
        draw_text(
            pixmap,
            medium(),
            18.0,
            118.0,
            y + 28.0,
            INK,
            &trunc(
                medium(),
                18.0,
                &crate::services::share_kit::display_provider_name(&row.name),
                240.0,
            ),
        );
        let axis_max = (value_for_axis(snapshot) * 1.25).max(1.0);
        let frac = row.metric_value.unwrap_or(0.0) / axis_max;
        fill(
            pixmap,
            380.0,
            y + 16.0,
            (560.0 * frac as f32).max(2.0),
            18.0,
            BRAND_ACCENT,
        );
        draw_text(
            pixmap,
            bold(),
            16.0,
            960.0,
            y + 30.0,
            INK,
            &row.metric_label,
        );
    }
    let value = snapshot
        .rows
        .first()
        .and_then(|r| r.metric_value)
        .unwrap_or(0.0);
    let axis_max = (value * 1.25).max(1.0);
    let axis_y = top + snapshot.rows.len().min(5) as f32 * 58.0 + 6.0;
    fill(pixmap, 380.0, axis_y, 560.0, 1.0, TRACK);
    for tick in crate::services::share_kit::axis_ticks(0.0, axis_max) {
        let x = 380.0 + 560.0 * (tick / axis_max) as f32;
        let unit = snapshot.metric_unit.as_str();
        let label = if unit.is_empty() {
            format_tick(tick)
        } else {
            format!("{} {unit}", format_tick(tick))
        };
        draw_text(
            pixmap,
            regular(),
            12.0,
            x - 8.0,
            axis_y + 16.0,
            MUTED,
            &label,
        );
    }
    let title = if snapshot.metric_unit.eq_ignore_ascii_case("bytes") {
        "Response size (bytes)".to_string()
    } else {
        crate::services::share_kit::plain_axis_title(&snapshot.metric_name, &snapshot.metric_unit)
    };
    draw_text(pixmap, regular(), 12.0, 380.0, axis_y + 32.0, MUTED, &title);
}

fn draw_logo(
    pixmap: &mut Pixmap,
    bytes: Option<&[u8]>,
    x: f32,
    y: f32,
    size: f32,
    row: &crate::services::share_kit::ShareRow,
) {
    if let Some(logo) = bytes.and_then(|b| decode_logo_to_rgba(b, size as u32)) {
        blit_rgba(
            pixmap,
            &logo.rgba,
            logo.width,
            logo.height,
            x as i32,
            y as i32,
        );
        return;
    }
    fill(pixmap, x, y, size, size, BRAND_ACCENT);
    draw_text(
        pixmap,
        bold(),
        11.0,
        x + 4.0,
        y + size - 8.0,
        INK,
        &row.logo_initials,
    );
}

fn fill(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: [u8; 3]) {
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(color[0], color[1], color[2], 255));
    if ![x, y, w, h].iter().all(|v| v.is_finite()) {
        return;
    }
    // tiny-skia panics on some 1px anti-aliased rects at fractional origins.
    let x = x.round();
    let y = y.round();
    let w = w.max(1.0).round();
    let h = h.max(1.0).round();
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        pixmap.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn line(pixmap: &mut Pixmap, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 3]) {
    let steps = ((x1 - x0).abs().max((y1 - y0).abs()) as i32).max(1);
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        fill(
            pixmap,
            x0 + (x1 - x0) * t,
            y0 + (y1 - y0) * t,
            2.0,
            2.0,
            color,
        );
    }
}

fn draw_text(
    pixmap: &mut Pixmap,
    font: &Font,
    size: f32,
    x: f32,
    baseline: f32,
    color: [u8; 3],
    text: &str,
) {
    let mut cursor = x;
    for c in text.chars() {
        let (metrics, bitmap) = font.rasterize(c, size);
        let gx = cursor + metrics.xmin as f32;
        let gy = baseline - metrics.ymin as f32 - metrics.height as f32;
        let px = pixmap.width() as i32;
        let py = pixmap.height() as i32;
        let data = pixmap.data_mut();
        for row in 0..metrics.height {
            for col in 0..metrics.width {
                let alpha = bitmap[row * metrics.width + col];
                if alpha == 0 {
                    continue;
                }
                let dx = gx as i32 + col as i32;
                let dy = gy as i32 + row as i32;
                if dx < 0 || dy < 0 || dx >= px || dy >= py {
                    continue;
                }
                let idx = ((dy * px + dx) * 4) as usize;
                let a = alpha as u16;
                for (i, ch) in color.iter().enumerate() {
                    let dst = data[idx + i] as u16;
                    data[idx + i] = ((*ch as u16 * a + dst * (255 - a)) / 255) as u8;
                }
                data[idx + 3] = 255;
            }
        }
        cursor += metrics.advance_width;
    }
}

fn text_width(font: &Font, size: f32, text: &str) -> f32 {
    text.chars()
        .map(|c| font.metrics(c, size).advance_width)
        .sum()
}

fn trunc(font: &Font, size: f32, text: &str, max: f32) -> String {
    if text_width(font, size, text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        let trial = format!("{out}{c}…");
        if text_width(font, size, &trial) > max {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

fn wrap(font: &Font, size: f32, text: &str, max: f32, lines: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let trial = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if text_width(font, size, &trial) <= max {
            cur = trial;
        } else {
            if !cur.is_empty() {
                out.push(cur);
            }
            cur = word.to_string();
            if out.len() == lines {
                break;
            }
        }
    }
    if out.len() < lines && !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::share_kit::{ClaimCardKind, ShareKind, ShareRow, ShareSnapshot};
    use chrono::{TimeZone, Utc};

    fn row(rank: u32, name: &str, score: f64, cost: f64) -> ShareRow {
        let mut row = ShareRow::new(rank, name, format!("{score:.1}%"), Some(score));
        row.cost = Some(cost);
        row.cost_label = format!("${cost:.2}/1k");
        row
    }

    fn snap(rows: Vec<ShareRow>) -> ShareSnapshot {
        ShareSnapshot {
            kind: ShareKind::Claim,
            title: "Voice fetch".into(),
            question: "What is the best Web Fetch API for AI Agents?".into(),
            verdict: "Context.dev leads.".into(),
            canonical_url: "https://krabarena.com/claims/voice".into(),
            sample_label: "n = 60 URLs".into(),
            metric_name: "In-budget usable rate at <=2.0 s over 120 attempts (2 passes)".into(),
            higher_is_better: true,
            metric_unit: "%".into(),
            card_kind: ClaimCardKind::QualityCost,
            updated_at: Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap(),
            rows,
        }
    }

    #[test]
    fn pareto_keeps_only_non_dominated_points() {
        // Bug: the accent ring sat on the $0 point while the takeaway named
        // Context.dev, and the frontier was a diagonal instead of a step.
        let snapshot = snap(vec![
            row(1, "Context.dev", 93.3, 1.0),
            row(2, "You.com", 92.5, 1.0),
            row(3, "Plain HTTP+trafilatura", 85.0, 0.0),
            row(4, "Tavily", 82.5, 1.6),
            row(5, "TinyFish", 66.7, 0.0),
        ]);
        let mut front = pareto(&snapshot);
        front.sort_unstable();
        assert_eq!(front, vec![0, 2]);
        let takeaway = frontier_takeaway(&snapshot);
        assert!(takeaway.starts_with("Best quality: Context.dev 93.3% at $1.00/1k"));
        assert!(takeaway.contains("cheapest: Plain HTTP+trafilatura 85.0% at $0.00/1k"));
        assert!(!takeaway.contains("Best value"));
    }

    #[test]
    fn discrete_costs_fall_back_to_bars() {
        // $0 and $1 stacks are not a scatter. Four prices with a 3+ tier
        // also fall back; five spread prices stay on the scatter.
        let stacked = snap(vec![
            row(1, "Context.dev", 93.3, 1.0),
            row(2, "You.com", 92.5, 1.0),
            row(3, "Firecrawl", 86.7, 1.0),
            row(4, "Plain HTTP+trafilatura", 85.0, 0.0),
            row(5, "Tavily", 82.5, 1.6),
            row(6, "Browserbase raw+trafilatura", 80.8, 4.0),
            row(7, "TinyFish", 66.7, 0.0),
            row(8, "Jina Reader", 57.5, 0.0),
        ]);
        assert!(quality_cost_fallback(&stacked));
        let takeaway = quality_cost_fallback_takeaway(&stacked);
        assert!(takeaway.contains("Cheapest tier:"));
        assert!(takeaway.contains("best tier:"));

        let spread = snap(vec![
            row(1, "Web IQ", 69.6, 7.0),
            row(2, "Exa", 69.1, 7.0),
            row(3, "Firecrawl", 68.5, 1.0),
            row(4, "Keenable", 66.4, 1.0),
            row(5, "You.com", 64.6, 5.0),
            row(6, "Tavily", 61.2, 8.0),
            row(7, "Bright Data SERP", 52.1, 1.5),
        ]);
        assert!(!quality_cost_fallback(&spread));
    }

    #[test]
    fn working_fetch_frontier_ends_at_context_dev() {
        // Bug: the step line ran flat to Firecrawl at ~$2.05 / 93.9%,
        // even though Context.dev is cheaper and better at $2.045 / 97.8%.
        let snapshot = snap(vec![
            row(1, "Context.dev", 97.8, 2.045),
            row(2, "Firecrawl", 93.9, 2.059),
            row(3, "Keenable fetch", 92.2, 4.337),
            row(4, "Parallel Extract", 90.0, 1.111),
            row(5, "You.com contents", 84.4, 1.184),
            row(6, "Exa contents", 76.7, 1.304),
            row(7, "TinyFish", 72.2, 0.0),
            row(8, "Tavily Extract", 70.0, 1.867),
            row(9, "Browserbase Fetch", 61.1, 1.636),
        ]);
        let mut front = pareto(&snapshot);
        front.sort_by(|a, b| {
            snapshot.rows[*a]
                .cost
                .partial_cmp(&snapshot.rows[*b].cost)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let names: Vec<&str> = front
            .iter()
            .map(|i| snapshot.rows[*i].name.as_str())
            .collect();
        assert_eq!(names, vec!["TinyFish", "Parallel Extract", "Context.dev"]);
        assert!(!names.contains(&"Firecrawl"));
        let takeaway = frontier_takeaway(&snapshot);
        assert!(
            takeaway.contains("Best quality: Context.dev 97.8%"),
            "{takeaway}"
        );
        assert!(
            takeaway.contains("cheapest: TinyFish 72.2% at $0.00/1k"),
            "{takeaway}"
        );
        assert!(!takeaway.contains("Firecrawl"), "{takeaway}");
    }
}
