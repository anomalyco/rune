use super::{
    PipEffect, PipEvent, PipPhase, PipPlaybackSnapshot, PipPlaybackSync, PipSlot,
    apply_pip_control_sync, can_enter_pip_gate, classify_pip_playback_sync, evictable_guard,
    layer_bounds, step_pip,
};
use crate::video::phases::{Event, FrameCursor, Item, Run, Settle, Stage, step};
use crate::video::turn::{self, Port};
use crate::video::{Control, Kind, Meta, PlayerState};
use rune_core::machine::Attempt;
use rune_core::time::Instant;
use std::time::Duration;

fn collect(phase: &mut PipPhase, event: PipEvent) -> Vec<PipEffect> {
    step_pip(phase, event).into_iter().collect()
}

fn ready_playing_control(now: Instant, rate: f32, time: f64, duration: f64) -> Control {
    let mut c = Control::default();
    c.open(Ok(Meta { duration, size: Some((640, 360)), frame: Some(1.0 / 30.0), sound: true }));
    c.rate = rate;
    c.time = time;
    c.run = Run::Playing { anchor: None };
    c.stage = Stage::Ready {
        created: now,
        muted: c.muted,
        volume: c.volume,
        output: c.output_generation,
        rate,
        settle: Settle::Still,
        shown_at: time,
        has_shown: true,
        cursor: FrameCursor::OffBoundary,
    };
    c
}

fn base_snapshot() -> PipPlaybackSnapshot {
    PipPlaybackSnapshot {
        control_playing: true,
        control_paused: false,
        has_pending_control: false,
        applied_rate: Some(1.0),
        desired_rate: 1.0,
        has_pending_seek: false,
        av_waiting: false,
        av_paused: false,
        av_playing: true,
        av_rate: 1.0,
        did_play_to_end: false,
        current: 3.5,
        duration: 10.0,
    }
}

struct RecordingPort {
    current: f64,
    set_rates: Vec<f32>,
    stopped_calls: usize,
}

impl Port for RecordingPort {
    fn on_main(&mut self) -> bool { true }
    fn take_poster(&mut self) -> Option<(Attempt, Result<Meta, String>)> { None }
    fn show_poster(&mut self, _: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> { Ok(None) }
    fn ask_poster(&mut self, _: f64, _: Attempt) {}
    fn make_player(&mut self) -> Result<Instant, String> { Ok(rune_core::time::now()) }
    fn drop_player(&mut self) {}
    fn unpark(&mut self) {}
    fn item(&self) -> Item { Item::Ready }
    fn orient(&mut self) {}
    fn item_facts(&self) -> Meta {
        Meta { duration: 10.0, size: Some((640, 360)), frame: Some(1.0 / 30.0), sound: true }
    }
    fn alive(&self) -> bool { true }
    fn set_muted(&mut self, _: bool) {}
    fn set_volume(&mut self, _: f32) {}
    fn set_output_device(&mut self, _: Option<&str>) {}
    fn seek_to(&mut self, _: f64, _: bool) {}
    fn snap_for_step(&mut self, _: Attempt, _: i32) -> bool { false }
    fn step_by(&mut self, _: i32) -> bool { false }
    fn set_rate(&mut self, rate: f32) { self.set_rates.push(rate); }
    fn restart(&mut self, rate: f32) { self.set_rates.push(rate); }
    fn frame(&mut self, _: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
        (self.current, Ok(None))
    }
    fn current(&self) -> f64 { self.current }
    fn stopped(&mut self) -> bool {
        self.stopped_calls += 1;
        false
    }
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
    assert_eq!(phase, PipPhase::Stopping { possible: true, acknowledged: false });
    assert!(phase.is_active());
    assert!(phase.pins_player());

    // Once AVKit acknowledges stop (willStop), duplicate RequestStop is a no-op.
    assert_eq!(collect(&mut phase, PipEvent::WillStop), vec![]);
    assert_eq!(phase, PipPhase::Stopping { possible: true, acknowledged: true });
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![]);

    // Delegate didStop syncs playback first, then resets stall, re-evaluates parking, wakes views.
    assert_eq!(
        collect(&mut phase, PipEvent::DidStop { possible: true }),
        vec![
            PipEffect::SyncPlayback,
            PipEffect::ResetStall,
            PipEffect::MaybePark,
            PipEffect::WakeViews,
        ]
    );
    assert_eq!(phase, PipPhase::Ready);
    assert!(!phase.is_active());
    assert!(!phase.pins_player());
    assert!(!phase.suppresses_stall_recovery());
}

#[test]
fn unacknowledged_stop_allows_retry_and_recycles_on_timeout() {
    let slot = PipSlot::default();
    drop(slot.step(PipEvent::Attached { possible: true }));
    drop(slot.step(PipEvent::RequestStart));
    drop(slot.step(PipEvent::DidStart));
    let epoch_before = slot.stop_epoch();

    // First exit_picture_in_picture() enters unacknowledged Stopping and advances stop_epoch.
    let first: Vec<_> = slot.step(PipEvent::RequestStop).into_iter().collect();
    assert_eq!(first, vec![PipEffect::StopController]);
    assert_eq!(slot.phase(), PipPhase::Stopping { possible: true, acknowledged: false });
    assert!(slot.is_active());
    let stop_epoch = slot.stop_epoch();
    assert_eq!(stop_epoch, epoch_before + 1);
    assert!(slot.try_arm_stop_fallback(stop_epoch));

    // When AVKit skips stop-and-restore (#4477), retry still emits StopController instead of
    // dropping the call, and shares the original fallback timer epoch.
    let retry: Vec<_> = slot.step(PipEvent::RequestStop).into_iter().collect();
    assert_eq!(retry, vec![PipEffect::StopController]);
    assert_eq!(slot.phase(), PipPhase::Stopping { possible: true, acknowledged: false });
    assert_eq!(slot.stop_epoch(), stop_epoch);
    assert!(!slot.try_arm_stop_fallback(stop_epoch));

    // Fallback timeout emits RecycleController while staying active until teardown runs.
    let timed_out: Vec<_> = slot.step(PipEvent::StopTimedOut).into_iter().collect();
    assert_eq!(timed_out, vec![PipEffect::RecycleController]);
    assert!(slot.is_active());

    // Teardown detaches and advances stop_epoch so stale timers cannot fire on a later session.
    let detached: Vec<_> = slot.step(PipEvent::Detached).into_iter().collect();
    assert_eq!(detached, vec![PipEffect::WakeViews]);
    assert!(!slot.is_active());
    assert_ne!(slot.stop_epoch(), stop_epoch);

    // Re-attaching returns to Ready so PiP can be entered again.
    let reattached: Vec<_> = slot.step(PipEvent::Attached { possible: true }).into_iter().collect();
    assert_eq!(reattached, vec![PipEffect::WakeViews]);
    assert_eq!(slot.phase(), PipPhase::Ready);
}

#[test]
fn acknowledged_stop_suppresses_retry_and_timeout_recycle() {
    // Acknowledged via WillStop.
    let mut phase = PipPhase::Active { possible: true };
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![PipEffect::StopController]);
    assert_eq!(collect(&mut phase, PipEvent::WillStop), vec![]);
    assert_eq!(phase, PipPhase::Stopping { possible: true, acknowledged: true });
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![]);
    assert_eq!(collect(&mut phase, PipEvent::StopTimedOut), vec![]);

    // Acknowledged via RestoreUi while already Stopping.
    let mut phase = PipPhase::Stopping { possible: true, acknowledged: false };
    assert_eq!(collect(&mut phase, PipEvent::RestoreUi), vec![PipEffect::WakeViews]);
    assert_eq!(phase, PipPhase::Stopping { possible: true, acknowledged: true });
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![]);
    assert_eq!(collect(&mut phase, PipEvent::StopTimedOut), vec![]);

    // Native Return-to-App triggers WillStop directly from Active (non-optimistic until DidStop).
    let mut phase = PipPhase::Active { possible: true };
    assert_eq!(collect(&mut phase, PipEvent::WillStop), vec![]);
    assert_eq!(phase, PipPhase::Stopping { possible: true, acknowledged: true });
    assert!(phase.is_active());
    assert_eq!(collect(&mut phase, PipEvent::RequestStop), vec![]);
    assert_eq!(collect(&mut phase, PipEvent::StopTimedOut), vec![]);

    // StopTimedOut outside unacknowledged Stopping is always a no-op.
    for mut idle in [
        PipPhase::Detached,
        PipPhase::Preparing { start_when_possible: false },
        PipPhase::Ready,
        PipPhase::Starting { cancel: false },
        PipPhase::Active { possible: true },
    ] {
        assert_eq!(collect(&mut idle, PipEvent::StopTimedOut), vec![]);
    }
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
    assert_eq!(phase, PipPhase::Stopping { possible: true, acknowledged: false });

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
        vec![
            PipEffect::SyncPlayback,
            PipEffect::ResetStall,
            PipEffect::MaybePark,
            PipEffect::WakeViews,
        ]
    );
    assert_eq!(phase, PipPhase::Preparing { start_when_possible: false });
    assert!(!phase.is_active());

    // Spurious DidStop while not active does NOT emit SyncPlayback.
    let mut ready = PipPhase::Ready;
    assert_eq!(
        collect(&mut ready, PipEvent::DidStop { possible: true }),
        vec![PipEffect::ResetStall, PipEffect::MaybePark]
    );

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
fn pip_pause_syncs_control_and_stays_paused_on_inline_pull() {
    let t0 = rune_core::time::now();
    let mut c = ready_playing_control(t0, 1.5, 1.0, 10.0);
    let gen_before = c.generation;

    // User pauses mid-clip inside floating PiP window (#4478).
    let paused_snap = PipPlaybackSnapshot {
        applied_rate: Some(1.5),
        desired_rate: 1.5,
        av_paused: true,
        av_playing: false,
        av_rate: 0.0,
        current: 4.25,
        ..base_snapshot()
    };
    assert_eq!(classify_pip_playback_sync(paused_snap), PipPlaybackSync::Pause);
    assert!(apply_pip_control_sync(&mut c, PipPlaybackSync::Pause, 4.25));
    assert!(!c.playing());
    assert_eq!(c.state(), PlayerState::Ready);
    assert_eq!(c.rate, 1.5, "configured playback speed must be preserved");
    assert_eq!(c.time, 4.25);
    assert!(!c.stage.running(), "Stage::Ready rate must drop to 0 so follow skips stopped()");
    assert_eq!(c.generation, gen_before + 1);

    // Duplicate sync is a no-op.
    assert!(!apply_pip_control_sync(&mut c, PipPlaybackSync::Pause, 4.25));

    // Subsequent inline pull neither calls set_rate nor polls port.stopped() to auto-resume.
    let mut port = RecordingPort { current: 4.25, set_rates: Vec::new(), stopped_calls: 0 };
    assert_eq!(turn::turn(&mut c, &mut port, t0 + Duration::from_millis(16)), turn::Turn::Finished);
    assert!(port.set_rates.is_empty(), "must not restart playback after PiP pause");
    assert_eq!(port.stopped_calls, 0);
    assert!(!c.playing());
    assert!(!c.active());

    // Subsequent inline play() resumes cleanly at the preserved 1.5x speed.
    assert!(step(&mut c, Event::Play).is_empty());
    turn::reconcile(&mut c, &mut port, t0 + Duration::from_millis(32));
    assert_eq!(port.set_rates, vec![1.5]);
    assert!(c.playing());
}

#[test]
fn pip_playback_sync_preserves_playing_buffering_seeks_ends_and_pending_edits() {
    // Playing inside PiP -> stays playing (no change).
    assert_eq!(classify_pip_playback_sync(base_snapshot()), PipPlaybackSync::None);

    // Paused right at t = 0 mid-clip (not ended) -> Pause.
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            av_paused: true,
            av_playing: false,
            av_rate: 0.0,
            current: 0.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::Pause
    );

    // Remote stream buffering (WaitingToPlayAtSpecifiedRate) -> must NOT falsely pause.
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            av_waiting: true,
            av_paused: false,
            av_playing: false,
            av_rate: 0.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );

    // Natural clip end (end notice or near duration) -> leave to normal Ended / loop handling.
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            av_paused: true,
            av_playing: false,
            av_rate: 0.0,
            did_play_to_end: true,
            current: 10.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            av_paused: true,
            av_playing: false,
            av_rate: 0.0,
            current: 9.95,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );

    // Pending handle seek/step or in-flight AVPlayer async seek -> ignore temporary pause.
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            has_pending_control: true,
            av_paused: true,
            av_playing: false,
            av_rate: 0.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            has_pending_seek: true,
            av_paused: true,
            av_playing: false,
            av_rate: 0.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );

    // Unreconciled off-thread clip.play() (applied_rate == 0) -> do not clobber.
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            control_playing: true,
            applied_rate: Some(0.0),
            desired_rate: 0.0,
            av_paused: true,
            av_playing: false,
            av_rate: 0.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );

    // Unreconciled off-thread clip.pause() (applied_rate > 0) -> do not clobber.
    assert_eq!(
        classify_pip_playback_sync(PipPlaybackSnapshot {
            control_playing: false,
            control_paused: true,
            applied_rate: Some(1.0),
            desired_rate: 1.0,
            av_playing: true,
            av_rate: 1.0,
            ..base_snapshot()
        }),
        PipPlaybackSync::None
    );

    // Paused clip resumed inside PiP -> Play { rate: 1.0 }, then stays playing after DidStop.
    let resume_snap = PipPlaybackSnapshot {
        control_playing: false,
        control_paused: true,
        applied_rate: Some(0.0),
        desired_rate: 0.0,
        av_paused: false,
        av_playing: true,
        av_rate: 1.0,
        current: 5.0,
        ..base_snapshot()
    };
    assert_eq!(classify_pip_playback_sync(resume_snap), PipPlaybackSync::Play { rate: 1.0 });

    let t0 = rune_core::time::now();
    let mut c = ready_playing_control(t0, 1.0, 2.0, 10.0);
    assert!(apply_pip_control_sync(&mut c, PipPlaybackSync::Pause, 4.0));
    assert!(!c.playing());
    assert!(apply_pip_control_sync(&mut c, PipPlaybackSync::Play { rate: 1.0 }, 5.0));
    assert!(c.playing());
    assert!(c.stage.running());
    assert_eq!(c.time, 5.0);

    // Ended clip is never flipped to Playing by external sync (avoids unexpected restart seek).
    c.run = Run::Ended;
    assert!(!apply_pip_control_sync(&mut c, PipPlaybackSync::Play { rate: 1.0 }, 5.0));
    assert_eq!(c.run, Run::Ended);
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
        (PipPhase::Stopping { possible: true, acknowledged: false }, false),
        (PipPhase::Stopping { possible: true, acknowledged: true }, false),
    ];
    for (phase, expected_when_base_true) in cases {
        assert_eq!(evictable_guard(true, phase), expected_when_base_true, "{phase:?}");
        assert!(!evictable_guard(false, phase), "{phase:?}");
    }
}

#[test]
fn stall_tracker_never_kills_player_during_or_right_after_pip() {
    #[cfg(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media")))]
    use crate::video::macos::playback::{
        STALL_NUDGE_DELAY, STALL_RECREATE_DELAY, StallAction, StallSample, StallTracker,
    };
    #[cfg(not(any(all(target_os = "macos", feature = "macos-media"), all(target_os = "ios", feature = "ios-media"))))]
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

#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[test]
#[allow(unsafe_code)]
fn macos_pip_delegate_registers_selectors_and_distinct_kvo_contexts() {
    use crate::video::macos::pip;
    use objc2::runtime::Bool;
    use objc2::{MainThreadMarker, msg_send, sel};

    let cls = pip::delegate_class();
    let selectors = [
        sel!(pictureInPictureControllerDidStartPictureInPicture:),
        sel!(pictureInPictureControllerWillStopPictureInPicture:),
        sel!(pictureInPictureControllerDidStopPictureInPicture:),
        sel!(pictureInPictureController:failedToStartPictureInPictureWithError:),
        sel!(pictureInPictureController:restoreUserInterfaceForPictureInPictureStopWithCompletionHandler:),
        sel!(observeValueForKeyPath:ofObject:change:context:),
    ];
    for s in selectors {
        // SAFETY: `cls` is the live Objective-C class registered by `define_class!(PipDelegate)`.
        let responds: Bool = unsafe { msg_send![cls, instancesRespondToSelector: s] };
        assert!(responds.as_bool(), "PipDelegate missing selector {s:?}");
    }
    assert!(pip::kvo_contexts_distinct(), "controller and player KVO contexts must be distinct");

    // Host lookup must never initialize NSApplication in a windowless unit-test process.
    let was_null = pip::nsapp_is_null();
    if let Some(mtm) = MainThreadMarker::new()
        && was_null
    {
        assert!(!pip::has_host_content_view(mtm));
        assert!(pip::nsapp_is_null(), "find_host_content_view must not instantiate NSApp");
    }
}

#[cfg(all(target_os = "ios", feature = "ios-media"))]
#[test]
fn ios_pip_stub_reports_unavailable_and_ignores_requests() {
    let player = crate::video::Video::url("https://example.com/clip.mp4");
    assert!(!player.can_enter_picture_in_picture());
    assert!(!player.is_picture_in_picture());
    player.request_picture_in_picture();
    assert!(!player.can_enter_picture_in_picture());
    assert!(!player.is_picture_in_picture());
    player.exit_picture_in_picture();
    assert!(!player.is_picture_in_picture());
}
