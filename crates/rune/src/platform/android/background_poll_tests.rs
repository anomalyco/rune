//! Host-side tests for Android background `AppSpec::poll` turns while paused/locked:
//! non-drawing `BackgroundTick` lifecycle transitions, 10 Hz timer clamping, timer cancellation,
//! `PageStack::background_tick` integration with real `Runtime<S>` / `AppHandle::update`, and
//! `RuneView.kt` / JNI callback survival across `onPause` and `surfaceDestroyed`.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::{App, AppSpec, WindowOptions, WindowSpec, el};

use super::machine::{
    self, Effect, Event, MIN_BACKGROUND_WAKE_SECS, State, Surface,
};
use super::stack::PageStack;

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

fn attach_and_settle(state: &mut State) {
    let _ = run(state, Event::Started);
    let _ = run(state, Event::Resumed);
    let _ = run(
        state,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    let _ = run(state, Event::Frame);
    let _ = run(
        state,
        Event::FrameDone {
            drew: true,
            animating: false,
            wake_after_secs: None,
            editor: None,
            ime_restart: false,
            field_tap: false,
        },
    );
}

#[test]
fn pause_and_lock_run_background_tick_clamp_to_10hz_and_never_draw() {
    let mut s = State::default();
    attach_and_settle(&mut s);

    // Screen locks: Paused runs a non-drawing BackgroundTick; SurfaceDestroyed detaches surface;
    // Stopped marks hidden and runs one more BackgroundTick so poll sees window_visible == false.
    let paused = run(&mut s, Event::Paused);
    assert_eq!(paused, [Effect::SetActive(false), Effect::BackgroundTick]);
    assert!(!s.can_draw());
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert_eq!(s.surface, Surface::Detached);
    assert_eq!(
        run(&mut s, Event::Stopped),
        [Effect::SetVisible(false), Effect::BackgroundTick],
    );

    // Sub-100 ms (60/120 Hz) poll wakes clamp up to MIN_BACKGROUND_WAKE_SECS (10 Hz).
    for fast in [-1.0, 0.0, 0.008, 0.016, 0.05] {
        let fx = run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(fast),
            },
        );
        assert_eq!(
            fx,
            [Effect::ScheduleWakeAfter(MIN_BACKGROUND_WAKE_SECS)],
            "fast delay {fast} must clamp to 10 Hz",
        );
        assert!(s.wake_timer_armed);

        // Wake while paused + surface-detached runs another BackgroundTick (never DrawFrame/ScheduleFrame).
        assert_eq!(run(&mut s, Event::Wake), [Effect::BackgroundTick]);
    }

    // Longer delays pass through unchanged.
    assert_eq!(
        run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(2.5),
            },
        ),
        [Effect::ScheduleWakeAfter(2.5)],
    );
    assert!(s.wake_timer_armed);
}

#[test]
fn background_idle_and_non_finite_wakes_cancel_timer_and_latch_dirty_for_resume() {
    let mut s = State::default();
    attach_and_settle(&mut s);
    assert!(!s.pending_wake);

    let _ = run(&mut s, Event::Paused);
    let _ = run(&mut s, Event::SurfaceDestroyed);
    let _ = run(&mut s, Event::Stopped);

    // Non-finite wake deadlines cancel an armed timer instead of scheduling a bogus delay.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert_eq!(
            run(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: false,
                    wake_after_secs: Some(0.5),
                },
            ),
            [Effect::ScheduleWakeAfter(0.5)],
        );
        assert!(s.wake_timer_armed);
        assert_eq!(
            run(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: false,
                    wake_after_secs: Some(bad),
                },
            ),
            [Effect::CancelWakeTimer],
        );
        assert!(!s.wake_timer_armed);
    }

    // Arm a timer, then go idle with dirty=true: cancels the timer and latches pending_wake.
    let _ = run(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(1.0),
        },
    );
    assert!(s.wake_timer_armed);
    assert_eq!(
        run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: true,
                wake_after_secs: None,
            },
        ),
        [Effect::CancelWakeTimer],
    );
    assert!(!s.wake_timer_armed);
    assert!(s.pending_wake);

    // Already idle: another idle tick does not redundantly emit CancelWakeTimer.
    assert!(
        run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: None,
            },
        )
        .is_empty()
    );

    // Unlocking resumes and redraws once the surface reattaches.
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    let created = run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    assert!(created.contains(&Effect::ScheduleFrame));
    assert!(!s.pending_wake);
}

#[test]
fn resume_detach_and_destroy_cancel_armed_background_timer_and_guard_late_events() {
    // 1. Resumed while surface is still detached cancels the armed background timer.
    {
        let mut s = State::default();
        attach_and_settle(&mut s);
        let _ = run(&mut s, Event::Paused);
        let _ = run(&mut s, Event::SurfaceDestroyed);
        let _ = run(&mut s, Event::Stopped);
        let _ = run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.wake_timer_armed);

        assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
        assert_eq!(
            run(&mut s, Event::Resumed),
            [Effect::SetActive(true), Effect::CancelWakeTimer],
        );
        assert!(!s.wake_timer_armed);
        assert!(s.pending_wake);

        // While resumed without a surface yet, Wake latches pending_wake without BackgroundTick.
        assert!(run(&mut s, Event::Wake).is_empty());
        assert!(s.pending_wake);
    }

    // 2. Resumed while surface stayed attached schedules a frame (which clears wake_timer_armed).
    {
        let mut s = State::default();
        attach_and_settle(&mut s);
        let _ = run(&mut s, Event::Paused);
        let _ = run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.wake_timer_armed);

        assert_eq!(
            run(&mut s, Event::Resumed),
            [Effect::SetActive(true), Effect::ScheduleFrame],
        );
        assert!(!s.wake_timer_armed);
    }

    // 3. Zero-size resumed foreground latches pending_wake without emitting BackgroundTick.
    {
        let mut s = State::default();
        attach_and_settle(&mut s);
        let _ = run(
            &mut s,
            Event::SurfaceChanged {
                width_px: 0,
                height_px: 0,
                scale: 3.0,
            },
        );
        assert!(s.resumed && !s.can_draw());
        assert!(run(&mut s, Event::Wake).is_empty());
        assert!(s.pending_wake);
    }

    // 4. Config-change detach cancels an armed timer without emitting BackgroundTick, and
    //    wakes while detached only latch pending_wake.
    {
        let mut s = State::default();
        attach_and_settle(&mut s);
        let _ = run(&mut s, Event::Paused);
        let _ = run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.wake_timer_armed);

        let detached = run(&mut s, Event::DetachForConfigChange);
        assert!(detached.contains(&Effect::CancelWakeTimer));
        assert!(!detached.contains(&Effect::BackgroundTick));
        assert_eq!(detached.last(), Some(&Effect::DetachHost));
        assert!(!s.wake_timer_armed);
        assert!(s.detached);

        assert!(run(&mut s, Event::Wake).is_empty());
        assert!(
            run(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: true,
                    wake_after_secs: Some(0.2),
                },
            )
            .is_empty()
        );
        assert!(!s.wake_timer_armed);
        assert!(s.pending_wake);
    }

    // 5. Destroy cancels an armed timer and ignores subsequent Wake and BackgroundTickDone.
    {
        let mut s = State::default();
        attach_and_settle(&mut s);
        let _ = run(&mut s, Event::Paused);
        let _ = run(&mut s, Event::SurfaceDestroyed);
        let _ = run(&mut s, Event::Stopped);
        let _ = run(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.wake_timer_armed);

        assert_eq!(
            run(&mut s, Event::Destroy),
            [Effect::CancelWakeTimer, Effect::Shutdown],
        );
        assert!(!s.wake_timer_armed);
        assert!(s.destroyed);
        assert!(run(&mut s, Event::Wake).is_empty());
        assert!(
            run(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: true,
                    wake_after_secs: Some(0.5),
                },
            )
            .is_empty()
        );
    }
}

#[test]
fn page_stack_background_tick_drains_shared_updates_and_polls_without_layout() {
    drop(crate::windows::take_opened());

    struct CallState {
        polls: Arc<AtomicUsize>,
        keep_polling: Arc<AtomicBool>,
        poll_delay_ms: Arc<AtomicUsize>,
        packets: usize,
        visible_when_polled: Arc<AtomicBool>,
    }

    let polls = Arc::new(AtomicUsize::new(0));
    let keep_polling = Arc::new(AtomicBool::new(true));
    let poll_delay_ms = Arc::new(AtomicUsize::new(5));
    let visible_when_polled = Arc::new(AtomicBool::new(true));
    let waker_hits = Arc::new(AtomicUsize::new(0));

    let polls_c = Arc::clone(&polls);
    let keep_c = Arc::clone(&keep_polling);
    let delay_c = Arc::clone(&poll_delay_ms);
    let vis_c = Arc::clone(&visible_when_polled);

    let mut spec = AppSpec::new(
        "VoiceCall",
        (360.0, 800.0),
        || unreachable!("state supplied via App::with_state"),
        |_s: &CallState, _cx| el().size(360.0, 800.0),
    );
    spec.poll = Some(|s, _clock, tx| {
        s.polls.fetch_add(1, Ordering::Relaxed);
        s.visible_when_polled
            .store(tx.window_visible(), Ordering::Relaxed);
        if s.keep_polling.load(Ordering::Relaxed) {
            let ms = s.poll_delay_ms.load(Ordering::Relaxed) as u64;
            tx.wake_after(Duration::from_millis(ms));
        }
        false
    });

    let app = App::new(spec).with_state(CallState {
        polls: Arc::clone(&polls_c),
        keep_polling: Arc::clone(&keep_c),
        poll_delay_ms: Arc::clone(&delay_c),
        packets: 0,
        visible_when_polled: Arc::clone(&vis_c),
    });
    let handle = app.handle();

    // Also register a secondary hidden window that is never opened/started to confirm
    // background_tick skips unstarted slots without pending work, and marks a newly started
    // secondary runtime hidden before draining a queued AppHandle::update or polling it.
    struct SecondaryState {
        polls: Arc<AtomicUsize>,
        updates: Arc<AtomicUsize>,
        views: Arc<AtomicUsize>,
        visible_in_update: Arc<AtomicBool>,
        visible_in_poll: Arc<AtomicBool>,
    }
    let secondary_polls = Arc::new(AtomicUsize::new(0));
    let secondary_updates = Arc::new(AtomicUsize::new(0));
    let secondary_views = Arc::new(AtomicUsize::new(0));
    let secondary_vis_update = Arc::new(AtomicBool::new(true));
    let secondary_vis_poll = Arc::new(AtomicBool::new(true));
    let mut secondary_spec = AppSpec::new(
        "Secondary",
        (360.0, 800.0),
        || unreachable!("state supplied via App::with_state"),
        |s: &SecondaryState, _cx| {
            s.views.fetch_add(1, Ordering::Relaxed);
            el().size(360.0, 800.0)
        },
    );
    secondary_spec.poll = Some(|s, _clock, tx| {
        s.polls.fetch_add(1, Ordering::Relaxed);
        s.visible_in_poll.store(tx.window_visible(), Ordering::Relaxed);
        false
    });
    let secondary_app = App::new(secondary_spec).with_state(SecondaryState {
        polls: Arc::clone(&secondary_polls),
        updates: Arc::clone(&secondary_updates),
        views: Arc::clone(&secondary_views),
        visible_in_update: Arc::clone(&secondary_vis_update),
        visible_in_poll: Arc::clone(&secondary_vis_poll),
    });
    let secondary_handle = secondary_app.handle();
    let secondary = WindowSpec::from_app("secondary", secondary_app)
        .options(WindowOptions::default().visible(false));

    let hits = Arc::clone(&waker_hits);
    let mut stack = PageStack::new(Arc::new(move || {
        hits.fetch_add(1, Ordering::Relaxed);
    }));
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_initial(vec![WindowSpec::from_app("main", app).into(), secondary.into()]);
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.step_top_frame(0.0);

    let commits_before_lock = stack.top_runtime_core().expect("root runtime").commit_generation();
    assert!(commits_before_lock >= 1);

    // Screen locks: focus lost, surface detached, activity stopped (hidden).
    stack.set_host_focused(false);
    stack.set_host_visible(false);

    // Simulate a background voice-call thread delivering an AppHandle::update while locked.
    let polls_before = polls.load(Ordering::Relaxed);
    handle.update(|s, _tx| {
        s.packets += 1;
    });
    assert!(waker_hits.load(Ordering::Relaxed) >= 1, "AppHandle::update must invoke waker");

    let (dirty, wake_after) = stack.background_tick();
    assert!(dirty, "AppHandle::update state change must mark background_tick dirty");
    assert_eq!(
        polls.load(Ordering::Relaxed),
        polls_before + 1,
        "AppSpec::poll must run during background_tick while screen is locked",
    );
    assert!(
        !visible_when_polled.load(Ordering::Relaxed),
        "poll must observe window_visible() == false after Stopped",
    );
    assert_eq!(
        secondary_polls.load(Ordering::Relaxed),
        0,
        "unstarted secondary page must not be lazily initialized by background_tick",
    );
    let delay = wake_after.expect("poll's wake_after(5ms) must return a wake deadline");
    assert!(
        delay <= 0.05 && delay >= 0.0,
        "expected ~5ms wake deadline before 10 Hz clamp, got {delay:?}",
    );
    assert_eq!(
        stack.top_runtime_core().expect("root runtime").commit_generation(),
        commits_before_lock,
        "background_tick must never run layout or commit frames while locked",
    );

    // When poll stops asking for wakes and nothing changes, background_tick returns clean + None.
    keep_polling.store(false, Ordering::Relaxed);
    // Advance the monotonic clock strictly past the 5 ms wake with comfortable headroom so the
    // next poll runs and clears its schedule even on a loaded CI runner.
    let past_deadline = crate::time::now() + Duration::from_millis(25);
    while crate::time::now() < past_deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (dirty_idle, wake_idle) = stack.background_tick();
    assert!(!dirty_idle, "idle poll returning false must not mark dirty");
    assert_eq!(wake_idle, None, "idle poll must clear wake_after_secs to None");
    assert_eq!(
        stack.top_runtime_core().expect("root runtime").commit_generation(),
        commits_before_lock,
    );

    // Queueing an AppHandle::update on the never-shown secondary page while stopped starts its
    // runtime to deliver the update, and both the update and its first poll must observe
    // window_visible() == false without running view/layout.
    secondary_handle.update(|s, tx| {
        s.updates.fetch_add(1, Ordering::Relaxed);
        s.visible_in_update.store(tx.window_visible(), Ordering::Relaxed);
    });
    let (sec_dirty, _sec_wake) = stack.background_tick();
    assert!(sec_dirty, "secondary AppHandle::update must mark background_tick dirty");
    assert_eq!(secondary_updates.load(Ordering::Relaxed), 1);
    assert!(
        !secondary_vis_update.load(Ordering::Relaxed),
        "secondary AppHandle::update must observe window_visible() == false while locked",
    );
    assert_eq!(secondary_polls.load(Ordering::Relaxed), 1);
    assert!(
        !secondary_vis_poll.load(Ordering::Relaxed),
        "secondary first poll must observe window_visible() == false while locked",
    );
    assert_eq!(secondary_views.load(Ordering::Relaxed), 0, "secondary page must not render");
    assert_eq!(
        stack.top_runtime_core().expect("root runtime").commit_generation(),
        commits_before_lock,
    );
}

#[test]
fn page_stack_background_tick_merges_earliest_wake_across_initialized_pages() {
    drop(crate::windows::take_opened());

    let root_polls = Arc::new(AtomicUsize::new(0));
    let sub_polls = Arc::new(AtomicUsize::new(0));

    let mut root_spec = AppSpec::new(
        "Root",
        (360.0, 800.0),
        || unreachable!("state supplied via App::with_state"),
        |_s: &Arc<AtomicUsize>, _cx| el().size(360.0, 800.0),
    );
    root_spec.poll = Some(|s, _clock, tx| {
        s.fetch_add(1, Ordering::Relaxed);
        tx.wake_after(Duration::from_millis(800));
        false
    });

    let mut sub_spec = AppSpec::new(
        "Sub",
        (360.0, 800.0),
        || unreachable!("state supplied via App::with_state"),
        |_s: &Arc<AtomicUsize>, _cx| el().size(360.0, 800.0),
    );
    sub_spec.poll = Some(|s, _clock, tx| {
        s.fetch_add(1, Ordering::Relaxed);
        tx.wake_after(Duration::from_millis(200));
        false
    });

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_viewport((360.0, 800.0), 3.0);
    stack.set_initial(vec![
        WindowSpec::from_app("main", App::new(root_spec).with_state(Arc::clone(&root_polls))).into(),
        WindowSpec::from_app("sub", App::new(sub_spec).with_state(Arc::clone(&sub_polls))).into(),
    ]);
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.step_top_frame(0.0);

    stack.set_host_focused(false);
    stack.set_host_visible(false);

    let root_before = root_polls.load(Ordering::Relaxed);
    let sub_before = sub_polls.load(Ordering::Relaxed);
    let (_dirty, wake_after) = stack.background_tick();

    assert_eq!(root_polls.load(Ordering::Relaxed), root_before + 1);
    assert_eq!(sub_polls.load(Ordering::Relaxed), sub_before + 1);
    let delay = wake_after.expect("earliest wake deadline across pages");
    assert!(
        delay > 0.05 && delay <= 0.25,
        "expected sub page's 200ms deadline ahead of root's 800ms deadline, got {delay:?}",
    );
}

#[test]
fn kotlin_and_jni_preserve_wakes_across_pause_and_wire_background_tick() {
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let host_mod_src = include_str!("host/mod.rs");
    let emit_src = include_str!("host/emit.rs");
    let jni_src = include_str!("host/jni.rs");

    // RuneView.cancelFrame() must stop Choreographer without dropping wakeRunnable or
    // timerWakeRunnable so cross-thread wakes and background poll timers survive onPause() and
    // surfaceDestroyed().
    let cancel_start = view_src
        .find("fun cancelFrame()")
        .expect("RuneView.cancelFrame()");
    let cancel_end = view_src[cancel_start..]
        .find("fun cancelWakeTimer()")
        .expect("RuneView.cancelWakeTimer()");
    let cancel_slice = &view_src[cancel_start..cancel_start + cancel_end];
    assert!(
        cancel_slice.contains("removeChoreographerFrame()"),
        "RuneView.cancelFrame() must still stop Choreographer callbacks",
    );
    assert!(
        !cancel_slice.contains("removeCallbacks(wakeRunnable)")
            && !cancel_slice.contains("removeCallbacks(timerWakeRunnable)"),
        "RuneView.cancelFrame() must not drop cross-thread wakes or background poll timers on pause",
    );

    // cancelWakeTimer() cancels only timerWakeRunnable (never wakeRunnable).
    let timer_start = cancel_start + cancel_end;
    let timer_end = view_src[timer_start..]
        .find("fun scheduleWakeAfter(")
        .expect("RuneView.scheduleWakeAfter");
    let timer_slice = &view_src[timer_start..timer_start + timer_end];
    assert!(
        timer_slice.contains("mainHandler.removeCallbacks(timerWakeRunnable)")
            && !timer_slice.contains("removeCallbacks(wakeRunnable)"),
        "RuneView.cancelWakeTimer() must remove timerWakeRunnable without dropping wakeRunnable",
    );

    // scheduleFrame() supersedes any pending timerWakeRunnable without dropping wakeRunnable.
    let sched_start = view_src
        .find("fun scheduleFrame()")
        .expect("RuneView.scheduleFrame()");
    let sched_slice = &view_src[sched_start..cancel_start];
    assert!(
        sched_slice.contains("mainHandler.removeCallbacks(timerWakeRunnable)")
            && !sched_slice.contains("removeCallbacks(wakeRunnable)"),
        "RuneView.scheduleFrame() must supersede timerWakeRunnable without dropping wakeRunnable",
    );

    // teardownViewCallbacks() still clears all mainHandler callbacks on detach/destroy.
    let teardown_start = view_src
        .find("private fun teardownViewCallbacks()")
        .expect("RuneView.teardownViewCallbacks()");
    let teardown_end = view_src[teardown_start..]
        .find("fun detachForConfigChange()")
        .expect("RuneView.detachForConfigChange()");
    let teardown_slice = &view_src[teardown_start..teardown_start + teardown_end];
    assert!(
        teardown_slice.contains("mainHandler.removeCallbacksAndMessages(null)"),
        "RuneView.teardownViewCallbacks() must clear queued wakes and timers on detach/destroy",
    );

    // Rust JNI bridge binds cancelWakeTimer and interprets BackgroundTick + CancelWakeTimer.
    assert!(
        host_mod_src.contains("get_method(c\"cancelWakeTimer\", c\"()V\")"),
        "host/mod.rs must bind RuneView.cancelWakeTimer()V",
    );
    assert!(
        emit_src.contains("Effect::BackgroundTick =>")
            && emit_src.contains("host.stack.background_tick()")
            && emit_src.contains("Event::BackgroundTickDone")
            && emit_src.contains("Effect::CancelWakeTimer =>"),
        "host/emit.rs must interpret Effect::BackgroundTick and Effect::CancelWakeTimer",
    );
    let wake_start = jni_src
        .find("unsafe extern \"system\" fn native_wake(")
        .expect("host/jni.rs native_wake");
    let wake_end = jni_src[wake_start..]
        .find("unsafe extern \"system\" fn native_detach_for_config_change(")
        .expect("host/jni.rs native_detach_for_config_change");
    let wake_slice = &jni_src[wake_start..wake_start + wake_end];
    assert!(
        wake_slice.contains("if !host.state.can_draw() && changed")
            && wake_slice.contains("host.state.pending_wake = true;"),
        "host/jni.rs native_wake must latch pending_wake only when !can_draw() and pre-dispatch pump changed state",
    );
}
