//! In-place instance color patching for direct, unsmoothed `El::live_fill`, `El::live_border`,
//! and `El::live_text_color` updates.
//!
//! When a quiet ordinary frame wakes solely because one or more direct `Live<Color>` bindings
//! changed (`enter.is_none() && leave.is_none()`, `Set`/`Snap`, non-animating `P_FILL` /
//! `P_BORDER` / `P_TEXT`), and every updated node is an intact, unlifted node outside layers,
//! caches, shadows, blur, and color filters—and the frame has no custom shader, layer-effect, or
//! backdrop draws (`PaintState::has_custom_layer_draws() == false`)—patching the node's own box
//! (`fill` / `border`, including containers with children and banded border-only rings) and/or
//! plain atlas glyph range (`fill` and `params[3]` coverage exponent) in `RuntimeCore::instances`
//! avoids `RuntimeCore::build` and scales to theme-wide shared-palette swaps using a reusable
//! scratch `Vec` on `PaintKeep`.
//!
//! Eligibility validates the node's own paint record directly (`static_ok_ignoring_live`,
//! `dynamic_ok`, unchanged `own`/`inh`/`keep_frame`/`epoch`, unchanged non-color `Presented` and
//! `Instance` hashes) while requiring unchanged siblings (`scene.changed_ids()` and
//! `PaintKeep::moved` contain no other nodes, and `IdlePaintStamp` matches). Any stale slot,
//! opacity-class transition (opaque <-> translucent), cull-threshold crossing, luminance-baked
//! glyph mask mode (`FontSmoothing::On` / `Windfoil`, or `DirectWrite` / `ClearType`), coalesced
//! non-color live/image/shape/layout change, or failed precondition fails closed to an ordinary
//! `build()`.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use std::hash::Hasher;

use crate::render::Kind;
use crate::runtime::paint::keep as retained_keep;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

use super::*;

const MASK_FILL: u8 = 1 << 0;
const MASK_BORDER: u8 = 1 << 1;
const MASK_TEXT: u8 = 1 << 2;

/// In-flight direct live-color ranges emitted by `paint_node_box`, finalized by `finish_node_paint`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct PendingDirectFill {
    #[doc(hidden)]
    pub node_idx: usize,
    #[doc(hidden)]
    pub node_id: NodeId,
    #[doc(hidden)]
    pub o: f32,
    #[doc(hidden)]
    pub box_abs: u32,
    #[doc(hidden)]
    pub box_len: u32,
    #[doc(hidden)]
    pub box_fill_ok: bool,
    #[doc(hidden)]
    pub box_border_ok: bool,
    #[doc(hidden)]
    pub was_opaque: bool,
    #[doc(hidden)]
    pub has_border_width: bool,
    #[doc(hidden)]
    pub text_abs: u32,
    #[doc(hidden)]
    pub text_len: u32,
    #[doc(hidden)]
    pub text_ok: bool,
}

/// Cached slot descriptor for a direct unsmoothed `live_fill` / `live_border` / `live_text_color`
/// node (leaf or container).
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct DirectFillSlot {
    #[doc(hidden)]
    pub keep_frame: u64,
    #[doc(hidden)]
    pub epoch: u32,
    #[doc(hidden)]
    pub own: u64,
    #[doc(hidden)]
    pub inh: u64,
    #[doc(hidden)]
    pub scale_bits: u32,
    #[doc(hidden)]
    pub srgb: bool,
    #[doc(hidden)]
    pub mask: u8,
    #[doc(hidden)]
    pub was_opaque: bool,
    #[doc(hidden)]
    pub has_border_width: bool,
    #[doc(hidden)]
    pub o: f32,
    #[doc(hidden)]
    pub box_rel: u32,
    #[doc(hidden)]
    pub box_len: u32,
    #[doc(hidden)]
    pub text_rel: u32,
    #[doc(hidden)]
    pub text_len: u32,
    #[doc(hidden)]
    pub presented_hash: u64,
    #[doc(hidden)]
    pub box_hash: u64,
    #[doc(hidden)]
    pub text_hash: u64,
    #[doc(hidden)]
    pub painted_fill_bits: [u32; 4],
    #[doc(hidden)]
    pub painted_border_bits: [u32; 4],
    #[doc(hidden)]
    pub painted_text_bits: [u32; 4],
    #[doc(hidden)]
    pub painted_text_exp_bits: u32,
}

/// One validated in-place color patch staged in `PaintKeep::direct_fill_scratch`.
#[derive(Clone, Copy)]
#[doc(hidden)]
pub struct PendingDirectPatch {
    node_id: NodeId,
    mask: u8,
    box_start: usize,
    box_end: usize,
    new_fill: [f32; 4],
    new_fill_bits: [u32; 4],
    new_border: [f32; 4],
    new_border_bits: [u32; 4],
    text_start: usize,
    text_end: usize,
    new_text: [f32; 4],
    new_text_bits: [u32; 4],
    new_text_exp: f32,
    new_text_exp_bits: u32,
}

/// Returns the bitmask of direct unsmoothed `Fill` / `Border` / `TextColor` bindings on `n`, or
/// `0` if none are present or any of those color bindings is smoothed or tweened.
#[inline]
fn direct_color_bindings(n: &Node) -> u8 {
    let mut mask = 0u8;
    for b in n.live.iter() {
        let bit = match b.property {
            crate::live::Property::Fill => MASK_FILL,
            crate::live::Property::Border => MASK_BORDER,
            crate::live::Property::TextColor => MASK_TEXT,
            _ => continue,
        };
        if b.enter.is_some() || b.leave.is_some() || b.is_tween() {
            return 0;
        }
        mask |= bit;
    }
    mask
}

/// True when rasterized atlas glyph masks do not bake text-color luminance (so changing ink only
/// changes `Instance::fill` and `Instance::params[3]`, the coverage exponent).
#[inline]
fn text_mask_is_ink_independent(mode: crate::text::FontSmoothing) -> bool {
    use crate::text::FontSmoothing;
    matches!(
        mode,
        FontSmoothing::Off
            | FontSmoothing::WindfoilChromium
            | FontSmoothing::Slug
            | FontSmoothing::HintedGpu
            | FontSmoothing::Hinted
            | FontSmoothing::WindfoilRgb
    )
}

#[inline]
fn box_non_color_hash(slice: &[Instance], mask: u8) -> u64 {
    let mut h = rune_motion::Fx::default();
    let hash_fill = mask & MASK_FILL == 0;
    let hash_border = mask & MASK_BORDER == 0;
    for inst in slice {
        retained_keep::bits(&mut h, &inst.rect);
        retained_keep::bits(&mut h, &inst.radii);
        if hash_fill {
            retained_keep::bits(&mut h, &inst.fill);
        }
        if hash_border {
            retained_keep::bits(&mut h, &inst.border);
        }
        retained_keep::bits(&mut h, &inst.params);
        retained_keep::bits(&mut h, &inst.uv);
        retained_keep::bits(&mut h, &inst.clip);
        for w in inst.fade {
            h.write_u32(w);
        }
    }
    h.finish()
}

#[inline]
fn text_non_color_hash(slice: &[Instance]) -> u64 {
    let mut h = rune_motion::Fx::default();
    for inst in slice {
        retained_keep::bits(&mut h, &inst.rect);
        retained_keep::bits(&mut h, &inst.radii);
        retained_keep::bits(&mut h, &inst.border);
        retained_keep::bits(&mut h, &inst.params[..3]);
        retained_keep::bits(&mut h, &inst.uv);
        retained_keep::bits(&mut h, &inst.clip);
        for w in inst.fade {
            h.write_u32(w);
        }
    }
    h.finish()
}

#[inline]
fn presented_non_fill_hash(p: &rune_motion::Presented) -> u64 {
    let mut h = rune_motion::Fx::default();
    retained_keep::bits(
        &mut h,
        &[
            p.rect.x,
            p.rect.y,
            p.rect.w,
            p.rect.h,
            p.opacity,
            p.transform.translate.x,
            p.transform.translate.y,
            p.transform.scale.x,
            p.transform.scale.y,
            p.transform.rotate,
            p.anchor.x,
            p.anchor.y,
            p.blur,
            p.draw,
        ],
    );
    retained_keep::bits(&mut h, &p.radius.0);
    retained_keep::bits(&mut h, &p.mask.inset.0);
    retained_keep::bits(&mut h, &p.mask.feather.0);
    h.write_u8(u8::from(p.in_flow));
    // `Scene::present_dirty` emits `ANIMATED` for a leaf-only `scene.set(P_*)` versus
    // `ANCESTOR_ANIMATED` (or `0`) on a dirty-parent frame; callers also gate
    // `scene.exact_rest(node_id).is_none()` so `build.rs` keeps `rest == None` across that flip.
    h.write_u32(p.flags & !(rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED));
    h.finish()
}

#[inline]
fn can_record_pending(rt: &RuntimeCore) -> bool {
    !rt.paint.is_snapshot()
        && !rt
            .paint
            .fast
            .get()
            .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        && rt
            .paint
            .keep
            .get()
            .is_some_and(|k| k.recording && !k.in_lifted)
}

#[inline]
fn plain_text_spec_ok(n: &Node) -> Option<&TextSpec> {
    if n.vis.icon.is_some() || n.input.is_some() || n.vis.group_color.is_some() {
        return None;
    }
    let spec = n.text()?;
    if !spec.spans.is_empty()
        || spec.has_glyph_effects()
        || spec.has_text_gradient()
        || spec.has_text_path()
        || spec.positioned().is_some()
        || spec.redacted
    {
        return None;
    }
    Some(spec)
}

fn validate_direct_patches(rt: &RuntimeCore, srgb: bool, patches: &mut Vec<PendingDirectPatch>) -> bool {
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

impl PaintContentLiveFillCoreExt for RuntimeCore {
    #[inline]
    fn record_pending_direct_fill(&mut self, pending: PendingDirectFill) {
        if !can_record_pending(self) {
            return;
        }
        self.paint.keep.or_insert().pending_direct_fill = Some(pending);
    }

    #[inline]
    fn record_pending_direct_text(&mut self, node_idx: usize, node_id: NodeId, o: f32, text_abs: u32, text_len: u32) {
        if !can_record_pending(self) {
            return;
        }
        let k = self.paint.keep.or_insert();
        if let Some(p) = k.pending_direct_fill.as_mut().filter(|p| p.node_idx == node_idx && p.node_id == node_id) {
            p.text_abs = text_abs;
            p.text_len = text_len;
            p.text_ok = true;
        } else {
            k.pending_direct_fill = Some(PendingDirectFill {
                node_idx,
                node_id,
                o,
                box_abs: 0,
                box_len: 0,
                box_fill_ok: false,
                box_border_ok: false,
                was_opaque: false,
                has_border_width: false,
                text_abs,
                text_len,
                text_ok: true,
            });
        }
    }

    fn finish_direct_fill_slot(&mut self, i: usize, direct_ok: bool) {
        let pending = self
            .paint
            .keep
            .get_mut()
            .and_then(|k| k.pending_direct_fill.take());
        if !direct_ok
            || self.paint.is_snapshot()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        {
            return;
        }
        let n = self.tree.node(i);
        let (node_id, node_epoch, layer_opacity) = (n.id, n.epoch, n.vis.layer_opacity);
        let Some(p) = pending.filter(|p| p.node_idx == i && p.node_id == node_id) else {
            return;
        };
        let mask = direct_color_bindings(n);
        let (want_fill, want_border, want_text) = (
            mask & MASK_FILL != 0,
            mask & MASK_BORDER != 0,
            mask & MASK_TEXT != 0,
        );
        if mask == 0
            || (want_fill && !p.box_fill_ok)
            || (want_border && !p.box_border_ok)
            || (want_text && !p.text_ok)
            || layer_opacity < 1.0
            || !retained_keep::scan::static_ok_ignoring_live(n)
            || self.scene_exact_rest(node_id).is_some()
        {
            return;
        }
        let Some(presented) = self.scene_presented_at(i, node_id).filter(|pr| {
            pr.phase == rune_motion::Phase::Present && pr.blur == 0.0 && pr.mask.is_none()
        }) else {
            return;
        };
        let Some((keep_frame, rec_inst0, rec_own, rec_inh, scan_flags)) =
            self.paint.keep.get().and_then(|k| {
                if !k.recording || k.in_lifted || k.cycles.has_open_cycle() {
                    return None;
                }
                let rec = k.recs.get(i)?;
                if rec.id != node_id || rec.capture_slot() != 0 || rec.has_marker() {
                    return None;
                }
                Some((
                    k.frame,
                    rec.inst_start,
                    rec.own,
                    rec.inh,
                    k.scan_flags.get(i).copied().unwrap_or(0),
                ))
            })
        else {
            return;
        };
        if !retained_keep::scan::dynamic_ok(self, i, scan_flags) || self.subtree_exiting(i) {
            return;
        }
        let inst_end = self.instances.len() as u32;
        let srgb = self.paint.srgb_blend;

        let (mut box_rel, mut box_len, mut box_hash) = (0u32, 0u32, 0u64);
        let (mut painted_fill_bits, mut painted_border_bits) = ([0u32; 4], [0u32; 4]);
        if want_fill || want_border {
            let Some(be) = p.box_abs.checked_add(p.box_len) else { return };
            if p.box_len == 0 || p.box_abs < rec_inst0 || be > inst_end || (want_fill && p.box_len != 1) {
                return;
            }
            let slice = &self.instances[p.box_abs as usize..be as usize];
            let first = &slice[0];
            let fb = first.fill.map(f32::to_bits);
            let bb = first.border.map(f32::to_bits);
            for inst in slice {
                if inst.kind() != Some(Kind::Rect)
                    || inst.params[2] != 0.0
                    || inst.params[3].to_bits() != p.o.to_bits()
                    || (want_fill && inst.fill[3] <= 0.0005)
                    || (want_border && (inst.params[0] <= 0.0 || inst.border[3] <= 0.0005 || inst.border.map(f32::to_bits) != bb))
                    || (!want_border && !p.has_border_width && inst.params[0] != 0.0)
                {
                    return;
                }
            }
            box_rel = p.box_abs - rec_inst0;
            box_len = p.box_len;
            box_hash = box_non_color_hash(slice, mask);
            painted_fill_bits = fb;
            painted_border_bits = bb;
        }

        let (mut text_rel, mut text_len, mut text_hash) = (0u32, 0u32, 0u64);
        let (mut painted_text_bits, mut painted_text_exp_bits) = ([0u32; 4], 0u32);
        if want_text {
            if !text_mask_is_ink_independent(self.text.font_smoothing())
                || self.motion.reveal_fade(node_id).is_some()
            {
                return;
            }
            let Some(spec) = plain_text_spec_ok(n) else { return };
            let Some(te) = p.text_abs.checked_add(p.text_len) else { return };
            if p.text_len == 0 || p.text_abs < rec_inst0 || te > inst_end {
                return;
            }
            if box_len > 0 && p.text_abs < p.box_abs + box_len {
                return;
            }
            let expected = premul(self.color(node_id, P_TEXT, spec.color), p.o, srgb);
            if expected[3] <= 0.0005 {
                return;
            }
            let tb = expected.map(f32::to_bits);
            let eb = self.text.coverage_exponent(expected).to_bits();
            let slice = &self.instances[p.text_abs as usize..te as usize];
            for g in slice {
                if g.kind() != Some(Kind::Glyph)
                    || g.radii[3] != 0.0
                    || g.fill.map(f32::to_bits) != tb
                    || g.params[3].to_bits() != eb
                {
                    return;
                }
            }
            text_rel = p.text_abs - rec_inst0;
            text_len = p.text_len;
            text_hash = text_non_color_hash(slice);
            painted_text_bits = tb;
            painted_text_exp_bits = eb;
        }

        let slot = DirectFillSlot {
            keep_frame,
            epoch: node_epoch,
            own: rec_own,
            inh: rec_inh,
            scale_bits: self.env.scale.to_bits(),
            srgb,
            mask,
            was_opaque: p.was_opaque,
            has_border_width: p.has_border_width,
            o: p.o,
            box_rel,
            box_len,
            text_rel,
            text_len,
            presented_hash: presented_non_fill_hash(&presented),
            box_hash,
            text_hash,
            painted_fill_bits,
            painted_border_bits,
            painted_text_bits,
            painted_text_exp_bits,
        };
        self.paint
            .keep
            .or_insert()
            .direct_fill_slots
            .insert(node_id, slot);
    }

    #[inline]
    fn prune_direct_fill_slots(&mut self) {
        let empty = {
            let Some(k) = self.paint.keep.get_mut() else {
                return;
            };
            k.pending_direct_fill = None;
            k.direct_fill_slots.is_empty()
        };
        if empty
            || self.paint.is_snapshot()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.isolated_scale_ratio.is_some())
        {
            return;
        }
        let tree = &self.tree;
        self.paint
            .keep
            .or_insert()
            .direct_fill_slots
            .retain(|&id, _| tree.slot_of_id(id).is_some());
    }

    fn try_patch_direct_live_fills_impl(&mut self) -> bool {
        if self.frame.last_latch_direct_fills.is_empty()
            || self.paint.is_snapshot()
            || self.paint.has_custom_layer_draws()
            || self
                .paint
                .fast
                .get()
                .is_some_and(|fast| fast.headless_geom_only)
            || !self.splice_frame_preconditions()
            || !self.images.all_shown_current()
        {
            return false;
        }
        let srgb = self.paint.srgb_blend;
        let (_paint_time, _blend) = (
            crate::runtime::host_hooks::frame_profile_scope(crate::frame::profile::Phase::Paint),
            crate::theme::scope(srgb),
        );
        let Some(mut patches) = self
            .paint
            .keep
            .get_mut()
            .map(|k| std::mem::take(&mut k.direct_fill_scratch))
        else {
            return false;
        };
        patches.clear();
        let ok = validate_direct_patches(self, srgb, &mut patches);
        if !ok {
            patches.clear();
            self.paint.keep.or_insert().direct_fill_scratch = patches;
            return false;
        }

        let (pre_paint, pre_len) = (self.paint_count(), self.instances.len());
        let (mut dirty_min, mut dirty_max_end) = (pre_len, 0usize);
        let mut changed_count = 0usize;
        for patch in &patches {
            let mut node_changed = false;
            let (mut fill_changed, mut border_changed, mut text_changed) = (false, false, false);
            if patch.mask & (MASK_FILL | MASK_BORDER) != 0 {
                for q in &mut self.instances[patch.box_start..patch.box_end] {
                    if patch.mask & MASK_FILL != 0 && q.fill.map(f32::to_bits) != patch.new_fill_bits {
                        q.fill = patch.new_fill;
                        fill_changed = true;
                    }
                    if patch.mask & MASK_BORDER != 0 && q.border.map(f32::to_bits) != patch.new_border_bits {
                        q.border = patch.new_border;
                        border_changed = true;
                    }
                }
                if fill_changed || border_changed {
                    node_changed = true;
                    dirty_min = dirty_min.min(patch.box_start);
                    dirty_max_end = dirty_max_end.max(patch.box_end);
                }
            }
            if patch.mask & MASK_TEXT != 0 {
                for g in &mut self.instances[patch.text_start..patch.text_end] {
                    if g.fill.map(f32::to_bits) != patch.new_text_bits
                        || g.params[3].to_bits() != patch.new_text_exp_bits
                    {
                        g.fill = patch.new_text;
                        g.params[3] = patch.new_text_exp;
                        text_changed = true;
                    }
                }
                if text_changed {
                    node_changed = true;
                    dirty_min = dirty_min.min(patch.text_start);
                    dirty_max_end = dirty_max_end.max(patch.text_end);
                }
            }
            if node_changed {
                changed_count += 1;
                if let Some(slot) = self
                    .paint
                    .keep
                    .or_insert()
                    .direct_fill_slots
                    .get_mut(&patch.node_id)
                {
                    if fill_changed { slot.painted_fill_bits = patch.new_fill_bits; }
                    if border_changed { slot.painted_border_bits = patch.new_border_bits; }
                    if text_changed {
                        slot.painted_text_bits = patch.new_text_bits;
                        slot.painted_text_exp_bits = patch.new_text_exp_bits;
                    }
                }
            }
        }
        patches.clear();
        {
            let k = self.paint.keep.or_insert();
            k.direct_fill_scratch = patches;
            k.moved.clear();
            if changed_count > 0 {
                k.cycles.begin(self.commit.commits);
            }
        }
        self.paint.origin_moved.clear();
        if changed_count > 0 {
            self.finish_upload_prefix_splice(
                (pre_paint, pre_len),
                (dirty_min, dirty_max_end),
                false,
                false,
                false,
            );
        } else {
            self.sync_quiet_idle_upload_prefix(&[], (pre_paint, pre_len));
        }
        let total = self.tree.live_len();
        let misses = changed_count.min(total);
        let k = self.paint.keep.or_insert();
        k.frame_hits = (total - misses).min(u32::MAX as usize) as u32;
        k.frame_misses = misses.min(u32::MAX as usize) as u32;
        if changed_count > 0 {
            k.record_shape_splice();
            #[cfg(any(test, feature = "test-helpers"))]
            {
                k.direct_live_fill_patches = k.direct_live_fill_patches.saturating_add(1);
            }
        } else {
            k.record_idle_skip();
        }
        true
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)]
pub trait PaintContentLiveFillCoreExt {
    fn record_pending_direct_fill(&mut self, pending: PendingDirectFill);
    fn record_pending_direct_text(&mut self, node_idx: usize, node_id: NodeId, o: f32, text_abs: u32, text_len: u32);
    fn finish_direct_fill_slot(&mut self, i: usize, direct_ok: bool);
    fn prune_direct_fill_slots(&mut self);
    fn try_patch_direct_live_fills_impl(&mut self) -> bool;
}
