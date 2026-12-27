//! Precondition validation for in-place direct live-color instance patching.

use super::*;

pub(super) fn validate_direct_patches(rt: &RuntimeCore, srgb: bool, patches: &mut Vec<PendingDirectPatch>) -> bool {
    let Some(k) = rt.paint.keep.get() else {
        return false;
    };
    if k.direct_fill_slots.is_empty() || !k.recording || k.cycles.has_open_cycle() {
        return false;
    }
    let latched = &rt.frame.last_latch_direct_fills;
    if !k
        .moved
        .iter()
        .all(|id| latched.binary_search_by_key(&id.0, |&(_, did)| did.0).is_ok())
    {
        return false;
    }
    let (scale_bits, inst_len, app_root) = (
        rt.env.scale.to_bits(),
        rt.instances.len(),
        rt.app_root(),
    );
    let host_dots = rt.paint.host_dot_cycles();
    let host_carets = rt.paint.host_carets();
    let text_ink_ok = text_mask_is_ink_independent(rt.text.font_smoothing());
    patches.reserve(latched.len());

    for &(i, node_id) in latched {
        if i == app_root || !rt.is_unlifted_shape_leaf(i) {
            return false;
        }
        let Some(n) = rt.tree.get_node(i).filter(|n| n.id == node_id) else {
            return false;
        };
        let mask = direct_color_bindings(n);
        let scan_flags = k.scan_flags.get(i).copied().unwrap_or(0);
        if mask == 0
            || !retained_keep::scan::static_ok_ignoring_live(n)
            || !retained_keep::scan::dynamic_ok(rt, i, scan_flags)
            || rt.subtree_exiting(i)
        {
            return false;
        }
        let Some(rec) = k.recs.get(i) else {
            return false;
        };
        let rec_inst = rec.inst(&k.rec_extras);
        let Some(&slot) = k.direct_fill_slots.get(&node_id) else {
            return false;
        };
        let Some(inh) = rt.paint.inh_scratch.get(i).copied() else {
            return false;
        };
        let in_cached_subtree = rt.tree.has_cache
            && rt
                .paint
                .cache_inside_scratch
                .get(i)
                .copied()
                .unwrap_or(true);
        // Validate the record's own invariants directly (allowing containers whose children follow
        // their own box/text slice, and nodes that also carry unrelated `Live` bindings).
        if rec.id != node_id
            || rec.capture_slot() != 0
            || rec.has_marker()
            || rec.epoch != n.epoch
            || rec.own != slot.own
            || rec.inh != slot.inh
            || slot.mask != mask
            || slot.keep_frame != k.frame
            || slot.epoch != n.epoch
            || slot.scale_bits != scale_bits
            || slot.srgb != srgb
            || rec_inst[1] as usize > inst_len
            || rec_inst[0] > rec_inst[1]
            || inh.in_cache()
            || inh.skip_paint()
            || inh.anchor_hidden()
            || rt.paint.inh_mod_of(&inh).turn != 0
            || rt.paint.inh_cold_of(&inh).blur != 0.0
            || in_cached_subtree
            || retained_keep::scan::own_key(rt, i) != slot.own
            || rt.scene_exact_rest(node_id).is_some()
            || !rt.scene_presented_at(i, node_id).is_some_and(|p| {
                p.phase == rune_motion::Phase::Present
                    && p.blur == 0.0
                    && p.mask.is_none()
                    && presented_non_fill_hash(&p) == slot.presented_hash
            })
        {
            return false;
        }
        let (rec_start, rec_end) = (rec_inst[0] as usize, rec_inst[1] as usize);
        let wrapped_in_layer = rec_start > 0
            && rt
                .instances
                .get(rec_start - 1)
                .is_some_and(|q| q.kind() == Some(Kind::Layer))
            && rt
                .instances
                .get(rec_end)
                .is_some_and(|q| q.kind() == Some(Kind::LayerEnd));
        if wrapped_in_layer {
            return false;
        }

        let want_fill = mask & MASK_FILL != 0;
        let want_border = mask & MASK_BORDER != 0;
        let want_text = mask & MASK_TEXT != 0;

        let (mut box_start, mut box_end) = (0usize, 0usize);
        let (mut new_fill, mut new_fill_bits) = ([0.0; 4], slot.painted_fill_bits);
        let (mut new_border, mut new_border_bits) = ([0.0; 4], slot.painted_border_bits);
        if want_fill || want_border {
            let Some(bs) = rec_start.checked_add(slot.box_rel as usize) else { return false };
            let Some(be) = bs.checked_add(slot.box_len as usize) else { return false };
            if slot.box_len == 0 || be > rec_end || (want_fill && slot.box_len != 1) {
                return false;
            }
            let slice = &rt.instances[bs..be];
            for q in slice {
                if q.kind() != Some(Kind::Rect)
                    || q.params[2] != 0.0
                    || q.params[3].to_bits() != slot.o.to_bits()
                    || (want_fill && q.fill.map(f32::to_bits) != slot.painted_fill_bits)
                    || (want_border && (q.params[0] <= 0.0 || q.border.map(f32::to_bits) != slot.painted_border_bits))
                    || (!want_border && !slot.has_border_width && q.params[0] != 0.0)
                {
                    return false;
                }
            }
            if box_non_color_hash(slice, mask) != slot.box_hash
                || shape_patch::slice_overlaps_host_dot_cycles(slice, host_dots)
                || shape_patch::slice_overlaps_host_carets(slice, host_carets)
            {
                return false;
            }
            if want_fill {
                if rt.scene.store().is_animating(node_id, P_FILL) {
                    return false;
                }
                let resolved_fill = rt.color(node_id, P_FILL, n.vis.fill);
                let new_opaque = resolved_fill.a * slot.o >= 1.0;
                if new_opaque != slot.was_opaque {
                    return false;
                }
                new_fill = blend::flat_base(resolved_fill, srgb, !slot.has_border_width && !new_opaque)
                    .map(|ch| ch * slot.o);
                if new_fill[3] <= 0.0005 || !new_fill.iter().all(|ch| ch.is_finite()) {
                    return false;
                }
                new_fill_bits = new_fill.map(f32::to_bits);
            }
            if want_border {
                if rt.scene.store().is_animating(node_id, P_BORDER) {
                    return false;
                }
                let resolved_border = rt.color(node_id, P_BORDER, n.vis.border());
                new_border = premul(resolved_border, slot.o, srgb);
                if new_border[3] <= 0.0005 || !new_border.iter().all(|ch| ch.is_finite()) {
                    return false;
                }
                new_border_bits = new_border.map(f32::to_bits);
            }
            (box_start, box_end) = (bs, be);
        }

        let (mut text_start, mut text_end) = (0usize, 0usize);
        let (mut new_text, mut new_text_bits) = ([0.0; 4], slot.painted_text_bits);
        let (mut new_text_exp, mut new_text_exp_bits) = (1.0f32, slot.painted_text_exp_bits);
        if want_text {
            if !text_ink_ok
                || rt.scene.store().is_animating(node_id, P_TEXT)
                || rt.motion.reveal_fade(node_id).is_some()
            {
                return false;
            }
            let Some(spec) = plain_text_spec_ok(n) else {
                return false;
            };
            let Some(ts) = rec_start.checked_add(slot.text_rel as usize) else { return false };
            let Some(te) = ts.checked_add(slot.text_len as usize) else { return false };
            if slot.text_len == 0 || te > rec_end || (box_end > box_start && ts < box_end) {
                return false;
            }
            let slice = &rt.instances[ts..te];
            for g in slice {
                if g.kind() != Some(Kind::Glyph)
                    || g.radii[3] != 0.0
                    || g.fill.map(f32::to_bits) != slot.painted_text_bits
                    || g.params[3].to_bits() != slot.painted_text_exp_bits
                {
                    return false;
                }
            }
            if text_non_color_hash(slice) != slot.text_hash
                || shape_patch::slice_overlaps_host_dot_cycles(slice, host_dots)
                || shape_patch::slice_overlaps_host_carets(slice, host_carets)
            {
                return false;
            }
            let resolved_text = rt.color(node_id, P_TEXT, spec.color);
            new_text = premul(resolved_text, slot.o, srgb);
            if new_text[3] <= 0.0005 || !new_text.iter().all(|ch| ch.is_finite()) {
                return false;
            }
            new_text_bits = new_text.map(f32::to_bits);
            new_text_exp = rt.text.coverage_exponent(new_text);
            new_text_exp_bits = new_text_exp.to_bits();
            (text_start, text_end) = (ts, te);
        }

        patches.push(PendingDirectPatch {
            node_id,
            mask,
            box_start,
            box_end,
            new_fill,
            new_fill_bits,
            new_border,
            new_border_bits,
            text_start,
            text_end,
            new_text,
            new_text_bits,
            new_text_exp,
            new_text_exp_bits,
        });
    }
    true
}
