//! CSS Grid §11.6–§11.8 track maximization, flexible track expansion, `auto-fit` collapse,
//! `auto` track stretching, and track alignment.

use crate::geom::{AbstractAxis, AvailableSpace};
use crate::length::MAX_GRID_TRACKS;
use crate::scratch::{
    GridItemState, GridTrackState, apply_alignment_fallback, compute_alignment_offset,
};
use crate::types::{AlignContent, AlignContentKeyword};

use super::occupancy::range_is_clear;
use super::track::finite_flex;

pub(super) fn maximize_tracks(tracks: &mut [GridTrackState], avail: AvailableSpace, frozen: &mut Vec<u8>) {
    let used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let mut free = avail.compute_free_space(used);
    if free == f32::INFINITY {
        for t in tracks.iter_mut() {
            if !t.is_gutter && !t.is_collapsed && t.growth_limit.is_finite() {
                t.base_size = t.growth_limit;
            }
        }
        return;
    }
    if !free.is_finite() || free <= 0.0 {
        return;
    }
    frozen.clear();
    frozen.resize(tracks.len(), 0);
    loop {
        let mut count = 0usize;
        for (i, t) in tracks.iter().enumerate() {
            if !t.is_gutter && !t.is_collapsed && !t.is_flexible() && frozen[i] == 0 && t.growth_limit > t.base_size + 1e-4 {
                count += 1;
            }
        }
        if count == 0 || free <= 1e-4 {
            break;
        }
        let share = free / count as f32;
        let mut any_clamped = false;
        let mut spent = 0.0;
        for (i, t) in tracks.iter_mut().enumerate() {
            if !t.is_gutter && !t.is_collapsed && !t.is_flexible() && frozen[i] == 0 && t.growth_limit > t.base_size + 1e-4 {
                let cap = t.growth_limit - t.base_size;
                if share >= cap {
                    t.base_size = t.growth_limit;
                    frozen[i] = 1;
                    spent += cap;
                    any_clamped = true;
                } else {
                    t.base_size += share;
                    spent += share;
                }
            }
        }
        free -= spent;
        if !any_clamped {
            break;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn expand_flexible_tracks(
    tracks: &mut [GridTrackState],
    items: &[GridItemState],
    axis: AbstractAxis,
    avail: AvailableSpace,
    axis_min_size: Option<f32>,
    axis_max_size: Option<f32>,
    span_buf: &mut Vec<(u64, u32)>,
    peak_span_buf: &mut usize,
    fr_buf: &mut Vec<(u64, u32)>,
    peak_fr_buf: &mut usize,
) {
    let cell_count = (tracks.len() / 2).min(MAX_GRID_TRACKS);
    let mut flex_bits = [0u64; MAX_GRID_TRACKS.div_ceil(64)];
    let mut any_flex = false;
    for c in 0..cell_count {
        let t = &tracks[2 * c + 1];
        if !t.is_gutter && !t.is_collapsed && t.is_flexible() {
            flex_bits[c >> 6] |= 1u64 << (c & 63);
            any_flex = true;
        }
    }
    if !any_flex {
        return;
    }
    let fr_size = match avail {
        AvailableSpace::Definite(avail_px) => {
            if !avail_px.is_finite() {
                0.0
            } else {
                let used: f32 = tracks.iter().map(|t| t.base_size).sum();
                if avail_px - used <= 0.0 {
                    0.0
                } else {
                    find_fr_size(tracks, avail_px, fr_buf, peak_fr_buf)
                }
            }
        }
        AvailableSpace::MinContent => 0.0,
        AvailableSpace::MaxContent => {
            let mut fr = tracks
                .iter()
                .filter(|t| !t.is_gutter && !t.is_collapsed && t.is_flexible())
                .map(|t| {
                    let f = finite_flex(t);
                    if f > 1.0 { t.base_size / f } else { t.base_size }
                })
                .max_by(|a, b| a.total_cmp(b))
                .unwrap_or(0.0);
            // Collapse duplicate `(c0, c1)` item spans to their maximum `max_content` contribution
            // before invoking `find_fr_size` (which is monotonic in `space`).
            let span_base = span_buf.len();
            for it in items {
                let Some(max_c) = it.max_content_cache.get(axis) else { continue };
                if !max_c.is_finite() || max_c <= 0.0 {
                    continue;
                }
                let (c0, c1) = it.cell_range(axis);
                let c1 = c1.min(cell_count);
                if c0 < c1 {
                    let key = ((c0 as u64) << 16) | (c1 as u64);
                    span_buf.push((key, max_c.to_bits()));
                }
            }
            if span_buf.len() > span_base {
                *peak_span_buf = (*peak_span_buf).max(span_buf.len());
                crate::flex::sort_u64_u32_pairs(&mut span_buf[span_base..]);
                let mut i = span_base;
                while i < span_buf.len() {
                    let key = span_buf[i].0;
                    let mut best = f32::from_bits(span_buf[i].1);
                    i += 1;
                    while i < span_buf.len() && span_buf[i].0 == key {
                        best = best.max(f32::from_bits(span_buf[i].1));
                        i += 1;
                    }
                    let c0 = (key >> 16) as usize;
                    let c1 = (key & 0xffff) as usize;
                    if !range_is_clear(&flex_bits, c0, c1) {
                        let span_slice = &tracks[(2 * c0 + 1)..=(2 * c1 - 1)];
                        fr = fr.max(find_fr_size(span_slice, best, fr_buf, peak_fr_buf));
                    }
                }
                span_buf.truncate(span_base);
            }
            let hyp: f32 = tracks
                .iter()
                .map(|t| {
                    if !t.is_gutter && !t.is_collapsed && t.is_flexible() {
                        t.base_size.max(finite_flex(t) * fr)
                    } else {
                        t.base_size
                    }
                })
                .sum();
            let min_s = axis_min_size.filter(|v| v.is_finite()).unwrap_or(0.0).max(0.0);
            let max_s = axis_max_size.filter(|v| v.is_finite()).map_or(f32::INFINITY, |m| m.max(min_s));
            if hyp < min_s {
                find_fr_size(tracks, min_s, fr_buf, peak_fr_buf)
            } else if hyp > max_s {
                find_fr_size(tracks, max_s, fr_buf, peak_fr_buf)
            } else {
                fr
            }
        }
    };
    for t in tracks.iter_mut() {
        if !t.is_gutter && !t.is_collapsed && t.is_flexible() {
            let grown = finite_flex(t) * fr_size;
            if grown.is_finite() {
                t.base_size = t.base_size.max(grown);
            }
            t.growth_limit = t.base_size;
        }
    }
}

/// CSS Grid §11.7.1: `Find the Size of an fr` in `O(T)` when no flexible track freezes and
/// `O(T log T)` worst-case by sweeping flexible tracks sorted by `base_size / flex` descending.
fn find_fr_size(
    tracks: &[GridTrackState],
    space: f32,
    fr_buf: &mut Vec<(u64, u32)>,
    peak_fr_buf: &mut usize,
) -> f32 {
    if !space.is_finite() || space <= 0.0 {
        return 0.0;
    }
    let mut leftover = f64::from(space);
    let mut flex_sum = 0.0f64;
    let mut active = 0usize;
    let mut any_pos_base = false;
    for t in tracks {
        let f = if !t.is_gutter && !t.is_collapsed && t.is_flexible() { finite_flex(t) } else { 0.0 };
        if f == 0.0 {
            leftover -= f64::from(t.base_size);
        } else {
            flex_sum += f64::from(f);
            active += 1;
            if t.base_size > 0.0 {
                any_pos_base = true;
            }
        }
    }
    if active == 0 || !flex_sum.is_finite() || flex_sum <= 0.0 || !leftover.is_finite() || leftover <= 0.0 {
        return 0.0;
    }
    let hyp0_f64 = leftover / flex_sum.max(1.0);
    let hyp0 = hyp0_f64 as f32;
    if !hyp0.is_finite() || hyp0 <= 0.0 {
        return 0.0;
    }
    if !any_pos_base {
        return hyp0;
    }
    let needs_freeze = tracks.iter().any(|t| {
        if t.is_gutter || t.is_collapsed || !t.is_flexible() || t.base_size <= 0.0 || t.base_size.is_nan() {
            return false;
        }
        let f = finite_flex(t);
        f > 0.0 && f64::from(f) * hyp0_f64 < f64::from(t.base_size)
    });
    if !needs_freeze {
        return hyp0;
    }
    let base = fr_buf.len();
    for (i, t) in tracks.iter().enumerate() {
        if t.is_gutter || t.is_collapsed || !t.is_flexible() || t.base_size <= 0.0 || t.base_size.is_nan() {
            continue;
        }
        let f = finite_flex(t);
        if f > 0.0 {
            // Both `base_size` and `f` are strictly positive (non-NaN), so IEEE-754 bits order
            // `ratio` monotonically and `!bits` sorts descending.
            let ratio = f64::from(t.base_size) / f64::from(f);
            fr_buf.push((!ratio.to_bits(), i as u32));
        }
    }
    *peak_fr_buf = (*peak_fr_buf).max(fr_buf.len());
    crate::flex::sort_u64_u32_pairs(&mut fr_buf[base..]);
    let mut pos = base;
    let result = loop {
        if active == 0 || !flex_sum.is_finite() || flex_sum <= 0.0 || !leftover.is_finite() || leftover <= 0.0 {
            break 0.0;
        }
        let hyp_f64 = leftover / flex_sum.max(1.0);
        let hyp = hyp_f64 as f32;
        if !hyp.is_finite() || hyp <= 0.0 {
            break 0.0;
        }
        let mut any_new = false;
        while pos < fr_buf.len() {
            let t = &tracks[fr_buf[pos].1 as usize];
            let f = finite_flex(t);
            if f64::from(f) * hyp_f64 < f64::from(t.base_size) {
                leftover -= f64::from(t.base_size);
                flex_sum -= f64::from(f);
                active -= 1;
                pos += 1;
                any_new = true;
            } else {
                break;
            }
        }
        if !any_new {
            break hyp;
        }
    };
    fr_buf.truncate(base);
    result
}

pub(super) fn stretch_auto_tracks(
    tracks: &mut [GridTrackState],
    axis_min_size: Option<f32>,
    expand_avail: AvailableSpace,
    align: AlignContent,
) {
    if !matches!(align.keyword(), AlignContentKeyword::Normal | AlignContentKeyword::Stretch) { return; }
    let used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let free = if expand_avail.is_definite() {
        expand_avail.compute_free_space(used)
    } else {
        axis_min_size.map_or(0.0, |min_s| min_s - used)
    };
    if !free.is_finite() || free <= 0.0 { return; }
    let count = tracks.iter().filter(|t| !t.is_gutter && !t.is_collapsed && t.max.is_auto()).count();
    if count == 0 { return; }
    let add = free / count as f32;
    for t in tracks.iter_mut() {
        if !t.is_gutter && !t.is_collapsed && t.max.is_auto() {
            t.base_size += add;
            t.growth_limit = t.base_size;
        }
    }
}

/// Collapses empty `auto-fit` tracks inside `range` (never implicit tracks outside `range`).
pub(super) fn collapse_empty_auto_fit(
    tracks: &mut [GridTrackState],
    items: &[GridItemState],
    axis: AbstractAxis,
    range: core::ops::Range<usize>,
) {
    let count = (tracks.len() / 2).min(MAX_GRID_TRACKS);
    let r_start = range.start.min(count);
    let r_end = range.end.min(count);
    if r_start >= r_end {
        return;
    }
    let mut occupied = [0u64; MAX_GRID_TRACKS.div_ceil(64)];
    for it in items {
        let (s, e) = it.cell_range(axis);
        for c in s..e.min(count) {
            occupied[c >> 6] |= 1u64 << (c & 63);
        }
    }
    let mut seen_kept = r_start > 0;
    for c in r_start..r_end {
        if (occupied[c >> 6] >> (c & 63)) & 1 == 0 {
            tracks[2 * c + 1].is_collapsed = true;
            tracks[2 * c + 1].base_size = 0.0;
            tracks[2 * c + 1].growth_limit = 0.0;
            let g_idx = if !seen_kept { 2 * c + 2 } else { 2 * c };
            tracks[g_idx].is_collapsed = true;
            tracks[g_idx].base_size = 0.0;
            tracks[g_idx].growth_limit = 0.0;
        } else {
            seen_kept = true;
        }
    }
}

/// Computes `offset` for every track entry using `align` (`justify-content` / `align-content`).
pub(super) fn align_tracks(
    tracks: &mut [GridTrackState],
    origin: f32,
    inner_size: f32,
    align: AlignContent,
) {
    let total_used: f32 = tracks.iter().map(|t| t.base_size).sum();
    let raw_free = inner_size - total_used;
    let free = if raw_free.is_finite() { raw_free } else { 0.0 };
    let non_collapsed = tracks.iter().filter(|t| !t.is_gutter && !t.is_collapsed).count();
    let eff = match align.keyword() {
        AlignContentKeyword::Normal => AlignContent::START,
        _ => align,
    };
    let mode = apply_alignment_fallback(free, non_collapsed, eff);
    let mut pos = if origin.is_finite() { origin } else { 0.0 };
    let mut content_idx = 0usize;
    let mut pending_gap = 0.0f32;
    for t in tracks.iter_mut() {
        if t.is_collapsed {
            t.offset = pos;
            continue;
        }
        if t.is_gutter {
            t.offset = pos;
            pending_gap += t.base_size;
        } else {
            let delta = compute_alignment_offset(free, non_collapsed, pending_gap, mode, false, content_idx == 0);
            pos += delta;
            t.offset = pos;
            pos += t.base_size;
            pending_gap = 0.0;
            content_idx += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::find_fr_size;
    use crate::length::CompactLength;
    use crate::scratch::GridTrackState;

    fn fr_track(base: f32, fr: f32) -> GridTrackState {
        let mut t = GridTrackState::track(CompactLength::AUTO, CompactLength::fr(fr));
        t.base_size = base;
        t
    }

    #[test]
    fn find_fr_size_cascading_freeze_and_sub_unit_flex() {
        let tracks = [fr_track(100.0, 1.0), fr_track(60.0, 1.0), fr_track(10.0, 1.0), fr_track(0.0, 1.0)];
        let mut buf = vec![(99, 7)];
        let mut peak = 0;
        // Total 200: 100 freezes (100/3=33.3), 60 freezes (40/2=20), 10 and 0 stay at 20.
        let fr = find_fr_size(&tracks, 200.0, &mut buf, &mut peak);
        assert!((fr - 20.0).abs() < 1e-5, "got {fr}");
        assert_eq!(buf, [(99, 7)]);

        // 100 and 60 freeze, leaving 10 for the 10-base 1fr track (exact fit -> 10.0).
        let fr_exact = find_fr_size(&tracks[..3], 170.0, &mut buf, &mut peak);
        assert!((fr_exact - 10.0).abs() < 1e-5, "got {fr_exact}");
        // All remaining space is exhausted once 100 and 60 freeze -> 0.0.
        let fr_zero = find_fr_size(&tracks[..3], 160.0, &mut buf, &mut peak);
        assert_eq!(fr_zero, 0.0);
        assert_eq!(buf, [(99, 7)]);

        // Sub-unit remaining flex factor clamps divisor to 1.0.
        let sub = [fr_track(80.0, 1.0), fr_track(0.0, 0.5)];
        let fr_sub = find_fr_size(&sub, 100.0, &mut buf, &mut peak);
        assert!((fr_sub - 20.0).abs() < 1e-5, "got {fr_sub}");
    }
}
