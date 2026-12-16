//! Off-device tests for Android predictive back gesture state-machine translation, clamping,
//! lifecycle cancellation, and `PageStack` commit/cancel/fallback routing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::tok::type_;
use crate::{
    App, AppSpec, BackGestureEvent, BackSwipeEdge, Key, TextEdit, WindowSpec, col, el, text_input,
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
            drew: true,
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

#[test]
fn page_stack_back_gesture_intercept_tracks_handlers_overlays_inputs_and_pages() {
    struct Root {
        sheet_open: bool,
        modal_open: bool,
        popover_open: bool,
        note: TextEdit,
    }

    let root_app = App::new(AppSpec::new(
        "Root",
        (360.0, 800.0),
        || Root {
            sheet_open: false,
            modal_open: false,
            popover_open: false,
            note: TextEdit::new(""),
        },
        |s, _| {
            let mut root = col()
                .w_full()
                .h_full()
                .child(
                    el().key("plain_btn")
                        .size(120.0, 40.0)
                        .focusable(true)
                        .on_press(|_: &mut Root| {}),
                )
                .child(
                    el().key("disabled_back")
                        .size(120.0, 40.0)
                        .disabled(true)
                        .on_back_gesture(|_: &mut Root, _, _| true),
                )
                .child(
                    el().key("toggle_sheet")
                        .size(120.0, 40.0)
                        .focusable(true)
                        .on_press(|s: &mut Root| s.sheet_open = !s.sheet_open),
                )
                .child(
                    el().key("open_modal")
                        .size(120.0, 40.0)
                        .focusable(true)
                        .on_press(|s: &mut Root| s.modal_open = true),
                )
                .child(
                    el().key("open_popover")
                        .size(120.0, 40.0)
                        .focusable(true)
                        .on_press(|s: &mut Root| s.popover_open = true),
                )
                .child(
                    text_input(&s.note, type_::BODY)
                        .key("field")
                        .size(200.0, 40.0)
                        .on_edit(|s: &mut Root| &mut s.note),
                );
            if s.sheet_open {
                root = root.child(
                    el().key("sheet")
                        .size(200.0, 80.0)
                        .on_back_gesture(|s: &mut Root, ev, _| {
                            if ev.is_commit() {
                                s.sheet_open = false;
                            }
                            true
                        }),
                );
            }
            if s.modal_open {
                root = root.child(
                    el().key("dialog")
                        .size(200.0, 80.0)
                        .modal(false, |s: &mut Root| s.modal_open = false),
                );
            }
            if s.popover_open {
                root = root.child(
                    el().key("popover")
                        .size(200.0, 80.0)
                        .on_escape(|s: &mut Root, _| s.popover_open = false),
                );
            }
            root
        },
    ));

    let mut stack = make_stack();
    assert!(!stack.has_back_gesture_handler());
    stack.set_initial(vec![WindowSpec::from_app("main", root_app).into()]);
    assert!(!stack.has_back_gesture_handler());
    stack.step_top_frame(0.0);

    // Plain root (even with a disabled on_back_gesture or focused button) lets Android play
    // its native predictive back-to-home animation.
    assert!(!stack.has_back_gesture_handler());
    assert!(stack.tap_top("plain_btn"));
    stack.step_top_frame(0.0);
    assert!(!stack.has_back_gesture_handler());

    // Mounting/unmounting an enabled El::on_back_gesture toggles false -> true -> false.
    assert!(stack.tap_top("toggle_sheet"));
    stack.step_top_frame(0.0);
    assert!(stack.has_back_gesture_handler());
    assert_eq!(stack.handle_back_gesture(BackGestureEvent::Committed), BackOutcome::Consumed);
    stack.step_top_frame(0.0);
    assert!(!stack.has_back_gesture_handler());

    // Active modal dialog toggles false -> true -> false.
    assert!(stack.tap_top("open_modal"));
    stack.step_top_frame(0.0);
    assert!(stack.has_back_gesture_handler());
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(0.0);
    assert!(!stack.has_back_gesture_handler());

    // Live El::on_escape overlay toggles false -> true -> false.
    assert!(stack.tap_top("open_popover"));
    stack.step_top_frame(0.0);
    assert!(stack.has_back_gesture_handler());
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(0.0);
    assert!(!stack.has_back_gesture_handler());

    // Focused text input toggles false -> true -> false.
    assert!(stack.tap_top("field"));
    stack.step_top_frame(0.0);
    assert!(stack.has_back_gesture_handler());
    assert_eq!(stack.handle_back(), BackOutcome::Consumed);
    stack.step_top_frame(0.0);
    assert!(!stack.has_back_gesture_handler());

    // App::on_back_gesture enables interception even before the first frame (pending page).
    let app_hook = App::new(AppSpec::new("Hook", (360.0, 800.0), || (), |_, _| el()))
        .on_back_gesture(|_, _, _| true);
    let mut hook_stack = make_stack();
    hook_stack.set_initial(vec![WindowSpec::from_app("main", app_hook).into()]);
    assert!(hook_stack.has_back_gesture_handler());
    hook_stack.step_top_frame(0.0);
    assert!(hook_stack.has_back_gesture_handler());

    // A poppable stacked page enables interception until popped back to root.
    let plain_root = WindowSpec::new("main", AppSpec::new("Main", (360.0, 800.0), || (), |_, _| el()));
    let plain_detail = WindowSpec::new("detail", AppSpec::new("Detail", (360.0, 800.0), || (), |_, _| el()));
    let mut paged_stack = make_stack();
    paged_stack.set_initial(vec![plain_root.into(), plain_detail.into()]);
    assert!(paged_stack.has_back_gesture_handler());
    paged_stack.step_top_frame(0.0);
    assert!(paged_stack.has_back_gesture_handler());
    assert_eq!(paged_stack.handle_back(), BackOutcome::Consumed);
    assert_eq!(paged_stack.visible_keys(), ["main"]);
    assert!(!paged_stack.has_back_gesture_handler());
}

#[test]
fn kotlin_and_jni_register_predictive_back_callback_dynamically() {
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let host_mod_src = include_str!("host/mod.rs");
    let emit_src = include_str!("host/emit.rs");
    let jni_src = include_str!("host/jni.rs");

    // RuneActivity exposes setBackGestureInterceptEnabled(Boolean) and only registers its
    // OnBackAnimationCallback / OnBackInvokedCallback when enabled == true.
    assert!(activity_src.contains("fun setBackGestureInterceptEnabled(enabled: Boolean)"));
    assert!(activity_src.contains("runeView.onBackGestureInterceptChanged = { enabled ->"));
    assert!(activity_src.contains("!backGestureInterceptEnabled ||"));

    let on_create_start = activity_src
        .find("override fun onCreate(")
        .expect("RuneActivity.onCreate");
    let on_create_end = activity_src[on_create_start..]
        .find("fun setBackGestureInterceptEnabled(")
        .expect("setBackGestureInterceptEnabled after onCreate");
    assert!(
        !activity_src[on_create_start..on_create_start + on_create_end]
            .contains("registerBackCallback()"),
        "RuneActivity.onCreate must not unconditionally register OnBackAnimationCallback",
    );

    let attach_start = activity_src
        .find("override fun onAttachedToWindow()")
        .expect("RuneActivity.onAttachedToWindow");
    let attach_end = activity_src[attach_start..]
        .find("override fun onDetachedFromWindow()")
        .expect("RuneActivity.onDetachedFromWindow");
    assert!(
        activity_src[attach_start..attach_start + attach_end]
            .contains("if (backGestureInterceptEnabled)"),
        "RuneActivity.onAttachedToWindow must guard registerBackCallback() on backGestureInterceptEnabled",
    );

    // RuneView exposes setBackGestureInterceptEnabled(Boolean) for JNI, marshals off-UI-thread
    // calls to mainHandler, and resets on teardown.
    assert!(view_src.contains("fun setBackGestureInterceptEnabled(enabled: Boolean)"));
    assert!(view_src.contains("mainHandler.post { setBackGestureInterceptEnabled(enabled) }"));
    assert!(view_src.contains("var onBackGestureInterceptChanged: ((enabled: Boolean) -> Unit)? = null"));
    assert!(view_src.contains("onBackGestureInterceptChanged = null"));

    // Rust JNI bridge binds setBackGestureInterceptEnabled(Z)V and syncs on init, reattach, and dispatch.
    assert!(host_mod_src.contains(r#"get_method(c"setBackGestureInterceptEnabled", c"(Z)V")"#));
    assert!(host_mod_src.contains("pub(super) fn take_back_gesture_intercept_sync"));
    let reset_start = host_mod_src
        .find("pub(super) fn reset_view_state_for_reattach")
        .expect("Host::reset_view_state_for_reattach");
    let reset_end = host_mod_src[reset_start..]
        .find("pub(super) fn take_exclude_from_capture_sync")
        .expect("Host::reset_view_state_for_reattach end");
    assert!(
        host_mod_src[reset_start..reset_start + reset_end]
            .contains("self.back_gesture_intercept = false;"),
        "reset_view_state_for_reattach must reset self.back_gesture_intercept",
    );
    assert!(emit_src.contains("host.take_back_gesture_intercept_sync(env)"));
    assert!(jni_src.contains("host.take_back_gesture_intercept_sync(env)"));
    let reattach_start = jni_src
        .find(r#"unsafe extern "system" fn native_reattach"#)
        .expect("native_reattach");
    let reattach_end = jni_src[reattach_start..]
        .find(r#"unsafe extern "system" fn native_open_url"#)
        .expect("native_reattach end");
    let reattach_slice = &jni_src[reattach_start..reattach_start + reattach_end];
    let reset_pos = reattach_slice
        .find("host.reset_view_state_for_reattach()")
        .expect("native_reattach must call host.reset_view_state_for_reattach()");
    let sync_pos = reattach_slice
        .find("host.take_back_gesture_intercept_sync(env)")
        .expect("native_reattach must call host.take_back_gesture_intercept_sync(env)");
    assert!(
        reset_pos < sync_pos,
        "native_reattach must reset view state before re-syncing back_gesture_intercept",
    );
}
