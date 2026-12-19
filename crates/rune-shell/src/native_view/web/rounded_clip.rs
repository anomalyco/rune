//! CSS `clip-path` composition combining an enclosing [`NativeViewRoundedClip`](super::super::NativeViewRoundedClip)
//! with optional non-modal overlay occlusion cutouts on web (`wasm32`).

#![forbid(unsafe_code)]
#![cfg_attr(
    not(any(target_arch = "wasm32", test, feature = "test-hooks")),
    allow(dead_code)
)]

use super::super::cutout::{
    ClipCutout, MAX_SUBTRACT_RECTS, MaskPlan, cutouts_touch_rounded_corners,
    rounded_clip_scanline_bands, subtract_rects,
};
use super::plan::{css_clip_path, push_css_num, push_cutout_subpath, push_rect_subpath, round2};

/// Formats a `clip_frame`-local rounded clip as CSS
/// `inset(Tpx Rpx Bpx Lpx round TLpx TRpx BRpx BLpx)`, or returns `None` when all radii round
/// below the 0.05 CSS px threshold.
#[doc(hidden)]
pub fn format_inset_rounded(clip_w: f64, clip_h: f64, rc: &ClipCutout) -> Option<String> {
    let [lx, ly, lw, lh] = rc.rect;
    let radii = rc.radii.map(|v| {
        let r = round2(v.max(0.0));
        if r < 0.05 { 0.0 } else { r }
    });
    if radii == [0.0; 4] {
        return None;
    }
    let offsets = [ly, clip_w - (lx + lw), clip_h - (ly + lh), lx];
    let mut out = String::with_capacity(72);
    out.push_str("inset(");
    for (idx, val) in offsets.into_iter().enumerate() {
        if idx > 0 {
            out.push(' ');
        }
        push_css_num(&mut out, val);
        out.push_str("px");
    }
    out.push_str(" round");
    for r in radii {
        out.push(' ');
        push_css_num(&mut out, r);
        out.push_str("px");
    }
    out.push(')');
    Some(out)
}

/// Intersects disjoint visible rectangles against `rc`'s merged scanline bands, keeping the output
/// capped at [`MAX_SUBTRACT_RECTS`].
fn intersect_rects_with_rounded_clip(
    clip_w: f64,
    clip_h: f64,
    visible: &[[f64; 4]],
    rc: &ClipCutout,
) -> Vec<[f64; 4]> {
    let cw = clip_w.ceil().clamp(0.0, 1_000_000.0) as i32;
    let ch = clip_h.ceil().clamp(0.0, 1_000_000.0) as i32;
    let [lx, ly, lw, lh] = rc.rect;
    let rx0 = lx.clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let ry0 = ly.clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let rx1 = (lx + lw).clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let ry1 = (ly + lh).clamp(-1_000_000.0, 1_000_000.0).round() as i32;
    let bands = rounded_clip_scanline_bands(
        cw,
        ch,
        [rx0, ry0, rx1.saturating_sub(rx0), ry1.saturating_sub(ry0)],
        rc.radii,
    );
    if bands.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for &v in visible {
        let vx0 = v[0];
        let vy0 = v[1];
        let vx1 = v[0] + v[2];
        let vy1 = v[1] + v[3];
        for &[bx0, by0, bx1, by1] in &bands {
            let x0 = vx0.max(f64::from(bx0));
            let y0 = vy0.max(f64::from(by0));
            let x1 = vx1.min(f64::from(bx1)).min(clip_w);
            let y1 = vy1.min(f64::from(by1)).min(clip_h);
            if x1 > x0 && y1 > y0 {
                if out.len() >= MAX_SUBTRACT_RECTS {
                    return out;
                }
                out.push([x0, y0, x1 - x0, y1 - y0]);
            }
        }
    }
    out
}

/// Builds the CSS `clip-path` value for a clip box of size `(clip_w, clip_h)` combining an
/// optional `rounded_clip` ancestor mask with overlay `cutouts` under `plan`.
#[doc(hidden)]
pub fn css_clip_path_with_rounded(
    clip_w: f64,
    clip_h: f64,
    cutouts: &[ClipCutout],
    plan: &MaskPlan,
    rounded_clip: Option<&ClipCutout>,
) -> Option<String> {
    let Some(rc) = rounded_clip else {
        return css_clip_path(clip_w, clip_h, cutouts, plan);
    };
    let Some(inset) = format_inset_rounded(clip_w, clip_h, rc) else {
        return css_clip_path(clip_w, clip_h, cutouts, plan);
    };
    match plan {
        MaskPlan::None => Some(inset),
        MaskPlan::FullyOccluded => Some("inset(50%)".into()),
        MaskPlan::EvenOddCutouts if !cutouts_touch_rounded_corners(cutouts, rc) => {
            let mut path = String::with_capacity(96 + cutouts.len() * 64);
            push_cutout_subpath(&mut path, rc);
            for cutout in cutouts {
                push_cutout_subpath(&mut path, cutout);
            }
            Some(format!("path(evenodd, '{path}')"))
        }
        MaskPlan::EvenOddCutouts | MaskPlan::DisjointVisibleRects(_) => {
            let owned;
            let visible = match plan {
                MaskPlan::DisjointVisibleRects(v) => v.as_slice(),
                _ => {
                    owned = subtract_rects([0.0, 0.0, clip_w, clip_h], cutouts);
                    owned.as_slice()
                }
            };
            let clipped = intersect_rects_with_rounded_clip(clip_w, clip_h, visible, rc);
            if clipped.is_empty() {
                return Some("inset(50%)".into());
            }
            let mut path = String::with_capacity(clipped.len() * 48);
            for rect in clipped {
                push_rect_subpath(&mut path, rect);
            }
            Some(format!("path(nonzero, '{path}')"))
        }
    }
}
