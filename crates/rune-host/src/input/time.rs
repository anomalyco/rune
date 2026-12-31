//! When the input a handler runs for arrived (`Tx::input_time`). A host dispatches each input
//! event inside a scope holding its arrival time; the runtime stamps the actions that event
//! queues with it, and each handler sees its own action's stamp.

use crate::time::Instant;

pub use rune_core::input_scope::time::last_input;
#[doc(hidden)] pub use rune_core::input_scope::time::{current, scope};
#[cfg_attr(any(target_os = "ios", target_os = "android"), allow(unused_imports))]
#[doc(hidden)] pub use rune_core::input_scope::time::{Scope, arrived_now, record_last};

/// Whether a browser `dom_event` `kind` is live user input that stamps `Tx::input_time` and
/// [`last_input`]. (`"touch_hold"` is stamped separately only when it fires a hold.)
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn is_web_dom_input(kind: &str) -> bool {
    matches!(
        kind,
        "edit" | "preedit" | "selection" | "ime" | "secure" | "secure_replace" | "autofill"
            | "key" | "tab_enter" | "paste" | "a11y_press" | "a11y_link" | "a11y_custom" | "a11y_value" | "leave" | "wheel_page" | "hover" | "pointer_motion"
            | "file_drag_over" | "file_drag_leave" | "file_drop"
    )
}

/// The input events whose handlers see an arrival time.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Key,
    Mouse,
    Wheel,
    Touch,
    Magnify,
    Rotate,
    SmartMagnify,
    Files,
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
impl Kind {
    fn of(event: &winit::event::WindowEvent) -> Option<Self> {
        use winit::event::WindowEvent as E;
        Some(match event {
            E::KeyboardInput { .. } | E::ModifiersChanged(_) | E::Ime(_) => Kind::Key,
            E::MouseInput { .. } | E::CursorMoved { .. } | E::CursorLeft { .. } => Kind::Mouse,
            E::MouseWheel { .. } => Kind::Wheel,
            E::Touch(_) => Kind::Touch,
            E::PinchGesture { .. } => Kind::Magnify,
            E::RotationGesture { .. } => Kind::Rotate,
            E::DoubleTapGesture { .. } => Kind::SmartMagnify,
            E::HoveredFile(_) | E::DroppedFile(_) | E::HoveredFileCancelled => Kind::Files,
            _ => return None,
        })
    }
}

/// A scope for dispatching `event` when it is input, holding when it arrived: on macOS the
/// timestamp of the `NSEvent` AppKit is dispatching, when it is that kind of event; on Linux/BSD
/// the Wayland or X11 display-server timestamp when it aligns with `CLOCK_MONOTONIC`; else now.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn arrived(event: &winit::event::WindowEvent) -> Option<Scope> {
    let kind = Kind::of(event)?;
    if let Some(given) = person_input(event) {
        crate::marks::first_input(given);
    }
    let now = crate::time::turn_now();
    record_last(now);
    Some(scope(Some(native(kind, event).unwrap_or(now))))
}

/// The kind of input a person gave, for the startup spans' `startup.input.first`: a key or button
/// pressed, a wheel turned, a touch begun, a gesture or a file dropped. A window that shows under
/// the pointer gets moves, and modifier syncs as it takes focus, without anyone acting: those
/// don't count, nor do synthetic key presses or a file dragged over.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn person_input(event: &winit::event::WindowEvent) -> Option<&'static str> {
    use winit::event::{ElementState, TouchPhase, WindowEvent as E};
    Some(match event {
        E::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } if event.state == ElementState::Pressed => "key",
        E::MouseInput {
            state: ElementState::Pressed,
            ..
        } => "press",
        E::MouseWheel { .. } => "wheel",
        E::Touch(touch) if touch.phase == TouchPhase::Started => "touch",
        E::PinchGesture { .. } | E::RotationGesture { .. } | E::DoubleTapGesture { .. } => {
            "gesture"
        }
        E::DroppedFile(_) => "drop",
        _ => return None,
    })
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn native(kind: Kind, event: &winit::event::WindowEvent) -> Option<Instant> {
    use rune_objc::app_kit::{NSApplication, NSEventType as T};
    use rune_objc::autoreleasepool;
    use rune_objc::foundation::{NSProcessInfo, NSThread};
    use winit::event::WindowEvent as E;

    // Prefer the `NSEvent.timestamp` captured directly on the `WindowEvent` so events queued or
    // deferred across a turn keep their own arrival time even after `NSApp.currentEvent` moves on.
    let event_stamp = match event {
        E::KeyboardInput { time, .. }
        | E::MouseInput { time, .. }
        | E::CursorMoved { time, .. }
        | E::MouseWheel { time, .. } => {
            time.map(|d| d.as_secs_f64()).filter(|&s| s.is_finite() && s > 0.0)
        }
        _ => None,
    };
    if let Some(timestamp) = event_stamp {
        return Some(since_boot(crate::time::now(), NSProcessInfo::process_info().system_uptime(), timestamp));
    }

    if !NSThread::is_main_thread() {
        return None;
    }
    let (ty, timestamp) = autoreleasepool(|| {
        // SAFETY: `NSThread::is_main_thread()` verified we are on the AppKit main thread.
        let app = unsafe { NSApplication::shared_application() };
        let event = app.current_event()?;
        Some((event.event_type(), event.timestamp()))
    })?;
    let matches = match kind {
        Kind::Key => matches!(ty, T::KeyDown | T::KeyUp | T::FlagsChanged),
        Kind::Mouse => matches!(ty, T::LeftMouseDown | T::LeftMouseUp | T::RightMouseDown | T::RightMouseUp
            | T::OtherMouseDown | T::OtherMouseUp | T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged
            | T::OtherMouseDragged | T::MouseExited),
        Kind::Wheel => ty == T::ScrollWheel,
        Kind::Magnify => ty == T::Magnify,
        Kind::Rotate => ty == T::Rotate,
        Kind::SmartMagnify => ty == T::SmartMagnify,
        Kind::Touch | Kind::Files => false,
    };
    // The uptime is read after the event, so never before its timestamp.
    matches.then(|| since_boot(crate::time::now(), NSProcessInfo::process_info().system_uptime(), timestamp))
}

/// Wayland and X11 attach 32-bit wrapping millisecond timestamps to keys, pointer buttons,
/// pointer moves, and wheel events, so input queued behind a slow frame keeps the time it was
/// made when the display server uses `CLOCK_MONOTONIC`.
#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn native(_: Kind, event: &winit::event::WindowEvent) -> Option<Instant> {
    use winit::event::WindowEvent as E;
    let (E::KeyboardInput { time, .. }
    | E::MouseInput { time, .. }
    | E::CursorMoved { time, .. }
    | E::MouseWheel { time, .. }) = event
    else {
        return None;
    };
    let stamp = u32::try_from((*time)?.as_millis()).ok()?;
    // Read `CLOCK_MONOTONIC` after the event arrived and before `Instant::now()` so preemption
    // between the two reads never pushes the mapped instant earlier than the actual event.
    let clock_ns = crate::frame::host_clock::now_ns();
    if clock_ns == 0 {
        return None;
    }
    let now = crate::time::now();
    since_server_ms(now, (clock_ns / 1_000_000) as u32, stamp)
}

#[cfg(not(unix))]
fn native(_: Kind, _: &winit::event::WindowEvent) -> Option<Instant> { None }

/// Maximum accepted age of a display-server millisecond timestamp relative to `CLOCK_MONOTONIC`.
#[cfg_attr(
    not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))),
    allow(dead_code)
)]
const MAX_SERVER_STAMP_AGE_MS: u32 = 10_000;

/// Maps a display server's 32-bit wrapping millisecond `stamp` onto `Instant`, given a
/// `CLOCK_MONOTONIC` millisecond reading `clock` taken at `now`.
///
/// Mainstream Wayland compositors and Xorg/Xwayland stamp input with `CLOCK_MONOTONIC`, but
/// neither protocol mandates that epoch, and `0` denotes X11 `CurrentTime` or an untimestamped
/// virtual-input event. Returns `None` for `0`, timestamps ahead of `clock`, timestamps more than
/// 10 s behind `clock`, or when `now` cannot represent `now - age`, so callers fall back to `now`
/// without panicking or jumping backward across unrelated epochs.
#[cfg_attr(
    not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")))),
    allow(dead_code)
)]
#[doc(hidden)] pub fn since_server_ms(now: Instant, clock: u32, stamp: u32) -> Option<Instant> {
    if stamp == 0 {
        return None;
    }
    let age = clock.wrapping_sub(stamp);
    if age > MAX_SERVER_STAMP_AGE_MS {
        return None;
    }
    now.checked_sub(std::time::Duration::from_millis(u64::from(age)))
}

/// The `Instant` of an `NSEvent` timestamp, in seconds since boot like `uptime`, the system
/// uptime read at `now`. Both count `mach_absolute_time`, as `Instant` does on macOS. An
/// event stamped after `uptime` (or unreadable) arrived `now`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn since_boot(now: Instant, uptime: f64, timestamp: f64) -> Instant {
    let age = uptime - timestamp;
    if !age.is_finite() || age <= 0.0 { return now; }
    now.checked_sub(std::time::Duration::from_secs_f64(age)).unwrap_or(now)
}
