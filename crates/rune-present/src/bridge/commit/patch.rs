//! Minimal incremental [`ScenePatch`] diffing of a paint pass's captures against the layers
//! committed by the previous [`PresentBridge::commit_captures`].

use std::sync::Arc;

use super::super::PresentBridge;
use super::FallbackEntry;
use crate::content::{RetainedLayerContent, RetainedLayerSpec};
use crate::feedback::{MAX_FEEDBACK_QUEUE, PresenterFeedback, push_feedback_bounded};
use crate::frame::PresentedFrame;
use crate::geom::PresentRect;
use crate::patch::{FallbackRejection, PropertyUpdate, ScenePatch, StructuralOp};
use crate::types::RetainedLayerDesc;

impl PresentBridge {
    /// Diffs `eligible` and `fallbacks` against `self.committed` into one patch: fallbacks and
    /// removals first, then inserts and in-place updates, then a reorder when the order changed.
    pub(super) fn commit_as_patch(
        &mut self,
        eligible: &mut Vec<(RetainedLayerSpec, RetainedLayerContent)>,
        fallbacks: &mut Vec<FallbackEntry>,
        viewport: PresentRect,
        dpi_scale: f32,
        viewport_changed: bool,
        now_s: f64,
    ) -> Option<Arc<PresentedFrame>> {
        let mut ops_added = false;
        let mut patch = ScenePatch::new(
            self.next_seq,
            self.scene_gen.next(),
            self.surface_gen,
            self.device_gen,
        );

        if viewport_changed {
            patch = patch.with_structural(StructuralOp::SetViewport {
                viewport,
                dpi_scale,
            });
            ops_added = true;
        }

        // Non-duplicate fallback for a previously-retained layer routes through Insert with traits
        // so the presenter removes the stale layer and emits LayerFallback (no double-draw).
        let mut handled_removed = core::mem::take(&mut self.capture_pool.scratch_handled_removed);
        handled_removed.clear();
        for (id, traits, reason, _, duplicate_id) in fallbacks.drain(..) {
            if !duplicate_id && let Some(old) = self.committed.remove(&id) {
                for r in old.hit_regions.iter() {
                    self.bump_target_generation(r.target);
                }
                let generation = self.layer_generation_for(id, true);
                if traits.is_eligible() {
                    let _ = generation;
                    patch = patch.with_structural(StructuralOp::Remove { id });
                } else {
                    let desc =
                        RetainedLayerDesc::new(id, generation, old.base_bounds, old.base_clip)
                            .with_traits(traits);
                    patch = patch.with_structural(StructuralOp::Insert {
                        layer: Box::new(desc),
                        index: None,
                    });
                }
                handled_removed.push(id);
                ops_added = true;
            } else if !traits.is_eligible() {
                push_feedback_bounded(
                    &mut self.local_feedback,
                    PresenterFeedback::LayerFallback(FallbackRejection { layer: id, reason }),
                    MAX_FEEDBACK_QUEUE,
                );
            }
        }

        let mut live_ids = core::mem::take(&mut self.capture_pool.scratch_live_ids);
        live_ids.clear();
        live_ids.extend(eligible.iter().map(|(s, _)| s.id));
        let mut gone = core::mem::take(&mut self.capture_pool.scratch_gone);
        gone.clear();
        gone.extend(
            self.committed
                .keys()
                .copied()
                .filter(|id| !live_ids.contains(id) && !handled_removed.contains(id)),
        );
        handled_removed.clear();
        self.capture_pool.scratch_handled_removed = handled_removed;
        for id in gone.drain(..) {
            if let Some(old) = self.committed.remove(&id) {
                for r in old.hit_regions.iter() {
                    self.bump_target_generation(r.target);
                }
            }
            let _ = self.layer_generation_for(id, true);
            patch = patch.with_structural(StructuralOp::Remove { id });
            ops_added = true;
        }
        self.capture_pool.scratch_gone = gone;

        for (idx, (mut spec, content)) in eligible.drain(..).enumerate() {
            self.capture_pool.fill_hit_regions_scratch(&content.targets);
            let existing = self.committed.remove(&spec.id);
            // Only re-insert when brand new or scrollability flips; bounds, clip, and
            // force_isolated update in place so live springs and scroll offset are preserved.
            let needs_reinsert = match &existing {
                None => true,
                Some(old) => old.scroll.is_some() != spec.scroll.is_some(),
            };
            if needs_reinsert {
                let had_existing = existing.is_some();
                let prev_impulse_seq = existing.as_ref().and_then(|m| m.last_scroll_impulse_seq);
                let hit_regions = Self::shared_hit_regions(
                    &self.capture_pool.scratch_hit_regions,
                    existing.as_ref().map(|m| &m.hit_regions),
                );
                let resource_fences = Self::shared_resource_fences(
                    core::mem::take(&mut spec.resource_fences),
                    existing.as_ref().map(|m| &m.resource_fences),
                );
                let generation = self.layer_generation_for(spec.id, had_existing);
                let desc = Self::make_layer_desc(
                    &spec,
                    &content,
                    generation,
                    Arc::clone(&hit_regions),
                    Arc::clone(&resource_fences),
                );
                patch = patch.with_structural(StructuralOp::Insert {
                    layer: Box::new(desc),
                    index: Some(idx),
                });
                if let Some((seq, velocity)) = spec.scroll_impulse
                    && prev_impulse_seq != Some(seq)
                    && spec.scroll.is_some()
                {
                    patch = patch.with_property(PropertyUpdate::ScrollImpulse {
                        id: spec.id,
                        velocity,
                        decay: spec.scroll.map(|s| s.decay),
                    });
                }
                self.committed.insert(
                    spec.id,
                    Self::committed_meta(spec, &content, generation, hit_regions, resource_fences),
                );
                ops_added = true;
            } else if let Some(mut meta) = existing {
                if meta.base_bounds != content.base_bounds {
                    patch = patch.with_structural(StructuralOp::UpdateBounds {
                        id: spec.id,
                        local_bounds: content.base_bounds,
                        clip_rect: content.base_clip,
                    });
                    meta.base_bounds = content.base_bounds;
                    meta.base_clip = content.base_clip;
                    ops_added = true;
                } else if meta.base_clip != content.base_clip {
                    patch = patch.with_property(PropertyUpdate::SetClip {
                        id: spec.id,
                        clip_rect: content.base_clip,
                    });
                    meta.base_clip = content.base_clip;
                    ops_added = true;
                }
                if meta.content_hash != content.content_hash || meta.content_key != content.key {
                    patch = patch.with_structural(StructuralOp::MarkContentDirty {
                        id: spec.id,
                        content_id: Some(content.key.0),
                    });
                    meta.content_hash = content.content_hash;
                    meta.content_key = content.key;
                    ops_added = true;
                }
                if &*meta.resource_fences != spec.resource_fences.as_slice() {
                    let shared = Self::shared_resource_fences(
                        core::mem::take(&mut spec.resource_fences),
                        None,
                    );
                    patch = patch.with_structural(StructuralOp::UpdateResourceFences {
                        id: spec.id,
                        fences: Arc::clone(&shared),
                    });
                    meta.resource_fences = shared;
                    ops_added = true;
                }
                if &*meta.hit_regions != self.capture_pool.scratch_hit_regions.as_slice() {
                    // Keep the live layer's generation intact while replacing hit regions in
                    // place so an in-flight unconfirmed frame does not reject unchanged targets
                    // in the previously confirmed PresentedFrame (`StaleLayerGeneration`).
                    // Removed targets are unregistered from `TargetRegistry::live_targets` and
                    // bumped individually so reusing a TargetId cannot match stale frames.
                    let generation = meta.generation;
                    let shared =
                        Self::shared_hit_regions(&self.capture_pool.scratch_hit_regions, None);
                    self.bump_removed_target_generations(&meta.hit_regions, &shared);
                    patch = patch.with_structural(StructuralOp::ReplaceHitRegions {
                        id: spec.id,
                        generation,
                        hit_regions: Arc::clone(&shared),
                    });
                    meta.hit_regions = shared;
                    ops_added = true;
                }
                if meta.translation.x.to_bits() != spec.translation.x.to_bits()
                    || meta.translation.y.to_bits() != spec.translation.y.to_bits()
                {
                    patch = patch.with_property(PropertyUpdate::SetTranslation {
                        id: spec.id,
                        target: spec.translation,
                        spring: spec.translation_spring,
                    });
                    meta.translation = spec.translation;
                    ops_added = true;
                }
                if meta.opacity.to_bits() != spec.opacity.to_bits()
                    || meta.force_isolated != spec.force_isolated
                {
                    patch = patch.with_property(PropertyUpdate::SetOpacity {
                        id: spec.id,
                        target: spec.opacity,
                        spring: spec.opacity_spring,
                        force_isolated: Some(spec.force_isolated),
                    });
                    meta.opacity = spec.opacity;
                    meta.force_isolated = spec.force_isolated;
                    ops_added = true;
                }
                if meta.pinned_for_composition != spec.pinned_for_composition {
                    patch = patch.with_property(PropertyUpdate::SetPinnedForComposition {
                        id: spec.id,
                        pinned: spec.pinned_for_composition,
                    });
                    meta.pinned_for_composition = spec.pinned_for_composition;
                    ops_added = true;
                }
                if let Some(sc) = spec.scroll {
                    if meta.scroll.map(|m| m.populated) != Some(sc.populated) {
                        patch = patch.with_property(PropertyUpdate::SetPopulatedRange {
                            id: spec.id,
                            populated: sc.populated,
                        });
                        ops_added = true;
                    }
                    meta.scroll = Some(sc);
                }
                if let Some((seq, velocity)) = spec.scroll_impulse
                    && meta.last_scroll_impulse_seq != Some(seq)
                    && spec.scroll.is_some()
                {
                    patch = patch.with_property(PropertyUpdate::ScrollImpulse {
                        id: spec.id,
                        velocity,
                        decay: spec.scroll.map(|s| s.decay),
                    });
                    meta.last_scroll_impulse_seq = Some(seq);
                    ops_added = true;
                }
                meta.independent_present = spec.independent_present;
                self.committed.insert(spec.id, meta);
            }
            self.contents.push(content);
        }

        if self.committed_order != live_ids && live_ids.len() > 1 {
            for (new_index, &id) in live_ids.iter().enumerate() {
                patch = patch.with_structural(StructuralOp::Reorder { id, new_index });
            }
            ops_added = true;
        }
        live_ids.clear();
        self.capture_pool.scratch_live_ids = live_ids;

        self.last_commit_had_ops = ops_added;
        if !ops_added {
            return self.sample_or_latest(now_s);
        }
        self.next_seq = self.next_seq.wrapping_add(1);
        self.scene_gen = self.scene_gen.next();
        match self.submit_patch_checked(patch, now_s) {
            Ok(frame) => frame.or_else(|| self.latest_frame()),
            Err(disconnected) => {
                #[cfg(not(target_arch = "wasm32"))]
                if disconnected {
                    self.fallback_to_inline_executor();
                }
                #[cfg(target_arch = "wasm32")]
                let _ = disconnected;
                self.needs_snapshot = true;
                self.rebuild_snapshot_from_live(now_s)
            }
        }
    }
}
