//! Bounded ambient `loop_wake` deferral, shared `AnimSource` arm-time vs frame-time gating,
//! and granular `UnrelatedDirtyOrCommit` rejection telemetry for GPU pose-only scrolling.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use rune_motion::Vec2;
use rune_present::{PoseDirtySubreason, PoseNoArmedReason};

use super::{
    PACED_LOOP_ANIM_SOURCES, PoseGateRejectAction, PoseGateRejectInput,
    classify_pose_gate_rejection,
};
use crate::present::{PoseFastPathState, PoseRejectReason};
use crate::runtime::{AnimSource, RuntimeCore};

/// Maximum duration (seconds) a due paced ambient `loop_wake` (e.g. a 30 Hz `DotCycle` spinner or
/// `El::cycle` shimmer) may be deferred while an armed `PoseOnly` scroll frame is actively moving.
/// Once this window elapses or scrolling stops, `PoseOnly` yields so the spinner ticks promptly.
#[doc(hidden)]
pub const MAX_AMBIENT_LOOP_DEFER: f64 = 0.15;

/// Transient animation sources that remain eligible for bounded lazy pose arming across a gesture
/// (`has_continuous_pose_blocker` stays `false`), yet immediately veto `PoseOnly` whenever active
/// at arm time unless exempted by [`pose_blocking_anim_sources`] (such as overlay scrollbar fade).
pub(in crate::runtime::paint::retained) const IMMEDIATE_ARM_BLOCK_ANIM_SOURCES: u16 =
    AnimSource::TRACKS | AnimSource::LIVE;

/// Returns `true` when `raw_loop_wake` is due solely for recorded paced ambient loops, a
/// `PoseOnly` scroll layer is armed or requesting lazy arming for an unattempted stream revision
/// while actively advancing, and the overdue tick is strictly younger than [`MAX_AMBIENT_LOOP_DEFER`].
///
/// Caret blinks, animated raster images (`image_wake`), scroll/chrome hold wakes and rewind
/// resyncs (`scroll_hold_wake`), active videos, uncapped display-rate loops/icons, reduced motion,
/// and mixed deadlines (delayed starts, tooltip fades, dwell ends) are never deferred.
#[inline]
#[doc(hidden)]
pub fn can_defer_ambient_loop_wake(rt: &RuntimeCore, now_clock: f64) -> bool {
    if rt.reduced_motion
        || rt.motion.loops_active()
        || rt.paint.animated_icons()
        || rt.paint.videos_active()
        || rt.edit.caret_blink.is_pulsing()
        || rt
            .edit
            .caret_blink
            .due()
            .is_some_and(|(_, due)| due <= now_clock)
    {
        return false;
    }
    let Some(bridge) = rt.paint.present.as_deref() else {
        return false;
    };
    let armed_or_arming = bridge.armed_pose_layer().is_some()
        || (bridge.wants_lazy_pose_arm() && !bridge.already_attempted_arm_for_current_rev());
    if !armed_or_arming || rt.bridge_ready_is_deferred_touch_pan(bridge) {
        return false;
    }
    let active_pose_scroll = rt.has_active_pose_scroll_gesture()
        || rt.touch_pan_active()
        || bridge.has_pending_pose_wheel();
    if !active_pose_scroll {
        return false;
    }
    let Some((due, _)) = rt.motion.raw_loop_wake() else {
        return false;
    };
    if !due.is_finite()
        || !now_clock.is_finite()
        || due > now_clock
        || now_clock - due >= MAX_AMBIENT_LOOP_DEFER
    {
        return false;
    }
    if rt.motion.image_wake().is_some_and(|w| w.0 <= now_clock)
        || rt
            .motion
            .scroll_hold_wake()
            .is_some_and(|w| w.0 <= now_clock)
    {
        return false;
    }
    let Some(keep) = rt.paint.keep.get() else {
        return false;
    };
    if !keep.cycles.has_deferrable_ambient_loops() {
        return false;
    }
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    if rt.time_scale > 0.0 {
        let store = rt.scene.store();
        if keep.cycles.drawn_loops.iter().any(|&i| {
            rt.tree.get_node(i).is_some_and(|n| {
                store.node_time_scale(n.id) > 0.0
                    && rt.motion.loop_track(n.id).is_some_and(|tr| {
                        matches!(tr.spec().kind, rune_motion::LoopKind::Sequence(_))
                            && !tr.held(rt.reduced_motion)
                            && tr.pending_start(store.node_time(n.id)).is_some()
                    })
            })
        }) {
            return false;
        }
    }
    true
}

/// Returns the active `AnimSource` bitmask that vetoes a `PoseOnly` frame at `now_clock`.
///
/// Shared between `can_pose_only_frame_with_options`, `prepare_pose_arm_staging`, and
/// `try_passthrough_ineligible_scrollport_open` so open-time pass-through, arm-time gating,
/// and frame-time admission never drift (including overlay scroll-chrome opacity fades).
#[inline]
pub(in crate::runtime::paint::retained) fn pose_blocking_anim_sources(
    rt: &RuntimeCore,
    now_clock: f64,
    chrome_fade: bool,
    deferred_fill: bool,
) -> u16 {
    let allowed = rt.pose_frame_allowed_anim_sources(now_clock)
        | if chrome_fade { AnimSource::TRACKS } else { 0 }
        | if deferred_fill {
            AnimSource::VIRTUAL_FILL
        } else {
            0
        };
    rt.motion.anim_sources() & !allowed
}

/// Checks commit, input, live, shape, capture, caret-blink, loop-wake, and poll deadlines for
/// `PoseOnly`, returning the exact [`PoseDirtySubreason`] when a full frame must run.
pub(in crate::runtime::paint::retained) fn check_pose_dirty_gate(
    rt: &RuntimeCore,
    now_clock: f64,
    ignore_frame_poll_due: bool,
) -> Option<(PoseDirtySubreason, u16)> {
    if rt.needs_commit() {
        let sub = if rt.commit.dirty {
            PoseDirtySubreason::ViewDirty
        } else if rt.commit.relayout {
            PoseDirtySubreason::LayoutDirty
        } else if rt.patch_pending() || rt.commit.retained.has_pending_live() {
            PoseDirtySubreason::StyleOrPaintDirty
        } else {
            PoseDirtySubreason::Other
        };
        return Some((sub, 0));
    }
    if rt.has_pending_input() {
        return Some((PoseDirtySubreason::InputOrFocusDirty, 0));
    }
    if rt.live_pending() {
        return Some((PoseDirtySubreason::ViewDirty, 0));
    }
    let retained_range = rt.armed_retained_node_range();
    if rt.paint.repaint_pending
        || rt.has_dirty_active_or_retained_shape(retained_range)
        || rt.has_pending_frame_captures()
        || rt.has_pending_subtree_captures()
    {
        return Some((PoseDirtySubreason::StyleOrPaintDirty, 0));
    }
    let caret_blink_due = rt.edit.caret_blink.is_pulsing()
        || rt
            .edit
            .caret_blink
            .due()
            .is_some_and(|(_, due)| due <= now_clock);
    if caret_blink_due {
        return Some((PoseDirtySubreason::TextOrCaretDirty, 0));
    }
    if rt.motion.loop_wake().is_some_and(|w| w.0 <= now_clock)
        && !can_defer_ambient_loop_wake(rt, now_clock)
    {
        let sub = if rt.motion.image_wake().is_some_and(|w| w.0 <= now_clock) {
            PoseDirtySubreason::ImageOrAtlasDirty
        } else {
            PoseDirtySubreason::AnimationActive
        };
        return Some((sub, 0));
    }
    let frame_poll_due = !ignore_frame_poll_due
        && rt
            .frame
            .next_wake_deadline(rt.clock)
            .is_some_and(|due| due <= now_clock);
    if frame_poll_due
        || rt
            .non_frame_poll_wake_deadline()
            .is_some_and(|due| due <= now_clock)
    {
        return Some((PoseDirtySubreason::Other, 0));
    }
    None
}

/// Checks active animation sources for `PoseOnly`, returning the exact [`PoseDirtySubreason`] and
/// blocking `AnimSource` bitmask when an incompatible animation is running.
pub(in crate::runtime::paint::retained) fn check_pose_anim_gate(
    rt: &RuntimeCore,
    now_clock: f64,
    bridge_animating: bool,
    wheel_pose: bool,
    coast_pose: bool,
    deferred_fill: bool,
) -> Option<(PoseDirtySubreason, u16)> {
    let chrome_fade = rt.only_armed_chrome_opacity_tracks_active();
    let blocking = pose_blocking_anim_sources(rt, now_clock, chrome_fade, deferred_fill);
    if blocking != 0 {
        return Some((PoseDirtySubreason::AnimationActive, blocking));
    }
    if rt.animating
        && !bridge_animating
        && !coast_pose
        && !wheel_pose
        && !chrome_fade
        && !deferred_fill
    {
        let sources = rt.motion.anim_sources();
        let only_exempt_paced = sources != 0
            && rt.paced_loops_exempt_for_pose_frame(now_clock)
            && (sources & !PACED_LOOP_ANIM_SOURCES) == 0;
        if !only_exempt_paced {
            return Some((PoseDirtySubreason::AnimationActive, sources));
        }
    }
    None
}

/// Verifies right before staging `StagedPoseOp::ArmAndDraw` that a pending arm request will not
/// perform a doomed GPU arm upload:
/// - If a lazy scroll arm request is pending after scroll motion already stopped, clears
///   `lazy_pose_arm` so resting frames never stage `ArmAndDraw`.
/// - If a non-chrome `AnimSource::TRACKS` or `AnimSource::LIVE` source is currently active that
///   `can_pose_only_frame_with_options` would immediately reject on the next frame, defers arming
///   (preserving `lazy_pose_arm` for the remaining bounded commits while scrolling continues).
pub(in crate::runtime::paint::retained) fn prepare_pose_arm_staging(rt: &mut RuntimeCore) -> bool {
    let has_gesture = rt.has_active_pose_scroll_gesture() || rt.touch_pan_active();
    let now_clock = rt.now_clock();
    let (wants_lazy, independent_animating, pending_wheel, bridge_animating, candidate_chrome) = {
        let Some(bridge) = rt.paint.present.as_deref() else {
            return false;
        };
        let chrome = bridge
            .pose_state()
            .armed_or_pending()
            .and_then(|a| a.scroll_chrome)
            .or_else(|| {
                (bridge.contents.len() == 1)
                    .then(|| bridge.contents[0].scroll_chrome)
                    .flatten()
            });
        let animating = bridge.is_animating();
        (
            bridge.wants_lazy_pose_arm(),
            bridge.single_layer_wants_independent_present() && animating,
            bridge.has_pending_pose_wheel(),
            animating,
            chrome,
        )
    };
    if !wants_lazy && !independent_animating {
        return false;
    }
    let scroll_active = has_gesture || pending_wheel || bridge_animating;
    if wants_lazy && !scroll_active {
        if let Some(bridge) = rt.paint.present.as_deref_mut() {
            bridge.clear_lazy_pose_arm();
        }
        if !independent_animating {
            return false;
        }
    }
    let chrome_fade = candidate_chrome.is_some_and(|c| rt.only_chrome_opacity_tracks_active(c));
    let blocking = pose_blocking_anim_sources(rt, now_clock, chrome_fade, true);
    (blocking & IMMEDIATE_ARM_BLOCK_ANIM_SOURCES) == 0
}

/// Records the exact host/runtime gate rejection reason (plus granular `PoseDirtySubreason` and
/// blocking `AnimSource` mask for `UnrelatedDirtyOrCommit`) when a pose-eligible frame falls back
/// to `Full` at the frame gate.
#[cold]
#[inline(never)]
pub(in crate::runtime::paint::retained) fn record_pose_gate_rejection(
    rt: &mut RuntimeCore,
    wheel_only: bool,
    other_input: bool,
    runtime_pose: Result<(), PoseRejectReason>,
    resize_or_moving: bool,
    comp_or_srgb: bool,
) {
    let active_runtime_glide = rt.wheel_ease_pose_active() || rt.touch_coast_animating();
    let wheel_gesture = rt.wheel_gesture_active();
    let continuous_blocker = rt.has_continuous_pose_blocker();
    let transient_paced_loop_wake = !continuous_blocker
        && !other_input
        && !resize_or_moving
        && !comp_or_srgb
        && matches!(runtime_pose, Err(PoseRejectReason::UnrelatedDirtyOrCommit))
        && rt.is_transient_paced_loop_wake_tick();
    let (can_take_pose, was_armed, armed_none) = {
        let Some(bridge) = rt.paint.present.as_deref() else {
            return;
        };
        (
            bridge.can_take_pose_only_frame(),
            matches!(bridge.pose_state(), PoseFastPathState::Armed(_)),
            bridge.armed_pose_layer().is_none(),
        )
    };
    if !can_take_pose && !wheel_only && !active_runtime_glide && !(was_armed && wheel_gesture) {
        return;
    }
    let reason = match runtime_pose {
        Err(r) if r != PoseRejectReason::NoArmedLayer => r,
        _ if resize_or_moving => PoseRejectReason::DragOrResizeActive,
        _ if comp_or_srgb => PoseRejectReason::CompositorOrEffectPass,
        _ if other_input => PoseRejectReason::UnrelatedDirtyOrCommit,
        Err(r) => r,
        Ok(()) => PoseRejectReason::UnrelatedDirtyOrCommit,
    };
    if wheel_only && reason == PoseRejectReason::NoArmedLayer && !active_runtime_glide && armed_none
    {
        // Already counted during wheel dispatch by `route_wheel_*` / `note_wheel_rejected_for_pose`.
        return;
    }
    let dirty_detail = (reason == PoseRejectReason::UnrelatedDirtyOrCommit).then(|| {
        if matches!(runtime_pose, Err(PoseRejectReason::UnrelatedDirtyOrCommit)) {
            rt.check_pose_only_frame_with_options(false, false)
                .err()
                .and_then(|(_, detail)| detail)
                .unwrap_or((PoseDirtySubreason::Other, 0))
        } else if other_input {
            (PoseDirtySubreason::InputOrFocusDirty, 0)
        } else {
            (PoseDirtySubreason::Other, 0)
        }
    });
    let Some(bridge) = rt.paint.present.as_deref_mut() else {
        return;
    };
    let active_wheel_gesture = active_runtime_glide || wheel_only || can_take_pose || wheel_gesture;
    match classify_pose_gate_rejection(PoseGateRejectInput {
        reason,
        was_armed,
        active_wheel_gesture,
        continuous_blocker,
    }) {
        PoseGateRejectAction::DisarmAndRearm => {
            if transient_paced_loop_wake {
                let _ = bridge.invalidate_pose_transient_wake(reason, None, Vec2::ZERO);
            } else {
                let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
            }
            if let Some((sub, mask)) = dirty_detail {
                bridge.record_pose_dirty_subreason(sub, mask);
            }
            bridge.request_same_gesture_rearm();
        }
        PoseGateRejectAction::Disarm => {
            bridge.clear_lazy_pose_arm();
            let _ = bridge.invalidate_pose(reason, None, Vec2::ZERO);
            if let Some((sub, mask)) = dirty_detail {
                bridge.record_pose_dirty_subreason(sub, mask);
            }
        }
        PoseGateRejectAction::RecordOnly { rearm } => {
            if rearm {
                bridge.request_same_gesture_rearm();
            }
            if reason == PoseRejectReason::NoArmedLayer {
                let sub = match bridge.pose_state() {
                    PoseFastPathState::Reconcile { .. } => PoseNoArmedReason::Reconciling,
                    _ if bridge.contents.is_empty() => PoseNoArmedReason::NotCaptured,
                    _ => PoseNoArmedReason::NotYetCommitted,
                };
                bridge.record_pose_no_armed_rejection(sub);
            } else {
                bridge.record_pose_rejection(reason);
                if let Some((sub, mask)) = dirty_detail {
                    bridge.record_pose_dirty_subreason(sub, mask);
                }
            }
        }
    }
}
