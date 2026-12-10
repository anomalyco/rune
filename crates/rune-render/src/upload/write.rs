//! UI instance-buffer diffing, verified prefix-skip validation dispatch, `24 B` compact
//! gray-glyph upload coordination, and baseline resets.

mod compact;
mod patched;

use std::ops::Range;
use std::sync::atomic::Ordering;

use rune_staging::Staging;

use super::image_fast::SpanImageScan;
use super::*;

pub(super) struct WriteInstancesOutcome {
    pub(super) matched_ui: bool,
    pub(super) layers_touched: bool,
    pub(super) same_layer_structure: bool,
    pub(super) installed_proof: Option<prefix::UploadPrefixProof>,
    pub(super) batch_resume: Option<(usize, usize)>,
}

#[inline]
fn push_dirty_bytes(dirty: &mut Vec<(Range<usize>, SpanImageScan)>, offset: u64, bytes_len: usize) {
    let stride = std::mem::size_of::<Instance>();
    let start = (offset as usize) / stride;
    let end = start + (bytes_len / stride);
    if start >= end {
        return;
    }
    if let Some((last_span, last_scan)) = dirty.last_mut()
        && last_span.end == start
    {
        last_span.end = end;
        *last_scan = SpanImageScan::Unknown;
    } else {
        dirty.push((start..end, SpanImageScan::Unknown));
    }
}

impl Renderer {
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
        if let Some((paint, Some(patched), _)) = &next
            && matches!(
                &self.uploads.baseline,
                Baseline::Shadow { instances: held, held_paint, .. }
                    if *held_paint == Some(*paint) && instances.len() == held.len()
            )
        {
            return self.write_patched_instances(
                device, staging, instances, *paint, patched, is_ui, allow_compact, before_staging,
            );
        }

        let (occ_valid, was_batched) = (self.uploads.occlusion.is_valid(), self.uploads.batched);
        let layer_scopes = self.layers.top_scopes_for(instances.len());
        let has_layer_scopes = layer_scopes.is_some();
        let compact_allowed = allow_compact && self.compact_glyphs_allowed();
        let shadow_view = match &self.uploads.baseline {
            Baseline::Shadow {
                instances: held,
                held_paint,
                ..
            } => Some((held.as_slice(), *held_paint)),
            _ => None,
        };
        let decision = match prefix_env {
            Some(env) => {
                let baseline_top_scopes =
                    shadow_view.and_then(|(held, _)| self.layers.top_scopes_for(held.len()));
                prefix::validate_prefix_proof(
                    next_prefix.as_ref(),
                    is_ui,
                    shadow_view,
                    self.uploads.shadow_stamp.as_ref(),
                    env,
                    baseline_top_scopes,
                    instances,
                    self.uploads.strict_prefix_check,
                )
            }
            None => prefix::PrefixDecision::NoCandidate,
        };
        let skip_prefix = match decision {
            prefix::PrefixDecision::Admitted { prefix_len, .. } => prefix_len,
            _ => 0,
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
                    #[cfg(not(target_arch = "wasm32"))]
                    last_used,
                },
                true,
            ) => {
                *held_paint = next_paint;
                #[cfg(not(target_arch = "wasm32"))]
                {
                    *last_used = rune_core::time::now();
                }
                let prev_len = held.len();
                shadow_prev_len = Some(prev_len);
                occ_empty_valid = self.uploads.occlusion.is_valid_empty_for(prev_len);
                let res = block_hash::diff_with_shadow_from_occ_spans(
                    held,
                    instances,
                    occ_valid,
                    occ_empty_valid,
                    layer_scopes,
                    skip_prefix,
                    |span, scan| dirty_spans.push((span, scan)),
                );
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
                    compact_first_dirty = res
                        .0
                        .first_changed
                        .unwrap_or_else(|| prev_len.min(instances.len()));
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
            installed_proof,
            batch_resume,
        }
    }

    /// The last `prepare_ui` frame's instances, shared with `Damage` to avoid a duplicate copy.
    pub fn last_instances(&self) -> Option<&[Instance]> {
        self.uploads.shadow_instances()
    }
    #[cfg(not(target_arch = "wasm32"))]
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
        atlas.resend_rows();
        atlas.invalidate_outlines();
        self.layers.on_upload_loss();
    }
}
