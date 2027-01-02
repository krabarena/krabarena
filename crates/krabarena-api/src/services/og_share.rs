//! Fast 1200×630 share cards: dark theme, plain-language question,
//! provider logos, and 95% CI whiskers on the top-5 bars.
//!
//! Rendered in-process with tiny-skia + fontdue so a scrape does not
//! wait on headless Chromium. Fonts are the same bundled Inter faces
//! the rest of the OG stack uses.

use fontdue::{Font, FontSettings};
use std::sync::OnceLock;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Transform};

use crate::services::og_image::{OG_HEIGHT, OG_WIDTH, blit_rgba, decode_logo_to_rgba};
use crate::services::share_kit::{
    ShareSnapshot, axis_ticks, card_rank_label, chart_axis, honest_verdict, human_metric_label,
    method_note,
};

const FONT_INTER_BLACK: &[u8] = include_bytes!("../../static/fonts/Inter-Black.ttf");
const FONT_INTER_BOLD: &[u8] = include_bytes!("../../static/fonts/Inter-Bold.ttf");
const FONT_INTER_MEDIUM: &[u8] = include_bytes!("../../static/fonts/Inter-Medium.ttf");
const FONT_INTER_REGULAR: &[u8] = include_bytes!("../../static/fonts/Inter-Regular.ttf");

const BG: [u8; 3] = [0x05, 0x07, 0x0d];
const INK: [u8; 3] = [0xea, 0xff, 0xf1];
const MUTED: [u8; 3] = [0x9f, 0xd8, 0xb4];
const BAR: [u8; 3] = [0xf0, 0x68, 0x27];
const BAR_TRACK: [u8; 3] = [0x16, 0x32, 0x4a];
const GOLD: [u8; 3] = [0xff, 0xd2, 0x3d];
const WHISKER: [u8; 3] = [0xea, 0xff, 0xf1];

fn font_black() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| {
        Font::from_bytes(FONT_INTER_BLACK, FontSettings::default()).expect("Inter-Black")
    })
}

fn font_bold() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| {
        Font::from_bytes(FONT_INTER_BOLD, FontSettings::default()).expect("Inter-Bold")
    })
}

fn font_medium() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| {
        Font::from_bytes(FONT_INTER_MEDIUM, FontSettings::default()).expect("Inter-Medium")
    })
}

fn font_regular() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| {
        Font::from_bytes(FONT_INTER_REGULAR, FontSettings::default()).expect("Inter-Regular")
    })
}

fn rgb(c: [u8; 3]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], 255)
}

/// Render a share card PNG. `logos` is parallel to `snapshot.rows`
/// and holds already-fetched PNG bytes (or `None` for the initials
/// fallback). Callers must not hotlink at paint time.
pub fn render_share_png(snapshot: &ShareSnapshot) -> Result<Vec<u8>, String> {
    render_share_png_with_logos(snapshot, &[])
}

/// Battle social card entry point.
///
/// This still paints the current single-metric board. PR #84 replaces
/// this function with the 3×3 RBP card and should keep calling
/// [`crate::services::og_brand::draw_brand_header`].
pub fn render_battle_card(
    snapshot: &ShareSnapshot,
    logos: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, String> {
    render_share_png_with_logos(snapshot, logos)
}

pub fn render_share_png_with_logos(
    snapshot: &ShareSnapshot,
    logos: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, String> {
    if snapshot.kind == crate::services::share_kit::ShareKind::Claim
        && snapshot.card_kind != crate::services::share_kit::ClaimCardKind::Rate
    {
        return crate::services::og_claim::render_claim_variant(snapshot, logos);
    }
    let mut pixmap =
        Pixmap::new(OG_WIDTH, OG_HEIGHT).ok_or_else(|| "alloc OG pixmap failed".to_string())?;
    pixmap.fill(rgb(BG));

    let kind = match snapshot.kind {
        crate::services::share_kit::ShareKind::Battle => "BATTLE",
        crate::services::share_kit::ShareKind::Claim => "CLAIM",
        crate::services::share_kit::ShareKind::Compare => "COMPARE",
    };
    crate::services::og_brand::draw_brand_header(
        &mut pixmap,
        kind,
        |pixmap, size, x, baseline, color, text| {
            draw_text(pixmap, font_bold(), size, x, baseline, color, text);
        },
    );

    let headline = claim_headline(snapshot);
    let lines = wrap_text(font_black(), 32.0, &headline, 1100.0, 2);
    let mut y = 96.0;
    for line in &lines {
        draw_text(&mut pixmap, font_black(), 32.0, 48.0, y, INK, line);
        y += 38.0;
    }

    let subline = honest_verdict(snapshot);
    let sub = truncate_to_width(font_medium(), 18.0, &subline, 1100.0);
    draw_text(&mut pixmap, font_medium(), 18.0, 48.0, y + 6.0, MUTED, &sub);
    y += 28.0;

    let metric = human_metric_label(&snapshot.metric_name, &snapshot.sample_label);
    if !metric.is_empty() {
        draw_text(
            &mut pixmap,
            font_regular(),
            16.0,
            48.0,
            y + 8.0,
            MUTED,
            &metric,
        );
        y += 22.0;
    }
    let rate_pairs: Vec<(usize, f64)> = snapshot
        .rows
        .iter()
        .take(5)
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.metric_value?)))
        .collect();
    let rate_outlier = crate::services::share_kit::offchart_outlier(&rate_pairs, &[0]);
    let mut axis_snapshot = snapshot.clone();
    if let Some(idx) = rate_outlier
        && let Some(row) = axis_snapshot.rows.get_mut(idx)
    {
        row.metric_value = None;
        row.ci_low = None;
        row.ci_high = None;
    }
    let (mut axis_min, axis_max) = chart_axis(&axis_snapshot);
    let shown = snapshot.rows.len().min(5);
    let axis_band = 28.0;
    let chart_floor = 560.0;
    let chart_top_min = (y + 16.0).max(188.0);
    let row_h = if shown <= 2 { 84.0 } else { 58.0 };
    let block_h = shown as f32 * row_h;
    let free = (chart_floor - axis_band - chart_top_min - block_h).max(0.0);
    let chart_top = chart_top_min + free / 2.0;
    let bar_x = 390.0;
    let bar_w = 520.0;
    let mut ticks = axis_ticks(axis_min, axis_max);
    let data_min = axis_snapshot
        .rows
        .iter()
        .filter_map(|r| r.ci_low.or(r.metric_value))
        .fold(f64::INFINITY, f64::min);
    let snapped = crate::services::share_kit::snap_axis_min_to_tick(axis_min, data_min, &ticks);
    if (snapped - axis_min).abs() > 1e-9 {
        axis_min = snapped;
        ticks = axis_ticks(axis_min, axis_max);
    }
    for (i, row) in snapshot.rows.iter().take(5).enumerate() {
        let row_y = chart_top + i as f32 * row_h;
        let rank_color = if row.rank == 1 || row.tied {
            GOLD
        } else {
            MUTED
        };
        let rank_label = card_rank_label(row);
        draw_text(
            &mut pixmap,
            font_bold(),
            18.0,
            42.0,
            row_y + row_h * 0.55,
            rank_color,
            &rank_label,
        );

        let logo_x = 78.0;
        let logo_y = row_y + (row_h - 28.0) / 2.0;
        let drew_logo = logos
            .get(i)
            .and_then(|b| b.as_deref())
            .and_then(|bytes| decode_logo_to_rgba(bytes, 28))
            .map(|logo| {
                blit_rgba(
                    &mut pixmap,
                    &logo.rgba,
                    logo.width,
                    logo.height,
                    logo_x as i32,
                    logo_y as i32,
                );
            })
            .is_some();
        if !drew_logo {
            let chip = parse_hex(&row.logo_color).unwrap_or([0xc2, 0x41, 0x0c]);
            fill_round_rect(&mut pixmap, logo_x, logo_y, 28.0, 28.0, chip);
            let initials = if row.logo_initials.is_empty() {
                "?"
            } else {
                row.logo_initials.as_str()
            };
            draw_text(
                &mut pixmap,
                font_bold(),
                12.0,
                logo_x + 5.0,
                logo_y + 20.0,
                INK,
                initials,
            );
        }

        let names: Vec<String> = snapshot.rows.iter().map(|r| r.name.clone()).collect();
        let labels = crate::services::share_kit::display_provider_names(&names);
        let shown = labels.get(i).cloned().unwrap_or_else(|| row.name.clone());
        let name = truncate_to_width(font_medium(), 20.0, &shown, 250.0);
        draw_text(
            &mut pixmap,
            font_medium(),
            20.0,
            116.0,
            row_y + row_h * 0.55,
            INK,
            &name,
        );

        let bar_y = row_y + (row_h - 20.0) / 2.0;
        fill_round_rect(&mut pixmap, bar_x, bar_y, bar_w, 20.0, BAR_TRACK);
        if rate_outlier == Some(i) {
            draw_text(
                &mut pixmap,
                font_bold(),
                14.0,
                bar_x,
                bar_y + 16.0,
                GOLD,
                &format!("→ {}", row.metric_label),
            );
        } else if let Some(value) = row.metric_value {
            let pct = axis_frac(value, axis_min, axis_max);
            fill_round_rect(&mut pixmap, bar_x, bar_y, (bar_w * pct).max(6.0), 20.0, BAR);
            if let (Some(lo), Some(hi)) = (row.ci_low, row.ci_high) {
                let x0 = bar_x + bar_w * axis_frac(lo, axis_min, axis_max);
                let x1 = bar_x + bar_w * axis_frac(hi, axis_min, axis_max);
                draw_whisker(&mut pixmap, x0, x1, bar_y + 10.0);
            }
        }

        draw_text(
            &mut pixmap,
            font_bold(),
            18.0,
            930.0,
            row_y + row_h * 0.55,
            INK,
            &row.metric_label,
        );
    }
    if shown > 0 {
        for tick in ticks.iter().skip(1).take(ticks.len().saturating_sub(2)) {
            let x = bar_x + bar_w * axis_frac(*tick, axis_min, axis_max);
            fill_round_rect(
                &mut pixmap,
                x,
                chart_top,
                1.0,
                block_h.max(8.0),
                [0x1c, 0x3a, 0x4e],
            );
        }
    }

    if snapshot.rows.is_empty() {
        draw_text(
            &mut pixmap,
            font_regular(),
            22.0,
            48.0,
            280.0,
            MUTED,
            "No measured leaderboard yet.",
        );
    } else {
        let unit = if snapshot.rows.iter().any(|r| r.metric_label.contains('%')) {
            "%"
        } else {
            snapshot.metric_unit.as_str()
        };
        let axis_y = chart_top + block_h + 18.0;
        fill_round_rect(&mut pixmap, bar_x, axis_y - 12.0, bar_w, 1.0, BAR_TRACK);
        let title = crate::services::share_kit::plain_axis_title(&snapshot.metric_name, unit);
        draw_text(
            &mut pixmap,
            font_regular(),
            13.0,
            bar_x,
            axis_y + 18.0,
            MUTED,
            &title,
        );
        if let Some(note) = crate::services::share_kit::axis_origin_note_from_ticks(&ticks, unit) {
            let note_x = bar_x + text_width(font_regular(), 13.0, &title) + 16.0;
            draw_text(
                &mut pixmap,
                font_regular(),
                13.0,
                note_x,
                axis_y + 18.0,
                MUTED,
                &note,
            );
        }
        for tick in &ticks {
            let label = format!("{}{}", format_axis(*tick), unit);
            let x = bar_x + bar_w * axis_frac(*tick, axis_min, axis_max);
            let w = text_width(font_regular(), 13.0, &label);
            let tx = if (*tick - axis_min).abs() < 1e-9 {
                x
            } else if (*tick - axis_max).abs() < 1e-9 {
                x - w
            } else {
                x - w / 2.0
            };
            fill_round_rect(&mut pixmap, x, axis_y - 16.0, 1.0, 6.0, MUTED);
            draw_text(&mut pixmap, font_regular(), 13.0, tx, axis_y, MUTED, &label);
        }
    }

    let mut footer_left = if snapshot.sample_label.is_empty() {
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
        footer_left = format!("{footer_left}  ·  {method}");
    }
    if let Some(note) = rate_offchart_note(snapshot) {
        footer_left = format!("{footer_left}  ·  {note}");
    }
    let footer_left = truncate_to_width(font_regular(), 15.0, &footer_left, 920.0);
    draw_text(
        &mut pixmap,
        font_regular(),
        15.0,
        48.0,
        598.0,
        MUTED,
        &footer_left,
    );
    draw_text(
        &mut pixmap,
        font_medium(),
        18.0,
        1000.0,
        598.0,
        INK,
        "krabarena.com",
    );

    crate::services::og_image::encode_png(&pixmap)
}

/// Compare card: two providers across up to five shared Claims in one Battle.
pub fn render_compare_png(
    card: &crate::services::share_snapshot::CompareOgCard,
    left_logo: Option<&[u8]>,
    right_logo: Option<&[u8]>,
) -> Result<Vec<u8>, String> {
    let mut pixmap =
        Pixmap::new(OG_WIDTH, OG_HEIGHT).ok_or_else(|| "alloc OG pixmap failed".to_string())?;
    pixmap.fill(rgb(BG));
    crate::services::og_brand::draw_brand_header(
        &mut pixmap,
        "COMPARE",
        |pixmap, size, x, baseline, color, text| {
            draw_text(pixmap, font_bold(), size, x, baseline, color, text);
        },
    );

    let lines = wrap_text(font_black(), 30.0, &card.question, 1100.0, 2);
    let mut y = 100.0;
    for line in &lines {
        draw_text(&mut pixmap, font_black(), 30.0, 48.0, y, INK, line);
        y += 36.0;
    }
    let summary = truncate_to_width(font_medium(), 18.0, &card.summary, 1100.0);
    draw_text(
        &mut pixmap,
        font_medium(),
        18.0,
        48.0,
        y + 8.0,
        crate::services::og_brand::BRAND_ACCENT,
        &summary,
    );
    y += 36.0;

    draw_provider_header(&mut pixmap, 370.0, y, &card.left_name, left_logo);
    draw_provider_header(&mut pixmap, 760.0, y, &card.right_name, right_logo);
    y += 36.0;

    let row_h = 64.0;
    for row in &card.rows {
        let bench = truncate_to_width(font_medium(), 16.0, &row.benchmark, 300.0);
        draw_text(
            &mut pixmap,
            font_medium(),
            16.0,
            48.0,
            y + 20.0,
            INK,
            &bench,
        );
        let meta = truncate_to_width(
            font_regular(),
            13.0,
            &format!("{} · {}", row.metric, row.direction),
            300.0,
        );
        draw_text(
            &mut pixmap,
            font_regular(),
            13.0,
            48.0,
            y + 40.0,
            MUTED,
            &meta,
        );

        let scale = row.left_value.abs().max(row.right_value.abs()).max(1e-9);
        draw_pair_bar(
            &mut pixmap,
            370.0,
            y + 18.0,
            (row.left_value.abs() / scale) as f32,
            &row.left_label,
            row.outcome == "left",
        );
        draw_pair_bar(
            &mut pixmap,
            760.0,
            y + 18.0,
            (row.right_value.abs() / scale) as f32,
            &row.right_label,
            row.outcome == "right",
        );
        if row.outcome == "tie" {
            draw_text(
                &mut pixmap,
                font_bold(),
                14.0,
                1124.0,
                y + 30.0,
                GOLD,
                "tie",
            );
        }
        y += row_h;
    }

    let footer = format!("{}  ·  {}", card.footer, card.updated_at.format("%Y-%m-%d"));
    draw_text(
        &mut pixmap,
        font_regular(),
        16.0,
        48.0,
        598.0,
        MUTED,
        &footer,
    );
    draw_text(
        &mut pixmap,
        font_medium(),
        18.0,
        1000.0,
        598.0,
        INK,
        "krabarena.com",
    );
    crate::services::og_image::encode_png(&pixmap)
}

fn draw_provider_header(pixmap: &mut Pixmap, x: f32, y: f32, name: &str, logo: Option<&[u8]>) {
    let drew = logo
        .and_then(|bytes| decode_logo_to_rgba(bytes, 24))
        .map(|logo| {
            blit_rgba(
                pixmap,
                &logo.rgba,
                logo.width,
                logo.height,
                x as i32,
                y as i32,
            )
        })
        .is_some();
    if !drew {
        fill_round_rect(
            pixmap,
            x,
            y,
            24.0,
            24.0,
            crate::services::og_brand::BRAND_ACCENT,
        );
        let initials = crate::services::share_kit::initials_for(name);
        draw_text(pixmap, font_bold(), 11.0, x + 4.0, y + 17.0, INK, &initials);
    }
    let label = truncate_to_width(font_bold(), 16.0, name, 280.0);
    draw_text(pixmap, font_bold(), 16.0, x + 32.0, y + 18.0, INK, &label);
}

fn draw_pair_bar(pixmap: &mut Pixmap, x: f32, y: f32, frac: f32, label: &str, winner: bool) {
    let w = 200.0;
    fill_round_rect(pixmap, x, y, w, 16.0, BAR_TRACK);
    let fill = if winner {
        crate::services::og_brand::BRAND_ACCENT
    } else {
        [0x3d, 0x6d, 0x88]
    };
    fill_round_rect(
        pixmap,
        x,
        y,
        (w * frac.clamp(0.08, 1.0)).max(8.0),
        16.0,
        fill,
    );
    let color = if winner { GOLD } else { INK };
    let value = truncate_to_width(font_bold(), 14.0, label, 130.0);
    draw_text(
        pixmap,
        font_bold(),
        14.0,
        x + w + 8.0,
        y + 13.0,
        color,
        &value,
    );
}

fn rate_offchart_note(snapshot: &ShareSnapshot) -> Option<String> {
    let pairs: Vec<(usize, f64)> = snapshot
        .rows
        .iter()
        .take(5)
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.metric_value?)))
        .collect();
    let idx = crate::services::share_kit::offchart_outlier(&pairs, &[0])?;
    let row = snapshot.rows.get(idx)?;
    Some(format!(
        "1 provider off-chart: {} → {}",
        crate::services::share_kit::display_provider_name(&row.name),
        row.metric_label
    ))
}

fn claim_headline(snapshot: &ShareSnapshot) -> String {
    let question = snapshot.question.trim();
    if question.is_empty() {
        return snapshot.title.clone();
    }
    let lines = wrap_text(font_black(), 32.0, question, 1100.0, 3);
    if lines.len() <= 2 && snapshot.kind == crate::services::share_kit::ShareKind::Claim {
        question.to_string()
    } else if snapshot.kind == crate::services::share_kit::ShareKind::Claim {
        snapshot.title.clone()
    } else {
        question.to_string()
    }
}

fn axis_frac(value: f64, min: f64, max: f64) -> f32 {
    if max <= min {
        return 0.0;
    }
    (((value - min) / (max - min)).clamp(0.0, 1.0)) as f32
}

fn format_axis(v: f64) -> String {
    if (v - v.round()).abs() < 0.05 {
        format!("{:.0}", v.round())
    } else if v.abs() >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

fn parse_hex(s: &str) -> Option<[u8; 3]> {
    let hex = s.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    Some([
        u8::from_str_radix(&hex[0..2], 16).ok()?,
        u8::from_str_radix(&hex[2..4], 16).ok()?,
        u8::from_str_radix(&hex[4..6], 16).ok()?,
    ])
}

fn draw_whisker(pixmap: &mut Pixmap, x0: f32, x1: f32, y: f32) {
    let left = x0.min(x1);
    let right = x0.max(x1);
    fill_round_rect(pixmap, left, y - 1.0, (right - left).max(2.0), 2.0, WHISKER);
    fill_round_rect(pixmap, left, y - 7.0, 2.0, 14.0, WHISKER);
    fill_round_rect(pixmap, right, y - 7.0, 2.0, 14.0, WHISKER);
}

fn wrap_text(font: &Font, size: f32, text: &str, max_width: f32, max_lines: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let trial = if current.is_empty() {
            word.to_string()
        } else {
            format!("{current} {word}")
        };
        if text_width(font, size, &trial) <= max_width {
            current = trial;
        } else {
            if !current.is_empty() {
                lines.push(current);
            }
            current = word.to_string();
            if lines.len() == max_lines {
                break;
            }
        }
    }
    if lines.len() < max_lines && !current.is_empty() {
        lines.push(current);
    }
    if lines.len() == max_lines {
        if let Some(last) = lines.last_mut() {
            if text_width(font, size, last) > max_width || text.split_whitespace().count() > 18 {
                *last = truncate_to_width(font, size, last, max_width);
            }
        }
    }
    lines
}

fn truncate_to_width(font: &Font, size: f32, text: &str, max_width: f32) -> String {
    if text_width(font, size, text) <= max_width {
        return text.to_string();
    }
    let mut out = String::new();
    for c in text.chars() {
        let trial = format!("{out}{c}…");
        if text_width(font, size, &trial) > max_width {
            break;
        }
        out.push(c);
    }
    if out.is_empty() {
        "…".into()
    } else {
        out.push('…');
        out
    }
}

fn text_width(font: &Font, size: f32, text: &str) -> f32 {
    text.chars()
        .map(|c| font.metrics(c, size).advance_width)
        .sum()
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
        blit_glyph(
            pixmap,
            &bitmap,
            metrics.width,
            metrics.height,
            gx,
            gy,
            color,
        );
        cursor += metrics.advance_width;
    }
}

fn blit_glyph(
    pixmap: &mut Pixmap,
    bitmap: &[u8],
    width: usize,
    height: usize,
    x: f32,
    y: f32,
    color: [u8; 3],
) {
    let px = pixmap.width() as i32;
    let py = pixmap.height() as i32;
    let data = pixmap.data_mut();
    for row in 0..height {
        for col in 0..width {
            let alpha = bitmap[row * width + col];
            if alpha == 0 {
                continue;
            }
            let dx = x as i32 + col as i32;
            let dy = y as i32 + row as i32;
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
}

fn fill_round_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: [u8; 3]) {
    let mut pb = PathBuilder::new();
    let r = (h / 2.0).min(6.0);
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + h - r);
    pb.line_to(x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(rgb(color));
        paint.anti_alias = true;
        pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::share_kit::{ShareKind, ShareRow, enrich_rows};
    use chrono::{TimeZone, Utc};

    fn snap() -> ShareSnapshot {
        let mut snapshot = ShareSnapshot {
            kind: ShareKind::Battle,
            title: "What is the best Web Fetch API for AI Agents?".into(),
            question: "Which Web Fetch API for AI Agents opens the most pages?".into(),
            verdict: "Context.dev leads.".into(),
            canonical_url: "https://krabarena.com/battles/web-fetch".into(),
            sample_label: "n = 450 URLs".into(),
            metric_name: "Page access rate (TRACE v6 access rubric, blind LLM judge)".into(),
            higher_is_better: true,
            metric_unit: "%".into(),
            card_kind: crate::services::share_kit::ClaimCardKind::Rate,
            updated_at: Utc.with_ymd_and_hms(2027, 1, 1, 6, 0, 0).unwrap(),
            rows: vec![
                ShareRow::new(1, "Context.dev", "93.33%", Some(93.33)),
                ShareRow::new(2, "Keenable", "92.44%", Some(92.44)),
                ShareRow::new(3, "Firecrawl", "92.22%", Some(92.22)),
                ShareRow::new(4, "Parallel Extract", "91.33%", Some(91.33)),
                ShareRow::new(5, "Exa contents", "88.89%", Some(88.89)),
            ],
        };
        snapshot.rows[0].ci_low = Some(91.1);
        snapshot.rows[0].ci_high = Some(95.6);
        snapshot.rows[1].ci_low = Some(90.0);
        snapshot.rows[1].ci_high = Some(94.7);
        snapshot.rows[2].ci_low = Some(89.8);
        snapshot.rows[2].ci_high = Some(94.4);
        snapshot.rows[3].ci_low = Some(88.9);
        snapshot.rows[3].ci_high = Some(93.8);
        snapshot.rows[4].ci_low = Some(86.2);
        snapshot.rows[4].ci_high = Some(91.6);
        enrich_rows(&mut snapshot);
        snapshot
    }

    #[test]
    fn share_card_is_a_1200x630_png() {
        let bytes = render_share_png(&snap()).expect("render");
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
        assert!(bytes.len() > 5_000, "card too small: {}", bytes.len());
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!((w, h), (OG_WIDTH, OG_HEIGHT));
    }

    #[test]
    fn quality_cost_card_renders_without_panicking() {
        let mut snapshot = snap();
        snapshot.kind = ShareKind::Claim;
        snapshot.card_kind = crate::services::share_kit::ClaimCardKind::QualityCost;
        let costs = [1.07, 1.08, 1.09, 1.12, 1.99];
        for (row, cost) in snapshot.rows.iter_mut().zip(costs) {
            row.cost = Some(cost);
            row.cost_label = format!("${cost:.2}/1k");
        }
        let bytes = render_share_png(&snapshot).expect("render");
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47]));
    }
}
