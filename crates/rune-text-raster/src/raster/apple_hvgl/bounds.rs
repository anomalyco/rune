//! CoreText vertical glyph-bounds query for Apple `hvgl`-only fonts (such as `PingFang.ttc` on
//! macOS 15+ and iOS 18+) whose outlines are unavailable to `rune-font`.

use rune_font::FontRef;

use crate::fonts::blob::FontBlob;

/// Returns the average vertical bounding-box midpoint (in em units, Y-up above the baseline) of
/// the non-empty glyphs in `glyphs` for an `hvgl`-only face, or `None` off Apple targets or when
/// no glyph resolves to a positive-height rectangle.
#[cfg(not(all(target_vendor = "apple", not(target_family = "wasm"))))]
pub fn average_glyph_y_midpoint_em(
    _blob: &FontBlob,
    _index: u32,
    _font: &FontRef<'_>,
    _coords: &[i16],
    _glyphs: &[u16],
) -> Option<f32> {
    None
}

/// Returns the average vertical bounding-box midpoint (in em units, Y-up above the baseline) of
/// the non-empty glyphs in `glyphs` for an `hvgl`-only face, or `None` when CoreText cannot open
/// the face or no glyph resolves to a positive-height rectangle.
#[cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#[cold]
#[inline(never)]
pub fn average_glyph_y_midpoint_em(
    blob: &FontBlob,
    index: u32,
    font: &FontRef<'_>,
    coords: &[i16],
    glyphs: &[u16],
) -> Option<f32> {
    use rune_objc::CGFloat;
    use rune_objc::core_text::{CTFont, CTFontOrientation};

    if glyphs.is_empty() || !super::is_hvgl_only(font) {
        return None;
    }
    const PROBE_EM: f64 = 1000.0;
    let desc = super::platform::open_descriptor(blob, index, font, coords)?;
    let ct_font = CTFont::with_font_descriptor(&desc, PROBE_EM as CGFloat, None)?;
    let mut sum = 0.0_f64;
    let mut count = 0_u32;
    for &gid in glyphs {
        if gid == 0 {
            continue;
        }
        let b = ct_font.bounding_rects_for_glyphs(CTFontOrientation::Default, &[gid], None);
        if b.origin.y.is_finite() && b.size.height.is_finite() && b.size.height > 0.0 {
            sum += (b.origin.y + 0.5 * b.size.height) / PROBE_EM;
            count += 1;
        }
    }
    (count > 0).then_some((sum / f64::from(count)) as f32)
}
