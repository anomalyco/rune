use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::event::{
    DeviceEvent, DeviceEvents, DeviceId, ElementState, Event, Force, Ime, InnerSizeWriter,
    MouseButton, MouseScrollDelta, MouseScrollSource, RawKeyEvent, StartCause, Touch, TouchPhase,
    WindowEvent,
};
use crate::event_loop::{
    ControlFlow, EventLoopClosed, EventLoopError, ExternalError, NotSupportedError, OsError,
};
use crate::keyboard::{KeyCode, PhysicalKey};
use crate::window::{ActivationToken, AsyncRequestSerial, Theme, WindowId};

#[test]
fn control_flow_and_start_cause_use_rune_core_instant_and_handle_overflow() {
    let now = rune_core::time::now();
    let deadline = now + Duration::from_millis(16);
    assert_eq!(ControlFlow::default(), ControlFlow::Wait);
    let wait_until = ControlFlow::WaitUntil(deadline);
    assert_ne!(wait_until, ControlFlow::Poll);

    let cause = StartCause::ResumeTimeReached { start: now, requested_resume: deadline };
    let ev: Event<u32> = Event::NewEvents(cause);
    assert_eq!(ev, Event::NewEvents(StartCause::ResumeTimeReached { start: now, requested_resume: deadline }));

    let wait_dur = ControlFlow::wait_duration(Duration::from_millis(5));
    assert!(matches!(wait_dur, ControlFlow::WaitUntil(t) if t >= now));

    // Duration overflow must never panic and must fall back to ControlFlow::Wait.
    assert_eq!(ControlFlow::wait_duration(Duration::MAX), ControlFlow::Wait);
}

#[test]
fn event_loop_builder_stub_and_platform_event_loop_contract() {
    #[cfg(not(any(
        feature = "macos",
        feature = "windows",
        feature = "web",
        feature = "wayland",
        feature = "wayland-core",
        feature = "x11",
    )))]
    {
        let err = crate::event_loop::EventLoop::<u32>::with_user_event().build().unwrap_err();
        assert!(matches!(err, EventLoopError::NotSupported(_)));
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    {
        use crate::platform::windows::EventLoopBuilderExtWindows;
        let mut builder = crate::event_loop::EventLoop::<u32>::with_user_event();
        builder.with_any_thread(true);
        match builder.build() {
            Ok(built) => { let _proxy = built.create_proxy(); }
            Err(err) => assert!(matches!(err, EventLoopError::RecreationAttempt)),
        }
    }
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        if let Err(err) = crate::event_loop::EventLoop::<u32>::with_user_event().build() {
            assert!(matches!(err, EventLoopError::Os(_) | EventLoopError::RecreationAttempt));
        }
    }

    // Concrete platform handles stay Send + Sync on native targets with zero Box<dyn>.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<crate::window::Window>();
    assert_send_sync::<crate::event_loop::OwnedDisplayHandle>();
    assert_send_sync::<crate::event_loop::EventLoopProxy<u32>>();
}

#[test]
fn inner_size_writer_updates_live_cell_and_reports_ignored_after_drop() {
    let cell = Arc::new(Mutex::new(PhysicalSize::new(800_u32, 600_u32)));
    let mut writer = InnerSizeWriter::new(Arc::downgrade(&cell));
    let clone = writer.clone();
    assert_eq!(writer, clone);

    writer.request_inner_size(PhysicalSize::new(1600, 1200)).expect("cell alive");
    assert_eq!(*cell.lock().unwrap(), PhysicalSize::new(1600, 1200));

    drop(cell);
    let err = writer.request_inner_size(PhysicalSize::new(100, 100)).unwrap_err();
    assert!(matches!(err, ExternalError::Ignored));
}

#[test]
fn force_normalization_and_event_variants() {
    let norm = Force::Normalized(0.75);
    assert!((norm.normalized() - 0.75).abs() < 1e-9);

    let cal = Force::Calibrated { force: 2.0, max_possible_force: 4.0, altitude_angle: None };
    assert!((cal.normalized() - 0.5).abs() < 1e-9);

    let touch = Touch {
        device_id: DeviceId::dummy(),
        phase: TouchPhase::Started,
        location: PhysicalPosition::new(12.5, 34.5),
        force: Some(norm),
        id: 7,
    };
    let win_ev = WindowEvent::Touch(touch);
    let top: Event<()> = Event::WindowEvent { window_id: WindowId(42), event: win_ev };
    assert!(matches!(top, Event::WindowEvent { window_id: WindowId(42), .. }));

    let dev_ev = DeviceEvent::Key(RawKeyEvent {
        physical_key: PhysicalKey::Code(KeyCode::KeyA),
        state: ElementState::Pressed,
    });
    assert!(ElementState::Pressed.is_pressed());
    assert!(!ElementState::Released.is_pressed());
    assert_eq!(DeviceEvents::default(), DeviceEvents::WhenFocused);
    assert!(matches!(dev_ev, DeviceEvent::Key(_)));

    let token_ev = WindowEvent::ActivationTokenDone {
        serial: AsyncRequestSerial::new(9),
        token: ActivationToken::from_raw("tok-123".into()),
    };
    assert!(matches!(token_ev, WindowEvent::ActivationTokenDone { serial: AsyncRequestSerial(9), .. }));

    assert_eq!(MouseScrollSource::default(), MouseScrollSource::Unknown);
    let wheel = WindowEvent::MouseWheel {
        device_id: DeviceId(1),
        delta: MouseScrollDelta::LineDelta(0.0, -3.0),
        phase: TouchPhase::Moved,
        source: MouseScrollSource::Wheel,
        inverted: None,
        momentum: None,
        may_begin: Some(false),
        momentum_follows: None,
        time: Some(Duration::from_millis(42)),
    };
    assert!(matches!(
        wheel,
        WindowEvent::MouseWheel {
            may_begin: Some(false),
            momentum_follows: None,
            time: Some(t),
            ..
        } if t == Duration::from_millis(42)
    ));
    let moved = WindowEvent::CursorMoved {
        device_id: DeviceId(1),
        position: PhysicalPosition::new(10.0, 20.0),
        time: Some(Duration::from_millis(50)),
    };
    let press = WindowEvent::MouseInput {
        device_id: DeviceId(1),
        state: ElementState::Pressed,
        button: MouseButton::Left,
        time: None,
    };
    assert!(matches!(moved, WindowEvent::CursorMoved { time: Some(t), .. } if t == Duration::from_millis(50)));
    assert!(matches!(press, WindowEvent::MouseInput { time: None, .. }));
    assert_eq!(MouseButton::Other(4), MouseButton::Other(4));
    assert_eq!(Ime::Commit("ok".into()), Ime::Commit("ok".into()));
    assert_eq!(WindowEvent::ThemeChanged(Theme::Dark), WindowEvent::ThemeChanged(Theme::Dark));
    assert_eq!(WindowEvent::ScreenChanged, WindowEvent::ScreenChanged);
}

#[test]
fn error_types_format_cleanly() {
    assert!(NotSupportedError::new().to_string().contains("not supported"));
    assert!(NotSupportedError::with_reason("no grabs").to_string().contains("no grabs"));
    assert!(OsError::new("failed").to_string().contains("failed"));
    assert!(EventLoopError::RecreationAttempt.to_string().contains("recreated"));
    assert!(EventLoopError::ExitFailure(2).to_string().contains('2'));
    assert_eq!(EventLoopClosed(99_u32).0, 99);
}