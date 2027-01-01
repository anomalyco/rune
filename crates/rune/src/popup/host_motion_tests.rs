//! Deterministic tests for `#7999` `PopupHost` motion clock, `wl_surface.frame` pacing,
//! evicted-`FrameReady` recovery, no-rebuild motion/input frames, and wake scheduling.

use std::cell::Cell;
use std::time::Duration;

use crate::time::Instant;
use crate::{Color, Curve, Cx, Easing, El, Env, Runtime, el, oklch};

use super::super::host::PopupMotionState;
use super::super::{FrameRetryState, MAX_FRAME_RETRY_ATTEMPTS, PopupContext};
use super::*;

fn advance(clock: &Rc<Cell<Instant>>, delta: Duration) {
    clock.set(clock.get() + delta);
}

fn present_count(shared: &Rc<RefCell<MockShared>>, id: PopupId) -> usize {
    shared
        .borrow()
        .ops
        .iter()
        .filter(|op| matches!(op, MockOp::PresentFrame { id: oid, .. } if *oid == id))
        .count()
}

fn schedule_on_parent_rt(host: &mut PopupHost, parent_clock_step: f64) -> (Option<f64>, Option<Duration>) {
    let mut rt = Runtime::new((), |_, _| el(), (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(parent_clock_step);
    let mut due = None;
    rt.update(|_, tx| {
        due = host.schedule_retry_wake(tx);
    });
    rt.schedule_pending_wakes();
    (due, rt.next_wake())
}

#[test]
fn motion_ticks_spring_animation_to_idle_without_rebuilding_builder_view() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    let builds = Rc::new(Cell::new(0u32));
    let b = Rc::clone(&builds);

    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), move |ctx: &PopupContext| {
            b.set(b.get() + 1);
            el().key("btn")
                .size(ctx.rect().width(), ctx.rect().height())
                .fill(oklch(0.25, 0.02, 250.0))
                .hover_fill(oklch(0.45, 0.08, 250.0))
                .hover_motion(
                    Curve::tween(0.12, Easing::EASE_OUT),
                    Curve::tween(0.12, Easing::EASE_OUT),
                )
        })
        .into_handle()
        .expect("open");

    let rect = PopupAnchorRect::new(0.0, 0.0, 180.0, 60.0);
    map_popup(&mut host, &shared, popup.id(), rect, 1);
    assert_eq!(builds.get(), 1, "initial configure builds view once");
    assert_eq!(host.content_motion_state(popup.id()), Some(PopupMotionState::Idle));
    assert_eq!(host.next_motion_delay(), None);

    // Pointer hover starts a color spring animation; input-only frame must NOT rebuild builder.
    advance(&clock, Duration::from_secs(2));
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerEnter {
            id: popup.id(),
            x: 40.0,
            y: 20.0,
        });
    let _ = host.poll_events();
    assert_eq!(builds.get(), 1, "input-only frame must not rebuild builder view");
    assert!(matches!(
        host.content_motion_state(popup.id()),
        Some(PopupMotionState::Running { .. })
    ));
    // Unpaced platform schedules 8 ms motion step without touching FrameRetryState.
    assert_eq!(host.next_motion_delay(), Some(0.008));
    assert_eq!(host.frame_retry_state(), FrameRetryState::Idle);
    assert_eq!(host.next_retry_deadline(10.0), None);

    // Step animation frames until the spring settles back to Idle.
    let before = present_count(&shared, popup.id());
    let mut ticks = 0;
    while matches!(
        host.content_motion_state(popup.id()),
        Some(PopupMotionState::Running { .. })
    ) && ticks < 80
    {
        advance(&clock, Duration::from_millis(16));
        let _ = host.poll_events();
        ticks += 1;
    }
    assert!(ticks > 1 && ticks < 80, "animation must progress and settle (ticks={ticks})");
    assert!(
        present_count(&shared, popup.id()) > before,
        "motion ticks must present intermediate frames"
    );
    assert_eq!(
        builds.get(),
        1,
        "motion-only frames must NEVER rebuild builder views"
    );
    assert_eq!(host.content_motion_state(popup.id()), Some(PopupMotionState::Idle));
    assert_eq!(host.next_motion_delay(), None);

    // Once Idle, advancing time and polling produces zero extra presents.
    let settled_presents = present_count(&shared, popup.id());
    advance(&clock, Duration::from_millis(50));
    let _ = host.poll_events();
    assert_eq!(present_count(&shared, popup.id()), settled_presents);

    // Explicit request_redraw DOES rebuild the builder view.
    assert!(host.request_redraw(popup.id()));
    let _ = host.poll_events();
    assert_eq!(builds.get(), 2);
}

#[test]
fn wayland_frame_pending_suppresses_running_timer_and_recovers_from_evicted_frame_ready() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), |ctx| {
            el().key("anim")
                .size(ctx.rect().width(), ctx.rect().height())
                .fill(Color::BLACK)
                .hover_fill(Color::WHITE)
                .hover_motion(
                    Curve::tween(0.25, Easing::EASE_OUT),
                    Curve::tween(0.25, Easing::EASE_OUT),
                )
        })
        .into_handle()
        .expect("open");

    let rect = PopupAnchorRect::new(0.0, 0.0, 120.0, 60.0);
    map_popup(&mut host, &shared, popup.id(), rect, 1);

    // Arm Wayland wl_surface.frame callback while starting animation.
    shared.borrow_mut().frame_pending.insert(popup.id());
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerEnter {
            id: popup.id(),
            x: 20.0,
            y: 20.0,
        });
    let _ = host.poll_events();
    assert!(matches!(
        host.content_motion_state(popup.id()),
        Some(PopupMotionState::Running { .. })
    ));
    // While wl_surface.frame is pending, next_motion_delay() returns None and schedule_retry_wake
    // schedules no polling timer.
    assert_eq!(host.next_motion_delay(), None);
    let (scheduled, _) = schedule_on_parent_rt(&mut host, 1.0);
    assert_eq!(scheduled, None);

    // Polling mid-callback does not present an extra unpaced motion frame.
    let before = present_count(&shared, popup.id());
    advance(&clock, Duration::from_millis(8));
    let _ = host.poll_events();
    assert_eq!(present_count(&shared, popup.id()), before);

    // Simulate a deferred dirty present gated on wl_surface.frame, followed by wl_callback.done
    // whose noisy FrameReady event was evicted from a full mailbox (frame_pending becomes false
    // WITHOUT any BackendEvent::FrameReady arriving!).
    shared.borrow_mut().defer_present = true;
    shared.borrow_mut().defer_for_frame_cb = true;
    assert!(host.request_redraw(popup.id()));
    let _ = host.poll_events();
    assert!(host.has_pending_frames());
    assert!(!host.has_retryable_frames());

    // Compositor finishes frame callback, but FrameReady was evicted -> backend reports not pending.
    shared.borrow_mut().defer_present = false;
    shared.borrow_mut().defer_for_frame_cb = false;
    shared.borrow_mut().frame_pending.remove(&popup.id());
    let before_recover = present_count(&shared, popup.id());
    advance(&clock, Duration::from_millis(16));
    let _ = host.poll_events();
    assert_eq!(
        present_count(&shared, popup.id()),
        before_recover + 1,
        "flush_dirty_popups must recover automatically when is_frame_pending clears without FrameReady"
    );
    assert!(!host.has_pending_frames());
}

struct WakeState {
    armed: bool,
    fired: bool,
}

fn wake_view(s: &WakeState, _: &mut Cx<WakeState>) -> El {
    let fill = if s.fired { Color::WHITE } else { Color::BLACK };
    el().key("timer")
        .size(120.0, 60.0)
        .fill(fill)
        .on_hover_change(|s: &mut WakeState, over, tx| {
            if over && !s.armed {
                s.armed = true;
                tx.wake_after(Duration::from_millis(500));
            }
        })
}

#[test]
fn waiting_wake_defers_while_frame_pending_then_schedules_exact_due_delay() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    let popup = host
        .open_stateful(
            &PopupSpec::new(sample_placement()),
            |_| WakeState {
                armed: false,
                fired: false,
            },
            wake_view,
        )
        .into_handle()
        .expect("open_stateful");

    let rect = PopupAnchorRect::new(0.0, 0.0, 120.0, 60.0);
    map_popup(&mut host, &shared, popup.id(), rect, 1);

    // Arm a 500 ms wake while wl_surface.frame is pending: next_motion_delay() stays None
    // consistently until wl_callback.done clears frame_pending.
    shared.borrow_mut().frame_pending.insert(popup.id());
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerEnter {
            id: popup.id(),
            x: 10.0,
            y: 10.0,
        });
    let _ = host.poll_events();
    assert!(matches!(
        host.content_motion_state(popup.id()),
        Some(PopupMotionState::Waiting { .. })
    ));
    assert_eq!(host.next_motion_delay(), None);
    assert_eq!(schedule_on_parent_rt(&mut host, 0.0).0, None);

    // wl_callback.done arrives at +200 ms: still before due -> zero repaint, and
    // schedule_retry_wake immediately schedules the remaining ~0.3 s Waiting deadline.
    let presents_before = present_count(&shared, popup.id());
    shared.borrow_mut().frame_pending.remove(&popup.id());
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::FrameReady { id: popup.id() });
    advance(&clock, Duration::from_millis(200));
    let _ = host.poll_events();
    assert_eq!(present_count(&shared, popup.id()), presents_before);
    let delay1 = host.next_motion_delay().expect("remaining delay");
    assert!(
        (delay1 - 0.3).abs() < 1e-3,
        "expected ~0.3 s remaining delay, got {delay1}"
    );

    let (scheduled, next_wake) = schedule_on_parent_rt(&mut host, 0.0);
    assert!(
        scheduled.is_some_and(|d| (d - 0.3).abs() < 1e-3),
        "schedule_retry_wake must schedule Waiting wake, got {scheduled:?}"
    );
    assert!(next_wake.is_some());

    // Advance remaining 300 ms: due fires and transitions back to Idle.
    advance(&clock, Duration::from_millis(300));
    let _ = host.poll_events();
    assert_eq!(present_count(&shared, popup.id()), presents_before + 1);
    assert_eq!(host.content_motion_state(popup.id()), Some(PopupMotionState::Idle));
    assert_eq!(host.next_motion_delay(), None);
}

#[test]
fn animating_popup_in_acquire_miss_backoff_respects_backoff_and_stops_when_exhausted() {
    let (mut host, shared, clock) = host_with_mock_and_clock();
    let popup = host
        .open_interactive(&PopupSpec::new(sample_placement()), |ctx| {
            el().key("long-anim")
                .size(ctx.rect().width(), ctx.rect().height())
                .fill(Color::BLACK)
                .hover_fill(Color::WHITE)
                .hover_motion(
                    Curve::tween(5.0, Easing::EASE_OUT),
                    Curve::tween(5.0, Easing::EASE_OUT),
                )
        })
        .into_handle()
        .expect("open");

    let rect = PopupAnchorRect::new(0.0, 0.0, 120.0, 60.0);
    map_popup(&mut host, &shared, popup.id(), rect, 1);

    // Start long animation, then inject persistent swapchain acquire misses.
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerEnter {
            id: popup.id(),
            x: 20.0,
            y: 20.0,
        });
    let _ = host.poll_events();
    assert!(matches!(
        host.content_motion_state(popup.id()),
        Some(PopupMotionState::Running { .. })
    ));

    shared.borrow_mut().defer_present = true;
    advance(&clock, Duration::from_millis(16));
    let _ = host.poll_events();
    assert!(host.has_retryable_frames());
    // Acquire-miss retry owns the wake schedule: next_motion_delay must NOT emit 8 ms overrides.
    assert_eq!(host.next_motion_delay(), None);

    let mut parent_rt = Runtime::new((), |_, _| el(), (100.0, 100.0), Env::new(true, 1.0));
    parent_rt.frame(1.0);
    let mut last_delay = 0.0;
    for attempt in 1..=MAX_FRAME_RETRY_ATTEMPTS {
        let now_s = parent_rt.clock();
        let mut due = None;
        parent_rt.update(|_, tx| {
            due = host.schedule_retry_wake(tx);
        });
        let due = due.expect("scheduled acquire-miss retry");
        let delay = due - now_s;
        if attempt == 2 {
            assert!(
                delay > 0.012,
                "attempt 2 must back off past 8 ms motion step, got {delay}"
            );
        }
        assert!(delay >= last_delay - 1e-9);
        last_delay = delay;
        parent_rt.frame(delay);
        advance(&clock, Duration::from_secs_f64(delay));
        let _ = host.poll_events();
    }

    // Still actively animating, yet Exhausted MUST stop scheduling wakes completely.
    assert!(matches!(
        host.content_motion_state(popup.id()),
        Some(PopupMotionState::Running { .. })
    ));
    let mut after_exhaust = None;
    parent_rt.update(|_, tx| {
        after_exhaust = host.schedule_retry_wake(tx);
    });
    assert_eq!(host.frame_retry_state(), FrameRetryState::Exhausted);
    assert_eq!(host.next_motion_delay(), None);
    assert_eq!(after_exhaust, None);

    // Once acquire recovers, present succeeds and unpaced 8 ms animation pacing resumes.
    shared.borrow_mut().defer_present = false;
    advance(&clock, Duration::from_millis(16));
    let _ = host.poll_events();
    assert_eq!(host.frame_retry_state(), FrameRetryState::Idle);
    assert_eq!(host.next_motion_delay(), Some(0.008));
}

fn open_scrollable_popup(host: &mut PopupHost, shared: &Rc<RefCell<MockShared>>, rows: usize) -> PopupId {
    let popup = host
        .open_with(&PopupSpec::new(sample_placement()), move |rect, _| {
            let mut list = crate::col().w_full();
            for i in 0..rows {
                list = list.child(el().key(format!("row-{i}")).size(rect.width(), 24.0));
            }
            crate::col()
                .key("menu-scroll")
                .size(rect.width(), rect.height())
                .scroll(crate::ScrollSpec::default())
                .child(list)
        })
        .into_handle()
        .expect("open_with");
    map_popup(
        host,
        shared,
        popup.id(),
        PopupAnchorRect::new(0.0, 0.0, 180.0, 120.0),
        1,
    );
    popup.id()
}

#[test]
fn popup_discrete_wheel_glides_smoothly_and_uses_native_momentum_defaults() {
    use crate::platform::layer_shell_machine::pointer::{self as ls_pointer, Axis, AxisSource};

    let (mut host, shared, clock) = host_with_mock_and_clock();
    let id = open_scrollable_popup(&mut host, &shared, 30);

    {
        let core = host.content_core_mut(id).expect("popup runtime");
        assert!(core.wheel_glide(), "popups must keep smooth wheel glide enabled by default");
        #[cfg(not(target_arch = "wasm32"))]
        assert_eq!(
            core.trackpad_momentum(),
            crate::runtime::NATIVE_TRACKPAD_MOMENTUM,
            "popups must match the native trackpad momentum default"
        );
        assert_eq!(core.host_trackpad_momentum(), cfg!(target_os = "macos"));
        core.set_system_reduced_motion(false);
    }

    let mut axis = ls_pointer::State::default();
    let _ = ls_pointer::step(&mut axis, ls_pointer::Event::AxisSource(AxisSource::Wheel));
    let _ = ls_pointer::step(
        &mut axis,
        ls_pointer::Event::AxisValue120 { axis: Axis::Vertical, value120: 120 },
    );
    let ls_pointer::Effect::Wheel(notch) = ls_pointer::step(
        &mut axis,
        ls_pointer::Event::Frame { mods: crate::Mods::default(), framed: true },
    )
    .into_iter()
    .next()
    .expect("wheel effect");

    {
        let mut s = shared.borrow_mut();
        s.pending_events.push_back(BackendEvent::PointerEnter { id, x: 60.0, y: 60.0 });
        s.pending_events.push_back(BackendEvent::PointerWheel { id, x: 60.0, y: 60.0, wheel: notch });
    }
    let _ = host.poll_events();
    let first = host.content_scroll_offset_f64(id, "menu-scroll").expect("offset").1;
    assert!(
        matches!(host.content_motion_state(id), Some(PopupMotionState::Running { .. })),
        "discrete wheel notch must start a glide animation"
    );
    assert!(first < 120.0, "discrete wheel notch must not jump 120 pt in one frame (got {first})");

    advance(&clock, Duration::from_millis(16));
    let _ = host.poll_events();
    let mid = host.content_scroll_offset_f64(id, "menu-scroll").expect("offset").1;
    assert!(mid > first && mid < 120.0, "expected intermediate glide offset, got {first} -> {mid}");

    let mut ticks = 1;
    while matches!(host.content_motion_state(id), Some(PopupMotionState::Running { .. })) && ticks < 40 {
        advance(&clock, Duration::from_millis(16));
        let _ = host.poll_events();
        ticks += 1;
    }
    let settled = host.content_scroll_offset_f64(id, "menu-scroll").expect("offset").1;
    assert!(ticks > 2 && ticks < 40, "wheel glide must span multiple frames and settle (ticks={ticks})");
    assert!((settled - 120.0).abs() < 1.0, "wheel glide must land near 120 pt, got {settled}");
    // Drain any post-scroll settle timer (e.g. 100 ms hover-hold/scroll-idle wake) to Idle.
    for _ in 0..10 {
        let Some(delay) = host.next_motion_delay() else { break };
        advance(&clock, Duration::from_secs_f64(delay) + Duration::from_millis(1));
        let _ = host.poll_events();
    }
    assert_eq!(host.content_motion_state(id), Some(PopupMotionState::Idle));
    assert_eq!(host.next_motion_delay(), None);
}

#[test]
fn popup_trackpad_fling_coasts_after_finger_lift() {
    use crate::input::host_events::{CompactOptF32, WheelInput, WheelSourceKind};

    let (mut host, shared, clock) = host_with_mock_and_clock();
    let id = open_scrollable_popup(&mut host, &shared, 60);

    {
        let core = host.content_core_mut(id).expect("popup runtime");
        core.set_system_reduced_motion(false);
        // Exercise the synthesized momentum path (enabled by default on Linux/BSD) on every host.
        core.set_trackpad_momentum(true);
        core.set_host_trackpad_momentum(false);
    }

    let phase_wheel = |phase: crate::GesturePhase, dy: f32| WheelInput {
        dx: 0.0,
        dy,
        ticks: CompactOptF32::NONE,
        ticks_x: CompactOptF32::NONE,
        unrouted_dy: None,
        page: false,
        mods: crate::Mods::default(),
        phase,
        cancelled: false,
        precise: true,
        notch: false,
        pinch: false,
        source: WheelSourceKind::Unknown,
    };

    shared.borrow_mut().pending_events.push_back(BackendEvent::PointerEnter { id, x: 60.0, y: 60.0 });
    let _ = host.poll_events();

    for (phase, dy) in [
        (crate::GesturePhase::Began, -40.0),
        (crate::GesturePhase::Moved, -40.0),
        (crate::GesturePhase::Moved, -40.0),
        (crate::GesturePhase::Ended, 0.0),
    ] {
        advance(&clock, Duration::from_millis(16));
        shared.borrow_mut().pending_events.push_back(BackendEvent::PointerWheel {
            id,
            x: 60.0,
            y: 60.0,
            wheel: phase_wheel(phase, dy),
        });
        let _ = host.poll_events();
    }

    let at_lift = host.content_scroll_offset_f64(id, "menu-scroll").expect("offset").1;
    assert!(at_lift > 0.0, "trackpad pan must scroll before lift, got {at_lift}");
    assert!(
        matches!(host.content_motion_state(id), Some(PopupMotionState::Running { .. })),
        "trackpad fling must keep animating after fingers lift"
    );

    let mut ticks = 0;
    while matches!(host.content_motion_state(id), Some(PopupMotionState::Running { .. })) && ticks < 240 {
        advance(&clock, Duration::from_millis(16));
        let _ = host.poll_events();
        ticks += 1;
    }
    let after_coast = host.content_scroll_offset_f64(id, "menu-scroll").expect("offset").1;
    assert!(ticks > 2 && ticks < 240, "fling must coast across frames and settle (ticks={ticks})");
    assert!(
        after_coast > at_lift + 20.0,
        "fling must coast past lift offset {at_lift}, got {after_coast}"
    );
    for _ in 0..10 {
        let Some(delay) = host.next_motion_delay() else { break };
        advance(&clock, Duration::from_secs_f64(delay) + Duration::from_millis(1));
        let _ = host.poll_events();
    }
    assert_eq!(host.content_motion_state(id), Some(PopupMotionState::Idle));
    assert_eq!(host.next_motion_delay(), None);
}

fn push_primary_click(shared: &Rc<RefCell<MockShared>>, id: PopupId, serial: u32, x: f32, y: f32) {
    let mut s = shared.borrow_mut();
    for (offset, pressed) in [(0, true), (1, false)] {
        s.pending_events.push_back(BackendEvent::PointerButton {
            id,
            seat: 1,
            serial: serial + offset,
            button: crate::PointerButton::Primary,
            pressed,
            x,
            y,
        });
    }
}

#[test]
fn popup_slow_clicks_reset_click_count_for_stateful_popup() {
    struct ClickState {
        clicks: Rc<RefCell<Vec<u32>>>,
    }
    fn view(_: &ClickState, _: &mut Cx<ClickState>) -> El {
        el().key("btn")
            .role("button")
            .size(120.0, 60.0)
            .on_press(|s: &mut ClickState, tx: &mut crate::Tx| {
                s.clicks.borrow_mut().push(tx.press_clicks());
            })
    }

    let (mut host, shared, clock) = host_with_mock_and_clock();
    let clicks: Rc<RefCell<Vec<u32>>> = Rc::default();
    let recorded = Rc::clone(&clicks);
    let popup = host
        .open_stateful(
            &PopupSpec::new(sample_placement()),
            move |_| ClickState { clicks: recorded },
            view,
        )
        .into_handle()
        .expect("open_stateful");
    let id = popup.id();
    map_popup(&mut host, &shared, id, PopupAnchorRect::new(0.0, 0.0, 120.0, 60.0), 1);

    // First click, then a second click 2 s later while idle.
    push_primary_click(&shared, id, 10, 40.0, 20.0);
    let _ = host.poll_events();
    advance(&clock, Duration::from_secs(2));
    push_primary_click(&shared, id, 12, 40.0, 20.0);
    let _ = host.poll_events();

    // Another 2 s pause with a 1 px pointer move before the press (must not swallow idle time).
    advance(&clock, Duration::from_secs(2));
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerMotion { id, x: 41.0, y: 20.0 });
    let _ = host.poll_events();
    push_primary_click(&shared, id, 14, 41.0, 20.0);
    let _ = host.poll_events();

    // Another 2 s pause with an intervening redraw before the press.
    advance(&clock, Duration::from_secs(2));
    assert!(host.request_redraw(id));
    let _ = host.poll_events();
    push_primary_click(&shared, id, 16, 41.0, 20.0);
    let _ = host.poll_events();

    // Fast follow-up click (100 ms) still counts as a double click.
    advance(&clock, Duration::from_millis(100));
    push_primary_click(&shared, id, 18, 41.0, 20.0);
    let _ = host.poll_events();

    assert_eq!(*clicks.borrow(), vec![1, 1, 1, 1, 2]);
}

#[test]
fn popup_slow_clicks_reset_click_count_for_shared_popup() {
    struct State {
        host: PopupHost,
        clicks: Vec<u32>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("btn")
            .role("button")
            .size(120.0, 60.0)
            .on_press(|s: &mut State, tx: &mut crate::Tx| {
                s.clicks.push(tx.press_clicks());
            })
    }

    let (host, shared, clock) = host_with_mock_and_clock();
    let mut state = State { host, clicks: Vec::new() };
    let popup = state
        .host
        .open_shared(&PopupSpec::new(sample_placement()), view)
        .into_handle()
        .expect("open_shared");
    let id = popup.id();
    shared.borrow_mut().pending_events.push_back(BackendEvent::Configured {
        id,
        serial: 1,
        rect: PopupAnchorRect::new(0.0, 0.0, 120.0, 60.0),
    });
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    push_primary_click(&shared, id, 10, 40.0, 20.0);
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    advance(&clock, Duration::from_secs(2));
    push_primary_click(&shared, id, 12, 40.0, 20.0);
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    advance(&clock, Duration::from_secs(2));
    shared
        .borrow_mut()
        .pending_events
        .push_back(BackendEvent::PointerMotion { id, x: 41.0, y: 20.0 });
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    push_primary_click(&shared, id, 14, 41.0, 20.0);
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    advance(&clock, Duration::from_secs(2));
    assert!(state.host.request_redraw(id));
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);
    push_primary_click(&shared, id, 16, 41.0, 20.0);
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    advance(&clock, Duration::from_millis(100));
    push_primary_click(&shared, id, 18, 41.0, 20.0);
    let _ = PopupHost::poll_shared(&mut state, |s| &mut s.host);

    assert_eq!(state.clicks, vec![1, 1, 1, 1, 2]);
}
