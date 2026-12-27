//! Synthetic bold, as Chromium's Skia draws it for text asking for bold of a face that has none
//! (SimSun, MS Gothic): the glyph's outline filled and stroked at once, the stroke
//! `size × [1/24 at 9 px … 1/32 at 36 px]` wide (`SkScalerContext::MakeRecAndEffects`,
//! `kStdFakeBoldInterpKeys`), so it grows by half that on every side with mitred joins, and Blink
//! widens each advance by a pixel ([`ADVANCE`]). Which runs take it is
//! `system_weight::synthetic_bold`; their brush carries [`SYNTHETIC_BOLD`] to the rasteriser.

use std::cell::{RefCell, RefMut};

use rune_svg::aaa::{Mask, Scratch, Style};
use rune_svg::path_stroke::Stroke;
use rune_svg::{Command, Format, Join, Origin, Placement, Point};
use rune_font::{F2Dot14, FontRef, GlyphId, GlyphScratch, OutlineSink};

/// What Blink adds to each advance in synthetic bold, in points (`SimpleFontData`'s
/// `SyntheticBoldOffset`, a CSS pixel).
pub const ADVANCE: f32 = 1.0;

/// Upper bound on retained thread-local synthetic-bold scratch bytes before releasing back to `0`.
const MAX_SCRATCH_BYTES: usize = 512 << 10;

/// The stroke Skia adds round a glyph `ppem` device px tall (`SkScalarInterpFunc` over
/// 9 → 1/24 and 36 → 1/32, held past either end).
pub fn stroke(ppem: f32) -> f32 {
    let t = ((ppem - 9.0) / (36.0 - 9.0)).clamp(0.0, 1.0);
    ppem * (1.0 / 24.0 + t * (1.0 / 32.0 - 1.0 / 24.0))
}

#[cfg(any(test, all(target_vendor = "apple", not(target_family = "wasm"))))]
fn dilate_1d(src: &[u8], w: usize, h: usize, sx: usize, sy: usize, len: usize, radius: f32) -> Vec<u8> {
    if w == 0 || h == 0 || len == 0 {
        return Vec::new();
    }
    let (full, frac) = (radius.floor() as usize, radius - radius.floor());
    let edge = full + 1;
    let mut dst = vec![0u8; w * h];
    for outer in 0..(w * h / len) {
        let base = outer * sy;
        for i in 0..len {
            let mut m = 0u8;
            for j in i.saturating_sub(full)..=(i + full).min(len - 1) {
                m = m.max(src[base + j * sx]);
            }
            if frac > 0.0 {
                if let Some(lo) = i.checked_sub(edge) {
                    m = m.max((f32::from(src[base + lo * sx]) * frac).round() as u8);
                }
                if i + edge < len {
                    m = m.max((f32::from(src[base + (i + edge) * sx]) * frac).round() as u8);
                }
            }
            dst[base + i * sx] = m;
        }
    }
    dst
}

/// Separable square max-dilation by `radius` px (integer core plus fractional edge weight),
/// used for platform-rasterized alpha masks (such as Apple `hvgl`) that lack extractable outlines.
#[cfg(any(test, all(target_vendor = "apple", not(target_family = "wasm"))))]
pub(crate) fn dilate_alpha(src: &[u8], w: usize, h: usize, radius: f32) -> Vec<u8> {
    let Some(len) = w.checked_mul(h) else {
        return Vec::new();
    };
    if w == 0 || h == 0 || src.len() < len {
        return Vec::new();
    }
    if !radius.is_finite() || radius <= 0.0 {
        return src[..len].to_vec();
    }
    let horiz = dilate_1d(src, w, h, 1, w, w, radius);
    dilate_1d(&horiz, w, h, w, 1, h, radius)
}

#[derive(Default)]
struct BoldScratch {
    location: Vec<F2Dot14>,
    glyph: GlyphScratch,
    path: Vec<Command>,
    raster: Scratch,
    mask: Vec<u8>,
}

impl BoldScratch {
    fn heap_bytes(&self) -> usize {
        self.location
            .capacity()
            .saturating_mul(std::mem::size_of::<F2Dot14>())
            .saturating_add(self.glyph.allocated_bytes())
            .saturating_add(self.path.capacity().saturating_mul(std::mem::size_of::<Command>()))
            .saturating_add(self.raster.heap_bytes())
            .saturating_add(self.mask.capacity())
    }

    fn finish_call(&mut self) {
        self.location.clear();
        self.path.clear();
        self.raster.clear();
        self.mask.clear();
        if self.heap_bytes() > MAX_SCRATCH_BYTES {
            *self = Self::default();
        }
    }
}

struct BoldScratchGuard<'a>(RefMut<'a, BoldScratch>);

impl Drop for BoldScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.finish_call();
    }
}

rune_core::tls::thread_local! {
    static BOLD_SCRATCH: RefCell<BoldScratch> = RefCell::new(BoldScratch::default());
}

/// Releases this thread's synthetic-bold rasterizer scratch buffers on idle rest.
pub fn shrink_idle_scratch() {
    BOLD_SCRATCH
        .try_with(|cell| {
            if let Ok(mut s) = cell.try_borrow_mut() {
                *s = BoldScratch::default();
            }
        })
        .ok();
}

struct BoldPen<'a> {
    lean: f32,
    phase_x: f32,
    shift_y: f32,
    path: &'a mut Vec<Command>,
}

impl BoldPen<'_> {
    fn p(&self, x: f32, y: f32) -> Point {
        Point::new(x + y * self.lean + self.phase_x, y - self.shift_y)
    }
}

impl OutlineSink for BoldPen<'_> {
    fn move_to(&mut self, x: f32, y: f32) {
        let a = self.p(x, y);
        self.path.push(Command::MoveTo(a));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        let a = self.p(x, y);
        self.path.push(Command::LineTo(a));
    }
    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let (a, b) = (self.p(cx0, cy0), self.p(x, y));
        self.path.push(Command::QuadTo(a, b));
    }
    fn curve_to(&mut self, c0x: f32, c0y: f32, c1x: f32, c1y: f32, x: f32, y: f32) {
        let (a, b, c) = (self.p(c0x, c0y), self.p(c1x, c1y), self.p(x, y));
        self.path.push(Command::CurveTo(a, b, c));
    }
    fn close(&mut self) {
        self.path.push(Command::Close);
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_into(
    scratch: &mut BoldScratch,
    font: &FontRef<'_>,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    lean: f32,
    embolden: bool,
) -> Option<Placement> {
    let upem = font.head().ok()?.units_per_em;
    if upem == 0 {
        return None;
    }
    scratch.location.clear();
    scratch
        .location
        .extend(coords.iter().map(|&c| F2Dot14::from_raw(c)));
    scratch.path.clear();
    let mut pen = BoldPen {
        lean,
        phase_x,
        shift_y,
        path: &mut scratch.path,
    };
    font.outline_glyph_scaled(
        GlyphId::new(glyph),
        &scratch.location,
        ppem / f32::from(upem),
        &mut scratch.glyph,
        &mut pen,
    )
    .ok()?;
    if scratch.path.is_empty() {
        return None;
    }
    let paint_style = if embolden {
        let mut style = Stroke::new(stroke(ppem));
        style.join(Join::Miter).miter_limit(4.0);
        Style::Embolden(style)
    } else {
        Style::Fill(rune_svg::Fill::NonZero)
    };
    let at = Mask::with_scratch(&scratch.path[..], &mut scratch.raster)
        .style(paint_style)
        .format(Format::Alpha)
        .origin(Origin::BottomLeft)
        .render_into_vec(&mut scratch.mask);
    Some(at)
}

/// Rasterizes `glyph`'s unhinted analytic-AA coverage (with optional signed horizontal `lean`
/// tangent in Y-up font coordinates, i.e. `-skew_x` in Skia's Y-down convention, and optional
/// symmetric Skia `kStdFakeBoldInterpKeys` `embolden`) into thread-local reusable scratch buffers.
#[allow(clippy::too_many_arguments)]
pub fn with_unhinted_mask<R>(
    font: &FontRef<'_>,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    lean: f32,
    embolden: bool,
    f: impl FnOnce(Option<(&mut [u8], Placement)>) -> R,
) -> R {
    BOLD_SCRATCH.with(|cell| {
        if let Ok(scratch) = cell.try_borrow_mut() {
            let mut guard = BoldScratchGuard(scratch);
            let at = rasterize_into(&mut guard.0, font, coords, glyph, ppem, phase_x, shift_y, lean, embolden);
            let arg = at.map(|p| (&mut guard.0.mask[..], p));
            f(arg)
        } else {
            let mut local = BoldScratch::default();
            let at = rasterize_into(&mut local, font, coords, glyph, ppem, phase_x, shift_y, lean, embolden);
            let arg = at.map(|p| (&mut local.mask[..], p));
            f(arg)
        }
    })
}

/// Rasterizes `glyph`'s emboldened coverage into thread-local reusable scratch buffers and passes
/// the mutable coverage slice and [`Placement`] to `f` without per-glyph heap allocations.
#[allow(clippy::too_many_arguments)]
pub fn with_mask<R>(
    font: &FontRef<'_>,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    skew: u8,
    f: impl FnOnce(Option<(&mut [u8], Placement)>) -> R,
) -> R {
    let lean = if skew == 0 { 0.0 } else { (skew as f32).to_radians().tan() };
    with_unhinted_mask(font, coords, glyph, ppem, phase_x, shift_y, lean, true, f)
}