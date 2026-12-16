//! `GDEF`/`GPOS`-less fallback mark-width zeroing and outline bounding-box mark positioning.

use rune_unicode::GeneralCategory;

use crate::be::{F2Dot14, GlyphId};
use crate::glyf::GlyphScratch;
use crate::ot::layout::{ATTACH_MARK, ATTACH_NONE, GlyphInfo};
use crate::ot::normalize::is_default_ignorable;
use crate::outline::{OutlineSink, Rect, outline_glyph};
use crate::sfnt::FontRef;

/// No-op outline sink used to query glyph bounding boxes or populate TrueType outline points.
pub(crate) struct NullSink;

impl OutlineSink for NullSink {
    #[inline]
    fn move_to(&mut self, _x: f32, _y: f32) {}
    #[inline]
    fn line_to(&mut self, _x: f32, _y: f32) {}
    #[inline]
    fn quad_to(&mut self, _cx: f32, _cy: f32, _x: f32, _y: f32) {}
    #[inline]
    fn curve_to(&mut self, _c1x: f32, _c1y: f32, _c2x: f32, _c2y: f32, _x: f32, _y: f32) {}
    #[inline]
    fn close(&mut self) {}
}

/// Returns `true` when `ch` has Unicode general category `Mn` or `Me`.
#[inline]
pub(crate) const fn is_unicode_nonspacing_mark(ch: char) -> bool {
    matches!(
        rune_unicode::general_category(ch),
        GeneralCategory::NonspacingMark | GeneralCategory::EnclosingMark
    )
}

/// Returns `true` when `ch` is any Unicode combining mark (`Mn`, `Me`, or `Mc`).
#[inline]
pub(crate) const fn is_unicode_mark(ch: char) -> bool {
    matches!(
        rune_unicode::general_category(ch),
        GeneralCategory::NonspacingMark
            | GeneralCategory::EnclosingMark
            | GeneralCategory::SpacingMark
    )
}

/// Computes the unscaled outline control-polygon bounding box for `gid`, if the font provides an
/// outline table (`glyf`, `CFF `, or `CFF2`).
#[inline]
pub(crate) fn glyph_bbox(
    font: &FontRef<'_>,
    gid: GlyphId,
    coords: &[F2Dot14],
    scratch: &mut GlyphScratch,
) -> Option<Rect> {
    outline_glyph(font, gid, coords, scratch, &mut NullSink)
        .ok()
        .and_then(|m| m.bbox)
}

/// Zeroes advances of Unicode nonspacing/enclosing marks and positions them against their
/// preceding base glyph's bounding box when both `GDEF` and `GPOS` are absent.
pub(crate) fn position_marks_fallback(
    font: &FontRef<'_>,
    coords: &[F2Dot14],
    is_rtl: bool,
    glyphs: &mut [GlyphInfo],
    scratch: &mut GlyphScratch,
) {
    if !glyphs
        .iter()
        .any(|g| is_unicode_nonspacing_mark(g.codepoint))
    {
        return;
    }
    let upem = font.head().map_or(1000.0, |h| h.units_per_em as f32);
    let y_gap = (upem * 0.0625).max(1.0);

    let mut base_idx: Option<usize> = None;
    let mut base_bbox: Option<Rect> = None;
    let mut base_loaded = false;
    let mut cluster_box: Option<Rect> = None;

    for i in 0..glyphs.len() {
        let ch = glyphs[i].codepoint;
        if is_unicode_nonspacing_mark(ch) {
            let adv_x = glyphs[i].x_advance;
            let adv_y = glyphs[i].y_advance;
            glyphs[i].x_advance = 0.0;
            glyphs[i].y_advance = 0.0;

            let Some(bi) = base_idx else {
                if !is_rtl {
                    glyphs[i].x_offset -= adv_x;
                    glyphs[i].y_offset -= adv_y;
                }
                continue;
            };
            if glyphs[i].attach_type != ATTACH_NONE {
                continue;
            }
            if !base_loaded {
                base_bbox = glyph_bbox(font, glyphs[bi].gid, coords, scratch);
                cluster_box = base_bbox;
                base_loaded = true;
            }
            let Some(base) = base_bbox else {
                if !is_rtl {
                    glyphs[i].x_offset -= adv_x;
                    glyphs[i].y_offset -= adv_y;
                }
                continue;
            };
            let Some(mark) = glyph_bbox(font, glyphs[i].gid, coords, scratch) else {
                if !is_rtl {
                    glyphs[i].x_offset -= adv_x;
                    glyphs[i].y_offset -= adv_y;
                }
                continue;
            };
            let cbox = cluster_box.get_or_insert(base);
            let (dx, dy) = compute_mark_offset(ch, base, cbox, mark, y_gap);
            glyphs[i].x_offset = dx;
            glyphs[i].y_offset = dy;
            glyphs[i].attach_type = ATTACH_MARK;
            glyphs[i].attach_chain = bi as i32 - i as i32;
        } else if !is_default_ignorable(ch) {
            base_idx = Some(i);
            base_bbox = None;
            base_loaded = false;
            cluster_box = None;
        }
    }
}

/// Maps fixed-position script combining classes (Hebrew, Arabic/Syriac, Thai/Lao, Tibetan) onto
/// standard HarfBuzz visual attachment classes (`200..=240`) before bbox positioning.
fn recategorize_combining_class(ch: char, mut ccc: u8) -> u8 {
    if ccc >= 200 {
        return ccc;
    }
    let u = ch as u32;
    if (u & !0xFF) == 0x0E00 {
        if ccc == 0 {
            ccc = match u {
                0x0E31 | 0x0E34..=0x0E37 | 0x0E47 | 0x0E4C..=0x0E4E => 232,
                0x0EB1 | 0x0EB4..=0x0EB7 | 0x0EBB | 0x0ECC | 0x0ECD => 230,
                0x0EBC => 220,
                _ => 0,
            };
        } else if u == 0x0E3A {
            ccc = 222;
        }
    }
    match ccc {
        // Hebrew below: sheva..qamats, qubuts, meteg.
        10..=18 | 20 | 22 => 220,
        // Hebrew above-left: holam, sin dot; rafe (214); shin dot (232); varika (230).
        19 | 25 => 228,
        23 => 214,
        24 => 232,
        26 => 230,
        // Arabic/Syriac: kasratan/kasra below; remaining tashkil above.
        29 | 32 => 220,
        27 | 28 | 30 | 31 | 33..=36 => 230,
        // Thai, Lao, and Tibetan.
        103 => 222,
        107 => 232,
        118 | 129 | 132 => 220,
        122 | 130 => 230,
        other => other,
    }
}

fn compute_mark_offset(
    ch: char,
    base: Rect,
    cluster: &mut Rect,
    mark: Rect,
    y_gap: f32,
) -> (f32, f32) {
    let ccc = recategorize_combining_class(ch, rune_unicode::canonical_combining_class(ch));
    let base_cx = 0.5 * (base.x_min + base.x_max);
    let mark_cx = 0.5 * (mark.x_min + mark.x_max);
    let dx = match ccc {
        200 | 218 | 228 => base.x_min - mark.x_min,
        216 | 222 | 232 => base.x_max - mark.x_max,
        224 => base.x_min - mark.x_max - y_gap,
        226 => base.x_max - mark.x_min + y_gap,
        _ => base_cx - mark_cx,
    };
    let dy = match ccc {
        1 => 0.5 * (base.y_min + base.y_max) - 0.5 * (mark.y_min + mark.y_max),
        200 | 202 | 218 | 220 | 222 | 233 | 240 => {
            let limit = cluster.y_min - y_gap;
            let shift = if mark.y_max > limit {
                limit - mark.y_max
            } else {
                0.0
            };
            cluster.y_min = cluster.y_min.min(mark.y_min + shift);
            shift
        }
        0 | 214 | 216 | 228 | 230 | 232 | 234 => {
            let limit = cluster.y_max + y_gap;
            let shift = if mark.y_min < limit {
                limit - mark.y_min
            } else {
                0.0
            };
            cluster.y_max = cluster.y_max.max(mark.y_max + shift);
            shift
        }
        _ => 0.0,
    };
    (dx, dy)
}
