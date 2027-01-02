//! Battle OG / share card: top 3 providers × top 3 selected Claims.
//!
//! Kept separate from `og_share.rs` so the single-metric card redesign
//! on another branch can land without rewriting this matrix layout.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::OnceLock;

use fontdue::{Font, FontSettings};
use tiny_skia::{Color, Paint, PathBuilder, Pixmap, Transform};

use crate::services::og_image::{OG_HEIGHT, OG_WIDTH, encode_png};
use crate::web::pages::LeaderboardMatrixView;

const FONT_INTER_BLACK: &[u8] = include_bytes!("../../static/fonts/Inter-Black.ttf");
const FONT_INTER_BOLD: &[u8] = include_bytes!("../../static/fonts/Inter-Bold.ttf");
const FONT_INTER_MEDIUM: &[u8] = include_bytes!("../../static/fonts/Inter-Medium.ttf");
const FONT_INTER_REGULAR: &[u8] = include_bytes!("../../static/fonts/Inter-Regular.ttf");
const FONT_MONO: &[u8] = include_bytes!("../../static/fonts/JetBrainsMono-Regular.ttf");

const BG: [u8; 3] = [0x05, 0x07, 0x0d];
const INK: [u8; 3] = [0xea, 0xff, 0xf1];
const MUTED: [u8; 3] = [0x9f, 0xd8, 0xb4];
const GOLD: [u8; 3] = [0xff, 0xd2, 0x3d];
const TRACK: [u8; 3] = [0x16, 0x32, 0x4a];
const BEST: [u8; 3] = [0xff, 0xd2, 0x3d];
const STRONG: [u8; 3] = [0xc9, 0x84, 0x2a];
const MID: [u8; 3] = [0x1e, 0x4a, 0x3a];
const DIM: [u8; 3] = [0x16, 0x32, 0x4a];
const ABSENT: [u8; 3] = [0x0d, 0x14, 0x20];

fn tone_fill(tone: &str) -> [u8; 3] {
    match tone {
        "best" => BEST,
        "strong" => STRONG,
        "mid" => MID,
        "dim" => DIM,
        _ => ABSENT,
    }
}

fn font_black() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| Font::from_bytes(FONT_INTER_BLACK, FontSettings::default()).expect("black"))
}
fn font_bold() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| Font::from_bytes(FONT_INTER_BOLD, FontSettings::default()).expect("bold"))
}
fn font_medium() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| Font::from_bytes(FONT_INTER_MEDIUM, FontSettings::default()).expect("medium"))
}
fn font_regular() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| {
        Font::from_bytes(FONT_INTER_REGULAR, FontSettings::default()).expect("regular")
    })
}
fn font_mono() -> &'static Font {
    static F: OnceLock<Font> = OnceLock::new();
    F.get_or_init(|| Font::from_bytes(FONT_MONO, FontSettings::default()).expect("mono"))
}

/// Canonical short label for an OG row. Product suffixes such as
/// "Extract" are dropped; the full name is used only when no shorter
/// brand token remains.
fn short_provider_name(name: &str) -> String {
    let trimmed = name.trim();
    let without_paren = trimmed.split('(').next().unwrap_or(trimmed).trim();
    const SUFFIXES: &[&str] = &[" Extract", " Reader", " Contents", " contents", " Search"];
    for suffix in SUFFIXES {
        if let Some(brand) = without_paren.strip_suffix(suffix) {
            let brand = brand.trim();
            if !brand.is_empty() {
                return brand.to_string();
            }
        }
    }
    if without_paren.is_empty() {
        trimmed.to_string()
    } else {
        without_paren.to_string()
    }
}

fn rgb(c: [u8; 3]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], 255)
}

/// Render the 3×3 Battle leaderboard card.
pub fn render_battle_matrix_png(
    title: &str,
    matrix: &LeaderboardMatrixView,
    logos: &HashMap<String, Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let mut pixmap =
        Pixmap::new(OG_WIDTH, OG_HEIGHT).ok_or_else(|| "alloc OG pixmap failed".to_string())?;
    pixmap.fill(rgb(BG));

    crate::services::og_brand::draw_brand_header(
        &mut pixmap,
        "BATTLE",
        |pixmap, size, x, baseline, color, text| {
            draw_text(pixmap, font_medium(), size, x, baseline, color, text);
        },
    );

    let lines = wrap_text(font_black(), 30.0, title, 1100.0, 2);
    let mut y = 86.0;
    for line in &lines {
        draw_text(&mut pixmap, font_black(), 30.0, 48.0, y, INK, line);
        y += 36.0;
    }
    if !matrix.takeaway.trim().is_empty() {
        let takeaway = truncate(font_medium(), 18.0, &matrix.takeaway, 1100.0);
        draw_text(
            &mut pixmap,
            font_medium(),
            18.0,
            48.0,
            y + 4.0,
            MUTED,
            &takeaway,
        );
        y += 28.0;
    }

    let cols: Vec<_> = matrix.columns.iter().take(3).collect();
    let rows: Vec<_> = matrix.rows.iter().take(3).collect();
    if rows.is_empty() || cols.is_empty() {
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
        let table_top = y + 18.0;
        let name_x = 124.0;
        let score_right = 400.0;
        let col_w = 258.0;
        let first_col = 412.0;
        let header_size = 15.0;
        let name_size = 25.0;
        let value_size = 23.0;
        draw_text_right(
            &mut pixmap,
            font_medium(),
            header_size,
            score_right,
            table_top,
            MUTED,
            "Score",
        );
        for (i, col) in cols.iter().enumerate() {
            let right = first_col + (i as f32 + 1.0) * col_w - 12.0;
            let label = truncate(font_medium(), header_size, &col.header, col_w - 20.0);
            draw_text_right(
                &mut pixmap,
                font_medium(),
                header_size,
                right,
                table_top,
                MUTED,
                &label,
            );
        }
        for (r, row) in rows.iter().enumerate() {
            let row_y = table_top + 16.0 + r as f32 * 108.0;
            fill_rect(&mut pixmap, 40.0, row_y, 1120.0, 96.0, TRACK);
            let rank = if row.tied {
                "T1"
            } else {
                row.rank_label.as_str()
            };
            draw_text(
                &mut pixmap,
                font_bold(),
                24.0,
                52.0,
                row_y + 56.0,
                if row.rank == 1 { GOLD } else { MUTED },
                rank,
            );
            if let Some(bytes) = logos.get(&row.solution_name)
                && let Some(logo) = decode_logo(bytes, 28)
            {
                blit_rgba(&mut pixmap, &logo, 28, 28, 92, (row_y + 34.0) as i32);
            } else {
                fill_rect(&mut pixmap, 92.0, row_y + 34.0, 28.0, 28.0, GOLD);
            }
            let short = short_provider_name(&row.solution_name);
            let fitted = if text_width(font_bold(), name_size, &short) <= 168.0 {
                short
            } else {
                truncate(font_bold(), name_size, &short, 168.0)
            };
            let name = fitted;
            draw_text(
                &mut pixmap,
                font_bold(),
                name_size,
                name_x,
                row_y + 56.0,
                INK,
                &name,
            );
            draw_text_right(
                &mut pixmap,
                font_mono(),
                value_size,
                score_right,
                row_y + 56.0,
                INK,
                &row.rbp_label,
            );
            for (c, cell) in row.cells.iter().take(3).enumerate() {
                let x = first_col + c as f32 * col_w;
                let tone = tone_fill(&cell.tone);
                fill_rect(&mut pixmap, x, row_y + 18.0, col_w - 12.0, 60.0, tone);
                if cell.is_best {
                    fill_rect(&mut pixmap, x, row_y + 18.0, col_w - 12.0, 3.0, GOLD);
                    fill_rect(&mut pixmap, x, row_y + 75.0, col_w - 12.0, 3.0, GOLD);
                }
                let ink = if cell.tone == "best" { BG } else { INK };
                let muted = if cell.tone == "best" { BG } else { MUTED };
                let right = x + col_w - 24.0;
                if cell.present {
                    let rank = format!("#{}", cell.rank_label);
                    let rank_w = text_width(font_mono(), 15.0, &rank);
                    draw_text_right(
                        &mut pixmap,
                        font_mono(),
                        15.0,
                        right,
                        row_y + 56.0,
                        muted,
                        &rank,
                    );
                    let value = truncate(
                        font_mono(),
                        value_size,
                        &cell.value_label,
                        col_w - 40.0 - rank_w,
                    );
                    draw_text_right(
                        &mut pixmap,
                        font_mono(),
                        value_size,
                        right - rank_w - 8.0,
                        row_y + 56.0,
                        ink,
                        &value,
                    );
                } else {
                    draw_text_right(
                        &mut pixmap,
                        font_mono(),
                        value_size,
                        right,
                        row_y + 56.0,
                        ink,
                        "—",
                    );
                }
            }
        }
    }

    if !matrix.footer.trim().is_empty() {
        draw_text(
            &mut pixmap,
            font_regular(),
            16.0,
            48.0,
            598.0,
            MUTED,
            &matrix.footer,
        );
    }
    draw_text(
        &mut pixmap,
        font_medium(),
        18.0,
        1000.0,
        598.0,
        INK,
        "krabarena.com",
    );
    encode_png(&pixmap)
}

fn decode_logo(bytes: &[u8], target: u32) -> Option<Vec<u8>> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let (sw, sh) = (info.width, info.height);
    if sw == 0 || sh == 0 {
        return None;
    }
    let src: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((sw * sh * 4) as usize);
            for chunk in buf[..info.buffer_size()].chunks_exact(3) {
                out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
            }
            out
        }
        _ => return None,
    };
    let mut dst = vec![0u8; (target * target * 4) as usize];
    for dy in 0..target {
        let sy = (dy as u64 * sh as u64 / target as u64) as u32;
        for dx in 0..target {
            let sx = (dx as u64 * sw as u64 / target as u64) as u32;
            let si = ((sy * sw + sx) * 4) as usize;
            let di = ((dy * target + dx) * 4) as usize;
            if si + 4 <= src.len() {
                dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
            }
        }
    }
    Some(dst)
}

fn blit_rgba(pixmap: &mut Pixmap, src: &[u8], sw: u32, sh: u32, x: i32, y: i32) {
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let stride = pixmap.width() as usize;
    let data = pixmap.data_mut();
    for j in 0..(sh as i32) {
        let ty = y + j;
        if ty < 0 || ty >= ph {
            continue;
        }
        for i in 0..(sw as i32) {
            let tx = x + i;
            if tx < 0 || tx >= pw {
                continue;
            }
            let si = ((j as u32 * sw + i as u32) * 4) as usize;
            if si + 4 > src.len() {
                continue;
            }
            let a = src[si + 3] as u16;
            if a == 0 {
                continue;
            }
            let idx = (ty as usize * stride + tx as usize) * 4;
            for k in 0..3 {
                let dst = data[idx + k] as u16;
                data[idx + k] = ((src[si + k] as u16 * a + dst * (255 - a)) / 255) as u8;
            }
            data[idx + 3] = 255;
        }
    }
}

fn fill_rect(pixmap: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, color: [u8; 3]) {
    let mut pb = PathBuilder::new();
    pb.move_to(x, y);
    pb.line_to(x + w, y);
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color(rgb(color));
        pixmap.fill_path(
            &path,
            &paint,
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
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
    lines
}

fn truncate(font: &Font, size: f32, text: &str, max_width: f32) -> String {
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
        format!("{out}…")
    }
}

fn text_width(font: &Font, size: f32, text: &str) -> f32 {
    text.chars()
        .map(|c| font.metrics(c, size).advance_width)
        .sum()
}

fn draw_text_right(
    pixmap: &mut Pixmap,
    font: &Font,
    size: f32,
    right: f32,
    baseline: f32,
    color: [u8; 3],
    text: &str,
) {
    let x = right - text_width(font, size, text);
    draw_text(pixmap, font, size, x, baseline, color, text);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::pages::{
        LeaderboardMatrixCellView, LeaderboardMatrixColumnView, LeaderboardMatrixRowView,
    };

    fn sample() -> LeaderboardMatrixView {
        let cell = |v: &str, best: bool| LeaderboardMatrixCellView {
            present: true,
            value_label: v.into(),
            rank_label: if best { "1".into() } else { "2".into() },
            is_best: best,
            bar_pct: 80,
            sort_rank: if best { 1 } else { 2 },
            tooltip: v.into(),
            column_header: String::new(),
            column_href: String::new(),
            rank: if best { 1 } else { 2 },
            tone: if best { "best".into() } else { "strong".into() },
            ci_label: String::new(),
            sample_label: "n=50".into(),
            short_name: v.into(),
        };
        LeaderboardMatrixView {
            columns: vec![
                LeaderboardMatrixColumnView {
                    href: "/claims/a".into(),
                    title: "Fetch".into(),
                    header: "Fetch success % ↑".into(),
                    short_name: "Fetch %".into(),
                    metric_label: "Fetch success".into(),
                    sample_label: "n=450".into(),
                    date_label: "Jan 2, 2027".into(),
                    rationale: "score".into(),
                },
                LeaderboardMatrixColumnView {
                    href: "/claims/b".into(),
                    title: "Latency".into(),
                    header: "p50 latency ms ↓".into(),
                    short_name: "p50 ms".into(),
                    metric_label: "p50 latency".into(),
                    sample_label: "n=450".into(),
                    date_label: "Jan 2, 2027".into(),
                    rationale: "score".into(),
                },
                LeaderboardMatrixColumnView {
                    href: "/claims/c".into(),
                    title: "F1".into(),
                    header: "F1 ↑".into(),
                    short_name: "F1".into(),
                    metric_label: "F1".into(),
                    sample_label: "n=50".into(),
                    date_label: "Jan 2, 2027".into(),
                    rationale: "score".into(),
                },
            ],
            rows: vec![LeaderboardMatrixRowView {
                rank: 1,
                rank_label: "T1".into(),
                tied: true,
                solution_name: "Keenable".into(),
                logo_url: None,
                logo_initials: "Ke".into(),
                logo_color: "#666".into(),
                logo_text_color: "#fff".into(),
                vendor_href: None,
                rbp_label: "0.166".into(),
                rbp_bar_pct: 90,
                ci_low_pct: 70,
                ci_high_pct: 95,
                ci_label: "[0.1, 0.2]".into(),
                in_top_label: "5/5".into(),
                medal: "tie".into(),
                cells: vec![cell("93%", true), cell("180 ms", false), cell("0.66", true)],
            }],
            takeaway: "Keenable leads across 5 benchmarks.".into(),
            footer: "12 Claims · Jan 2, 2027".into(),
            why: Vec::new(),
            candidates: Vec::new(),
            diversity_note: String::new(),
            claim_ranks: Vec::new(),
        }
    }

    #[test]
    fn short_provider_name_drops_product_suffix() {
        assert_eq!(short_provider_name("Parallel Extract"), "Parallel");
        assert_eq!(short_provider_name("Exa contents (default)"), "Exa");
        assert_eq!(short_provider_name("Context.dev"), "Context.dev");
    }

    #[test]
    fn battle_matrix_card_is_a_1200x630_png() {
        let bytes = render_battle_matrix_png(
            "What is the best Web Fetch API for AI Agents?",
            &sample(),
            &HashMap::new(),
        )
        .expect("render");
        assert!(bytes.starts_with(&[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]));
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!((w, h), (OG_WIDTH, OG_HEIGHT));
    }
}
