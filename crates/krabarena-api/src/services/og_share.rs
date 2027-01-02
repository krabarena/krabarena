//! Fast 1200×630 share cards: dark theme, verdict headline, top-5 bars.
//!
//! Rendered in-process with tiny-skia + fontdue so a scrape does not
//! wait on headless Chromium. Fonts are the same bundled Inter faces
//! the rest of the OG stack uses.

use fontdue::{Font, FontSettings};
use std::sync::OnceLock;
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Transform};

use crate::services::og_image::{OG_HEIGHT, OG_WIDTH};
use crate::services::share_kit::{ShareSnapshot, bar_percent};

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

/// Render a share card PNG from a live snapshot.
pub fn render_share_png(snapshot: &ShareSnapshot) -> Result<Vec<u8>, String> {
    let mut pixmap =
        Pixmap::new(OG_WIDTH, OG_HEIGHT).ok_or_else(|| "alloc OG pixmap failed".to_string())?;
    pixmap.fill(rgb(BG));

    draw_text(&mut pixmap, font_bold(), 28.0, 48.0, 42.0, INK, "KRABARENA");
    let kind = match snapshot.kind {
        crate::services::share_kit::ShareKind::Battle => "BATTLE",
        crate::services::share_kit::ShareKind::Claim => "CLAIM",
        crate::services::share_kit::ShareKind::Compare => "COMPARE",
    };
    draw_text(&mut pixmap, font_medium(), 18.0, 1040.0, 46.0, BAR, kind);

    let verdict = if snapshot.verdict.trim().is_empty() {
        snapshot.title.as_str()
    } else {
        snapshot.verdict.as_str()
    };
    let lines = wrap_text(font_black(), 36.0, verdict, 1100.0, 2);
    let mut y = 108.0;
    for line in &lines {
        draw_text(&mut pixmap, font_black(), 36.0, 48.0, y, INK, line);
        y += 44.0;
    }

    if !snapshot.metric_name.is_empty() {
        draw_text(
            &mut pixmap,
            font_regular(),
            18.0,
            48.0,
            y + 8.0,
            MUTED,
            &snapshot.metric_name,
        );
        y += 28.0;
    }

    let values: Vec<Option<f64>> = snapshot
        .rows
        .iter()
        .take(5)
        .map(|r| r.metric_value)
        .collect();
    let chart_top = (y + 24.0).max(210.0);
    let row_h = 62.0;
    for (i, row) in snapshot.rows.iter().take(5).enumerate() {
        let row_y = chart_top + i as f32 * row_h;
        let rank_color = if row.rank == 1 { GOLD } else { MUTED };
        draw_text(
            &mut pixmap,
            font_bold(),
            20.0,
            48.0,
            row_y + 28.0,
            rank_color,
            &format!("{}", row.rank),
        );
        let name = truncate_to_width(font_medium(), 22.0, &row.name, 250.0);
        draw_text(
            &mut pixmap,
            font_medium(),
            22.0,
            84.0,
            row_y + 28.0,
            INK,
            &name,
        );

        let bar_x = 360.0;
        let bar_w = 560.0;
        let bar_y = row_y + 14.0;
        fill_round_rect(&mut pixmap, bar_x, bar_y, bar_w, 22.0, BAR_TRACK);
        let pct = bar_percent(row.metric_value, &values, snapshot.higher_is_better) as f32 / 100.0;
        fill_round_rect(&mut pixmap, bar_x, bar_y, (bar_w * pct).max(8.0), 22.0, BAR);

        draw_text(
            &mut pixmap,
            font_bold(),
            20.0,
            940.0,
            row_y + 28.0,
            INK,
            &row.metric_label,
        );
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
    }

    let footer_left = if snapshot.sample_label.is_empty() {
        snapshot.updated_at.format("%Y-%m-%d").to_string()
    } else {
        format!(
            "{}  ·  {}",
            snapshot.sample_label,
            snapshot.updated_at.format("%Y-%m-%d")
        )
    };
    draw_text(
        &mut pixmap,
        font_regular(),
        18.0,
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
    use crate::services::share_kit::{ShareKind, ShareRow};
    use chrono::{TimeZone, Utc};

    fn snap() -> ShareSnapshot {
        ShareSnapshot {
            kind: ShareKind::Battle,
            title: "What is the best Web Access API for AI Agents?".into(),
            verdict: "Microsoft Web IQ leads (0.6964 SearchDrift F1, 50 URLs).".into(),
            canonical_url: "https://krabarena.com/battles/web-access".into(),
            sample_label: "n = 50 URLs".into(),
            metric_name: "SearchDrift F1".into(),
            higher_is_better: true,
            updated_at: Utc.with_ymd_and_hms(2026, 12, 29, 6, 0, 0).unwrap(),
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
                ShareRow {
                    rank: 3,
                    name: "Firecrawl".into(),
                    metric_label: "0.6852".into(),
                    metric_value: Some(0.6852),
                },
                ShareRow {
                    rank: 4,
                    name: "Keenable".into(),
                    metric_label: "0.6639".into(),
                    metric_value: Some(0.6639),
                },
                ShareRow {
                    rank: 5,
                    name: "Amazon Web Search".into(),
                    metric_label: "0.662".into(),
                    metric_value: Some(0.662),
                },
            ],
        }
    }

    #[test]
    fn share_card_is_a_1200x630_png() {
        let bytes = render_share_png(&snap()).expect("render");
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
        assert!(bytes.len() > 5_000, "card too small: {}", bytes.len());
        // IHDR width/height sit at bytes 16..24.
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!((w, h), (OG_WIDTH, OG_HEIGHT));
    }
}
