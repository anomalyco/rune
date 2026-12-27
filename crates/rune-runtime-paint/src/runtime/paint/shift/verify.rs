//! Compare a freshly painted subtree with the scroll-shifted copy of its previous frame.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use super::super::reclip::{near_coord, near_rect};
use crate::runtime::paint::keep::slices::prev_paint_slices;

/// Debug builds: verifies that freshly painting subtree `r` matched what `copy_shifted` would
/// have produced from `o`.
#[doc(hidden)] pub fn check_shifted(rt: &mut RuntimeCore, r: usize, o: usize, plan: ShiftPlan) {
    let s = rt.env.scale;
    let pow2 = is_pow2_scale(s);
    let exact_y = pow2 && !plan.recompute_drawn_y;
    let k = rt.paint.keep.or_init();
    let (now, was) = (k.recs[r], k.prev[o]);
    let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
    let mut differ = Vec::new();

    if plan.mode == ShiftMode::Offscreen {
        for (rg, name) in [
            (now.inst(&k.rec_extras), "instances"),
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
        let was_slice = rt.resampled_was_instances_for_shift(o, k.subtree_len[r] as usize, was.inst_start, prev_inst);
        if !layers::instances_match_shifted(&rt.instances[range(now.inst(&k.rec_extras))], was_slice.as_deref().unwrap_or(prev_inst), &plan) { differ.push("instances"); }
        rt.check_kept_hits(now, was, &mut differ, |r1, r2| near_rect(r1, shift_hit(r2, &plan), r2, exact_y));
    }
    let len = k.subtree_len[r] as usize;
    let mut scroll_err_differ = false;
    let drawn_differ = (0..len).any(|d| {
        let idx = r + d;
        let old_idx = o + d;
        let a = rt.paint.drawn[idx];
        let orig_h = k.inh[old_idx];
        let mut h = orig_h;
        let snap_off = h.snap_off();
        let on_grid = pow2 || (grid(h.dx, s) == h.dx && grid(h.dy, s) == h.dy);
        if snap_off || plan.has_scroll_err {
            h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
            if plan.has_scroll_err {
                let oc = h.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
                let (mut dy_err, mut rigid_err) = (oc.scroll_dy_err, oc.scroll_rigid_err);
                shift_scroll_y(&mut h, &mut dy_err, &mut rigid_err, &plan, s, pow2);
                let cur = rt.paint.inh_scratch[idx];
                let cc = rt.paint.inh_cold_of(&cur);
                let matched_dy = f32_same(cur.dy, h.dy) && (cc.scroll_dy_err - dy_err).abs() <= 1e-11;
                let matched_rigid = f32_same(cur.rigid[1], h.rigid[1]) && (cc.scroll_rigid_err - rigid_err).abs() <= 1e-11;
                let dy_ok = matched_dy
                    || (!f32_same(orig_h.dy, plan.old_dy)
                        && ((f64::from(cur.dy) + cc.scroll_dy_err) - (f64::from(h.dy) + dy_err)).abs() <= 1e-10);
                let rigid_ok = matched_rigid
                    || (!f32_same(orig_h.rigid[1], plan.old_rigid_y)
                        && ((f64::from(cur.rigid[1]) + cc.scroll_rigid_err) - (f64::from(h.rigid[1]) + rigid_err)).abs() <= 1e-10);
                if !dy_ok || !rigid_ok {
                    scroll_err_differ = true;
                }
            } else {
                h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
            }
        }
        let old = k.drawn[old_idx];
        let row_h = if snap_off || plan.recompute_drawn_y { rt.paint.row_h_at(idx) } else { -1.0 };
        let b = shift_drawn(old, &h, &plan, s, pow2, (rt.scene_ctx(), rt.tree.node(idx), rt.node_h(rt.tree.node(idx)), row_h));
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
    if scroll_err_differ {
        differ.push("scroll err");
    }
    if rt.tree.has_sticky {
        let sticky_differ = (0..len).any(|d| {
            let a = rt.scroll.sticky_frame[r + d];
            let sf = k.sticky_frame[o + d];
            let b = [sf[0], sf[1], sf[2] + plan.ddy, sf[3] + plan.ddy, sf[4], sf[5], sf[6] + plan.ddx, sf[7] + plan.ddx];
            if exact_y { a != b } else { (0..8).any(|e| a[e] != b[e] && !near_coord(a[e], b[e], sf[e])) }
        });
        if sticky_differ { differ.push("sticky frames"); }
    }
    if plan.mode == ShiftMode::Visible && (plan.clip_changed || (plan.flags & (INNER_CLIP | HAS_LAYER)) != 0) && layers::visible_inh_clips_differ((&rt.paint.inh_scratch[r..r + len], &rt.paint.inh_clips, &rt.paint.inh_cold), (&k.inh[o..o + len], &k.inh_clips, &k.inh_cold), &k.prev[o..o + len], &k.prev_shift[o..o + len], o, &plan) { differ.push("inh clips"); }
    if plan.mode == ShiftMode::Visible && (plan.moving.rounded_changed || (plan.flags & (INNER_ROUND | INNER_CLIP)) != 0) && layers::visible_rounded_differ(&rt.tree, r, &rt.paint.inh_scratch[r..r + len], &rt.paint.inh_cold, &k.inh[o..o + len], &k.inh_cold, &k.prev[o..o + len], o, &plan) { differ.push("rounded clips"); }
    if plan.moving.anchors_changed {
        let cur_pc = rt.tree.node(r).parent().map_or(&InhCold::DEFAULT, |pr| rt.paint.inh_cold_of(&rt.paint.inh_scratch[pr]));
        if (0..len).any(|d| !moving_inh::scale_anchors_bits_eq(rt.paint.inh_cold_of(&rt.paint.inh_scratch[r + d]), cur_pc)) {
            differ.push("scale anchors");
        }
    }
    if layers::shifted_inh_cold_differ(&rt.tree, r, (&rt.paint.inh_scratch[r..r + len], &rt.paint.inh_cold), (&k.inh[o..o + len], &k.inh_cold), &k.prev[o..o + len], o, s, &plan, exact_y) { differ.push("inh cold"); }
    if plan.mode == ShiftMode::Visible && layers::overlay_hits_differ(&rt.hit.overlay_hits[range(now.overlay(&k.rec_extras))], prev_paint_slices(&rt.paint, was).overlay, &plan, exact_y) { differ.push("overlay hits"); }
    if plan.eff_opacity_base_xor != 0 {
        let pr = rt.tree.node(r).parent().expect("eff_opacity shift requires parent");
        let cur_p = rt.paint.inh_scratch[pr];
        let cur_pm = rt.paint.inh_mod_of(&cur_p);
        if (0..len).any(|d| {
            let cur = rt.paint.inh_scratch[r + d];
            cur.opacity.to_bits() != cur_p.opacity.to_bits()
                || !rt.paint.inh_mod_of(&cur).eq_bits(cur_pm)
        }) {
            differ.push("opacity");
        }
    }
    rt.check_kept_common_tails(r, now, was, &mut differ, true, plan.mode == ShiftMode::Visible);
}
