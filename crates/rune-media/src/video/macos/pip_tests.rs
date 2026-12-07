use super::{
    PipEffect, PipEvent, PipPhase, PipSlot, can_enter_pip_gate, evictable_guard, layer_bounds,
    step_pip,
};
use crate::video::Kind;
use std::time::Duration;

fn collect(phase: &mut PipPhase, event: PipEvent) -> Vec<PipEffect> {
    step_pip(phase, event).into_iter().collect()
}

#[test]
fn can_enter_gate_rejects_audio_headless_failed_and_unsupported() {
    assert!(!can_enter_pip_gate(Kind::Audio, true, false, true, PipPhase::Ready));
    assert!(!can_enter_pip_gate(Kind::Video, false, false, true, PipPhase::Ready));
    assert!(!can_enter_pip_gate(Kind::Video, true, true, true, PipPhase::Ready));
    assert!(!can_enter_pip_gate(Kind::Video, true, false, false, PipPhase::Ready));
    assert!(!can_enter_pip_gate(Kind::Video, true, false, true, PipPhase::Detached));
    assert!(!can_enter_pip_gate(
        Kind::Video,
        true,
        false,
        true,
        PipPhase::Preparing { start_when_possible: false }
    ));
    assert!(!can_enter_pip_gate(
        Kind::Video,
        true,
        false,
        true,
        PipPhase::Preparing { start_when_possible: true }
    ));

    assert!(can_enter_pip_gate(Kind::Video, true, false, true, PipPhase::Ready));
    assert!(can_enter_pip_gate(
        Kind::Video,
        true,
        false,
        true,
        PipPhase::Starting { cancel: false }
    ));
    assert!(can_enter_pip_gate(
        Kind::Video,
        true,
        false,
        true,
        PipPhase::Active { possible: true }
    ));
    assert!(!can_enter_pip_gate(
        Kind::Video,
        true,
        false,
        true,
        PipPhase::Active { possible: false }
    ));
}

#[test]
fn full_lifecycle_start_stop_and_non_optimistic_active_state() {
    let mut phase = PipPhase::default();
    assert_eq!(phase, PipPhase::Detached);
    assert!(!phase.is_active());
    assert!(!phase.can_enter());
    assert!(!phase.pins_player());

    // Attached before controller reports ready.
    assert_eq!(collect(&mut phase, PipEvent::Attached { possible: false }), vec![]);
    assert_eq!(phase, PipPhase::Preparing { start_when_possible: false });
    assert!(!phase.can_enter());

    // KVO reports pictureInPicturePossible = YES -> wakes views so PiP button appears.
    assert_eq!(collect(&mut phase, PipEvent::PossibleChanged(true)), vec![PipEffect::WakeViews]);
    assert_eq!(phase, PipPhase::Ready);
    assert!(phase.can_enter());
    assert!(!phase.is_active());

    // Request start: sends command, unparks, resets stall, stays non-optimistically inactive.
    assert_eq!(
        collect(&mut phase, PipEvent::RequestStart),
        vec![PipEffect::Unpark, PipEffect::ResetStall, PipEffect::StartController]
    );
    assert_eq!(phase, PipPhase::Starting { cancel: false });
    assert!(!phase.is_active());
    assert!(phase.pins_player());
    assert!(phase.suppresses_stall_recovery());

    // Duplicate RequestStart is a no-op.
    assert_eq!(collect(&mut phase, PipEvent::RequestStart), vec![]);

    // Delegate didStart flips active = true and wakes views.
    assert_eq!(
        collect(&mut phase, PipEvent::DidStart),
        vec![PipEffect::Unpark, PipEffect::ResetStall, PipEffect::WakeViews]
    );
    assert_eq!(phase, PipPhase::Active { possible: true });
    assert!(phase.is_active());
    assert!(phase.pins_player());
    assert!(phase.suppresses_stall_recovery());

    // Duplicate DidStart does not spam wakes.
    assert_eq!(collect(&mut phase, PipEvent::DidStart), vec![]);

    // Restore UI callback keeps Active and wakes views.
    assert_eq!(collect(&mut phase, PipEvent::RestoreUi), vec![PipEffect::WakeViews]);
    assert!(phase.is_active());

    // Request stop waits for didStop before clearing is_active.
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![PipEffect::StopController]);
    assert_eq!(phase, PipPhase::Stopping { possible: true });
    assert!(phase.is_active());
    assert!(phase.pins_player());

    // Duplicate RequestStop is a no-op.
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![]);

    // Delegate didStop clears active, resets stall, re-evaluates parking, wakes views.
    assert_eq!(
        collect(&mut phase, PipEvent::DidStop { possible: true }),
        vec![PipEffect::ResetStall, PipEffect::MaybePark, PipEffect::WakeViews]
    );
    assert_eq!(phase, PipPhase::Ready);
    assert!(!phase.is_active());
    assert!(!phase.pins_player());
    assert!(!phase.suppresses_stall_recovery());
}

#[test]
fn request_while_preparing_starts_once_possible_or_cancels_cleanly() {
    let mut phase = PipPhase::Preparing { start_when_possible: false };

    assert_eq!(collect(&mut phase, PipEvent::RequestStart), vec![PipEffect::Unpark]);
    assert_eq!(phase, PipPhase::Preparing { start_when_possible: true });
    assert!(phase.pins_player());
    assert!(!phase.suppresses_stall_recovery());

    // Cancelling before becoming possible unpins and allows parking.
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![PipEffect::MaybePark]);
    assert_eq!(phase, PipPhase::Preparing { start_when_possible: false });
    assert!(!phase.pins_player());

    // Queue start again; when KVO reports possible, start immediately.
    assert_eq!(collect(&mut phase, PipEvent::RequestStart), vec![PipEffect::Unpark]);
    assert_eq!(
        collect(&mut phase, PipEvent::PossibleChanged(true)),
        vec![PipEffect::ResetStall, PipEffect::StartController, PipEffect::WakeViews]
    );
    assert_eq!(phase, PipPhase::Starting { cancel: false });

    // If a second request_picture_in_picture() observes PossibleChanged(true) before stepping
    // RequestStart, merging both effect lists preserves StartController without duplicating it.
    let mut race = PipPhase::Preparing { start_when_possible: true };
    let mut merged = collect(&mut race, PipEvent::PossibleChanged(true));
    merged.extend(collect(&mut race, PipEvent::RequestStart));
    assert_eq!(merged.iter().filter(|e| **e == PipEffect::StartController).count(), 1);
    assert_eq!(race, PipPhase::Starting { cancel: false });
}

#[test]
fn cancel_during_starting_never_flickers_active_and_stops_on_did_start() {
    let mut phase = PipPhase::Ready;
    assert_eq!(
        collect(&mut phase, PipEvent::RequestStart),
        vec![PipEffect::Unpark, PipEffect::ResetStall, PipEffect::StartController]
    );
    assert_eq!(phase, PipPhase::Starting { cancel: false });

    // Exit requested before didStart arrives.
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![]);
    assert_eq!(phase, PipPhase::Starting { cancel: true });
    assert!(!phase.is_active());

    // When AVKit finishes starting, immediately issue StopController.
    assert_eq!(
        collect(&mut phase, PipEvent::DidStart),
        vec![
            PipEffect::Unpark,
            PipEffect::ResetStall,
            PipEffect::StopController,
            PipEffect::WakeViews,
        ]
    );
    assert_eq!(phase, PipPhase::Stopping { possible: true });

    // User-requested re-start clears cancel flag before didStart.
    let mut phase2 = PipPhase::Starting { cancel: true };
    assert_eq!(collect(&mut phase2, PipEvent::RequestStart), vec![]);
    assert_eq!(phase2, PipPhase::Starting { cancel: false });
}

#[test]
fn failed_to_start_and_user_close_and_detach_transitions() {
    // FailedToStart while still possible returns to Ready (can_enter unchanged).
    let mut phase = PipPhase::Starting { cancel: false };
    assert_eq!(
        collect(&mut phase, PipEvent::FailedToStart { possible: true }),
        vec![PipEffect::MaybePark]
    );
    assert_eq!(phase, PipPhase::Ready);
    assert!(!phase.is_active());
    assert!(!phase.pins_player());

    // FailedToStart when no longer possible wakes views because can_enter flipped false.
    let mut phase = PipPhase::Starting { cancel: false };
    assert_eq!(
        collect(&mut phase, PipEvent::FailedToStart { possible: false }),
        vec![PipEffect::MaybePark, PipEffect::WakeViews]
    );
    assert_eq!(phase, PipPhase::Preparing { start_when_possible: false });

    // User closes floating PiP window directly without exit_picture_in_picture().
    let mut phase = PipPhase::Active { possible: true };
    assert_eq!(
        collect(&mut phase, PipEvent::DidStop { possible: false }),
        vec![PipEffect::ResetStall, PipEffect::MaybePark, PipEffect::WakeViews]
    );
    assert_eq!(phase, PipPhase::Preparing { start_when_possible: false });
    assert!(!phase.is_active());

    // Detach while Active wakes views; detach while Preparing does not.
    let mut active = PipPhase::Active { possible: true };
    assert_eq!(collect(&mut active, PipEvent::Detached), vec![PipEffect::WakeViews]);
    assert_eq!(active, PipPhase::Detached);

    let mut prep = PipPhase::Preparing { start_when_possible: false };
    assert_eq!(collect(&mut prep, PipEvent::Detached), vec![]);
    assert_eq!(prep, PipPhase::Detached);

    // Late delegate events after Detached are no-ops.
    assert_eq!(collect(&mut prep, PipEvent::DidStop { possible: true }), vec![]);
    assert_eq!(collect(&mut prep, PipEvent::FailedToStart { possible: true }), vec![]);
}

#[test]
fn eviction_guard_protects_only_pinned_pip_phases() {
    let cases = [
        (PipPhase::Detached, true),
        (PipPhase::Preparing { start_when_possible: false }, true),
        (PipPhase::Preparing { start_when_possible: true }, false),
        (PipPhase::Ready, true),
        (PipPhase::Starting { cancel: false }, false),
        (PipPhase::Starting { cancel: true }, false),
        (PipPhase::Active { possible: true }, false),
        (PipPhase::Active { possible: false }, false),
        (PipPhase::Stopping { possible: true }, false),
    ];
    for (phase, expected_when_base_true) in cases {
        assert_eq!(evictable_guard(true, phase), expected_when_base_true, "{phase:?}");
        assert!(!evictable_guard(false, phase), "{phase:?}");
    }
}

#[test]
fn stall_tracker_never_kills_player_during_or_right_after_pip() {
    #[cfg(target_os = "macos")]
    use crate::video::macos::playback::{
        STALL_NUDGE_DELAY, STALL_RECREATE_DELAY, StallAction, StallSample, StallTracker,
    };
    #[cfg(not(target_os = "macos"))]
    use crate::video::mac_playback::{
        STALL_NUDGE_DELAY, STALL_RECREATE_DELAY, StallAction, StallSample, StallTracker,
    };

    let t0 = rune_core::time::now();
    let mut tracker = StallTracker::default();
    tracker.note_start(5.0, t0);

    // Inline frames stop polling for 10 minutes while in PiP: StallTracker stays quiet and resets.
    let later = t0 + Duration::from_secs(600);
    let pip_sample = StallSample {
        is_local_video: true,
        desired_rate: 1.0,
        current: 5.0,
        raw_item_time: None,
        duration: 1200.0,
        did_play_to_end: false,
        pip_active: true,
        now: later,
    };
    assert_eq!(tracker.observe(pip_sample), StallAction::None);

    // First inline poll right after leaving PiP re-anchors instead of recreating immediately.
    let after_exit = later + Duration::from_millis(16);
    assert_eq!(
        tracker.observe(StallSample { pip_active: false, now: after_exit, ..pip_sample }),
        StallAction::None
    );
    // Normal stall detection resumes once back inline past the threshold.
    assert_eq!(
        tracker.observe(StallSample {
            pip_active: false,
            now: after_exit + STALL_NUDGE_DELAY,
            ..pip_sample
        }),
        StallAction::Nudge
    );
    assert_eq!(
        tracker.observe(StallSample {
            pip_active: false,
            now: after_exit + STALL_RECREATE_DELAY,
            ..pip_sample
        }),
        StallAction::Recreate
    );
}

#[test]
fn pip_slot_and_layer_bounds_helpers() {
    let slot = PipSlot::default();
    assert!(!slot.is_interested());
    assert!(!slot.is_active());
    assert!(!slot.pins_player());
    slot.mark_interested();
    assert!(slot.is_interested());
    let attached: Vec<_> = slot.step(PipEvent::Attached { possible: true }).into_iter().collect();
    assert_eq!(attached, vec![PipEffect::WakeViews]);
    assert_eq!(slot.phase(), PipPhase::Ready);

    assert_eq!(layer_bounds(None), (320.0, 180.0));
    assert_eq!(layer_bounds(Some((0, 0))), (320.0, 180.0));
    assert_eq!(layer_bounds(Some((0, 1080))), (320.0, 180.0));
    assert_eq!(layer_bounds(Some((1920, 1080))), (1920.0, 1080.0));
}