use std::ops::Range;

use rune_staging::{Staging, Stats};

use super::{WriteInstancesOutcome, push_dirty_bytes};
use crate::upload::{Baseline, block_hash, prefix, write_patched_slots};
use crate::{Instance, Renderer, draw};

#[inline]
fn slot_in_ranges(ranges: &[Range<u32>], slot: u32) -> bool {
    ranges
        .binary_search_by(|r| {
            if r.end <= slot {
                std::cmp::Ordering::Less
            } else if r.start > slot {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

impl Renderer {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_patched_instances(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        instances: &[Instance],
        paint: u64,
        patched: &[u32],
        is_ui: bool,
        allow_compact: bool,
        before_staging: Option<Stats>,
    ) -> WriteInstancesOutcome {
        let (occ_valid, was_batched) = (self.uploads.occlusion.is_valid(), self.uploads.batched);
        let layer_scopes = self.layers.top_scopes_for(instances.len());
        let has_layer_scopes = layer_scopes.is_some();
        let compact_allowed = allow_compact && self.compact_glyphs_allowed();
        let touches_compact = {
            let held_slice = self.uploads.shadow_instances().unwrap_or(&[]);
            match self.compact_glyphs.active() {
                Some(cg) => {
                    !self.compact_synced_for(allow_compact)
                        || patched.iter().any(|&slot| {
                            let i = slot as usize;
                            slot_in_ranges(&cg.wide_skipped, slot)
                                || instances
                                    .get(i)
                                    .is_some_and(draw::compact_glyph::affects_compact_plan)
                                || held_slice
                                    .get(i)
                                    .is_some_and(draw::compact_glyph::affects_compact_plan)
                        })
                }
                None => {
                    compact_allowed
                        && patched.iter().any(|&slot| {
                            let i = slot as usize;
                            instances
                                .get(i)
                                .is_some_and(draw::compact_glyph::affects_compact_plan)
                                || held_slice
                                    .get(i)
                                    .is_some_and(draw::compact_glyph::affects_compact_plan)
                        })
                }
            }
        };
        let prev_len = instances.len();
        let prev_scratch_caps = (
            self.uploads.promoted.capacity(),
            self.uploads.dirty_spans.capacity(),
        );
        let mut dirty_spans = std::mem::take(&mut self.uploads.dirty_spans);
        dirty_spans.clear();
        let diff = {
            let Baseline::Shadow {
                instances: held,
                #[cfg(not(target_arch = "wasm32"))]
                last_used,
                ..
            } = &mut self.uploads.baseline
            else {
                unreachable!()
            };
            #[cfg(not(target_arch = "wasm32"))]
            {
                *last_used = rune_core::time::now();
            }
            if touches_compact {
                block_hash::write_patched_slots_with(
                    held,
                    &mut self.uploads.promoted,
                    instances,
                    patched,
                    occ_valid,
                    layer_scopes,
                    |off, bytes| push_dirty_bytes(&mut dirty_spans, off, bytes.len()),
                )
            } else {
                write_patched_slots(
                    self.instances.buffer(),
                    held,
                    &mut self.uploads.promoted,
                    staging,
                    instances,
                    patched,
                    occ_valid,
                    layer_scopes,
                )
            }
        };
        self.uploads.patched = true;
        let installed_proof = if is_ui {
            self.uploads
                .shadow_stamp
                .map(|prev| prefix::UploadPrefixProof {
                    base_paint: paint,
                    base_stream_gen: prev.stream_gen,
                    base_len: prev_len,
                    next_stream_gen: prefix::next_patched_stream_gen(),
                    prefix_len: 0,
                    prefix_has_layers: false,
                    scale_bits: prev.scale_bits,
                    paint_vp_bits: prev.paint_vp_bits,
                    text_emit_key: prev.text_emit_key,
                    proof_compared_instances: 0,
                    strict_verify: false,
                })
        } else {
            None
        };
        let (compact_glyphs, compact_style_bytes) = if touches_compact
            && (!dirty_spans.is_empty() || !self.compact_synced_for(allow_compact))
        {
            let first_dirty = if self.compact_synced_for(allow_compact) {
                diff.first_changed.unwrap_or(instances.len())
            } else {
                0
            };
            self.sync_compact_and_flush_wide(
                device,
                staging,
                instances,
                &dirty_spans,
                allow_compact,
                first_dirty,
            )
        } else {
            (0, 0)
        };
        dirty_spans.clear();
        self.uploads.dirty_spans = dirty_spans;
        self.uploads.record_patched_upload_stats(
            diff.uploaded_spans,
            diff.uploaded_instances,
            patched.len() as u64,
        );
        self.uploads.batched &= !diff.rebatch;
        if diff.invalidate_occlusion {
            self.uploads.occlusion.invalidate();
        }
        if (
            self.uploads.promoted.capacity(),
            self.uploads.dirty_spans.capacity(),
        ) != prev_scratch_caps
        {
            self.uploads.sync_gauge();
        }
        if let Some(before) = before_staging {
            self.uploads.glyph_pack.record_upload(
                before,
                staging.stats(),
                instances,
                diff.uploaded_spans,
                diff.uploaded_instances,
                self.uploads.baseline.heap_bytes() as u64,
                self.instances.buffer().size(),
                compact_glyphs,
                compact_style_bytes,
            );
        }
        let batch_resume = (was_batched && diff.rebatch)
            .then_some(diff.first_changed)
            .flatten()
            .filter(|&fc| fc > 0)
            .map(|fc| (fc, prev_len));
        WriteInstancesOutcome {
            matched_ui: true,
            layers_touched: diff.layers_touched,
            same_layer_structure: was_batched
                && !diff.layer_structure_changed
                && has_layer_scopes,
            installed_proof,
            batch_resume,
        }
    }
}
