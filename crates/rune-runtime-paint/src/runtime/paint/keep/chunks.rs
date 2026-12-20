//! Contiguous content-local draw chunk partitioning for `Renderer::prepare_chunks`.
//!
//! Runs at the end of a full spatial `build()` pass (never on `try_spatial_pure_scroll` frames,
//! which keep the prior chunks and revisions untouched with zero hashing or copying). Slices
//! `RuntimeCore::instances` into maximal contiguous `spatial_id` runs keyed by stable
//! `(owner_node_id, kind, sub_ordinal)` IDs and preserves each unchanged chunk's monotonic
//! revision using its 128-bit non-cryptographic content digest so unchanged scrollports stay resident on the GPU
//! while sibling chrome edits upload only their own dirty slice.

#![forbid(unsafe_code)]

use rune_paint::{Instance, Kind, MAX_SPATIAL_NODES, SpatialNode};
use rune_runtime::runtime::RuntimeCore;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::damage_emit::{
    DamageHintsStamp, FrameDamageHints, HintRects, next_generation, push_world,
};
use rune_runtime::runtime::paint::damage_emit::{
    EMPTY_LOCAL_BOUNDS, UNBOUNDED_LOCAL_BOUNDS, bg_safe_set, exact_int_clip,
    try_chunk_world_rect, union_local_bounds, union_local_bounds_exact, vp_to_size,
};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::spatial::SpatialTree;
use rune_runtime::runtime::paint::spatial::{DrawChunk, PrevDrawChunk, SpatialEntry};

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

const _: () = assert!(std::mem::size_of::<Instance>() % 32 == 0);
const _: () = assert!(std::mem::align_of::<Instance>() >= 4);

const K0: u64 = 0x9e37_79b9_7f4a_7c15;
const K1: u64 = 0xbf58_476d_1ce4_e5b9;
const K2: u64 = 0x94d0_49bb_1331_11eb;
const K3: u64 = 0x517c_c1b7_2722_0a95;
const S0: u64 = 0x243f_6a88_85a3_08d3;
const S1: u64 = 0x1319_8a2e_0370_7345;
const S2: u64 = 0xa409_3822_299f_31d1;
const S3: u64 = 0x082e_fa98_ec4e_6c89;

#[inline(always)]
const fn wymix(x: u64, y: u64) -> u64 {
    let t = (x as u128).wrapping_mul(y as u128);
    (t as u64) ^ ((t >> 64) as u64)
}

#[inline(always)]
const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(K1);
    x ^= x >> 27;
    x = x.wrapping_mul(K2);
    x ^ (x >> 31)
}

/// 4-lane 128-bit non-cryptographic content digest over a contiguous [`Instance`] slice.
#[inline]
fn chunk_digest(slice: &[Instance]) -> [u64; 2] {
    let len = slice.len() as u64;
    let (mut h0, mut h1, mut h2, mut h3) = (
        S0 ^ len,
        S1 ^ len.rotate_left(17),
        S2 ^ len.rotate_left(33),
        S3 ^ len.rotate_left(49),
    );
    for &[w0, w1, w2, w3, w4, w5, w6, w7] in bytemuck::cast_slice::<Instance, [u32; 8]>(slice) {
        let a = u64::from(w0) | (u64::from(w1) << 32);
        let b = u64::from(w2) | (u64::from(w3) << 32);
        let c = u64::from(w4) | (u64::from(w5) << 32);
        let d = u64::from(w6) | (u64::from(w7) << 32);
        h0 = (h0.rotate_left(13) ^ a).wrapping_mul(K0);
        h1 = (h1.rotate_left(13) ^ b).wrapping_mul(K1);
        h2 = (h2.rotate_left(13) ^ c).wrapping_mul(K2);
        h3 = (h3.rotate_left(13) ^ d).wrapping_mul(K3);
    }
    let lo = fmix64(wymix(h0 ^ K1, h1 ^ K2) ^ wymix(h2 ^ len, h3 ^ K3));
    let hi = fmix64(wymix(h1 ^ K3, h2 ^ K0) ^ wymix(h3 ^ len.rotate_left(29), h0 ^ K1));
    [lo, hi]
}
const FX_K: u64 = 0x517c_c1b7_2722_0a95;
const ORD_K: u64 = 0x9e37_79b9_7f4a_7c15;
const OPEN_EDGE: f32 = 1e6 - 1.0;
const MAX_BG_INSPECT_INSTANCES: usize = 1024;

#[inline]
const fn is_chunk_ineligible_kind(kind: Option<Kind>) -> bool {
    matches!(
        kind,
        Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
    )
}

#[inline]
const fn chunk_id_for(owner_node_id: u64, kind: u8, ordinal: u32) -> u64 {
    let owner = owner_node_id.wrapping_mul(FX_K) ^ (kind as u64);
    let mixed = owner ^ (ordinal as u64).wrapping_mul(ORD_K);
    let out = (mixed ^ (mixed >> 30)).wrapping_mul(FX_K);
    if out == 0 { 1 } else { out }
}

/// Rebuilds `rt.paint.spatial`'s ordered [`DrawChunk`] table from `rt.instances` and the active
/// `SpatialTree` entries, or clears it (failing closed to flat `prepare_ui`) when the frame is
/// ineligible (layers, effects, backdrop blurs, native surfaces, snapshots, or out-of-range
/// `spatial_id`s).
#[doc(hidden)]
pub fn rebuild_spatial_draw_chunks(rt: &mut RuntimeCore) {
    let stamp = rt.instances_digest_key();
    let eligible_frame = rt.paint.spatial.is_active()
        && !rt.instances.is_empty()
        && !rt.paint.is_snapshot()
        && !rt.paint.is_masked_snapshot_pass()
        && rt.surfaces.is_empty()
        && rt.paint.element_shaders.is_empty()
        && rt.paint.layer_masks.is_empty()
        && rt.paint.layer_motion_blurs.is_empty()
        && rt.paint.layer_scroll_fade_blurs.is_empty()
        && rt.paint.layer_drop_shadows.is_empty()
        && rt.paint.backdrop_filters.is_empty()
        && rt.paint.effect_backdrops.is_empty();
    if !eligible_frame {
        rt.paint.spatial.clear_draw_chunks(true);
        return;
    }

    let instances = &rt.instances;
    let sp = &mut rt.paint.spatial;
    let mut prev = std::mem::take(&mut sp.prev_draw_chunks);
    let mut next_prev = std::mem::take(&mut sp.prev_draw_chunks_scratch);
    next_prev.clear();
    sp.draw_chunks.clear();
    let mut ordinals = [0u32; MAX_SPATIAL_NODES];

    let mut start = 0usize;
    while start < instances.len() {
        let first = &instances[start];
        if is_chunk_ineligible_kind(first.kind()) {
            sp.draw_chunks.clear();
            sp.draw_chunks_stamp = (0, 0, 0, 0);
            sp.has_layer_effects_in_chunks = true;
            prev.clear();
            next_prev.clear();
            (sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = (prev, next_prev);
            return;
        }
        let sid = first.spatial_id();
        let sid_idx = usize::from(sid);
        if sid_idx >= sp.entries.len() || sid_idx >= MAX_SPATIAL_NODES {
            sp.draw_chunks.clear();
            sp.draw_chunks_stamp = (0, 0, 0, 0);
            sp.has_layer_effects_in_chunks = false;
            prev.clear();
            next_prev.clear();
            (sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = (prev, next_prev);
            return;
        }
        let mut local_bounds = EMPTY_LOCAL_BOUNDS;
        accumulate_inst_local_bounds(&mut local_bounds, first);
        let mut end = start + 1;
        while end < instances.len() {
            let inst = &instances[end];
            if is_chunk_ineligible_kind(inst.kind()) {
                sp.draw_chunks.clear();
                sp.draw_chunks_stamp = (0, 0, 0, 0);
                sp.has_layer_effects_in_chunks = true;
                prev.clear();
                next_prev.clear();
                (sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = (prev, next_prev);
                return;
            }
            if inst.spatial_id() != sid {
                break;
            }
            accumulate_inst_local_bounds(&mut local_bounds, inst);
            end += 1;
        }

        let (owner_node_id, kind) = if sid == 0 {
            (0u64, 0u8)
        } else {
            let e = &sp.entries[sid_idx];
            (e.node_id.0, e.kind as u8)
        };
        let ord = ordinals[sid_idx];
        ordinals[sid_idx] = ord.saturating_add(1);
        let mut chunk_id = chunk_id_for(owner_node_id, kind, ord);
        while sp.draw_chunks.iter().any(|c| c.chunk_id == chunk_id) {
            chunk_id = chunk_id.wrapping_add(1).max(1);
        }

        let slice = &instances[start..end];
        let digest = chunk_digest(slice);
        let len = slice.len();
        let revision = if let Some(hit) = prev.iter().find(|p| {
            p.chunk_id == chunk_id && p.spatial_id == sid && p.len == len && p.digest == digest
        }) {
            hit.revision
        } else {
            sp.next_chunk_rev = sp.next_chunk_rev.wrapping_add(1).max(1);
            sp.next_chunk_rev
        };
        sp.draw_chunks.push(DrawChunk {
            chunk_id,
            revision,
            spatial_id: sid,
            range: start..end,
            local_bounds,
        });
        next_prev.push(PrevDrawChunk {
            chunk_id,
            revision,
            spatial_id: sid,
            len,
            digest,
            local_bounds,
        });
        start = end;
    }

    // Keep prior chunks staged in `prev_draw_chunks_scratch` until `finish_spatial_frame` emits damage hints.
    (sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = (next_prev, prev);
    sp.scroll_bg_safe_mask =
        compute_scroll_bg_safe_mask(instances, &sp.draw_chunks, &sp.entries, &sp.nodes, sp.frame_vp);
    sp.draw_chunks_stamp = stamp;
    sp.has_layer_effects_in_chunks = false;
}

#[inline]
fn is_flat_rect_base(inst: &Instance) -> bool {
    inst.kind() == Some(Kind::Rect)
        && inst.fade == [0; 4]
        && inst.params[0] == 0.0
        && inst.params[2] == 0.0
        && inst.radii == [0.0; 4]
        && inst.border == [0.0; 4]
        && inst.uv == [0.0; 4]
        && inst.rect.iter().all(|v| v.is_finite())
        && inst.rect[2] > 0.0
        && inst.rect[3] > 0.0
}

#[inline]
fn accumulate_inst_local_bounds(acc: &mut [i32; 4], inst: &Instance) {
    if *acc == UNBOUNDED_LOCAL_BOUNDS {
        return;
    }
    if inst.kind().is_none() || inst.clip.iter().any(|v| v.is_nan()) {
        *acc = UNBOUNDED_LOCAL_BOUNDS;
        return;
    }
    if is_flat_rect_base(inst) && inst.rect.iter().all(|v| v.fract() == 0.0) {
        let [rx, ry, rw, rh] = inst.rect;
        let clip_exact = inst
            .clip
            .iter()
            .all(|v| v.abs() >= OPEN_EDGE || (v.is_finite() && v.fract() == 0.0));
        if clip_exact {
            union_local_bounds_exact(acc, rx, ry, rx + rw, ry + rh, inst.clip);
        } else {
            union_local_bounds(acc, rx, ry, rx + rw, ry + rh, inst.clip);
        }
        return;
    }
    if let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() {
        union_local_bounds(acc, x0, y0, x1, y1, inst.clip);
    }
}

#[inline]
fn is_uniform_cover_rect(inst: &Instance, target: [f32; 4]) -> bool {
    if !is_flat_rect_base(inst)
        || !inst.fill.iter().all(|v| v.is_finite())
        || inst.clip.iter().any(|v| v.is_nan())
    {
        return false;
    }
    let edge_ok = |lo: f32, hi: f32, t0: f32, t1: f32| {
        let lo_ok = if lo <= -OPEN_EDGE {
            true
        } else if lo.fract() == 0.0 {
            lo <= t0
        } else {
            lo + 1.0 <= t0
        };
        let hi_ok = if hi >= OPEN_EDGE {
            true
        } else if hi.fract() == 0.0 {
            hi >= t1
        } else {
            hi - 1.0 >= t1
        };
        lo_ok && hi_ok
    };
    let [rx, ry, rw, rh] = inst.rect;
    edge_ok(rx, rx + rw, target[0], target[2])
        && edge_ok(ry, ry + rh, target[1], target[3])
        && edge_ok(inst.clip[0], inst.clip[2], target[0], target[2])
        && edge_ok(inst.clip[1], inst.clip[3], target[1], target[3])
}

#[inline]
fn is_disjoint_i32(b: [i32; 4], t: [i32; 4]) -> bool {
    b != UNBOUNDED_LOCAL_BOUNDS
        && (b[2] <= b[0] || b[3] <= b[1] || b[2] <= t[0] || b[0] >= t[2] || b[3] <= t[1] || b[1] >= t[3])
}

fn compute_scroll_bg_safe_mask(
    instances: &[Instance],
    chunks: &[DrawChunk],
    entries: &[SpatialEntry],
    nodes: &[SpatialNode],
    vp: [f32; 4],
) -> [u64; 4] {
    let mut mask = [0u64; 4];
    let Some(size) = vp_to_size(vp) else {
        return mask;
    };
    let len = entries.len().min(nodes.len()).min(MAX_SPATIAL_NODES);
    for sid in 1..len {
        if !entries[sid].is_scroll() || entries[sid].parent != 0 {
            continue;
        }
        let Some(clip_u) = exact_int_clip(nodes[sid].clip, size) else {
            continue;
        };
        let target = [clip_u[0] as f32, clip_u[1] as f32, clip_u[2] as f32, clip_u[3] as f32];
        let target_i = [clip_u[0] as i32, clip_u[1] as i32, clip_u[2] as i32, clip_u[3] as i32];
        let sid_u16 = sid as u16;
        let (mut safe, mut inspected) = (true, 0usize);
        for ch in chunks {
            let is_own = ch.spatial_id == sid_u16
                || entries
                    .get(usize::from(ch.spatial_id))
                    .is_some_and(|e| (e.is_sticky() || e.is_rigid_translate()) && e.parent == sid_u16);
            if is_own {
                break;
            }
            if ch.spatial_id != 0 {
                let overlaps = nodes
                    .get(usize::from(ch.spatial_id))
                    .and_then(|n| try_chunk_world_rect(ch.local_bounds, n, size))
                    .is_none_or(|opt| {
                        opt.is_some_and(|b| {
                            b[0] < clip_u[2] && clip_u[0] < b[2] && b[1] < clip_u[3] && clip_u[1] < b[3]
                        })
                    });
                if overlaps {
                    safe = false;
                }
                continue;
            }
            if is_disjoint_i32(ch.local_bounds, target_i) {
                continue;
            }
            for inst in &instances[ch.range.clone()] {
                inspected += 1;
                if inspected > MAX_BG_INSPECT_INSTANCES {
                    safe = false;
                    break;
                }
                if is_uniform_cover_rect(inst, target) {
                    if inst.fill[3] >= 1.0 {
                        safe = true;
                    }
                } else {
                    let mut b = EMPTY_LOCAL_BOUNDS;
                    accumulate_inst_local_bounds(&mut b, inst);
                    if !is_disjoint_i32(b, target_i) {
                        safe = false;
                    }
                }
            }
            if inspected > MAX_BG_INSPECT_INSTANCES {
                break;
            }
        }
        if safe {
            bg_safe_set(&mut mask, sid);
        }
    }
    mask
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn find_draw_chunk(chunks: &[DrawChunk], slot: usize, hint: Option<usize>) -> Option<usize> {
    if let Some(ci) = hint && chunks.get(ci).is_some_and(|c| c.range.contains(&slot)) {
        return Some(ci);
    }
    let idx = chunks.partition_point(|c| c.range.end <= slot);
    chunks.get(idx).filter(|c| slot >= c.range.start).map(|_| idx)
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn union_i32_bounds(acc: [i32; 4], add: [i32; 4]) -> [i32; 4] {
    if acc == UNBOUNDED_LOCAL_BOUNDS || add == UNBOUNDED_LOCAL_BOUNDS {
        return UNBOUNDED_LOCAL_BOUNDS;
    }
    if add[2] <= add[0] || add[3] <= add[1] {
        return acc;
    }
    if acc[2] <= acc[0] || acc[3] <= acc[1] {
        return add;
    }
    [
        acc[0].min(add[0]),
        acc[1].min(add[1]),
        acc[2].max(add[2]),
        acc[3].max(add[3]),
    ]
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn invalidate_spatial_chunks_for_loop(sp: &mut SpatialTree, has_layer_effect: bool) {
    sp.clear_draw_chunks(true);
    sp.has_layer_effects_in_chunks = has_layer_effect;
    (sp.last_damage_gen, sp.prev_vp_size) = (0, None);
}

/// Stack-only accumulator keeping [`SpatialTree::draw_chunks`] and [`FrameDamageHints`] valid
/// across an in-place `loop_step_with_check_into` tick (`0 B` heap).
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LoopSpatialPatch {
    active: bool,
    size: Option<(u32, u32)>,
    pre_rects: HintRects,
    pre_fail: Option<&'static str>,
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
impl LoopSpatialPatch {
    /// Captures whether `rt`'s spatial draw chunks match `pre_stamp` and latches pre-step
    /// viewport/generation gating for [`Self::record_pre_range`] and [`Self::finish`].
    #[inline]
    #[doc(hidden)] pub fn begin(
        rt: &RuntimeCore,
        pre_stamp: (u64, u64, u64, usize),
        vp: [f32; 4],
    ) -> Self {
        let sp = &rt.paint.spatial;
        let eligible = !sp.has_layer_effects_in_chunks
            && sp.is_chunks_valid_for(pre_stamp)
            && rt.surfaces.is_empty()
            && !rt.paint.is_snapshot()
            && !rt.paint.is_masked_snapshot_pass();
        if !eligible {
            return Self {
                active: false,
                size: None,
                pre_rects: HintRects::default(),
                pre_fail: None,
            };
        }
        let size = vp_to_size(vp);
        let len = sp.entries.len();
        let pre_fail = if size.is_none() {
            Some("spatial viewport")
        } else if sp.last_damage_gen == 0
            || sp.prev_vp_size != size
            || len <= 1
            || len > MAX_SPATIAL_NODES
            || sp.nodes.len() != len
        {
            Some("spatial ineligible")
        } else {
            None
        };
        Self {
            active: true,
            size,
            pre_rects: HintRects::default(),
            pre_fail,
        }
    }

    /// True when recording pre-mutation bounds for geometry-changing slots can still yield tight
    /// partial-damage hints (false when inactive or already latched to fail-closed full hints).
    #[inline(always)]
    #[doc(hidden)] pub const fn wants_pre_bounds(&self) -> bool {
        self.active && self.pre_fail.is_none()
    }

    /// Records the pre-mutation screen-space bounds of `range` (merged per touched chunk) before
    /// an in-place rotation, slide, offset, scroll, or shape splice mutates those instances.
    #[inline]
    #[doc(hidden)] pub fn record_pre_range(
        &mut self,
        instances: &[Instance],
        sp: &SpatialTree,
        range: std::ops::Range<usize>,
    ) {
        if !self.wants_pre_bounds() || range.is_empty() {
            return;
        }
        let Some(size) = self.size else {
            return;
        };
        let mut cur: Option<(usize, u16, [i32; 4])> = None;
        for slot in range {
            let Some(inst) = instances.get(slot) else {
                self.pre_fail = Some("spatial chunks");
                return;
            };
            if is_chunk_ineligible_kind(inst.kind()) || inst.kind().is_none() {
                self.pre_fail = Some("spatial layer");
                return;
            }
            let Some(ci) = find_draw_chunk(&sp.draw_chunks, slot, cur.map(|(ci, _, _)| ci)) else {
                self.pre_fail = Some("spatial chunks");
                return;
            };
            let sid = sp.draw_chunks[ci].spatial_id;
            if inst.spatial_id() != sid || usize::from(sid) >= sp.nodes.len() {
                self.pre_fail = Some("spatial topology");
                return;
            }
            let mut local = EMPTY_LOCAL_BOUNDS;
            accumulate_inst_local_bounds(&mut local, inst);
            if local == UNBOUNDED_LOCAL_BOUNDS {
                self.pre_fail = Some("unbounded");
                return;
            }
            match &mut cur {
                Some((prev_ci, _, acc)) if *prev_ci == ci => {
                    *acc = union_i32_bounds(*acc, local);
                }
                _ => {
                    if let Some((_, prev_sid, acc)) = cur.replace((ci, sid, local))
                        && let Err(why) = push_world(
                            &mut self.pre_rects,
                            acc,
                            &sp.nodes[usize::from(prev_sid)],
                            size,
                        )
                    {
                        self.pre_fail = Some(why);
                        return;
                    }
                }
            }
        }
        if let Some((_, prev_sid, acc)) = cur
            && let Err(why) = push_world(
                &mut self.pre_rects,
                acc,
                &sp.nodes[usize::from(prev_sid)],
                size,
            )
        {
            self.pre_fail = Some(why);
        }
    }

    /// Bumps touched [`DrawChunk`] revisions, updates `local_bounds` / `prev_draw_chunks` /
    /// `draw_chunks_stamp`, and emits [`FrameDamageHints`] for sorted, deduplicated `patched`
    /// slots (failing closed on ineligible kinds, chunk mismatches, or bounds overflow).
    #[doc(hidden)] pub fn finish(self, rt: &mut RuntimeCore, patched: &[u32]) {
        if !self.active {
            return;
        }
        let post_stamp = rt.instances_digest_key();
        let drawn_gen = rt.paint.drawn_gen();
        let instances = &rt.instances;
        let sp = &mut rt.paint.spatial;
        if !rt.surfaces.is_empty() {
            invalidate_spatial_chunks_for_loop(sp, false);
            return;
        }
        let mut rects = if patched.is_empty() {
            HintRects::default()
        } else {
            self.pre_rects
        };
        let mut fail = self.pre_fail;
        let mut last_ci: Option<usize> = None;
        let mut min_touched_ci: Option<usize> = None;
        for &slot_u32 in patched {
            let slot = slot_u32 as usize;
            let Some(inst) = instances.get(slot) else {
                invalidate_spatial_chunks_for_loop(sp, false);
                return;
            };
            let kind = inst.kind();
            if is_chunk_ineligible_kind(kind) {
                invalidate_spatial_chunks_for_loop(sp, true);
                return;
            }
            if kind.is_none() {
                invalidate_spatial_chunks_for_loop(sp, false);
                return;
            }
            let Some(ci) = find_draw_chunk(&sp.draw_chunks, slot, last_ci) else {
                invalidate_spatial_chunks_for_loop(sp, false);
                return;
            };
            let (chunk_id, sid) = (sp.draw_chunks[ci].chunk_id, sp.draw_chunks[ci].spatial_id);
            let sid_idx = usize::from(sid);
            if inst.spatial_id() != sid || sid_idx >= sp.nodes.len() {
                invalidate_spatial_chunks_for_loop(sp, false);
                return;
            }
            if last_ci != Some(ci) {
                sp.next_chunk_rev = sp.next_chunk_rev.wrapping_add(1).max(1);
                let rev = sp.next_chunk_rev;
                sp.draw_chunks[ci].revision = rev;
                if sp.prev_draw_chunks.len() == sp.draw_chunks.len()
                    && sp.prev_draw_chunks[ci].chunk_id == chunk_id
                    && sp.prev_draw_chunks[ci].spatial_id == sid
                {
                    let prev = &mut sp.prev_draw_chunks[ci];
                    prev.revision = rev;
                    // Invalidate cached digest length so the next full build allocates a fresh
                    // revision instead of matching pre-loop bytes after a revert.
                    prev.len = usize::MAX;
                } else {
                    sp.prev_draw_chunks.clear();
                }
                min_touched_ci = Some(min_touched_ci.map_or(ci, |m| m.min(ci)));
                last_ci = Some(ci);
            }
            let mut local = EMPTY_LOCAL_BOUNDS;
            accumulate_inst_local_bounds(&mut local, inst);
            let next_bounds = union_i32_bounds(sp.draw_chunks[ci].local_bounds, local);
            if next_bounds != sp.draw_chunks[ci].local_bounds {
                sp.draw_chunks[ci].local_bounds = next_bounds;
                if let Some(prev) = sp.prev_draw_chunks.get_mut(ci) {
                    prev.local_bounds = next_bounds;
                }
            }
            if fail.is_none()
                && let Some(size) = self.size
                && let Err(why) = push_world(&mut rects, local, &sp.nodes[sid_idx], size)
            {
                fail = Some(why);
            }
        }
        if let Some(min_ci) = min_touched_ci && sp.scroll_bg_safe_mask != [0; 4] {
            let len = sp.entries.len().min(MAX_SPATIAL_NODES);
            for sid in 1..len {
                if !sp.entries[sid].is_scroll() || sp.entries[sid].parent != 0 {
                    continue;
                }
                let sid_u16 = sid as u16;
                let first_own = sp.draw_chunks.iter().position(|ch| {
                    ch.spatial_id == sid_u16
                        || (ch.spatial_id != 0
                            && sp
                                .entries
                                .get(usize::from(ch.spatial_id))
                                .is_some_and(|e| (e.is_sticky() || e.is_rigid_translate()) && e.parent == sid_u16))
                });
                if first_own.is_some_and(|pos| pos > min_ci) {
                    sp.scroll_bg_safe_mask[sid / 64] &= !(1u64 << (sid % 64));
                }
            }
        }
        sp.draw_chunks_stamp = post_stamp;
        let prev_gen = sp.last_damage_gen;
        // Preserve `last_damage_gen` on clean empty-`patched` ticks: the host leaves
        // `state.looped = None` and `quiet.rs` may skip presenting the tick, so advancing the
        // generation here would leave `Damage::last_spatial_frame_id` behind and cause a
        // `"spatial gap"` bailout on the next changed frame. When a clean empty tick is presented,
        // `plan_from_spatial_hints` takes its `same_frame` branch if `prev_gen` matches and still
        // fails closed with `"spatial gap"` otherwise. Non-empty `patched` (even when clipped)
        // sets `state.looped = Some(_)` so `quiet.rs` does not skip presenting it.
        let frame_gen = if patched.is_empty() && fail.is_none() && self.size.is_some() && prev_gen != 0 {
            prev_gen
        } else {
            next_generation()
        };
        let stamp = DamageHintsStamp {
            instances: post_stamp,
            spatial_hash: sp.content_hash(),
            drawn_gen,
        };
        let (hints, next_vp) = match (self.size, fail) {
            (Some(size), None) => (
                FrameDamageHints::from_rects(&rects, prev_gen, frame_gen, size, stamp),
                Some(size),
            ),
            (Some(size), Some(why)) => (
                FrameDamageHints::full(prev_gen, frame_gen, size, stamp, why),
                Some(size),
            ),
            (None, why) => (
                FrameDamageHints::full(
                    prev_gen,
                    frame_gen,
                    (0, 0),
                    stamp,
                    why.unwrap_or("spatial viewport"),
                ),
                None,
            ),
        };
        sp.last_damage_gen = hints.generation;
        sp.prev_vp_size = next_vp;
        sp.damage_hints = Some(hints);
    }
}

#[cfg(test)]
mod tests {
    use bytemuck::Zeroable;

    use super::{Instance, chunk_digest};

    #[test]
    fn chunk_digest_detects_bit_flips_signed_zero_and_swaps() {
        let base = [Instance::zeroed(); 2];
        let d0 = chunk_digest(&base);
        assert_eq!(d0, chunk_digest(&base));
        assert_ne!(d0, chunk_digest(&base[..1]));

        // Single-bit flip in every byte (including bit 63 of every u64 lane).
        for byte in [0usize, 7, 8, 15, 16, 23, 24, 31, 63, 127] {
            for bit in [0u8, 7] {
                let mut m = base;
                bytemuck::bytes_of_mut(&mut m[0])[byte] ^= 1u8 << bit;
                assert_ne!(chunk_digest(&m), d0, "missed flip byte={byte} bit={bit}");
            }
        }

        // +0.0 vs -0.0.
        let mut neg = base;
        neg[0].rect[0] = -0.0;
        assert_ne!(chunk_digest(&neg), d0);

        // Swapped instances.
        let mut a = base;
        a[0].rect[0] = 1.0;
        a[1].rect[0] = 2.0;
        let mut b = a;
        b.swap(0, 1);
        assert_ne!(chunk_digest(&a), chunk_digest(&b));

        // Swapped adjacent 64-bit lanes within one instance.
        let mut l1 = base;
        l1[0].rect = [1.0, 2.0, 3.0, 4.0];
        let mut l2 = base;
        l2[0].rect = [3.0, 4.0, 1.0, 2.0];
        assert_ne!(chunk_digest(&l1), chunk_digest(&l2));
    }
}
