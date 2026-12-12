use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::*;

#[derive(Default)]
struct MockState {
    installs: AtomicUsize,
    teardowns: AtomicUsize,
    fail_next: Mutex<Option<DesktopPointerError>>,
    sink: Mutex<Option<SampleSink>>,
}

struct MockDirectBackend(Arc<MockState>);

impl PointerBackend for MockDirectBackend {
    type Handle = u64;
    const MODE: DispatchMode = DispatchMode::Direct;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        if let Some(err) = self.0.fail_next.lock().unwrap().take() {
            return Err(err);
        }
        self.0.installs.fetch_add(1, Ordering::SeqCst);
        *self.0.sink.lock().unwrap() = Some(on_sample);
        Ok(generation)
    }

    fn stop(&self, _handle: Self::Handle) {
        *self.0.sink.lock().unwrap() = None;
        self.0.teardowns.fetch_add(1, Ordering::SeqCst);
    }
}

struct MockQueuedBackend(Arc<MockState>);

impl PointerBackend for MockQueuedBackend {
    type Handle = u64;
    const MODE: DispatchMode = DispatchMode::Queued;

    fn start(
        &self,
        generation: u64,
        on_sample: SampleSink,
    ) -> Result<Self::Handle, DesktopPointerError> {
        if let Some(err) = self.0.fail_next.lock().unwrap().take() {
            return Err(err);
        }
        self.0.installs.fetch_add(1, Ordering::SeqCst);
        *self.0.sink.lock().unwrap() = Some(on_sample);
        Ok(generation)
    }

    fn stop(&self, _handle: Self::Handle) {
        *self.0.sink.lock().unwrap() = None;
        self.0.teardowns.fetch_add(1, Ordering::SeqCst);
    }
}

fn emit_mock(state: &MockState, event: DesktopPointerEvent) {
    let sink = state.sink.lock().unwrap().clone().expect("backend must be running");
    sink(event);
}

#[test]
fn event_helpers_and_negative_coordinates() {
    let mv = DesktopPointerEvent::move_to(-120.5, -45.25);
    assert_eq!(mv.position(), (-120.5, -45.25));
    assert_eq!(mv.button(), None);
    assert_eq!(mv.kind, DesktopPointerKind::Move);

    let dn = DesktopPointerEvent::down(10.0, 20.0, PointerButton::Secondary);
    assert_eq!(dn.position(), (10.0, 20.0));
    assert_eq!(dn.button(), Some(PointerButton::Secondary));
    assert_eq!(dn.kind, DesktopPointerKind::Down(PointerButton::Secondary));

    let up = DesktopPointerEvent::up(10.0, 20.0, PointerButton::Back);
    assert_eq!(up.button(), Some(PointerButton::Back));
    assert_eq!(up.kind, DesktopPointerKind::Up(PointerButton::Back));
}

#[test]
fn error_display_and_std_error_impl() {
    for err in [
        DesktopPointerError::Unsupported,
        DesktopPointerError::PermissionDenied,
        DesktopPointerError::NotRunning,
        DesktopPointerError::Backend("hook failed".into()),
    ] {
        let msg = err.to_string();
        assert!(!msg.is_empty());
        let _: &dyn std::error::Error = &err;
    }
    assert!(DesktopPointerError::Backend("boom".into()).to_string().contains("boom"));
}

#[test]
fn sample_ring_preserves_all_moves_below_capacity_and_coalesces_only_at_capacity() {
    let mut ring = SampleRing::with_capacity(4);
    ring.push(DesktopPointerEvent::move_to(1.0, 0.0));
    ring.push(DesktopPointerEvent::move_to(2.0, 0.0));
    ring.push(DesktopPointerEvent::move_to(3.0, 0.0));
    ring.push(DesktopPointerEvent::move_to(4.0, 0.0));
    assert_eq!(ring.len(), 4);

    // At capacity: consecutive Moves coalesce in place on the tail.
    ring.push(DesktopPointerEvent::move_to(5.0, 0.0));
    ring.push(DesktopPointerEvent::move_to(6.0, 0.0));
    assert_eq!(ring.len(), 4);

    let mut out = Vec::new();
    ring.drain_into(&mut out);
    assert_eq!(
        out,
        vec![
            DesktopPointerEvent::move_to(1.0, 0.0),
            DesktopPointerEvent::move_to(2.0, 0.0),
            DesktopPointerEvent::move_to(3.0, 0.0),
            DesktopPointerEvent::move_to(6.0, 0.0),
        ]
    );
}

#[test]
fn sample_ring_never_drops_down_or_up_edges_at_capacity() {
    let mut ring = SampleRing::with_capacity(4);
    ring.push(DesktopPointerEvent::move_to(1.0, 0.0));
    ring.push(DesktopPointerEvent::move_to(2.0, 0.0));
    ring.push(DesktopPointerEvent::down(2.0, 0.0, PointerButton::Primary));
    ring.push(DesktopPointerEvent::move_to(3.0, 0.0));
    assert_eq!(ring.len(), 4);

    // Pushing Up at capacity coalesces the oldest adjacent Move pair and preserves Down + Up.
    ring.push(DesktopPointerEvent::up(3.0, 0.0, PointerButton::Primary));
    assert_eq!(ring.len(), 4);

    // Pushing more Down/Up edges evicts remaining Moves first, then keeps every Down/Up intact.
    ring.push(DesktopPointerEvent::down(4.0, 0.0, PointerButton::Secondary));
    ring.push(DesktopPointerEvent::up(4.0, 0.0, PointerButton::Secondary));
    ring.push(DesktopPointerEvent::down(5.0, 0.0, PointerButton::Middle));
    // Move arriving when all slots hold Down/Up must never evict a button transition.
    ring.push(DesktopPointerEvent::move_to(99.0, 99.0));
    ring.push(DesktopPointerEvent::up(5.0, 0.0, PointerButton::Middle));

    let mut out = Vec::new();
    ring.drain_into(&mut out);
    assert_eq!(
        out,
        vec![
            DesktopPointerEvent::down(2.0, 0.0, PointerButton::Primary),
            DesktopPointerEvent::up(3.0, 0.0, PointerButton::Primary),
            DesktopPointerEvent::down(4.0, 0.0, PointerButton::Secondary),
            DesktopPointerEvent::up(4.0, 0.0, PointerButton::Secondary),
            DesktopPointerEvent::down(5.0, 0.0, PointerButton::Middle),
            DesktopPointerEvent::up(5.0, 0.0, PointerButton::Middle),
        ]
    );
}

#[test]
fn hub_lazy_install_teardown_and_not_running_lifecycle() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));

    // Before enter_running: NotRunning, zero backend installs.
    assert_eq!(
        hub.subscribe(Box::new(|_| {})).unwrap_err(),
        DesktopPointerError::NotRunning
    );
    assert_eq!(state.installs.load(Ordering::SeqCst), 0);

    hub.enter_running(Arc::new(|| true));

    // 0 -> 1 installs once.
    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let seen_a_cb = Arc::clone(&seen_a);
    let sub_a = hub.subscribe(Box::new(move |ev| seen_a_cb.lock().unwrap().push(ev))).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 1);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 0);

    // 1 -> 2 reuses the live backend.
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let seen_b_cb = Arc::clone(&seen_b);
    let sub_b = hub.subscribe(Box::new(move |ev| seen_b_cb.lock().unwrap().push(ev))).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 1);

    let ev1 = DesktopPointerEvent::move_to(12.0, 34.0);
    emit_mock(&state, ev1);
    assert_eq!(*seen_a.lock().unwrap(), vec![ev1]);
    assert_eq!(*seen_b.lock().unwrap(), vec![ev1]);

    // 2 -> 1 keeps backend running.
    drop(sub_a);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 0);
    let ev2 = DesktopPointerEvent::down(12.0, 34.0, PointerButton::Primary);
    emit_mock(&state, ev2);
    assert_eq!(*seen_a.lock().unwrap(), vec![ev1]);
    assert_eq!(*seen_b.lock().unwrap(), vec![ev1, ev2]);

    // 1 -> 0 tears down immediately.
    drop(sub_b);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);

    // Second 0 -> 1 -> 0 cycle installs and tears down cleanly again.
    let sub_c = hub.subscribe(Box::new(|_| {})).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 2);
    drop(sub_c);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 2);

    // After shutdown: NotRunning.
    hub.shutdown();
    assert_eq!(
        hub.subscribe(Box::new(|_| {})).unwrap_err(),
        DesktopPointerError::NotRunning
    );
}

#[test]
fn hub_backend_install_failure_cleans_up_slot_and_allows_retry() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    *state.fail_next.lock().unwrap() = Some(DesktopPointerError::PermissionDenied);
    assert_eq!(
        hub.subscribe(Box::new(|_| {})).unwrap_err(),
        DesktopPointerError::PermissionDenied
    );
    assert_eq!(state.installs.load(Ordering::SeqCst), 0);

    let sub = hub.subscribe(Box::new(|_| {})).unwrap();
    assert_eq!(state.installs.load(Ordering::SeqCst), 1);
    drop(sub);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);
}

#[test]
fn hub_reentrant_drop_inside_callback_tombstones_and_tears_down_without_deadlock() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let slot: Arc<Mutex<Option<DesktopPointerSubscription>>> = Arc::new(Mutex::new(None));
    let slot_cb = Arc::clone(&slot);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let sub = hub
        .subscribe(Box::new(move |_| {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            // Drop our own DesktopPointerSubscription re-entrantly inside the callback!
            let own = slot_cb.lock().unwrap().take();
            drop(own);
        }))
        .unwrap();
    *slot.lock().unwrap() = Some(sub);

    emit_mock(&state, DesktopPointerEvent::move_to(5.0, 6.0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1, "1 -> 0 teardown after re-entrant drop");

    // Further dispatch must not reach the tombstoned subscriber.
    hub.dispatch(DesktopPointerEvent::move_to(7.0, 8.0));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn hub_cross_thread_drop_during_callback_tombstones_and_stops_after_callback() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (dropped_tx, dropped_rx) = std::sync::mpsc::sync_channel(1);
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls);

    let sub = hub
        .subscribe(Box::new(move |_| {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            let _ = entered_tx.send(());
            let _ = dropped_rx.recv();
        }))
        .unwrap();

    let dropper = std::thread::spawn(move || {
        entered_rx.recv().unwrap();
        drop(sub);
        let _ = dropped_tx.send(());
    });

    emit_mock(&state, DesktopPointerEvent::move_to(1.0, 1.0));
    dropper.join().unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);
}

#[test]
fn hub_catch_unwind_isolates_panicking_subscriber_from_siblings() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let _bad = hub.subscribe(Box::new(|_| panic!("observer boom"))).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let _good = hub.subscribe(Box::new(move |ev| seen_cb.lock().unwrap().push(ev))).unwrap();

    let ev = DesktopPointerEvent::down(50.0, 60.0, PointerButton::Primary);
    emit_mock(&state, ev);
    assert_eq!(*seen.lock().unwrap(), vec![ev]);
}

#[test]
fn hub_queued_mode_coalesces_wakes_and_drains_in_fifo_order() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockQueuedBackend(Arc::clone(&state)));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    hub.enter_running(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
        true
    }));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_cb = Arc::clone(&seen);
    let _sub = hub.subscribe(Box::new(move |ev| seen_cb.lock().unwrap().push(ev))).unwrap();

    // Push a burst of samples: WakeGate must coalesce them into a single wake.
    for i in 0..50 {
        emit_mock(&state, DesktopPointerEvent::move_to(i as f32, 0.0));
    }
    emit_mock(&state, DesktopPointerEvent::down(50.0, 0.0, PointerButton::Primary));
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "burst must coalesce to one WakeEvent");
    assert!(seen.lock().unwrap().is_empty(), "callbacks must wait until event-loop drain");

    // Draining delivers every event in FIFO order and clears the gate for the next burst.
    hub.drain();
    assert_eq!(seen.lock().unwrap().len(), 51);
    assert_eq!(seen.lock().unwrap()[0], DesktopPointerEvent::move_to(0.0, 0.0));
    assert_eq!(
        seen.lock().unwrap()[50],
        DesktopPointerEvent::down(50.0, 0.0, PointerButton::Primary)
    );

    // Next sample after drain posts a fresh wake.
    emit_mock(&state, DesktopPointerEvent::up(50.0, 0.0, PointerButton::Primary));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    hub.drain();
    assert_eq!(seen.lock().unwrap().len(), 52);
}

#[test]
fn hub_shutdown_drops_closures_tears_down_backend_and_allows_late_sub_drop() {
    let state = Arc::new(MockState::default());
    let hub = Hub::new(MockDirectBackend(Arc::clone(&state)));
    hub.enter_running(Arc::new(|| true));

    let closure_dropped = Arc::new(AtomicBool::new(false));
    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let flag = DropFlag(Arc::clone(&closure_dropped));
    let sub = hub
        .subscribe(Box::new(move |_| {
            let _ = &flag;
        }))
        .unwrap();

    hub.shutdown();
    assert!(closure_dropped.load(Ordering::SeqCst), "shutdown must drop subscriber closures immediately");
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);

    // Dropping the surviving guard after shutdown must be a safe no-op.
    drop(sub);
    assert_eq!(state.teardowns.load(Ordering::SeqCst), 1);
}

#[test]
fn coordinate_flip_and_physical_to_logical_scaling() {
    // macOS AppKit bottom-up flip relative to 900pt primary height:
    assert_eq!(flip_appkit_y(0.0, 900.0, 900.0), (0.0, 0.0));
    assert_eq!(flip_appkit_y(1440.0, 0.0, 900.0), (1440.0, 900.0));
    // Secondary monitor above and left of primary -> negative X and Y:
    assert_eq!(flip_appkit_y(-320.0, 1050.0, 900.0), (-320.0, -150.0));

    // Windows / X11 physical px -> top-down global logical points:
    assert_eq!(physical_to_logical(400, 300, (0, 0), 2.0), (200.0, 150.0));
    assert_eq!(physical_to_logical(-300, -150, (0, 0), 1.5), (-200.0, -100.0));
    // Non-zero X11 primary origin (secondary 1920px wide to the left of primary):
    assert_eq!(physical_to_logical(1920, 0, (1920, 0), 1.0), (0.0, 0.0));
    assert_eq!(physical_to_logical(960, 540, (1920, 0), 1.0), (-960.0, 540.0));
    // Defensive fallback for invalid scale:
    assert_eq!(physical_to_logical(100, 50, (0, 0), 0.0), (100.0, 50.0));
    assert_eq!(physical_to_logical(100, 50, (0, 0), f64::NAN), (100.0, 50.0));
}

#[test]
fn button_mapping_across_macos_win32_and_x11() {
    // macOS NSEvent::buttonNumber
    assert_eq!(macos_button(0), PointerButton::Primary);
    assert_eq!(macos_button(1), PointerButton::Secondary);
    assert_eq!(macos_button(2), PointerButton::Middle);
    assert_eq!(macos_button(3), PointerButton::Back);
    assert_eq!(macos_button(4), PointerButton::Forward);
    assert_eq!(macos_button(5), PointerButton::Other(5));

    // Win32 WH_MOUSE_LL messages + HIWORD(mouseData)
    assert_eq!(win32_message_kind(WIN32_WM_MOUSEMOVE, 0), Some(DesktopPointerKind::Move));
    assert_eq!(
        win32_message_kind(WIN32_WM_LBUTTONDOWN, 0),
        Some(DesktopPointerKind::Down(PointerButton::Primary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_LBUTTONUP, 0),
        Some(DesktopPointerKind::Up(PointerButton::Primary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_RBUTTONDOWN, 0),
        Some(DesktopPointerKind::Down(PointerButton::Secondary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_RBUTTONUP, 0),
        Some(DesktopPointerKind::Up(PointerButton::Secondary))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_MBUTTONDOWN, 0),
        Some(DesktopPointerKind::Down(PointerButton::Middle))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_MBUTTONUP, 0),
        Some(DesktopPointerKind::Up(PointerButton::Middle))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_XBUTTONDOWN, 1 << 16),
        Some(DesktopPointerKind::Down(PointerButton::Back))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_XBUTTONUP, 2 << 16),
        Some(DesktopPointerKind::Up(PointerButton::Forward))
    );
    assert_eq!(
        win32_message_kind(WIN32_WM_XBUTTONDOWN, 3 << 16),
        Some(DesktopPointerKind::Down(PointerButton::Other(3)))
    );
    assert_eq!(win32_message_kind(0x020A, 0), None); // WM_MOUSEWHEEL ignored

    // X11 / XI2 raw buttons (4..=7 scroll wheels skipped)
    assert_eq!(x11_button(0), None);
    assert_eq!(x11_button(1), Some(PointerButton::Primary));
    assert_eq!(x11_button(2), Some(PointerButton::Middle));
    assert_eq!(x11_button(3), Some(PointerButton::Secondary));
    for wheel in 4..=7 {
        assert_eq!(x11_button(wheel), None, "wheel button {wheel} must be skipped");
    }
    assert_eq!(x11_button(8), Some(PointerButton::Back));
    assert_eq!(x11_button(9), Some(PointerButton::Forward));
    assert_eq!(x11_button(10), Some(PointerButton::Other(10)));
}

#[cfg(target_os = "windows")]
#[test]
fn win32_message_constants_match_windows_sys() {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    assert_eq!(WIN32_WM_MOUSEMOVE, WM_MOUSEMOVE);
    assert_eq!(WIN32_WM_LBUTTONDOWN, WM_LBUTTONDOWN);
    assert_eq!(WIN32_WM_LBUTTONUP, WM_LBUTTONUP);
    assert_eq!(WIN32_WM_RBUTTONDOWN, WM_RBUTTONDOWN);
    assert_eq!(WIN32_WM_RBUTTONUP, WM_RBUTTONUP);
    assert_eq!(WIN32_WM_MBUTTONDOWN, WM_MBUTTONDOWN);
    assert_eq!(WIN32_WM_MBUTTONUP, WM_MBUTTONUP);
    assert_eq!(WIN32_WM_XBUTTONDOWN, WM_XBUTTONDOWN);
    assert_eq!(WIN32_WM_XBUTTONUP, WM_XBUTTONUP);
}

#[test]
fn linux_session_env_rejects_wayland_and_xwayland_and_accepts_pure_x11() {
    // Native Wayland event loop
    assert!(
        !LinuxSessionEnv {
            wayland_loop: true,
            session_type: Some("x11"),
            wayland_display: None,
            display: Some(":0"),
        }
        .x11_supported()
    );
    // XWayland inside Wayland session (XDG_SESSION_TYPE=wayland)
    assert!(
        !LinuxSessionEnv {
            wayland_loop: false,
            session_type: Some("wayland"),
            wayland_display: Some("wayland-0"),
            display: Some(":0"),
        }
        .x11_supported()
    );
    // XWayland inside Wayland session (unset XDG_SESSION_TYPE, WAYLAND_DISPLAY set)
    assert!(
        !LinuxSessionEnv {
            wayland_loop: false,
            session_type: None,
            wayland_display: Some("wayland-0"),
            display: Some(":0"),
        }
        .x11_supported()
    );
    // Pure X11 session (explicit XDG_SESSION_TYPE=x11 wins over stale WAYLAND_DISPLAY)
    assert!(
        LinuxSessionEnv {
            wayland_loop: false,
            session_type: Some("x11"),
            wayland_display: Some("stale"),
            display: Some(":0"),
        }
        .x11_supported()
    );
    // No DISPLAY set
    assert!(
        !LinuxSessionEnv {
            wayland_loop: false,
            session_type: Some("x11"),
            wayland_display: None,
            display: None,
        }
        .x11_supported()
    );
}

#[test]
fn public_api_rejects_calls_when_event_loop_not_running() {
    let expected = if desktop_pointer_supported() {
        DesktopPointerError::NotRunning
    } else {
        DesktopPointerError::Unsupported
    };
    assert_eq!(observe_desktop_pointer(|_| {}).unwrap_err(), expected);

    let app = crate::App::new(crate::AppSpec::new("Pointer", (100.0, 100.0), || (), |_, _| crate::el()));
    let handle = app.handle();
    assert_eq!(handle.observe_desktop_pointer(|_| {}).unwrap_err(), DesktopPointerError::NotRunning);
}