//! Contiguous content-local draw chunk partitioning for `Renderer::prepare_chunks`.
//!
//! Runs at the end of a full spatial `build()` pass (never on `try_spatial_pure_scroll` frames,
//! which keep the prior chunks and revisions untouched with zero hashing or copying). Slices
//! `RuntimeCore::instances` into maximal contiguous `spatial_id` runs keyed by stable
//! `(owner_node_id, is_sticky, sub_ordinal)` IDs and preserves each unchanged chunk's monotonic
//! revision using its BLAKE3 content digest so unchanged scrollports stay resident on the GPU
//! while sibling chrome edits upload only their own dirty slice.

#![forbid(unsafe_code)]

use rune_paint::{Instance, Kind, MAX_SPATIAL_NODES, SpatialNode};
use rune_runtime::runtime::RuntimeCore;
use rune_runtime::runtime::paint::damage_emit::{
    EMPTY_LOCAL_BOUNDS, UNBOUNDED_LOCAL_BOUNDS, bg_safe_set, exact_int_clip,
    try_chunk_world_rect, union_local_bounds, union_local_bounds_exact, vp_to_size,
};
use rune_runtime::runtime::paint::spatial::{DrawChunk, PrevDrawChunk, SpatialEntry};

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

const FX_K: u64 = 0x517c_c1b7_2722_0a95;
const ORD_K: u64 = 0x9e37_79b9_7f4a_7c15;
const OPEN_EDGE: f32 = 1e6 - 1.0;
const MAX_BG_INSPECT_INSTANCES: usize = 1024;

#[inline]
const fn chunk_id_for(owner_node_id: u64, is_sticky: bool, ordinal: u32) -> u64 {
    let owner = owner_node_id.wrapping_mul(FX_K) ^ (is_sticky as u64);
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
        rt.paint.spatial.clear_draw_chunks(false);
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
        if matches!(
            first.kind(),
            Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
        ) {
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
            if matches!(
                inst.kind(),
                Some(Kind::Layer | Kind::LayerEnd | Kind::BackdropBlur | Kind::Effect)
            ) {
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

        let (owner_node_id, is_sticky) = if sid == 0 {
            (0u64, false)
        } else {
            let e = &sp.entries[sid_idx];
            (e.node_id.0, e.is_sticky)
        };
        let ord = ordinals[sid_idx];
        ordinals[sid_idx] = ord.saturating_add(1);
        let mut chunk_id = chunk_id_for(owner_node_id, is_sticky, ord);
        while sp.draw_chunks.iter().any(|c| c.chunk_id == chunk_id) {
            chunk_id = chunk_id.wrapping_add(1).max(1);
        }

        let slice = &instances[start..end];
        let digest = *rune_core::blake3::hash(bytemuck::cast_slice(slice)).as_bytes();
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
        if entries[sid].is_sticky || entries[sid].parent != 0 {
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
                    .is_some_and(|e| e.is_sticky && e.parent == sid_u16);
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
