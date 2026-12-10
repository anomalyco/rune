//! UI instance-buffer diffing, verified prefix-skip validation dispatch, and baseline resets.

use std::sync::atomic::Ordering;

use rune_staging::Staging;

use super::*;

pub(super) struct WriteInstancesOutcome {
    pub(super) matched_ui: bool,
    pub(super) layers_touched: bool,
    pub(super) same_layer_structure: bool,
    pub(super) installed_proof: Option<prefix::UploadPrefixProof>,
    pub(super) batch_resume: Option<(usize, usize)>,
}

impl Renderer {
    /// Writes the spans of instances that differ from what the buffer holds, comparing a block
    /// at a time. Spans less than a block apart merge, so a scroll writes one span and a frame
    /// where a few instances move writes only those. A span whose `params` changed asks `prepare`
    /// to batch again.
    pub(super) fn write_instances(
        &mut self,
        staging: &Staging,
        instances: &[Instance],
        is_ui: bool,
        prefix_env: &prefix::PrefixEnv,
    ) -> WriteInstancesOutcome {
        let id = (instances.as_ptr() as usize, instances.len());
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
        if let Some((paint, Some(patched), _)) = &next
            && let Baseline::Shadow {
                instances: held,
                held_paint,
                #[cfg(not(target_arch = "wasm32"))]
                last_used,
            } = &mut self.uploads.baseline
            && *held_paint == Some(*paint)
            && instances.len() == held.len()
        {
            #[cfg(not(target_arch = "wasm32"))]
            {
                *last_used = rune_core::time::now();
            }
            self.uploads.patched = true;
            self.uploads.shadow_stamp = None;
            let prev_len = held.len();
            let prev_promoted_cap = self.uploads.promoted.capacity();
            let diff = write_patched_slots(
                self.instances.buffer(),
                held,
                &mut self.uploads.promoted,
                staging,
                instances,
                patched,
                occ_valid,
                layer_scopes,
            );
            self.uploads.record_patched_upload_stats(
                diff.uploaded_spans,
                diff.uploaded_instances,
                patched.len() as u64,
            );
            self.uploads.batched &= !diff.rebatch;
            if diff.invalidate_occlusion {
                self.uploads.occlusion.invalidate();
            }
            if self.uploads.promoted.capacity() != prev_promoted_cap {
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
                    && layer_scopes.is_some(),
                installed_proof: None,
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
        let decision = prefix::validate_prefix_proof(
            next_prefix.as_ref(),
            is_ui,
            shadow_view,
            self.uploads.shadow_stamp.as_ref(),
            prefix_env,
            instances,
            self.uploads.strict_prefix_check,
        );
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
        );
        let mut shadow_prev_len = None;
        let mut occ_empty_valid = false;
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
                block_hash::diff_with_shadow_from_occ(
                    self.instances.buffer(),
                    held,
                    &mut self.uploads.promoted,
                    staging,
                    instances,
                    occ_valid,
                    occ_empty_valid,
                    layer_scopes,
                    skip_prefix,
                )
            }
            (Baseline::Empty, true) => {
                let mut held = Vec::with_capacity(instances.len());
                held.extend_from_slice(instances);
                let non_empty = !instances.is_empty();
                if non_empty {
                    image_fast::write_promoted(
                        self.instances.buffer(),
                        staging,
                        &mut self.uploads.promoted,
                        0,
                        instances,
                    );
                }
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
            (Baseline::Hashes { digests, gpu_len }, true) => {
                let res = diff_with_hashes(
                    self.instances.buffer(),
                    digests,
                    &mut self.uploads.promoted,
                    staging,
                    instances,
                    *gpu_len,
                );
                self.uploads.baseline = Baseline::shadow(instances.to_vec(), next_paint);
                (res, 0)
            }
            (baseline, false) => (
                baseline.diff_non_ui(
                    self.instances.buffer(),
                    &mut self.uploads.promoted,
                    staging,
                    instances,
                    self.uploads.batched,
                ),
                0,
            ),
        };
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
                && layer_scopes.is_some(),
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
        self.uploads.forget_instances();
        self.uploads.viewport.store(u64::MAX, Ordering::Relaxed);
        self.uploads.srgb = None;
        atlas.resend_rows();
        atlas.invalidate_outlines();
        self.layers.on_upload_loss();
    }
}
