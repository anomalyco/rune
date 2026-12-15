use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use raw_window_handle::{DisplayHandle, HandleError, HasDisplayHandle};

use crate::backend::{PlatformDisplayHandle, PlatformEventLoop, PlatformEventLoopProxy};
use crate::dpi::{PhysicalPosition, PhysicalSize};
use crate::event::{
    DeviceEvent, DeviceEvents, DeviceId, ElementState, Event, Force, Ime, InnerSizeWriter,
    MouseButton, MouseScrollDelta, RawKeyEvent, StartCause, Touch, TouchPhase, WindowEvent,
};
use crate::event_loop::{
    ActiveEventLoop, ApplicationHandler, ControlFlow, EventLoop, EventLoopClosed, EventLoopError,
    EventLoopProxy, ExternalError, NotSupportedError, OsError, OwnedDisplayHandle,
};
use crate::keyboard::{KeyCode, PhysicalKey};
use crate::platform::wayland::EventLoopExtWayland;
use crate::platform::web::{EventLoopExtWebSys, PollStrategy, WaitUntilStrategy};
use crate::platform::x11::EventLoopExtX11;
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
        feature = "x11",
    )))]
    {
        let err = EventLoop::<u32>::with_user_event().build().unwrap_err();
        assert!(matches!(err, EventLoopError::NotSupported(_)));
    }
    #[cfg(all(target_os = "windows", feature = "windows"))]
    {
        use crate::platform::windows::EventLoopBuilderExtWindows;
        let mut builder = EventLoop::<u32>::with_user_event();
        builder.with_any_thread(true);
        match builder.build() {
            Ok(built) => { let _proxy = built.create_proxy(); }
            Err(err) => assert!(matches!(err, EventLoopError::RecreationAttempt)),
        }
    }
    #[cfg(all(target_os = "macos", feature = "macos"))]
    {
        if let Err(err) = EventLoop::<u32>::with_user_event().build() {
            assert!(matches!(err, EventLoopError::Os(_) | EventLoopError::RecreationAttempt));
        }
    }

    struct DummyDisplay;
    impl PlatformDisplayHandle for DummyDisplay {
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Err(HandleError::Unavailable)
        }
    }

    struct DummyProxy(Arc<Mutex<Vec<u32>>>);
    impl PlatformEventLoopProxy<u32> for DummyProxy {
        fn send_event(&self, event: u32) -> Result<(), EventLoopClosed<u32>> {
            self.0.lock().unwrap().push(event);
            Ok(())
        }
    }

    struct DummyLoop {
        events: Arc<Mutex<Vec<u32>>>,
        spawned: Arc<AtomicBool>,
        wayland: bool,
    }
    impl PlatformEventLoop<u32> for DummyLoop {
        fn create_proxy(&self) -> EventLoopProxy<u32> {
            EventLoopProxy::new(Arc::new(DummyProxy(Arc::clone(&self.events))))
        }
        fn owned_display_handle(&self) -> OwnedDisplayHandle {
            OwnedDisplayHandle::new(Arc::new(DummyDisplay))
        }
        fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
            Err(HandleError::Unavailable)
        }
        fn listen_device_events(&self, _allowed: DeviceEvents) {}
        fn set_control_flow(&self, _control_flow: ControlFlow) {}
        fn run_app_dyn(self: Box<Self>, _app: &mut dyn ApplicationHandler<u32>) -> Result<(), EventLoopError> {
            Ok(())
        }
        fn spawn_app_dyn(self: Box<Self>, _app: Box<dyn ApplicationHandler<u32>>) {
            self.spawned.store(true, Ordering::Release);
        }
        fn is_wayland(&self) -> bool { self.wayland }
        fn is_x11(&self) -> bool { !self.wayland }
    }

    struct DummyHandler;
    impl ApplicationHandler<u32> for DummyHandler {
        fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}
        fn window_event(&mut self, _el: &ActiveEventLoop, _id: WindowId, _ev: WindowEvent) {}
    }

    let events = Arc::new(Mutex::new(Vec::new()));
    let spawned = Arc::new(AtomicBool::new(false));
    let el = EventLoop::from_platform(Box::new(DummyLoop {
        events: Arc::clone(&events),
        spawned: Arc::clone(&spawned),
        wayland: true,
    }));
    assert!(el.is_wayland());
    assert!(!el.is_x11());
    assert!(el.display_handle().is_err());
    assert!(el.owned_display_handle().display_handle().is_err());
    assert_eq!(el.poll_strategy(), PollStrategy::IdleCallback);
    assert_eq!(el.wait_until_strategy(), WaitUntilStrategy::Scheduler);
    el.create_proxy().send_event(7).unwrap();
    assert_eq!(*events.lock().unwrap(), vec![7]);
    el.spawn_app(DummyHandler);
    assert!(spawned.load(Ordering::Acquire));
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

    let wheel = WindowEvent::MouseWheel {
        device_id: DeviceId(1),
        delta: MouseScrollDelta::LineDelta(0.0, -3.0),
        phase: TouchPhase::Moved,
    };
    assert!(matches!(wheel, WindowEvent::MouseWheel { .. }));
    assert_eq!(MouseButton::Other(4), MouseButton::Other(4));
    assert_eq!(Ime::Commit("ok".into()), Ime::Commit("ok".into()));
    assert_eq!(WindowEvent::ThemeChanged(Theme::Dark), WindowEvent::ThemeChanged(Theme::Dark));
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