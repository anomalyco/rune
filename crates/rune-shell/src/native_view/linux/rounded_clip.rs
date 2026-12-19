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

#[inline]
fn to_shape_rect([x0, y0, x1, y1]: [i32; 4]) -> X11ShapeRect {
    X11ShapeRect::new(
        x0.clamp(0, i32::from(i16::MAX)) as i16,
        y0.clamp(0, i32::from(i16::MAX)) as i16,
        (x1 - x0).clamp(1, i32::from(u16::MAX)) as u16,
        (y1 - y0).clamp(1, i32::from(u16::MAX)) as u16,
    )
}

/// Applies an enclosing `rounded_clip` to `clip_win`'s `clip_shape` in `clip_rect`-local physical
/// pixels using merged YX-banded scanline rectangles.
///
/// Returns `None` when the resulting shape stays the full rectangle `[0, 0, clip_rect.w, clip_rect.h]`,
/// `Some(empty)` when no pixels remain visible (or intersecting with `base_shape` exceeds
/// [`MAX_SHAPE_RECTS`], signalling the caller to hide the slot rather than misclipping), and
/// `Some(rects)` otherwise.
#[doc(hidden)]
pub fn apply_x11_rounded_clip(
    clip_rect: X11Rect,
    rounded_clip: Option<NativeViewRoundedClip>,
    base_shape: Option<Vec<X11ShapeRect>>,
) -> Option<Vec<X11ShapeRect>> {
    let Some(rc) = rounded_clip else {
        return base_shape;
    };
    if clip_rect.is_empty() || !rc.rect.iter().all(|v| v.is_finite()) {
        return base_shape;
    }
    let r = edge_rounded_rect(rc.rect);
    if r.is_empty() {
        return base_shape;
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
    if radii.iter().all(|&v| v <= 0.5) {
        return base_shape;
    }
    let bands = rounded_clip_scanline_bands(cw, ch, [rx, ry, r.w, r.h], radii);
    if bands.is_empty() {
        return Some(Vec::new());
    }
    if bands.len() == 1 && bands[0] == [0, 0, cw, ch] {
        return base_shape;
    }
    let Some(rects) = base_shape else {
        return Some(bands.into_iter().map(to_shape_rect).collect());
    };
    let mut out = Vec::with_capacity(rects.len().max(bands.len()));
    for sr in rects {
        let sx0 = i32::from(sr.x);
        let sy0 = i32::from(sr.y);
        let sx1 = sx0 + i32::from(sr.w);
        let sy1 = sy0 + i32::from(sr.h);
        for &[bx0, by0, bx1, by1] in &bands {
            let x0 = sx0.max(bx0);
            let y0 = sy0.max(by0);
            let x1 = sx1.min(bx1);
            let y1 = sy1.min(by1);
            if x1 > x0 && y1 > y0 {
                if out.len() >= MAX_SHAPE_RECTS {
                    return Some(Vec::new());
                }
                out.push(to_shape_rect([x0, y0, x1, y1]));
            }
        }
    }
    Some(out)
}
