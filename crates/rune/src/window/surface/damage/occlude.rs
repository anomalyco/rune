//! Suffix opaque-occluder narrowing for [`super::Damage`] and [`super::PresentDamage`].
//!
//! When a static opaque overlay (such as a bottom sheet or modal dialog) sits in the byte-identical
//! suffix of the instance stream while content scrolls or animates behind it, pixels strictly
//! inside the overlay's conservative opaque interior cannot change between frames. Subtracting
//! those opaque boxes from the differing middle slice's dirty rectangles keeps partial damage
//! active for the exposed region and lets `arm_damage_culled` skip drawing the static overlay's
//! interior primitives.

use crate::render::{Instance, Kind, occluder_opaque_box_max_area};

use super::diff::{area_u64, join};
use super::RECTS;

/// Maximum distinct suffix opaque occluders tracked per frame.
pub(super) const MAX_SUFFIX_OCCLUDERS: usize = 8;

/// Returns the layer nesting depth after scanning `slice` starting from `depth`, or `None` if a
/// `Kind::LayerEnd` underflows depth zero.
#[inline]
fn layer_depth_after(slice: &[Instance], mut depth: usize) -> Option<usize> {
    for inst in slice {
        match inst.kind() {
            Some(Kind::Layer) => depth = depth.checked_add(1)?,
            Some(Kind::LayerEnd) => depth = depth.checked_sub(1)?,
            _ => {}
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

/// Collects conservative integer opaque boxes (`[x0, y0, x1, y1]`) from the byte-identical suffix
/// `new_full[new_full.len() - end..]` that unconditionally overwrite pixels drawn by earlier
/// differing instances.
///
/// Clears `out` whenever `suffix` is empty, contains `Kind::Effect`, `Kind::BackdropBlur`, or an
/// unrecognised kind, has unbalanced layers, or is not entered at top-level layer depth `0` in
/// both `old_full` and `new_full`.
pub(super) fn collect_suffix_occluders(
    old_full: &[Instance],
    new_full: &[Instance],
    start: usize,
    end: usize,
    size: (u32, u32),
    out: &mut Vec<[u32; 4]>,
) {
    out.clear();
    if end == 0 || size.0 == 0 || size.1 == 0 {
        return;
    }
    let suffix = &new_full[new_full.len() - end..];
    let mut depth = 0usize;
    for inst in suffix {
        match inst.kind() {
            Some(Kind::Layer) => depth += 1,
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
                        push_occluder(out, [x0, y0, x1, y1]);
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
    let Some(prefix_depth) = layer_depth_after(&old_full[..start], 0) else {
        out.clear();
        return;
    };
    if layer_depth_after(&old_full[start..old_full.len() - end], prefix_depth) != Some(0)
        || layer_depth_after(&new_full[start..new_full.len() - end], prefix_depth) != Some(0)
    {
        out.clear();
    }
}

/// Subtracts every opaque box in `occluders` from `rects`, keeping the exposed strips disjoint
/// (without `near`-merging across the occluded hole) and collapsing excess rectangles via
/// minimum-waste pairwise merging so the result never exceeds [`RECTS`].
pub(super) fn subtract_occluders(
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