//! Off-device tests for Android predictive back gesture state-machine translation, clamping,
//! lifecycle cancellation, and `PageStack` commit/cancel/fallback routing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::{
    App, AppSpec, BackGestureEvent, BackSwipeEdge, Key, WindowSpec, col, el,
};

use super::machine::{Effect, Event, RawBackGesture, State, step};
use super::stack::{BackOutcome, PageStack};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn make_stack() -> PageStack {
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_host_visible(true);
    stack.set_host_focused(true);
    stack.set_viewport((360.0, 800.0), 3.0);
    stack
}

#[test]
fn machine_translates_clamps_ignores_nan_and_cancels_on_pause_or_destroy() {
    let mut s = State::default();
    run(&mut s, Event::Resumed);
    run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    run(&mut s, Event::Frame);
    run(
        &mut s,
        Event::FrameDone {
            animating: false,
            wake_after_secs: None,
            editor: None,
            ime_restart: false,
            field_tap: false,
        },
    );

    // Started -> Progressed (0.2 -> 0.8) -> Cancelled with density scaling (3.0) and edge decode.
    assert_eq!(
        run(
            &mut s,
            Event::BackGesture(RawBackGesture::Started {
                touch_y_px: 600.0,
                swipe_edge: 0,
            }),
        ),
        [Effect::DispatchBackGesture(BackGestureEvent::Started {
            touch_y: 200.0,
            edge: BackSwipeEdge::Left,
        })],
    );
    assert!(s.back_gesture_active);
    assert_eq!(run(&mut s, Event::BackDone { consumed: true }), [Effect::ScheduleFrame]);

    // NaN progress is ignored without emitting effects.
    assert!(
        run(
            &mut s,
            Event::BackGesture(RawBackGesture::Progressed {
                progress: f32::NAN,
                touch_y_px: 630.0,
                swipe_edge: 0,
            }),
        )
        .is_empty(),
    );

    // Out-of-range progress clamps into 0.0..=1.0.
    assert_eq!(
        run(
            &mut s,
            Event::BackGesture(RawBackGesture::Progressed {
                progress: -0.25,
                touch_y_px: 630.0,
                swipe_edge: 0,
            }),
        ),
        [Effect::DispatchBackGesture(BackGestureEvent::Progressed {
            progress: 0.0,
            touch_y: 210.0,
            edge: BackSwipeEdge::Left,
        })],
    );
    assert_eq!(
        run(
            &mut s,
            Event::BackGesture(RawBackGesture::Progressed {
                progress: 1.5,
                touch_y_px: 750.0,
                swipe_edge: 1,
            }),
        ),
        [Effect::DispatchBackGesture(BackGestureEvent::Progressed {
            progress: 1.0,
            touch_y: 250.0,
            edge: BackSwipeEdge::Right,
        })],
    );
    assert_eq!(
        run(&mut s, Event::BackGesture(RawBackGesture::Cancelled)),
        [Effect::DispatchBackGesture(BackGestureEvent::Cancelled)],
    );
    assert!(!s.back_gesture_active);

    // Started -> Progressed -> Committed clears back_gesture_active.
    assert_eq!(
        run(
            &mut s,
            Event::BackGesture(RawBackGesture::Started {
                touch_y_px: 450.0,
                swipe_edge: 1,
            }),
        ),
        [Effect::DispatchBackGesture(BackGestureEvent::Started {
            touch_y: 150.0,
            edge: BackSwipeEdge::Right,
        })],
    );
    assert!(s.back_gesture_active);
    assert_eq!(
        run(&mut s, Event::BackGesture(RawBackGesture::Committed)),
        [Effect::DispatchBackGesture(BackGestureEvent::Committed)],
    );
    assert!(!s.back_gesture_active);

    // Active gesture auto-cancels on Paused so app preview state never sticks.
    assert_eq!(
        run(
            &mut s,
            Event::BackGesture(RawBackGesture::Started {
                touch_y_px: 300.0,
                swipe_edge: 1,
            }),
        ),
        [Effect::DispatchBackGesture(BackGestureEvent::Started {
            touch_y: 100.0,
            edge: BackSwipeEdge::Right,
        })],
    );
    assert!(s.back_gesture_active);
    let pause_effects = run(&mut s, Event::Paused);
    assert!(
        pause_effects.contains(&Effect::DispatchBackGesture(BackGestureEvent::Cancelled)),
        "pausing during an active back gesture must emit Cancelled: {pause_effects:?}",
    );
    assert!(!s.back_gesture_active);

    // Active gesture also cancels on Destroy.
    run(&mut s, Event::Resumed);
    run(
        &mut s,
        Event::BackGesture(RawBackGesture::Started {
            touch_y_px: 300.0,
            swipe_edge: 0,
        }),
    );
    assert!(s.back_gesture_active);
    let destroy_effects = run(&mut s, Event::Destroy);
    assert!(
        destroy_effects.contains(&Effect::DispatchBackGesture(BackGestureEvent::Cancelled)),
        "destroying during an active back gesture must emit Cancelled: {destroy_effects:?}",
    );
    assert!(!s.back_gesture_active);
    assert!(s.destroyed);
}

#[test]
fn page_stack_predictive_back_cancel_and_consumed_vs_unconsumed_commit_fallback() {
    let log: Arc<Mutex<Vec<BackGestureEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let escapes = Arc::new(AtomicUsize::new(0));

    #[derive(Default)]
    struct Root {
        log: Arc<Mutex<Vec<BackGestureEvent>>>,
        escapes: Arc<AtomicUsize>,
        consume_commit: bool,
        consume_escape: bool,
    }

    let mut spec = AppSpec::new("Root", (360.0, 800.0), Root::default, |_, _| {
        col().w_full().h_full().child(
            el().key("page")
                .w_full()
                .h_full()
                .on_back_gesture(|s: &mut Root, ev, _| {
                    s.log.lock().unwrap().push(ev);
                    match ev {
                        BackGestureEvent::Started { .. }
                        | BackGestureEvent::Progressed { .. }
                        | BackGestureEvent::Cancelled => true,
                        BackGestureEvent::Committed => {
                            if s.consume_commit {
                                s.consume_commit = false;
                                true
                            } else {
                                false
                            }
                        }
                    }
                }),
        )
    });
    spec.on_key = Some(|s: &mut Root, ev, _| {
        if ev.key == Key::Escape {
            s.escapes.fetch_add(1, Ordering::Relaxed);
            return s.consume_escape;
        }
        false
    });

    let log_init = Arc::clone(&log);
    let esc_init = Arc::clone(&escapes);
    let root_app = App::new(spec).init(move || Root {
        log: Arc::clone(&log_init),
        escapes: Arc::clone(&esc_init),
        consume_commit: true,
        consume_escape: false,
    });

    let mut stack = make_stack();
    stack.set_initial(vec![WindowSpec::from_app("main", root_app).into()]);
    stack.step_top_frame(0.0);

    // 1. Started -> Progressed (0.2 -> 0.8) -> Cancelled keeps root intact and never triggers Escape.
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Started {
            touch_y: 200.0,
            edge: BackSwipeEdge::Left,
        }),
        BackOutcome::Consumed,
    );
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Progressed {
            progress: 0.2,
            touch_y: 205.0,
            edge: BackSwipeEdge::Left,
        }),
        BackOutcome::Consumed,
    );
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Progressed {
            progress: 0.8,
            touch_y: 210.0,
            edge: BackSwipeEdge::Left,
        }),
        BackOutcome::Consumed,
    );
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Cancelled),
        BackOutcome::Consumed,
    );
    assert_eq!(escapes.load(Ordering::Relaxed), 0);

    // 2. NaN progress is ignored without invoking handlers.
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Progressed {
            progress: f32::NAN,
            touch_y: 210.0,
            edge: BackSwipeEdge::Left,
        }),
        BackOutcome::Unhandled,
    );

    // 3. First Committed is consumed by on_back_gesture (no Escape fallback).
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Committed),
        BackOutcome::Consumed,
    );
    assert_eq!(escapes.load(Ordering::Relaxed), 0);

    // 4. Second Committed declines -> falls back to Key::Escape -> unconsumed -> Unhandled (Activity finish).
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Committed),
        BackOutcome::Unhandled,
    );
    assert_eq!(escapes.load(Ordering::Relaxed), 1);

    // 5. Legacy handle_back() (API < 34) also routes through Committed -> Escape -> Unhandled.
    assert_eq!(stack.handle_back(), BackOutcome::Unhandled);
    assert_eq!(escapes.load(Ordering::Relaxed), 2);

    assert_eq!(
        *log.lock().unwrap(),
        vec![
            BackGestureEvent::Started { touch_y: 200.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Progressed { progress: 0.2, touch_y: 205.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Progressed { progress: 0.8, touch_y: 210.0, edge: BackSwipeEdge::Left },
            BackGestureEvent::Cancelled,
            BackGestureEvent::Committed,
            BackGestureEvent::Committed,
            BackGestureEvent::Committed,
        ],
    );
}

#[test]
fn page_stack_unconsumed_commit_pops_stacked_page_and_consumed_keeps_it() {
    #[derive(Default)]
    struct Detail {
        consume_once: bool,
    }

    let root_spec = WindowSpec::new(
        "main",
        AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el().key("root")),
    );
    let detail_spec = WindowSpec::new(
        "detail",
        AppSpec::new("Detail", (360.0, 800.0), || Detail { consume_once: true }, |_, _| {
            el().key("detail_body")
        }),
    )
    .on_back_gesture(|s: &mut Detail, ev, _| match ev {
        BackGestureEvent::Committed if s.consume_once => {
            s.consume_once = false;
            true
        }
        BackGestureEvent::Committed => false,
        BackGestureEvent::Started { .. }
        | BackGestureEvent::Progressed { .. }
        | BackGestureEvent::Cancelled => true,
    });

    let mut stack = make_stack();
    stack.set_initial(vec![root_spec.into(), detail_spec.into()]);
    stack.step_top_frame(0.0);
    assert_eq!(stack.visible_keys(), ["main", "detail"]);

    // First Committed consumed by detail's on_back_gesture -> page stays on stack.
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Committed),
        BackOutcome::Consumed,
    );
    assert_eq!(stack.visible_keys(), ["main", "detail"]);

    // Second Committed declined -> falls back to popping stacked page back to main.
    assert_eq!(
        stack.handle_back_gesture(BackGestureEvent::Committed),
        BackOutcome::Consumed,
    );
    assert_eq!(stack.visible_keys(), ["main"]);
}