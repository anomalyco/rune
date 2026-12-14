//! Maps in-place [`DirtyAtlasRect`](crate::pixels::DirtyAtlasRect) updates to the affected
//! `KIND_IMAGE` instances' screen-space damage rectangles, falling back cleanly to a whole-frame
//! redraw whenever a dirty image sits inside an `El::cache` or non-in-place layer.

use crate::pixels::DirtyAtlasRect;
use crate::render::{Instance, Kind};

use super::{
    Area, RECTS, add, area_u64, bounds_from_quad, clip_bounds, cluster_many, exceeds_most_pct,
    intersect_rect, join,
};

/// Result of mapping pending [`DirtyAtlasRect`] writes against the current frame's instances.
pub(super) enum ImageDamage {
    /// No `KIND_IMAGE` instance sampled any dirty atlas rect (e.g. offscreen or clipped away).
    None,
    /// Affected `KIND_IMAGE` instances were outside `El::cache` and non-in-place layers.
    Rects { rects: Vec<[u32; 4]>, first_idx: usize },
    /// At least one dirty `KIND_IMAGE` lies inside an `El::cache` or non-in-place layer, has
    /// non-finite geometry, or encounters unbalanced layers; redraw the whole frame.
    Whole,
}

/// Strictly pointwise, non-cached `Kind::Layer` check (no blur, turn, affine, perspective,
/// shader, mask, motion blur, or `El::cache`).
fn layer_is_plain_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite()
        && inst.params[2] <= 0.0
        && inst.border[1].is_finite()
        && inst.border[1] == 0.0
        && inst.params[3] == 0.0
        && !inst.is_affine_layer()
        && !inst.is_perspective_layer()
}

/// Computes the overlapping texel span `[ix0, iy0, ix1, iy1]` when `inst` (`Kind::Image`) samples
/// `dirty`. Returns `None` on non-finite coordinates, `Some(None)` when disjoint, and
/// `Some(Some(span))` when overlapping (including a 1-texel bilinear pad clamped to `dirty.slot`).
fn dirty_texel_overlap(inst: &Instance, dirty: &DirtyAtlasRect) -> Option<Option<[f32; 4]>> {
    let page = inst.params[0];
    if !page.is_finite() || page < 0.0 || page.fract() != 0.0 || page as usize != dirty.page {
        return Some(None);
    }
    if !inst.rect.iter().all(|v| v.is_finite())
        || !inst.clip.iter().all(|v| v.is_finite())
        || !inst.uv.iter().all(|v| v.is_finite())
        || !inst.params[3].is_finite()
    {
        return None;
    }
    let [u0, v0, uw, vh] = inst.uv;
    if uw < 0.0 || vh < 0.0 {
        return None;
    }
    if uw == 0.0 || vh == 0.0 || inst.rect[2] <= 0.0 || inst.rect[3] <= 0.0 {
        return Some(None);
    }
    let [dx, dy, dw, dh] = dirty.rect;
    let [sx, sy, sw, sh] = dirty.slot;
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return Some(None);
    }
    let du0 = (dx as f32 - 1.0).max(sx as f32);
    let dv0 = (dy as f32 - 1.0).max(sy as f32);
    let du1 = (dx.saturating_add(dw) as f32 + 1.0).min(sx.saturating_add(sw) as f32);
    let dv1 = (dy.saturating_add(dh) as f32 + 1.0).min(sy.saturating_add(sh) as f32);
    let ix0 = u0.max(du0);
    let iy0 = v0.max(dv0);
    let ix1 = (u0 + uw).min(du1);
    let iy1 = (v0 + vh).min(dv1);
    if ix1 <= ix0 || iy1 <= iy0 {
        return Some(None);
    }
    Some(Some([ix0, iy0, ix1, iy1]))
}

/// Maps `overlap` (`[ix0, iy0, ix1, iy1]` in atlas texels) onto device-pixel screen bounds for
/// `inst`, falling back to full clipped instance bounds for wrapped or full-slot updates.
fn map_dirty_to_screen(
    inst: &Instance,
    dirty: &DirtyAtlasRect,
    overlap: [f32; 4],
    size: (u32, u32),
) -> Option<[u32; 4]> {
    let wrapped = inst.params[3] >= 1.5;
    let full_slot = dirty.rect == dirty.slot;
    if wrapped || full_slot {
        return bounds_from_quad(
            inst.rect[0],
            inst.rect[1],
            inst.rect[0] + inst.rect[2],
            inst.rect[1] + inst.rect[3],
            inst.clip,
            size,
        );
    }
    let [u0, v0, uw, vh] = inst.uv;
    let [ix0, iy0, ix1, iy1] = overlap;
    let tx0 = ((ix0 - u0) / uw).clamp(0.0, 1.0);
    let ty0 = ((iy0 - v0) / vh).clamp(0.0, 1.0);
    let tx1 = ((ix1 - u0) / uw).clamp(0.0, 1.0);
    let ty1 = ((iy1 - v0) / vh).clamp(0.0, 1.0);
    let rx0 = inst.rect[0] + tx0 * inst.rect[2];
    let ry0 = inst.rect[1] + ty0 * inst.rect[3];
    let rx1 = inst.rect[0] + tx1 * inst.rect[2];
    let ry1 = inst.rect[1] + ty1 * inst.rect[3];
    bounds_from_quad(rx0, ry0, rx1, ry1, inst.clip, size)
}

/// Scans `instances` for every `Kind::Image` overlapping any rect in `dirty_images`, enforcing
/// enclosing layer safety and clipping each rect to the active plain layer clip stack.
pub(super) fn collect_image_damage(
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
) -> ImageDamage {
    clip_stack.clear();
    let mut unsafe_depth: Option<usize> = None;
    let mut rects: Vec<[u32; 4]> = Vec::new();
    let mut first_idx: Option<usize> = None;
    for (idx, inst) in instances.iter().enumerate() {
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none()
                    && (!layer_is_plain_in_place(inst) || inst.clip.iter().any(|v| v.is_nan()))
                {
                    unsafe_depth = Some(clip_stack.len());
                }
                let clip = clip_bounds(inst.clip, size);
                clip_stack.push(
                    clip_stack
                        .last()
                        .map_or(clip, |&p| intersect_rect(p, clip).unwrap_or([0; 4])),
                );
            }
            Some(Kind::LayerEnd) => {
                if clip_stack.pop().is_none() {
                    return ImageDamage::Whole;
                }
                if unsafe_depth == Some(clip_stack.len()) {
                    unsafe_depth = None;
                }
            }
            Some(Kind::Image) => {
                for dirty in dirty_images {
                    let Some(overlap_opt) = dirty_texel_overlap(inst, dirty) else {
                        return ImageDamage::Whole;
                    };
                    let Some(overlap) = overlap_opt else {
                        continue;
                    };
                    if unsafe_depth.is_some() {
                        return ImageDamage::Whole;
                    }
                    first_idx.get_or_insert(idx);
                    if let Some(r) = map_dirty_to_screen(inst, dirty, overlap, size) {
                        let clipped = match clip_stack.last().copied() {
                            Some(c) => intersect_rect(r, c),
                            None => Some(r),
                        };
                        if let Some(r) = clipped {
                            rects.push(r);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !clip_stack.is_empty() {
        return ImageDamage::Whole;
    }
    match first_idx {
        Some(first_idx) => ImageDamage::Rects { rects, first_idx },
        None => ImageDamage::None,
    }
}

/// Folds `extra` dirty rectangles into `existing` (`Area::Rects`), respecting `RECTS` clustering
/// and the `most_pct` full-frame area threshold, and updates `seen` (union for `frame-profile`).
pub(super) fn merge_image_rects(
    existing: Vec<[u32; 4]>,
    extra: Vec<[u32; 4]>,
    size: (u32, u32),
    seen: &mut Option<[u32; 4]>,
    most_pct: u32,
) -> (Area, &'static str) {
    if extra.is_empty() {
        return (Area::Rects(existing), "image rects");
    }
    let mut combined = existing;
    combined.extend(extra);
    for &r in &combined {
        *seen = Some(seen.map_or(r, |s| join(s, r)));
    }
    let rects = if combined.len() > 256 {
        cluster_many(&combined, size, most_pct)
    } else {
        combined.sort_unstable_by_key(|r| (r[1], r[0]));
        // `add` keeps at most `RECTS` rects (and never more than it was given), so one
        // allocation covers every call.
        let mut out = Vec::with_capacity(combined.len().min(RECTS));
        for r in combined {
            add(&mut out, r);
        }
        out
    };
    let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    if exceeds_most_pct(total, size, most_pct) {
        (Area::All, "most of it changed")
    } else {
        (Area::Rects(rects), "image rects")
    }
}