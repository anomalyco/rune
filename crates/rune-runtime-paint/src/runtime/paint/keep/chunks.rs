//! Contiguous content-local draw chunk partitioning for `Renderer::prepare_chunks`.
//!
//! Runs at the end of a full spatial `build()` pass (never on `try_spatial_pure_scroll` frames,
//! which keep the prior chunks and revisions untouched with zero hashing or copying). Slices
//! `RuntimeCore::instances` into maximal contiguous `spatial_id` runs keyed by stable
//! `(owner_node_id, kind, sub_ordinal)` IDs and preserves each unchanged chunk's monotonic
//! revision using its 128-bit non-cryptographic content digest so unchanged scrollports stay resident on the GPU
//! while sibling chrome edits upload only their own dirty slice.

#![forbid(unsafe_code)]

use rune_paint::shader_consts::{GROW_RECT_PAD, GROW_RECT_SOFT};
use rune_paint::{Instance, Kind, MAX_SPATIAL_NODES, SpatialNode, unpack_kind_spatial};
use rune_runtime::runtime::RuntimeCore;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::damage_emit::{
    DamageHintsStamp, FrameDamageHints, HintRects, next_generation, push_world,
};
use rune_runtime::runtime::paint::damage_emit::{
    EMPTY_LOCAL_BOUNDS, UNBOUNDED_LOCAL_BOUNDS, bg_safe_set, exact_int_clip,
    try_chunk_world_rect, union_local_bounds, union_local_bounds_exact, vp_to_size,
};
use rune_runtime::runtime::paint::spatial::{DrawChunk, PrevDrawChunk, SpatialEntry, SpatialTree};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use super::PaintKeep;

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

const _: () = { use std::mem::{align_of, offset_of, size_of}; assert!(size_of::<Instance>() == 128 && align_of::<Instance>() >= 4 && offset_of!(Instance, rect) == 0 && offset_of!(Instance, radii) == 16 && offset_of!(Instance, fill) == 32 && offset_of!(Instance, border) == 48 && offset_of!(Instance, params) == 64 && offset_of!(Instance, uv) == 80 && offset_of!(Instance, clip) == 96 && offset_of!(Instance, fade) == 112); };

const K0: u64 = 0x9e37_79b9_7f4a_7c15;
const K1: u64 = 0xbf58_476d_1ce4_e5b9;
const K2: u64 = 0x94d0_49bb_1331_11eb;
const K3: u64 = 0x517c_c1b7_2722_0a95;
const S0: u64 = 0x243f_6a88_85a3_08d3;
const S1: u64 = 0x1319_8a2e_0370_7345;
const S2: u64 = 0xa409_3822_299f_31d1;
const S3: u64 = 0x082e_fa98_ec4e_6c89;
const GLYPH_RUN_TAG: u64 = 0xd1b5_4a32_d192_ed03; const GLYPH_RUN_END_TAG: u64 = 0xa076_1d64_78bd_642f;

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

/// Streaming 4-lane 128-bit non-cryptographic content digest over [`Instance`]s.
struct ChunkHasher { h0: u64, h1: u64, h2: u64, h3: u64 }

impl ChunkHasher {
    #[inline(always)] const fn new() -> Self { Self { h0: S0, h1: S1, h2: S2, h3: S3 } }
    #[inline(always)] fn fold4(&mut self, a: u64, b: u64, c: u64, d: u64) {
        (self.h0, self.h1) = ((self.h0.rotate_left(13) ^ a).wrapping_mul(K0), (self.h1.rotate_left(13) ^ b).wrapping_mul(K1));
        (self.h2, self.h3) = ((self.h2.rotate_left(13) ^ c).wrapping_mul(K2), (self.h3.rotate_left(13) ^ d).wrapping_mul(K3));
    }
    #[inline(always)] fn push_u64s(&mut self, q: &[u64; 16]) { self.fold4(q[0], q[1], q[2], q[3]); self.fold4(q[4], q[5], q[6], q[7]); self.fold4(q[8], q[9], q[10], q[11]); self.fold4(q[12], q[13], q[14], q[15]); }
    #[inline(always)] fn push(&mut self, inst: &Instance) { self.push_u64s(&inst_u64s(inst)); }
    #[inline(always)] const fn finish(self, len: usize) -> [u64; 2] {
        let len = len as u64;
        let (h0, h1) = (self.h0 ^ len, self.h1 ^ len.rotate_left(17));
        let (h2, h3) = (self.h2 ^ len.rotate_left(33), self.h3 ^ len.rotate_left(49));
        let lo = fmix64(wymix(h0 ^ K1, h1 ^ K2) ^ wymix(h2 ^ len, h3 ^ K3));
        let hi = fmix64(wymix(h1 ^ K3, h2 ^ K0) ^ wymix(h3 ^ len.rotate_left(29), h0 ^ K1));
        [lo, hi]
    }
}

#[cfg(test)] #[inline] fn chunk_digest(slice: &[Instance]) -> [u64; 2] {
    let (mut bounds, mut h, mut i) = (LocalBoundsAcc::new(), ChunkHasher::new(), 0);
    while i < slice.len() { let inst = &slice[i]; let (kind, _) = unpack_kind_spatial(inst.params[1]); i = if is_uniform_glyph_head(inst, kind) { consume_uniform_glyph_run(slice, i, &mut bounds, &mut h) } else { h.push(inst); i + 1 }; }
    h.finish(slice.len())
}

const FX_K: u64 = 0x517c_c1b7_2722_0a95;
const ORD_K: u64 = 0x9e37_79b9_7f4a_7c15;
const OPEN_EDGE: f32 = 1e6 - 1.0;
const LOCAL_COORD_LIMIT: f32 = 1.0e8;
const GLYPH_CLIP_LIMIT: f32 = LOCAL_COORD_LIMIT - 16.0;
const MAX_BG_INSPECT_INSTANCES: usize = 1024;

/// Deferred `f32` local-bounds accumulator with a single `floor`/`ceil` per chunk at finalize.
struct LocalBoundsAcc { min_x: f32, min_y: f32, max_x: f32, max_y: f32, unbounded: bool }

impl LocalBoundsAcc {
    #[inline(always)] const fn new() -> Self {
        Self { min_x: f32::INFINITY, min_y: f32::INFINITY, max_x: f32::NEG_INFINITY, max_y: f32::NEG_INFINITY, unbounded: false }
    }
    #[inline(always)] fn push_quad(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, clip: [f32; 4], pad: f32) {
        if !(x1 > x0 && y1 > y0 && clip[2] > clip[0] && clip[3] > clip[1]) {
            if [x0, y0, x1, y1].iter().chain(&clip).any(|v| v.is_nan()) { self.unbounded = true; }
            return;
        }
        let (lx0, ly0, lx1, ly1) = (x0.max(clip[0]) - pad, y0.max(clip[1]) - pad, x1.min(clip[2]) + pad, y1.min(clip[3]) + pad);
        if !(lx1 > lx0 && ly1 > ly0) { return; }
        if !(lx0 >= -LOCAL_COORD_LIMIT && lx1 <= LOCAL_COORD_LIMIT && ly0 >= -LOCAL_COORD_LIMIT && ly1 <= LOCAL_COORD_LIMIT) {
            self.unbounded = true; return;
        }
        (self.min_x, self.min_y, self.max_x, self.max_y) = (self.min_x.min(lx0), self.min_y.min(ly0), self.max_x.max(lx1), self.max_y.max(ly1));
    }
    #[inline(always)] fn push_damage_bounds(&mut self, inst: &Instance) {
        if let Some((x0, y0, x1, y1)) = inst.damage_quad_bounds() { self.push_quad(x0, y0, x1, y1, inst.clip, 1.0); }
        else if inst.clip.iter().any(|v| v.is_nan()) { self.unbounded = true; }
    }
    #[inline(always)] fn push_inst(&mut self, inst: &Instance, kind: Option<Kind>) {
        if self.unbounded { return; }
        match kind {
            None => self.unbounded = true,
            Some(Kind::Glyph) if inst.params[0] == 0.0 => {
                let [rx, ry, rw, rh] = inst.rect;
                self.push_quad(rx, ry, rx + rw, ry + rh, inst.clip, 1.0);
            }
            Some(Kind::Rect) => {
                let [rx, ry, rw, rh] = inst.rect;
                if is_flat_rect_fields(inst) && rx.trunc() == rx && ry.trunc() == ry && rw.trunc() == rw && rh.trunc() == rh {
                    let c = inst.clip;
                    let exact = (c[0].abs() >= OPEN_EDGE || c[0].trunc() == c[0]) && (c[1].abs() >= OPEN_EDGE || c[1].trunc() == c[1])
                        && (c[2].abs() >= OPEN_EDGE || c[2].trunc() == c[2]) && (c[3].abs() >= OPEN_EDGE || c[3].trunc() == c[3]);
                    self.push_quad(rx, ry, rx + rw, ry + rh, c, if exact { 0.0 } else { 1.0 });
                } else if !(inst.uv[2] < 0.0) {
                    let g = GROW_RECT_PAD + inst.params[2] * GROW_RECT_SOFT;
                    self.push_quad(rx - g, ry - g, rx + rw + g, ry + rh + g, inst.clip, 1.0);
                } else { self.push_damage_bounds(inst); }
            }
            Some(_) => self.push_damage_bounds(inst),
        }
    }
    #[cold] #[inline(never)] fn push_glyph_run_slow(&mut self, slice: &[Instance], clip: [f32; 4]) { for inst in slice { if self.unbounded { break; } let [rx, ry, rw, rh] = inst.rect; self.push_quad(rx, ry, rx + rw, ry + rh, clip, 1.0); } }
    #[inline(always)] fn finish(self) -> [i32; 4] {
        if self.unbounded { UNBOUNDED_LOCAL_BOUNDS }
        else if self.max_x > self.min_x && self.max_y > self.min_y {
            [self.min_x.floor() as i32, self.min_y.floor() as i32, self.max_x.ceil() as i32, self.max_y.ceil() as i32]
        } else { EMPTY_LOCAL_BOUNDS }
    }
}

#[inline(always)] fn inst_u64s(inst: &Instance) -> [u64; 16] { bytemuck::cast_ref::<Instance, [[u8; 8]; 16]>(inst).map(u64::from_le_bytes) }
#[inline(always)] fn same_glyph_template(t: &[u64; 16], q: &[u64; 16]) -> bool { ((t[2] ^ q[2]) | (t[3] ^ q[3]) | (t[4] ^ q[4]) | (t[5] ^ q[5]) | (t[6] ^ q[6]) | (t[7] ^ q[7]) | (t[8] ^ q[8]) | (t[11] ^ q[11]) | (t[12] ^ q[12]) | (t[13] ^ q[13]) | (t[14] ^ q[14]) | (t[15] ^ q[15])) == 0 }
#[inline(always)] fn is_uniform_glyph_head(inst: &Instance, kind: Option<Kind>) -> bool { let [c0, c1, c2, c3] = inst.clip; kind == Some(Kind::Glyph) && (inst.params[0].to_bits() << 1) == 0 && c2 > c0 && c3 > c1 && c0 >= -GLYPH_CLIP_LIMIT && c1 >= -GLYPH_CLIP_LIMIT && c2 <= GLYPH_CLIP_LIMIT && c3 <= GLYPH_CLIP_LIMIT }
#[inline(always)] fn consume_uniform_glyph_run(instances: &[Instance], run_start: usize, bounds: &mut LocalBoundsAcc, hasher: &mut ChunkHasher) -> usize {
    let first = &instances[run_start]; let (t, clip) = (inst_u64s(first), first.clip);
    let ([c0, c1, c2, c3], [rx0, ry0, rw0, rh0]) = (clip, first.rect); let (x10, y10) = (rx0 + rw0, ry0 + rh0);
    let Some((mut cur, mut q)) = instances.get(run_start + 1).map(|s| (s, inst_u64s(s))).filter(|(_, q)| same_glyph_template(&t, q)) else {
        if !bounds.unbounded { bounds.push_quad(rx0, ry0, x10, y10, clip, 1.0); } hasher.push_u64s(&t); return run_start + 1;
    };
    hasher.fold4(GLYPH_RUN_TAG, GLYPH_RUN_TAG.rotate_left(16), GLYPH_RUN_TAG.rotate_left(32), GLYPH_RUN_TAG.rotate_left(48)); hasher.push_u64s(&t);
    let (mut min_x, mut min_y, mut max_x, mut max_y, mut end) = (rx0, ry0, x10, y10, run_start + 1);
    let mut all_ok = (x10 > rx0) & (y10 > ry0) & (rx0 >= c0) & (x10 <= c2) & (ry0 >= c1) & (y10 <= c3);
    loop {
        hasher.fold4(q[0], q[1], q[9], q[10]);
        let [rx, ry, rw, rh] = cur.rect; let (x1, y1) = (rx + rw, ry + rh);
        (min_x, min_y, max_x, max_y) = (if rx < min_x { rx } else { min_x }, if ry < min_y { ry } else { min_y }, if x1 > max_x { x1 } else { max_x }, if y1 > max_y { y1 } else { max_y });
        all_ok &= (x1 > rx) & (y1 > ry) & (rx >= c0) & (x1 <= c2) & (ry >= c1) & (y1 <= c3);
        end += 1; let Some(next) = instances.get(end) else { break; }; let nq = inst_u64s(next);
        if !same_glyph_template(&t, &nq) { break; } (cur, q) = (next, nq);
    }
    let run_len = (end - run_start) as u64; hasher.fold4(GLYPH_RUN_END_TAG, run_len, run_len.rotate_left(21), run_len.rotate_left(42));
    if !bounds.unbounded { if all_ok { (bounds.min_x, bounds.min_y, bounds.max_x, bounds.max_y) = (bounds.min_x.min(min_x - 1.0), bounds.min_y.min(min_y - 1.0), bounds.max_x.max(max_x + 1.0), bounds.max_y.max(max_y + 1.0)); } else { bounds.push_glyph_run_slow(&instances[run_start..end], clip); } }
    end
}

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

#[inline] fn abort_draw_chunks(sp: &mut SpatialTree, mut prev: Vec<PrevDrawChunk>, mut next_prev: Vec<PrevDrawChunk>, has_layer: bool) {
    sp.draw_chunks.clear(); prev.clear(); next_prev.clear();
    (sp.draw_chunks_stamp, sp.has_layer_effects_in_chunks, sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = ((0, 0, 0, 0), has_layer, prev, next_prev);
}
#[inline] fn find_prev_revision(prev: &[PrevDrawChunk], ci: usize, chunk_id: u64, sid: u16, len: usize, digest: [u64; 2]) -> Option<u64> {
    let matches = |p: &&PrevDrawChunk| p.chunk_id == chunk_id && p.spatial_id == sid && p.len == len && p.digest == digest;
    prev.get(ci).filter(matches).or_else(|| prev.iter().find(matches)).map(|p| p.revision)
}
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline] fn active_clean_spans<'a>(sp: &SpatialTree, keep: Option<&'a PaintKeep>, prev_stamp: (u64, u64, u64, usize)) -> &'a [(u32, u32, u32)] {
    if prev_stamp == (0, 0, 0, 0) || sp.retry_count != 0 { return &[]; }
    match keep {
        Some(k) if !k.swapped_from_bank && k.recording && !k.off_once && k.prev_instances_stamp == prev_stamp && !k.clean_inst_spans.is_empty() => &k.clean_inst_spans,
        _ => &[],
    }
}
#[inline] fn try_skip_verbatim_chunk<'a>(instances: &[Instance], prev: &'a [PrevDrawChunk], clean_spans: &[(u32, u32, u32)], span_cursor: &mut usize, ci: usize, start: usize, sid: u16) -> Option<&'a PrevDrawChunk> {
    if prev.is_empty() { return None; }
    while *span_cursor < clean_spans.len() && (clean_spans[*span_cursor].0 as usize) + (clean_spans[*span_cursor].2 as usize) <= start { *span_cursor += 1; }
    let &(sd, ss, sl) = clean_spans.get(*span_cursor)?;
    let (sd, ss, sl) = (sd as usize, ss as usize, sl as usize);
    if sd > start { return None; }
    let (src, avail) = (ss + (start - sd), sl - (start - sd));
    if src == usize::MAX { return None; }
    let p = prev.get(ci).filter(|p| p.start == src).or_else(|| prev.iter().find(|p| p.start == src))?;
    if p.len == 0 || p.len == usize::MAX || p.len > avail || p.spatial_id != sid || p.len > instances.len() - start { return None; }
    if start + p.len < instances.len() && unpack_kind_spatial(instances[start + p.len].params[1]).1 == sid { return None; }
    Some(p)
}

fn rebuild_spatial_draw_chunks_inner(
    instances: &[Instance],
    sp: &mut SpatialTree,
    stamp: (u64, u64, u64, usize),
    clean_spans: &[(u32, u32, u32)],
    #[cfg_attr(not(debug_assertions), allow(unused_variables))] prev_keep_insts: Option<&[Instance]>,
) {
    let mut prev = std::mem::take(&mut sp.prev_draw_chunks);
    let mut next_prev = std::mem::take(&mut sp.prev_draw_chunks_scratch);
    next_prev.clear();
    sp.draw_chunks.clear();
    let mut ordinals = [0u32; MAX_SPATIAL_NODES];
    let (mut span_cursor, mut start) = (0usize, 0usize);

    while start < instances.len() {
        let first = &instances[start];
        let (first_kind, sid) = unpack_kind_spatial(first.params[1]);
        if is_chunk_ineligible_kind(first_kind) { abort_draw_chunks(sp, prev, next_prev, true); return; }
        let sid_idx = usize::from(sid);
        if sid_idx >= sp.entries.len() || sid_idx >= MAX_SPATIAL_NODES { abort_draw_chunks(sp, prev, next_prev, false); return; }

        let (owner_node_id, kind) = if sid == 0 { (0u64, 0u8) } else { let e = &sp.entries[sid_idx]; (e.node_id.0, e.kind as u8) };
        let ord = ordinals[sid_idx];
        ordinals[sid_idx] = ord.saturating_add(1);
        let mut chunk_id = chunk_id_for(owner_node_id, kind, ord);
        while sp.draw_chunks.iter().any(|c| c.chunk_id == chunk_id) {
            chunk_id = chunk_id.wrapping_add(1).max(1);
        }

        let ci = sp.draw_chunks.len();
        let (end, local_bounds, digest, matched_rev) = if !clean_spans.is_empty()
            && let Some(p) = try_skip_verbatim_chunk(instances, &prev, clean_spans, &mut span_cursor, ci, start, sid)
        {
            let next = start + p.len;
            #[cfg(debug_assertions)]
            if let Some(prev_insts) = prev_keep_insts {
                debug_assert_eq!(bytemuck::cast_slice::<Instance, u8>(&instances[start..next]), bytemuck::cast_slice::<Instance, u8>(&prev_insts[p.start..p.start + p.len]), "spatial draw chunk verbatim-copy span diverged at dst={start} src={} len={}", p.start, p.len);
            }
            let rev = if p.chunk_id == chunk_id { Some(p.revision) } else { find_prev_revision(&prev, ci, chunk_id, sid, p.len, p.digest) };
            (next, p.local_bounds, p.digest, rev)
        } else {
            let (mut bounds, mut hasher, mut end, mut cur_kind) = (LocalBoundsAcc::new(), ChunkHasher::new(), start, first_kind);
            loop {
                let inst = &instances[end];
                end = if is_uniform_glyph_head(inst, cur_kind) { consume_uniform_glyph_run(instances, end, &mut bounds, &mut hasher) }
                else { bounds.push_inst(inst, cur_kind); hasher.push(inst); end + 1 };
                if end >= instances.len() { break; }
                let (inst_kind, inst_sid) = unpack_kind_spatial(instances[end].params[1]);
                if is_chunk_ineligible_kind(inst_kind) { abort_draw_chunks(sp, prev, next_prev, true); return; }
                if inst_sid != sid { break; }
                cur_kind = inst_kind;
            }
            let len = end - start;
            let digest = hasher.finish(len);
            (end, bounds.finish(), digest, find_prev_revision(&prev, ci, chunk_id, sid, len, digest))
        };

        let len = end - start;
        let revision = matched_rev.unwrap_or_else(|| { sp.next_chunk_rev = sp.next_chunk_rev.wrapping_add(1).max(1); sp.next_chunk_rev });
        sp.draw_chunks.push(DrawChunk { chunk_id, revision, spatial_id: sid, range: start..end, local_bounds });
        next_prev.push(PrevDrawChunk { chunk_id, revision, spatial_id: sid, start, len, digest, local_bounds });
        start = end;
    }

    // Keep prior chunks staged in `prev_draw_chunks_scratch` until `finish_spatial_frame` emits damage hints.
    (sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = (next_prev, prev);
    sp.scroll_bg_safe_mask = compute_scroll_bg_safe_mask(instances, &sp.draw_chunks, &sp.entries, &sp.nodes, sp.frame_vp);
    sp.draw_chunks_stamp = stamp;
    sp.has_layer_effects_in_chunks = false;
}

/// Rebuilds `rt.paint.spatial`'s ordered [`DrawChunk`] table from `rt.instances` and the active
/// `SpatialTree` entries, or clears it (failing closed to flat `prepare_ui`) when the frame is
/// ineligible (layers, effects, backdrop blurs, native surfaces, snapshots, or out-of-range
/// `spatial_id`s).
#[doc(hidden)]
pub fn rebuild_spatial_draw_chunks(rt: &mut RuntimeCore) {
    let stamp = rt.instances_digest_key();
    let eligible_frame = rt.paint.spatial.is_active() && !rt.instances.is_empty() && !rt.paint.is_snapshot()
        && !rt.paint.is_masked_snapshot_pass() && rt.surfaces.is_empty() && rt.paint.element_shaders.is_empty()
        && rt.paint.layer_masks.is_empty() && rt.paint.layer_motion_blurs.is_empty()
        && rt.paint.layer_scroll_fade_blurs.is_empty() && rt.paint.layer_drop_shadows.is_empty()
        && rt.paint.backdrop_filters.is_empty() && rt.paint.effect_backdrops.is_empty();
    if !eligible_frame {
        rt.paint.spatial.clear_draw_chunks(true);
        #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
        if let Some(k) = rt.paint.keep.get_mut() { k.clear_clean_inst_spans(); }
        return;
    }

    let instances = &rt.instances;
    let sp = &mut rt.paint.spatial;
    let prev_chunks_stamp = std::mem::take(&mut sp.prev_draw_chunks_stamp);
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    let keep = rt.paint.keep.get();
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    let clean_spans = active_clean_spans(sp, keep, prev_chunks_stamp);
    #[cfg(all(debug_assertions, any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    let prev_keep_insts = if clean_spans.is_empty() { None } else { keep.map(|k| k.instances.as_slice()) };
    #[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
    let clean_spans: &[(u32, u32, u32)] = { let _ = prev_chunks_stamp; &[] };
    #[cfg(not(all(debug_assertions, any(feature = "retained-paint", any(test, feature = "test-helpers")))))]
    let prev_keep_insts: Option<&[Instance]> = None;

    rebuild_spatial_draw_chunks_inner(instances, sp, stamp, clean_spans, prev_keep_insts);
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    if let Some(k) = rt.paint.keep.get_mut() { k.clean_inst_spans.clear(); }
}

#[inline(always)] fn is_flat_rect_base(inst: &Instance) -> bool { inst.kind() == Some(Kind::Rect) && is_flat_rect_fields(inst) }
#[inline(always)] fn is_flat_rect_fields(inst: &Instance) -> bool {
    inst.fade == [0; 4] && inst.params[0] == 0.0 && inst.params[2] == 0.0 && inst.radii == [0.0; 4]
        && inst.border == [0.0; 4] && inst.uv == [0.0; 4] && inst.rect.iter().all(|v| v.is_finite())
        && inst.rect[2] > 0.0 && inst.rect[3] > 0.0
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
                    prev.start = usize::MAX;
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
#[path = "chunks_tests.rs"]
mod tests;
