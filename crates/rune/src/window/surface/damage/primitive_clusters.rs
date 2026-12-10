//! Bounded spatial clustering for dense plain-root primitive changes (`> MANY` instances).
//!
//! When dense charts or sparklines (`Shape`, `Kind::Triangle`, `Kind::Segment`, `Kind::Rect`)
//! change more than `MANY` plain root primitives across disjoint screen regions (for example top
//! dashboard cards and bottom process-table sparklines), folding the differing middle slice into a
//! single bounding box can span more than `MOST` of the target and force a full-window redraw.
//!
//! This module runs only on the `Area::Many` middle-union fallback when no enclosing layer is open
//! across `start`. It validates and bounds every changed old and new record directly into a fixed
//! `8x8` stack grid under a strict work cap and merges clusters into at most `RECTS` strictly
//! non-overlapping dirty rectangles. Any layer, effect, backdrop blur, unknown kind, non-finite
//! geometry, work-cap overrun, or `> MOST` coverage fails closed cleanly.

use crate::render::{Instance, Kind};

use super::super::{MANY, RECTS};
use super::{area_u64, bounds_from_quad, join, push_near};

/// Coarse spatial grid dimension (`GRID * GRID = 64` stack buckets; bounded `O(1)` merge).
const GRID: usize = 8;
/// Hard cap on total old + new middle-slice instances scanned before delegating to `middle_union`.
const MAX_CLUSTER_INSTANCES: usize = 32_768;

/// Outcome of attempting to spatially cluster a `> MANY` plain-root middle slice.
pub(super) enum ClusterOutcome {
    /// Strictly non-overlapping dirty rectangles (`<= RECTS`) whose total area is `<= MOST`.
    Clustered(Vec<[u32; 4]>),
    /// Total dirty area exceeds `MOST` of the target; escalate directly to `Area::Many`.
    Many,
    /// Encountered a non-local hazard (`Kind::Effect`, `Kind::BackdropBlur`, unknown kind, or
    /// non-finite geometry); fail closed directly to `Area::All`.
    Unsafe,
    /// Not eligible for plain-root dense-primitive clustering (layer marker, work-cap overrun, or
    /// non-geometric bulk change); delegate cleanly to the existing `middle_union` path.
    Fallback,
}

enum PlainBounds {
    Layer,
    Unsafe,
    Plain { is_geom: bool, rect: Option<[u32; 4]> },
}

#[inline]
fn checked_plain_bounds(inst: &Instance, size: (u32, u32)) -> PlainBounds {
    let Some(kind) = inst.kind() else {
        return PlainBounds::Unsafe;
    };
    let is_geom = match kind {
        Kind::Layer | Kind::LayerEnd => return PlainBounds::Layer,
        Kind::Effect | Kind::BackdropBlur => return PlainBounds::Unsafe,
        Kind::Rect
        | Kind::Segment
        | Kind::Triangle
        | Kind::Gradient
        | Kind::Dashed
        | Kind::Radial => true,
        Kind::Shadow | Kind::Inset | Kind::Glyph | Kind::Image => false,
    };
    if !inst.rect.iter().all(|v| v.is_finite()) || !inst.clip.iter().all(|v| v.is_finite()) {
        return PlainBounds::Unsafe;
    }
    if matches!(kind, Kind::Rect | Kind::Shadow)
        && inst.uv[2] < 0.0
        && !inst.uv.iter().all(|v| v.is_finite())
    {
        return PlainBounds::Unsafe;
    }
    let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() else {
        return PlainBounds::Unsafe;
    };
    if ![x0, y0, x1, y1].iter().all(|v| v.is_finite()) {
        return PlainBounds::Unsafe;
    }
    PlainBounds::Plain {
        is_geom,
        rect: bounds_from_quad(x0, y0, x1, y1, inst.clip, size),
    }
}

#[inline]
fn bin_rect(
    buckets: &mut [Option<[u32; 4]>; GRID * GRID],
    r: [u32; 4],
    w2: u64,
    h2: u64,
    max_area: f32,
    check_max: bool,
) -> bool {
    let bx = (((u64::from(r[0]) + u64::from(r[2])) * GRID as u64) / w2).min((GRID - 1) as u64) as usize;
    let by = (((u64::from(r[1]) + u64::from(r[3])) * GRID as u64) / h2).min((GRID - 1) as u64) as usize;
    let slot = &mut buckets[by * GRID + bx];
    let next = slot.map_or(r, |b| join(b, r));
    if check_max && area_u64(next) as f32 > max_area {
        return false;
    }
    *slot = Some(next);
    true
}

#[inline]
fn rects_overlap(a: [u32; 4], b: [u32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

fn collapse_overlaps(rects: &mut Vec<[u32; 4]>) {
    let mut i = 0;
    while i < rects.len() {
        let mut merged = false;
        let mut j = i + 1;
        while j < rects.len() {
            if rects_overlap(rects[i], rects[j]) {
                let rj = rects.swap_remove(j);
                rects[i] = join(rects[i], rj);
                merged = true;
            } else {
                j += 1;
            }
        }
        if merged {
            i = 0;
        } else {
            i += 1;
        }
    }
}

/// Attempts to cluster the differing plain-root middle slices `old_mid` and `new_mid` into at most
/// `RECTS` strictly non-overlapping dirty rectangles whose total area stays within `max_area`.
///
/// Caller must have already verified `fallback == Area::Many` and that no `Kind::Layer` remains
/// open across `start` (`prefix_clip.is_none()`).
pub(super) fn try_cluster_middle(
    old_mid: &[Instance],
    new_mid: &[Instance],
    size: (u32, u32),
    max_area: f32,
    suffix_occluders: &[[u32; 4]],
    sub_scratch: &mut Vec<[u32; 4]>,
) -> ClusterOutcome {
    if size.0 == 0 || size.1 == 0 {
        return ClusterOutcome::Fallback;
    }
    if old_mid.len().saturating_add(new_mid.len()) > MAX_CLUSTER_INSTANCES {
        return ClusterOutcome::Fallback;
    }

    let check_max = suffix_occluders.is_empty();
    let (w2, h2) = (u64::from(size.0) * 2, u64::from(size.1) * 2);
    let mut buckets: [Option<[u32; 4]>; GRID * GRID] = [None; GRID * GRID];
    let (mut geom_count, mut other_count) = (0usize, 0usize);

    if old_mid.len() == new_mid.len() {
        for (o, n) in old_mid.iter().zip(new_mid) {
            let (o_geom, o_rect) = match checked_plain_bounds(o, size) {
                PlainBounds::Layer => return ClusterOutcome::Fallback,
                PlainBounds::Unsafe => return ClusterOutcome::Unsafe,
                PlainBounds::Plain { is_geom, rect } => (is_geom, rect),
            };
            if bytemuck::bytes_of(o) == bytemuck::bytes_of(n) {
                continue;
            }
            let (n_geom, n_rect) = match checked_plain_bounds(n, size) {
                PlainBounds::Layer => return ClusterOutcome::Fallback,
                PlainBounds::Unsafe => return ClusterOutcome::Unsafe,
                PlainBounds::Plain { is_geom, rect } => (is_geom, rect),
            };
            if o_geom { geom_count += 1; } else { other_count += 1; }
            if n_geom { geom_count += 1; } else { other_count += 1; }
            if let Some(r) = o_rect && !bin_rect(&mut buckets, r, w2, h2, max_area, check_max) {
                return ClusterOutcome::Many;
            }
            if let Some(r) = n_rect && !bin_rect(&mut buckets, r, w2, h2, max_area, check_max) {
                return ClusterOutcome::Many;
            }
        }
    } else {
        for inst in old_mid.iter().chain(new_mid) {
            let (is_geom, rect) = match checked_plain_bounds(inst, size) {
                PlainBounds::Layer => return ClusterOutcome::Fallback,
                PlainBounds::Unsafe => return ClusterOutcome::Unsafe,
                PlainBounds::Plain { is_geom, rect } => (is_geom, rect),
            };
            if is_geom { geom_count += 1; } else { other_count += 1; }
            if let Some(r) = rect && !bin_rect(&mut buckets, r, w2, h2, max_area, check_max) {
                return ClusterOutcome::Many;
            }
        }
    }

    if !(geom_count > MANY / 2 || (geom_count > 0 && geom_count >= other_count)) {
        return ClusterOutcome::Fallback;
    }

    let mut rects = Vec::with_capacity(RECTS.max(8));
    for b in buckets.into_iter().flatten() {
        push_near(&mut rects, b);
    }

    while rects.len() > RECTS {
        if check_max {
            let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
            if total as f32 > max_area {
                return ClusterOutcome::Many;
            }
        }
        let mut best = (u64::MAX, u64::MAX, 0usize, 1usize);
        for a in 0..rects.len() {
            let area_a = area_u64(rects[a]);
            for b in a + 1..rects.len() {
                let union_area = area_u64(join(rects[a], rects[b]));
                let waste = union_area.saturating_sub(area_a).saturating_sub(area_u64(rects[b]));
                if (waste, union_area) < (best.0, best.1) {
                    best = (waste, union_area, a, b);
                    if waste == 0 {
                        break;
                    }
                }
            }
        }
        let rb = rects.swap_remove(best.3);
        let ra = rects.swap_remove(best.2);
        push_near(&mut rects, join(ra, rb));
    }

    if !suffix_occluders.is_empty() {
        rects = super::super::occlude::subtract_occluders(rects, suffix_occluders, sub_scratch);
        collapse_overlaps(&mut rects);
    }

    let total: u64 = rects.iter().map(|&r| area_u64(r)).sum();
    if total as f32 > max_area {
        return ClusterOutcome::Many;
    }
    rects.sort_unstable_by_key(|r| (r[1], r[0], r[3], r[2]));
    ClusterOutcome::Clustered(rects)
}
