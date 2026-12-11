//! Host-side tests for Android Activity configuration-change runtime retention:
//! `DetachForConfigChange` -> `ReattachActivity` preserves runtime state without `Effect::Shutdown`,
//! refreshes display/config/insets/surface cleanly on reattach, handles direct active detach,
//! abandoned recreation (`Destroy` from detached state), rapid double-recreation, stale callbacks
//! while detached, preserved `PageStack` / `AppSpec::init` / focus / state, and Kotlin host wiring.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use crate::{App, AppSpec, Cx, El, WindowSpec, col, el, open_window};

use super::super::editor::EditorConfig;
use super::super::stack::PageStack;
use super::super::touch::{ACTION_DOWN, RawAndroidTouchTelemetry};
use super::{Effect, Event, State, Surface, step};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn has(effects: &[Effect], target: Effect) -> bool {
    effects.contains(&target)
}

fn frame_done(animating: bool, editor: Option<EditorConfig>) -> Event {
    Event::FrameDone {
        animating,
        wake_after_secs: None,
        editor,
        ime_restart: false,
        field_tap: false,
    }
}

fn drive(machine: &mut State, stack: &mut PageStack, event: Event) -> Vec<Effect> {
    let effects = run(machine, event);
    for effect in &effects {
        match *effect {
            Effect::AttachSurface { viewport, scale } | Effect::ResizeSurface { viewport, scale } => {
                stack.set_viewport(viewport, scale);
            }
            Effect::SetSafeArea(insets) => stack.set_safe_area(insets),
            Effect::SetKeyboardInset(points) => stack.set_keyboard_inset(points),
            Effect::SetDark(dark) => stack.set_dark(dark),
            Effect::SetTextScale(scale) => stack.set_text_scale(scale),
            Effect::SetVisible(visible) => stack.set_host_visible(visible),
            Effect::SetActive(active) => stack.set_host_focused(active),
            Effect::FinishComposition => {
                stack.finish_composition();
                stack.clear_ime_window();
            }
            Effect::Shutdown => stack.shutdown(),
            _ => {}
        }
    }
    effects
}

#[test]
fn config_change_detach_and_reattach_preserves_runtime_without_shutdown() {
    let editor = EditorConfig::default_multiline();
    let mut s = State::default();

    // Cold startup in portrait dark mode with an active text editor.
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    assert_eq!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [96, 0, 72, 0],
                keyboard_px: 900,
                scale: 3.0,
            },
        ),
        [Effect::SetSafeArea([32.0, 0.0, 24.0, 0.0]), Effect::SetKeyboardInset(300.0)],
    );
    let created = run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    assert_eq!(created[0], Effect::AttachSurface { viewport: (360.0, 800.0), scale: 3.0 });
    assert!(has(&created, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert_eq!(
        run(&mut s, frame_done(false, Some(editor))),
        [Effect::SetIme { editor: Some(editor), restart: true }],
    );

    // Android tears down the old Activity for a config change: Pause -> SurfaceDestroyed -> Stop -> Detach.
    let paused = run(&mut s, Event::Paused);
    assert_eq!(
        paused,
        [
            Effect::FinishComposition,
            Effect::SetIme { editor: None, restart: true },
            Effect::SetActive(false),
        ],
    );
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert_eq!(run(&mut s, Event::Stopped), [Effect::SetVisible(false)]);
    let detached = run(&mut s, Event::DetachForConfigChange);
    assert_eq!(detached, [Effect::DetachHost]);
    assert!(!has(&detached, Effect::Shutdown), "config change must never emit Shutdown");
    assert!(s.detached);
    assert!(!s.destroyed);
    assert!(s.is_inactive());
    assert_eq!(s.surface, Surface::Detached);
    assert!(s.pending_wake);

    // Duplicate detach is a no-op.
    assert!(run(&mut s, Event::DetachForConfigChange).is_empty());

    // Recreated Activity reclaims the parked runtime and pushes updated landscape/light/fontScale config.
    assert!(run(&mut s, Event::ReattachActivity).is_empty());
    assert!(!s.detached);
    assert!(!s.destroyed);
    assert!(!s.is_inactive());
    assert!(s.pending_wake);

    assert_eq!(run(&mut s, Event::TextScaleChanged(1.5)), [Effect::SetTextScale(1.5)]);
    assert_eq!(run(&mut s, Event::DarkModeChanged(false)), [Effect::SetDark(false)]);
    assert_eq!(
        run(
            &mut s,
            Event::InsetsChanged {
                safe_area_px: [0, 0, 48, 96],
                keyboard_px: 0,
                scale: 3.0,
            },
        ),
        [Effect::SetSafeArea([0.0, 0.0, 16.0, 32.0]), Effect::SetKeyboardInset(0.0)],
    );
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);

    let reattached = run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 2400,
            height_px: 1080,
            scale: 3.0,
            dark: false,
        },
    );
    assert_eq!(reattached[0], Effect::AttachSurface { viewport: (800.0, 360.0), scale: 3.0 });
    assert!(has(&reattached, Effect::SetDark(false)));
    assert!(has(&reattached, Effect::SetTextScale(1.5)));
    assert!(has(&reattached, Effect::SetSafeArea([0.0, 0.0, 16.0, 32.0])));
    assert!(has(&reattached, Effect::SetKeyboardInset(0.0)));
    assert!(has(&reattached, Effect::ScheduleFrame));
    assert!(!has(&reattached, Effect::Shutdown));

    // First frame after recreation draws and reconnects IME to the new RuneView.
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert_eq!(
        run(&mut s, frame_done(false, Some(editor))),
        [Effect::SetIme { editor: Some(editor), restart: true }],
    );
}

#[test]
fn detach_directly_from_active_surface_cleans_up_ime_focus_visibility_and_surface() {
    let editor = EditorConfig::default_multiline();
    let mut s = State::default();

    run(&mut s, Event::Started);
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
    let post_frame = run(&mut s, frame_done(true, Some(editor)));
    assert!(has(&post_frame, Effect::ScheduleFrame));
    assert_eq!(s.ime_editor, Some(editor));

    // Direct detach without prior Paused/SurfaceDestroyed/Stopped must still tear everything down cleanly.
    let effects = run(&mut s, Event::DetachForConfigChange);
    assert_eq!(
        effects,
        [
            Effect::CancelFrame,
            Effect::FinishComposition,
            Effect::SetIme { editor: None, restart: true },
            Effect::SetActive(false),
            Effect::SetVisible(false),
            Effect::DetachSurface,
            Effect::DetachHost,
        ],
    );
    assert!(s.detached);
    assert!(!s.destroyed);
    assert!(!s.started);
    assert!(!s.resumed);
    assert_eq!(s.surface, Surface::Detached);
    assert_eq!(s.ime_editor, None);
    assert!(s.pending_wake);
}

#[test]
fn real_destroy_from_active_and_from_detached_both_emit_shutdown() {
    // 1. Destroy from active state (normal finish/exit).
    let mut active = State::default();
    run(&mut active, Event::Started);
    run(&mut active, Event::Resumed);
    run(
        &mut active,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    let down = run(&mut active, Event::Destroy);
    assert_eq!(down, [Effect::CancelFrame, Effect::DetachSurface, Effect::Shutdown]);
    assert!(active.destroyed);
    assert!(!active.detached);
    assert!(active.is_inactive());
    assert!(run(&mut active, Event::ReattachActivity).is_empty());
    assert!(run(&mut active, Event::DetachForConfigChange).is_empty());

    // 2. Destroy from detached state (recreation abandoned or replaced by cold launch).
    let mut parked = State::default();
    run(&mut parked, Event::Started);
    run(&mut parked, Event::Resumed);
    run(
        &mut parked,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    run(&mut parked, Event::Paused);
    run(&mut parked, Event::SurfaceDestroyed);
    run(&mut parked, Event::Stopped);
    assert_eq!(run(&mut parked, Event::DetachForConfigChange), [Effect::DetachHost]);
    assert!(parked.detached && !parked.destroyed);

    assert_eq!(run(&mut parked, Event::Destroy), [Effect::Shutdown]);
    assert!(parked.destroyed);
    assert!(!parked.detached);
    assert!(parked.is_inactive());
    assert!(run(&mut parked, Event::ReattachActivity).is_empty());
    assert!(run(&mut parked, Event::Destroy).is_empty());
}

#[test]
fn stale_events_while_detached_are_ignored_and_background_wake_is_preserved() {
    let mut s = State::default();
    run(&mut s, Event::Started);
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
    run(&mut s, frame_done(false, None));

    run(&mut s, Event::Paused);
    run(&mut s, Event::SurfaceDestroyed);
    run(&mut s, Event::Stopped);
    assert_eq!(run(&mut s, Event::DetachForConfigChange), [Effect::DetachHost]);
    s.pending_wake = false;

    // Stale surface, lifecycle, config, back, frame, and touch callbacks while detached emit nothing.
    let stale_events = [
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: false,
        },
        Event::SurfaceChanged {
            width_px: 800,
            height_px: 600,
            scale: 2.0,
        },
        Event::SurfaceDestroyed,
        Event::Started,
        Event::Resumed,
        Event::Paused,
        Event::Stopped,
        Event::Frame,
        Event::BackPressed,
        Event::DarkModeChanged(false),
        Event::TextScaleChanged(2.0),
        Event::InsetsChanged {
            safe_area_px: [50, 0, 50, 0],
            keyboard_px: 200,
            scale: 2.0,
        },
        Event::Touch {
            action: ACTION_DOWN,
            flags: 0,
            pointer_id: 1,
            x_px: 100.0,
            y_px: 200.0,
            time_ms: 42,
            telemetry: RawAndroidTouchTelemetry {
                tool_type: 1,
                button_state: 0,
                pressure: 1.0,
                tilt_rad: 0.0,
                orientation_rad: 0.0,
                touch_major_px: 0.0,
                touch_minor_px: 0.0,
            },
        },
    ];
    for event in stale_events {
        assert!(run(&mut s, event).is_empty(), "stale event while detached must emit nothing");
    }
    assert!(s.detached);
    assert_eq!(s.surface, Surface::Detached);
    assert!(!s.started && !s.resumed);
    assert!(s.dark, "stale DarkModeChanged while detached must not mutate state");
    assert_eq!(s.text_scale, 1.0, "stale TextScaleChanged while detached must not mutate state");
    assert_eq!(s.safe_area, [0.0; 4]);

    // Background wakes while detached record pending_wake without scheduling a frame.
    assert!(run(&mut s, Event::Wake).is_empty());
    assert!(s.pending_wake);

    // Reattach + resume + surfaceCreated immediately schedules and draws a frame.
    assert!(run(&mut s, Event::ReattachActivity).is_empty());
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
    assert!(has(&created, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
}

#[test]
fn rapid_double_recreation_preserves_state_without_shutdown() {
    let mut s = State::default();
    run(&mut s, Event::Started);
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
    run(&mut s, frame_done(false, None));

    // 1st recreation detaches.
    run(&mut s, Event::Paused);
    run(&mut s, Event::SurfaceDestroyed);
    run(&mut s, Event::Stopped);
    assert_eq!(run(&mut s, Event::DetachForConfigChange), [Effect::DetachHost]);

    // 1st recreated Activity only reaches Started before a 2nd rapid config change hits!
    assert!(run(&mut s, Event::ReattachActivity).is_empty());
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    let second_detach = run(&mut s, Event::DetachForConfigChange);
    assert_eq!(second_detach, [Effect::SetVisible(false), Effect::DetachHost]);
    assert!(!has(&second_detach, Effect::Shutdown));
    assert!(s.detached && !s.destroyed);

    // 2nd recreated Activity immediately rotates a 3rd time before even reaching Started.
    assert!(run(&mut s, Event::ReattachActivity).is_empty());
    let third_detach = run(&mut s, Event::DetachForConfigChange);
    assert_eq!(third_detach, [Effect::DetachHost]);
    assert!(!has(&third_detach, Effect::Shutdown));

    // Final recreated Activity settles and draws cleanly.
    assert!(run(&mut s, Event::ReattachActivity).is_empty());
    assert_eq!(run(&mut s, Event::Started), [Effect::SetVisible(true)]);
    assert_eq!(run(&mut s, Event::Resumed), [Effect::SetActive(true)]);
    let created = run(
        &mut s,
        Event::SurfaceCreated {
            width_px: 2400,
            height_px: 1080,
            scale: 3.0,
            dark: false,
        },
    );
    assert_eq!(created[0], Effect::AttachSurface { viewport: (800.0, 360.0), scale: 3.0 });
    assert!(has(&created, Effect::ScheduleFrame));
    assert_eq!(run(&mut s, Event::Frame), [Effect::DrawFrame]);
    assert!(!s.destroyed && !s.detached);
}

#[test]
fn page_stack_preserves_pages_focus_state_and_refreshes_config_across_recreation() {
    drop(crate::windows::take_opened());

    #[derive(Default)]
    struct AppState {
        counter: usize,
        seen_counter: Rc<Cell<usize>>,
        seen_dark: Rc<Cell<bool>>,
        seen_scale: Rc<Cell<f32>>,
        seen_safe: Rc<Cell<[f32; 4]>>,
    }

    let init_calls = Rc::new(Cell::new(0usize));
    let seen_counter = Rc::new(Cell::new(0usize));
    let seen_dark = Rc::new(Cell::new(true));
    let seen_scale = Rc::new(Cell::new(1.0));
    let seen_safe = Rc::new(Cell::new([0.0; 4]));

    let init_calls_c = Rc::clone(&init_calls);
    let counter_c = Rc::clone(&seen_counter);
    let dark_c = Rc::clone(&seen_dark);
    let scale_c = Rc::clone(&seen_scale);
    let safe_c = Rc::clone(&seen_safe);

    let root_app = App::new(AppSpec::new(
        "Main",
        (360.0, 800.0),
        AppState::default,
        |s: &AppState, cx: &mut Cx<AppState>| -> El {
            s.seen_counter.set(s.counter);
            s.seen_dark.set(cx.system_dark());
            s.seen_scale.set(cx.system_text_scale());
            s.seen_safe.set(cx.safe_area());
            col().w_full().h_full().child(
                el().key("inc")
                    .role("button")
                    .focusable(true)
                    .size(120.0, 48.0)
                    .on_press(|st: &mut AppState| st.counter += 1),
            )
        },
    ))
    .init(move || {
        init_calls_c.set(init_calls_c.get() + 1);
        AppState {
            counter: 41,
            seen_counter: Rc::clone(&counter_c),
            seen_dark: Rc::clone(&dark_c),
            seen_scale: Rc::clone(&scale_c),
            seen_safe: Rc::clone(&safe_c),
        }
    });

    let mut machine = State::default();
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", root_app).into()]);

    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(
        &mut machine,
        &mut stack,
        Event::InsetsChanged {
            safe_area_px: [96, 0, 72, 0],
            keyboard_px: 0,
            scale: 3.0,
        },
    );
    drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated {
            width_px: 1080,
            height_px: 2400,
            scale: 3.0,
            dark: true,
        },
    );
    drive(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(0.0);
    drive(&mut machine, &mut stack, frame_done(false, None));

    // Tap button (focuses it and increments state) and open a secondary stacked page.
    assert!(stack.tap_top("inc"));
    assert!(stack.top_has_focus(), "tapped control holds focus before recreation");
    assert_eq!(init_calls.get(), 1);

    #[derive(Default)]
    struct SecState {
        seen_dark: Rc<Cell<bool>>,
        seen_scale: Rc<Cell<f32>>,
        seen_safe: Rc<Cell<[f32; 4]>>,
    }

    let sec_seen_dark = Rc::new(Cell::new(true));
    let sec_seen_scale = Rc::new(Cell::new(1.0));
    let sec_seen_safe = Rc::new(Cell::new([0.0; 4]));
    let sec_dark_c = Rc::clone(&sec_seen_dark);
    let sec_scale_c = Rc::clone(&sec_seen_scale);
    let sec_safe_c = Rc::clone(&sec_seen_safe);
    let secondary = App::new(AppSpec::new(
        "Details",
        (360.0, 800.0),
        SecState::default,
        |s: &SecState, cx: &mut Cx<SecState>| -> El {
            s.seen_dark.set(cx.system_dark());
            s.seen_scale.set(cx.system_text_scale());
            s.seen_safe.set(cx.safe_area());
            col().w_full().h_full().child(
                el().key("sec-btn")
                    .role("button")
                    .focusable(true)
                    .size(120.0, 48.0),
            )
        },
    ))
    .init(move || SecState {
        seen_dark: Rc::clone(&sec_dark_c),
        seen_scale: Rc::clone(&sec_scale_c),
        seen_safe: Rc::clone(&sec_safe_c),
    });
    let handle = open_window(WindowSpec::from_app("details", secondary));
    assert!(stack.pump());
    stack.step_top_frame(1.0 / 60.0);
    assert!(stack.tap_top("sec-btn"));
    assert_eq!(stack.top_key(), Some("details"));
    assert_eq!(stack.depth(), 2);
    assert!(stack.top_has_focus());

    // Simulate full Activity configuration-change recreation (portrait dark 1.0x -> landscape light 1.5x).
    drive(&mut machine, &mut stack, Event::Paused);
    drive(&mut machine, &mut stack, Event::SurfaceDestroyed);
    drive(&mut machine, &mut stack, Event::Stopped);
    let detach_effects = drive(&mut machine, &mut stack, Event::DetachForConfigChange);
    assert_eq!(detach_effects, [Effect::DetachHost]);

    drive(&mut machine, &mut stack, Event::ReattachActivity);
    drive(&mut machine, &mut stack, Event::TextScaleChanged(1.5));
    drive(&mut machine, &mut stack, Event::DarkModeChanged(false));
    drive(
        &mut machine,
        &mut stack,
        Event::InsetsChanged {
            safe_area_px: [0, 0, 48, 96],
            keyboard_px: 0,
            scale: 3.0,
        },
    );
    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(
        &mut machine,
        &mut stack,
        Event::SurfaceCreated {
            width_px: 2400,
            height_px: 1080,
            scale: 3.0,
            dark: false,
        },
    );
    drive(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(1.0 / 60.0);
    drive(&mut machine, &mut stack, frame_done(false, None));

    // AppSpec::init never re-ran; secondary page, focus, and updated config are all intact.
    assert_eq!(init_calls.get(), 1, "AppSpec::init must not re-run across config-change recreation");
    assert_eq!(stack.top_key(), Some("details"), "stacked page must survive recreation");
    assert_eq!(stack.depth(), 2);
    assert!(stack.top_has_focus(), "focused control must survive recreation");
    assert!(!sec_seen_dark.get(), "reattached runtime must observe updated dark mode");
    assert_eq!(sec_seen_scale.get(), 1.5, "reattached runtime must observe updated fontScale");
    assert_eq!(sec_seen_safe.get(), [0.0, 0.0, 16.0, 32.0], "reattached runtime must observe landscape safe area");
    assert_eq!(stack.top_runtime_core().unwrap().viewport(), (800.0, 360.0));

    // Closing the secondary page reveals the preserved root page with state and updated config intact.
    handle.close();
    assert!(stack.pump());
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_key(), Some("main"));
    assert_eq!(seen_counter.get(), 42, "mutated app state must survive recreation");
    assert!(stack.top_has_focus(), "root page focus must survive recreation");
    assert!(!seen_dark.get());
    assert_eq!(seen_scale.get(), 1.5);
    assert_eq!(seen_safe.get(), [0.0, 0.0, 16.0, 32.0]);
}

#[test]
fn kotlin_host_retains_runtime_on_config_change_and_destroys_on_real_exit() {
    let activity_src = include_str!("../../../android/src/main/java/dev/rune/RuneActivity.kt");
    let view_src = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let presence_src = include_str!("../../../android/src/main/java/dev/rune/RuneUserPresence.kt");

    assert!(
        activity_src.contains("override fun onRetainNonConfigurationInstance(): Any?"),
        "RuneActivity must retain the native host token via onRetainNonConfigurationInstance",
    );
    assert!(
        activity_src.contains("lastNonConfigurationInstance as? RetainedInstance"),
        "RuneActivity.onCreate must reclaim RetainedInstance from lastNonConfigurationInstance",
    );
    assert!(
        activity_src.contains("RuneView(this, nativeLibraryName(), hostToken)"),
        "RuneActivity.onCreate must pass hostToken into RuneView",
    );

    let destroy_start = activity_src
        .find("override fun onDestroy()")
        .expect("RuneActivity.onDestroy");
    let destroy_slice = &activity_src[destroy_start..];
    let config_branch = destroy_slice
        .find("if (isChangingConfigurations)")
        .expect("RuneActivity.onDestroy must check isChangingConfigurations");
    let else_branch = destroy_slice[config_branch..]
        .find("} else {")
        .expect("RuneActivity.onDestroy must have real-destroy else branch");
    let changing_slice = &destroy_slice[config_branch..config_branch + else_branch];
    let exit_slice = &destroy_slice[config_branch + else_branch..];
    assert!(
        changing_slice.contains("runeView.detachForConfigChange()")
            && !changing_slice.contains("runeView.onDestroy()"),
        "configuration-change destroy must detach instead of calling runeView.onDestroy()",
    );
    assert!(
        exit_slice.contains("runeView.onDestroy()"),
        "real exit destroy must still call runeView.onDestroy()",
    );

    assert!(
        view_src.contains("retainedHostToken: Long = 0L"),
        "RuneView constructor must accept an optional retainedHostToken with default 0L",
    );
    assert!(
        view_src.contains("fun detachForConfigChange(): Long"),
        "RuneView must expose detachForConfigChange(): Long",
    );
    assert!(
        view_src.contains("private external fun nativeDetachForConfigChange(): Long"),
        "RuneView must declare nativeDetachForConfigChange JNI bridge",
    );
    assert!(
        view_src.contains("private external fun nativeReattach(token: Long): Boolean"),
        "RuneView must declare nativeReattach JNI bridge",
    );
    assert!(
        view_src.contains("holder.removeCallback(this)")
            && view_src.contains("setOnApplyWindowInsetsListener(null)")
            && view_src.contains("mainHandler.removeCallbacksAndMessages(null)"),
        "RuneView teardown must release surface, inset, and handler references to avoid Activity leaks",
    );
    assert!(
        presence_src.contains("fun detachForConfigChange()")
            && presence_src.contains("fun takePendingCredentialId(): Long?")
            && presence_src.contains("fun restorePendingCredentialId(requestId: Long?)"),
        "RuneUserPresence must support config-change detach and pending credential ID transfer",
    );
}