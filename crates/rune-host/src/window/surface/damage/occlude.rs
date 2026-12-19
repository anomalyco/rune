//! Suffix opaque-occluder narrowing for [`super::Damage`] and [`super::PresentDamage`].
//!
//! When a static opaque overlay (such as a bottom sheet or modal dialog) sits in the byte-identical
//! suffix of the instance stream while content scrolls or animates behind it, pixels strictly
//! inside the overlay's conservative opaque interior cannot change between frames. Subtracting
//! those opaque boxes from the differing middle slice's dirty rectangles keeps partial damage
//! active for the exposed region and lets `arm_damage_culled` skip drawing the static overlay's
//! interior primitives.

use crate::render::{Instance, Kind, occluder_opaque_box_max_area};

use super::diff::{area_u64, intersect_rect, join, layer_is_in_place};
use super::RECTS;

/// Maximum distinct suffix opaque occluders tracked per frame.
#[doc(hidden)] pub const MAX_SUFFIX_OCCLUDERS: usize = 8;

#[inline]
fn is_safe_layer(inst: &Instance) -> bool {
    layer_is_in_place(inst) && !inst.clip.iter().any(|v| v.is_nan())
}

/// Returns the layer nesting depth after scanning the shared `prefix` (`old_full[..start]`), or
/// `None` if a `Kind::LayerEnd` underflows depth zero or a non-in-place / NaN-clip `Kind::Layer`
/// remains open across `start`.
#[inline]
fn prefix_layer_depth(prefix: &[Instance]) -> Option<usize> {
    let mut depth = 0usize;
    let mut unsafe_depth: Option<usize> = None;
    for inst in prefix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if unsafe_depth.is_none() && !is_safe_layer(inst) {
                    unsafe_depth = Some(depth);
                }
                depth = depth.checked_add(1)?;
            }
            Some(Kind::LayerEnd) => {
                depth = depth.checked_sub(1)?;
                if unsafe_depth == Some(depth) {
                    unsafe_depth = None;
                }
            }
            _ => {}
        }
    }
    unsafe_depth.is_none().then_some(depth)
}

/// Returns the layer nesting depth after scanning a differing middle slice starting from `depth`,
/// or `None` if it contains `Kind::BackdropBlur`, `Kind::Effect`, an unrecognised kind, a
/// non-in-place / NaN-clip `Kind::Layer`, or an underflowing `Kind::LayerEnd`.
#[inline]
fn middle_layer_depth(slice: &[Instance], mut depth: usize) -> Option<usize> {
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => {
                if !is_safe_layer(inst) {
                    return None;
                }
                depth = depth.checked_add(1)?;
            }
            Some(Kind::LayerEnd) => depth = depth.checked_sub(1)?,
            Some(Kind::BackdropBlur | Kind::Effect) | None => return None,
            Some(_) => {}
        }
    }
    Some(depth)
}

#[inline]
fn contains(outer: [u32; 4], inner: [u32; 4]) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

fn push_occluder(out: &mut Vec<[u32; 4]>, rect: [u32; 4]) {
    if out.iter().any(|&existing| contains(existing, rect)) {
        return;
    }
    out.retain(|&existing| !contains(rect, existing));
    if out.len() < MAX_SUFFIX_OCCLUDERS {
        out.push(rect);
        return;
    }
    let area = area_u64(rect);
    if let Some((idx, &smallest)) = out.iter().enumerate().min_by_key(|&(_, &r)| area_u64(r))
        && area > area_u64(smallest)
    {
        out[idx] = rect;
    }
}

#[cfg(any(test, feature = "test-hooks"))]
rune_core::tls::thread_local! {
    static PREFIX_SCAN_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Returns and resets the number of times [`collect_suffix_occluders_in`] entered the prefix and
/// middle layer-depth validation pass on the calling thread.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn take_prefix_scan_count() -> usize {
    PREFIX_SCAN_COUNT.with(|c| c.replace(0))
}

/// Collects conservative integer opaque boxes (`[x0, y0, x1, y1]`) from the byte-identical suffix
/// `new_full[new_full.len() - end..]` that unconditionally overwrite pixels drawn by earlier
/// differing instances.
///
/// Clears `out` whenever `suffix` is empty, either middle slice or `suffix` contains
/// `Kind::Effect`, `Kind::BackdropBlur`, an unrecognised kind, or a non-in-place `Kind::Layer`,
/// a non-in-place `Kind::Layer` stays open across `start`, layers are unbalanced, or `suffix` is
/// not entered at top-level layer depth `0` in both `old_full` and `new_full`.
#[doc(hidden)] pub fn collect_suffix_occluders(
    old_full: &[Instance],
    new_full: &[Instance],
    start: usize,
    end: usize,
    size: (u32, u32),
    out: &mut Vec<[u32; 4]>,
) {
    collect_suffix_occluders_in(old_full, new_full, start, end, size, None, out);
}

/// Like [`collect_suffix_occluders`], keeping only suffix occluders intersecting `dirty_bbox` when
/// provided and returning before scanning `old_full[..start]` or either middle slice whenever none
/// intersect.
#[doc(hidden)] pub fn collect_suffix_occluders_in(
    old_full: &[Instance],
    new_full: &[Instance],
    start: usize,
    end: usize,
    size: (u32, u32),
    dirty_bbox: Option<[u32; 4]>,
    out: &mut Vec<[u32; 4]>,
) {
    out.clear();
    if end == 0
        || size.0 == 0
        || size.1 == 0
        || dirty_bbox.is_some_and(|b| b[2] <= b[0] || b[3] <= b[1])
    {
        return;
    }
    let suffix = &new_full[new_full.len() - end..];
    let mut depth = 0usize;
    for inst in suffix {
        match inst.kind() {
            Some(Kind::Layer) => {
                if !is_safe_layer(inst) {
                    out.clear();
                    return;
                }
                depth += 1;
            }
            Some(Kind::LayerEnd) => {
                if depth == 0 {
                    out.clear();
                    return;
                }
                depth -= 1;
            }
            Some(Kind::Effect | Kind::BackdropBlur) | None => {
                out.clear();
                return;
            }
            Some(Kind::Rect) if depth == 0 => {
                if let Some(opaque) = occluder_opaque_box_max_area(inst) {
                    let x0 = opaque[0].ceil().max(0.0).min(size.0 as f32) as u32;
                    let y0 = opaque[1].ceil().max(0.0).min(size.1 as f32) as u32;
                    let x1 = opaque[2].floor().max(0.0).min(size.0 as f32) as u32;
                    let y1 = opaque[3].floor().max(0.0).min(size.1 as f32) as u32;
                    if x1 > x0 && y1 > y0 {
                        let rect = [x0, y0, x1, y1];
                        if dirty_bbox.is_none_or(|b| intersect_rect(rect, b).is_some()) {
                            push_occluder(out, rect);
                        }
                    }
                }
            }
            Some(_) => {}
        }
    }
    if depth != 0 || out.is_empty() {
        out.clear();
        return;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    PREFIX_SCAN_COUNT.with(|c| c.set(c.get() + 1));
    let Some(prefix_depth) = prefix_layer_depth(&old_full[..start]) else {
        out.clear();
        return;
    };
    if middle_layer_depth(&old_full[start..old_full.len() - end], prefix_depth) != Some(0)
        || middle_layer_depth(&new_full[start..new_full.len() - end], prefix_depth) != Some(0)
    {
        out.clear();
    }
}

/// Subtracts every opaque box in `occluders` from `rects`, keeping the exposed strips disjoint
/// (without `near`-merging across the occluded hole) and collapsing excess rectangles via
/// minimum-waste pairwise merging so the result never exceeds [`RECTS`].
#[doc(hidden)] pub fn subtract_occluders(
    mut rects: Vec<[u32; 4]>,
    occluders: &[[u32; 4]],
    scratch: &mut Vec<[u32; 4]>,
) -> Vec<[u32; 4]> {
    if rects.is_empty() || occluders.is_empty() {
        return rects;
    }
    for &occ in occluders {
        scratch.clear();
        for r in rects.drain(..) {
            if r[2] <= occ[0] || occ[2] <= r[0] || r[3] <= occ[1] || occ[3] <= r[1] {
                scratch.push(r);
                continue;
            }
            let ix0 = r[0].max(occ[0]);
            let iy0 = r[1].max(occ[1]);
            let ix1 = r[2].min(occ[2]);
            let iy1 = r[3].min(occ[3]);
            if r[1] < iy0 {
                scratch.push([r[0], r[1], r[2], iy0]);
            }
            if iy1 < r[3] {
                scratch.push([r[0], iy1, r[2], r[3]]);
            }
            if r[0] < ix0 && iy0 < iy1 {
                scratch.push([r[0], iy0, ix0, iy1]);
            }
            if ix1 < r[2] && iy0 < iy1 {
                scratch.push([ix1, iy0, r[2], iy1]);
            }
        }
        std::mem::swap(&mut rects, scratch);
        if rects.is_empty() {
            break;
        }
    }
    while rects.len() > RECTS {
        let mut best = (u64::MAX, u64::MAX, 0usize, 1usize);
        for a in 0..rects.len() {
            let area_a = area_u64(rects[a]);
            for b in a + 1..rects.len() {
                let union_area = area_u64(join(rects[a], rects[b]));
                let waste = union_area.saturating_sub(area_a).saturating_sub(area_u64(rects[b]));
                if (waste, union_area) < (best.0, best.1) {
                    best = (waste, union_area, a, b);
                }
            }
        }
        let rb = rects.swap_remove(best.3);
        let ra = rects.swap_remove(best.2);
        let merged = join(ra, rb);
        rects.retain(|&r| !contains(merged, r));
        rects.push(merged);
    }
    rects
}