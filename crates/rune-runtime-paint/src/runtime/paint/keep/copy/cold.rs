//! Outlined `#[cold] #[inline(never)]` helpers for `keep::copy`:
//! debug mismatch diagnostics, miss-reason telemetry/classification, unshifted outline/cull/slot
//! checks, shifted replay planning, retained sibling extension/copying, marks/pages/images,
//! true-outline pinning, fallback record rebasing, `drawn_scale` copy, and zero-delta checks.

#![forbid(unsafe_code)]

use crate::frame::stage::PaintKeepMissReason;
use crate::runtime::{RuntimeCore, paint::{PaintSlotExt, inh::{self, Inh, InhCold}, pixel_snap}, types::TreeState};
use crate::text::TextSystem;
use super::spatial_empty;
use super::super::{KeepBases, NONE, PaintKeep, PaintRec, SCAN_KEEP, SCAN_LIFTED_EXCL, SCAN_MOVED, SCAN_RANGED, pages, reclip, scan, shift};

pub(super) struct BeginOffArgs {
    pub(super) n: usize, pub(super) has_flights: bool,
    pub(super) prev_key: Option<u64>, pub(super) key: Option<u64>,
    pub(super) retry_stamp_ok: bool, pub(super) was_off_once: bool, pub(super) recording: bool,
}

#[cfg(debug_assertions)] #[cold] #[inline(never)]
pub(super) fn record_mismatch(k: &mut PaintKeep, shifted: bool, path: &str, differ: &[&str]) {
    if shifted { k.verify_mismatches += 1; } else { k.check_mismatches += 1; }
    let kind = if shifted { " (scroll)" } else { "" };
    let joined = differ.join(", ");
    eprintln!("rune: paint keep{kind}: {path} would have copied what differs: {joined} (set RUNE_PAINT_KEEP_STRICT=1 to panic)");
    #[cfg(any(test, feature = "test-helpers"))] let allowed = k.allow_check_mismatch;
    #[cfg(not(any(test, feature = "test-helpers")))] let allowed = false;
    if !allowed {
        static STRICT_ENV: std::sync::OnceLock<Option<Box<str>>> = std::sync::OnceLock::new();
        let env = STRICT_ENV
            .get_or_init(|| rune_core::env::var("RUNE_PAINT_KEEP_STRICT").map(String::into_boxed_str))
            .as_deref();
        if super::should_panic_on_mismatch(k.strict_check, cfg!(any(test, feature = "test-helpers")), env) {
            panic!("rune: paint keep{kind}: {path} would have copied what differs: {joined} (set RUNE_PAINT_KEEP_STRICT=1 to panic)");
        }
    }
}

#[cold] #[inline(never)] pub(super) fn commit_miss_reasons(k: &mut PaintKeep) {
    for (dst, src) in k.stats.miss_reasons.iter_mut().zip(k.pass_miss_reasons.iter_mut()) { *dst = dst.saturating_add(*src); *src = 0; }
}

#[cold] #[inline(never)] pub(super) fn record_begin_off(k: &mut PaintKeep, a: BeginOffArgs) {
    let reason = if k.prev.is_empty() { PaintKeepMissReason::FirstPaint }
        else if a.has_flights { PaintKeepMissReason::MotionActive }
        else if !a.retry_stamp_ok { PaintKeepMissReason::CacheEvicted }
        else if a.was_off_once { PaintKeepMissReason::KeepDisabled }
        else if a.prev_key.is_none() { PaintKeepMissReason::NoPrevKey }
        else if a.key != a.prev_key { PaintKeepMissReason::StyleChanged }
        else { PaintKeepMissReason::Other };
    k.global_miss_reason = Some(reason);
    if !a.recording {
        let idx = reason as usize;
        k.pass_miss_reasons[idx] = k.pass_miss_reasons[idx].saturating_add(a.n as u64);
    }
}

#[cold] #[inline(never)] pub(super) fn classify_unclean_node(rt: &RuntimeCore, i: usize) -> PaintKeepMissReason {
    let k = rt.paint.keep.or_init();
    let flags = k.scan_flags.get(i).copied().unwrap_or(0);
    let node = rt.tree.node(i);
    let o = if k.last_same_topo { i as u32 } else { k.old.get(i).copied().unwrap_or(NONE) };
    if o == NONE { return PaintKeepMissReason::FirstPaint; }
    if (flags & SCAN_MOVED) != 0 { return PaintKeepMissReason::MotionActive; }
    if (flags & SCAN_LIFTED_EXCL) != 0 { return PaintKeepMissReason::LiftedAncestor; }
    if (flags & SCAN_RANGED) != 0 { return PaintKeepMissReason::TextOrSelection; }
    if (flags & SCAN_KEEP) == 0 { return scan::classify_unfit_node(node); }
    let Some(r) = k.prev.get(o as usize) else { return PaintKeepMissReason::FirstPaint; };
    let parent = node.parent();
    let parent_slot = parent.map_or(NONE, |p| p as u32);
    let len_i = k.subtree_len.get(i).copied().unwrap_or(0);
    let topo_ok = if k.last_same_topo {
        r.parent_slot == parent_slot && r.subtree_len == len_i
    } else {
        r.subtree_len == len_i
            && parent.map_or(r.parent_slot == NONE, |p| {
                let po = k.old.get(p).copied().unwrap_or(NONE);
                po != NONE && r.parent_slot == po
            })
    };
    if !topo_ok || r.epoch != node.epoch { return PaintKeepMissReason::TreeChanged; }
    if pages::rec_touches_mask(r, &k.prev_rec_extras, &k.prev_pages, k.last_evicted_pages) { return PaintKeepMissReason::CacheEvicted; }
    if k.own_at.get(i).is_some_and(|&own| r.own != own) {
        let layout_moved = k.drawn.get(o as usize).zip(rt.scene_presented_at(i, node.id)).is_some_and(|(&prev_r, p)| {
            (prev_r[2] - p.rect.w).abs() > 1e-3 || (prev_r[3] - p.rect.h).abs() > 1e-3
                || (prev_r[0] - p.rect.x).abs() > 1e-3 || (prev_r[1] - p.rect.y).abs() > 1e-3
        });
        return if layout_moved { PaintKeepMissReason::LayoutChanged }
            else if node.text().is_some() || node.input.is_some() { PaintKeepMissReason::TextOrSelection }
            else if node.vis.pixels.is_some() || node.vis.has_surface() { PaintKeepMissReason::ImageOrMedia }
            else { PaintKeepMissReason::StyleChanged };
    }
    if !r.keep() { PaintKeepMissReason::KeepDisabled } else { PaintKeepMissReason::ParentDirty }
}

#[cold] #[inline(never)]
pub(super) fn classify_shift_plan_miss(rt: &RuntimeCore, o: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), inh_base: u64) -> PaintKeepMissReason {
    let k = rt.paint.keep.or_init();
    let prev_sr = &k.prev_shift[o];
    if prev_sr.inh_base != inh_base { return PaintKeepMissReason::OpacityOrTransform; }
    if k.prev_inh_clips_of(&k.inh[o]) != pinh_clips { return PaintKeepMissReason::ClipChanged; }
    let s = rt.env.scale;
    let prev_origin = k.prev_origin_of(*prev_sr);
    let ddx_px = (pinh.dx - prev_origin[0]) * s;
    let ddy_px = (pinh.dy - prev_origin[1]) * s;
    if (ddx_px - ddx_px.round()).abs() > 1e-3 || (ddy_px - ddy_px.round()).abs() > 1e-3 { return PaintKeepMissReason::SubpixelShift; }
    PaintKeepMissReason::ScrollShiftBlocked
}

#[cold] #[inline(never)] pub(super) fn record_unfit_miss(rt: &mut RuntimeCore, i: usize) {
    let k = rt.paint.keep.or_init();
    let reason = if k.in_lifted || (k.on && k.scan_flag(i, SCAN_KEEP)) { PaintKeepMissReason::EffectOrLayer }
        else if k.has_lifted && k.scan_flag(i, SCAN_LIFTED_EXCL) { PaintKeepMissReason::LiftedAncestor }
        else { scan::classify_unfit_node(rt.tree.node(i)) };
    rt.paint.keep.or_insert().bump_pass_miss_reason(reason);
}

#[cold] #[inline(never)] pub(super) fn record_unclean_miss(rt: &mut RuntimeCore, i: usize) {
    let k = rt.paint.keep.or_init();
    let reason = if !k.on { k.global_miss_reason.unwrap_or(PaintKeepMissReason::Other) } else { classify_unclean_node(rt, i) };
    rt.paint.keep.or_insert().bump_pass_miss_reason(reason);
}

#[cold] #[inline(never)] pub(super) fn invalidate_atlas_stamp(k: &mut PaintKeep, track_reasons: bool) {
    k.on = false;
    if track_reasons { k.global_miss_reason = Some(PaintKeepMissReason::CacheEvicted); }
}

/// Validates unshifted reuse when `SpatialTree::can_reuse_keep_node` returned `false`: either the
/// same `Scroll` scope shifted its bounded `cull_local_rect` (`Ok(None)`), or an earlier scope
/// opening/closing renumbered the same `Scroll` scope from `from` (`Ok(Some(from))`).
#[cold] #[inline(never)]
pub(super) fn check_spatial_reuse(rt: &RuntimeCore, (i, o, end): (usize, usize, usize), r: PaintRec, inh: u64, rounded_none: bool) -> Result<Option<u16>, PaintKeepMissReason> {
    if !rt.paint.spatial.has_open() { return Err(PaintKeepMissReason::KeepDisabled); }
    let k = rt.paint.keep.or_init();
    let len = end.saturating_sub(i);
    let base_ok = || {
        r.inh == inh && r.capture_slot() == 0 && rounded_none && rt.paint.spatial.active_rigid_sid().is_none()
            && k.subtrees_dense_preorder(i, o, len)
            && !k.has_prev_dot_cycle_in_subtree(o)
    };
    if let Some((pc, cc)) = rt.paint.spatial.keep_cull_shifted_rects(i, o) {
        return if base_ok() && spatial_empty::reusable_across_cull_shift(&rt.tree, i, end, r, k.prev_shift[o], pc, cc) {
            Ok(None)
        } else {
            Err(PaintKeepMissReason::ClipChanged)
        };
    }
    if let Some((from, pc, cc)) = rt.paint.spatial.renumbered_scope(i, o) {
        let same_cull = pc.map(f32::to_bits) == cc.map(f32::to_bits);
        let ok = base_ok()
            && rt.paint.spatial.prev_subtree_in_scope(o, len, from)
            && (same_cull || spatial_empty::reusable_across_cull_shift(&rt.tree, i, end, r, k.prev_shift[o], pc, cc));
        return if ok {
            Ok(Some(from))
        } else if !same_cull {
            Err(PaintKeepMissReason::ClipChanged)
        } else {
            Err(PaintKeepMissReason::KeepDisabled)
        };
    }
    Err(PaintKeepMissReason::KeepDisabled)
}

/// Rewrites `spatial_id` from `from` to the active scope for a kept subtree `i..end` and its
/// newly copied instances starting at `first_instance`.
#[cold] #[inline(never)]
pub(super) fn renumber_kept(rt: &mut RuntimeCore, i: usize, end: usize, first_instance: usize, from: u16) {
    let to = rt.paint.spatial.cur_sid();
    rt.paint.spatial.renumber_kept_sids(i, end - i, from);
    if first_instance < rt.instances.len() {
        for inst in &mut rt.instances[first_instance..] {
            if inst.spatial_id() == from { *inst = inst.with_spatial_id(to); }
        }
        rt.paint.keep.or_insert().invalidate_clean_inst_spans_from(first_instance);
    }
}

#[cold] #[inline(never)] pub(super) fn outline_glyph_unshifted_ok(rt: &RuntimeCore, pinh: &Inh, pcold: &InhCold) -> bool {
    let s = rt.env.scale;
    let rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
    let ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let [ex, ey] = pixel_snap::rigid_shift_px([rx, ry], pcold.rigid_corr, pcold.rigid_gliding);
    let subpx = (pcold.rigid_gliding[0] && (ex - ex.round()).abs() >= 1.0 / 256.0)
        || (pcold.rigid_gliding[1] && (ey - ey.round()).abs() >= 1.0 / 256.0);
    rt.text.draws_outline_glides() && subpx && shift::rigid_corr_shift_safe(pcold, pcold, pcold)
}

#[cold] #[inline(never)]
pub(super) fn plan_shifted_replay(rt: &RuntimeCore, (i, o): (usize, usize), pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold: &InhCold, (inh, inh_base): (u64, u64)) -> Result<shift::ShiftPlan, Option<PaintKeepMissReason>> {
    let k = rt.paint.keep.or_init();
    if k.swapped_from_bank || rt.paint.spatial.active_rigid_sid().is_some() {
        let reason = k.track_reasons.then(|| {
            if k.swapped_from_bank { PaintKeepMissReason::ParentDirty }
            else { classify_shift_plan_miss(rt, o, pinh, pinh_clips, inh_base) }
        });
        return Err(reason);
    }
    shift::plan(rt, i, o, pinh, pinh_clips, pcold, inh, inh_base)
        .ok_or_else(|| k.track_reasons.then(|| classify_shift_plan_miss(rt, o, pinh, pinh_clips, inh_base)))
}

#[cold] #[inline(never)]
pub(super) fn check_slot_and_images(rt: &mut RuntimeCore, _span: (usize, usize, usize), r: PaintRec, r_imgs: [u32; 2], plan: Option<shift::ShiftPlan>) -> bool {
    if r.capture_slot() != 0 {
        if rt.paint.keep.or_init().track_reasons { rt.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::EffectOrLayer); }
        return false;
    }
    if r_imgs[1] > r_imgs[0] && plan.is_none_or(|p| p.mode == shift::ShiftMode::Visible) {
        let k = rt.paint.keep.or_init();
        let imgs = &k.prev_images[r_imgs[0] as usize..r_imgs[1] as usize];
        #[cfg(debug_assertions)] let ok = if !k.force_copy { imgs.iter().all(|h| rt.images.can_hold(h)) } else { rt.images.hold_all(imgs) };
        #[cfg(not(debug_assertions))] let ok = rt.images.hold_all(imgs);
        if !ok {
            if k.track_reasons { rt.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia); }
            return false;
        }
    }
    true
}

#[cfg(debug_assertions)] #[cold] #[inline(never)]
pub(super) fn arm_debug_verify(k: &mut PaintKeep, i: usize, o: usize, end: usize, plan: Option<shift::ShiftPlan>) {
    // Checked as one: what it holds paints as it does, inside it.
    if !(k.verify_span.0..k.verify_span.1).contains(&i) {
        (k.verify[i], k.verify_shift[i], k.verify_span) = (o as u32, plan, (i, end));
        k.kept += end - i;
        if plan.is_none() {
            k.unshifted_kept += end - i;
            k.pass_unshifted_hits = k.pass_unshifted_hits.saturating_add((end - i) as u64);
        }
    }
}

#[cold] #[inline(never)] pub(super) fn copy_kept_marks(k: &PaintKeep, marks: &mut Vec<u32>, base0: usize, ilo: usize, ihi: usize, has_markers: bool) -> bool {
    marks.resize(base0, 0);
    let mhi = ihi.min(k.marks.len());
    if ilo < mhi {
        let copied = &k.marks[ilo..mhi];
        let found = k.has_marks && !has_markers && copied.iter().any(|&m| m != 0);
        marks.extend_from_slice(copied);
        return found;
    }
    false
}

#[cold] #[inline(never)] pub(super) fn copy_kept_pages_and_images(k: &mut PaintKeep, text: &mut TextSystem, pages_r: [u32; 2], imgs_r: [u32; 2]) {
    let [plo, phi] = pages_r;
    if phi > plo {
        let range = plo as usize..phi as usize;
        k.pages.extend_from_slice(&k.prev_pages[range.clone()]);
        for &(page, texels) in &k.prev_pages[range] { text.touch_quad(page, texels); }
    }
    if imgs_r[1] > imgs_r[0] { k.images.extend_from_slice(&k.prev_images[imgs_r[0] as usize..imgs_r[1] as usize]); }
}

#[cold] #[inline(never)] pub(super) fn keep_true_outlines(tree: &TreeState, text: &mut TextSystem, k: &mut PaintKeep, i: usize, end: usize) {
    for j in i..end { let node = tree.node(j); if node.text().is_some() { text.keep_outline_moving(node.id.0); } }
    k.has_outlines = true;
}

#[cold] #[inline(never)]
pub(super) fn rebase_recs_fallback(k: &mut PaintKeep, (i, o, len): (usize, usize, usize), inst_lo: u32, root_starts: [u32; 7], bases: KeepBases, root_parent: Option<u32>) {
    let (prev_recs, dst_recs, prev_extras, cur_extras) = (&k.prev[o..o + len], &mut k.recs[i..i + len], &k.prev_rec_extras, &mut k.rec_extras);
    let deltas = reclip::RebaseDeltas::new(inst_lo, root_starts, bases, o, i);
    let node_delta = deltas.node_delta();
    for (d, (dst, &p)) in dst_recs.iter_mut().zip(prev_recs).enumerate() {
        let parent_slot = if d == 0 { root_parent.unwrap_or(p.parent_slot) } else { p.parent_slot.wrapping_add(node_delta) };
        *dst = p.rebase_with_deltas(&deltas, prev_extras, cur_extras, parent_slot, p.inh, true);
    }
}

#[cold] #[inline(never)]
pub(super) fn copy_kept_drawn_scale(drawn_scale: &mut Vec<f32>, drawn_len: usize, prev_scale: &[f32], (i, o, len): (usize, usize, usize)) {
    if prev_scale.is_empty() {
        drawn_scale[i..i + len].fill(1.0);
    } else {
        let src = &prev_scale[o..o + len];
        if !drawn_scale.is_empty() || src.iter().any(|&v| v.to_bits() != 1.0_f32.to_bits()) {
            if drawn_scale.is_empty() { drawn_scale.resize(drawn_len, 1.0); }
            drawn_scale[i..i + len].copy_from_slice(src);
        }
    }
}

#[cfg(debug_assertions)] #[cold] #[inline(never)]
pub(super) fn debug_check_zero_delta(prev_recs: &[PaintRec], all_kept_copy: bool, extras: Option<(u8, usize, usize)>) {
    match extras {
        None => {
            for p in prev_recs {
                debug_assert_eq!(p.range_mask, 0, "zero-mask subtree has non-empty descendant range_mask");
                debug_assert_eq!(p.capture_slot(), 0, "base-stream kept subtree has retained descendant");
                debug_assert!(!all_kept_copy || p.kept_copy(), "kept_copy root has non-kept_copy descendant");
            }
        }
        Some((any_range_mask, src_lo, src_hi)) => {
            let mut cursor = src_lo;
            for p in prev_recs {
                debug_assert!(p.kept_copy(), "kept_copy root has non-kept_copy descendant");
                debug_assert_eq!(p.capture_slot(), 0, "base-stream kept subtree has retained descendant");
                debug_assert_eq!(p.range_mask & !any_range_mask, 0, "descendant range_mask outside root mask");
                if p.range_mask != 0 {
                    debug_assert_eq!(p.extra_base() as usize, cursor, "kept_copy extras must be contiguous");
                    cursor += p.range_mask.count_ones() as usize;
                }
            }
            debug_assert_eq!(cursor, src_hi, "kept_copy extras span end mismatch");
        }
    }
}
