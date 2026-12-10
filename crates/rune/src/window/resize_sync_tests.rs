use super::{
    FenceWaitOutcome, PreprimeInputs, PrimingRedrawAction, ResizeSync, ResizeSyncFlags,
    ResizeSyncSignal, SYSCOMMAND_SC_SIZE, preprime_target_size, priming_redraw_action,
    syscommand_is_size, wait_for_fence_value,
};

#[test]
fn resize_sync_defaults_to_auto_and_auto_resolves_to_off() {
    assert_eq!(ResizeSync::default(), ResizeSync::Auto);
    assert!(!ResizeSync::Auto.is_enabled(), "Auto must resolve to off today");
    assert!(!ResizeSync::Off.is_enabled());
    assert!(ResizeSync::On.is_enabled());
}

#[test]
fn parse_env_recognizes_supported_values_and_rejects_unknowns() {
    for raw in ["1", " 1 ", "true", "TRUE", "True", "yes", "YES", "on", "ON", " on "] {
        assert_eq!(ResizeSync::parse_env(raw), Some(ResizeSync::On), "raw={raw:?}");
    }
    for raw in ["0", " 0 ", "false", "FALSE", "False", "no", "NO", "off", "OFF", " off "] {
        assert_eq!(ResizeSync::parse_env(raw), Some(ResizeSync::Off), "raw={raw:?}");
    }
    for raw in ["auto", "AUTO", "Auto", " auto "] {
        assert_eq!(ResizeSync::parse_env(raw), Some(ResizeSync::Auto), "raw={raw:?}");
    }
    for raw in ["", "   ", "2", "only", "sync", "flip", "discard"] {
        assert_eq!(ResizeSync::parse_env(raw), None, "raw={raw:?}");
    }
}

#[test]
fn env_override_precedence_and_kill_switch_over_builder() {
    for configured in [ResizeSync::Auto, ResizeSync::On, ResizeSync::Off] {
        assert_eq!(configured.resolve(None), configured);
        assert_eq!(configured.resolve(Some("")), configured);
        assert_eq!(configured.resolve(Some("unknown")), configured);
        for on in ["1", "true", "yes", "on"] {
            let resolved = configured.resolve(Some(on));
            assert_eq!(resolved, ResizeSync::On);
            assert!(resolved.is_enabled());
        }
        // Kill switch: 0/false/no/off disables even a window built with ResizeSync::On.
        for off in ["0", "false", "no", "off"] {
            let resolved = configured.resolve(Some(off));
            assert_eq!(resolved, ResizeSync::Off);
            assert!(!resolved.is_enabled());
        }
        let resolved = configured.resolve(Some("auto"));
        assert_eq!(resolved, ResizeSync::Auto);
        assert!(!resolved.is_enabled());
    }
}

#[test]
fn per_window_modes_resolve_independently_in_one_process() {
    let win_on = ResizeSync::On;
    let win_off = ResizeSync::Off;
    let win_auto = ResizeSync::Auto;

    // With no env override, each window keeps its own configured mode.
    assert!(win_on.resolve(None).is_enabled());
    assert!(!win_off.resolve(None).is_enabled());
    assert!(!win_auto.resolve(None).is_enabled());

    // Unrecognized env leaves each window's configured mode intact.
    assert!(win_on.resolve(Some("bogus")).is_enabled());
    assert!(!win_off.resolve(Some("bogus")).is_enabled());
    assert!(!win_auto.resolve(Some("bogus")).is_enabled());

    // Kill switch overrides every window, including On.
    assert!(!win_on.resolve(Some("0")).is_enabled());
    assert!(!win_off.resolve(Some("0")).is_enabled());
    assert!(!win_auto.resolve(Some("0")).is_enabled());

    // Env On enables every window, including Off and Auto.
    assert!(win_on.resolve(Some("1")).is_enabled());
    assert!(win_off.resolve(Some("1")).is_enabled());
    assert!(win_auto.resolve(Some("1")).is_enabled());
}

#[test]
fn fence_wait_fast_paths_zero_and_already_completed_without_touching_event() {
    let touched = std::cell::Cell::new(false);
    assert_eq!(
        wait_for_fence_value(
            0,
            1_000,
            || { touched.set(true); 0 },
            || touched.set(true),
            |_| { touched.set(true); Ok(()) },
            |_| { touched.set(true); FenceWaitOutcome::TimedOut },
            || 0,
        ),
        Ok(()),
    );
    assert!(!touched.get(), "target == 0 must return before querying fence or event");

    let mut resets = 0;
    let mut arms = 0;
    let mut waits = 0;
    assert_eq!(
        wait_for_fence_value(
            5,
            1_000,
            || 5,
            || resets += 1,
            |_| { arms += 1; Ok(()) },
            |_| { waits += 1; FenceWaitOutcome::Signaled },
            || 0,
        ),
        Ok(()),
    );
    assert_eq!((resets, arms, waits), (0, 0, 0));
}

#[test]
fn fence_wait_resets_stale_signaled_event_from_prior_timeout_before_arming() {
    use std::cell::{Cell, RefCell};

    // Simulate Drag #1 timing out on value 5, then value 5 completing while idle so the auto-reset
    // event is left signaled before Drag #2 waits for value 6.
    let signaled = Cell::new(true);
    let completed = Cell::new(5u64);
    let log = RefCell::new(Vec::<&'static str>::new());
    let wait_calls = Cell::new(0u32);

    let res = wait_for_fence_value(
        6,
        1_000,
        || completed.get(),
        || {
            log.borrow_mut().push("reset");
            signaled.set(false);
        },
        |target| {
            assert_eq!(target, 6);
            assert!(!signaled.get(), "ResetEvent must run strictly before SetEventOnCompletion");
            log.borrow_mut().push("arm");
            Ok(())
        },
        |remaining| {
            assert_eq!(remaining, 1_000);
            log.borrow_mut().push("wait");
            wait_calls.set(wait_calls.get() + 1);
            // If ResetEvent hadn't cleared the stale signal, WaitForSingleObject would return
            // immediately while completed is still 5. Here the event is unsignaled until value 6
            // completes on the GPU.
            assert!(!signaled.get());
            completed.set(6);
            FenceWaitOutcome::Signaled
        },
        || 0,
    );

    assert_eq!(res, Ok(()));
    assert_eq!(wait_calls.get(), 1);
    assert_eq!(*log.borrow(), vec!["reset", "arm", "wait"]);
}

#[test]
fn fence_wait_ignores_late_in_flight_signal_from_earlier_timeout_until_target_completes() {
    use std::cell::Cell;

    // Drag #1 timed out while fence was still at 4 (SetEventOnCompletion(5) still pending).
    // Drag #2 now waits for value 6: the first wakeup arrives when value 5 finishes (still < 6),
    // and only the second wakeup arrives when value 6 finishes.
    let completed = Cell::new(4u64);
    let elapsed = Cell::new(0u32);
    let mut budgets = Vec::new();

    let res = wait_for_fence_value(
        6,
        1_000,
        || completed.get(),
        || {},
        |_| Ok(()),
        |remaining| {
            budgets.push(remaining);
            if budgets.len() == 1 {
                // Late signal from Drag #1's timed-out value 5 at t = 120 ms.
                completed.set(5);
                elapsed.set(120);
                FenceWaitOutcome::Signaled
            } else {
                // Real signal for Drag #2's value 6 at t = 200 ms.
                completed.set(6);
                elapsed.set(200);
                FenceWaitOutcome::Signaled
            }
        },
        || elapsed.get(),
    );

    assert_eq!(res, Ok(()));
    assert_eq!(budgets, vec![1_000, 880], "must keep waiting with remaining budget after stale wakeup");
    assert_eq!(completed.get(), 6);
}

#[test]
fn fence_wait_times_out_if_only_stale_wakeup_arrives_and_fails_on_device_removal() {
    use std::cell::Cell;

    let completed = Cell::new(4u64);
    let elapsed = Cell::new(0u32);
    let mut waits = 0;

    let err = wait_for_fence_value(
        6,
        1_000,
        || completed.get(),
        || {},
        |_| Ok(()),
        |_| {
            waits += 1;
            if waits == 1 {
                completed.set(5);
                elapsed.set(400);
                FenceWaitOutcome::Signaled
            } else {
                elapsed.set(1_000);
                FenceWaitOutcome::TimedOut
            }
        },
        || elapsed.get(),
    );
    assert!(err.is_err(), "stale wakeup at value 5 must not satisfy wait for value 6");
    assert_eq!(waits, 2);

    // D3D11 reports device removal via GetCompletedValue() == u64::MAX.
    let removed = wait_for_fence_value(
        6,
        1_000,
        || u64::MAX,
        || {},
        |_| Ok(()),
        |_| FenceWaitOutcome::Signaled,
        || 0,
    );
    assert!(removed.is_err());

    // WAIT_FAILED surfaces an error with the status code instead of looping.
    let failed = wait_for_fence_value(
        6,
        1_000,
        || 4,
        || {},
        |_| Ok(()),
        |_| FenceWaitOutcome::Failed(0xffff_ffff),
        || 0,
    );
    assert!(failed.unwrap_err().contains("0xffffffff"));
}

#[test]
fn syscommand_is_size_matches_sc_size_variants_and_rejects_move_and_others() {
    // SC_SIZE (0xF000) for keyboard system-menu Size and low-nibble 1..=8 WMSZ_* edge drags.
    for low in 0x0usize..=0xF {
        assert!(
            syscommand_is_size(SYSCOMMAND_SC_SIZE | low),
            "expected SC_SIZE | {low:#x} to match",
        );
    }
    // SC_MOVE (0xF010, including 0xF012 title-bar drag) and unrelated WM_SYSCOMMAND codes.
    for low in 0x0usize..=0xF {
        assert!(
            !syscommand_is_size(0xF010 | low),
            "expected SC_MOVE | {low:#x} to be rejected",
        );
    }
    for other in [0x0000usize, 0xF020, 0xF030, 0xF060, 0xF090, 0xF100, 0xF120, 0xFFFF] {
        assert!(!syscommand_is_size(other), "unexpected match for {other:#x}");
    }
    // Microsoft Learn masks `WM_SYSCOMMAND` `wParam` with `0xFFF0` (low 16 bits minus `0..=3`).
    assert!(syscommand_is_size(0x1_F000));
}

#[test]
fn resize_sync_flags_track_sc_size_depth_moves_and_quick_click_release() {
    let mut flags = ResizeSyncFlags::default();

    // Pure title-bar move (no SC_SIZE on stack): never wakes and never sets size_drag.
    assert!(!flags.on_enter_size_move());
    assert_eq!(
        flags.take(),
        ResizeSyncSignal { entered: true, size_drag: false, exited: false, destroyed: false },
    );
    flags.on_exit_size_move();
    assert_eq!(
        flags.take(),
        ResizeSyncSignal { entered: false, size_drag: false, exited: true, destroyed: false },
    );

    // Aborted SC_SIZE (DefWindowProc returned without entering modal loop) must not leak into a
    // subsequent SC_MOVE.
    flags.push_size_command();
    flags.pop_size_command();
    flags.pop_size_command(); // saturates at 0 without underflow
    assert!(!flags.on_enter_size_move());
    assert!(!flags.take().size_drag);

    // Nested SC_SIZE frames stay marked as size_drag until the outermost guard pops.
    flags.push_size_command();
    flags.push_size_command();
    flags.pop_size_command();
    assert!(flags.on_enter_size_move());
    assert_eq!(
        flags.take(),
        ResizeSyncSignal { entered: true, size_drag: true, exited: false, destroyed: false },
    );
    flags.active = true;
    flags.on_exit_size_move();
    assert!(!flags.active);
    flags.pop_size_command();
    assert_eq!(
        flags.take(),
        ResizeSyncSignal { entered: false, size_drag: false, exited: true, destroyed: false },
    );

    // Brief border tap that enters and exits before Host drains the wake clears size_drag.
    flags.push_size_command();
    assert!(flags.on_enter_size_move());
    flags.on_exit_size_move();
    flags.pop_size_command();
    assert_eq!(
        flags.take(),
        ResizeSyncSignal { entered: true, size_drag: false, exited: true, destroyed: false },
    );
    // Second drain is empty.
    assert_eq!(flags.take(), ResizeSyncSignal::default());
}

#[test]
fn preprime_target_size_enforces_every_precondition() {
    let valid = PreprimeInputs {
        allow_preprime: true,
        size_drag: true,
        exited: false,
        in_size_move: true,
        drawable: true,
        config_size: (1280, 720),
        client_drawable_size: (1280, 720),
    };
    assert_eq!(preprime_target_size(valid), Some((1280, 720)));

    let rejected = [
        PreprimeInputs { allow_preprime: false, ..valid },
        PreprimeInputs { size_drag: false, ..valid },
        PreprimeInputs { exited: true, ..valid },
        PreprimeInputs { in_size_move: false, ..valid },
        PreprimeInputs { drawable: false, ..valid },
        PreprimeInputs { config_size: (0, 720), client_drawable_size: (0, 720), ..valid },
        PreprimeInputs { config_size: (1280, 0), client_drawable_size: (1280, 0), ..valid },
        PreprimeInputs { client_drawable_size: (1300, 720), ..valid },
        PreprimeInputs { client_drawable_size: (1280, 740), ..valid },
    ];
    for inputs in rejected {
        assert_eq!(preprime_target_size(inputs), None, "inputs={inputs:?}");
    }
}

#[test]
fn priming_redraw_action_detaches_without_render_only_when_idle_and_ready() {
    // Active animation / dirty frame always renders and polls post-present.
    for dwm in [None, Some(99), Some(100), Some(101), Some(102), Some(500)] {
        assert_eq!(
            priming_redraw_action(true, 100, dwm, 2),
            PrimingRedrawAction::RenderAndPoll,
            "dwm={dwm:?}",
        );
    }
    // Idle window with unavailable DWM timing aborts back to normal DirectComposition.
    assert_eq!(
        priming_redraw_action(false, 100, None, 2),
        PrimingRedrawAction::AbortUnavailable,
    );
    // Idle window before two compositions elapse still renders to nudge DWM on PSR displays.
    assert_eq!(
        priming_redraw_action(false, 100, Some(100), 2),
        PrimingRedrawAction::RenderAndPoll,
    );
    assert_eq!(
        priming_redraw_action(false, 100, Some(101), 2),
        PrimingRedrawAction::RenderAndPoll,
    );
    // Counter reset (now < presented_at) falls through to RenderAndPoll so step() re-baselines.
    assert_eq!(
        priming_redraw_action(false, 100, Some(5), 2),
        PrimingRedrawAction::RenderAndPoll,
    );
    // Once at least two compositions elapsed, detach directly without a redundant GPU render.
    assert_eq!(
        priming_redraw_action(false, 100, Some(102), 2),
        PrimingRedrawAction::DetachWithoutRender,
    );
    assert_eq!(
        priming_redraw_action(false, 100, Some(u64::MAX), 2),
        PrimingRedrawAction::DetachWithoutRender,
    );
}
