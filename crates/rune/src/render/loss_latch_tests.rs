use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;

#[test]
fn latch_state_first_reason_wins_and_emits_wake_once() {
    let mut state = LatchState::Armed;
    let first = step(
        &mut state,
        LatchEvent::DeviceLost {
            destroyed: false,
            message: "VK_ERROR_DEVICE_LOST".into(),
        },
    );
    assert_eq!(first.into_iter().collect::<Vec<_>>(), vec![LatchEffect::Wake]);
    assert_eq!(
        state,
        LatchState::Failed {
            kind: GpuFailureKind::DeviceLost,
            message: "VK_ERROR_DEVICE_LOST".into(),
        }
    );

    // Subsequent errors, detach, or rearm never overwrite the first reason or fire Wake again.
    for ev in [
        LatchEvent::Failure {
            kind: GpuFailureKind::UncapturedError,
            message: "cascading validation error".into(),
        },
        LatchEvent::Failure {
            kind: GpuFailureKind::SurfaceFailed,
            message: "surface unconfigured".into(),
        },
        LatchEvent::DeviceLost {
            destroyed: true,
            message: "drop destroyed".into(),
        },
        LatchEvent::Detach,
        LatchEvent::Rearm,
    ] {
        let eff = step(&mut state, ev);
        assert!(eff.is_empty(), "terminal state must emit zero further effects");
        assert_eq!(
            state,
            LatchState::Failed {
                kind: GpuFailureKind::DeviceLost,
                message: "VK_ERROR_DEVICE_LOST".into(),
            }
        );
    }
}

#[test]
fn detached_ignores_drop_destroyed_and_rearms_cleanly_while_still_latching_real_failures() {
    let mut state = LatchState::Armed;
    assert!(step(&mut state, LatchEvent::Detach).is_empty());
    assert_eq!(state, LatchState::Detached);

    // Intentional clean GPU drop fires Destroyed: ignored while Detached.
    assert!(
        step(
            &mut state,
            LatchEvent::DeviceLost {
                destroyed: true,
                message: "device dropped".into(),
            },
        )
        .is_empty()
    );
    assert_eq!(state, LatchState::Detached);

    // Fresh device attaches: re-armed.
    assert!(step(&mut state, LatchEvent::Rearm).is_empty());
    assert_eq!(state, LatchState::Armed);

    // While Armed, Destroyed DOES latch (explicit external device.destroy()).
    let eff = step(
        &mut state,
        LatchEvent::DeviceLost {
            destroyed: true,
            message: "explicit destroy".into(),
        },
    );
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![LatchEffect::Wake]);
    assert!(matches!(state, LatchState::Failed { kind: GpuFailureKind::DeviceLost, .. }));

    // While Detached, a real non-Destroyed loss or failure still latches.
    let mut detached = LatchState::Detached;
    let eff = step(
        &mut detached,
        LatchEvent::DeviceLost {
            destroyed: false,
            message: "driver reset".into(),
        },
    );
    assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![LatchEffect::Wake]);
    assert!(matches!(detached, LatchState::Failed { kind: GpuFailureKind::DeviceLost, .. }));
}

#[test]
fn all_failure_kinds_latch_and_bound_utf8_reason_length() {
    for kind in [
        GpuFailureKind::DeviceLost,
        GpuFailureKind::DeviceRemoved,
        GpuFailureKind::UncapturedError,
        GpuFailureKind::InitFailed,
        GpuFailureKind::SurfaceFailed,
    ] {
        let mut state = LatchState::Armed;
        let eff = step(
            &mut state,
            LatchEvent::Failure {
                kind,
                message: String::new(),
            },
        );
        assert_eq!(eff.into_iter().collect::<Vec<_>>(), vec![LatchEffect::Wake]);
        match state {
            LatchState::Failed { kind: got_kind, message } => {
                assert_eq!(got_kind, kind);
                assert!(!message.is_empty(), "empty message gets a default fallback for {kind:?}");
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    // Multibyte UTF-8 truncation respects char boundaries and never exceeds MAX_REASON_BYTES.
    let huge = "é".repeat(MAX_REASON_BYTES);
    let truncated = truncate_reason(&huge, GpuFailureKind::UncapturedError);
    assert!(truncated.len() <= MAX_REASON_BYTES, "len={}", truncated.len());
    assert!(truncated.ends_with("..."));
    assert!(std::str::from_utf8(truncated.as_bytes()).is_ok());
}

#[test]
fn gpu_loss_latch_fast_path_and_one_shot_wake() {
    let latch = GpuLossLatch::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    let latch_in_cb = Arc::clone(&latch);
    latch.add_wake(Arc::new(move |reason| {
        // Fast-path flag must already be visible when Wake fires, with the first reason.
        assert!(latch_in_cb.is_failed());
        assert_eq!(reason, "DXGI_ERROR_DEVICE_HUNG");
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));

    assert!(!latch.is_failed());
    assert_eq!(latch.reason(), None);
    assert_eq!(latch.kind(), None);

    // Clean detach + drop-triggered Destroyed does not latch or wake.
    latch.detach();
    assert!(!latch.record_device_lost(true, "clean drop"));
    assert!(!latch.is_failed());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    latch.rearm();
    assert!(latch.record_failure(GpuFailureKind::DeviceRemoved, "DXGI_ERROR_DEVICE_HUNG"));
    assert!(latch.is_failed());
    assert_eq!(latch.kind(), Some(GpuFailureKind::DeviceRemoved));
    assert_eq!(latch.reason().as_deref(), Some("DXGI_ERROR_DEVICE_HUNG"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Second failure is ignored; reason stays first and wake stays 1.
    assert!(latch.record_failure(GpuFailureKind::UncapturedError, "second error"));
    assert_eq!(latch.kind(), Some(GpuFailureKind::DeviceRemoved));
    assert_eq!(latch.reason().as_deref(), Some("DXGI_ERROR_DEVICE_HUNG"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn wake_id_and_guard_unregister_hooks_and_trip_drains_remaining_hooks() {
    let latch = GpuLossLatch::new();
    let removed_calls = Arc::new(AtomicUsize::new(0));
    let guard_calls = Arc::new(AtomicUsize::new(0));
    let live_calls = Arc::new(AtomicUsize::new(0));

    let r = Arc::clone(&removed_calls);
    let id = latch.add_wake(Arc::new(move |_| { r.fetch_add(1, Ordering::SeqCst); }));
    let g = Arc::clone(&guard_calls);
    let guard = latch.add_wake_guard(Arc::new(move |_| { g.fetch_add(1, Ordering::SeqCst); }));
    let l = Arc::clone(&live_calls);
    let _live_guard = latch.add_wake_guard(Arc::new(move |_| { l.fetch_add(1, Ordering::SeqCst); }));
    assert_eq!(latch.wake_count(), 3);

    assert!(latch.remove_wake(id));
    assert!(!latch.remove_wake(id), "second remove_wake for the same id is a no-op");
    assert_eq!(latch.wake_count(), 2);

    drop(guard);
    assert_eq!(latch.wake_count(), 1);

    assert!(latch.record_device_lost(false, "device gone"));
    assert_eq!(removed_calls.load(Ordering::SeqCst), 0);
    assert_eq!(guard_calls.load(Ordering::SeqCst), 0);
    assert_eq!(live_calls.load(Ordering::SeqCst), 1);
    assert_eq!(latch.wake_count(), 0, "tripping the latch drains one-shot hooks");

    // Registering after failure fires immediately once and stores nothing.
    let late_calls = Arc::new(AtomicUsize::new(0));
    let late = Arc::clone(&late_calls);
    let _late_guard = latch.add_wake_guard(Arc::new(move |reason| {
        assert_eq!(reason, "device gone");
        late.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(late_calls.load(Ordering::SeqCst), 1);
    assert_eq!(latch.wake_count(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn app_gpu_loss_policy_terminal_does_not_leak_shared_core_cycle() {
    fn view(_: &(), _: &mut crate::Cx<()>) -> crate::El { crate::el() }
    let app = crate::App::new(crate::AppSpec::new("cycle-check", (80.0, 40.0), || (), view))
        .gpu_loss_policy(GpuLossPolicy::Terminal);
    let weak_core = Arc::downgrade(&app.shared.core);
    let weak_latch = Arc::downgrade(app.gpu_loss_latch.as_ref().expect("terminal latch"));
    drop(app);
    assert!(weak_core.upgrade().is_none(), "SharedCore must drop with no latch reference cycle");
    assert!(weak_latch.upgrade().is_none(), "GpuLossLatch must drop once App and SharedCore drop");
}

#[test]
fn web_terminal_policy_keeps_page_alive_without_cpu_fallback_or_webgl_restore() {
    use crate::frame::host_step::Gate;
    use crate::platform::web_math::{
        LossAction, WebDrawKind, loss_action_for_policy, web_frame_gate, webgl_prevent_default,
    };

    for is_webgl in [false, true] {
        for gpu_first in [false, true] {
            for embedded in [false, true] {
                for document in [false, true] {
                    assert_eq!(
                        loss_action_for_policy(GpuLossPolicy::Terminal, is_webgl, gpu_first, embedded, document),
                        LossAction::TerminalLatch,
                        "Terminal must latch without CPU fallback, restore pause, or Fatal end",
                    );
                }
            }
        }
    }
    assert!(!webgl_prevent_default(GpuLossPolicy::Terminal), "Terminal must omit event.preventDefault() on webglcontextlost");
    assert!(webgl_prevent_default(GpuLossPolicy::Recover), "Recover keeps event.preventDefault() on webglcontextlost");
    assert!(matches!(web_frame_gate(false, WebDrawKind::TerminalFailed, false), Gate::Skip));
    assert!(matches!(web_frame_gate(false, WebDrawKind::TerminalFailed, true), Gate::Skip));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn frame_teardown_state_defers_teardown_until_surface_texture_is_released() {
    let mut state = FrameTeardownState::default();
    assert_eq!(state, FrameTeardownState::Idle);
    assert!(!state.has_live_texture());

    // Off-frame loss (Idle) tears down immediately.
    let fx = state.step(FrameTeardownEvent::LossNoticed);
    assert_eq!(fx.into_iter().collect::<Vec<_>>(), vec![FrameTeardownEffect::TeardownNow]);
    assert_eq!(state, FrameTeardownState::Idle);

    // Healthy frame: TextureAcquired -> TextureAlive -> TextureReleased -> Idle (no teardown).
    assert!(state.step(FrameTeardownEvent::TextureAcquired).is_empty());
    assert_eq!(state, FrameTeardownState::TextureAlive);
    assert!(state.has_live_texture());
    assert!(state.step(FrameTeardownEvent::TextureReleased).is_empty());
    assert_eq!(state, FrameTeardownState::Idle);
    assert!(!state.has_live_texture());

    // In-frame loss (render destroy, validation error, or submit loss): teardown MUST wait until
    // the SurfaceTexture is dropped (TextureReleased).
    assert!(state.step(FrameTeardownEvent::TextureAcquired).is_empty());
    assert!(state.step(FrameTeardownEvent::LossNoticed).is_empty(), "must not tear down while texture is alive");
    assert_eq!(state, FrameTeardownState::TextureAlivePendingTeardown);
    assert!(state.has_live_texture());
    // Repeated loss notices while texture is alive stay idempotent and never tear down early.
    assert!(state.step(FrameTeardownEvent::LossNoticed).is_empty());
    // Dropping the texture emits TeardownNow and returns to Idle.
    let fx = state.step(FrameTeardownEvent::TextureReleased);
    assert_eq!(fx.into_iter().collect::<Vec<_>>(), vec![FrameTeardownEffect::TeardownNow]);
    assert_eq!(state, FrameTeardownState::Idle);
    assert!(!state.has_live_texture());

    // Neither Terminal nor Recover presents a SurfaceTexture once the device is lost.
    assert!(should_present_after_submit(false, false));
    assert!(!should_present_after_submit(true, false), "Recover must not present after submit-time loss");
    assert!(!should_present_after_submit(false, true), "Terminal must not present after validation latch");
    assert!(!should_present_after_submit(true, true));
}

