//! `Tx::input_time`: each handler sees its own input's arrival time, and only input handlers
//! see one.
use std::time::Duration;

use super::*;
use crate::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, PhysicalKeyCode, Runtime, Tx, el};

#[test]
fn an_event_timestamp_is_the_instant_that_long_before_the_uptime_read() {
    let now = crate::time::now() + Duration::from_secs(10);
    assert_eq!(since_boot(now, 1000.25, 1000.0), now - Duration::from_millis(250));
    assert_eq!(since_boot(now, 5.5, 2.0), now - Duration::from_millis(3500));
    assert_eq!(since_boot(now, 1000.0, 1000.0), now, "stamped as the uptime was read");
    assert_eq!(since_boot(now, 1000.0, 1000.5), now, "a stamp after the read is now");
    assert_eq!(since_boot(now, 1000.0, f64::NAN), now);
}

#[test]
fn display_server_ms_maps_recent_and_wrapped_stamps_and_rejects_invalid_ones() {
    let now = crate::time::now() + Duration::from_secs(20);
    assert_eq!(since_server_ms(now, 5_000, 4_750), Some(now - Duration::from_millis(250)));
    assert_eq!(since_server_ms(now, 5_000, 5_000), Some(now), "stamped at the clock read");
    assert_eq!(since_server_ms(now, 20_000, 10_000), Some(now - Duration::from_secs(10)), "exact 10 s bound");
    assert_eq!(since_server_ms(now, 20_000, 9_999), None, "stale or unrelated epoch");
    assert_eq!(
        since_server_ms(now, 100, u32::MAX - 99),
        Some(now - Duration::from_millis(200)),
        "32-bit millisecond wraparound",
    );
    assert_eq!(since_server_ms(now, 5_000, 5_001), None, "ahead of the local clock");
    assert_eq!(since_server_ms(now, u32::MAX, 1), None, "ahead across 32-bit wraparound");
    assert_eq!(since_server_ms(now, 900_000, 0), None, "zero stamp (CurrentTime / untimestamped)");
    assert_eq!(since_server_ms(now, 500, 0), None, "zero stamp right after boot or wraparound");
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
#[test]
fn linux_arrived_uses_display_server_timestamp_and_falls_back_cleanly() {
    use winit::dpi::PhysicalPosition;
    use winit::event::{
        DeviceId, ElementState, KeyEvent as WinitKeyEvent, MouseButton, MouseScrollDelta,
        MouseScrollSource, TouchPhase as WinitTouchPhase, WindowEvent,
    };
    use winit::keyboard::{Key as WinitKey, KeyCode, KeyLocation, NativeKey, PhysicalKey};

    let device = DeviceId::dummy();
    let key_at = |time| WindowEvent::KeyboardInput {
        device_id: device,
        event: WinitKeyEvent {
            physical_key: PhysicalKey::Code(KeyCode::KeyA),
            logical_key: WinitKey::Unidentified(NativeKey::Unidentified),
            text: None,
            location: KeyLocation::Standard,
            state: ElementState::Pressed,
            repeat: false,
            text_with_all_modifiers: None,
            key_without_modifiers: WinitKey::Unidentified(NativeKey::Unidentified),
        },
        is_synthetic: false,
        time,
    };

    let clock_ms = (rune_host::frame::host_clock::now_ns() / 1_000_000) as u32;
    let raw_past = clock_ms.wrapping_sub(400);
    let past_ms = if raw_past == 0 { clock_ms.wrapping_sub(401) } else { raw_past };
    let past = Some(Duration::from_millis(u64::from(past_ms)));

    let recent_events = [
        ("key", key_at(past)),
        ("button", WindowEvent::MouseInput { device_id: device, state: ElementState::Pressed, button: MouseButton::Left, time: past }),
        ("move", WindowEvent::CursorMoved { device_id: device, position: PhysicalPosition::new(4.0, 8.0), time: past }),
        ("wheel", WindowEvent::MouseWheel {
            device_id: device,
            delta: MouseScrollDelta::LineDelta(0.0, 1.0),
            phase: WinitTouchPhase::Moved,
            source: MouseScrollSource::Wheel,
            inverted: None,
            momentum: None,
            may_begin: None,
            momentum_follows: None,
            time: past,
        }),
    ];
    for (label, event) in &recent_events {
        let before = crate::time::now();
        let _guard = arrived(event).expect("input event opens scope");
        let stamped = current().expect("current() is set");
        let dispatched = last_input().expect("last_input() is set");
        let age = before.saturating_duration_since(stamped);
        assert!(
            age >= Duration::from_millis(300) && age <= Duration::from_secs(2),
            "{label}: expected ~400 ms age, got {age:?}",
        );
        assert!(dispatched >= stamped, "{label}: last_input() tracks dispatch time, not event time");
    }

    let fallback_times = [
        ("none", None),
        ("zero", Some(Duration::ZERO)),
        ("future", Some(Duration::from_millis(u64::from(clock_ms.wrapping_add(5_000))))),
        ("stale", Some(Duration::from_millis(u64::from(clock_ms.wrapping_sub(30_000))))),
        ("overflow", Some(Duration::from_millis(u64::from(u32::MAX) + 1))),
    ];
    for (label, time) in fallback_times {
        let before = crate::time::now();
        let _guard = arrived(&key_at(time)).expect("key event opens scope");
        let stamped = current().expect("current() is set");
        assert!(
            before.saturating_duration_since(stamped) < Duration::from_millis(200),
            "{label}: expected fallback near now, got {stamped:?} vs {before:?}",
        );
    }
}

#[derive(Default)]
struct Seen {
    keys: Vec<(Key, Option<Instant>)>,
    presses: Vec<Option<Instant>>,
    polls: Vec<Option<Instant>>,
}

fn view(_: &Seen, _: &mut Cx<Seen>) -> El {
    el().size(100.0, 100.0)
        .child(el().key("button").size(40.0, 40.0).on_press(|s: &mut Seen, tx: &mut Tx| s.presses.push(tx.input_time())))
}

fn app() -> Runtime<Seen> {
    let mut rt = Runtime::new(Seen::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.on_key = Some(|s, e, tx| { s.keys.push((e.key.clone(), tx.input_time())); true });
    rt.frame(0.0);
    rt
}

fn physical(code: PhysicalKeyCode, key: Key) -> (PhysicalInput, Option<KeyEvent>) {
    (PhysicalInput::Key { key: code, mods: Mods::default(), pressed: true, repeat: false, text: None, consumed_mods: Default::default() }, Some(KeyEvent { key, mods: Mods::default() }))
}

#[test]
fn input_that_piles_up_between_frames_keeps_each_event_s_time() {
    let mut rt = app();
    let t0 = crate::time::now();
    let [t1, t2, t3] = [1, 2, 3].map(|ms| t0 + Duration::from_millis(ms));
    {
        let _input = scope(Some(t1));
        let (event, key) = physical(PhysicalKeyCode::ArrowDown, Key::Down);
        rt.physical_then(event, key, None, None);
    }
    {
        let _input = scope(Some(t2));
        let (event, key) = physical(PhysicalKeyCode::ArrowUp, Key::Up);
        rt.physical_then(event, key, None, None);
    }
    {
        let _input = scope(Some(t3));
        rt.pointer_move(20.0, 20.0);
        rt.pointer_down(20.0, 20.0);
        rt.pointer_up(20.0, 20.0);
    }
    rt.frame(0.0);
    assert_eq!(rt.state.keys, vec![(Key::Down, Some(t1)), (Key::Up, Some(t2))]);
    assert_eq!(rt.state.presses, vec![Some(t3)]);
}

#[test]
fn handlers_no_input_caused_see_no_input_time() {
    let mut rt = app();
    rt.poll = Some(|s, _, tx| { s.polls.push(tx.input_time()); false });
    {
        // A frame run while a host dispatches input still polls without its time.
        let _input = scope(Some(crate::time::now()));
        rt.frame(0.0);
    }
    assert_eq!(rt.state.polls, vec![None]);
    rt.update(|s, tx| s.polls.push(tx.input_time()));
    assert_eq!(rt.state.polls, vec![None, None], "an update");
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.keys, vec![(Key::Down, None)], "input a program feeds the runtime itself");
    assert_eq!(current(), None, "every scope restored what it held");
}

#[test]
fn window_events_classify_every_live_user_input_kind() {
    use std::path::PathBuf;
    use winit::dpi::{PhysicalPosition, PhysicalSize};
    use winit::event::{
        DeviceId, ElementState, Ime as WinitIme, Modifiers, MouseButton, MouseScrollDelta,
        MouseScrollSource, Touch,
        TouchPhase as WinitTouchPhase, WindowEvent,
    };

    let device = DeviceId::dummy();
    let touch = |phase| WindowEvent::Touch(Touch {
        device_id: device,
        phase,
        location: PhysicalPosition::new(10.0, 20.0),
        force: None,
        id: 1,
    });

    let stamped = [
        ("touch started", touch(WinitTouchPhase::Started)),
        ("touch moved", touch(WinitTouchPhase::Moved)),
        ("touch ended", touch(WinitTouchPhase::Ended)),
        ("touch cancelled", touch(WinitTouchPhase::Cancelled)),
        ("hovered file", WindowEvent::HoveredFile(PathBuf::from("a.txt"))),
        ("dropped file", WindowEvent::DroppedFile(PathBuf::from("a.txt"))),
        ("hovered file cancelled", WindowEvent::HoveredFileCancelled),
        ("ime commit", WindowEvent::Ime(WinitIme::Commit("hi".into()))),
        ("modifiers changed", WindowEvent::ModifiersChanged(Modifiers::default())),
        ("mouse input", WindowEvent::MouseInput { device_id: device, state: ElementState::Pressed, button: MouseButton::Left, time: None }),
        ("cursor moved", WindowEvent::CursorMoved { device_id: device, position: PhysicalPosition::new(5.0, 5.0), time: None }),
        ("cursor left", WindowEvent::CursorLeft { device_id: device }),
        ("mouse wheel", WindowEvent::MouseWheel { device_id: device, delta: MouseScrollDelta::LineDelta(0.0, 1.0), phase: WinitTouchPhase::Moved, source: MouseScrollSource::Unknown, inverted: None, momentum: None, may_begin: None, momentum_follows: None, time: None }),
        ("pinch gesture", WindowEvent::PinchGesture { device_id: device, delta: 0.1, phase: WinitTouchPhase::Moved }),
        ("rotation gesture", WindowEvent::RotationGesture { device_id: device, delta: 1.0, phase: WinitTouchPhase::Moved }),
        ("double tap gesture", WindowEvent::DoubleTapGesture { device_id: device }),
    ];
    for (label, event) in &stamped {
        let guard = arrived(event);
        assert!(guard.is_some(), "{label} must open an arrival-time scope");
        assert!(current().is_some(), "{label} must expose current() while scoped");
        assert!(last_input().is_some(), "{label} must record last_input()");
        drop(guard);
        assert_eq!(current(), None, "{label} must restore current() on drop");
    }

    let unstamped = [
        ("focused true", WindowEvent::Focused(true)),
        ("focused false", WindowEvent::Focused(false)),
        ("resized", WindowEvent::Resized(PhysicalSize::new(100, 100))),
        ("moved", WindowEvent::Moved(PhysicalPosition::new(10, 10))),
        ("close requested", WindowEvent::CloseRequested),
        ("destroyed", WindowEvent::Destroyed),
        ("occluded", WindowEvent::Occluded(false)),
        ("theme changed", WindowEvent::ThemeChanged(winit::window::Theme::Dark)),
        ("redraw requested", WindowEvent::RedrawRequested),
        ("cursor entered", WindowEvent::CursorEntered { device_id: device }),
    ];
    for (label, event) in &unstamped {
        let guard = arrived(event);
        assert!(guard.is_none(), "{label} must not open an arrival-time scope");
        assert_eq!(current(), None, "{label} must leave current() None");
    }
}

#[test]
fn touch_tap_via_arrived_stamps_input_time_while_headless_stays_none() {
    use std::path::PathBuf;
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, Touch, TouchPhase as WinitTouchPhase, WindowEvent};

    #[derive(Default)]
    struct State {
        press_times: Vec<Option<Instant>>,
        drop_times: Vec<Option<Instant>>,
        polls_waiting: Vec<bool>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        el().key("root")
            .size(100.0, 100.0)
            .on_drop_files(|s: &mut State, _, tx: &mut Tx| s.drop_times.push(tx.input_time()))
            .child(
                el().key("btn")
                    .size(40.0, 40.0)
                    .on_press(|s: &mut State, tx: &mut Tx| s.press_times.push(tx.input_time())),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.poll = Some(|s, _, tx| {
        s.polls_waiting.push(tx.input_waiting());
        false
    });
    rt.frame(0.0);
    rt.state.polls_waiting.clear();

    // Live touch event dispatched through arrived(&WindowEvent::Touch).
    let start_ev = WindowEvent::Touch(Touch {
        device_id: DeviceId::dummy(),
        phase: WinitTouchPhase::Started,
        location: PhysicalPosition::new(20.0, 20.0),
        force: None,
        id: 1,
    });
    let end_ev = WindowEvent::Touch(Touch {
        device_id: DeviceId::dummy(),
        phase: WinitTouchPhase::Ended,
        location: PhysicalPosition::new(20.0, 20.0),
        force: None,
        id: 1,
    });
    {
        let _input = arrived(&start_ev);
        rt.touch(1, crate::TouchPhase::Started, 20.0, 20.0, 0.0);
    }
    {
        let _input = arrived(&end_ev);
        rt.touch(1, crate::TouchPhase::Ended, 20.0, 20.0, 0.05);
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.press_times.len(), 1);
    assert!(rt.state.press_times[0].is_some(), "live touch tap must see Some(input_time)");
    assert_eq!(rt.state.polls_waiting.last(), Some(&true));

    // Direct headless touch and file drop stay None for input_time while still setting input_waiting.
    rt.touch(2, crate::TouchPhase::Started, 20.0, 20.0, 1.0);
    rt.touch(2, crate::TouchPhase::Ended, 20.0, 20.0, 1.05);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.press_times.len(), 2);
    assert_eq!(rt.state.press_times[1], None, "headless touch keeps input_time None");
    assert_eq!(rt.state.polls_waiting.last(), Some(&true));

    rt.drop_files(vec![PathBuf::from("a.txt")], Some((20.0, 20.0)));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.drop_times, vec![None], "headless drop_files keeps input_time None");
    assert_eq!(rt.state.polls_waiting.last(), Some(&true));
}

#[test]
fn only_input_a_person_gave_counts_as_the_first_input() {
    use std::path::PathBuf;
    use winit::dpi::PhysicalPosition;
    use winit::event::{
        DeviceId, ElementState, Modifiers, MouseButton, MouseScrollDelta, MouseScrollSource, Touch,
        TouchPhase as WinitTouchPhase, WindowEvent,
    };

    let device = DeviceId::dummy();
    let touch = |phase| {
        WindowEvent::Touch(Touch {
            device_id: device,
            phase,
            location: PhysicalPosition::new(1.0, 1.0),
            force: None,
            id: 1,
        })
    };
    let given = [
        (
            "press",
            WindowEvent::MouseInput {
                device_id: device,
                state: ElementState::Pressed,
                button: MouseButton::Left,
                time: None,
            },
        ),
        (
            "wheel",
            WindowEvent::MouseWheel {
                device_id: device,
                delta: MouseScrollDelta::LineDelta(0.0, 1.0),
                phase: WinitTouchPhase::Moved,
                source: MouseScrollSource::Unknown,
                inverted: None,
                momentum: None,
                may_begin: None,
                momentum_follows: None,
                time: None,
            },
        ),
        ("touch", touch(WinitTouchPhase::Started)),
        (
            "gesture",
            WindowEvent::PinchGesture {
                device_id: device,
                delta: 0.1,
                phase: WinitTouchPhase::Moved,
            },
        ),
        (
            "gesture",
            WindowEvent::DoubleTapGesture { device_id: device },
        ),
        ("drop", WindowEvent::DroppedFile(PathBuf::from("a.txt"))),
    ];
    for (kind, event) in &given {
        assert_eq!(person_input(event), Some(*kind), "{kind}");
    }
    let not_given = [
        WindowEvent::CursorMoved {
            device_id: device,
            position: PhysicalPosition::new(5.0, 5.0),
            time: None,
        },
        WindowEvent::CursorLeft { device_id: device },
        WindowEvent::ModifiersChanged(Modifiers::default()),
        WindowEvent::MouseInput {
            device_id: device,
            state: ElementState::Released,
            button: MouseButton::Left,
            time: None,
        },
        touch(WinitTouchPhase::Moved),
        WindowEvent::HoveredFile(PathBuf::from("a.txt")),
        WindowEvent::Focused(true),
    ];
    for event in &not_given {
        assert_eq!(person_input(event), None, "{event:?}");
    }
}

#[test]
fn arrived_marks_the_first_input_only_while_startup_spans_are_on() {
    use winit::dpi::PhysicalPosition;
    use winit::event::{DeviceId, ElementState, MouseButton, WindowEvent};

    let device = DeviceId::dummy();
    let moved = WindowEvent::CursorMoved {
        device_id: device,
        position: PhysicalPosition::new(5.0, 5.0),
        time: None,
    };
    let press = WindowEvent::MouseInput {
        device_id: device,
        state: ElementState::Pressed,
        button: MouseButton::Left,
        time: None,
    };
    let first = || {
        crate::marks::marks()
            .iter()
            .filter(|(n, _)| *n == "startup.input.first")
            .count()
    };
    {
        let _marks = crate::marks::test_scope();
        drop(arrived(&press));
        assert_eq!(first(), 0, "spans off: nothing recorded");
    }
    let _marks = crate::marks::test_scope();
    crate::marks::record_spans();
    drop(arrived(&moved));
    assert_eq!(first(), 0, "a pointer move isn't a person's input");
    drop(arrived(&press));
    drop(arrived(&press));
    assert_eq!(first(), 1);
    assert_eq!(
        crate::marks::notes(),
        vec![("startup.input.first", "press")]
    );
}

#[test]
fn web_dom_input_classification_covers_every_user_input_kind() {
    for kind in [
        "edit", "preedit", "selection", "ime", "secure", "secure_replace",
        "key", "paste", "a11y_press", "a11y_link", "a11y_custom", "a11y_value", "leave", "wheel_page", "hover",
        "file_drag_over", "file_drag_leave", "file_drop",
    ] {
        assert!(is_web_dom_input(kind), "web dom kind {kind:?} must stamp arrival time");
    }
    for kind in [
        "init", "viewport", "dpr", "motion", "languages", "primary_pointer", "contrast",
        "focus", "visibility", "sync", "secondary_browser", "a11y_flush",
        "menu", "scroll", "scroll_x", "touch_hold_confirm",
    ] {
        assert!(!is_web_dom_input(kind), "web dom kind {kind:?} must not stamp arrival time");
    }
}
