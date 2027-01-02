//! Shared KrabArena brand header for OpenGraph cards.
//!
//! The crab is the same pixel mark as `static/logo-crab.svg` and
//! `static/og-crab-logo.png`. Drawing the SVG rects at an integer
//! scale keeps the mark crisp on a 1200×630 card and in the small X
//! preview. PR #84's Battle card should call [`draw_brand_header`].

use tiny_skia::{Color, Paint, Pixmap, Transform};

/// Brand orange from the crab logo (`#f06827`).
pub const BRAND_ACCENT: [u8; 3] = [0xf0, 0x68, 0x27];
pub const BRAND_INK: [u8; 3] = [0xea, 0xff, 0xf1];

/// Pixel rects of the 12×10 crab, matching `static/logo-crab.svg`.
const CRAB_RECTS: &[(i32, i32, i32, i32)] = &[
    (1, 0, 1, 1),
    (10, 0, 1, 1),
    (0, 1, 2, 1),
    (10, 1, 2, 1),
    (0, 2, 1, 1),
    (3, 2, 1, 1),
    (8, 2, 1, 1),
    (11, 2, 1, 1),
    (3, 3, 1, 1),
    (8, 3, 1, 1),
    (2, 4, 8, 1),
    (1, 5, 2, 1),
    (4, 5, 4, 1),
    (9, 5, 2, 1),
    (0, 6, 12, 1),
    (0, 7, 1, 1),
    (2, 7, 8, 1),
    (11, 7, 1, 1),
    (2, 8, 1, 1),
    (5, 8, 2, 1),
    (9, 8, 1, 1),
    (1, 9, 1, 1),
    (4, 9, 1, 1),
    (7, 9, 1, 1),
    (10, 9, 1, 1),
];

/// Draw the crab at `(x, y)` with each logo pixel `scale` card pixels wide.
pub fn draw_crab(pixmap: &mut Pixmap, x: i32, y: i32, scale: i32) {
    let scale = scale.max(1);
    let mut paint = Paint::default();
    paint.set_color(Color::from_rgba8(
        BRAND_ACCENT[0],
        BRAND_ACCENT[1],
        BRAND_ACCENT[2],
        255,
    ));
    paint.anti_alias = false;
    for &(rx, ry, rw, rh) in CRAB_RECTS {
        if let Some(rect) = tiny_skia::Rect::from_xywh(
            (x + rx * scale) as f32,
            (y + ry * scale) as f32,
            (rw * scale) as f32,
            (rh * scale) as f32,
        ) {
            pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }
}

/// Top-left brand lockup: crab mark, `KRABARENA` wordmark, and the
/// card kind on the right (`CLAIM`, `COMPARE`, `BATTLE`).
///
/// Returns the y baseline just below the header so callers can start
/// the headline underneath. `draw_wordmark` is injected so this module
/// does not own font rasterization.
pub fn draw_brand_header(
    pixmap: &mut Pixmap,
    kind: &str,
    mut draw_wordmark: impl FnMut(&mut Pixmap, f32, f32, f32, [u8; 3], &str),
) {
    // 3× scale → 36×30 px crab, readable in the X thumbnail.
    draw_crab(pixmap, 48, 16, 3);
    draw_wordmark(pixmap, 28.0, 96.0, 42.0, BRAND_INK, "KRABARENA");
    let kind_x = 1200.0 - 48.0 - kind.chars().count() as f32 * 12.0;
    draw_wordmark(pixmap, 18.0, kind_x.max(980.0), 40.0, BRAND_ACCENT, kind);
}

/// Inline SVG fragment for a tiny crab on a 20px badge.
pub fn badge_crab_svg() -> &'static str {
    r##"<g fill="#f06827" transform="translate(4 4) scale(1.15)">
    <rect x="1" y="0" width="1" height="1"/><rect x="10" y="0" width="1" height="1"/>
    <rect x="0" y="1" width="2" height="1"/><rect x="10" y="1" width="2" height="1"/>
    <rect x="0" y="2" width="1" height="1"/><rect x="3" y="2" width="1" height="1"/><rect x="8" y="2" width="1" height="1"/><rect x="11" y="2" width="1" height="1"/>
    <rect x="3" y="3" width="1" height="1"/><rect x="8" y="3" width="1" height="1"/>
    <rect x="2" y="4" width="8" height="1"/>
    <rect x="1" y="5" width="2" height="1"/><rect x="4" y="5" width="4" height="1"/><rect x="9" y="5" width="2" height="1"/>
    <rect x="0" y="6" width="12" height="1"/>
    <rect x="0" y="7" width="1" height="1"/><rect x="2" y="7" width="8" height="1"/><rect x="11" y="7" width="1" height="1"/>
    <rect x="2" y="8" width="1" height="1"/><rect x="5" y="8" width="2" height="1"/><rect x="9" y="8" width="1" height="1"/>
    <rect x="1" y="9" width="1" height="1"/><rect x="4" y="9" width="1" height="1"/><rect x="7" y="9" width="1" height="1"/><rect x="10" y="9" width="1" height="1"/>
  </g>"##
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn brand_header_paints_the_crab_accent() {
        let mut pixmap = Pixmap::new(1200, 630).unwrap();
        pixmap.fill(Color::from_rgba8(5, 7, 13, 255));
        draw_brand_header(&mut pixmap, "CLAIM", |_, _, _, _, _, _| {});
        let px = pixmap.pixel(48 + 3, 16 + 6 * 3).unwrap();
        assert_eq!((px.red(), px.green(), px.blue()), (0xf0, 0x68, 0x27));
    }
}
