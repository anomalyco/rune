#[cfg(any(feature = "retained-layers", test))]
use std::sync::Arc;

use rune_motion::Vec2;

use super::{PresentedFrameRing, RingSlot};
use crate::frame::{FrameStatus, PresentedFrame};
use crate::query::{
    CapturedGesture, HitOutcome, HitQuery, HitRejectReason, HitResult, HitStalenessPolicy,
    HitTimestampTrust, PointerQueryKind,
};
use crate::registry::TargetRegistry;
use crate::types::RetainedLayerId;

/// Resolves a non-captured pointer query against `frame.hit_order`, checking target/layer
/// staleness against `targets` and skipping entries blocked by `is_occluded`.
pub(crate) fn hit_test_frame_entries(
    frame: &PresentedFrame,
    trust: HitTimestampTrust,
    query: &HitQuery,
    targets: &TargetRegistry,
    mut is_occluded: impl FnMut(RetainedLayerId, Vec2) -> bool,
) -> HitOutcome {
    let reject_stale = query.staleness == HitStalenessPolicy::RejectStaleTargets;
    if reject_stale
        && let Some((target, expected)) = query.expected_target
        && let Err(reason) = targets.check_target(target, expected)
    {
        return HitOutcome::Rejected(reason);
    }
    for entry in &frame.hit_order {
        if !entry.clipped_rect.contains(query.point) || is_occluded(entry.layer, query.point) {
            continue;
        }
        if reject_stale
            && let Err(reason) = targets
                .check_layer(entry.layer, entry.layer_generation)
                .and_then(|()| targets.check_target(entry.target, entry.target_generation))
        {
            return HitOutcome::Rejected(reason);
        }
        return HitOutcome::Hit(HitResult {
            target: entry.target,
            target_generation: entry.target_generation,
            layer: entry.layer,
            layer_generation: entry.layer_generation,
            frame_id: frame.frame_id,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            dpi_scale: frame.dpi_scale,
            window_point: query.point,
            local_point: Vec2::new(
                query.point.x - entry.local_origin.x,
                query.point.y - entry.local_origin.y,
            ),
            trust,
            stationary: entry.stationary,
        });
    }
    HitOutcome::Miss {
        frame_id: frame.frame_id,
        trust,
    }
}

impl PresentedFrameRing {
    /// Resolves `query` against the frame actually shown to the user at `query.event_time_s`.
    /// Selects the exact eligible [`PresentedFrame`] and timestamp trust for `query` using the
    /// same rules as [`Self::hit_test`], without running target iteration.
    #[cfg(any(feature = "retained-layers", test))]
    pub(crate) fn select_frame_for_query(
        &self,
        query: &HitQuery,
    ) -> Result<(Arc<PresentedFrame>, HitTimestampTrust), HitRejectReason> {
        self.check_query(query)?;
        let slot = self.select_slot(query)?;
        Ok((Arc::clone(&slot.frame), slot.trust()))
    }

    /// Rejects non-finite queries and queries expecting a stale device or surface generation.
    fn check_query(&self, query: &HitQuery) -> Result<(), HitRejectReason> {
        if !query.point.x.is_finite()
            || !query.point.y.is_finite()
            || !query.event_time_s.is_finite()
        {
            return Err(HitRejectReason::InvalidInput);
        }
        if let Some(expected) = query.expected_device_gen
            && expected != self.current_device_gen
        {
            return Err(HitRejectReason::StaleDeviceGeneration {
                expected,
                actual: self.current_device_gen,
            });
        }
        if let Some(expected) = query.expected_surface_gen
            && expected != self.current_surface_gen
        {
            return Err(HitRejectReason::StaleSurfaceGeneration {
                expected,
                actual: self.current_surface_gen,
            });
        }
        Ok(())
    }

    pub fn hit_test(&self, query: &HitQuery, targets: &TargetRegistry) -> HitOutcome {
        self.try_hit_test(query, targets)
            .unwrap_or_else(HitOutcome::Rejected)
    }

    fn try_hit_test(
        &self,
        query: &HitQuery,
        targets: &TargetRegistry,
    ) -> Result<HitOutcome, HitRejectReason> {
        self.check_query(query)?;
        let reject_stale = query.staleness == HitStalenessPolicy::RejectStaleTargets;
        if reject_stale {
            if let Some((target, expected)) = query.expected_target {
                targets.check_target(target, expected)?;
            }
            if let PointerQueryKind::CapturedMove { capture } = query.kind {
                targets.check_layer(capture.layer, capture.layer_generation)?;
                targets.check_target(capture.target, capture.target_generation)?;
            }
        }

        let slot = self.select_slot(query)?;
        if let PointerQueryKind::CapturedMove { capture } = query.kind {
            return Ok(self.resolve_captured_move(slot, query, capture, targets));
        }

        Ok(hit_test_frame_entries(
            &slot.frame,
            slot.trust(),
            query,
            targets,
            |_, _| false,
        ))
    }

    fn resolve_captured_move(
        &self,
        slot: &RingSlot,
        query: &HitQuery,
        capture: CapturedGesture,
        targets: &TargetRegistry,
    ) -> HitOutcome {
        let frame = &slot.frame;
        let base_confirmed = slot.is_confirmed();
        let base_trust = slot.trust();

        let (base_origin, stationary) = if let Some(entry) = frame
            .hit_order
            .iter()
            .find(|e| e.layer == capture.layer && e.target == capture.target)
        {
            if entry.layer_generation != capture.layer_generation {
                return HitOutcome::Rejected(HitRejectReason::StaleLayerGeneration {
                    layer: capture.layer,
                    expected: capture.layer_generation,
                    current: entry.layer_generation,
                });
            }
            if entry.target_generation != capture.target_generation {
                return HitOutcome::Rejected(HitRejectReason::StaleTargetGeneration {
                    target: capture.target,
                    expected: capture.target_generation,
                    current: entry.target_generation,
                });
            }
            (entry.local_origin, entry.stationary)
        } else if let Some(local_rect) = query.captured_local_rect
            && let Some(ls) = frame.layer(capture.layer)
        {
            if ls.generation != capture.layer_generation {
                return HitOutcome::Rejected(HitRejectReason::StaleLayerGeneration {
                    layer: capture.layer,
                    expected: capture.layer_generation,
                    current: ls.generation,
                });
            }
            let stationary = capture.stationary
                || targets.is_target_stationary(capture.target, capture.target_generation);
            let origin = if stationary {
                Vec2::new(
                    ls.screen_bounds.x + local_rect.x,
                    ls.screen_bounds.y + local_rect.y,
                )
            } else {
                Vec2::new(
                    ls.screen_bounds.x - ls.snapped_scroll_offset.x + local_rect.x,
                    ls.screen_bounds.y - ls.snapped_scroll_offset.y + local_rect.y,
                )
            };
            (origin, stationary)
        } else {
            return HitOutcome::Miss {
                frame_id: frame.frame_id,
                trust: base_trust,
            };
        };

        let raw_dt = (query.event_time_s - slot.display_time_s()).max(0.0);
        let clamped_dt = raw_dt.min(self.max_extrapolation_s);
        let mut extrapolated_origin = base_origin;
        let mut extrapolated_motion = false;

        if clamped_dt > 0.0
            && let Some(ls) = frame.layer(capture.layer)
            && !ls.pinned_for_composition
        {
            let dt = clamped_dt as f32;
            let trans_dx = ls.translation_velocity.x * dt;
            let trans_dy = ls.translation_velocity.y * dt;
            let (scroll_dx, scroll_dy) = if !stationary
                && let Some(pop) = ls.populated_scroll
            {
                let raw_scroll = Vec2::new(
                    ls.scroll_offset.x + ls.scroll_velocity.x * dt,
                    ls.scroll_offset.y + ls.scroll_velocity.y * dt,
                );
                let (clamped_scroll, _) = pop.clamp_offset(raw_scroll, ls.local_bounds.size());
                (
                    clamped_scroll.x - ls.scroll_offset.x,
                    clamped_scroll.y - ls.scroll_offset.y,
                )
            } else {
                (0.0, 0.0)
            };
            if trans_dx != 0.0 || trans_dy != 0.0 || scroll_dx != 0.0 || scroll_dy != 0.0 {
                extrapolated_motion = true;
                extrapolated_origin = Vec2::new(
                    base_origin.x + trans_dx - scroll_dx,
                    base_origin.y + trans_dy - scroll_dy,
                );
            }
        }

        let trust = if extrapolated_motion {
            HitTimestampTrust::Extrapolated {
                clamped_dt_s: clamped_dt,
                was_clamped: raw_dt > self.max_extrapolation_s,
                base_confirmed,
            }
        } else {
            base_trust
        };

        HitOutcome::Hit(HitResult {
            target: capture.target,
            target_generation: capture.target_generation,
            layer: capture.layer,
            layer_generation: capture.layer_generation,
            frame_id: frame.frame_id,
            scene_gen: frame.scene_gen,
            surface_gen: frame.surface_gen,
            device_gen: frame.device_gen,
            dpi_scale: frame.dpi_scale,
            window_point: query.point,
            local_point: Vec2::new(
                query.point.x - extrapolated_origin.x,
                query.point.y - extrapolated_origin.y,
            ),
            trust,
            stationary,
        })
    }

    fn select_slot(&self, query: &HitQuery) -> Result<&RingSlot, HitRejectReason> {
        if let Some(frame_id) = query.frame_hint {
            let Some(slot) = self.slot(frame_id) else {
                return Err(HitRejectReason::FrameNotFound { frame_id });
            };
            if slot.is_discarded() {
                return Err(HitRejectReason::FrameDiscarded { frame_id });
            }
            if slot.frame.device_gen != self.current_device_gen {
                return Err(HitRejectReason::StaleDeviceGeneration {
                    expected: slot.frame.device_gen,
                    actual: self.current_device_gen,
                });
            }
            if slot.frame.surface_gen != self.current_surface_gen {
                return Err(HitRejectReason::StaleSurfaceGeneration {
                    expected: slot.frame.surface_gen,
                    actual: self.current_surface_gen,
                });
            }
            if !slot.is_confirmed() && !query.allow_predicted_fallback {
                return Err(HitRejectReason::UnconfirmedFrameOnly);
            }
            let frame_time_s = slot.display_time_s();
            if frame_time_s > query.event_time_s {
                return Err(HitRejectReason::FutureFrameHint {
                    frame_id,
                    event_time_s: query.event_time_s,
                    frame_time_s,
                });
            }
            return Ok(slot);
        }

        let mut best_confirmed: Option<&RingSlot> = None;
        let mut best_submitted: Option<&RingSlot> = None;
        let mut oldest_time: Option<f64> = None;

        for slot in &self.slots {
            if slot.is_discarded()
                || slot.frame.surface_gen != self.current_surface_gen
                || slot.frame.device_gen != self.current_device_gen
            {
                continue;
            }
            let t = slot.display_time_s();
            oldest_time = Some(oldest_time.map_or(t, |prev| prev.min(t)));
            if t > query.event_time_s {
                continue;
            }
            // Prefer the newest eligible FrameId so an earlier frame with a late host target
            // deadline can never mask a newer eligible frame while idle or unconfirmed.
            let better = |cur: Option<&RingSlot>| match cur {
                None => true,
                Some(prev) => {
                    slot.frame.frame_id > prev.frame.frame_id
                        || (slot.frame.frame_id == prev.frame.frame_id && t > prev.display_time_s())
                }
            };
            match slot.status {
                FrameStatus::Confirmed if better(best_confirmed) => best_confirmed = Some(slot),
                FrameStatus::Submitted if better(best_submitted) => best_submitted = Some(slot),
                _ => {}
            }
        }

        if let Some(conf) = best_confirmed {
            // Bound preference for stale confirmed frames: if a newer submitted frame is already
            // at or past its predicted scanout deadline and `conf` has aged past `max_confirm_lag_s`
            // without a discard signal (e.g. overwritten platform feedback after a stall), prefer
            // the newer frame explicitly tagged `HitTimestampTrust::Predicted`.
            if query.allow_predicted_fallback
                && let Some(sub) = best_submitted
                && sub.frame.frame_id > conf.frame.frame_id
                && query.event_time_s - conf.display_time_s() > self.max_confirm_lag_s
            {
                return Ok(sub);
            }
            return Ok(conf);
        }
        if let Some(sub) = best_submitted {
            if query.allow_predicted_fallback {
                return Ok(sub);
            }
            return Err(HitRejectReason::UnconfirmedFrameOnly);
        }
        if let Some(oldest) = oldest_time
            && query.event_time_s < oldest
            && self.evicted_any
        {
            return Err(HitRejectReason::HistoryEvicted {
                event_time_s: query.event_time_s,
                oldest_time_s: oldest,
            });
        }
        Err(HitRejectReason::NoPresentedFrame)
    }
}
