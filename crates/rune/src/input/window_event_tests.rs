//! Deterministic unit tests for host-neutral [`App::on_window_event`], [`WindowEvent`],
//! [`Tx::drag_window`], and [`Tx::set_cursor`].

use std::sync::Arc;

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::{
    DeviceId, ElementState, Ime as WIme, Modifiers, MouseButton, MouseScrollDelta,
    MouseScrollSource, Touch,
    TouchPhase as WTouchPhase, WindowEvent as WEvent,
};
use winit::keyboard::ModifiersState;

use super::*;
use crate::window::{TypedWindowApp, WindowApp};
use crate::{
    App, AppSpec, Cursor, Cx, El, Env, GesturePhase, Ime, Mods, PhysicalKeyCode, PointerButton,
    ResizeEdge, Runtime, SharedWindowSpec, TitlebarAction, TouchPhase, Tx, WheelDelta, WindowSpec,
    el,
};

fn noop_waker() -> crate::runtime::Waker {
    Arc::new(|| {})
}

fn dummy_device() -> DeviceId {
    DeviceId::dummy()
}

fn sample_key_event(code: PhysicalKeyCode, pressed: bool, repeat: bool) -> WindowEvent {
    WindowEvent::Key(RawKeyEvent::from_parts(
        PhysicalKey::Code(code),
        LogicalKey::Character("a".to_owned()),
        Some(LogicalKey::Character("a".to_owned())),
        KeyLocation::Standard,
        pressed,
        repeat,
        pressed.then(|| "a".to_owned()),
        Mods { ctrl: true, ..Mods::default() },
        Mods::default(),
    ))
}

#[test]
fn consumable_vs_lifecycle_event_classification() {
    let consumable = [
        sample_key_event(PhysicalKeyCode::KeyA, true, false),
        WindowEvent::Ime(Ime::Commit("日".to_owned())),
        WindowEvent::PointerMoved {
            x: 10.0,
            y: 20.0,
            physical_x: 20.0,
            physical_y: 40.0,
            mods: Mods::default(),
        },
        WindowEvent::PointerEntered { mods: Mods::default() },
        WindowEvent::PointerLeft { mods: Mods::default() },
        WindowEvent::PointerButton {
            button: PointerButton::Primary,
            pressed: true,
            position: Some((10.0, 20.0)),
            mods: Mods::default(),
        },
        WindowEvent::Wheel {
            delta: WheelDelta::Lines { dx: -1.5, dy: 2.0 },
            phase: GesturePhase::Moved,
            mods: Mods::default(),
        },
        WindowEvent::Touch {
            id: 7,
            phase: TouchPhase::Started,
            x: 5.0,
            y: 6.0,
            physical_x: 10.0,
            physical_y: 12.0,
        },
        WindowEvent::PinchGesture { delta: 0.25, phase: GesturePhase::Moved, mods: Mods::default() },
        WindowEvent::RotationGesture { delta: 15.0, phase: GesturePhase::Moved, mods: Mods::default() },
        WindowEvent::DoubleTapGesture { mods: Mods::default() },
    ];
    for ev in &consumable {
        assert!(ev.is_consumable(), "{ev:?} must be consumable");
        assert!(should_suppress_default(ev, true), "{ev:?} consumed=true must suppress default");
        assert!(!should_suppress_default(ev, false), "{ev:?} consumed=false must pass through");
    }

    let lifecycle = [
        WindowEvent::Focused(true),
        WindowEvent::Focused(false),
        WindowEvent::ModifiersChanged(Mods { shift: true, ..Mods::default() }),
        WindowEvent::Resized { width: 1280, height: 720 },
        WindowEvent::Moved { x: 100, y: 200 },
        WindowEvent::ScaleFactorChanged { scale_factor: 2.0 },
        WindowEvent::ScreenChanged,
        WindowEvent::Occluded(true),
        WindowEvent::CloseRequested,
    ];
    for ev in &lifecycle {
        assert!(!ev.is_consumable(), "{ev:?} must always continue to Rune");
        assert!(
            !should_suppress_default(ev, true),
            "{ev:?} must never suppress default even when hook returns true"
        );
        assert!(!should_suppress_default(ev, false));
    }
}

#[test]
fn from_winit_translates_pointer_wheel_touch_gestures_ime_and_lifecycle() {
    let device_id = dummy_device();
    let mods = ModifiersState::SHIFT | ModifiersState::CONTROL;
    let expected_mods = crate::window::map_mods(mods);

    let moved = from_winit(
        &WEvent::CursorMoved { device_id, position: PhysicalPosition::new(240.0, 120.0), time: None },
        mods,
        2.0,
        None,
    );
    assert_eq!(
        moved,
        Some(WindowEvent::PointerMoved {
            x: 120.0,
            y: 60.0,
            physical_x: 240.0,
            physical_y: 120.0,
            mods: expected_mods,
        })
    );

    // Invalid scales fall back to 1.0 without producing NaN/inf.
    for bad in [0.0, -2.0, f64::NAN, f64::INFINITY] {
        assert_eq!(sanitize_scale(bad), 1.0);
        let ev = from_winit(
            &WEvent::CursorMoved { device_id, position: PhysicalPosition::new(42.0, 18.0), time: None },
            ModifiersState::empty(),
            bad,
            None,
        );
        assert_eq!(
            ev,
            Some(WindowEvent::PointerMoved {
                x: 42.0,
                y: 18.0,
                physical_x: 42.0,
                physical_y: 18.0,
                mods: Mods::default(),
            })
        );
    }

    // Simultaneous / chorded buttons across primary, secondary, middle, back, forward, other.
    let buttons = [
        (MouseButton::Left, PointerButton::Primary, ElementState::Pressed, true),
        (MouseButton::Right, PointerButton::Secondary, ElementState::Pressed, true),
        (MouseButton::Middle, PointerButton::Middle, ElementState::Pressed, true),
        (MouseButton::Back, PointerButton::Back, ElementState::Released, false),
        (MouseButton::Forward, PointerButton::Forward, ElementState::Pressed, true),
        (MouseButton::Other(9), PointerButton::Other(9), ElementState::Released, false),
    ];
    for (w_btn, r_btn, state, pressed) in buttons {
        let ev = from_winit(
            &WEvent::MouseInput { device_id, state, button: w_btn, time: None },
            mods,
            2.0,
            Some((120.0, 60.0)),
        );
        assert_eq!(
            ev,
            Some(WindowEvent::PointerButton {
                button: r_btn,
                pressed,
                position: Some((120.0, 60.0)),
                mods: expected_mods,
            })
        );
    }

    // Raw wheel line deltas preserve BOTH horizontal and vertical notches.
    let line_wheel = from_winit(
        &WEvent::MouseWheel {
            device_id,
            delta: MouseScrollDelta::LineDelta(-2.5, 3.0),
            phase: WTouchPhase::Moved,
            source: MouseScrollSource::Unknown,
            inverted: None,
            momentum: None,
            may_begin: None,
            momentum_follows: None,
            time: None,
        },
        mods,
        2.0,
        None,
    );
    assert_eq!(
        line_wheel,
        Some(WindowEvent::Wheel {
            delta: WheelDelta::Lines { dx: -2.5, dy: 3.0 },
            phase: GesturePhase::Moved,
            mods: expected_mods,
        })
    );

    let pixel_wheel = from_winit(
        &WEvent::MouseWheel {
            device_id,
            delta: MouseScrollDelta::PixelDelta(PhysicalPosition::new(30.0, -50.0)),
            phase: WTouchPhase::Started,
            source: MouseScrollSource::Unknown,
            inverted: None,
            momentum: None,
            may_begin: None,
            momentum_follows: None,
            time: None,
        },
        ModifiersState::empty(),
        2.0,
        None,
    );
    assert_eq!(
        pixel_wheel,
        Some(WindowEvent::Wheel {
            delta: WheelDelta::Points { dx: 15.0, dy: -25.0 },
            phase: GesturePhase::Began,
            mods: Mods::default(),
        })
    );

    let touch = from_winit(
        &WEvent::Touch(Touch {
            device_id,
            phase: WTouchPhase::Ended,
            location: PhysicalPosition::new(80.0, 100.0),
            force: None,
            id: 42,
        }),
        ModifiersState::empty(),
        2.0,
        None,
    );
    assert_eq!(
        touch,
        Some(WindowEvent::Touch {
            id: 42,
            phase: TouchPhase::Ended,
            x: 40.0,
            y: 50.0,
            physical_x: 80.0,
            physical_y: 100.0,
        })
    );

    assert_eq!(
        from_winit(
            &WEvent::PinchGesture { device_id, delta: 0.5, phase: WTouchPhase::Moved },
            ModifiersState::empty(),
            1.0,
            None,
        ),
        Some(WindowEvent::PinchGesture {
            delta: 0.5,
            phase: GesturePhase::Moved,
            mods: Mods::default(),
        })
    );
    assert_eq!(
        from_winit(
            &WEvent::RotationGesture { device_id, delta: -12.0, phase: WTouchPhase::Cancelled },
            ModifiersState::empty(),
            1.0,
            None,
        ),
        Some(WindowEvent::RotationGesture {
            delta: -12.0,
            phase: GesturePhase::Ended,
            mods: Mods::default(),
        })
    );
    assert_eq!(
        from_winit(&WEvent::DoubleTapGesture { device_id }, mods, 1.0, None),
        Some(WindowEvent::DoubleTapGesture { mods: expected_mods })
    );
    assert_eq!(
        from_winit(&WEvent::Ime(WIme::Preedit("か".to_owned(), Some((0, 3)))), mods, 1.0, None),
        Some(WindowEvent::Ime(Ime::Preedit("か".to_owned(), Some((0, 3)), Vec::new())))
    );
    assert_eq!(
        from_winit(&WEvent::Ime(WIme::Commit("漢".to_owned())), mods, 1.0, None),
        Some(WindowEvent::Ime(Ime::Commit("漢".to_owned())))
    );
    assert_eq!(from_winit(&WEvent::Ime(WIme::Enabled), mods, 1.0, None), Some(WindowEvent::Ime(Ime::Enabled)));
    assert_eq!(from_winit(&WEvent::Ime(WIme::Disabled), mods, 1.0, None), Some(WindowEvent::Ime(Ime::Disabled)));

    assert_eq!(from_winit(&WEvent::Focused(true), mods, 1.0, None), Some(WindowEvent::Focused(true)));
    assert_eq!(
        from_winit(&WEvent::ModifiersChanged(Modifiers::from(mods)), ModifiersState::empty(), 1.0, None),
        Some(WindowEvent::ModifiersChanged(expected_mods))
    );
    assert_eq!(
        from_winit(&WEvent::Resized(PhysicalSize::new(1920, 1080)), mods, 1.0, None),
        Some(WindowEvent::Resized { width: 1920, height: 1080 })
    );
    assert_eq!(
        from_winit(&WEvent::Moved(PhysicalPosition::new(-10, 50)), mods, 1.0, None),
        Some(WindowEvent::Moved { x: -10, y: 50 })
    );
    assert_eq!(from_winit(&WEvent::ScreenChanged, mods, 1.0, None), Some(WindowEvent::ScreenChanged));
    assert_eq!(from_winit(&WEvent::Occluded(true), mods, 1.0, None), Some(WindowEvent::Occluded(true)));
    assert_eq!(from_winit(&WEvent::CloseRequested, mods, 1.0, None), Some(WindowEvent::CloseRequested));

    // Events owned by Rune return None.
    assert_eq!(from_winit(&WEvent::RedrawRequested, mods, 1.0, None), None);
    assert_eq!(from_winit(&WEvent::Destroyed, mods, 1.0, None), None);
    assert_eq!(from_winit(&WEvent::HoveredFileCancelled, mods, 1.0, None), None);
}

#[test]
fn physical_and_logical_key_mappers_preserve_unidentified_dead_and_named_keys() {
    use winit::keyboard::{Key as WKey, KeyLocation as WLoc, NamedKey, NativeKey, NativeKeyCode as WNative, PhysicalKey as WPhys};

    assert_eq!(map_physical_key(WPhys::Code(PhysicalKeyCode::NumpadEnter)), PhysicalKey::Code(PhysicalKeyCode::NumpadEnter));
    assert_eq!(map_physical_key(WPhys::Unidentified(WNative::Xkb(248))), PhysicalKey::Unidentified(NativeKeyCode::Xkb(248)));
    assert_eq!(map_physical_key(WPhys::Unidentified(WNative::Windows(0x73))), PhysicalKey::Unidentified(NativeKeyCode::Windows(0x73)));
    assert_eq!(map_physical_key(WPhys::Unidentified(WNative::MacOS(0x66))), PhysicalKey::Unidentified(NativeKeyCode::MacOS(0x66)));
    assert_eq!(map_physical_key(WPhys::Unidentified(WNative::Android(131))), PhysicalKey::Unidentified(NativeKeyCode::Android(131)));
    assert_eq!(map_physical_key(WPhys::Unidentified(WNative::Unidentified)), PhysicalKey::Unidentified(NativeKeyCode::Unidentified));

    assert_eq!(map_logical_key(&WKey::Named(NamedKey::Control)), LogicalKey::Named("Control".to_owned()));
    assert_eq!(map_logical_key(&WKey::Named(NamedKey::ArrowLeft)), LogicalKey::Named("ArrowLeft".to_owned()));
    assert_eq!(map_logical_key(&WKey::Named(NamedKey::AltGraph)), LogicalKey::Named("AltGraph".to_owned()));
    assert_eq!(map_logical_key(&WKey::Named(NamedKey::Space)), LogicalKey::Named("Space".to_owned()));
    assert_eq!(map_logical_key(&WKey::Character("é".into())), LogicalKey::Character("é".to_owned()));
    assert_eq!(map_logical_key(&WKey::Dead(Some('^'))), LogicalKey::Dead(Some('^')));
    assert_eq!(map_logical_key(&WKey::Dead(None)), LogicalKey::Dead(None));
    assert_eq!(map_logical_key(&WKey::Unidentified(NativeKey::Xkb(0x1008_ff02))), LogicalKey::Unidentified(NativeKeyCode::Xkb(0x1008_ff02)));
    assert_eq!(map_logical_key(&WKey::Unidentified(NativeKey::Web("CustomKey".into()))), LogicalKey::Web("CustomKey".to_owned()));

    assert_eq!(map_key_location(WLoc::Standard), KeyLocation::Standard);
    assert_eq!(map_key_location(WLoc::Left), KeyLocation::Left);
    assert_eq!(map_key_location(WLoc::Right), KeyLocation::Right);
    assert_eq!(map_key_location(WLoc::Numpad), KeyLocation::Numpad);
}

#[test]
fn unregistered_hook_has_zero_overhead_and_leaves_runtime_clean() {
    #[derive(Default)]
    struct State {
        builds: usize,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        el()
    }

    let app = App::new(AppSpec::new("Unregistered", (320.0, 200.0), State::default, view));
    assert!(app.on_window_event.is_none());
    let mut typed = TypedWindowApp::from_app(app, noop_waker());
    assert!(!typed.has_window_event());

    // Build once so runtime starts settled (idle view is not animating).
    typed.rt.with_driver(&mut |core, driver| {
        assert!(!core.frame(driver, 0.0));
    });
    assert!(!typed.rt.core().stale());

    let ev = sample_key_event(PhysicalKeyCode::KeyA, true, false);
    let outcome = typed.run_on_window_event(&ev);
    assert_eq!(outcome, WindowEventOutcome::default());
    assert!(!typed.rt.core().stale());
    typed.rt.with_state_mut(|s| assert_eq!(s.builds, 0));
}

#[test]
fn consume_vs_live_only_vs_passthrough_and_ui_ordering() {
    #[derive(Default)]
    struct State {
        modal_open: bool,
        log: Vec<&'static str>,
        builds: std::cell::Cell<usize>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.builds.set(s.builds.get() + 1);
        el().size(200.0, 200.0).on_press(|s: &mut State| s.log.push("ui:press"))
    }

    let app = App::new(AppSpec::new("Term", (200.0, 200.0), State::default, view))
        .on_window_event(|s, ev, tx| match ev {
            WindowEvent::Key(k) if k.pressed && !s.modal_open && k.repeat => {
                s.log.push("hook:key_live");
                tx.live_only();
                true
            }
            WindowEvent::Key(k) if k.pressed && !s.modal_open => {
                s.log.push("hook:key_dirty");
                true
            }
            WindowEvent::PointerButton { pressed: true, .. } if !s.modal_open => {
                s.log.push("hook:btn_consume");
                true
            }
            WindowEvent::PointerButton { pressed: true, .. } => {
                s.log.push("hook:btn_pass");
                false
            }
            WindowEvent::Focused(true) => {
                s.log.push("hook:focus_observe");
                true // Must still NOT suppress Rune's focus handling.
            }
            _ => false,
        });

    let mut typed = TypedWindowApp::from_app(app, noop_waker());
    assert!(typed.has_window_event());
    typed.rt.with_driver(&mut |core, driver| { core.frame(driver, 0.0); });
    let builds0 = typed.rt.with_state_mut(|s| s.builds.get());

    // 1. Consuming with tx.live_only() requests redraw WITHOUT rebuilding the view.
    let rep_key = sample_key_event(PhysicalKeyCode::KeyA, true, true);
    let out = typed.run_on_window_event(&rep_key);
    assert!(out.consumed && out.redraw && !out.sync_host);
    assert!(should_suppress_default(&rep_key, out.consumed));
    typed.rt.with_driver(&mut |core, driver| { core.frame(driver, 1.0 / 60.0); });
    assert_eq!(typed.rt.with_state_mut(|s| s.builds.get()), builds0, "live_only must skip view rebuild");

    // 2. Consuming without tx.live_only() marks dirty and rebuilds the view.
    let key = sample_key_event(PhysicalKeyCode::KeyA, true, false);
    let out = typed.run_on_window_event(&key);
    assert!(out.consumed && out.redraw);
    assert!(should_suppress_default(&key, out.consumed));
    typed.rt.with_driver(&mut |core, driver| { core.frame(driver, 2.0 / 60.0); });
    assert_eq!(typed.rt.with_state_mut(|s| s.builds.get()), builds0 + 1);

    // 3. When modal is closed, hook consumes pointer press so Rune UI never sees it.
    let press = WindowEvent::PointerButton {
        button: PointerButton::Primary,
        pressed: true,
        position: Some((50.0, 50.0)),
        mods: Mods::default(),
    };
    let out = typed.run_on_window_event(&press);
    assert!(should_suppress_default(&press, out.consumed));

    // 4. When modal is open, hook returns false -> passes through to Rune UI after hook ran.
    typed.rt.with_state_mut(|s| s.modal_open = true);
    let out = typed.run_on_window_event(&press);
    assert!(!out.consumed && !out.redraw);
    assert!(!should_suppress_default(&press, out.consumed));
    typed.rt.with_driver(&mut |core, driver| {
        core.pointer_down(driver, 50.0, 50.0);
        core.pointer_up(driver, 50.0, 50.0);
        core.frame(driver, 3.0 / 60.0);
    });

    // 5. Lifecycle event returning true never suppresses default Rune handling.
    let focus = WindowEvent::Focused(true);
    let out = typed.run_on_window_event(&focus);
    assert!(out.consumed);
    assert!(!should_suppress_default(&focus, out.consumed));

    typed.rt.with_state_mut(|s| {
        assert_eq!(
            s.log,
            vec!["hook:key_live", "hook:key_dirty", "hook:btn_consume", "hook:btn_pass", "ui:press", "hook:focus_observe"]
        );
    });
}

#[test]
fn tx_drag_window_and_drag_resize_window_latch_synchronously() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().size(120.0, 40.0).on_press(|_: &mut (), tx: &mut Tx| tx.drag_window())
    }

    // Via on_window_event hook (synchronous press path).
    let app = App::new(AppSpec::new("Drag", (200.0, 200.0), || (), view))
        .on_window_event(|_, ev, tx| match ev {
            WindowEvent::PointerButton { button: PointerButton::Primary, pressed: true, .. } => {
                tx.drag_window();
                tx.live_only();
                true
            }
            WindowEvent::PointerButton { button: PointerButton::Secondary, pressed: true, .. } => {
                tx.resize_window((640.0, 480.0));
                tx.drag_resize_window(ResizeEdge::SouthEast);
                true
            }
            _ => false,
        });
    let mut typed = TypedWindowApp::from_app(app, noop_waker());

    let left_down = WindowEvent::PointerButton {
        button: PointerButton::Primary,
        pressed: true,
        position: Some((40.0, 12.0)),
        mods: Mods::default(),
    };
    let out = typed.run_on_window_event(&left_down);
    assert!(out.consumed && out.sync_host);
    assert_eq!(typed.rt_mut().take_titlebar_action(), Some(TitlebarAction::Drag));
    assert_eq!(typed.rt_mut().take_titlebar_action(), None, "drag_window is one-shot");

    // take_window_resize_drag takes only resize_drag and preserves concurrent resize_window size.
    let right_down = WindowEvent::PointerButton {
        button: PointerButton::Secondary,
        pressed: true,
        position: Some((195.0, 195.0)),
        mods: Mods::default(),
    };
    let out = typed.run_on_window_event(&right_down);
    assert!(out.consumed && out.sync_host);
    assert_eq!(typed.rt_mut().take_window_resize_drag(), Some(ResizeEdge::SouthEast));
    assert_eq!(typed.rt_mut().take_window_resize_drag(), None);
    let remaining = typed.rt_mut().host.window_frame.take().expect("size request preserved");
    assert_eq!(remaining.size, Some((640.0, 480.0)));
    assert_eq!(remaining.resize_drag, None);

    // Via ordinary El::on_press_tx handler.
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.take_titlebar_action(), Some(TitlebarAction::Drag));
}

#[test]
fn tx_set_cursor_overrides_el_cursor_survives_consumed_move_and_clears_on_leave() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("canvas").size(200.0, 200.0).hit().cursor(Cursor::Crosshair)
    }

    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::default());
    rt.frame(0.0);

    // Before pointer enters, override is remembered but cursor() reports Default outside window.
    rt.update(|_, tx| tx.set_cursor(Some(Cursor::Pointer)));
    assert_eq!(rt.core().cursor_override(), Some(Cursor::Pointer));
    assert_eq!(rt.cursor(), Cursor::Default);

    // Consumed PointerMoved only sets hook_pointer (pos remains None): override still applies!
    rt.core_mut().set_hook_pointer(Some((50.0, 50.0)));
    assert!(rt.core().pointer_hook_inside());
    assert_eq!(rt.cursor(), Cursor::Pointer);
    assert_eq!(rt.core().cursor_path(), None, "override owns cursor shape, not an element");

    // Normal unconsumed pointer move over an El::cursor(Crosshair): override still wins.
    rt.pointer_move(50.0, 50.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.cursor(), Cursor::Pointer);

    // Last call in a single turn wins.
    rt.update(|_, tx| {
        tx.set_cursor(Some(Cursor::Text));
        tx.set_cursor(Some(Cursor::ResizeEw));
    });
    assert_eq!(rt.cursor(), Cursor::ResizeEw);

    // Clearing with None restores El::cursor(Crosshair).
    rt.update(|_, tx| tx.set_cursor(None));
    assert_eq!(rt.core().cursor_override(), None);
    assert_eq!(rt.cursor(), Cursor::Crosshair);

    // Re-setting override, then leaving the window clears it automatically.
    rt.update(|_, tx| tx.set_cursor(Some(Cursor::Grab)));
    assert_eq!(rt.cursor(), Cursor::Grab);
    rt.pointer_leave();
    assert_eq!(rt.core().cursor_override(), None);
    assert!(!rt.core().pointer_hook_inside());
    assert_eq!(rt.cursor(), Cursor::Default);

    // Re-entering falls back to El::cursor(Crosshair), not the stale Grab.
    rt.pointer_move(50.0, 50.0);
    assert_eq!(rt.cursor(), Cursor::Crosshair);
}

#[test]
fn multi_window_and_shared_window_isolation() {
    #[derive(Default)]
    struct SharedState {
        events: Vec<(Option<String>, &'static str)>,
    }
    fn view(_: &SharedState, _: &mut Cx<SharedState>) -> El {
        el().size(100.0, 100.0)
    }

    // WindowSpec builder forwards on_window_event cleanly and isolates per window.
    let spec_a = WindowSpec::new("win-a", AppSpec::new("A", (100.0, 100.0), SharedState::default, view))
        .on_window_event(|s, _, tx| {
            s.events.push((tx.window_key().map(str::to_owned), "A"));
            tx.set_cursor(Some(Cursor::Pointer));
            true
        });
    let spec_b = WindowSpec::new("win-b", AppSpec::new("B", (100.0, 100.0), SharedState::default, view));
    assert!(spec_a.app.on_window_event.is_some());
    assert!(spec_b.app.on_window_event.is_none());

    let mut win_a = TypedWindowApp::from_app(spec_a.app, noop_waker());
    win_a.rt_mut().set_window_key(Some("win-a"));
    let mut win_b = TypedWindowApp::from_app(spec_b.app, noop_waker());
    win_b.rt_mut().set_window_key(Some("win-b"));

    let ev = WindowEvent::PointerEntered { mods: Mods::default() };
    assert!(win_a.run_on_window_event(&ev).consumed);
    assert!(!win_b.run_on_window_event(&ev).consumed);
    assert_eq!(win_a.rt().cursor_override(), Some(Cursor::Pointer));
    assert_eq!(win_b.rt().cursor_override(), None);
    win_a.rt.with_state_mut(|s| assert_eq!(s.events, vec![(Some("win-a".to_owned()), "A")]));
    win_b.rt.with_state_mut(|s| assert!(s.events.is_empty()));

    // SharedWindowSpec secondary windows carry their own independent on_window_event hook and cursor.
    let shared_state = crate::runtime::SharedState::new(SharedState::default());
    let secondary_spec = SharedWindowSpec::new("inspector", "Inspector", (200.0, 200.0), view)
        .on_window_event(|s, _, tx| {
            s.events.push((tx.window_key().map(str::to_owned), "inspector"));
            tx.set_cursor(Some(Cursor::Text));
            tx.local_only();
            true
        });
    let plain_spec = SharedWindowSpec::new("aux", "Aux", (200.0, 200.0), view);

    let mut sec = TypedWindowApp::from_shared_spec(
        secondary_spec,
        shared_state.clone(),
        noop_waker(),
    );
    let mut aux = TypedWindowApp::from_shared_spec(
        plain_spec,
        shared_state,
        noop_waker(),
    );
    assert!(sec.has_window_event());
    assert!(!aux.has_window_event());
    assert!(sec.run_on_window_event(&ev).consumed);
    assert!(!aux.run_on_window_event(&ev).consumed);
    assert_eq!(sec.rt().cursor_override(), Some(Cursor::Text));
    assert_eq!(aux.rt().cursor_override(), None);
    sec.rt.with_state_mut(|s| {
        assert_eq!(s.events, vec![(Some("inspector".to_owned()), "inspector")]);
    });
}

#[test]
fn el_and_tx_size_and_cold_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew past 400 bytes: {}",
        std::mem::size_of::<Tx>()
    );
    assert!(Tx::default().cold.is_none());
}
