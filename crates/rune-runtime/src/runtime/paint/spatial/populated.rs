//! Overscanned `populated_local_rect` / `cull_local_rect` sizing for [`super::SpatialTree`] scopes,
//! including prior-frame hysteresis and cross-axis sizing for nested orthogonal scrollers.

#![forbid(unsafe_code)]

use super::{PrevSpatialScope, SpatialEntry, SpatialTree, rigid, translate_clip};

#[inline]
fn overscan_pad(span: f32, on: bool, scale: f32) -> f32 {
    if on { (span * 0.5).max(32.0 * scale).min(2048.0 * scale) } else { 0.0 }
}

#[inline]
fn find_prev_scope(
    prev_scopes: &[PrevSpatialScope],
    sid: usize,
    entry: &SpatialEntry,
) -> Option<PrevSpatialScope> {
    let matches = |ps: &&PrevSpatialScope| {
        ps.node_id == entry.node_id && ps.parent == entry.parent && ps.kind == entry.kind
    };
    prev_scopes
        .get(sid)
        .filter(matches)
        .or_else(|| prev_scopes.iter().skip(1).find(matches))
        .copied()
}

/// Computes `(populated_local_rect, cull_local_rect)` for a newly flattened `SpatialTree` entry.
pub(super) fn compute_rects(tree: &SpatialTree, sid: usize, scale: f32) -> ([f32; 4], [f32; 4]) {
    let entry = tree.entries[sid];
    let p_idx = usize::from(entry.parent);
    let parent = tree.entries[p_idx];
    if let Some(rects) = nested_orthogonal_rects(tree, sid, &entry, p_idx, &parent, scale) {
        return rects;
    }
    let vw = tree.scratch[sid].vis_win;
    if !(vw[2] > vw[0] && vw[3] > vw[1]) {
        return ([0.0; 4], [0.0; 4]);
    }
    let off = tree.nodes[sid].offset;
    let vis = [vw[0] - off[0], vw[1] - off[1], vw[2] - off[0], vw[3] - off[1]];
    let is_rigid = entry.is_rigid_translate();
    let preserve_x = entry.is_container() && !entry.anc_scroll[0];
    let preserve_y = is_rigid && !entry.anc_scroll[1] && entry.offset_pt[1] != 0.0;
    let px = overscan_pad(vw[2] - vw[0], entry.anc_scroll[0], scale);
    let py = if preserve_y {
        512.0 * scale
    } else {
        overscan_pad(vw[3] - vw[1], entry.anc_scroll[1], scale)
    };
    let max_rigid_w = (tree.frame_vp[2] - tree.frame_vp[0]).max(0.0) + 1024.0 * scale;
    let x_overhang = if is_rigid {
        max_rigid_w
    } else if preserve_x && p_idx != 0 && parent.is_rigid_translate() {
        (parent.populated_local_rect[2] - parent.populated_local_rect[0]).max(1024.0 * scale)
    } else if preserve_x {
        1024.0 * scale
    } else {
        px * 3.0
    };
    let prev_scope = find_prev_scope(&tree.prev_scopes, sid, &entry);
    let prev_hit = prev_scope.filter(|ps| {
        let pp = ps.populated_local_rect;
        pp[2] > pp[0]
            && pp[3] > pp[1]
            && vis[0] >= pp[0]
            && vis[1] >= pp[1]
            && vis[2] <= pp[2]
            && vis[3] <= pp[3]
            && (pp[2] - pp[0]) <= (vw[2] - vw[0]) + x_overhang + 8.0
            && (pp[3] - pp[1]) <= (vw[3] - vw[1]) + py * 3.0 + 8.0
            && (entry.anc_scroll[0]
                || preserve_x
                || (pp[0].to_bits() == vis[0].to_bits() && pp[2].to_bits() == vis[2].to_bits()))
            && (entry.anc_scroll[1]
                || preserve_y
                || (pp[1].to_bits() == vis[1].to_bits() && pp[3].to_bits() == vis[3].to_bits()))
    });
    if let Some(ps) = prev_hit {
        return (ps.populated_local_rect, ps.cull_local_rect);
    }
    let mx = if entry.anc_scroll[0] { 2.0 } else { 0.0 };
    let my = if entry.anc_scroll[1] { 2.0 } else { 0.0 };
    let (pop_x0, pop_x1) = if is_rigid && !entry.anc_scroll[0] {
        rigid::rigid_pop_x(vis, entry.own_bounds_px, scale, max_rigid_w)
    } else if preserve_x
        && p_idx != 0
        && parent.is_rigid_translate()
        && entry.own_bounds_px[0].is_finite()
        && entry.own_bounds_px[2].is_finite()
        && entry.own_bounds_px[2] > entry.own_bounds_px[0]
    {
        let pp = parent.populated_local_rect;
        (
            entry.own_bounds_px[0].max(pp[0]).min(vis[0]),
            entry.own_bounds_px[2].min(pp[2]).max(vis[2]),
        )
    } else if preserve_x
        && tree.live_resize_x
        && prev_scope.is_none_or(|ps| {
            let pp = ps.populated_local_rect;
            pp[2] <= pp[0]
                || !pp[0].is_finite()
                || !pp[2].is_finite()
                || vis[0] < pp[0]
                || vis[2] > pp[2]
        })
    {
        let pad_x = 512.0 * scale;
        (
            (vis[0] - pad_x).max(tree.frame_vp[0] - off[0]),
            (vis[2] + pad_x).min(tree.frame_vp[2] - off[0]),
        )
    } else {
        (vis[0] - px, vis[2] + px)
    };
    let pop = [pop_x0, vis[1] - py, pop_x1, vis[3] + py];
    (pop, [pop[0] - mx, pop[1] - my, pop[2] + mx, pop[3] + my])
}

/// Sizes a single-axis scrollport nested inside a parent scrollport that scrolls the orthogonal
/// axis (such as a horizontal shelf inside a vertical page, or a vertical column inside a
/// horizontal pager).
///
/// Sizing the cross axis from only the currently visible sliver leaves a shelf empty while it sits
/// in the parent's overscan and forces repeated window rebuilds as it scrolls into view. Clamping
/// the cross axis to the parent's `populated_local_rect` keeps the child populated across the
/// parent's full overscan band.
fn nested_orthogonal_rects(
    tree: &SpatialTree,
    sid: usize,
    entry: &SpatialEntry,
    p_idx: usize,
    parent: &SpatialEntry,
    scale: f32,
) -> Option<([f32; 4], [f32; 4])> {
    if p_idx == 0 || !entry.is_scroll() || !parent.is_scroll() {
        return None;
    }
    let (main, cross) = match entry.scroll_axes {
        [true, false] if parent.scroll_axes[1] => (0, 1),
        [false, true] if parent.scroll_axes[0] => (1, 0),
        _ => return None,
    };
    let pp = parent.populated_local_rect;
    if !(pp[cross].is_finite() && pp[cross + 2].is_finite() && pp[cross + 2] > pp[cross]) {
        return None;
    }
    let off = tree.nodes[sid].offset;
    let p_off = tree.nodes[p_idx].offset;
    let p_vis = tree.scratch[p_idx].vis_win;
    let win_clip = translate_clip(entry.local_clip_px, p_off);

    // `local_clip_px` is in the parent's content-local space; clamping to `pp` also bounds open
    // edges when the child only clips its own scrolling axis.
    let c0_p = entry.local_clip_px[cross].max(pp[cross]);
    let c1_p = entry.local_clip_px[cross + 2].min(pp[cross + 2]);
    let m0 = win_clip[main].max(p_vis[main]) - off[main];
    let m1 = win_clip[main + 2].min(p_vis[main + 2]) - off[main];
    if !(c1_p > c0_p && m1 > m0 && (c1_p - c0_p).is_finite() && (m1 - m0).is_finite()) {
        return Some(([0.0; 4], [0.0; 4]));
    }

    // Rebase cross-axis edges into child-local space; 1 px on each side absorbs rounding and any
    // subpixel snap delta between parent and child.
    let dc = p_off[cross] - off[cross];
    let (c0, c1) = (c0_p + dc - 1.0, c1_p + dc + 1.0);
    let pad = overscan_pad(m1 - m0, true, scale);

    if let Some(ps) = find_prev_scope(&tree.prev_scopes, sid, entry) {
        let k = ps.populated_local_rect;
        if k[2] > k[0]
            && k[3] > k[1]
            && k[cross].to_bits() == c0.to_bits()
            && k[cross + 2].to_bits() == c1.to_bits()
            && m0 >= k[main]
            && m1 <= k[main + 2]
            && (k[main + 2] - k[main]) <= (m1 - m0) + pad * 3.0 + 8.0
        {
            return Some((ps.populated_local_rect, ps.cull_local_rect));
        }
    }

    let mut pop = [0.0; 4];
    pop[main] = m0 - pad;
    pop[main + 2] = m1 + pad;
    pop[cross] = c0;
    pop[cross + 2] = c1;
    let cull = [pop[0] - 2.0, pop[1] - 2.0, pop[2] + 2.0, pop[3] + 2.0];
    Some((pop, cull))
}
