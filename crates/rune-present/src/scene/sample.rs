//! Per-frame sampling of retained layers into a [`PresentedFrame`] with exact old+new damage.

use rune_motion::Vec2;

use super::super::frame::{
    DamageReason, DamageRect, FrameStatus, FrameTiming, LayerSample, PresentedFrame, TimestampKind,
};
use super::super::geom::ClampedEdges;
use super::super::layer::{PrevLayerVisual, build_hit_order, push_layer_damage};
use super::super::types::{CompositingMode, FrameId, ResourceFence};
use super::{CommittedScene, SampleOutcome};

impl CommittedScene {
    /// Evaluates every retained layer at `sample_time_s`, computes old+new dirty rects, builds
    /// the front-to-back hit-order list matching drawn bounds, and emits scroll reports and
    /// prefetch advisories. Caller owns GPU in-flight fence pinning for the returned frame.
    pub(crate) fn sample_frame(
        &mut self,
        frame_id: FrameId,
        sample_time_s: f64,
        target_present_s: f64,
    ) -> SampleOutcome {
        let mut samples = Vec::with_capacity(self.layers.len());
        let (mut damage, mut prefetch_hints) = (Vec::new(), Vec::new());
        let (mut scroll_reports, mut scroll_clamps) = (Vec::new(), 0u64);
        let mut frame_fences: Vec<ResourceFence> = Vec::new();
        let (mut fences_strictly_sorted, mut hit_cap) = (true, 0usize);
        let mut any_motion = false;

        let full_reset = core::mem::take(&mut self.full_damage_pending);
        if full_reset && !self.viewport.is_empty() {
            damage.push(DamageRect {
                rect: self.viewport,
                reason: DamageReason::FullReset,
            });
        }

        for (order, layer) in self.layers.iter_mut().enumerate() {
            let (opacity, op_moving) = layer.opacity.sample_and_settle(sample_time_s);
            let compositing = CompositingMode::for_opacity(opacity, layer.force_isolated);
            let (translation, trans_vel, trans_moving) = if layer.pinned_for_composition {
                (layer.pinned_translation, Vec2::ZERO, false)
            } else {
                layer.translation.sample_and_settle(sample_time_s)
            };
            let (mut scroll_offset, mut scroll_vel, mut clamped_edges, mut scroll_moving) =
                (Vec2::ZERO, Vec2::ZERO, ClampedEdges::NONE, false);
            let mut populated_scroll = None;
            if let Some(scroll) = &mut layer.scroll {
                let pop = scroll.populated();
                populated_scroll = Some(pop);
                if layer.pinned_for_composition {
                    scroll_offset = layer.pinned_scroll;
                } else {
                    let vp = layer.local_bounds.size();
                    let s = scroll.sample(sample_time_s, vp);
                    let clamped = s.clamped_edges.is_any();
                    scroll_clamps = scroll_clamps.saturating_add(u64::from(clamped));
                    if s.moved || clamped {
                        scroll_reports.push(scroll.make_report(layer.id, s.velocity));
                    }
                    prefetch_hints.extend(pop.prefetch_hint(
                        layer.id,
                        s.offset,
                        s.velocity,
                        vp,
                        self.prefetch_refill_s,
                    ));
                    (scroll_offset, scroll_vel, clamped_edges, scroll_moving) =
                        (s.offset, s.velocity, s.clamped_edges, s.still_moving);
                }
            }

            let layer_moving = op_moving || trans_moving || scroll_moving;
            any_motion |= layer_moving;

            let snapped_translation =
                self.snap_policy.snap_translation(translation, self.dpi_scale, trans_moving);
            let snapped_scroll_offset = populated_scroll.map_or(Vec2::ZERO, |_| {
                self.snap_policy.snap_scroll_offset(scroll_offset, self.dpi_scale, scroll_moving)
            });
            let screen_bounds = layer.local_bounds.translated(snapped_translation);
            let visible_bounds = screen_bounds.intersect(layer.clip_rect);

            let visual = PrevLayerVisual {
                order: order as u32,
                generation: layer.generation,
                content_rev: layer.content_rev,
                screen_bounds,
                visible_bounds,
                scroll_offset: snapped_scroll_offset,
                opacity,
                compositing,
            };
            if !full_reset {
                push_layer_damage(
                    layer.prev_visual.as_ref(),
                    &visual,
                    self.viewport,
                    &mut damage,
                );
            }
            layer.prev_visual = Some(visual);
            if visible_bounds.is_some() {
                hit_cap = hit_cap.saturating_add(layer.hit_regions.len());
            }
            if !layer.resource_fences.is_empty() {
                // `RetainedLayer::resource_fences` is strictly ascending via `dedup_fences`.
                debug_assert!(layer.resource_fences.windows(2).all(|w| w[0] < w[1]));
                if fences_strictly_sorted
                    && let (Some(&prev_last), Some(&next_first)) =
                        (frame_fences.last(), layer.resource_fences.first())
                {
                    fences_strictly_sorted = next_first > prev_last;
                }
                frame_fences.extend_from_slice(&layer.resource_fences);
            }

            samples.push(LayerSample {
                id: layer.id,
                content_id: layer.content_id,
                local_bounds: layer.local_bounds,
                clip_rect: layer.clip_rect,
                screen_bounds,
                visible_bounds,
                populated_scroll,
                translation,
                snapped_translation,
                translation_velocity: trans_vel,
                scroll_offset,
                snapped_scroll_offset,
                scroll_velocity: scroll_vel,
                compositing,
                opacity,
                generation: layer.generation,
                clamped_edges,
                has_active_motion: layer_moving,
                pinned_for_composition: layer.pinned_for_composition,
            });
        }

        if full_reset {
            self.removed_visuals.clear();
        } else {
            for (_, prev) in self.removed_visuals.drain(..) {
                if prev.opacity > 0.0
                    && let Some(rect) = prev.visible_bounds.and_then(|r| r.intersect(self.viewport))
                {
                    damage.push(DamageRect {
                        rect,
                        reason: DamageReason::LayerRemoved,
                    });
                }
            }
        }
        let hit_order = build_hit_order(&self.layers, &samples, self.viewport, hit_cap);
        if frame_fences.len() > 1 && !fences_strictly_sorted {
            rune_core::sort::small_sort_unstable_by(&mut frame_fences, |a, b| a < b);
            frame_fences.dedup();
        }
        self.update_gauge();

        SampleOutcome {
            frame: PresentedFrame {
                frame_id,
                scene_gen: self.scene_gen,
                surface_gen: self.surface_gen,
                device_gen: self.device_gen,
                dpi_scale: self.dpi_scale,
                viewport: self.viewport,
                timing: FrameTiming {
                    sample_time_s,
                    target_present_s,
                    confirmed_present_s: None,
                    kind: TimestampKind::Predicted,
                },
                status: FrameStatus::Submitted,
                layers: samples,
                hit_order,
                damage,
                prefetch_hints,
                resource_fences: frame_fences,
                has_active_motion: any_motion,
            },
            scroll_reports,
            scroll_clamps,
        }
    }
}
