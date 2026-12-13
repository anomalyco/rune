//! UI instance-buffer diffing, verified prefix-skip validation dispatch, `24 B` compact
//! gray-glyph upload coordination, and baseline resets.

use std::ops::Range;
use std::sync::atomic::Ordering;

use rune_staging::Staging;

use super::image_fast::SpanImageScan;
use super::*;

mod env;
pub(super) mod spans;

use spans::{push_dirty_bytes, slot_in_ranges};

/// Earliest slot in `dirty_spans` overlapping `wide_skipped` or containing a glyph/layer marker
/// (valid when `prev_len == instances.len()` and `!rebatch`, so `old.params == new.params`).
#[inline]
fn first_compact_dirty_in_spans(
    instances: &[Instance],
    dirty_spans: &[(Range<usize>, SpanImageScan)],
    wide_skipped: &[Range<u32>],
) -> Option<usize> {
    dirty_spans.iter().find_map(|(span, _)| {
        (draw::compact_glyph::span_overlaps_ranges(wide_skipped, span)
            || instances[span.clone()].iter().any(draw::compact_glyph::affects_compact_plan))
        .then_some(span.start)
    })
}

pub(super) struct WriteInstancesOutcome {
    pub(super) matched_ui: bool,
    pub(super) layers_touched: bool,
    pub(super) same_layer_structure: bool,
    pub(super) uploaded_any: bool,
    pub(super) installed_proof: Option<prefix::UploadPrefixProof>,
    pub(super) batch_resume: Option<(usize, usize)>,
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

impl Renderer {
    /// Whether `self.compact_glyphs` is already synchronized with `instances` for `allow_compact`
    /// when `dirty_spans` is empty and the instance count is unchanged.
    #[inline]
    fn compact_synced_for(&self, allow_compact: bool) -> bool {
        let effective = allow_compact && self.compact_glyphs_allowed();
        let effective_lcd = effective && self.compact_lcd_wanted();
        match &self.compact_glyphs {
            draw::compact_glyph::CompactGlyphState::Active(cg) => {
                cg.sync.is_synced()
                    && if effective {
                        cg.plan.matches_sync_basis(effective_lcd, cg.can_draw_lcd(self.format))
                    } else {
                        cg.plan.is_empty() && cg.wide_skipped.is_empty()
                    }
            }
            #[cfg(not(target_arch = "wasm32"))]
            draw::compact_glyph::CompactGlyphState::Building(_) => !effective,
            #[cfg(not(target_arch = "wasm32"))]
            draw::compact_glyph::CompactGlyphState::ActiveBuilding { gpu, .. } => {
                !effective && gpu.plan.is_empty() && gpu.wide_skipped.is_empty()
            }
            draw::compact_glyph::CompactGlyphState::Inactive(scratch) => {
                !effective || scratch.matches_sync_basis(effective_lcd, false)
            }
            draw::compact_glyph::CompactGlyphState::Unsupported => true,
        }
    }

    /// Plans and uploads the `24 B` compact gray-glyph delta, flushes `dirty_spans` to wide
    /// `self.instances` excluding newly compacted runs, repairs any previously skipped slots that
    /// left compact (`prev_wide_skipped \ new_compact_runs`), and updates `wide_skipped`.
    fn sync_compact_and_flush_wide(
        &mut self,
        device: &wgpu::Device,
        staging: &Staging,
        instances: &[Instance],
        dirty_spans: &[(Range<usize>, SpanImageScan)],
        allow_compact: bool,
        first_dirty: usize,
    ) -> (u64, u64) {
        let outcome =
            self.prepare_compact_glyphs(device, staging, instances, allow_compact, first_dirty);

        let (mut prev_skipped, mut new_skipped, mut flushed_ranges) =
            if let Some(cg) = self.compact_glyphs.active_mut() {
                (
                    std::mem::take(&mut cg.wide_skipped),
                    std::mem::take(&mut cg.new_skipped_scratch),
                    std::mem::take(&mut cg.flushed_ranges_scratch),
                )
            } else {
                (Vec::new(), Vec::new(), Vec::new())
            };

        new_skipped.clear();
        if let Some(cg) = self.compact_glyphs.active()
            && !cg.plan.is_empty()
            && cg.sync.is_synced()
        {
            new_skipped.reserve(cg.plan.runs.len());
            for r in &cg.plan.runs {
                new_skipped.push(r.wide_range());
            }
        }

        let inst_buf = self.instances.buffer();
        let promoted = &mut self.uploads.promoted;
        for (span, scan) in dirty_spans {
            if new_skipped.is_empty()
                || draw::compact_glyph::should_coalesce_wide_span(span, &new_skipped)
            {
                image_fast::write_promoted_classified(
                    inst_buf, staging, promoted, span.start, &instances[span.clone()], *scan,
                );
            } else {
                let flush_sub = |sub: Range<usize>| {
                    let sub_scan = if sub == *span {
                        *scan
                    } else if matches!(scan, SpanImageScan::ProvenNone) {
                        SpanImageScan::ProvenNone
                    } else {
                        SpanImageScan::Unknown
                    };
                    image_fast::write_promoted_classified(
                        inst_buf, staging, promoted, sub.start, &instances[sub], sub_scan,
                    );
                };
                #[cfg(target_arch = "wasm32")]
                for_each_excluding_coalesced(
                    span.clone(), &new_skipped, WASM_WIDE_HOLE_COALESCE_MAX, flush_sub,
                );
                #[cfg(not(target_arch = "wasm32"))]
                draw::compact_glyph::for_each_excluding(span.clone(), &new_skipped, flush_sub);
            }
        }

        if !prev_skipped.is_empty() {
            let keep = if outcome.deferred_event.is_none() && first_dirty > 0 && !new_skipped.is_empty() {
                let c = prev_skipped.partition_point(|r| (r.end as usize) < first_dirty).min(new_skipped.len());
                if prev_skipped[..c] == new_skipped[..c] { c } else { 0 }
            } else {
                0
            };
            let (prev_tail, new_tail) = (&prev_skipped[keep..], &new_skipped[keep..]);
            if !prev_tail.is_empty() {
                let floor = prev_tail[0].start as usize;
                flushed_ranges.clear();
                flushed_ranges.extend(dirty_spans.iter().filter(|(r, _)| r.end > floor).map(|(r, _)| r.clone()));
                draw::compact_glyph::for_each_repair_range(prev_tail, new_tail, &flushed_ranges, instances.len(), |repair| {
                    image_fast::write_promoted(inst_buf, staging, &mut self.uploads.promoted, repair.start, &instances[repair]);
                });
            }
        }
        flushed_ranges.clear();

        if let Some(event) = outcome.deferred_event {
            self.apply_compact_lifecycle_deferred(event);
        } else if let Some(cg) = self.compact_glyphs.active_mut() {
            prev_skipped.clear();
            cg.wide_skipped = new_skipped;
            cg.new_skipped_scratch = prev_skipped;
            cg.flushed_ranges_scratch = flushed_ranges;
            cg.sync_gauge();
        }

        (outcome.uploaded_glyphs, outcome.uploaded_style_bytes)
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
        device: &wgpu::Device,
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
        self.uploads.patched = false;
        let (occ_valid, was_batched) = (self.uploads.occlusion.is_valid(), self.uploads.batched);
        let layer_scopes = self.layers.top_scopes_for(instances.len());
        let has_layer_scopes = layer_scopes.is_some();
        let compact_allowed = allow_compact && self.compact_glyphs_allowed();

        if let Some((paint, Some(patched), _)) = &next
            && self
                .uploads
                .patched_loop_stream_matches(next_prefix.as_ref())
            && matches!(
                &self.uploads.baseline,
                Baseline::Shadow { instances: held, held_paint, .. }
                    if *held_paint == Some(*paint) && instances.len() == held.len()
            )
        {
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
                        !self.compact_synced_for(allow_compact)
                            || (compact_allowed
                                && patched.iter().any(|&slot| {
                                    let i = slot as usize;
                                    instances
                                        .get(i)
                                        .is_some_and(draw::compact_glyph::affects_compact_plan)
                                        || held_slice
                                            .get(i)
                                            .is_some_and(draw::compact_glyph::affects_compact_plan)
                                }))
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
                    last_used,
                    ..
                } = &mut self.uploads.baseline
                else {
                    unreachable!()
                };
                *last_used = rune_core::time::now();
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
                    if !diff.rebatch {
                        let ws = self.compact_glyphs.active().map_or(&[][..], |cg| cg.wide_skipped.as_slice());
                        first_compact_dirty_in_spans(instances, &dirty_spans, ws).unwrap_or(instances.len())
                    } else {
                        diff.first_changed.unwrap_or(instances.len())
                    }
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
            return WriteInstancesOutcome {
                matched_ui: true,
                layers_touched: diff.layers_touched,
                same_layer_structure: was_batched
                    && !diff.layer_structure_changed
                    && has_layer_scopes,
                uploaded_any: diff.uploaded_instances > 0,
                installed_proof,
                batch_resume,
            };
        }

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

        let (diff, diff_compared) = match (&mut self.uploads.baseline, keep_ui_shadow) {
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
                        |span, scan| dirty_spans.push((span, scan)),
                    )
                };
                let wide_skipped = self
                    .compact_glyphs
                    .active()
                    .map_or(&[][..], |cg| cg.wide_skipped.as_slice());
                let can_bypass = draw::compact_glyph::can_bypass_compact_for_shadow_spans(
                    prev_len,
                    instances,
                    dirty_spans.iter().map(|(r, _)| r.clone()),
                    wide_skipped,
                    res.0.rebatch,
                    compact_synced,
                    has_prev_compact,
                );
                needs_compact_sync = !can_bypass;
                if needs_compact_sync && compact_synced {
                    compact_first_dirty = if !res.0.rebatch && prev_len == instances.len() {
                        first_compact_dirty_in_spans(instances, &dirty_spans, wide_skipped).unwrap_or(instances.len())
                    } else {
                        res.0.first_changed.unwrap_or_else(|| prev_len.min(instances.len()))
                    };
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
                let maybe_compact = has_prev_compact
                    || !compact_synced
                    || (compact_allowed
                        && draw::compact_glyph::has_compact_glyph_candidate(instances));
                let res = if maybe_compact {
                    let r = block_hash::diff_with_hashes_with(
                        digests,
                        &mut self.uploads.promoted,
                        instances,
                        prev_len,
                        |off, bytes| push_dirty_bytes(&mut dirty_spans, off, bytes.len()),
                    );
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
                    r
                } else {
                    diff_with_hashes(
                        self.instances.buffer(),
                        digests,
                        &mut self.uploads.promoted,
                        staging,
                        instances,
                        prev_len,
                    )
                };
                // Stay in compact `Baseline::Hashes` for a single identical no-op wake redraw
                // (e.g. one-off OS expose/WM_PAINT), and restore `Baseline::Shadow` on any
                // mutation, length change, or second consecutive UI frame so ongoing draws regain
                // partial `Damage`.
                let restore_shadow =
                    wake.on_ui_frame(res.uploaded_instances > 0 || prev_len != instances.len());
                if restore_shadow {
                    self.uploads.baseline = Baseline::shadow(instances.to_vec(), next_paint);
                }
                (res, 0)
            }
            (baseline, false) => {
                let maybe_compact = has_prev_compact
                    || !compact_synced
                    || (compact_allowed
                        && draw::compact_glyph::has_compact_glyph_candidate(instances));
                let res = if maybe_compact {
                    baseline.demote_to_hashes();
                    let (mut digests, prev_len) = match std::mem::take(baseline) {
                        Baseline::Hashes {
                            digests, gpu_len, ..
                        } => (digests, gpu_len),
                        Baseline::Empty => (Vec::new(), 0),
                        Baseline::Shadow { .. } => unreachable!(),
                    };
                    let mut r = block_hash::diff_with_hashes_with(
                        &mut digests,
                        &mut self.uploads.promoted,
                        instances,
                        prev_len,
                        |off, bytes| push_dirty_bytes(&mut dirty_spans, off, bytes.len()),
                    );
                    if !self.uploads.batched {
                        r.rebatch = true;
                    }
                    *baseline = Baseline::Hashes {
                        digests,
                        gpu_len: instances.len(),
                        wake: state::HashesWake::Fresh,
                    };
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
                    r
                } else {
                    baseline.diff_non_ui(
                        self.instances.buffer(),
                        &mut self.uploads.promoted,
                        staging,
                        instances,
                        self.uploads.batched,
                    )
                };
                (res, 0)
            }
        };

        let (compact_glyphs, compact_style_bytes) = if needs_compact_sync {
            self.sync_compact_and_flush_wide(
                device,
                staging,
                instances,
                &dirty_spans,
                allow_compact,
                compact_first_dirty,
            )
        } else {
            if !dirty_spans.is_empty() {
                let inst_buf = self.instances.buffer();
                for (span, scan) in &dirty_spans {
                    image_fast::write_promoted_classified(
                        inst_buf,
                        staging,
                        &mut self.uploads.promoted,
                        span.start,
                        &instances[span.clone()],
                        *scan,
                    );
                }
            }
            (0, 0)
        };
        dirty_spans.clear();
        self.uploads.dirty_spans = dirty_spans;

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
            self.uploads.occlusion.invalidate();
        } else if occ_empty_valid {
            self.uploads.occlusion.keep_empty_for(instances.len());
        }
        let now_bytes = (
            self.uploads.baseline.heap_bytes(),
            self.uploads.promoted.capacity(),
            self.uploads.dirty_spans.capacity(),
        );
        if now_bytes != prev_bytes {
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
        let installed_proof = if is_ui { next_prefix } else { None };
        let same_shadow_len = shadow_prev_len == Some(instances.len());
        let batch_resume = shadow_prev_len
            .filter(|_| was_batched && diff.rebatch)
            .and_then(|prev_len| {
                diff.first_changed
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
            installed_proof,
            batch_resume,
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
    /// Tags the next `prepare` matching `instances`'s `(ptr, len)` as live UI `paint` (with optional `patched` slots).
    pub fn next_instances(
        &mut self,
        paint: u64,
        patched: Option<Vec<u32>>,
        instances: &[Instance],
    ) {
        self.next_instances_with_prefix(paint, patched, None, instances);
    }

    /// The staging lost writes (an encoder holding them was dropped unsubmitted): forget what
    /// the buffers are thought to hold, so this frame writes it all again.
    pub fn resend_uploads(&mut self, atlas: &mut Atlas) {
        self.forget_instances();
        self.uploads.viewport.store(u64::MAX, Ordering::Relaxed);
        self.uploads.srgb = None;
        self.uploads.atlas_page_epochs.clear();
        atlas.resend_rows();
        atlas.invalidate_outlines();
        self.layers.on_upload_loss();
        if let Some(blur) = &mut self.backdrop_blur {
            blur.white_uploaded = false;
        }
    }
}

#[cfg(test)]
#[path = "write_tests.rs"]
mod write_tests;
