//! Host-side tests for the Android lifecycle state machine: surface loss and recreation,
//! repeated Home/return background trips, rotation, insets and keyboard overlap without viewport
//! resize, dark mode, Back navigation, IME keyboard sync, and Choreographer deduplication.

use super::machine::{
    ANDROID_FOLD_STATE_FLAT, ANDROID_FOLD_STATE_HALF_OPENED, ANDROID_FOLD_TYPE_FOLD,
    ANDROID_FOLD_TYPE_HINGE, Effect, Event, State, Surface, decode_display_features,
    dispatch_back_escape, step,
};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn has(effects: &[Effect], target: Effect) -> bool {
    effects.contains(&target)
}

fn frame_done(animating: bool, wake_after_secs: Option<f64>) -> Event {
    Event::FrameDone {
        drew: true,
        animating,
        wake_after_secs,
        editor: None,
        ime_restart: false,
        field_tap: false,
    }
}

#[test]
fn surface_loss_and_recreation_preserves_state_and_redraws() {
    let mut s = State::default();
    let e = run(&mut s, Event::Resumed);
    assert_eq!(
        e,
        [Effect::SetVisible(true), Effect::SetActive(true)],
        "resuming before surfaceCreated updates visibility/focus without scheduling a frame",
    );

    let e = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert_eq!(e[0], Effect::AttachSurface { viewport: (360.0, 800.0), scale: 3.0 });
    assert!(has(&e, Effect::SetDark(true)));
    assert!(has(&e, Effect::ScheduleFrame));
    assert!(s.is_attached());

    // First frame draws and goes idle.
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done(false, None)).is_empty());

    // Surface lost: detaches cleanly without destroying host.
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert_eq!(s.surface, Surface::Detached);
    assert!(!s.destroyed);

    // A stale Choreographer frame arriving after detach draws nothing.
    assert!(run(&mut s, Event::Frame).is_empty());

    // Surface recreated: reattaches and schedules a redraw immediately.
    let e = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert_eq!(e[0], Effect::AttachSurface { viewport: (360.0, 800.0), scale: 3.0 });
    assert!(has(&e, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
}

#[test]
fn twenty_background_home_return_trips_detach_and_reattach_cleanly() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::InsetsChanged {
        safe_area_px: [96, 0, 72, 0],
        keyboard_px: 0,
        scale: 3.0,
    });
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: false });
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    let _ = run(&mut s, frame_done(false, None));

    let mut detaches = 0usize;
    let mut attaches = 0usize;
    let mut draws = 0usize;

    for trip in 0..20 {
        // User presses Home: Paused then SurfaceDestroyed.
        let p = run(&mut s, Event::Paused);
        assert!(!has(&p, Effect::DrawFrame));
        let d = run(&mut s, Event::SurfaceDestroyed);
        assert_eq!(d, [Effect::DetachSurface], "trip {trip}: detach once");
        detaches += 1;

        // Background wakes while paused/detached run a non-drawing background tick without drawing or scheduling frames.
        assert_eq!(run(&mut s, Event::Wake), [Effect::BackgroundTick]);
        assert!(run(&mut s, Event::Frame).is_empty());

        // User returns to the app: Resumed then SurfaceCreated (or reversed order on some OEMs).
        if trip % 2 == 0 {
            assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
            let c = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: false });
            assert_eq!(c[0], Effect::AttachSurface { viewport: (360.0, 800.0), scale: 3.0 });
            assert!(has(&c, Effect::SetSafeArea([32.0, 0.0, 24.0, 0.0])), "trip {trip}: replays cached safe area");
            assert!(has(&c, Effect::ScheduleFrame));
            attaches += 1;
        } else {
            let c = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: false });
            assert_eq!(c[0], Effect::AttachSurface { viewport: (360.0, 800.0), scale: 3.0 });
            assert!(!has(&c, Effect::ScheduleFrame), "paused surface waits for Resumed");
            attaches += 1;
            let r = run(&mut s, Event::Resumed);
            assert_eq!(r, [Effect::SetActive(true), Effect::ScheduleFrame]);
        }

        assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
        draws += 1;
        assert!(run(&mut s, frame_done(false, None)).is_empty());
    }

    assert_eq!((detaches, attaches, draws), (20, 20, 20));
    assert!(!s.destroyed);
}

#[test]
fn rotation_resizes_surface_updates_insets_and_redraws() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    // Rotate portrait -> landscape.
    let r = run(&mut s, Event::SurfaceChanged { width_px: 2400, height_px: 1080, scale: 3.0 });
    assert_eq!(
        r,
        [
            Effect::ResizeSurface { viewport: (800.0, 360.0), scale: 3.0 },
            Effect::ScheduleFrame,
        ],
    );

    // Cutout moves to the left edge in landscape; frame already scheduled so no duplicate ScheduleFrame.
    let i = run(&mut s, Event::InsetsChanged {
        safe_area_px: [0, 0, 48, 96],
        keyboard_px: 0,
        scale: 3.0,
    });
    assert_eq!(i, [Effect::SetSafeArea([0.0, 0.0, 16.0, 32.0])]);

    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
}

#[test]
fn keyboard_inset_updates_without_resizing_viewport_or_inflating_safe_area() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    // System bars + cutout arrive first.
    let e = run(&mut s, Event::InsetsChanged {
        safe_area_px: [96, 0, 72, 0],
        keyboard_px: 0,
        scale: 3.0,
    });
    assert_eq!(e, [Effect::SetSafeArea([32.0, 0.0, 24.0, 0.0]), Effect::ScheduleFrame]);
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    // Soft keyboard opens (900 px = 300 dp) under adjustNothing:
    // - safe_area stays [32, 0, 24, 0] (not folded!)
    // - keyboard_inset becomes 300.0
    // - NO ResizeSurface effect is emitted!
    let e = run(&mut s, Event::InsetsChanged {
        safe_area_px: [96, 0, 72, 0],
        keyboard_px: 900,
        scale: 3.0,
    });
    assert_eq!(e, [Effect::SetKeyboardInset(300.0), Effect::ScheduleFrame]);
    assert_eq!(s.safe_area, [32.0, 0.0, 24.0, 0.0]);
    assert_eq!(s.keyboard_inset, 300.0);
    assert!(!e.iter().any(|eff| matches!(eff, Effect::ResizeSurface { .. })));

    // Identical insets emit nothing.
    assert!(run(&mut s, Event::InsetsChanged {
        safe_area_px: [96, 0, 72, 0],
        keyboard_px: 900,
        scale: 3.0,
    }).is_empty());

    // Soft keyboard closes.
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));
    let e = run(&mut s, Event::InsetsChanged {
        safe_area_px: [96, 0, 72, 0],
        keyboard_px: 0,
        scale: 3.0,
    });
    assert_eq!(e, [Effect::SetKeyboardInset(0.0), Effect::ScheduleFrame]);
    assert_eq!(s.keyboard_inset, 0.0);
}

#[test]
fn dark_mode_updates_emit_set_dark_and_schedule_frame_only_on_change() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    assert!(run(&mut s, Event::DarkModeChanged(true)).is_empty());
    assert_eq!(run(&mut s, Event::DarkModeChanged(false)), [Effect::SetDark(false), Effect::ScheduleFrame]);
}

#[test]
fn back_press_dispatches_and_schedules_frame_only_when_consumed() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    // Back always dispatches to the runtime regardless of focus state.
    assert_eq!(run(&mut s, Event::BackPressed), [Effect::DispatchBack]);
    // Unconsumed Back schedules no frame (Activity is about to leave).
    assert!(run(&mut s, Event::BackDone { consumed: false }).is_empty());

    // Consumed Back schedules a redraw so the dismissed/blurred UI presents.
    assert_eq!(run(&mut s, Event::BackPressed), [Effect::DispatchBack]);
    assert_eq!(run(&mut s, Event::BackDone { consumed: true }), [Effect::ScheduleFrame]);

    // Already-scheduled frame is not duplicated if another consumed Back arrives before vsync.
    assert_eq!(run(&mut s, Event::BackPressed), [Effect::DispatchBack]);
    assert!(run(&mut s, Event::BackDone { consumed: true }).is_empty());

    // While paused, consumed Back records a pending wake instead of scheduling a frame.
    let _ = run(&mut s, Event::Paused);
    s.pending_wake = false;
    assert_eq!(run(&mut s, Event::BackPressed), [Effect::DispatchBack]);
    assert!(run(&mut s, Event::BackDone { consumed: true }).is_empty());
    assert!(s.pending_wake);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);

    // After Destroy, Back emits nothing.
    let _ = run(&mut s, Event::Destroy);
    assert!(run(&mut s, Event::BackPressed).is_empty());
}

#[test]
fn back_closes_unfocused_panel_then_leaves_app() {
    use crate::{Cx, El, Env, Key, Runtime, col, el};

    struct PanelApp {
        panel_open: bool,
    }
    fn view(s: &PanelApp, _cx: &mut Cx<PanelApp>) -> El {
        let mut root = col().size(360.0, 800.0);
        if s.panel_open {
            root = root.child(el().key("panel").size(300.0, 200.0));
        }
        root
    }

    let mut rt = Runtime::new(PanelApp { panel_open: true }, view, (360.0, 800.0), Env::new(true, 3.0));
    rt.on_key = Some(|s, ev, _| {
        if ev.key == Key::Escape && s.panel_open {
            s.panel_open = false;
            return true;
        }
        false
    });
    rt.frame(0.0);
    assert!(!rt.has_focus(), "panel holds no focus");

    // First Back closes the unfocused panel and is consumed.
    assert!(dispatch_back_escape(&mut rt), "unfocused panel closed by Escape must consume Back");
    assert!(!rt.state.panel_open);

    // Second Back has nothing left to close and falls through to Android.
    assert!(!dispatch_back_escape(&mut rt), "once panel is closed, Back must leave the app");
}

#[test]
fn back_does_not_trap_when_tapped_button_keeps_focus() {
    use crate::{Cx, El, Env, Runtime, col, el};

    struct ButtonApp {
        clicks: usize,
    }
    fn view(_s: &ButtonApp, _cx: &mut Cx<ButtonApp>) -> El {
        col().size(360.0, 800.0).child(
            el().key("btn")
                .role("button")
                .label("Action")
                .focusable(true)
                .size(120.0, 44.0)
                .on_press(|s: &mut ButtonApp| s.clicks += 1),
        )
    }

    let mut rt = Runtime::new(ButtonApp { clicks: 0 }, view, (360.0, 800.0), Env::new(true, 3.0));
    rt.frame(0.0);

    let (x, y) = rt.find("btn").expect("button present");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
    assert!(rt.has_focus(), "tapped button keeps focus");

    // A focused button has no use for Escape, so Back must NOT be consumed.
    assert!(!dispatch_back_escape(&mut rt), "focused button must not trap Back inside the app");
    assert!(rt.has_focus(), "button keeps focus when Back falls through");
}

#[test]
fn back_closes_modal_dialog_then_leaves_app_even_with_opener_focused() {
    use crate::{Cx, El, Env, Runtime, col, el};

    struct DialogApp {
        open: bool,
    }
    fn view(s: &DialogApp, _cx: &mut Cx<DialogApp>) -> El {
        let mut root = col().size(360.0, 800.0).child(
            el().key("opener")
                .role("button")
                .label("Open dialog")
                .focusable(true)
                .size(120.0, 44.0)
                .on_press(|s: &mut DialogApp| s.open = true),
        );
        if s.open {
            root = root.child(
                el().key("dialog")
                    .size(280.0, 180.0)
                    .modal(true, |s: &mut DialogApp| s.open = false),
            );
        }
        root
    }

    let mut rt = Runtime::new(DialogApp { open: false }, view, (360.0, 800.0), Env::new(true, 3.0));
    rt.frame(0.0);

    let (x, y) = rt.find("opener").expect("opener present");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.open);

    // First Back dismisses the modal dialog.
    assert!(dispatch_back_escape(&mut rt), "Back must dismiss the active modal");
    assert!(!rt.state.open);
    assert!(rt.has_focus(), "dismissing the modal restores focus to the opener button");

    // Second Back leaves the app even though the opener button still holds focus.
    assert!(!dispatch_back_escape(&mut rt), "next Back must leave the app with the button still focused");
}

#[test]
fn back_blurs_focused_text_field_before_leaving_app() {
    use crate::{Cx, El, Env, Runtime, TextEdit, col, text_input};

    struct FieldApp {
        note: TextEdit,
    }
    fn view(s: &FieldApp, _cx: &mut Cx<FieldApp>) -> El {
        col().size(360.0, 800.0).child(
            text_input(&s.note, crate::tok::type_::BODY)
                .key("note")
                .label("Note")
                .size(240.0, 44.0)
                .on_edit(|s: &mut FieldApp| &mut s.note),
        )
    }

    let mut rt = Runtime::new(FieldApp { note: TextEdit::new("") }, view, (360.0, 800.0), Env::new(true, 3.0));
    rt.frame(0.0);

    let (x, y) = rt.find("note").expect("text field present");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(1.0 / 60.0);
    assert!(rt.has_focus());

    // First Back blurs the focused text field.
    assert!(dispatch_back_escape(&mut rt), "first Back must blur the focused text field");
    assert!(!rt.has_focus());

    // Second Back leaves the app.
    assert!(!dispatch_back_escape(&mut rt), "second Back must leave the app once the field is blurred");
}

#[test]
fn back_cancels_active_drag_before_leaving_app() {
    use crate::{Cx, Drag, El, Env, Phase, Runtime, col, el};

    struct DragApp {
        events: Vec<(Phase, bool)>,
    }
    fn view(_s: &DragApp, _cx: &mut Cx<DragApp>) -> El {
        col().size(360.0, 800.0).child(
            el().key("slider")
                .size(200.0, 44.0)
                .on_drag(|s: &mut DragApp, d: &mut Drag, _| s.events.push((d.phase, d.cancelled))),
        )
    }

    let mut rt = Runtime::new(DragApp { events: Vec::new() }, view, (360.0, 800.0), Env::new(true, 3.0));
    rt.frame(0.0);

    let (x, y) = rt.find("slider").expect("slider present");
    rt.pointer_down(x, y);
    rt.pointer_move(x + 20.0, y);
    rt.frame(1.0 / 60.0);

    // First Back cancels the in-flight drag and is consumed.
    assert!(dispatch_back_escape(&mut rt), "Back during an active drag must cancel the drag");
    assert_eq!(rt.state.events.last(), Some(&(Phase::Up, true)));

    // Second Back leaves the app.
    assert!(!dispatch_back_escape(&mut rt), "Back after drag cancellation must leave the app");
}

#[test]
fn choreographer_deduplicates_wakes_and_honors_animating_and_timers() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 720, height_px: 1280, scale: 2.0, dark: true });

    // SurfaceCreated already scheduled a frame; extra wakes do not double-schedule.
    assert!(run(&mut s, Event::Wake).is_empty());
    assert!(run(&mut s, Event::Wake).is_empty());

    // Frame runs and reports active animation -> schedules next vsync immediately.
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert_eq!(run(&mut s, frame_done(true, Some(0.5))), [Effect::ScheduleFrame]);

    // Animation settles with a timer due in 0.25 s -> schedules delayed wake.
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert_eq!(run(&mut s, frame_done(false, Some(0.25))), [Effect::ScheduleWakeAfter(0.25)]);

    // Pausing while a frame is scheduled cancels it, runs a background tick, and replays on resume.
    assert_eq!(run(&mut s, Event::Wake), [Effect::ScheduleFrame]);
    assert_eq!(run(&mut s, Event::Paused), [Effect::CancelFrame, Effect::SetActive(false), Effect::BackgroundTick]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);
}

#[test]
fn zero_size_surface_suspends_drawing_until_nonzero_and_destroy_shuts_down() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let e = run(&mut s, Event::SurfaceCreated { width_px: 0, height_px: 0, scale: 2.0, dark: true });
    assert!(!has(&e, Effect::ScheduleFrame), "zero-size surface must not schedule drawing");

    let e = run(&mut s, Event::SurfaceChanged { width_px: 720, height_px: 1280, scale: 2.0 });
    assert_eq!(
        e,
        [
            Effect::ResizeSurface { viewport: (360.0, 640.0), scale: 2.0 },
            Effect::ScheduleFrame,
        ],
    );

    // Destroy cancels pending frame, detaches surface, and emits Shutdown.
    assert_eq!(run(&mut s, Event::Destroy), [Effect::CancelFrame, Effect::DetachSurface, Effect::Shutdown]);
    assert!(s.destroyed);

    // Post-destroy events are ignored.
    assert!(run(&mut s, Event::Wake).is_empty());
    assert!(run(&mut s, Event::Resumed).is_empty());
}

#[test]
fn touch_events_scale_to_dp_deduplicate_frames_and_replay_long_press_timeout() {
    use super::touch::{ACTION_DOWN, ACTION_HOVER_MOVE, ACTION_MOVE, ACTION_UP, DecodedAndroidTouch, FLAG_CANCELED, RawAndroidTouch};
    use crate::TouchPhase;

    let mut s = State::default();
    // Long-press timeout reported during init before surface creation is cached and replayed.
    assert!(run(&mut s, Event::LongPressTimeoutChanged(400)).is_empty());
    assert_eq!(s.long_press_secs, Some(0.4));
    // Touch arriving while detached is ignored cleanly.
    assert!(run(&mut s, Event::Touch(RawAndroidTouch {
        action: ACTION_DOWN, flags: 0, pointer_id: 0, x_px: 300.0, y_px: 600.0, time_ms: 100, time_ns: 100_000_000, telemetry: Default::default(),
    })).is_empty());

    let _ = run(&mut s, Event::Resumed);
    let created = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert!(has(&created, Effect::SetTouchLongPress(Some(0.4))), "cached long-press timeout replays on surface creation");
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    // Batched touch sequence schedules exactly one Choreographer frame across multiple samples.
    let t2 = crate::el::PointerTelemetry::touch(2, None);
    let down = run(&mut s, Event::Touch(RawAndroidTouch {
        action: ACTION_DOWN, flags: 0, pointer_id: 2, x_px: 300.0, y_px: 600.0, time_ms: 1_000, time_ns: 1_000_123_456, telemetry: Default::default(),
    }));
    assert_eq!(down, [
        Effect::Touch(DecodedAndroidTouch { id: 2, phase: TouchPhase::Started, x: 100.0, y: 200.0, time_secs: 1.0, time_ns: 1_000_123_456, telemetry: t2 }),
        Effect::ScheduleFrame,
    ]);
    let mv = run(&mut s, Event::Touch(RawAndroidTouch {
        action: ACTION_MOVE, flags: 0, pointer_id: 2, x_px: 330.0, y_px: 570.0, time_ms: 1_008, time_ns: 1_008_000_000, telemetry: Default::default(),
    }));
    assert_eq!(mv, [
        Effect::Touch(DecodedAndroidTouch { id: 2, phase: TouchPhase::Moved, x: 110.0, y: 190.0, time_secs: 1.008, time_ns: 1_008_000_000, telemetry: t2 }),
    ]);
    // Finger hover and non-finite coordinates emit nothing.
    assert!(run(&mut s, Event::Touch(RawAndroidTouch {
        action: ACTION_HOVER_MOVE, flags: 0, pointer_id: 2, x_px: 330.0, y_px: 570.0, time_ms: 1_010, time_ns: 1_010_000_000, telemetry: Default::default(),
    })).is_empty());
    assert!(run(&mut s, Event::Touch(RawAndroidTouch {
        action: ACTION_MOVE, flags: 0, pointer_id: 2, x_px: f32::NAN, y_px: 570.0, time_ms: 1_012, time_ns: 1_012_000_000, telemetry: Default::default(),
    })).is_empty());
    // FLAG_CANCELED maps ACTION_UP to TouchPhase::Cancelled.
    let up = run(&mut s, Event::Touch(RawAndroidTouch {
        action: ACTION_UP, flags: FLAG_CANCELED, pointer_id: 2, x_px: 330.0, y_px: 570.0, time_ms: 1_016, time_ns: -1, telemetry: Default::default(),
    }));
    assert_eq!(up, [
        Effect::Touch(DecodedAndroidTouch { id: 2, phase: TouchPhase::Cancelled, x: 110.0, y: 190.0, time_secs: 1.016, time_ns: -1, telemetry: t2 }),
    ]);

    // Accessibility setting updated on resume forwards immediately; invalid timeout restores default.
    assert_eq!(run(&mut s, Event::LongPressTimeoutChanged(1500)), [Effect::SetTouchLongPress(Some(1.5))]);
    assert!(run(&mut s, Event::LongPressTimeoutChanged(1500)).is_empty(), "unchanged timeout is a no-op");
    assert_eq!(run(&mut s, Event::LongPressTimeoutChanged(0)), [Effect::SetTouchLongPress(None)]);
}

#[test]
fn ime_sync_enables_restarts_pauses_and_hides_keyboard() {
    use super::editor::EditorConfig;

    let text = EditorConfig::default_multiline();
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    let _ = run(&mut s, Event::Frame);

    // Focusing an editable field enables the InputConnection and shows the keyboard.
    let e = run(&mut s, Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: Some(text),
        ime_restart: false,
        field_tap: false,
    });
    assert_eq!(e, [Effect::SetIme { editor: Some(text), restart: true }]);
    assert_eq!(s.ime_editor, Some(text));

    // Steady frame while focused emits no duplicate IME calls.
    let e = run(&mut s, Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: Some(text),
        ime_restart: false,
        field_tap: false,
    });
    assert!(e.is_empty());
    assert_eq!(s.ime_editor, Some(text));

    // Resetting mid-composition (e.g. caret jump) restarts input while keeping keyboard open.
    let e = run(&mut s, Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: Some(text),
        ime_restart: true,
        field_tap: false,
    });
    assert_eq!(e, [Effect::SetIme { editor: Some(text), restart: true }]);
    assert_eq!(s.ime_editor, Some(text));

    // Pausing finishes open composition, hides the keyboard, drops focus, and runs a background tick.
    let e = run(&mut s, Event::Paused);
    assert_eq!(
        e,
        [
            Effect::FinishComposition,
            Effect::SetIme { editor: None, restart: true },
            Effect::SetActive(false),
            Effect::BackgroundTick,
        ],
    );
    assert_eq!(s.ime_editor, None);

    // Resuming restores focus, redraws, and re-enables the keyboard when editor sampling reports an active field.
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    let e = run(&mut s, Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: Some(text),
        ime_restart: false,
        field_tap: false,
    });
    assert_eq!(e, [Effect::SetIme { editor: Some(text), restart: true }]);
    assert_eq!(s.ime_editor, Some(text));

    // Blurring hides the keyboard.
    let e = run(&mut s, Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: None,
        ime_restart: false,
        field_tap: false,
    });
    assert_eq!(e, [Effect::SetIme { editor: None, restart: true }]);
    assert_eq!(s.ime_editor, None);

    // Destroying while enabled hides the keyboard without restarting input.
    let _ = run(&mut s, Event::FrameDone {
        drew: true,
        animating: false,
        wake_after_secs: None,
        editor: Some(text),
        ime_restart: false,
        field_tap: false,
    });
    assert_eq!(s.ime_editor, Some(text));
    let e = run(&mut s, Event::Destroy);
    assert_eq!(
        e,
        [
            Effect::SetIme { editor: None, restart: false },
            Effect::DetachSurface,
            Effect::Shutdown,
        ],
    );
    assert_eq!(s.ime_editor, None);
}

#[test]
fn unhandled_root_back_moves_to_background_and_resumes_without_losing_state() {
    let mut s = State::default();
    let _ = run(&mut s, Event::Resumed);
    let _ = run(&mut s, Event::InsetsChanged {
        safe_area_px: [144, 0, 102, 0],
        keyboard_px: 0,
        scale: 3.0,
    });
    let _ = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    let _ = run(&mut s, frame_done(false, None));

    // Back at root is unconsumed, so RuneActivity calls moveTaskToBack(true) instead of finish():
    // Android pauses and detaches the surface without emitting Event::Destroy.
    assert_eq!(run(&mut s, Event::BackPressed), [Effect::DispatchBack]);
    assert!(run(&mut s, Event::BackDone { consumed: false }).is_empty());
    let _ = run(&mut s, Event::Paused);
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert!(!s.destroyed, "moving a root task to the back must keep the host alive");

    // Returning from the launcher restores focus, reattaches the surface, replays cached insets, and redraws.
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    let recreated = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert_eq!(recreated[0], Effect::AttachSurface { viewport: (360.0, 800.0), scale: 3.0 });
    assert!(has(&recreated, Effect::SetSafeArea([48.0, 0.0, 34.0, 0.0])));
    assert!(has(&recreated, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
}

#[test]
fn rune_activity_requests_no_title_before_content_and_moves_task_root_to_back() {
    let src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");

    // Window.FEATURE_NO_TITLE must be requested inside onCreate() before configureEdgeToEdge()
    // (which touches decorView on API < 30) and before setContentView(runeView).
    let on_create_start = src
        .find("override fun onCreate(")
        .expect("RuneActivity must override onCreate()");
    let on_create = &src[on_create_start..];
    let no_title = on_create
        .find("requestWindowFeature(Window.FEATURE_NO_TITLE)")
        .expect("RuneActivity must request Window.FEATURE_NO_TITLE");
    let edge_to_edge = on_create
        .find("configureEdgeToEdge()")
        .expect("RuneActivity must call configureEdgeToEdge()");
    let set_content = on_create
        .find("setContentView(runeView)")
        .expect("RuneActivity must call setContentView(runeView)");
    assert!(no_title < edge_to_edge, "FEATURE_NO_TITLE must precede configureEdgeToEdge()");
    assert!(no_title < set_content, "FEATURE_NO_TITLE must precede setContentView(runeView)");

    // Unhandled Back moves task-root activities to the back before falling back to finish(),
    // and both API 33+ OnBackInvokedCallback and API < 33 onBackPressed() share onUnhandledBack().
    let unhandled_fn = src
        .find("fun onUnhandledBack()")
        .expect("RuneActivity must define onUnhandledBack()");
    let body = &src[unhandled_fn..];
    let move_back = body
        .find("isTaskRoot && moveTaskToBack(true)")
        .expect("onUnhandledBack() must move task-root activities to the back");
    let finish_call = body
        .find("finish()")
        .expect("onUnhandledBack() must fall back to finish() for non-root activities");
    assert!(move_back < finish_call, "moveTaskToBack(true) must precede finish()");
    assert_eq!(
        src.matches("onUnhandledBack()").count(),
        3,
        "onUnhandledBack() must be defined once and called by both OnBackInvokedCallback and onBackPressed()",
    );
}

#[test]
fn decode_display_features_converts_pixels_filters_invalid_and_preserves_zero_width_folds() {
    let packed = [
        // Pixel Fold vertical fold (0px wide, 1840px tall) at density 2.0, half-opened.
        1100, 0, 1100, 1840, ANDROID_FOLD_TYPE_FOLD, ANDROID_FOLD_STATE_HALF_OPENED,
        // Horizontal hinge (24px tall) flat.
        0, 600, 1600, 624, ANDROID_FOLD_TYPE_HINGE, ANDROID_FOLD_STATE_FLAT,
        // Unknown kind -> skipped.
        0, 100, 100, 100, 99, ANDROID_FOLD_STATE_FLAT,
        // Unknown state -> skipped.
        0, 100, 100, 100, ANDROID_FOLD_TYPE_FOLD, 0,
        // Inverted rect -> skipped.
        500, 0, 400, 800, ANDROID_FOLD_TYPE_FOLD, ANDROID_FOLD_STATE_FLAT,
        // Degenerate 0x0 point -> skipped.
        200, 200, 200, 200, ANDROID_FOLD_TYPE_FOLD, ANDROID_FOLD_STATE_FLAT,
        // Trailing partial tuple -> ignored.
        1, 2, 3,
    ];
    let decoded = decode_display_features(&packed, 2.0);
    assert_eq!(decoded.len(), 2);
    assert_eq!(
        decoded[0],
        crate::DisplayFeature::fold(
            [550.0, 0.0, 0.0, 920.0],
            crate::DisplayFeatureOrientation::Vertical,
            crate::DisplayFeatureState::HalfOpened,
        ),
    );
    assert!(decoded[0].is_book());
    assert!(decoded[0].is_separating());
    assert!(!decoded[0].is_occluding());

    assert_eq!(
        decoded[1],
        crate::DisplayFeature::hinge(
            [0.0, 300.0, 800.0, 12.0],
            crate::DisplayFeatureOrientation::Horizontal,
            crate::DisplayFeatureState::Flat,
        ),
    );
    assert!(decoded[1].is_occluding());
    assert!(decoded[1].is_separating());
    assert!(decode_display_features(&[], 2.0).is_empty());
}

#[test]
fn display_features_deduplicate_wake_frame_and_replay_on_surface_created() {
    let mut s = State::default();
    let fold = crate::DisplayFeature::fold(
        [400.0, 0.0, 0.0, 800.0],
        crate::DisplayFeatureOrientation::Vertical,
        crate::DisplayFeatureState::HalfOpened,
    );

    // Empty over default empty is a no-op.
    assert!(step(&mut s, Event::DisplayFeaturesChanged(Vec::new())).is_empty());

    // Arrival before SurfaceCreated stores and emits SetDisplayFeatures + sets pending_wake.
    let pre: Vec<_> = step(&mut s, Event::DisplayFeaturesChanged(vec![fold])).into_iter().collect();
    assert_eq!(pre, vec![Effect::SetDisplayFeatures(vec![fold])]);
    assert!(s.pending_wake);

    // SurfaceCreated replays non-empty display features.
    let attach: Vec<_> = step(
        &mut s,
        Event::SurfaceCreated { width_px: 1600, height_px: 1600, scale: 2.0, dark: true },
    )
    .into_iter()
    .collect();
    assert!(attach.contains(&Effect::SetDisplayFeatures(vec![fold])));

    assert!(has(&run(&mut s, Event::Resumed), Effect::ScheduleFrame));
    assert!(has(&run(&mut s, Event::Frame), Effect::DrawFrame));

    // Duplicate (including unsanitized -0.0 / NaN equivalent) is a no-op.
    let mut dup = fold;
    dup.bounds = [400.0, -4.0, f32::NAN, 800.0];
    assert!(step(&mut s, Event::DisplayFeaturesChanged(vec![dup])).is_empty());

    // Clearing wakes a new frame and pushes empty slice.
    let cleared: Vec<_> = step(&mut s, Event::DisplayFeaturesChanged(Vec::new())).into_iter().collect();
    assert_eq!(cleared, vec![Effect::SetDisplayFeatures(Vec::new()), Effect::ScheduleFrame]);
    assert!(s.display_features.is_empty());
}

#[test]
fn activity_lifecycle_deduplicates_visibility_and_focus_transitions() {
    let mut s = State::default();

    // Paused / Stopped before initial start emit nothing (never fire spurious blur/hide).
    assert!(run(&mut s, Event::Paused).is_empty());
    assert!(run(&mut s, Event::Stopped).is_empty());

    // Normal launch: Started -> Resumed -> SurfaceCreated emits SetVisible(true) and SetActive(true) once each.
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert!(run(&mut s, Event::Started).is_empty(), "duplicate Started is a no-op");
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    assert!(run(&mut s, Event::Resumed).is_empty(), "duplicate Resumed is a no-op");
    let created = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert!(!has(&created, Effect::SetVisible(true)));
    assert!(!has(&created, Effect::SetActive(true)));
    assert!(has(&created, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done(false, None)).is_empty());

    // Pause -> Resume (e.g. dialog / transient overlay) toggles focus, runs a background tick, and wakes a frame.
    assert_eq!(run(&mut s, Event::Paused), [Effect::SetActive(false), Effect::BackgroundTick]);
    assert!(run(&mut s, Event::Paused).is_empty(), "duplicate Paused is a no-op");
    assert!(s.started && !s.resumed);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(run(&mut s, frame_done(false, None)).is_empty());

    // Pause -> SurfaceDestroyed -> Stop -> Start -> Resume -> SurfaceCreated (Home round-trip).
    assert_eq!(run(&mut s, Event::Paused), [Effect::SetActive(false), Effect::BackgroundTick]);
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert_eq!(run(&mut s, Event::Stopped), [Effect::SetVisible(false), Effect::BackgroundTick]);
    assert!(run(&mut s, Event::Stopped).is_empty(), "duplicate Stopped is a no-op");
    assert!(!s.started && !s.resumed);
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    let reattached = run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    assert!(!has(&reattached, Effect::SetVisible(true)));
    assert!(!has(&reattached, Effect::SetActive(true)));
    assert!(has(&reattached, Effect::ScheduleFrame));
}

#[test]
fn split_screen_started_without_resumed_and_direct_stop_from_resumed() {
    let mut s = State::default();

    // Launch into unfocused split-screen pane: visible (started) without focus (resumed).
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    let created = run(&mut s, Event::SurfaceCreated { width_px: 540, height_px: 1200, scale: 2.0, dark: true });
    assert!(!has(&created, Effect::SetActive(true)));
    assert!(!has(&created, Effect::ScheduleFrame));
    assert!(s.started && !s.resumed);

    // Pausing an unfocused started pane emits nothing; stopping hides without spurious blur and runs a background tick.
    assert!(run(&mut s, Event::Paused).is_empty());
    assert_eq!(run(&mut s, Event::Stopped), [Effect::SetVisible(false), Effect::BackgroundTick]);

    // Returning to split-screen unfocused pane shows again without focus; tapping pane resumes it.
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true), Effect::ScheduleFrame]);

    // Defensive: Stopped directly while resumed (host skipped onPause) cancels frame, blurs, hides, and runs one background tick.
    assert_eq!(
        run(&mut s, Event::Stopped),
        [Effect::CancelFrame, Effect::SetActive(false), Effect::SetVisible(false), Effect::BackgroundTick],
    );
    assert!(!s.started && !s.resumed);
}

#[test]
fn accent_and_reduced_transparency_replay_dedup_and_schedule_frames() {
    let mut s = State::default();
    assert_eq!(s.accent, None);
    assert!(!s.reduced_transparency);

    let custom = crate::SystemAccent::new(
        crate::Color { r: 0.1, g: 0.2, b: 0.8, a: 1.0 },
        crate::Color { r: 0.1, g: 0.2, b: 0.8, a: 1.0 },
    );
    // Arrival before SurfaceCreated stores, emits Effect, and sets pending_wake without scheduling.
    assert_eq!(run(&mut s, Event::AccentChanged(custom)), [Effect::SetAccent(custom)]);
    assert!(run(&mut s, Event::AccentChanged(custom)).is_empty(), "duplicate accent is ignored");
    assert_eq!(
        run(&mut s, Event::ReducedTransparencyChanged(true)),
        [Effect::SetReducedTransparency(true)],
    );
    assert!(
        run(&mut s, Event::ReducedTransparencyChanged(true)).is_empty(),
        "duplicate reduced_transparency is ignored",
    );

    // SurfaceCreated replays cached accent and reduced_transparency.
    let _ = run(&mut s, Event::Started);
    let _ = run(&mut s, Event::Resumed);
    let created = run(
        &mut s,
        Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true },
    );
    assert!(has(&created, Effect::SetAccent(custom)));
    assert!(has(&created, Effect::SetReducedTransparency(true)));

    // Finish initial frame so subsequent live changes schedule a fresh frame.
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    let next = custom.with_selection(crate::Color::WHITE, crate::Color::WHITE);
    assert_eq!(
        run(&mut s, Event::AccentChanged(next)),
        [Effect::SetAccent(next), Effect::ScheduleFrame],
    );
    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));

    assert_eq!(
        run(&mut s, Event::ReducedTransparencyChanged(false)),
        [Effect::SetReducedTransparency(false), Effect::ScheduleFrame],
    );
}

#[test]
fn touch_controls_defaults_true_replays_false_for_tv_and_dedups() {
    let mut s = State::default();
    assert!(s.touch_controls);
    assert!(run(&mut s, Event::TouchControlsChanged(true)).is_empty());

    assert_eq!(run(&mut s, Event::TouchControlsChanged(false)), [Effect::SetTouchControls(false)]);
    assert!(run(&mut s, Event::TouchControlsChanged(false)).is_empty());

    let _ = run(&mut s, Event::Started);
    let _ = run(&mut s, Event::Resumed);
    let created = run(
        &mut s,
        Event::SurfaceCreated { width_px: 1920, height_px: 1080, scale: 2.0, dark: true },
    );
    assert!(has(&created, Effect::SetTouchControls(false)));

    let _ = run(&mut s, Event::Frame);
    let _ = run(&mut s, frame_done(false, None));
    assert_eq!(
        run(&mut s, Event::TouchControlsChanged(true)),
        [Effect::SetTouchControls(true), Effect::ScheduleFrame],
    );
}
