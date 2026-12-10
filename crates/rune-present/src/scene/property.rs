//! Property-update application (translation, opacity, clip, scroll) for [`CommittedScene`].

use rune_motion::Vec2;

use super::super::patch::PropertyUpdate;
use super::{CommittedScene, PatchSceneResult, bump_nonzero};

impl CommittedScene {
    pub(super) fn apply_property(
        &mut self,
        prop: PropertyUpdate,
        now_s: f64,
        out: &mut PatchSceneResult,
    ) {
        let Some(&idx) = self.index_by_id.get(&prop.layer_id()) else {
            return;
        };
        let next_epoch_ref = &mut self.next_scroll_epoch;
        let layer = &mut self.layers[idx];
        let viewport = layer.local_bounds.size();
        match prop {
            PropertyUpdate::SetTranslation { target, spring, .. } => {
                layer.translation.retarget(now_s, target, spring);
            }
            PropertyUpdate::SetOpacity {
                target,
                spring,
                force_isolated,
                ..
            } => {
                layer.force_isolated = force_isolated.unwrap_or(layer.force_isolated);
                layer.opacity.retarget(now_s, target, spring);
            }
            PropertyUpdate::SetClip { clip_rect, .. } => layer.clip_rect = clip_rect,
            PropertyUpdate::SetPopulatedRange { populated, .. } => {
                if let Some(scroll) = &mut layer.scroll {
                    let (moved, edges) = scroll.set_populated(populated, viewport);
                    out.record_scroll(scroll, layer.id, moved, edges, Vec2::ZERO);
                }
            }
            PropertyUpdate::SetPinnedForComposition { pinned, .. } => {
                if pinned && !layer.pinned_for_composition {
                    layer.pinned_translation = layer.translation.sample(now_s).0;
                    layer.pinned_scroll = layer
                        .scroll
                        .as_ref()
                        .map_or(Vec2::ZERO, |s| s.peek_offset(now_s, viewport));
                }
                layer.pinned_for_composition = pinned;
            }
            PropertyUpdate::ScrollDelta { delta, .. } => {
                if !layer.pinned_for_composition
                    && let Some(scroll) = &mut layer.scroll
                {
                    let (moved, edges) = scroll.apply_delta(delta, now_s, viewport);
                    out.record_scroll(scroll, layer.id, moved, edges, Vec2::ZERO);
                }
            }
            PropertyUpdate::ScrollImpulse {
                velocity, decay, ..
            } => {
                if !layer.pinned_for_composition
                    && let Some(scroll) = &mut layer.scroll
                {
                    let (moved, edges, vel) =
                        scroll.start_momentum(velocity, decay, now_s, viewport);
                    out.record_scroll(scroll, layer.id, moved, edges, vel);
                }
            }
            PropertyUpdate::StopScrollMomentum { .. } => {
                if let Some(scroll) = &mut layer.scroll {
                    let s = scroll.stop_momentum(now_s, viewport);
                    out.record_scroll(scroll, layer.id, s.moved, s.clamped_edges, Vec2::ZERO);
                }
            }
            PropertyUpdate::ScrollCommit { correction, .. } => {
                if !layer.pinned_for_composition
                    && let Some(scroll) = &mut layer.scroll
                {
                    let res = scroll.apply_commit_correction(correction, now_s, viewport, || {
                        bump_nonzero(next_epoch_ref)
                    });
                    if res.accepted {
                        let report = res
                            .emit_report
                            .then(|| scroll.make_report(layer.id, res.velocity));
                        out.push_scroll(report, res.clamped_edges.is_any());
                    }
                }
            }
        }
    }
}
