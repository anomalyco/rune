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
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

/// What Blink adds to each advance in synthetic bold, in points (`SimpleFontData`'s
/// `SyntheticBoldOffset`, a CSS pixel).
pub(crate) const ADVANCE: f32 = 1.0;

/// Upper bound on retained thread-local synthetic-bold scratch bytes before releasing back to `0`.
const MAX_SCRATCH_BYTES: usize = 512 << 10;

/// The stroke Skia adds round a glyph `ppem` device px tall (`SkScalarInterpFunc` over
/// 9 → 1/24 and 36 → 1/32, held past either end).
pub(crate) fn stroke(ppem: f32) -> f32 {
    let t = ((ppem - 9.0) / (36.0 - 9.0)).clamp(0.0, 1.0);
    ppem * (1.0 / 24.0 + t * (1.0 / 32.0 - 1.0 / 24.0))
}

#[derive(Default)]
struct BoldScratch {
    location: Vec<NormalizedCoord>,
    path: Vec<Command>,
    raster: Scratch,
    mask: Vec<u8>,
}

impl BoldScratch {
    fn heap_bytes(&self) -> usize {
        self.location
            .capacity()
            .saturating_mul(std::mem::size_of::<NormalizedCoord>())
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

thread_local! {
    static BOLD_SCRATCH: RefCell<BoldScratch> = RefCell::new(BoldScratch::default());
}

/// Releases this thread's synthetic-bold rasterizer scratch buffers on idle rest.
pub(crate) fn shrink_idle_scratch() {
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

impl OutlinePen for BoldPen<'_> {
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
    skew: u8,
) -> Option<Placement> {
    let g = font.outline_glyphs().get(GlyphId::new(glyph as u32))?;
    scratch.location.clear();
    scratch
        .location
        .extend(coords.iter().map(|&c| NormalizedCoord::from_bits(c)));
    let lean = if skew == 0 {
        0.0
    } else {
        (skew as f32).to_radians().tan()
    };
    scratch.path.clear();
    let mut pen = BoldPen {
        lean,
        phase_x,
        shift_y,
        path: &mut scratch.path,
    };
    g.draw(
        DrawSettings::unhinted(Size::new(ppem), LocationRef::new(&scratch.location)),
        &mut pen,
    )
    .ok()?;
    if scratch.path.is_empty() {
        return None;
    }
    let mut style = Stroke::new(stroke(ppem));
    style.join(Join::Miter).miter_limit(4.0);
    let at = Mask::with_scratch(&scratch.path[..], &mut scratch.raster)
        .style(Style::Embolden(style))
        .format(Format::Alpha)
        .origin(Origin::BottomLeft)
        .render_into_vec(&mut scratch.mask);
    Some(at)
}

/// Rasterizes `glyph`'s emboldened coverage into thread-local reusable scratch buffers and passes
/// the mutable coverage slice and [`Placement`] to `f` without per-glyph heap allocations.
#[allow(clippy::too_many_arguments)]
pub(crate) fn with_mask<R>(
    font: &FontRef<'_>,
    coords: &[i16],
    glyph: u16,
    ppem: f32,
    phase_x: f32,
    shift_y: f32,
    skew: u8,
    f: impl FnOnce(Option<(&mut [u8], Placement)>) -> R,
) -> R {
    BOLD_SCRATCH.with(|cell| {
        if let Ok(scratch) = cell.try_borrow_mut() {
            let mut guard = BoldScratchGuard(scratch);
            let at = rasterize_into(&mut guard.0, font, coords, glyph, ppem, phase_x, shift_y, skew);
            let arg = at.map(|p| (&mut guard.0.mask[..], p));
            f(arg)
        } else {
            let mut local = BoldScratch::default();
            let at = rasterize_into(&mut local, font, coords, glyph, ppem, phase_x, shift_y, skew);
            let arg = at.map(|p| (&mut local.mask[..], p));
            f(arg)
        }
    })
}