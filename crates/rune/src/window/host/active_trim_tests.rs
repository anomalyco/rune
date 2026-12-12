//! Lifecycle tests for per-window `on_active_trim` piggybacking on Rune's sustained active trim
//! schedule (`RestEffect::TrimUnused` at `SUSTAINED_TRIM_AFTER`).

use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use super::app::{TypedWindowApp, WindowApp, give_back_app, trim_unused_app};
use crate::runtime::{SharedState, Waker};
use crate::window::state::rest::{
    PRESSED_AFTER, REST_AFTER, Rest, RestEffect, RestEvent, SUSTAINED_TRIM_AFTER, step,
};
use crate::{
    App, AppSpec, Color, Cx, El, LoopSpec, PanicPhase, SharedWindowSpec, Tx, WindowSpec, col, el,
    text,
};

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

/// Mirrors `Host::rest_step`'s runtime/app dispatch (without GPU/OS handles) and records whether
/// `trim_unused_app` or `give_back_app` requested a redraw.
fn dispatch_rest(rest: &mut Rest, event: RestEvent, app: &mut dyn WindowApp) -> usize {
    let mut redraws = 0;
    for effect in step(rest, event) {
        match effect {
            RestEffect::TrimUnused => {
                if trim_unused_app(app) {
                    redraws += 1;
                }
            }
            RestEffect::GiveBackUnused => {
                if give_back_app(app, false, false) {
                    redraws += 1;
                }
            }
            RestEffect::GiveBackAll => {
                if give_back_app(app, true, false) {
                    redraws += 1;
                }
            }
        }
    }
    redraws
}

#[derive(Default)]
struct StreamState {
    large: bool,
    cache: Vec<u32>,
    trims: usize,
    rests: usize,
    events: Vec<&'static str>,
    dirty_on_trim: bool,
    local_only_on_trim: bool,
    wake_after_on_trim: Option<Duration>,
    panic_on_trim: bool,
    panic_phases: Vec<PanicPhase>,
    seen_keys: Vec<Option<String>>,
    seen_clocks: Vec<f64>,
    read_layout_size: bool,
}

fn stream_view(s: &StreamState, cx: &mut Cx<StreamState>) -> El {
    if s.read_layout_size {
        let _ = cx.layout_size("measured");
    }
    if s.large {
        col()
            .size(400.0, 300.0)
            .child(el().key("measured").size(80.0, 20.0))
            .children((0..64).map(|i| text(format!("stream line {i}"))))
    } else {
        col()
            .size(400.0, 300.0)
            .child(el().key("measured").size(80.0, 20.0))
            .child(text("Thinking..."))
            .child(
                el().key("spinner")
                    .size(16.0, 16.0)
                    .fill(Color::WHITE)
                    .looping(LoopSpec::rotation(1.0)),
            )
    }
}

fn stream_spec() -> AppSpec<StreamState> {
    AppSpec::new("Stream", (400.0, 300.0), StreamState::default, stream_view)
}

fn on_trim(s: &mut StreamState, tx: &mut Tx) -> bool {
    if s.panic_on_trim {
        panic!("active trim boom");
    }
    s.trims += 1;
    s.events.push("trim");
    s.seen_keys.push(tx.window_key().map(str::to_owned));
    s.seen_clocks.push(tx.clock());
    if s.cache.len() > 8 {
        s.cache.truncate(8);
    }
    if let Some(delay) = s.wake_after_on_trim {
        tx.wake_after(delay);
    }
    if s.local_only_on_trim {
        tx.local_only();
    }
    s.dirty_on_trim
}

fn on_trim_alt(s: &mut StreamState, _: &mut Tx) -> bool {
    s.trims += 1;
    s.events.push("trim_alt");
    false
}

fn on_rest(s: &mut StreamState, _: &mut Tx) -> bool {
    s.rests += 1;
    s.events.push("rest");
    s.cache.clear();
    false
}

fn render_frame<S: 'static>(app: &mut TypedWindowApp<S>, dt: f64) -> bool {
    let mut animating = false;
    app.with_driver(&mut |core, driver| {
        animating = core.frame(driver, dt);
    });
    animating
}

#[test]
fn fires_periodically_during_continuous_activity_without_on_rest_and_stops_cleanly_at_rest() {
    let layout_saves = Arc::new(AtomicUsize::new(0));
    let saves_ref = Arc::clone(&layout_saves);

    let app = App::new(stream_spec())
        .layout_seed(None, move |_| {
            saves_ref.fetch_add(1, Ordering::Relaxed);
        })
        .on_active_trim(on_trim)
        .on_rest(on_rest);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    win.rt_mut().set_window_key(Some("main"));
    win.rt.with_state_mut(|s| {
        s.large = true;
        s.read_layout_size = true;
        s.cache = (0..100).collect();
    });
    let _ = render_frame(&mut win, 0.0);
    assert!(win.rt().text.cached_layout_count() >= 64);

    // Switch to the compact spinner view so transient stream text layouts become stale while the
    // spinner keeps animating continuously.
    win.rt.update(|s, _| s.large = false);
    for _ in 0..120 {
        assert!(render_frame(&mut win, 1.0 / 60.0), "spinner loop animates");
    }
    assert!(!win.rt().needs_commit(), "committed frame starts clean");

    let t0 = crate::time::now();
    let mut rest = Rest::default();
    assert_eq!(
        dispatch_rest(
            &mut rest,
            RestEvent::Drew {
                now: t0,
                low: false
            },
            &mut win
        ),
        0
    );
    // Deadline is always the idle rest deadline, never the 30 s soft trim deadline.
    assert_eq!(rest.deadline(), Some(t0 + REST_AFTER));

    // Continuous frames every 5 s across 95 s keep pushing out REST_AFTER so on_rest never fires,
    // while on_active_trim runs at 30 s, 60 s, and 90 s.
    let mut trim_secs = Vec::new();
    for sec in (5..=95).step_by(5) {
        let now = t0 + Duration::from_secs(sec);
        let before = win.rt.with_state_ref(|s| s.trims);
        let redraws = dispatch_rest(&mut rest, RestEvent::Woke { now }, &mut win);
        assert_eq!(
            redraws, 0,
            "returning false from on_active_trim requests no redraw"
        );
        assert!(
            !win.rt().needs_commit(),
            "returning false leaves the view clean"
        );
        let after = win.rt.with_state_ref(|s| s.trims);
        if after > before {
            trim_secs.push(sec);
            // Sub-frame wake right after a trim must not re-fire (timer re-armed for 30 s).
            assert_eq!(
                dispatch_rest(
                    &mut rest,
                    RestEvent::Woke {
                        now: now + Duration::from_millis(1)
                    },
                    &mut win,
                ),
                0
            );
            assert_eq!(win.rt.with_state_ref(|s| s.trims), after);
            // Re-seed cache to prove subsequent 30 s sweeps trim it again.
            win.rt.with_state_mut(|s| {
                assert_eq!(s.cache.len(), 8);
                s.cache = (0..40).collect();
            });
        }
        assert_eq!(
            dispatch_rest(&mut rest, RestEvent::Drew { now, low: false }, &mut win),
            0
        );
        // Deadline remains strictly `now + REST_AFTER` even once `soft_due < due`.
        assert_eq!(rest.deadline(), Some(now + REST_AFTER));
    }

    assert_eq!(trim_secs, vec![30, 60, 90]);
    win.rt.with_state_ref(|s| {
        assert_eq!(s.trims, 3);
        assert_eq!(
            s.rests, 0,
            "on_rest must not fire during continuous drawing"
        );
        assert_eq!(s.events, vec!["trim", "trim", "trim"]);
        assert_eq!(
            s.seen_keys,
            vec![
                Some("main".to_owned()),
                Some("main".to_owned()),
                Some("main".to_owned()),
            ]
        );
        assert_eq!(s.seen_clocks.len(), 3);
    });
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(
        win.rt().text.cached_layout_count() >= 64,
        "desktop RuntimeCore::trim_unused keeps recent stale layouts warm within STALE_BYTES",
    );
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert!(
        win.rt().text.cached_layout_count() < 64,
        "RuntimeCore::trim_unused released stale text layouts before/with on_active_trim"
    );
    assert_eq!(
        layout_saves.load(Ordering::Relaxed),
        0,
        "on_active_trim must not trigger App::layout_seed persistence"
    );
    assert!(
        render_frame(&mut win, 1.0 / 120.0),
        "spinner animation keeps running across active trims"
    );

    // Stopping animation sleeps straight to idle rest; once rested, zero wakeups remain and
    // spurious loop wakes across hours invoke neither on_active_trim nor on_rest.
    let last_draw = t0 + Duration::from_secs(95);
    assert_eq!(rest.deadline(), Some(last_draw + REST_AFTER));
    let idle_at = last_draw + REST_AFTER;
    assert_eq!(
        dispatch_rest(&mut rest, RestEvent::Woke { now: idle_at }, &mut win),
        0
    );
    assert_eq!(rest, Rest::Idle);
    assert_eq!(
        rest.deadline(),
        None,
        "idle window schedules zero periodic wakeups"
    );
    assert_eq!(
        layout_saves.load(Ordering::Relaxed),
        1,
        "on_rest still persists layout seed"
    );

    for extra_secs in [30, 60, 120, 3600] {
        let later = idle_at + Duration::from_secs(extra_secs);
        assert_eq!(
            dispatch_rest(&mut rest, RestEvent::Woke { now: later }, &mut win),
            0
        );
        assert_eq!(rest.deadline(), None);
    }
    win.rt.with_state_ref(|s| {
        assert_eq!(s.trims, 3, "no active trims after entering rest");
        assert_eq!(s.rests, 1, "on_rest fired exactly once");
        assert!(s.cache.is_empty());
    });
}

#[test]
fn stopping_just_before_soft_due_never_wakes_for_trim_and_only_fires_on_rest() {
    let app = App::new(stream_spec())
        .on_active_trim(on_trim)
        .on_rest(on_rest);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    let _ = render_frame(&mut win, 0.0);

    let t0 = crate::time::now();
    let mut rest = Rest::default();
    for sec in [0, 5, 10, 15, 20, 25, 29] {
        let now = t0 + Duration::from_secs(sec);
        dispatch_rest(&mut rest, RestEvent::Woke { now }, &mut win);
        dispatch_rest(&mut rest, RestEvent::Drew { now, low: false }, &mut win);
    }

    // soft_due is t0 + 30 s, due is t0 + 39 s; Rest::deadline must NOT wake at t0 + 30 s.
    assert_eq!(
        rest.deadline(),
        Some(t0 + Duration::from_secs(29) + REST_AFTER)
    );

    // When the idle deadline arrives at t0 + 39 s, both due and soft_due have passed: only
    // GiveBackUnused (on_rest) fires, never on_active_trim.
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: t0 + Duration::from_secs(39),
        },
        &mut win,
    );
    assert_eq!(rest, Rest::Idle);
    assert_eq!(rest.deadline(), None);
    win.rt.with_state_ref(|s| {
        assert_eq!(s.trims, 0);
        assert_eq!(s.rests, 1);
        assert_eq!(s.events, vec!["rest"]);
    });
}

#[test]
fn timer_resets_after_idle_rest_and_after_unseen_and_handles_sleep_jump() {
    let app = App::new(stream_spec())
        .on_active_trim(on_trim)
        .on_rest(on_rest);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    let _ = render_frame(&mut win, 0.0);

    let t0 = crate::time::now();
    let mut rest = Rest::default();
    dispatch_rest(
        &mut rest,
        RestEvent::Drew {
            now: t0,
            low: false,
        },
        &mut win,
    );
    dispatch_rest(
        &mut rest,
        RestEvent::Drew {
            now: t0 + Duration::from_secs(20),
            low: false,
        },
        &mut win,
    );

    // Going unseen runs on_rest once and clears the sustained active-trim timer.
    dispatch_rest(&mut rest, RestEvent::Unseen, &mut win);
    assert_eq!(rest, Rest::Rested);
    assert_eq!(rest.deadline(), None);
    assert_eq!(win.rt.with_state_ref(|s| (s.trims, s.rests)), (0, 1));

    // Resuming at t0 + 25 s starts a fresh 30 s window (must not fire at t0 + 30 s).
    let resume = t0 + Duration::from_secs(25);
    dispatch_rest(
        &mut rest,
        RestEvent::Drew {
            now: resume,
            low: false,
        },
        &mut win,
    );
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: t0 + SUSTAINED_TRIM_AFTER,
        },
        &mut win,
    );
    assert_eq!(win.rt.with_state_ref(|s| s.trims), 0);

    // Keep drawing until 1 ms before resume + 30 s: still 0 trims.
    for sec in [8, 16, 24] {
        let t = resume + Duration::from_secs(sec);
        dispatch_rest(&mut rest, RestEvent::Woke { now: t }, &mut win);
        dispatch_rest(&mut rest, RestEvent::Drew { now: t, low: false }, &mut win);
    }
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: resume + SUSTAINED_TRIM_AFTER - Duration::from_millis(1),
        },
        &mut win,
    );
    assert_eq!(win.rt.with_state_ref(|s| s.trims), 0);

    // Exactly at resume + 30 s: active trim fires once.
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: resume + SUSTAINED_TRIM_AFTER,
        },
        &mut win,
    );
    assert_eq!(win.rt.with_state_ref(|s| s.trims), 1);

    // A sleep jump past both due and soft_due enters Idle with on_rest once, no extra trim.
    let wake_after_sleep = resume + SUSTAINED_TRIM_AFTER * 2 + REST_AFTER;
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: wake_after_sleep,
        },
        &mut win,
    );
    assert_eq!(rest, Rest::Idle);
    assert_eq!(rest.deadline(), None);
    assert_eq!(win.rt.with_state_ref(|s| (s.trims, s.rests)), (1, 2));

    // Resuming after Idle starts another full 30 s window.
    let resume2 = wake_after_sleep + Duration::from_secs(5);
    dispatch_rest(
        &mut rest,
        RestEvent::Drew {
            now: resume2,
            low: false,
        },
        &mut win,
    );
    for sec in [9, 18, 27] {
        let t = resume2 + Duration::from_secs(sec);
        dispatch_rest(&mut rest, RestEvent::Woke { now: t }, &mut win);
        dispatch_rest(&mut rest, RestEvent::Drew { now: t, low: false }, &mut win);
    }
    assert_eq!(win.rt.with_state_ref(|s| s.trims), 1);
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: resume2 + SUSTAINED_TRIM_AFTER,
        },
        &mut win,
    );
    assert_eq!(win.rt.with_state_ref(|s| s.trims), 2);
}

#[test]
fn low_memory_preserves_30s_active_trim_cadence_and_rests_at_pressed_after() {
    let app = App::new(stream_spec())
        .on_active_trim(on_trim)
        .on_rest(on_rest);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    let _ = render_frame(&mut win, 0.0);

    let t0 = crate::time::now();
    let mut rest = Rest::default();
    dispatch_rest(&mut rest, RestEvent::Drew { now: t0, low: true }, &mut win);

    let mut elapsed = Duration::ZERO;
    while elapsed < Duration::from_secs(65) {
        elapsed += Duration::from_millis(250);
        let now = t0 + elapsed;
        dispatch_rest(&mut rest, RestEvent::Woke { now }, &mut win);
        dispatch_rest(&mut rest, RestEvent::Drew { now, low: true }, &mut win);
    }
    assert_eq!(win.rt.with_state_ref(|s| (s.trims, s.rests)), (2, 0));

    let last = t0 + elapsed;
    assert_eq!(rest.deadline(), Some(last + PRESSED_AFTER));
    dispatch_rest(
        &mut rest,
        RestEvent::Woke {
            now: last + PRESSED_AFTER,
        },
        &mut win,
    );
    assert_eq!(rest, Rest::Idle);
    assert_eq!(rest.deadline(), None);
    assert_eq!(win.rt.with_state_ref(|s| (s.trims, s.rests)), (2, 1));
}

#[test]
fn supports_replace_explicit_clear_dirty_return_and_panic_recovery() {
    // 1. Replace on WindowSpec: only the replacement hook executes.
    let spec_replaced = WindowSpec::new("rep", stream_spec())
        .on_active_trim(on_trim)
        .on_active_trim(on_trim_alt);
    let mut win_replaced = TypedWindowApp::from_app(spec_replaced.app, noop_waker());
    let _ = render_frame(&mut win_replaced, 0.0);
    assert!(!trim_unused_app(&mut win_replaced));
    win_replaced.rt.with_state_ref(|s| {
        assert_eq!(s.events, vec!["trim_alt"]);
    });

    // 2. Explicit clear drops the hook: trim_unused_app still trims runtime caches and runs no app hook.
    let spec_cleared = WindowSpec::new("clr", stream_spec())
        .on_active_trim(on_trim)
        .clear_on_active_trim();
    let mut win_cleared = TypedWindowApp::from_app(spec_cleared.app, noop_waker());
    win_cleared.rt.with_state_mut(|s| s.large = true);
    let _ = render_frame(&mut win_cleared, 0.0);
    win_cleared.rt.update(|s, _| s.large = false);
    for _ in 0..120 {
        let _ = render_frame(&mut win_cleared, 1.0 / 60.0);
    }
    assert!(!trim_unused_app(&mut win_cleared));
    assert!(!win_cleared.rt().needs_commit());
    #[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
    assert!(win_cleared.rt().text.cached_layout_count() >= 64);
    #[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
    assert!(win_cleared.rt().text.cached_layout_count() < 64);
    win_cleared
        .rt
        .with_state_ref(|s| assert!(s.events.is_empty()));

    // 3. Returning true marks the view dirty and reports redraw needed.
    let mut win_dirty = TypedWindowApp::from_app(
        App::new(stream_spec()).on_active_trim(on_trim),
        noop_waker(),
    );
    let _ = render_frame(&mut win_dirty, 0.0);
    win_dirty.rt.with_state_mut(|s| s.dirty_on_trim = true);
    assert!(!win_dirty.rt().needs_commit());
    assert!(trim_unused_app(&mut win_dirty));
    assert!(win_dirty.rt().needs_commit());

    // 4. Panic recovery catches panics inside on_active_trim as PanicPhase::Update.
    let mut win_panic = TypedWindowApp::from_app(
        App::new(stream_spec())
            .on_active_trim(on_trim)
            .on_panic(|s, report, _| s.panic_phases.push(report.phase())),
        noop_waker(),
    );
    let _ = render_frame(&mut win_panic, 0.0);
    win_panic.rt.with_state_mut(|s| s.panic_on_trim = true);
    assert!(
        trim_unused_app(&mut win_panic),
        "caught panic requests fallback redraw"
    );
    win_panic.rt.with_state_ref(|s| {
        assert_eq!(s.panic_phases, vec![PanicPhase::Update]);
    });
}

#[test]
fn per_window_isolation_and_shared_window_opt_in_and_drop() {
    // Two independent windows: only the actively drawing window fires on_active_trim when both
    // observe the same shared event-loop wakes; dropping the active window does not disturb the peer.
    let mut active = TypedWindowApp::from_app(
        App::new(stream_spec()).on_active_trim(on_trim),
        noop_waker(),
    );
    let mut resting = TypedWindowApp::from_app(
        App::new(stream_spec()).on_active_trim(on_trim),
        noop_waker(),
    );
    let _ = render_frame(&mut active, 0.0);
    let _ = render_frame(&mut resting, 0.0);

    let t0 = crate::time::now();
    let mut rest_a = Rest::default();
    let mut rest_b = Rest::default();
    dispatch_rest(
        &mut rest_a,
        RestEvent::Drew {
            now: t0,
            low: false,
        },
        &mut active,
    );
    dispatch_rest(
        &mut rest_b,
        RestEvent::Drew {
            now: t0,
            low: false,
        },
        &mut resting,
    );

    for sec in (5..=35).step_by(5) {
        let now = t0 + Duration::from_secs(sec);
        dispatch_rest(&mut rest_a, RestEvent::Woke { now }, &mut active);
        dispatch_rest(&mut rest_b, RestEvent::Woke { now }, &mut resting);
        dispatch_rest(
            &mut rest_a,
            RestEvent::Drew { now, low: false },
            &mut active,
        );
    }
    assert_eq!(active.rt.with_state_ref(|s| s.trims), 1);
    assert_eq!(resting.rt.with_state_ref(|s| s.trims), 0);
    assert_eq!(rest_b, Rest::Idle);
    assert_eq!(rest_b.deadline(), None);

    drop(active);
    dispatch_rest(
        &mut rest_b,
        RestEvent::Woke {
            now: t0 + Duration::from_secs(90),
        },
        &mut resting,
    );
    assert_eq!(resting.rt.with_state_ref(|s| s.trims), 0);

    // SharedWindowSpec defaults to None; opting in mutates shared state without dirtying peers when
    // returning false, respects tx.local_only(), and notifies peers when returning true.
    let shared_state = SharedState::new(StreamState::default());
    let plain_spec = SharedWindowSpec::new("peer-plain", "Plain", (200.0, 120.0), stream_view);
    let opt_in_spec = SharedWindowSpec::new("peer-trim", "Trim", (200.0, 120.0), stream_view)
        .on_active_trim(on_trim);
    let cleared_spec = SharedWindowSpec::new("peer-clear", "Clear", (200.0, 120.0), stream_view)
        .on_active_trim(on_trim)
        .clear_on_active_trim();

    let mut plain =
        TypedWindowApp::from_shared_spec(plain_spec, Rc::clone(&shared_state), noop_waker());
    let mut opt_in =
        TypedWindowApp::from_shared_spec(opt_in_spec, Rc::clone(&shared_state), noop_waker());
    let mut cleared =
        TypedWindowApp::from_shared_spec(cleared_spec, Rc::clone(&shared_state), noop_waker());
    let _ = render_frame(&mut plain, 0.0);
    let _ = render_frame(&mut opt_in, 0.0);
    let _ = render_frame(&mut cleared, 0.0);

    assert!(!trim_unused_app(&mut plain));
    assert!(!trim_unused_app(&mut cleared));
    assert_eq!(opt_in.rt.with_state_ref(|s| s.trims), 0);

    // Returning false trims shared state without dirtying peer windows.
    opt_in.rt.with_state_mut(|s| s.cache = (0..24).collect());
    let _ = plain.sync_shared_state();
    assert!(!trim_unused_app(&mut opt_in));
    assert!(
        !plain.sync_shared_state(),
        "returning false must not dirty shared peers"
    );
    opt_in.rt.with_state_ref(|s| {
        assert_eq!(s.trims, 1);
        assert_eq!(s.cache.len(), 8);
        assert_eq!(s.seen_keys.last(), Some(&Some("peer-trim".to_owned())));
    });

    // Returning true notifies shared peers unless tx.local_only() is set.
    opt_in.rt.with_state_mut(|s| {
        s.dirty_on_trim = true;
        s.local_only_on_trim = true;
    });
    assert!(trim_unused_app(&mut opt_in));
    assert!(
        !plain.sync_shared_state(),
        "tx.local_only() keeps active trim dirty local"
    );

    opt_in.rt.with_state_mut(|s| s.local_only_on_trim = false);
    assert!(trim_unused_app(&mut opt_in));
    assert!(
        plain.sync_shared_state(),
        "returning true notifies peer shared windows"
    );
}

#[test]
fn wake_after_with_false_return_is_scheduled_immediately() {
    let app = App::new(stream_spec()).on_active_trim(on_trim);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    assert!(render_frame(&mut win, 0.0), "spinner loop animates");
    assert_eq!(win.rt().wake_deadline(), None);

    // Returning false without tx.wake_after schedules no spurious wake.
    assert!(!trim_unused_app(&mut win));
    assert!(!win.rt().needs_commit());
    assert_eq!(win.rt().wake_deadline(), None);

    // Returning false after tx.wake_after flushes the wake deadline immediately so a loop-only
    // window does not stall waiting for a commit or poll.
    let delay = Duration::from_secs(5);
    win.rt
        .with_state_mut(|s| s.wake_after_on_trim = Some(delay));
    assert!(!trim_unused_app(&mut win));
    assert!(!win.rt().needs_commit());
    let seen_clock = win.rt.with_state_ref(|s| *s.seen_clocks.last().unwrap());
    let due = win
        .rt()
        .wake_deadline()
        .expect("tx.wake_after must be scheduled when on_active_trim returns false");
    assert!(
        due >= seen_clock + delay.as_secs_f64() - 1e-6,
        "scheduled wake {due} must be at least seen_clock ({seen_clock}) + 5 s",
    );
}

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[test]
fn cpu_frame_rest_arms_on_visible_present_and_ignores_hidden_or_noop() {
    use crate::render::cpu_boot::{CpuPainter, Scene, Target};
    use crate::window::cpu_first::frame_host::note_cpu_frame_rest;

    let app = App::new(stream_spec())
        .on_active_trim(on_trim)
        .on_rest(on_rest);
    let mut win = TypedWindowApp::from_app(app, noop_waker());
    assert!(render_frame(&mut win, 0.0), "spinner loop animates");

    let mut painter = CpuPainter::new(1);
    let mut buf = vec![0u8; 64 * 64 * 4];
    {
        let rt = win.rt();
        let scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (64, 64), rt.clear_color())
            .degraded(true);
        assert!(painter.paint(&scene, &mut Target::new(&mut buf, 64, 64)).is_ok());
    }

    let mut rest = Rest::default();
    let t0 = crate::time::now();

    // Hidden ticks, idle no-ops (`Put::Rects([])` / empty blit), failed paints, and blocked slots
    // never transition `Rest` out of `Rested`.
    assert!(!note_cpu_frame_rest(&mut rest, true, true, t0, false));
    assert!(!note_cpu_frame_rest(&mut rest, false, false, t0, false));
    assert!(!note_cpu_frame_rest(&mut rest, true, false, t0, false));
    assert_eq!(rest, Rest::Rested);
    assert_eq!(rest.deadline(), None);

    // First visible CPU presentation arms both the 10 s idle give-back and 30 s sustained trim.
    assert!(note_cpu_frame_rest(&mut rest, false, true, t0, false));
    assert_eq!(
        rest,
        Rest::Drawing {
            due: t0 + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        }
    );

    // A later idle no-op or hidden tick must NOT push out the armed idle or sustained deadlines.
    let t5 = t0 + Duration::from_secs(5);
    assert!(!note_cpu_frame_rest(&mut rest, false, false, t5, false));
    assert!(!note_cpu_frame_rest(&mut rest, true, true, t5, false));
    assert_eq!(
        rest,
        Rest::Drawing {
            due: t0 + REST_AFTER,
            soft_due: t0 + SUSTAINED_TRIM_AFTER,
        }
    );

    // Continued visible draws push `due` out while preserving the earliest `soft_due`.
    for sec in [8u64, 16, 24] {
        let now = t0 + Duration::from_secs(sec);
        assert!(note_cpu_frame_rest(&mut rest, false, true, now, false));
        assert_eq!(
            rest,
            Rest::Drawing {
                due: now + REST_AFTER,
                soft_due: t0 + SUSTAINED_TRIM_AFTER,
            }
        );
    }

    // At 30 s sustained drawing, `Woke` fires `TrimUnused` (active trim, not idle rest).
    let t30 = t0 + SUSTAINED_TRIM_AFTER;
    dispatch_rest(&mut rest, RestEvent::Woke { now: t30 }, &mut win);
    painter.trim_unused(&mut win.rt_mut().text.atlas.resident_caches);
    assert_eq!(win.rt.with_state_ref(|s| (s.trims, s.rests)), (1, 0));

    // After 10 s idle past the last draw at t=24s (t=34s), `GiveBackUnused` fires once.
    let t34 = t0 + Duration::from_secs(24) + REST_AFTER;
    let effects: Vec<_> = step(&mut rest, RestEvent::Woke { now: t34 }).into_iter().collect();
    assert_eq!(effects, vec![RestEffect::GiveBackUnused]);
    assert_eq!(rest, Rest::Idle);
    assert!(!give_back_app(&mut win, false, false));
    assert!(!painter.give_back(false, &mut win.rt_mut().text.atlas.resident_caches));
    assert_eq!(win.rt.with_state_ref(|s| (s.trims, s.rests)), (1, 1));
    assert!(step(&mut rest, RestEvent::Woke { now: t34 + REST_AFTER }).is_empty());

    // Low-memory mode arms the 1 s (`PRESSED_AFTER`) deadline and fires give-back once.
    let t40 = t34 + Duration::from_secs(6);
    assert!(note_cpu_frame_rest(&mut rest, false, true, t40, true));
    assert_eq!(rest.deadline(), Some(t40 + PRESSED_AFTER));
    assert_eq!(
        step(&mut rest, RestEvent::Woke { now: t40 + PRESSED_AFTER }).into_iter().collect::<Vec<_>>(),
        vec![RestEffect::GiveBackUnused]
    );

    // Hide (`Unseen`) fires `GiveBackAll` once (`Idle`/`Drawing` -> `Rested`), then ignores repeat.
    assert_eq!(
        step(&mut rest, RestEvent::Unseen).into_iter().collect::<Vec<_>>(),
        vec![RestEffect::GiveBackAll]
    );
    assert_eq!(rest, Rest::Rested);
    assert!(step(&mut rest, RestEvent::Unseen).is_empty());
    assert!(note_cpu_frame_rest(&mut rest, false, true, t40 + Duration::from_secs(2), false));
    assert_eq!(rest.deadline(), Some(t40 + Duration::from_secs(2) + REST_AFTER));
}
