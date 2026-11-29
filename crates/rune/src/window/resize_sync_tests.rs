use super::{FenceWaitOutcome, ResizeSync, wait_for_fence_value};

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

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked by effective_reads_process_env_override_without_mutating_parent"]
fn effective_env_child() {
    let expected = match crate::env::var("RUNE_TEST_RESIZE_SYNC_CASE").as_deref() {
        Some("unset") | Some("bogus") => (ResizeSync::Auto, ResizeSync::On, ResizeSync::Off),
        Some("one") | Some("on") | Some("true") | Some("yes") => (ResizeSync::On, ResizeSync::On, ResizeSync::On),
        Some("zero") | Some("off") | Some("false") | Some("no") => (ResizeSync::Off, ResizeSync::Off, ResizeSync::Off),
        Some("auto") => (ResizeSync::Auto, ResizeSync::Auto, ResizeSync::Auto),
        other => panic!("unexpected test case: {other:?}"),
    };
    assert_eq!(ResizeSync::Auto.effective(), expected.0);
    assert_eq!(ResizeSync::On.effective(), expected.1);
    assert_eq!(ResizeSync::Off.effective(), expected.2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn effective_reads_process_env_override_without_mutating_parent() {
    let exe = std::env::current_exe().expect("test binary path");
    for (case, env_value) in [
        ("unset", None),
        ("one", Some("1")),
        ("on", Some("on")),
        ("true", Some("TRUE")),
        ("yes", Some("yes")),
        ("zero", Some("0")),
        ("off", Some("off")),
        ("false", Some("false")),
        ("no", Some("NO")),
        ("auto", Some("auto")),
        ("bogus", Some("bogus")),
    ] {
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--exact")
            .arg("window::resize_sync::tests::effective_env_child")
            .arg("--ignored")
            .arg("--nocapture")
            .env("RUNE_TEST_RESIZE_SYNC_CASE", case);
        match env_value {
            Some(v) => { cmd.env(ResizeSync::ENV_VAR, v); }
            None => { cmd.env_remove(ResizeSync::ENV_VAR); }
        }
        let output = cmd.output().expect("spawn resize_sync env child");
        assert!(
            output.status.success(),
            "case={case} env={env_value:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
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
