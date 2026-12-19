//! Contiguous content-local draw chunk partitioning for `Renderer::prepare_chunks`.
//!
//! Runs at the end of a full spatial `build()` pass (never on `try_spatial_pure_scroll` frames,
//! which keep the prior chunks and revisions untouched with zero hashing or copying). Slices
//! `RuntimeCore::instances` into maximal contiguous `spatial_id` runs keyed by stable
//! `(owner_node_id, is_sticky, sub_ordinal)` IDs and preserves each unchanged chunk's monotonic
//! revision using its BLAKE3 content digest so unchanged scrollports stay resident on the GPU
//! while sibling chrome edits upload only their own dirty slice.

#![forbid(unsafe_code)]

use rune_paint::{Kind, MAX_SPATIAL_NODES};
use rune_runtime::runtime::RuntimeCore;
use rune_runtime::runtime::paint::spatial::{DrawChunk, PrevDrawChunk};

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;

const FX_K: u64 = 0x517c_c1b7_2722_0a95;
const ORD_K: u64 = 0x9e37_79b9_7f4a_7c15;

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
        });
        next_prev.push(PrevDrawChunk {
            chunk_id,
            revision,
            spatial_id: sid,
            len,
            digest,
        });
        start = end;
    }

    prev.clear();
    (sp.prev_draw_chunks, sp.prev_draw_chunks_scratch) = (next_prev, prev);
    sp.draw_chunks_stamp = stamp;
    sp.has_layer_effects_in_chunks = false;
}
