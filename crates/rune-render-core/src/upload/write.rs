//! UI instance-buffer diffing, verified prefix-skip validation dispatch, `24 B` compact
//! gray-glyph upload coordination, and baseline resets.

use std::sync::atomic::Ordering;

use rune_staging::Staging;

use super::image_fast::SpanImageScan;
use super::*;

mod env;
mod flush;
mod globals;
pub(super) mod hash;
pub(super) mod spans;

pub(crate) use globals::{FALLBACK_UNINITIALIZED, ZERO_PROJECTION, globals_fallback_offset};
#[cfg(test)]
use globals::{GlobalsWritePlan, plan_globals_write};

use flush::{WideWriteStats, stage_wide};
use hash::finalize_hash_diff;
use spans::{push_dirty_bytes, slot_in_ranges};

pub(super) struct WriteInstancesOutcome {
    pub(super) matched_ui: bool,
    pub(super) layers_touched: bool,
    pub(super) same_layer_structure: bool,
    pub(super) uploaded_any: bool,
    pub(super) first_changed: Option<usize>,
    pub(super) installed_proof: Option<prefix::UploadPrefixProof>,
    pub(super) batch_resume: Option<(usize, usize)>,
    /// Bitwise OR of per-block `BLOCK_FLAG_*` bits when diffed through `Baseline::Hashes`.
    pub(super) frame_flags: Option<u8>,
}

impl Uploads {
    /// Returns `false` when `proof` is a synchronized bit-63 loop proof whose `base_stream_gen`
    /// does not match the currently installed `shadow_stamp.stream_gen` (an intervening loop step
    /// missed presentation, so `patched` may omit slots mutated on the dropped frame).
    #[inline]
    pub(crate) fn patched_loop_stream_matches(
        &self,
        proof: Option<&prefix::UploadPrefixProof>,
    ) -> bool {
        let Some(p) = proof.filter(|p| (p.next_stream_gen & (1u64 << 63)) != 0) else {
            return true;
        };
        self.shadow_stamp
            .is_some_and(|stamp| p.base_stream_gen != 0 && stamp.stream_gen == p.base_stream_gen)
    }
}

/// Returns `true` when `patched` preserves a valid, empty, same-length occlusion map that has no
/// prior occluders (`i > 0`) or occlusion-disabling layers. Must run before `held` is mutated.
#[inline]
fn patched_preserves_empty_occlusion(
    occlusion: &occlude::Occlusion,
    held: &[Instance],
    instances: &[Instance],
    patched: &[u32],
) -> bool {
    held.len() == instances.len()
        && occlusion.can_keep_unoccluded_empty(instances.len())
        && patched.iter().all(|&slot| {
            let i = slot as usize;
            held.get(i).zip(instances.get(i)).is_some_and(|(old, new)| {
                occlude::patched_slot_preserves_unoccluded_empty(i, old, new)
            })
        })
}

impl Renderer {
    #[inline]
    fn invalidate_occlusion_tracked(
        &mut self,
        occ_valid: bool,
        prev_len: usize,
        new_len: usize,
        tracked: block_hash::ConsumerFirstDirty,
    ) {
        if occ_valid {
            match tracked.first_occ_changed {
                Some(0) => {
                    let after = tracked.first_occ_changed_after_zero.unwrap_or(new_len).min(prev_len);
                    self.uploads.occlusion.invalidate_slot0_and_from(after);
                }
                Some(fc) => self.uploads.occlusion.invalidate_from(fc),
                None => self.uploads.occlusion.invalidate(),
            }
        } else {
            self.uploads.occlusion.invalidate();
        }
    }

    /// Writes the spans of instances that differ from what the buffer holds, comparing a block
    /// at a time. Spans less than a block apart merge, so a scroll writes one span and a frame
    /// where a few instances move writes only those. Root-level contiguous eligible gray-glyph
    /// runs (`>= MIN_COMPACT_GLYPH_RUN`) route through the `24 B` compact GPU stream and are
    /// omitted from wide `128 B` uploads. A span whose `params` changed asks `prepare` to batch
    /// again.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn write_instances(
        &mut self,
        device: &rune_gpu::Device,
        staging: &Staging,
        instances: &[Instance],
        is_ui: bool,
        prefix_env: Option<&prefix::PrefixEnv>,
        allow_compact: bool,
    ) -> WriteInstancesOutcome {
        self.maybe_trim_unfocused_resources();
        let id = (instances.as_ptr().addr(), instances.len());
        let next = self
            .uploads
            .next
            .take()
            .filter(|(_, _, expected)| *expected == id);
        let next_prefix = self
            .uploads
            .next_prefix
            .take()
            .filter(|(_, expected)| *expected == id)
            .map(|(p, _)| p);
        let matched_ui = next.is_some();
        let keep_ui_shadow = is_ui || matched_ui;
        let before_staging = self
            .uploads
            .glyph_pack
            .is_enabled()
            .then(|| staging.stats());
        let track_pack = before_staging.is_some();
        let mut wide_writes = WideWriteStats::default();
        self.uploads.patched = false;
        let (occ_valid, was_batched) = (self.uploads.occlusion.is_valid(), self.uploads.batched);
        let layer_scopes = self.layers.top_scopes_for(instances.len());
        let has_layer_scopes = layer_scopes.is_some();
        let compact_allowed = allow_compact && self.compact_glyphs_allowed();
        let can_flatten =
            flat_layers::can_flatten_layers(matches!(self.uber, variant::Uber::FlatCore));
        let was_flat = self.uploads.flat_layers_active;
        let shadow_baseline_marker_free = !was_flat
            && was_batched
            && !self.uploads.has_layers
            && self.layers.plan_is_empty()
            && self.count as usize == instances.len();

        if !was_flat
            && let Some((paint, true, _)) = &next
            && self
                .uploads
                .patched_loop_stream_matches(next_prefix.as_ref())
            && matches!(
                &self.uploads.baseline,
                Baseline::Shadow { instances: held, held_paint, .. }
                    if *held_paint == Some(*paint) && instances.len() == held.len()
            )
            && (!can_flatten
                || (shadow_baseline_marker_free
                    && !flat_layers::patched_has_layer_marker(
                        instances,
                        &self.uploads.next_patched,
                    )))
        {
            let mut patched = std::mem::take(&mut self.uploads.next_patched);
            let touches_compact = !self.compact_synced_for(allow_compact) || {
                let held_slice = self.uploads.shadow_instances().unwrap_or(&[]);
                let active_skipped = self.compact_glyphs.active().map(|cg| cg.wide_skipped.as_slice());
                (active_skipped.is_some() || compact_allowed)
                    && patched.iter().any(|&slot| {
                        let i = slot as usize;
                        active_skipped.is_some_and(|ws| slot_in_ranges(ws, slot))
                            || instances.get(i).is_some_and(draw::compact_glyph::affects_compact_plan)
                            || held_slice.get(i).is_some_and(draw::compact_glyph::affects_compact_plan)
                    })
            };
            let prev_len = instances.len();
            let prev_scratch_caps = (
                self.uploads.promoted.capacity(),
                self.uploads.dirty_spans.capacity(),
            );
            let mut dirty_spans = std::mem::take(&mut self.uploads.dirty_spans);
            dirty_spans.clear();
            let mut tracked = block_hash::ConsumerFirstDirty::new(occ_valid, prev_len, prev_len);
            let (keep_empty_occ, diff) = {
                let Baseline::Shadow {
                    instances: held,
                    last_used,
                    ..
                } = &mut self.uploads.baseline
                else {
                    unreachable!()
                };
                *last_used = rune_core::time::now();
                let keep_empty_occ = patched_preserves_empty_occlusion(
                    &self.uploads.occlusion,
                    held.as_slice(),
                    instances,
                    &patched,
                );
                let diff = if touches_compact {
                    block_hash::write_patched_slots_tracked(
                        held,
                        &mut self.uploads.promoted,
                        instances,
                        &patched,
                        occ_valid,
                        layer_scopes,
                        &mut tracked,
                        |off, bytes| push_dirty_bytes(&mut dirty_spans, off, bytes.len()),
                    )
                } else {
                    let inst_buf = self.instances.buffer();
                    let mut batch = staging.write_batch();
                    block_hash::write_patched_slots_tracked(
                        held, &mut self.uploads.promoted, instances, &patched, occ_valid, layer_scopes,
                        &mut tracked,
                        |off, bytes| stage_wide(&mut batch, inst_buf, &mut wide_writes, track_pack, off, bytes),
                    )
                };
                (keep_empty_occ, diff)
            };
            self.uploads.patched = true;
            let installed_proof = if is_ui {
                self.uploads.shadow_stamp.map(|prev| {
                    let synced_gen = next_prefix.as_ref().and_then(|p| {
                        let valid_patched_gen = (p.next_stream_gen & (1u64 << 63)) != 0
                            && p.next_stream_gen != prev.stream_gen
                            && p.base_stream_gen == prev.stream_gen
                            && p.base_paint == *paint
                            && p.base_len == prev_len
                            && p.prefix_len == 0
                            && p.suffix_len == 0
                            && p.span_count == 0
                            && p.scale_bits == prev.scale_bits
                            && p.paint_vp_bits == prev.paint_vp_bits
                            && p.text_emit_key == prev.text_emit_key;
                        valid_patched_gen.then_some(p.next_stream_gen)
                    });
                    let next_stream_gen = synced_gen.unwrap_or_else(|| {
                        if patched.is_empty() && diff.uploaded_instances == 0 {
                            prev.stream_gen
                        } else {
                            prefix::next_patched_stream_gen()
                        }
                    });
                    prefix::UploadPrefixProof {
                        base_paint: *paint,
                        base_stream_gen: prev.stream_gen,
                        base_len: prev_len,
                        next_stream_gen,
                        prefix_len: 0,
                        suffix_len: 0,
                        clean_spans: [prefix::UploadCleanSpan::EMPTY;
                            prefix::MAX_UPLOAD_CLEAN_SPANS],
                        span_count: 0,
                        prefix_has_layers: false,
                        scale_bits: prev.scale_bits,
                        paint_vp_bits: prev.paint_vp_bits,
                        text_emit_key: prev.text_emit_key,
                        proof_compared_instances: 0,
                        strict_verify: false,
                    }
                })
            } else {
                None
            };
            let (compact_glyphs, compact_style_bytes) = if touches_compact
                && (!dirty_spans.is_empty() || !self.compact_synced_for(allow_compact))
            {
                let first_dirty = if self.compact_synced_for(allow_compact) {
                    tracked.first_compact_changed.unwrap_or(instances.len())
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
                    track_pack,
                    &mut wide_writes,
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
            patched.clear();
            self.uploads.next_patched = patched;
            self.uploads.batched &= !diff.rebatch;
            if diff.invalidate_occlusion && !keep_empty_occ {
                self.invalidate_occlusion_tracked(occ_valid, prev_len, instances.len(), tracked);
            }
            let shadow_shrunk = self.uploads.record_shadow_usage(instances.len());
            if !shadow_shrunk
                && (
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
                    wide_writes.spans,
                    wide_writes.instances(),
                    self.uploads.baseline.heap_bytes() as u64,
                    self.instances.buffer().size(),
                    compact_glyphs,
                    compact_style_bytes,
                );
            }
            let batch_resume = (was_batched && diff.rebatch)
                .then_some(tracked.first_batch_changed)
                .flatten()
                .filter(|&fc| fc > 0)
                .map(|fc| (fc, prev_len));
            return WriteInstancesOutcome {
                matched_ui: true,
                layers_touched: diff.layers_touched,
                same_layer_structure: was_batched
                    && !diff.layer_structure_changed
                    && has_layer_scopes,
                uploaded_any: diff.uploaded_instances > 0,
                first_changed: diff.first_changed,
                installed_proof,
                batch_resume,
                frame_flags: None,
            };
        }

        self.uploads.next_patched.clear();
        let shadow_view = match &self.uploads.baseline {
            Baseline::Shadow {
                instances: held,
                held_paint,
                ..
            } => Some((held.as_slice(), *held_paint)),
            _ => None,
        };
        let decision = self.validate_upload_prefix(
            next_prefix.as_ref(),
            is_ui,
            shadow_view,
            prefix_env,
            instances,
        );
        let (skip_prefix, skip_suffix, skip_spans, skip_span_count) = match decision {
            prefix::PrefixDecision::Admitted {
                prefix_len,
                suffix_len,
                clean_spans,
                span_count,
                ..
            } => (prefix_len, suffix_len, clean_spans, span_count),
            _ => (
                0,
                0,
                [prefix::UploadCleanSpan::EMPTY; prefix::MAX_UPLOAD_CLEAN_SPANS],
                0,
            ),
        };
        let proof_compared = next_prefix
            .as_ref()
            .map_or(0, |p| p.proof_compared_instances);
        let next_paint = next.map(|n| n.0);
        let prev_bytes = (
            self.uploads.baseline.heap_bytes(),
            self.uploads.promoted.capacity(),
            self.uploads.dirty_spans.capacity(),
            self.uploads.block_flags.capacity(),
            self.uploads.flat_layers.capacity(),
            self.uploads.flat_layer_scopes.capacity(),
        );
        let mut shadow_prev_len = None;
        let mut occ_empty_valid = false;
        let has_prev_compact = self
            .compact_glyphs
            .active()
            .is_some_and(|cg| !cg.wide_skipped.is_empty() || !cg.plan.is_empty());
        let compact_synced = self.compact_synced_for(allow_compact);
        let mut dirty_spans = std::mem::take(&mut self.uploads.dirty_spans);
        dirty_spans.clear();
        let mut needs_compact_sync = false;
        let mut compact_first_dirty = 0usize;
        let mut frame_flags = None;
        let mut shadow_tracked = block_hash::ConsumerFirstDirty::default();

        let (mut diff, diff_compared) = match (&mut self.uploads.baseline, keep_ui_shadow) {
            (
                Baseline::Shadow {
                    instances: held,
                    held_paint,
                    last_used,
                },
                true,
            ) => {
                *held_paint = next_paint;
                *last_used = rune_core::time::now();
                let prev_len = held.len();
                shadow_prev_len = Some(prev_len);
                occ_empty_valid = self.uploads.occlusion.is_valid_empty_for(prev_len);
                shadow_tracked =
                    block_hash::ConsumerFirstDirty::new(occ_valid, prev_len, instances.len());
                let wide_skipped = self
                    .compact_glyphs
                    .active()
                    .map_or(&[][..], |cg| cg.wide_skipped.as_slice());
                let res = if skip_span_count > 0 {
                    let all_clean = prefix::UploadCleanSpans::from_edges_and_spans(
                        skip_prefix,
                        &skip_spans
                            [..(skip_span_count as usize).min(prefix::MAX_UPLOAD_CLEAN_SPANS)],
                        skip_suffix,
                        instances.len().min(prev_len),
                        instances.len() == prev_len,
                    );
                    spans::diff_with_shadow_clean_spans(
                        held,
                        instances,
                        occ_valid,
                        occ_empty_valid,
                        layer_scopes,
                        all_clean,
                        wide_skipped,
                        &mut shadow_tracked,
                        |span, scan| dirty_spans.push((span, scan)),
                    )
                } else {
                    block_hash::diff_with_shadow_from_occ_spans(
                        held,
                        instances,
                        occ_valid,
                        occ_empty_valid,
                        layer_scopes,
                        skip_prefix,
                        skip_suffix,
                        wide_skipped,
                        &mut shadow_tracked,
                        |span, scan| dirty_spans.push((span, scan)),
                    )
                };
                let can_bypass = compact_synced
                    && prev_len == instances.len()
                    && !(instances.is_empty() && has_prev_compact)
                    && shadow_tracked.first_compact_changed.is_none()
                    && !dirty_spans
                        .iter()
                        .any(|(r, _)| draw::compact_glyph::span_overlaps_ranges(wide_skipped, r));
                needs_compact_sync = !can_bypass;
                if needs_compact_sync && compact_synced {
                    compact_first_dirty = shadow_tracked
                        .first_compact_changed
                        .unwrap_or(instances.len());
                }
                res
            }
            (Baseline::Empty, true) => {
                let mut held = Vec::with_capacity(instances.len());
                held.extend_from_slice(instances);
                let non_empty = !instances.is_empty();
                if non_empty {
                    dirty_spans.push((0..instances.len(), SpanImageScan::Unknown));
                }
                needs_compact_sync = non_empty || has_prev_compact || !compact_synced;
                self.uploads.baseline = Baseline::shadow(held, next_paint);
                (
                    DiffOutcome::full(
                        non_empty,
                        true,
                        u64::from(non_empty),
                        instances.len() as u64,
                    ),
                    0,
                )
            }
            (
                Baseline::Hashes {
                    digests,
                    gpu_len,
                    wake,
                },
                true,
            ) => {
                let prev_len = *gpu_len;
                let mut hash_res = block_hash::diff_with_hashes_spans(
                    digests,
                    &mut self.uploads.block_flags,
                    None,
                    instances,
                    prev_len,
                    |span, scan| dirty_spans.push((span, scan)),
                );
                self.uploads.bulk_dirty.reset();
                frame_flags = Some(hash_res.frame_flags);
                (needs_compact_sync, compact_first_dirty, occ_empty_valid) = finalize_hash_diff(
                    &self.uploads.occlusion,
                    instances,
                    prev_len,
                    hash_res.frame_flags,
                    &dirty_spans,
                    has_prev_compact,
                    compact_synced,
                    compact_allowed,
                    &mut hash_res.outcome,
                );
                // Stay in compact `Baseline::Hashes` for a single identical no-op wake redraw
                // (e.g. one-off OS expose/WM_PAINT), and restore `Baseline::Shadow` on any
                // mutation, length change, or second consecutive UI frame so ongoing draws regain
                // partial `Damage`.
                let restore_shadow = wake.on_ui_frame(
                    hash_res.outcome.uploaded_instances > 0 || prev_len != instances.len(),
                );
                if restore_shadow {
                    self.uploads.baseline = Baseline::shadow(instances.to_vec(), next_paint);
                    self.uploads.block_flags = Vec::new();
                }
                (hash_res.outcome, 0)
            }
            (baseline, false) => {
                if baseline.demote_to_hashes() {
                    self.uploads.block_flags.clear();
                    self.uploads.bulk_dirty.reset();
                }
                let (mut digests, prev_len) = match std::mem::take(baseline) {
                    Baseline::Hashes {
                        digests, gpu_len, ..
                    } => (digests, gpu_len),
                    Baseline::Empty => (Vec::new(), 0),
                    Baseline::Shadow { .. } => unreachable!(),
                };
                let mut hash_res = block_hash::diff_with_hashes_spans(
                    &mut digests,
                    &mut self.uploads.block_flags,
                    Some(&mut self.uploads.bulk_dirty),
                    instances,
                    prev_len,
                    |span, scan| dirty_spans.push((span, scan)),
                );
                if !self.uploads.batched {
                    hash_res.outcome.rebatch = true;
                }
                *baseline = Baseline::Hashes {
                    digests,
                    gpu_len: instances.len(),
                    wake: state::HashesWake::Fresh,
                };
                frame_flags = Some(hash_res.frame_flags);
                (needs_compact_sync, compact_first_dirty, occ_empty_valid) = finalize_hash_diff(
                    &self.uploads.occlusion,
                    instances,
                    prev_len,
                    hash_res.frame_flags,
                    &dirty_spans,
                    has_prev_compact,
                    compact_synced,
                    compact_allowed,
                    &mut hash_res.outcome,
                );
                (hash_res.outcome, 0)
            }
        };

        let had_same_len_shadow = shadow_prev_len == Some(instances.len());
        let proof_may_have_layers = matches!(decision, prefix::PrefixDecision::Admitted { .. })
            && next_prefix.as_ref().is_some_and(|p| p.prefix_has_layers);
        let flatten_active = flat_layers::resolve_flatten_active(
            can_flatten,
            was_flat,
            had_same_len_shadow && shadow_baseline_marker_free,
            proof_may_have_layers,
            instances,
            &dirty_spans,
        );
        flat_layers::sync_flattened_uploads_incremental(
            &mut self.uploads,
            instances,
            self.fade_stops,
            was_flat,
            flatten_active,
            had_same_len_shadow,
            has_prev_compact,
            compact_synced,
            &mut dirty_spans,
            &mut needs_compact_sync,
            &mut compact_first_dirty,
            &mut diff,
            &mut shadow_prev_len,
        );
        let gen_before = self.uploads.buffer_gen;
        let flat_buf = flatten_active.then(|| std::mem::take(&mut self.uploads.flat_layers));
        let eff = flat_buf.as_deref().unwrap_or(instances);
        let (compact_glyphs, compact_style_bytes) = if needs_compact_sync {
            self.sync_compact_and_flush_wide(
                device,
                staging,
                eff,
                &dirty_spans,
                allow_compact,
                compact_first_dirty,
                track_pack,
                &mut wide_writes,
            )
        } else {
            self.flush_wide_dirty_spans(
                staging,
                eff,
                &dirty_spans,
                track_pack,
                &mut wide_writes,
            );
            (0, 0)
        };
        if let Some(buf) = flat_buf
            && self.uploads.buffer_gen == gen_before
        {
            self.uploads.flat_layers = buf;
        }
        dirty_spans.clear();
        self.uploads.dirty_spans = dirty_spans;
        if !self.uploads.orphaned_wide_skipped.is_empty() {
            self.uploads.orphaned_wide_skipped = Vec::new();
            self.uploads.sync_gauge();
        }

        self.uploads.record_prefix_upload_stats(
            decision,
            instances.len(),
            diff_compared,
            proof_compared,
            diff.uploaded_spans,
            diff.uploaded_instances,
        );
        self.uploads.batched &= !diff.rebatch;
        if diff.invalidate_occlusion {
            if let Some(prev_len) = shadow_prev_len {
                self.invalidate_occlusion_tracked(occ_valid, prev_len, instances.len(), shadow_tracked);
            } else {
                self.uploads.occlusion.invalidate();
            }
        } else if occ_empty_valid {
            self.uploads.occlusion.keep_empty_for(instances.len());
        }
        let shadow_shrunk = if shadow_prev_len.is_some() {
            self.uploads.record_shadow_usage(instances.len())
        } else {
            self.uploads.reset_shadow_hysteresis();
            false
        };
        let now_bytes = (
            self.uploads.baseline.heap_bytes(),
            self.uploads.promoted.capacity(),
            self.uploads.dirty_spans.capacity(),
            self.uploads.block_flags.capacity(),
            self.uploads.flat_layers.capacity(),
            self.uploads.flat_layer_scopes.capacity(),
        );
        if !shadow_shrunk && now_bytes != prev_bytes {
            self.uploads.sync_gauge();
        }
        if let Some(before) = before_staging {
            let eff = if self.uploads.flat_layers_active
                && self.uploads.flat_layers.len() == instances.len()
            {
                self.uploads.flat_layers.as_slice()
            } else {
                instances
            };
            self.uploads.glyph_pack.record_upload(
                before,
                staging.stats(),
                eff,
                wide_writes.spans,
                wide_writes.instances(),
                self.uploads.baseline.heap_bytes() as u64,
                self.instances.buffer().size(),
                compact_glyphs,
                compact_style_bytes,
            );
        }
        let installed_proof = if is_ui { next_prefix } else { None };
        let same_shadow_len = shadow_prev_len == Some(instances.len());
        let batch_resume = shadow_prev_len
            .filter(|_| was_batched && diff.rebatch)
            .and_then(|prev_len| {
                shadow_tracked
                    .first_batch_changed
                    .filter(|&fc| fc > 0)
                    .map(|fc| (fc, prev_len))
            });
        WriteInstancesOutcome {
            matched_ui,
            layers_touched: diff.layers_touched,
            same_layer_structure: same_shadow_len
                && was_batched
                && !diff.layer_structure_changed
                && has_layer_scopes,
            uploaded_any: diff.uploaded_instances > 0,
            first_changed: diff.first_changed,
            installed_proof,
            batch_resume,
            frame_flags,
        }
    }

    /// The last `prepare_ui` frame's instances, shared with `Damage` to avoid a duplicate copy.
    pub fn last_instances(&self) -> Option<&[Instance]> {
        self.uploads.shadow_instances()
    }
    pub fn held_instances(&self, paint: u64, len: usize) -> Option<&[Instance]> {
        match &self.uploads.baseline {
            Baseline::Shadow {
                instances,
                held_paint,
                ..
            } if *held_paint == Some(paint) && instances.len() == len => Some(&instances[..]),
            _ => None,
        }
    }
    /// Whether the renderer's current upload baseline matches a just-prepared UI pass for
    /// `(paint, len)` — either `Baseline::Shadow` holding `paint` with `len` instances, or a
    /// compact `Baseline::Hashes` wake baseline with `gpu_len == len`.
    #[doc(hidden)]
    pub fn matches_prepared_ui_baseline(&self, paint: u64, len: usize) -> bool {
        if let Some(arena) = self.uploads.chunks.as_deref()
            && arena.is_active()
        {
            return arena.matches_ui_baseline(paint, len);
        }
        match &self.uploads.baseline {
            Baseline::Shadow {
                instances,
                held_paint,
                ..
            } => *held_paint == Some(paint) && instances.len() == len,
            Baseline::Hashes { gpu_len, .. } => *gpu_len == len,
            Baseline::Empty => false,
        }
    }
    /// Tags the next `prepare` matching `instances`'s `(ptr, len)` as live UI `paint` (with optional `patched` slots).
    pub fn next_instances(
        &mut self,
        paint: u64,
        patched: Option<Vec<u32>>,
        instances: &[Instance],
    ) {
        self.next_instances_with_prefix(paint, patched.as_deref(), None, instances);
    }

    /// The staging lost writes (an encoder holding them was dropped unsubmitted): forget what
    /// the buffers are thought to hold, so this frame writes it all again.
    pub fn resend_uploads(&mut self, atlas: &mut dyn GlyphAtlas) {
        self.forget_instances();
        self.uploads.viewport.store(u64::MAX, Ordering::Relaxed);
        self.uploads.srgb = None;
        self.uploads.dither_mask = None;
        self.uploads.reset_globals_fallback();
        if let Some(sp) = self.uploads.spatial.as_deref_mut() {
            sp.mark_all_dirty();
        }
        self.uploads.atlas_page_epochs.clear();
        atlas.resend_rows();
        atlas.invalidate_outlines();
        self.layers.on_upload_loss();
        if let Some(blur) = &mut self.backdrop_blur {
            blur.mark_white_unloaded();
        }
    }
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod write_tests;
#[cfg(test)]
#[path = "resize_reuse_tests.rs"]
mod resize_reuse_tests;
#[cfg(test)]
#[path = "globals_fallback_tests.rs"]
mod globals_fallback_tests;
