//! Maps in-place [`DirtyAtlasRect`](crate::pixels::DirtyAtlasRect) updates to the affected
//! `KIND_IMAGE` instances' screen-space damage rectangles, falling back cleanly to a whole-frame
//! redraw whenever a dirty image sits inside an `El::cache` or non-in-place layer.

use crate::pixels::DirtyAtlasRect;
use crate::render::{Instance, Kind, LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM};

use super::{
    Area, RECTS, add, area_u64, bounds_from_quad, clip_bounds, cluster_many, exceeds_most_pct,
    intersect_rect, join,
};

/// Result of mapping pending [`DirtyAtlasRect`] writes against the current frame's instances.
#[doc(hidden)] pub enum ImageDamage {
    /// No `KIND_IMAGE` instance sampled any dirty atlas rect (e.g. offscreen or clipped away).
    None,
    /// Affected `KIND_IMAGE` instances were outside `El::cache` and non-in-place layers.
    Rects { rects: Vec<[u32; 4]>, first_idx: usize },
    /// At least one dirty `KIND_IMAGE` lies inside an `El::cache` or non-in-place layer, has
    /// non-finite geometry, or encounters unbalanced layers; redraw the whole frame.
    Whole,
}

/// Strictly pointwise, non-cached `Kind::Layer` check (no blur, turn, affine, perspective,
/// shader, motion blur, drop shadow, scroll-fade blur, or `El::cache`). Admits plain (`0.0`),
/// `LAYER_MASK_PARAM` (`4.0`), and `LAYER_FADE_STOPS_PARAM` (`9.0`), matching `rune-render`'s
/// non-cached `LayerPartialMode::Pointwise` layers.
fn layer_is_plain_in_place(inst: &Instance) -> bool {
    inst.params[2].is_finite()
        && inst.params[2] <= 0.0
        && inst.border[1].is_finite()
        && inst.border[1] == 0.0
        && (inst.params[3] == 0.0
            || inst.params[3] == LAYER_MASK_PARAM
            || inst.params[3] == LAYER_FADE_STOPS_PARAM)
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

/// Compact page bitset (exact for pages `0..64`, overflow bit for pages `>= 64`) used to skip
/// unaffected `Kind::Image` instances in O(1) during `collect_image_damage`.
#[derive(Clone, Copy, Default)]
struct DirtyPageMask {
    low: u64,
    has_high: bool,
}

impl DirtyPageMask {
    #[inline]
    fn insert(&mut self, page: usize) {
        if page < 64 {
            self.low |= 1u64 << page;
        } else {
            self.has_high = true;
        }
    }

    #[inline]
    const fn may_contain(self, page: usize) -> bool {
        if page < 64 {
            (self.low & (1u64 << page)) != 0
        } else {
            self.has_high
        }
    }

    #[inline]
    const fn is_empty(self) -> bool {
        self.low == 0 && !self.has_high
    }
}

#[inline]
const fn dirty_non_empty(d: &DirtyAtlasRect) -> bool {
    d.rect[2] > 0 && d.rect[3] > 0 && d.slot[2] > 0 && d.slot[3] > 0
}

#[inline]
const fn full_slot_covers(outer: &DirtyAtlasRect, inner: &DirtyAtlasRect) -> bool {
    outer.page == inner.page
        && outer.rect[0] == outer.slot[0]
        && outer.rect[1] == outer.slot[1]
        && outer.rect[2] == outer.slot[2]
        && outer.rect[3] == outer.slot[3]
        && outer.rect[0] <= inner.rect[0]
        && outer.rect[1] <= inner.rect[1]
        && outer.rect[0].saturating_add(outer.rect[2])
            >= inner.rect[0].saturating_add(inner.rect[2])
        && outer.rect[1].saturating_add(outer.rect[3])
            >= inner.rect[1].saturating_add(inner.rect[3])
}

/// Builds a [`DirtyPageMask`] and coalesces duplicate or full-page-subsumed [`DirtyAtlasRect`]s
/// so bursts of newly landed shelf/standalone thumbnails scan each affected page at most once.
fn coalesce_dirty_images<'a>(
    dirty_images: &'a [DirtyAtlasRect],
) -> (DirtyPageMask, std::borrow::Cow<'a, [DirtyAtlasRect]>) {
    let mut mask = DirtyPageMask::default();
    match dirty_images {
        [] => (mask, std::borrow::Cow::Borrowed(&[])),
        [one] => {
            if dirty_non_empty(one) {
                mask.insert(one.page);
                (mask, std::borrow::Cow::Borrowed(dirty_images))
            } else {
                (mask, std::borrow::Cow::Borrowed(&[]))
            }
        }
        many => {
            let mut out: Vec<DirtyAtlasRect> = Vec::with_capacity(many.len());
            for &d in many {
                if !dirty_non_empty(&d) {
                    continue;
                }
                if out.iter().any(|e| *e == d || full_slot_covers(e, &d)) {
                    continue;
                }
                if d.rect == d.slot {
                    out.retain(|e| !full_slot_covers(&d, e));
                }
                mask.insert(d.page);
                out.push(d);
            }
            (mask, std::borrow::Cow::Owned(out))
        }
    }
}

/// Scans `instances` for every `Kind::Image` overlapping any rect in `dirty_images`, enforcing
/// enclosing layer safety and clipping each rect to the active plain layer clip stack.
#[doc(hidden)] pub fn collect_image_damage(
    instances: &[Instance],
    dirty_images: &[DirtyAtlasRect],
    size: (u32, u32),
    clip_stack: &mut Vec<[u32; 4]>,
) -> ImageDamage {
    let (page_mask, coalesced) = coalesce_dirty_images(dirty_images);
    if page_mask.is_empty() {
        return ImageDamage::None;
    }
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
                let page_f = inst.params[0];
                if !page_f.is_finite() || page_f < 0.0 || page_f.fract() != 0.0 {
                    continue;
                }
                let page = page_f as usize;
                if !page_mask.may_contain(page) {
                    continue;
                }
                for dirty in coalesced.iter() {
                    if dirty.page != page {
                        continue;
                    }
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
                        if let Some(r) = clipped
                            && rects.last() != Some(&r)
                        {
                            rects.push(r);
                        }
                    }
                    if inst.params[3] >= 1.5 || dirty.rect == dirty.slot {
                        break;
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
#[doc(hidden)] pub fn merge_image_rects(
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
        rune_core::sort::small_sort_unstable_by(&mut combined, |a, b| (a[1], a[0]) < (b[1], b[0]));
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