//! Post-diff `Baseline::Hashes` finalization (compact-glyph gating and empty-occlusion
//! preservation) and flag-driven lazy FX hook registration for direct `prepare*` calls.

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::draw::compact_glyph;
use crate::upload::image_fast::SpanImageScan;
use crate::upload::{block_hash, occlude};
use crate::{Instance, Kind, Renderer};

/// Decides which lazy `(layer_shader_effects, backdrop_blur)` hooks a direct `prepare*` call must
/// register on the current frame.
#[inline]
pub(in crate::upload) const fn direct_prepare_hooks_to_register(
    need_layers: bool,
    need_bb: bool,
    has_layer: bool,
    has_bb: bool,
    has_blur_cohort: bool,
) -> (bool, bool) {
    (
        need_layers && (has_layer || has_blur_cohort),
        need_bb && has_bb,
    )
}

/// Resolves `(has_layer, has_backdrop_blur)` for direct `prepare*` hook registration from cached
/// per-block `frame_flags` (or already-built batch metadata when on `Baseline::Shadow`).
#[inline]
pub(in crate::upload) fn resolve_direct_prepare_hook_presence(
    frame_flags: Option<u8>,
    has_layers: bool,
    effects: &[(u32, Instance)],
    need_bb: bool,
) -> (bool, bool) {
    match frame_flags {
        Some(flags) => (
            (flags & block_hash::BLOCK_FLAG_LAYER) != 0,
            (flags & block_hash::BLOCK_FLAG_BACKDROP_BLUR) != 0,
        ),
        None => (
            has_layers,
            need_bb
                && effects
                    .iter()
                    .any(|(_, e)| e.kind() == Some(Kind::BackdropBlur)),
        ),
    }
}

/// Computes compact-glyph sync intent and preserves a valid, empty, occluder-free occlusion map
/// using the per-block `frame_flags` collected during a `Baseline::Hashes` diff.
#[allow(clippy::too_many_arguments)]
#[inline]
pub(in crate::upload) fn finalize_hash_diff(
    occlusion: &occlude::Occlusion,
    instances: &[Instance],
    prev_len: usize,
    frame_flags: u8,
    dirty_spans: &[(Range<usize>, SpanImageScan)],
    has_prev_compact: bool,
    compact_synced: bool,
    compact_allowed: bool,
    outcome: &mut block_hash::DiffOutcome,
) -> (bool, usize, bool) {
    let maybe_compact = has_prev_compact
        || !compact_synced
        || (compact_allowed
            && (frame_flags & block_hash::BLOCK_FLAG_COMPACT_GLYPH) != 0
            && compact_glyph::has_compact_glyph_candidate(instances));
    let mut needs_compact_sync = false;
    let mut compact_first_dirty = 0usize;
    if maybe_compact {
        needs_compact_sync = !dirty_spans.is_empty()
            || prev_len != instances.len()
            || (instances.is_empty() && has_prev_compact)
            || !compact_synced;
        if needs_compact_sync && compact_synced {
            let shared_len = prev_len.min(instances.len());
            compact_first_dirty = dirty_spans
                .first()
                .map_or(shared_len, |(span, _)| span.start.min(shared_len));
        }
    }
    let keep_empty_occ = outcome.invalidate_occlusion
        && (frame_flags & block_hash::BLOCK_FLAG_MAY_OCCLUDE) == 0
        && instances.len() < occlude::VISIBLE as usize
        && occlusion.can_keep_unoccluded_empty(prev_len);
    if keep_empty_occ {
        outcome.invalidate_occlusion = false;
    }
    (needs_compact_sync, compact_first_dirty, keep_empty_occ)
}

impl Renderer {
    #[inline]
    pub(in crate::upload) fn apply_direct_prepare_hooks(
        &self,
        need_layers: bool,
        need_bb: bool,
        has_layer: bool,
        has_bb: bool,
    ) {
        let (reg_layers, reg_bb) = direct_prepare_hooks_to_register(
            need_layers,
            need_bb,
            has_layer,
            has_bb,
            !self.layers.blur_cohort().is_empty(),
        );
        if reg_layers {
            crate::layers_core::fx_hooks::register_layer_shader_effects();
        }
        if reg_bb {
            crate::layers_core::fx_hooks::register_backdrop_blur();
        }
    }

    /// Registers lazy render hooks on demand using cached per-block `frame_flags` (or already-built
    /// batch metadata on `Baseline::Shadow`) so direct `prepare*` skips rescanning `instances`.
    pub(in crate::upload) fn register_direct_prepare_hooks_from_frame(
        &self,
        frame_flags: Option<u8>,
    ) {
        let need_layers = !crate::layers_core::fx_hooks::layer_shader_effects_active();
        let need_bb = !crate::layers_core::fx_hooks::backdrop_blur_active();
        if need_layers || need_bb {
            let (has_layer, has_bb) = resolve_direct_prepare_hook_presence(
                frame_flags,
                self.uploads.has_layers,
                &self.effects,
                need_bb,
            );
            self.apply_direct_prepare_hooks(need_layers, need_bb, has_layer, has_bb);
        }
        if !self.layers.pending_shaders.is_empty() && crate::element_shader::hooks::get().is_none()
        {
            crate::element_shader::register_element_shader_render();
        }
    }
}
