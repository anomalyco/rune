use std::time::Duration;

use super::{
    BarrierWaitKind, FINISH_LIMIT, GlSyncPoll, GlSyncPollEffect, GlSyncPollEvent, HandoverEffect,
    HandoverEvent, HandoverState, TIMEOUT_PAD, barrier_wait_kind,
    handover_gpu_flip_samples_presented, should_redraw_after_gpu_check, web_wants_frame,
};
use crate::machine::Seq;

fn effects(e: crate::machine::Effects<HandoverEffect>) -> Vec<HandoverEffect> {
    e.into_iter().collect()
}

#[test]
fn webgpu_handover_submits_zero_gpu_frames_while_waiting_for_uber_and_breaker_checks() {
    let mut seq = Seq::default();
    let mut state = HandoverState::default();
    let t0 = crate::time::now();
    let mut gpu_submits_during_checks = 0usize;

    // 1. Before Built arrives, CPU frames animate/respond without submitting any GPU frame.
    for _ in 0..5 {
        assert!(!state.waiting_for_gpu());
        assert_eq!(effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: true })), vec![]);
    }

    // 2. Empty-queue Built barrier resolves while uber_check is still pending: enters WaitingChecks
    //    without requesting a redundant redraw.
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::Built { checking_gpu: true })), vec![]);
    assert_eq!(state, HandoverState::WaitingChecks);

    // 3. 60 frames of CPU animation/input while waiting for uber_check -> 0 GPU submits.
    for _ in 0..60 {
        let eff = effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: true }));
        assert!(eff.is_empty());
        if eff.contains(&HandoverEffect::DrawGpuFrame) { gpu_submits_during_checks += 1; }
    }

    // 4. uber_check settles -> requests one redraw.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::ChecksSettled { still_checking: false })),
        vec![HandoverEffect::RequestRedraw],
    );
    assert_eq!(state, HandoverState::Building { built: true });

    // 5. Next frame prepares -> prechecks layer features -> Feature::Isolation starts checking.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Prechecked { checking_gpu: true })),
        vec![],
    );
    assert_eq!(state, HandoverState::WaitingChecks);

    // 6. Another 60 frames of CPU animation/input while waiting for Feature::Isolation -> 0 GPU submits.
    for _ in 0..60 {
        let eff = effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: true }));
        assert!(eff.is_empty());
        if eff.contains(&HandoverEffect::DrawGpuFrame) { gpu_submits_during_checks += 1; }
    }
    assert_eq!(gpu_submits_during_checks, 0, "must submit 0 GPU frames while checks are pending");

    // 7. Feature::Isolation settles -> requests one redraw -> precheck passes -> draws ONE handover frame.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::ChecksSettled { still_checking: false })),
        vec![HandoverEffect::RequestRedraw],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Prechecked { checking_gpu: false })),
        vec![HandoverEffect::DrawGpuFrame],
    );

    // 8. Handover frame submitted -> enters WaitingDone and arms finish barrier + timeout.
    let submitted = effects(state.step(&mut seq, HandoverEvent::GpuSubmitted { checking_gpu: false, now: t0 }));
    let attempt = match submitted.as_slice() {
        [HandoverEffect::ArmFinishWait { attempt, delay }] => {
            assert_eq!(*delay, FINISH_LIMIT + TIMEOUT_PAD);
            *attempt
        }
        other => panic!("expected ArmFinishWait, got {other:?}"),
    };
    assert!(state.waiting_for_gpu());

    // 9. Active CPU frames during WaitingDone submit zero extra GPU frames (no freeze).
    for _ in 0..10 {
        assert_eq!(
            effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
            vec![],
        );
    }
    assert!(state.waiting_for_gpu());

    // 10. onSubmittedWorkDone fires -> ReadyToFlip + RequestRedraw (atomic flip on next rAF).
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::GpuDone { attempt })),
        vec![HandoverEffect::RequestRedraw],
    );
    assert_eq!(state, HandoverState::ReadyToFlip);
    assert!(!state.waiting_for_gpu());

    // 11. Next rAF syncs RendererKind::Gpu BEFORE stepping/encoding the visible GPU flip frame,
    //     prechecks any newly emitted GPU layer features, draws the flip frame, and completes atomically.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::BeginStep { checking_gpu: false })),
        vec![HandoverEffect::SyncGpuRenderer],
    );
    assert_eq!(state, HandoverState::ReadyToFlip);
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Prechecked { checking_gpu: false })),
        vec![HandoverEffect::DrawFlipFrame],
    );
    // Submitting the flip frame enters WaitingFlipDone and awaits onSubmittedWorkDone before Complete
    // so async GPU validation errors on the flip frame can still abort cleanly to CpuCanvas.
    let flip_submitted = effects(state.step(&mut seq, HandoverEvent::GpuSubmitted { checking_gpu: false, now: t0 + Duration::from_millis(32) }));
    let flip_attempt = match flip_submitted.as_slice() {
        [HandoverEffect::ArmFinishWait { attempt: fa, delay }] => {
            assert_eq!(*delay, FINISH_LIMIT + TIMEOUT_PAD);
            *fa
        }
        other => panic!("expected ArmFinishWait for flip frame, got {other:?}"),
    };
    assert_ne!(flip_attempt, attempt);
    assert!(state.waiting_for_gpu());
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })), vec![]);
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::GpuDone { attempt })), vec![]);
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::GpuDone { attempt: flip_attempt })),
        vec![HandoverEffect::Complete],
    );
    assert_eq!(state, HandoverState::Done);
}

#[test]
fn checks_settling_before_built_waits_for_built_then_draws_once() {
    let mut seq = Seq::default();
    let mut state = HandoverState::default();

    // uber_check resolves before empty-queue Built finishes: stay in Building { built: false }.
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::ChecksSettled { still_checking: false })), vec![]);
    assert_eq!(state, HandoverState::Building { built: false });

    // Built resolves with !checking_gpu -> Building { built: true } + RequestRedraw.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Built { checking_gpu: false })),
        vec![HandoverEffect::RequestRedraw],
    );
    assert_eq!(state, HandoverState::Building { built: true });
}

#[test]
fn unexpected_check_during_gpu_encode_submits_at_most_one_warmup_frame_and_waits() {
    let mut seq = Seq::default();
    let mut state = HandoverState::Building { built: true };
    let t0 = crate::time::now();

    // Custom compositor triggers an async check during the first GPU encode.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::GpuSubmitted { checking_gpu: true, now: t0 })),
        vec![],
    );
    assert_eq!(state, HandoverState::WaitingChecks);
    assert!(!state.waiting_for_gpu());

    // Subsequent CPU frames while that check runs do NOT submit more GPU frames.
    for _ in 0..30 {
        assert_eq!(effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: true })), vec![]);
    }

    // Once that check answers, one redraw advances cleanly to the final handover frame.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::ChecksSettled { still_checking: false })),
        vec![HandoverEffect::RequestRedraw],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Prechecked { checking_gpu: false })),
        vec![HandoverEffect::DrawGpuFrame],
    );
}

#[test]
fn waiting_done_ignores_stale_attempts_and_times_out_at_finish_limit() {
    let mut seq = Seq::default();
    let stale = seq.next();
    let mut state = HandoverState::Building { built: true };
    let t0 = crate::time::now();

    let eff = effects(state.step(&mut seq, HandoverEvent::GpuSubmitted { checking_gpu: false, now: t0 }));
    let active = match eff.as_slice() {
        [HandoverEffect::ArmFinishWait { attempt, .. }] => *attempt,
        other => panic!("unexpected: {other:?}"),
    };
    assert_ne!(stale, active);

    // Stale completion and early ticks do nothing.
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::GpuDone { attempt: stale })), vec![]);
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::Tick { now: t0 + Duration::from_secs(4) })), vec![]);
    assert!(state.waiting_for_gpu());

    // Reaching FINISH_LIMIT transitions to Failed once; subsequent events are ignored.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Tick { now: t0 + FINISH_LIMIT })),
        vec![HandoverEffect::FailTimeout],
    );
    assert_eq!(state, HandoverState::Failed);
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::GpuDone { attempt: active })), vec![]);
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::Tick { now: t0 + FINISH_LIMIT + Duration::from_secs(1) })), vec![]);
}

#[test]
fn prepare_frame_recovers_if_reblend_starts_new_check_or_if_check_settled_before_wake() {
    let mut seq = Seq::default();
    let mut state = HandoverState::Building { built: true };

    // Reblend started a new uber_check right before PrepareFrame: defer to WaitingChecks.
    assert_eq!(effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: true })), vec![]);
    assert_eq!(state, HandoverState::WaitingChecks);

    // If a redraw runs after the check already answered (before Wake::GpuCheck), advance straight to PrecheckFeatures.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(state, HandoverState::Building { built: true });
}

#[test]
fn idle_frame_loop_does_not_spin_for_gpu_checks_and_wakes_once_when_settled() {
    // No animation, input, live pending, or compositor animation -> idle (no rAF spin).
    assert!(!web_wants_frame(false, false, false, false));
    assert!(web_wants_frame(true, false, false, false));
    assert!(web_wants_frame(false, true, false, false));
    assert!(web_wants_frame(false, false, true, false));
    assert!(web_wants_frame(false, false, false, true));

    // Draw::Gpu wake policy when Wake::GpuCheck fires:
    // Still checking -> do not redraw yet.
    assert!(!should_redraw_after_gpu_check(true, true, false));
    assert!(!should_redraw_after_gpu_check(true, false, false));
    // All checks cleared and a breaker settled -> redraw once even if last_presented existed.
    assert!(should_redraw_after_gpu_check(false, true, true));
    // All checks cleared and last_presented was None (uber_check just finished) -> redraw once.
    assert!(should_redraw_after_gpu_check(false, false, false));
    // All checks cleared, no breaker settled, and already presented cleanly -> stay idle.
    assert!(!should_redraw_after_gpu_check(false, false, true));
}

#[test]
fn ready_to_flip_ignores_late_timeout_and_defers_if_new_check_starts() {
    let mut seq = Seq::default();
    let mut state = HandoverState::Building { built: true };
    let t0 = crate::time::now();

    let eff = effects(state.step(&mut seq, HandoverEvent::GpuSubmitted { checking_gpu: false, now: t0 }));
    let attempt = match eff.as_slice() {
        [HandoverEffect::ArmFinishWait { attempt, .. }] => *attempt,
        other => panic!("unexpected: {other:?}"),
    };

    // GpuDone transitions to ReadyToFlip and requests the flip rAF.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::GpuDone { attempt })),
        vec![HandoverEffect::RequestRedraw],
    );
    assert_eq!(state, HandoverState::ReadyToFlip);

    // A stale timeout firing after GpuDone must NOT fail the completed handover.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Tick { now: t0 + FINISH_LIMIT + Duration::from_secs(1) })),
        vec![],
    );
    assert_eq!(state, HandoverState::ReadyToFlip);

    // If a newly animated scene introduces an untried breaker feature on the flip frame,
    // ReadyToFlip defers back to WaitingChecks instead of flipping with an unverified pipeline.
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(
        effects(state.step(&mut seq, HandoverEvent::Prechecked { checking_gpu: true })),
        vec![],
    );
    assert_eq!(state, HandoverState::WaitingChecks);
}

fn poll_effects(e: crate::machine::Effects<GlSyncPollEffect>) -> Vec<GlSyncPollEffect> {
    e.into_iter().collect()
}

fn expect_raf(eff: &[GlSyncPollEffect]) -> crate::machine::Attempt {
    match eff {
        [GlSyncPollEffect::RequestAnimationFrame { attempt }] => *attempt,
        other => panic!("expected RequestAnimationFrame, got {other:?}"),
    }
}

#[test]
fn gl_sync_poll_runs_on_animation_frames_and_stops_cleanly() {
    let mut seq = Seq::default();
    let mut poll = GlSyncPoll::default();
    let t0 = crate::time::now();

    // Start always waits for the next rAF (never polls synchronously in the submit turn).
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));

    // Stale rAF attempt is ignored.
    let stale = seq.next();
    assert!(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: stale, now: t0 }).is_empty());

    // Frame 1 rAF -> PollDevice -> still pending -> schedules Frame 2 rAF with a new attempt.
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame {
            attempt: a1,
            now: t0 + Duration::from_millis(16),
        })),
        vec![GlSyncPollEffect::PollDevice { attempt: a1 }],
    );

    let a2 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a1,
        completed: false,
        device_error: false,
        now: t0 + Duration::from_millis(16),
    })));
    assert_ne!(a1, a2);

    // Frame 2 rAF -> PollDevice -> completed -> Done with zero further rAFs.
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame {
            attempt: a2,
            now: t0 + Duration::from_millis(33),
        })),
        vec![GlSyncPollEffect::PollDevice { attempt: a2 }],
    );

    assert!(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a2,
        completed: true,
        device_error: false,
        now: t0 + Duration::from_millis(33),
    }).is_empty());
    assert_eq!(poll, GlSyncPoll::Done);
}

#[test]
fn gl_sync_poll_stops_on_deadline_device_error_or_cancel() {
    let t0 = crate::time::now();

    // 1. Barrier that truly never completes times out once FINISH_LIMIT elapses after frame 1,
    //    after still polling the device on the boundary rAF.
    let mut seq = Seq::default();
    let mut poll = GlSyncPoll::default();
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
    let first = t0 + Duration::from_millis(16);
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: first })),
        vec![GlSyncPollEffect::PollDevice { attempt: a1 }],
    );
    let a2 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a1,
        completed: false,
        device_error: false,
        now: first,
    })));
    let at_deadline = first + FINISH_LIMIT;
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a2, now: at_deadline })),
        vec![GlSyncPollEffect::PollDevice { attempt: a2 }],
    );
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
            attempt: a2,
            completed: false,
            device_error: false,
            now: at_deadline,
        })),
        vec![GlSyncPollEffect::TimedOut],
    );
    assert_eq!(poll, GlSyncPoll::Done);

    // 2. Device error on poll stops immediately without scheduling another rAF or emitting TimedOut.
    let mut poll = GlSyncPoll::default();
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
    let _ = poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: t0 + Duration::from_millis(8) });
    assert!(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a1,
        completed: false,
        device_error: true,
        now: t0 + Duration::from_secs(10),
    }).is_empty());
    assert_eq!(poll, GlSyncPoll::Done);

    // 3. Cancel stops pending wait immediately before the first rAF and ignores late frames.
    let mut poll = GlSyncPoll::default();
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
    assert!(poll.step(&mut seq, GlSyncPollEvent::Cancel).is_empty());
    assert_eq!(poll, GlSyncPoll::Done);
    assert!(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: t0 + Duration::from_millis(8) }).is_empty());
}

#[test]
fn gl_sync_poll_polls_after_paused_animation_frames_past_finish_limit() {
    let mut seq = Seq::default();
    let t0 = crate::time::now();
    let resumed = t0 + Duration::from_secs(7);

    // 1. First rAF delayed past FINISH_LIMIT (e.g. background tab): still polls and completes
    //    without emitting TimedOut when the barrier already resolved during the pause.
    let mut poll = GlSyncPoll::default();
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: resumed })),
        vec![GlSyncPollEffect::PollDevice { attempt: a1 }],
    );
    assert!(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a1,
        completed: true,
        device_error: false,
        now: resumed,
    }).is_empty());
    assert_eq!(poll, GlSyncPoll::Done);

    // 2. First rAF delayed past FINISH_LIMIT and GPU still needs another turn after resume:
    //    keeps polling within the active FINISH_LIMIT budget anchored on `resumed`.
    let mut poll = GlSyncPoll::default();
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: resumed })),
        vec![GlSyncPollEffect::PollDevice { attempt: a1 }],
    );
    let a2 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a1,
        completed: false,
        device_error: false,
        now: resumed,
    })));
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame {
            attempt: a2,
            now: resumed + Duration::from_millis(16),
        })),
        vec![GlSyncPollEffect::PollDevice { attempt: a2 }],
    );
    assert!(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a2,
        completed: true,
        device_error: false,
        now: resumed + Duration::from_millis(16),
    }).is_empty());
    assert_eq!(poll, GlSyncPoll::Done);

    // 3. First rAF delayed past FINISH_LIMIT and barrier truly never completes: times out after
    //    FINISH_LIMIT of active polling following `resumed`.
    let mut poll = GlSyncPoll::default();
    let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
    let _ = poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: resumed });
    let a2 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
        attempt: a1,
        completed: false,
        device_error: false,
        now: resumed,
    })));
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame {
            attempt: a2,
            now: resumed + FINISH_LIMIT,
        })),
        vec![GlSyncPollEffect::PollDevice { attempt: a2 }],
    );
    assert_eq!(
        poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
            attempt: a2,
            completed: false,
            device_error: false,
            now: resumed + FINISH_LIMIT,
        })),
        vec![GlSyncPollEffect::TimedOut],
    );
    assert_eq!(poll, GlSyncPoll::Done);

    // 4. Pause AFTER the first rAF past the armed deadline: still polls once before deciding.
    let first = t0 + Duration::from_millis(16);
    for (completed, expected_eff) in [
        (true, vec![]),
        (false, vec![GlSyncPollEffect::TimedOut]),
    ] {
        let mut poll = GlSyncPoll::default();
        let a1 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Start { timeout: FINISH_LIMIT })));
        let _ = poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a1, now: first });
        let a2 = expect_raf(&poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
            attempt: a1,
            completed: false,
            device_error: false,
            now: first,
        })));
        let late = first + FINISH_LIMIT + Duration::from_secs(7);
        assert_eq!(
            poll_effects(poll.step(&mut seq, GlSyncPollEvent::AnimationFrame { attempt: a2, now: late })),
            vec![GlSyncPollEffect::PollDevice { attempt: a2 }],
        );
        assert_eq!(
            poll_effects(poll.step(&mut seq, GlSyncPollEvent::Polled {
                attempt: a2,
                completed,
                device_error: false,
                now: late,
            })),
            expected_eff,
        );
        assert_eq!(poll, GlSyncPoll::Done);
    }
}

#[test]
fn build_timeout_fails_only_unbuilt_handover_and_expired_gpu_attempt_matches_deadline() {
    let mut seq = Seq::default();
    let t0 = crate::time::now();
    let attempt = seq.next();
    let deadline = t0 + FINISH_LIMIT;

    let mut unbuilt = HandoverState::default();
    assert_eq!(
        effects(unbuilt.step(&mut seq, HandoverEvent::BuildTimeout)),
        vec![HandoverEffect::FailTimeout],
    );
    assert_eq!(unbuilt, HandoverState::Failed);
    assert!(unbuilt.step(&mut seq, HandoverEvent::Built { checking_gpu: false }).is_empty());
    assert!(unbuilt.step(&mut seq, HandoverEvent::BuildTimeout).is_empty());

    let other_states = [
        HandoverState::Building { built: true },
        HandoverState::WaitingChecks,
        HandoverState::WaitingDone { attempt, deadline },
        HandoverState::ReadyToFlip,
        HandoverState::WaitingFlipDone { attempt, deadline },
        HandoverState::Done,
        HandoverState::Failed,
    ];
    for mut state in other_states {
        let before = state;
        assert!(state.step(&mut seq, HandoverEvent::BuildTimeout).is_empty());
        assert_eq!(state, before);
    }

    for non_waiting in [
        HandoverState::Building { built: false },
        HandoverState::Building { built: true },
        HandoverState::WaitingChecks,
        HandoverState::ReadyToFlip,
        HandoverState::Done,
        HandoverState::Failed,
    ] {
        assert_eq!(non_waiting.expired_gpu_attempt(deadline + Duration::from_secs(7)), None);
    }
    for waiting in [
        HandoverState::WaitingDone { attempt, deadline },
        HandoverState::WaitingFlipDone { attempt, deadline },
    ] {
        assert_eq!(waiting.expired_gpu_attempt(deadline - Duration::from_millis(1)), None);
        assert_eq!(waiting.expired_gpu_attempt(deadline), Some(attempt));
        assert_eq!(waiting.expired_gpu_attempt(deadline + Duration::from_secs(7)), Some(attempt));
    }
}

#[test]
fn begin_step_syncs_gpu_renderer_only_on_ready_to_flip_and_defers_if_checking() {
    let mut seq = Seq::default();
    let t0 = crate::time::now();

    // Non-ReadyToFlip states keep RendererKind::Cpu while the CPU canvas is visible.
    for mut state in [
        HandoverState::Building { built: false },
        HandoverState::Building { built: true },
        HandoverState::WaitingChecks,
        HandoverState::WaitingDone { attempt: seq.next(), deadline: t0 + FINISH_LIMIT },
        HandoverState::WaitingFlipDone { attempt: seq.next(), deadline: t0 + FINISH_LIMIT },
        HandoverState::Done,
        HandoverState::Failed,
    ] {
        let before = state;
        assert_eq!(
            effects(state.step(&mut seq, HandoverEvent::BeginStep { checking_gpu: false })),
            vec![],
        );
        assert_eq!(state, before);
    }

    // ReadyToFlip with pending checks defers to WaitingChecks without syncing GPU renderer.
    let mut checking = HandoverState::ReadyToFlip;
    assert_eq!(
        effects(checking.step(&mut seq, HandoverEvent::BeginStep { checking_gpu: true })),
        vec![],
    );
    assert_eq!(checking, HandoverState::WaitingChecks);

    // ReadyToFlip with clear checks emits SyncGpuRenderer before PrepareFrame/PrecheckFeatures;
    // if GPU-only view introduces an unchecked layer feature, Prechecked defers cleanly.
    let mut flip = HandoverState::ReadyToFlip;
    assert_eq!(
        effects(flip.step(&mut seq, HandoverEvent::BeginStep { checking_gpu: false })),
        vec![HandoverEffect::SyncGpuRenderer],
    );
    assert_eq!(
        effects(flip.step(&mut seq, HandoverEvent::PrepareFrame { checking_gpu: false })),
        vec![HandoverEffect::PrecheckFeatures],
    );
    assert_eq!(
        effects(flip.step(&mut seq, HandoverEvent::Prechecked { checking_gpu: true })),
        vec![],
    );
    assert_eq!(flip, HandoverState::WaitingChecks);
}

#[test]
fn gpu_error_fails_closed_from_every_active_handover_state_and_blocks_complete() {
    let mut seq = Seq::default();
    let t0 = crate::time::now();
    let attempt = seq.next();
    let active_states = [
        HandoverState::Building { built: false },
        HandoverState::Building { built: true },
        HandoverState::WaitingChecks,
        HandoverState::WaitingDone { attempt, deadline: t0 + FINISH_LIMIT },
        HandoverState::ReadyToFlip,
        HandoverState::WaitingFlipDone { attempt, deadline: t0 + FINISH_LIMIT },
    ];
    for mut state in active_states {
        assert_eq!(
            effects(state.step(&mut seq, HandoverEvent::GpuError)),
            vec![HandoverEffect::FailGpuError],
        );
        assert_eq!(state, HandoverState::Failed);
        // Subsequent handover events (especially GpuDone / GpuSubmitted) must never fire Complete.
        for follow_up in [
            HandoverEvent::Built { checking_gpu: false },
            HandoverEvent::BuildTimeout,
            HandoverEvent::ChecksSettled { still_checking: false },
            HandoverEvent::BeginStep { checking_gpu: false },
            HandoverEvent::PrepareFrame { checking_gpu: false },
            HandoverEvent::Prechecked { checking_gpu: false },
            HandoverEvent::GpuDone { attempt },
            HandoverEvent::GpuSubmitted { checking_gpu: false, now: t0 + Duration::from_millis(16) },
            HandoverEvent::Tick { now: t0 + FINISH_LIMIT + Duration::from_secs(1) },
            HandoverEvent::GpuError,
        ] {
            assert_eq!(effects(state.step(&mut seq, follow_up)), vec![]);
            assert_eq!(state, HandoverState::Failed);
        }
    }
    // Async GpuError after flip submission (WaitingFlipDone) aborts cleanly and blocks Complete.
    let mut flip = HandoverState::ReadyToFlip;
    let flip_attempt = match effects(flip.step(&mut seq, HandoverEvent::GpuSubmitted { checking_gpu: false, now: t0 })).as_slice() {
        [HandoverEffect::ArmFinishWait { attempt: fa, .. }] => *fa,
        other => panic!("expected ArmFinishWait, got {other:?}"),
    };
    assert_eq!(effects(flip.step(&mut seq, HandoverEvent::GpuError)), vec![HandoverEffect::FailGpuError]);
    assert_eq!(flip, HandoverState::Failed);
    assert_eq!(effects(flip.step(&mut seq, HandoverEvent::GpuDone { attempt: flip_attempt })), vec![]);

    // WaitingFlipDone also times out at FINISH_LIMIT.
    let mut flip_to = HandoverState::WaitingFlipDone { attempt, deadline: t0 + FINISH_LIMIT };
    assert_eq!(
        effects(flip_to.step(&mut seq, HandoverEvent::Tick { now: t0 + FINISH_LIMIT })),
        vec![HandoverEffect::FailTimeout],
    );
    assert_eq!(flip_to, HandoverState::Failed);

    // Done ignores late GpuError.
    let mut done = HandoverState::Done;
    assert_eq!(effects(done.step(&mut seq, HandoverEvent::GpuError)), vec![]);
    assert_eq!(done, HandoverState::Done);
}

#[test]
fn barrier_wait_kind_arms_timer_for_webgpu_timeout_and_polls_webgl2() {
    assert_eq!(barrier_wait_kind(rune_gpu::Backend::BrowserWebGpu, true), BarrierWaitKind::Timer);
    assert_eq!(barrier_wait_kind(rune_gpu::Backend::BrowserWebGpu, false), BarrierWaitKind::None);
    assert_eq!(barrier_wait_kind(rune_gpu::Backend::Gl, true), BarrierWaitKind::DevicePoll);
    assert_eq!(barrier_wait_kind(rune_gpu::Backend::Gl, false), BarrierWaitKind::DevicePoll);
}

#[test]
fn handover_gpu_flip_samples_presented_only_on_clean_flip() {
    for flipping in [false, true] {
        for checking_gpu in [false, true] {
            for cpu_drawn in [false, true] {
                assert_eq!(
                    handover_gpu_flip_samples_presented(flipping, checking_gpu, cpu_drawn),
                    flipping && !checking_gpu && !cpu_drawn,
                    "flipping={flipping} checking_gpu={checking_gpu} cpu_drawn={cpu_drawn}"
                );
            }
        }
    }
}
