//! Unhinted, subpixel-positioned atlas rasterization for externally shaped glyph runs
//! (`TextSystem::glyphs_for_external_run`, `SkTextBlob` parity).
//!
//! Uses a dedicated `GlyphKey` pipeline tag ([`EXTERNAL_UNHINTED_KEY`]) and packs the exact
//! canonicalized signed `f32` `skew_x` tangent into `GlyphKey::dilation`, keeping `GlyphKey`
//! strictly locked at 32 bytes.

use super::fill::Residency;
use super::place::{DIRECT_WRITE_KEY, Face, GLIDE_PHASES, Placed, WINDFOIL_KEY, atlas_quad};
use crate::raster::synthetic_bold;
use crate::raster::windfoil::{FaceKind, face_kind, resolve_font_ref};
use crate::*;

/// Dedicated `GlyphKey::apple` tag for unhinted external glyph runs.
///
/// Sets both `DIRECT_WRITE_KEY` (`0x80`) and `WINDFOIL_KEY` (`0x40`), a combination never emitted
/// by `glyph_key_tag` (Apple uses `0..=7`, Windfoil sets `0x40` only, DirectWrite sets `0x80`
/// only), so it cannot collide with any other pipeline and is ignored by Windfoil's mask cache.
pub const EXTERNAL_UNHINTED_KEY: u8 = DIRECT_WRITE_KEY | WINDFOIL_KEY;

/// Maximum finite `|skew_x|` tangent accepted by the unhinted external glyph rasterizer.
pub const MAX_EXTERNAL_SKEW_X: f32 = 4.0;

/// Quantizes `at` to Skia's quarter-pixel X (in sixtieths: `0, 15, 30, 45`) and either
/// quarter-pixel Y (`0..=3`, when `subpixel_y` is `true`) or rounded whole-pixel Y (`0`).
#[inline]
pub fn place_external(at: [f32; 2], subpixel_y: bool) -> ([f32; 2], [u8; 2]) {
    let (fx, subpx) = windows::glyph_x(at[0]);
    let (fy, subpy) = if subpixel_y {
        let qy = (((at[1] * 256.0).round() / 256.0 + 0.125) * 4.0).floor();
        let fy = (qy / 4.0).floor() + 0.0;
        let subpy = ((qy - fy * 4.0) as u8).min(GlyphKey::MAX_SUBPY);
        (fy, subpy)
    } else {
        (at[1].round() + 0.0, 0)
    };
    ([fx + 0.0, fy], [subpx.min(GlyphKey::MAX_SUBPX), subpy])
}

/// Canonicalizes a Skia `SkFont::setSkewX` tangent (clamping to `[-4.0, 4.0]`, mapping non-finite
/// and `-0.0` to `+0.0`).
#[inline]
pub fn canonical_skew_x(skew_x: f32) -> f32 {
    if !skew_x.is_finite() {
        0.0
    } else {
        skew_x.clamp(-MAX_EXTERNAL_SKEW_X, MAX_EXTERNAL_SKEW_X) + 0.0
    }
}

impl crate::raster::RasterState {
    /// Rasterizes (once) and appends one externally shaped glyph with hinting disabled,
    /// quarter-pixel X (and optional quarter-pixel Y) positioning, exact signed `skew_x`
    /// (Skia `SkFont::setSkewX` convention: negative leans right, e.g. `-0.25`), and symmetric
    /// Skia `kStdFakeBoldInterpKeys` emboldening when `face.bold` is set.
    ///
    /// Color-font faces (`COLR`/`CBDT`/`sbix`/`SVG `) fall back to the standard atlas path so
    /// color emoji remain intact.
    #[allow(clippy::too_many_arguments)]
    pub fn push_external_unhinted_glyph(
        &mut self,
        atlas: &mut Atlas,
        smoothing: FontSmoothing,
        face: &Face,
        coords: &[i16],
        glyph: u16,
        at: [f32; 2],
        skew_x: f32,
        subpixel_y: bool,
        out: &mut Vec<GlyphQuad>,
    ) -> Placed {
        let font_index = face.font.index;
        if font_index > u32::from(u16::MAX) {
            return Placed::Other;
        }
        let font_id = face.font.data.id();
        let font_size = face.size;
        let skew_x = canonical_skew_x(skew_x);
        let ([fx, fy], [subpx, subpy]) = place_external(at, subpixel_y);
        let key = GlyphKey::new(
            font_id,
            font_index,
            u32::from(glyph),
            font_size.to_bits(),
            face.coords_key,
            subpx,
            subpy,
            skew_x.to_bits(),
            EXTERNAL_UNHINTED_KEY,
            0,
            face.bold,
        );
        if let Some(entry) = atlas.map.get(&key) {
            return match entry.mask() {
                Some(a) => {
                    atlas.touch_mask(a);
                    out.push(atlas_quad(a, fx, fy, 0, 0));
                    Placed::Atlas(a, [subpx, subpy])
                }
                None => Placed::Empty([subpx, subpy]),
            };
        }
        let data = face.font.data.as_ref();
        let mut font_ref = None;
        let kind = match self.face_kinds.entry((font_id, font_index)) {
            std::collections::hash_map::Entry::Occupied(occ) => *occ.get(),
            std::collections::hash_map::Entry::Vacant(vac) => {
                let Some(fr) = resolve_font_ref(&mut font_ref, data, font_index) else {
                    return Placed::Other;
                };
                *vac.insert(face_kind(&fr))
            }
        };
        if kind == FaceKind::Color {
            return self.push_glyph_atlas(
                atlas, smoothing, face, coords, u32::from(glyph), at, 1.0, 0, 0, out,
            );
        }
        let Some(fr) = resolve_font_ref(&mut font_ref, data, font_index) else {
            return Placed::Other;
        };
        let phase_x = f32::from(subpx) / coretext_match::PHASES;
        let shift_y = f32::from(subpy) / f32::from(GLIDE_PHASES);
        // Skia's `setSkewX` is in Y-down screen coordinates (`x' = x + skew_x * y_down`);
        // `outline_glyph_scaled` emits Y-up coordinates, so negate `skew_x`.
        let lean = -skew_x;
        let placed = synthetic_bold::with_unhinted_mask(
            &fr,
            coords,
            glyph,
            font_size,
            phase_x,
            shift_y,
            lean,
            face.bold,
            |res| match res {
                Some((mask, p)) if p.width > 0 && p.height > 0 && mask.iter().any(|&c| c != 0) => {
                    match atlas.put(p.width, p.height, mask, p.left, p.top) {
                        Some(g) => Rasterized::Placed(g),
                        None => Rasterized::Unplaced,
                    }
                }
                _ => Rasterized::Empty,
            },
        );
        match placed {
            Rasterized::Placed(g) => {
                atlas.map.insert(key, Residency::Uploaded(g));
                out.push(atlas_quad(g, fx, fy, 0, 0));
                Placed::Atlas(g, [subpx, subpy])
            }
            Rasterized::Empty => {
                atlas.map.insert(key, Residency::Blank);
                Placed::Empty([subpx, subpy])
            }
            Rasterized::Unplaced => {
                rune_core::marks::text_missed();
                Placed::Other
            }
        }
    }
}
