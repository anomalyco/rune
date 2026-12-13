//! Unit tests for web DPR coalescing, visible `Rest` trims, GPU loss/recovery state transitions,
//! and fatal panic teardown state machine ordering.

use std::time::Duration;

use super::draw_mode::{CpuReason, WebDrawEffect, WebDrawEvent, WebDrawMode};
use super::gpu_recovery::{
    WEBGPU_RECOVERY_BACKOFF, WebGpuRecovery, WebGpuRecoveryEffect, WebGpuRecoveryEvent,
};
use super::panic::{
    PanicTeardownEffect, PanicTeardownEvent, PanicTeardownState, step_panic_teardown,
};
use super::{
    LossAction, ResizeRedraw, ResizeRedrawEffect, ResizeRedrawEvent, loss_action_for_policy,
    step_resize_redraw,
};
use crate::GpuLossPolicy;
use crate::machine::{Effects, Seq};
use crate::window::rest::{
    REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step as step_rest,
};

#[test]
fn dpr_and_scale_factor_events_coalesce_into_one_microtask_redraw() {
    let mut state = ResizeRedraw::default();

    // First arrival (e.g. winit ScaleFactorChanged) schedules a single microtask.
    assert_eq!(
        step_resize_redraw(&mut state, ResizeRedrawEvent::Resized),
        Effects::one(ResizeRedrawEffect::QueueMicrotask),
    );
    // Coincident DOM "dpr" event shares the same ResizeRedraw state and must NOT queue a second
    // microtask or trigger a synchronous duplicate frame.
    assert!(step_resize_redraw(&mut state, ResizeRedrawEvent::Resized).is_empty());

    // Microtask fires once and emits exactly one Draw.
    assert_eq!(
        step_resize_redraw(&mut state, ResizeRedrawEvent::Fired),
        Effects::one(ResizeRedrawEffect::Draw),
    );
    assert_eq!(state, ResizeRedraw::Idle);

    // If a rAF redraw already drew before the microtask fired, the microtask becomes a no-op.
    assert_eq!(
        step_resize_redraw(&mut state, ResizeRedrawEvent::Resized),
        Effects::one(ResizeRedrawEffect::QueueMicrotask),
    );
    assert!(step_resize_redraw(&mut state, ResizeRedrawEvent::Drawing).is_empty());
    assert!(step_resize_redraw(&mut state, ResizeRedrawEvent::Fired).is_empty());
}

#[test]
fn visible_web_rest_trims_at_30s_sustained_and_gives_back_at_10s_idle() {
    let t0 = crate::time::now();
    let mut rest = Rest::default();
    assert_eq!(rest.wake_deadline(false, t0), None);

    // First presented frame arms 10 s idle rest and 30 s sustained active trim.
    assert!(step_rest(&mut rest, RestEvent::Drew { now: t0, low: false }).is_empty());
    // While rAF is actively armed (`paced = true`), rest omits its WaitUntil timer.
    assert_eq!(rest.wake_deadline(true, t0), None);
    assert_eq!(rest.wake_deadline(false, t0), Some(t0 + REST_AFTER));

    // Sustained drawing past 30 s emits TrimUnused once without leaving Drawing.
    for sec in (5..=35).step_by(5) {
        let now = t0 + Duration::from_secs(sec);
        let eff = step_rest(&mut rest, RestEvent::Woke { now });
        if sec == SUSTAINED_TRIM_AFTER.as_secs() {
            assert_eq!(eff, Effects::one(RestEffect::TrimUnused));
        } else {
            assert!(eff.is_empty());
        }
        assert!(step_rest(&mut rest, RestEvent::Drew { now, low: false }).is_empty());
    }

    // 10 s after the last draw with no new frames, Woke emits GiveBackUnused and rests Idle.
    let idle_at = t0 + Duration::from_secs(35) + REST_AFTER;
    assert_eq!(
        step_rest(&mut rest, RestEvent::Woke { now: idle_at }),
        Effects::one(RestEffect::GiveBackUnused),
    );
    assert_eq!(rest, Rest::Idle);
    assert_eq!(rest.wake_deadline(false, idle_at), None);

    // Hiding the tab drops everything once via GiveBackAll.
    assert_eq!(
        step_rest(&mut rest, RestEvent::Unseen),
        Effects::one(RestEffect::GiveBackAll),
    );
    assert_eq!(rest, Rest::Rested);
    assert!(step_rest(&mut rest, RestEvent::Unseen).is_empty());
}

#[test]
fn webgpu_pause_for_restore_and_cpu_fallback_recovery_transitions_stay_consistent() {
    // GpuFirst / inline / document uses PauseForRestore under GpuLossPolicy::Recover.
    assert_eq!(
        loss_action_for_policy(GpuLossPolicy::Recover, false, true, false, false),
        LossAction::PauseForRestore,
    );
    assert_eq!(
        loss_action_for_policy(GpuLossPolicy::Recover, false, false, true, false),
        LossAction::PauseForRestore,
    );
    assert_eq!(
        loss_action_for_policy(GpuLossPolicy::Recover, false, false, false, true),
        LossAction::PauseForRestore,
    );

    // PauseForRestore: Gpu -> ContextLost -> InstallGpu on recovery.
    let mut mode = WebDrawMode::Gpu;
    assert_eq!(
        mode.step(WebDrawEvent::WebGpuLostPause),
        Effects::one(WebDrawEffect::PauseForRestore),
    );
    assert_eq!(mode, WebDrawMode::ContextLost);
    assert!(mode.can_recover_webgpu());
    assert_eq!(
        mode.step(WebDrawEvent::WebGpuRecovered),
        Effects::one(WebDrawEffect::InstallGpu),
    );
    assert_eq!(mode, WebDrawMode::Gpu);

    // Full-window CpuFirst falls back to CpuCanvas and hands back over on WebGPU recovery.
    let mut seq = Seq::default();
    let mut rec = WebGpuRecovery::default();
    let t0 = crate::time::now();
    let eff = rec
        .step(&mut seq, WebGpuRecoveryEvent::DeviceLost { now: t0, reason: "lost".into() })
        .into_iter()
        .next()
        .expect("first loss schedules retry");
    let WebGpuRecoveryEffect::ScheduleRetry { attempt, delay } = eff else {
        panic!("expected ScheduleRetry, got {eff:?}");
    };
    assert_eq!(delay, WEBGPU_RECOVERY_BACKOFF);

    let mut cpu_mode = WebDrawMode::Gpu;
    assert_eq!(
        cpu_mode.step(WebDrawEvent::WebGpuLostFallback { has_cpu_canvas: true }),
        Effects::one(WebDrawEffect::EnterCpu {
            reason: CpuReason::WebGpuRecovering,
            clear_last_presented: true,
        }),
    );
    assert!(cpu_mode.can_recover_webgpu());

    let probe = match rec
        .step(&mut seq, WebGpuRecoveryEvent::RetryDue { attempt })
        .into_iter()
        .next()
    {
        Some(WebGpuRecoveryEffect::Acquire { attempt }) => attempt,
        other => panic!("expected Acquire, got {other:?}"),
    };
    assert!(rec.is_acquiring(probe));
    assert_eq!(
        cpu_mode.step(WebDrawEvent::WebGpuRecovered),
        Effects::one(WebDrawEffect::StartHandover { restored: true }),
    );
    assert_eq!(cpu_mode, WebDrawMode::HandingOver);
    assert!(rec.step(&mut seq, WebGpuRecoveryEvent::AcquireSucceeded { attempt: probe }).is_empty());
}

#[test]
fn panic_teardown_runs_cleanups_before_chained_hook_and_blocks_reentry() {
    let mut state = PanicTeardownState::default();
    assert_eq!(state, PanicTeardownState::Live);

    // First panic runs RunCleanupHooks -> MarkAndDispatch -> InvokeChainedHook -> InvokeAppOnPanicAndDrop
    // so all observers/listeners are disconnected before host runepanic listeners can call releaseInstance().
    let first: Vec<_> = step_panic_teardown(&mut state, PanicTeardownEvent::Enter)
        .into_iter()
        .collect();
    assert_eq!(
        first,
        vec![
            PanicTeardownEffect::RunCleanupHooks,
            PanicTeardownEffect::MarkAndDispatch,
            PanicTeardownEffect::InvokeChainedHook,
            PanicTeardownEffect::InvokeAppOnPanicAndDrop,
        ],
    );
    assert_eq!(state, PanicTeardownState::TearingDown);

    // Re-entrant panic while tearing down emits nothing.
    assert!(step_panic_teardown(&mut state, PanicTeardownEvent::Enter).is_empty());

    // Completing teardown latches TornDown.
    assert!(step_panic_teardown(&mut state, PanicTeardownEvent::Finished).is_empty());
    assert_eq!(state, PanicTeardownState::TornDown);

    // Subsequent non-reentrant panic runs only the chained hook, never double-disposing or re-dispatching.
    let second: Vec<_> = step_panic_teardown(&mut state, PanicTeardownEvent::Enter)
        .into_iter()
        .collect();
    assert_eq!(second, vec![PanicTeardownEffect::InvokeChainedHook]);
    assert!(step_panic_teardown(&mut state, PanicTeardownEvent::Finished).is_empty());
    assert_eq!(state, PanicTeardownState::TornDown);
}
