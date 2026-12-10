//! Compare a freshly painted subtree with the scroll-shifted copy of its previous frame.

use super::*;
use super::super::reclip::{near_coord, near_rect};
use crate::runtime::paint::retained::keep::prev_paint_slices;

/// Debug builds: verifies that freshly painting subtree `r` matched what `copy_shifted` would
/// have produced from `o`.
pub(in crate::runtime::paint::keep) fn check_shifted(rt: &mut RuntimeCore, r: usize, o: usize, plan: ShiftPlan) {
    let s = rt.env.scale;
    let pow2 = is_pow2_scale(s);
    let k = &rt.paint.keep;
    let (now, was) = (k.recs[r], k.prev[o]);
    let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
    let mut differ = Vec::new();

    if plan.mode == ShiftMode::Offscreen {
        for (rg, name) in [
            (now.inst, "instances"),
            (now.hits(&k.rec_extras), "hits"),
            (now.wheel(&k.rec_extras), "wheel hits"),
            (now.overlay(&k.rec_extras), "overlay hits"),
            (now.help(&k.rec_extras), "help hits"),
            (now.drop_hits(&k.rec_extras), "drop hits"),
        ] {
            if rg[0] != rg[1] { differ.push(name); }
        }
    } else {
        // Each instance against its shifted twin, one at a time: a list of them would be a heap
        // allocation in every scroll frame of a debug build (`tests/alloc.rs`).
        let prev_inst = prev_paint_slices(&rt.paint, was).instances;
        let was_slice = rt.resampled_was_instances_for_shift(o, k.end[r] as usize - r, was.inst[0], prev_inst);
        if !layers::instances_match_shifted(&rt.instances[range(now.inst)], was_slice.as_deref().unwrap_or(prev_inst), &plan) { differ.push("instances"); }
        rt.check_kept_hits(now, was, &mut differ, |r1, r2| near_rect(r1, shift_hit(r2, &plan), r2, pow2));
    }
    let len = k.end[r] as usize - r;
    let drawn_differ = (0..len).any(|d| {
        let idx = r + d;
        let old_idx = o + d;
        let a = rt.paint.drawn[idx];
        let mut h = k.inh[old_idx];
        let snap_off = h.snap_off();
        let on_grid = pow2 || (grid(h.dx, s) == h.dx && grid(h.dy, s) == h.dy);
        let unsnapped = if snap_off {
            h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
            h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
            rt.scene.exact_rect(rt.tree.nodes[idx].id).map(|rect| (rect, rt.paint.row_h_at(idx)))
        } else {
            None
        };
        let old = k.drawn[old_idx];
        let b = shift_drawn(old, &h, &plan, s, pow2, unsnapped);
        let rx = (a[0] + a[2]).abs().max((b[0] + b[2]).abs()).max(old[0].abs() + old[2].abs());
        let ry = (a[1] + a[3]).abs().max((b[1] + b[3]).abs()).max(old[1].abs() + old[3].abs());
        if snap_off {
            if on_grid { a != b } else { !near_rect(a, b, [old[0], old[1], rx, ry], false) }
        } else if pow2 {
            a != b
        } else {
            a[0] != b[0] || a[1] != b[1] || !near_coord(a[2], b[2], rx) || !near_coord(a[3], b[3], ry)
        }
    });
    if drawn_differ || !rt.paint.kept_drawn_scale_eq(r, o, len) || !rt.paint.kept_seen_eq(r, o, len) {
        differ.push("drawn rects");
    }
    if rt.tree.has_sticky {
        let sticky_differ = (0..len).any(|d| {
            let a = rt.scroll.sticky_frame[r + d];
            let sf = k.sticky_frame[o + d];
            let b = [sf[0], sf[1], sf[2] + plan.ddy, sf[3] + plan.ddy, sf[4], sf[5], sf[6] + plan.ddx, sf[7] + plan.ddx];
            if pow2 { a != b } else { (0..8).any(|e| a[e] != b[e] && !near_coord(a[e], b[e], sf[e])) }
        });
        if sticky_differ { differ.push("sticky frames"); }
    }
    if plan.mode == ShiftMode::Visible && (plan.clip_changed || (plan.flags & (INNER_CLIP | HAS_LAYER)) != 0) && layers::visible_inh_clips_differ(&rt.paint.inh_scratch[r..r + len], &k.inh[o..o + len], &k.prev[o..o + len], &k.prev_shift[o..o + len], o, &plan) { differ.push("inh clips"); }
    if plan.mode == ShiftMode::Visible && (plan.flags & INNER_ROUND) != 0 && layers::visible_rounded_differ(&rt.paint.inh_scratch[r..r + len], &rt.paint.inh_cold, &k.inh[o..o + len], &k.inh_cold, plan.shift_x, plan.shift_y) { differ.push("rounded clips"); }
    if layers::shifted_inh_cold_differ(&rt.tree.nodes, r, (&rt.paint.inh_scratch[r..r + len], &rt.paint.inh_cold), (&k.inh[o..o + len], &k.inh_cold), &plan, pow2) { differ.push("inh cold"); }
    if plan.mode == ShiftMode::Visible && layers::overlay_hits_differ(&rt.hit.overlay_hits[range(now.overlay(&k.rec_extras))], prev_paint_slices(&rt.paint, was).overlay, &plan, pow2) { differ.push("overlay hits"); }
    rt.check_kept_common_tails(r, now, was, &mut differ, true, plan.mode == ShiftMode::Visible);
}
