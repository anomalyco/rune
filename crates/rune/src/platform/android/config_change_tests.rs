//! Host-side tests for Android Activity configuration-change runtime retention:
//! `DetachForConfigChange` -> `ReattachActivity` preserves runtime state without `Effect::Shutdown`,
//! refreshes display/config/insets/surface cleanly on reattach, handles direct active detach,
//! abandoned recreation (`Destroy` from detached state), rapid double-recreation, stale callbacks
//! while detached, preserved `PageStack` / `AppSpec::init` / focus / state, and Kotlin host wiring.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use crate::tok::type_;
use crate::{
    App, AppSpec, Cx, El, Key, KeyEvent, ScrollSpec, TextEdit, Tx, WindowSpec, col, el,
    open_window, text_input,
};

use super::super::editor::EditorConfig;
use super::super::stack::PageStack;
use super::super::touch::{ACTION_DOWN, RawAndroidTouch, RawAndroidTouchTelemetry};
use super::{Effect, Event, State, Surface, step};

fn run(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn has(effects: &[Effect], target: Effect) -> bool {
    effects.contains(&target)
}

fn frame_done(animating: bool, editor: Option<EditorConfig>) -> Event {
    Event::FrameDone {
        drew: true,
        animating,
        wake_after_secs: None,
        editor,
        ime_restart: false,
        field_tap: false,
    }
}

fn scroll_y_of(core: &crate::runtime::RuntimeCore, key: &str) -> f64 {
    let i = core.live_named(None, key).expect("live scroll viewport");
    let id = core.tree.node(i).id;
    core.semantic_view().scroll_state(id).map_or(0.0, |st| st.offset)
}

fn drive(machine: &mut State, stack: &mut PageStack, event: Event) -> Vec<Effect> {
    let effects = run(machine, event);
    for effect in &effects {
        match effect {
            Effect::AttachSurface { viewport, scale } | Effect::ResizeSurface { viewport, scale } => {
                stack.set_viewport(*viewport, *scale);
            }
            Effect::SetSafeArea(insets) => stack.set_safe_area(*insets),
            Effect::SetKeyboardInset(points) => stack.set_keyboard_inset(*points),
            Effect::SetDark(dark) => stack.set_dark(*dark),
            Effect::SetTextScale(scale) => stack.set_text_scale(*scale),
            Effect::SetLanguages(langs) => stack.set_languages(langs.clone()),
            Effect::SetHourCycle(cycle) => stack.set_hour_cycle(*cycle),
            Effect::SetVisible(visible) => stack.set_host_visible(*visible),
            Effect::SetActive(active) => stack.set_host_focused(*active),
            Effect::FinishComposition => {
                stack.finish_composition();
                #[cfg(target_os = "android")]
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
            Effect::BackgroundTick,
        ],
    );
    assert_eq!(run(&mut s, Event::SurfaceDestroyed), [Effect::DetachSurface]);
    assert_eq!(run(&mut s, Event::Stopped), [Effect::SetVisible(false), Effect::BackgroundTick]);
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
        Event::Touch(RawAndroidTouch {
            action: ACTION_DOWN,
            flags: 0,
            pointer_id: 1,
            x_px: 100.0,
            y_px: 200.0,
            time_ms: 42,
            time_ns: 42_000_000,
            telemetry: RawAndroidTouchTelemetry {
                tool_type: 1,
                button_state: 0,
                pressure: 1.0,
                tilt_rad: 0.0,
                orientation_rad: 0.0,
                touch_major_px: 0.0,
                touch_minor_px: 0.0,
            },
        }),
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
fn page_stack_preserves_pages_scroll_text_focus_and_refreshes_config_across_recreation() {
    drop(crate::windows::take_opened());

    struct AppState {
        counter: usize,
        note: TextEdit,
        seen_counter: Rc<Cell<usize>>,
        seen_note: Rc<RefCell<String>>,
        seen_dark: Rc<Cell<bool>>,
        seen_scale: Rc<Cell<f32>>,
        seen_safe: Rc<Cell<[f32; 4]>>,
        seen_langs: Rc<RefCell<Vec<String>>>,
    }
    impl Default for AppState {
        fn default() -> Self {
            Self {
                counter: 0,
                note: TextEdit::new(""),
                seen_counter: Rc::default(),
                seen_note: Rc::default(),
                seen_dark: Rc::default(),
                seen_scale: Rc::new(Cell::new(1.0)),
                seen_safe: Rc::default(),
                seen_langs: Rc::default(),
            }
        }
    }

    let init_calls = Rc::new(Cell::new(0usize));
    let seen_counter = Rc::new(Cell::new(0usize));
    let seen_note = Rc::new(RefCell::new(String::new()));
    let seen_dark = Rc::new(Cell::new(true));
    let seen_scale = Rc::new(Cell::new(1.0));
    let seen_safe = Rc::new(Cell::new([0.0; 4]));
    let seen_langs = Rc::new(RefCell::new(Vec::<String>::new()));

    let (init_c, counter_c, note_c) = (Rc::clone(&init_calls), Rc::clone(&seen_counter), Rc::clone(&seen_note));
    let (dark_c, scale_c, safe_c, langs_c) = (
        Rc::clone(&seen_dark), Rc::clone(&seen_scale), Rc::clone(&seen_safe), Rc::clone(&seen_langs),
    );

    let root_app = App::new(AppSpec::new(
        "Main",
        (360.0, 800.0),
        AppState::default,
        |s: &AppState, cx: &mut Cx<AppState>| -> El {
            s.seen_counter.set(s.counter);
            s.seen_note.borrow_mut().clone_from(&s.note.text);
            s.seen_dark.set(cx.system_dark());
            s.seen_scale.set(cx.system_text_scale());
            s.seen_safe.set(cx.safe_area());
            *s.seen_langs.borrow_mut() = cx.system_languages().to_vec();
            let rows = col().key("rows").w_full()
                .children((0..12).map(|i| el().key(format!("row-{i}")).w_full().h(60.0)));
            let scroller = col().key("scroller").size(300.0, 120.0).scroll(ScrollSpec::default()).child(rows);
            col().w_full().h_full()
                .child(
                    el().key("inc").role("button").focusable(true).size(120.0, 48.0).on_press(
                        |st: &mut AppState, tx: &mut Tx| {
                            st.counter += 1;
                            tx.scroll_to_instant("scroller", 0.0, 240.0);
                        },
                    ),
                )
                .child(
                    text_input(&s.note, type_::BODY)
                        .key("note")
                        .size(240.0, 44.0)
                        .on_edit(|st: &mut AppState| &mut st.note),
                )
                .child(scroller)
        },
    ))
    .init(move || {
        init_c.set(init_c.get() + 1);
        AppState {
            counter: 41,
            note: TextEdit::new(""),
            seen_counter: Rc::clone(&counter_c),
            seen_note: Rc::clone(&note_c),
            seen_dark: Rc::clone(&dark_c),
            seen_scale: Rc::clone(&scale_c),
            seen_safe: Rc::clone(&safe_c),
            seen_langs: Rc::clone(&langs_c),
        }
    });

    let mut machine = State::default();
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", root_app).into()]);

    drive(&mut machine, &mut stack, Event::LanguagesChanged(vec!["en-US".into()]));
    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(&mut machine, &mut stack, Event::InsetsChanged { safe_area_px: [96, 0, 72, 0], keyboard_px: 0, scale: 3.0 });
    drive(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    drive(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(0.0);
    drive(&mut machine, &mut stack, frame_done(false, None));

    // Tap button (increments state and scrolls list to y = 240), then edit the text input.
    assert!(stack.tap_top("inc"));
    stack.step_top_frame(1.0 / 60.0);
    let pre_scroll = scroll_y_of(stack.top_runtime_core().unwrap(), "scroller");
    assert!((pre_scroll - 240.0).abs() < 0.5, "scroll offset before recreation: {pre_scroll}");
    assert!(stack.tap_top("note"));
    stack.send_key_top(KeyEvent::from(Key::Text("H".into())));
    stack.send_key_top(KeyEvent::from(Key::Text("i".into())));
    assert_eq!(seen_note.borrow().as_str(), "Hi");
    assert!(stack.top_has_focus(), "edited text input holds focus before recreation");
    assert_eq!(seen_langs.borrow().as_slice(), ["en-US"]);
    assert_eq!(init_calls.get(), 1);

    #[derive(Default)]
    struct SecState {
        seen_dark: Rc<Cell<bool>>,
        seen_scale: Rc<Cell<f32>>,
        seen_safe: Rc<Cell<[f32; 4]>>,
        seen_langs: Rc<RefCell<Vec<String>>>,
    }
    let (sec_seen_dark, sec_seen_scale, sec_seen_safe, sec_seen_langs) = (
        Rc::new(Cell::new(true)), Rc::new(Cell::new(1.0)), Rc::new(Cell::new([0.0; 4])), Rc::new(RefCell::new(Vec::<String>::new())),
    );
    let (sd, ss, sf, sl) = (
        Rc::clone(&sec_seen_dark), Rc::clone(&sec_seen_scale), Rc::clone(&sec_seen_safe), Rc::clone(&sec_seen_langs),
    );
    let secondary = App::new(AppSpec::new(
        "Details",
        (360.0, 800.0),
        SecState::default,
        |s: &SecState, cx: &mut Cx<SecState>| -> El {
            s.seen_dark.set(cx.system_dark());
            s.seen_scale.set(cx.system_text_scale());
            s.seen_safe.set(cx.safe_area());
            *s.seen_langs.borrow_mut() = cx.system_languages().to_vec();
            col().w_full().h_full().child(el().key("sec-btn").role("button").focusable(true).size(120.0, 48.0))
        },
    ))
    .init(move || SecState {
        seen_dark: Rc::clone(&sd),
        seen_scale: Rc::clone(&ss),
        seen_safe: Rc::clone(&sf),
        seen_langs: Rc::clone(&sl),
    });
    let handle = open_window(WindowSpec::from_app("details", secondary));
    assert!(stack.pump());
    stack.step_top_frame(1.0 / 60.0);
    assert!(stack.tap_top("sec-btn"));
    assert_eq!(stack.top_key(), Some("details"));
    assert_eq!(stack.depth(), 2);

    // Simulate full Activity config-change recreation (portrait dark 1.0x en-US -> landscape light 1.5x de-AT,en-US).
    drive(&mut machine, &mut stack, Event::Paused);
    drive(&mut machine, &mut stack, Event::SurfaceDestroyed);
    drive(&mut machine, &mut stack, Event::Stopped);
    assert_eq!(drive(&mut machine, &mut stack, Event::DetachForConfigChange), [Effect::DetachHost]);

    drive(&mut machine, &mut stack, Event::ReattachActivity);
    drive(&mut machine, &mut stack, Event::LanguagesChanged(vec!["de-AT".into(), "en-US".into()]));
    drive(&mut machine, &mut stack, Event::TextScaleChanged(1.5));
    drive(&mut machine, &mut stack, Event::DarkModeChanged(false));
    drive(&mut machine, &mut stack, Event::InsetsChanged { safe_area_px: [0, 0, 48, 96], keyboard_px: 0, scale: 3.0 });
    drive(&mut machine, &mut stack, Event::Started);
    drive(&mut machine, &mut stack, Event::Resumed);
    drive(&mut machine, &mut stack, Event::SurfaceCreated { width_px: 2400, height_px: 1080, scale: 3.0, dark: false });
    drive(&mut machine, &mut stack, Event::Frame);
    stack.step_top_frame(1.0 / 60.0);
    drive(&mut machine, &mut stack, frame_done(false, None));

    assert_eq!(init_calls.get(), 1, "AppSpec::init must not re-run across config-change recreation");
    assert_eq!(stack.top_key(), Some("details"), "stacked page must survive recreation");
    assert_eq!(stack.depth(), 2);
    assert!(stack.top_has_focus(), "focused control must survive recreation");
    assert!(!sec_seen_dark.get());
    assert_eq!(sec_seen_scale.get(), 1.5);
    assert_eq!(sec_seen_safe.get(), [0.0, 0.0, 16.0, 32.0]);
    assert_eq!(sec_seen_langs.borrow().as_slice(), ["de-AT", "en-US"]);
    assert_eq!(stack.top_runtime_core().unwrap().viewport(), (800.0, 360.0));

    // Closing the secondary page reveals the preserved root page with state, scroll, text input, focus, and locales intact.
    handle.close();
    assert!(stack.pump());
    stack.step_top_frame(1.0 / 60.0);
    assert_eq!(stack.top_key(), Some("main"));
    assert_eq!(seen_counter.get(), 42, "mutated app state must survive recreation");
    assert_eq!(seen_note.borrow().as_str(), "Hi", "edited text input must survive recreation");
    let post_scroll = scroll_y_of(stack.top_runtime_core().unwrap(), "scroller");
    assert!((post_scroll - 240.0).abs() < 0.5, "scroll offset must survive recreation: {post_scroll}");
    assert!(stack.top_has_focus(), "root page text-input focus must survive recreation");
    assert_eq!(seen_langs.borrow().as_slice(), ["de-AT", "en-US"]);
    assert!(!seen_dark.get());
    assert_eq!(seen_scale.get(), 1.5);
    assert_eq!(seen_safe.get(), [0.0, 0.0, 16.0, 32.0]);

    // Continued typing after recreation appends directly to the preserved text buffer.
    stack.send_key_top(KeyEvent::from(Key::Text("!".into())));
    assert_eq!(seen_note.borrow().as_str(), "Hi!");
}

#[test]
fn abandoned_parked_token_cleanup_and_android_locale_sync() {
    // Android LocaleManager + Configuration.locales storage parses, deduplicates, and updates live.
    {
        let _guard = crate::platform::languages::ANDROID_LANGUAGES_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let parsed = crate::platform::languages::set_android_languages_from_tags(" de-AT , , en-US , de-AT ");
        assert_eq!(parsed, ["de-AT", "en-US"]);
        assert_eq!(crate::platform::languages::android_languages(), Some(vec!["de-AT".into(), "en-US".into()]));
        assert_eq!(rune_core::languages::android_languages(), Some(vec!["de-AT".into(), "en-US".into()]));
        let next = crate::platform::languages::set_android_languages_from_tags("ja-JP,en-US");
        assert_eq!(next, ["ja-JP", "en-US"]);
        assert_eq!(crate::platform::languages::android_languages(), Some(vec!["ja-JP".into(), "en-US".into()]));
        crate::platform::languages::clear_android_languages();
    }

    // Active host updates locales and schedules repaint; duplicate tags stay idle; stale detached tags ignored.
    let mut s = State::default();
    run(&mut s, Event::Started);
    run(&mut s, Event::Resumed);
    run(&mut s, Event::SurfaceCreated { width_px: 1080, height_px: 2400, scale: 3.0, dark: true });
    run(&mut s, Event::Frame);
    run(&mut s, frame_done(false, None));
    let lang_fx = run(&mut s, Event::LanguagesChanged(vec!["fr-FR".into(), "en-US".into(), "fr-FR".into()]));
    assert_eq!(lang_fx, [Effect::SetLanguages(vec!["fr-FR".into(), "en-US".into()]), Effect::ScheduleFrame]);
    assert!(run(&mut s, Event::LanguagesChanged(vec!["fr-FR".into(), "en-US".into()])).is_empty());

    // Detaching allocates a non-zero token; wrong tokens are no-ops; matching token shuts down parked host.
    assert_eq!(run(&mut s, Event::DetachForConfigChange).last(), Some(&Effect::DetachHost));
    let token = s.retain_token;
    assert_ne!(token, 0);
    assert!(run(&mut s, Event::LanguagesChanged(vec!["es-ES".into()])).is_empty());
    assert_eq!(s.languages, Some(vec!["fr-FR".into(), "en-US".into()]));
    assert!(run(&mut s, Event::DestroyParked(0)).is_empty());
    assert!(run(&mut s, Event::DestroyParked(token.wrapping_add(1))).is_empty());
    assert!(s.detached && !s.destroyed && s.retain_token == token);
    assert_eq!(run(&mut s, Event::DestroyParked(token)), [Effect::Shutdown]);
    assert!(s.destroyed && !s.detached && s.retain_token == 0);
    assert!(run(&mut s, Event::DestroyParked(token)).is_empty());

    // Claiming a token via ReattachActivity makes any later DestroyParked(token) a safe no-op.
    let mut live = State::default();
    run(&mut live, Event::Started);
    run(&mut live, Event::DetachForConfigChange);
    let claimed = live.retain_token;
    assert_ne!(claimed, 0);
    assert!(run(&mut live, Event::ReattachActivity).is_empty());
    assert_eq!(live.retain_token, 0);
    assert!(run(&mut live, Event::DestroyParked(claimed)).is_empty());
    assert!(!live.destroyed && !live.detached);
    run(&mut live, Event::DetachForConfigChange);
    assert_ne!(live.retain_token, claimed);
    assert!(run(&mut live, Event::DestroyParked(claimed)).is_empty());
    assert!(live.detached && !live.destroyed);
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
        view_src.contains("private external fun nativeReattach(token: Long): Boolean")
            && view_src.contains("private external fun nativeDestroyParked(token: Long): Boolean")
            && view_src.contains("private external fun nativeSetLocales(languageTags: String)"),
        "RuneView must declare nativeReattach, nativeDestroyParked, and nativeSetLocales JNI bridges",
    );
    assert!(
        activity_src.contains("RuneView.resolveLocaleTags(this, config)")
            && activity_src.contains("runeView.onLocalesChanged(locales)")
            && activity_src.contains("RuneView.destroyParkedHost(abandonedToken)")
            && view_src.contains("LocaleManager::class.java")
            && view_src.contains("lm.applicationLocales.toLanguageTags()")
            && view_src.contains("Build.VERSION.SDK_INT < 33")
            && view_src.contains("config.locales.toLanguageTags()")
            && view_src.contains("mergeLocaleTags(applicationLocaleTags(context), config.locales.toLanguageTags())")
            && view_src.contains("tag.lowercase(Locale.ROOT)")
            && view_src.contains("nativeInit(initialLocales)")
            && view_src.contains("scheduleParkedHostWatchdog(token)")
            && view_src.contains("cancelParkedHostWatchdog("),
        "RuneActivity and RuneView must sync API 33+ LocaleManager + Configuration.locales and clean up abandoned parked hosts",
    );
    assert!(
        view_src.contains("holder.removeCallback(this)")
            && view_src.contains("setOnApplyWindowInsetsListener(null)")
            && view_src.contains("removeCallbacks(showSoftInputRunnable)")
            && view_src.contains("mainHandler.removeCallbacksAndMessages(null)"),
        "RuneView teardown must release surface, inset, IME runnable, and handler references",
    );
    let view_destroy_start = view_src.find("fun onDestroy()").expect("RuneView.onDestroy");
    let view_destroy_end = view_src[view_destroy_start..]
        .find("private external fun nativeInit(languageTags: String)")
        .expect("RuneView.onDestroy end");
    let view_destroy_slice = &view_src[view_destroy_start..view_destroy_start + view_destroy_end];
    assert!(
        !view_src.contains("cancelParkedHostWatchdog()")
            && view_src.contains("private fun cancelParkedHostWatchdog(token: Long)")
            && view_src.contains("if (token == 0L || parkedWatchdogToken != token) return")
            && view_src.contains("if (retainedHostToken != 0L && nativeReattach(retainedHostToken))")
            && view_src.contains("cancelParkedHostWatchdog(retainedHostToken)")
            && view_destroy_slice.contains("parkedHostToken")
            && view_destroy_slice.contains("cancelParkedHostWatchdog(token)")
            && !view_destroy_slice.contains("clearParkedHostWatchdog()"),
        "RuneView must cancel the parked-host watchdog only for a matching non-zero token",
    );
    assert!(
        presence_src.contains("fun detachForConfigChange()")
            && presence_src.contains("fun takePendingCredentialId(): Long?")
            && presence_src.contains("fun restorePendingCredentialId(requestId: Long?)"),
        "RuneUserPresence must support config-change detach and pending credential ID transfer",
    );
}