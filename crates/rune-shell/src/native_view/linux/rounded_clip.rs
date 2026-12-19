//! Pure-Rust X11 SHAPE bounding/input rectangle band planning for enclosing
//! [`NativeViewRoundedClip`](super::super::NativeViewRoundedClip) ancestors.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(
        test,
        feature = "test-hooks",
        all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android")),
            feature = "x11"
        ),
    )),
    allow(dead_code)
)]

use super::super::NativeViewRoundedClip;
use super::super::cutout::{normalize_radii, rounded_clip_scanline_bands};
use super::plan::{MAX_SHAPE_RECTS, X11Rect, X11ShapeRect, edge_rounded_rect};

/// Maximum inclusive edge coordinate accepted by X11 16-bit signed region boxes (`i16::MAX`).
const MAX_SHAPE_COORD: i32 = i16::MAX as i32;

/// Clips `[x0, y0, x1, y1]` to `0..=MAX_SHAPE_COORD` and discards empty or inverted rectangles
/// (`x1 <= x0 || y1 <= y0`) so clamping origins above `32_767` can never produce overlaps.
#[inline]
fn clip_to_shape_bounds([x0, y0, x1, y1]: [i32; 4]) -> Option<[i32; 4]> {
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let cx0 = x0.clamp(0, MAX_SHAPE_COORD);
    let cy0 = y0.clamp(0, MAX_SHAPE_COORD);
    let cx1 = x1.clamp(0, MAX_SHAPE_COORD);
    let cy1 = y1.clamp(0, MAX_SHAPE_COORD);
    (cx1 > cx0 && cy1 > cy0).then_some([cx0, cy0, cx1, cy1])
}

/// Accumulates horizontal slices `[y0, y1)` in ascending, non-overlapping `y` order into strict
/// non-overlapping X11 YX-banded rectangles, coalescing vertically abutting bands with matching
/// horizontal spans and enforcing [`MAX_SHAPE_RECTS`].
#[derive(Default)]
struct YxBandBuilder {
    out: Vec<X11ShapeRect>,
    prev_start: usize,
    prev_end_y: Option<i32>,
}

impl YxBandBuilder {
    /// Appends one horizontal slice `[y0, y1)` whose `spans` are sorted and strictly separated
    /// (`prev.1 < next.0`) within `0..=MAX_SHAPE_COORD`. Returns `false` if appending would exceed
    /// [`MAX_SHAPE_RECTS`].
    fn push_slice(&mut self, y0: i32, y1: i32, spans: &[(i32, i32)]) -> bool {
        if y1 <= y0 || spans.is_empty() {
            return true;
        }
        let can_merge = self.prev_end_y == Some(y0) && {
            let prev = &self.out[self.prev_start..];
            prev.len() == spans.len()
                && prev.iter().zip(spans).all(|(r, &(sx0, sx1))| {
                    i32::from(r.x) == sx0 && i32::from(r.x) + i32::from(r.w) == sx1
                })
        };
        if can_merge {
            let new_h = (y1 - i32::from(self.out[self.prev_start].y)) as u16;
            for r in &mut self.out[self.prev_start..] {
                r.h = new_h;
            }
            self.prev_end_y = Some(y1);
            return true;
        }
        if self.out.len() + spans.len() > MAX_SHAPE_RECTS {
            return false;
        }
        self.prev_start = self.out.len();
        let h = (y1 - y0) as u16;
        for &(sx0, sx1) in spans {
            self.out.push(X11ShapeRect::new(sx0 as i16, y0 as i16, (sx1 - sx0) as u16, h));
        }
        self.prev_end_y = Some(y1);
        true
    }
}

/// Intersects `rects` with sorted, non-overlapping `bands`, clipping every endpoint to
/// `0..=MAX_SHAPE_COORD`, discarding empty/inverted rects, and returning strict non-overlapping
/// YX-banded rectangles (or an empty `Vec` if [`MAX_SHAPE_RECTS`] would be exceeded).
fn band_intersect_rects(bands: &[[i32; 4]], rects: Vec<X11ShapeRect>) -> Vec<X11ShapeRect> {
    let base: Vec<[i32; 4]> = rects
        .into_iter()
        .filter_map(|sr| {
            let sx0 = i32::from(sr.x);
            let sy0 = i32::from(sr.y);
            clip_to_shape_bounds([sx0, sy0, sx0 + i32::from(sr.w), sy0 + i32::from(sr.h)])
        })
        .collect();
    if base.is_empty() {
        return Vec::new();
    }
    let mut builder = YxBandBuilder::default();
    let mut band_rects: Vec<[i32; 4]> = Vec::new();
    let mut ys: Vec<i32> = Vec::new();
    let mut spans: Vec<(i32, i32)> = Vec::new();
    // `bands` is already sorted and non-overlapping in `y`, so banding each band independently
    // feeds strictly ascending non-overlapping slices into `builder`.
    for &band in bands {
        let Some([bx0, by0, bx1, by1]) = clip_to_shape_bounds(band) else {
            continue;
        };
        band_rects.clear();
        ys.clear();
        for &[sx0, sy0, sx1, sy1] in &base {
            let x0 = sx0.max(bx0);
            let y0 = sy0.max(by0);
            let x1 = sx1.min(bx1);
            let y1 = sy1.min(by1);
            if x1 > x0 && y1 > y0 {
                band_rects.push([x0, y0, x1, y1]);
                ys.push(y0);
                ys.push(y1);
            }
        }
        if band_rects.is_empty() {
            continue;
        }
        ys.sort_unstable();
        ys.dedup();
        for pair in ys.windows(2) {
            let (y0, y1) = (pair[0], pair[1]);
            spans.clear();
            for &[rx0, ry0, rx1, ry1] in &band_rects {
                if ry0 <= y0 && ry1 >= y1 {
                    spans.push((rx0, rx1));
                }
            }
            if spans.is_empty() {
                continue;
            }
            spans.sort_unstable();
            let mut write = 0usize;
            for read in 1..spans.len() {
                if spans[read].0 <= spans[write].1 {
                    spans[write].1 = spans[write].1.max(spans[read].1);
                } else {
                    write += 1;
                    spans[write] = spans[read];
                }
            }
            spans.truncate(write + 1);
            if !builder.push_slice(y0, y1, &spans) {
                return Vec::new();
            }
        }
    }
    builder.out
}

/// Applies an enclosing `rounded_clip` to `clip_win`'s `clip_shape` in `clip_rect`-local physical
/// pixels, emitting strict non-overlapping YX-banded rectangles clipped to `0..=i16::MAX`.
///
/// Returns `None` when `base_shape` is `None` and the resulting shape stays the full rectangle
/// `[0, 0, clip_rect.w, clip_rect.h]` within `0..=i16::MAX` (or `rounded_clip` is absent,
/// non-finite, or empty), `Some(empty)` when no pixels remain visible within `0..=i16::MAX` (or
/// intersecting with `base_shape` exceeds [`MAX_SHAPE_RECTS`], signalling the caller to hide the
/// slot rather than misclipping), and `Some(rects)` otherwise.
#[doc(hidden)]
pub fn apply_x11_rounded_clip(
    clip_rect: X11Rect,
    rounded_clip: Option<NativeViewRoundedClip>,
    base_shape: Option<Vec<X11ShapeRect>>,
) -> Option<Vec<X11ShapeRect>> {
    let normalize_base = |shape: Option<Vec<X11ShapeRect>>| {
        shape.map(|rects| band_intersect_rects(&[[0, 0, MAX_SHAPE_COORD, MAX_SHAPE_COORD]], rects))
    };
    let Some(rc) = rounded_clip else {
        return normalize_base(base_shape);
    };
    if clip_rect.is_empty() || !rc.rect.iter().all(|v| v.is_finite()) {
        return normalize_base(base_shape);
    }
    let r = edge_rounded_rect(rc.rect);
    if r.is_empty() {
        return normalize_base(base_shape);
    }
    let cw = clip_rect.w.min(i32::from(u16::MAX));
    let ch = clip_rect.h.min(i32::from(u16::MAX));
    let rx = r.x.saturating_sub(clip_rect.x);
    let ry = r.y.saturating_sub(clip_rect.y);
    let raw_r = rc.radii.map(|v| {
        if v.is_finite() && v > 0.0 {
            f64::from(v)
        } else {
            0.0
        }
    });
    let radii = normalize_radii(raw_r, f64::from(r.w), f64::from(r.h));
    let bands = if radii.iter().all(|&v| v <= 0.5) {
        vec![[0, 0, cw, ch]]
    } else {
        rounded_clip_scanline_bands(cw, ch, [rx, ry, r.w, r.h], radii)
    };
    if bands.is_empty() {
        return Some(Vec::new());
    }
    if let Some(rects) = base_shape {
        return Some(band_intersect_rects(&bands, rects));
    }
    if bands.len() == 1
        && bands[0] == [0, 0, cw, ch]
        && cw <= MAX_SHAPE_COORD
        && ch <= MAX_SHAPE_COORD
    {
        return None;
    }
    let mut builder = YxBandBuilder::default();
    for band in bands {
        let Some([x0, y0, x1, y1]) = clip_to_shape_bounds(band) else {
            continue;
        };
        if !builder.push_slice(y0, y1, &[(x0, x1)]) {
            return Some(Vec::new());
        }
    }
    Some(builder.out)
}
