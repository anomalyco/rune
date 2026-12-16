//! When the input a handler runs for arrived (`Tx::input_time`). A host dispatches each input
//! event inside a scope holding its arrival time; the runtime stamps the actions that event
//! queues with it, and each handler sees its own action's stamp.

use std::cell::Cell;

use crate::time::Instant;

thread_local! {
    static CURRENT: Cell<Option<Instant>> = const { Cell::new(None) };
    static LAST: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// When this thread's windows last took an input event (a key, the pointer, a wheel, a touch,
/// a file drag/drop or a gesture) from the platform: the moment it was dispatched, not its
/// `Tx::input_time`, so input dispatched after a frame is always later than that frame. `None`
/// before any.
pub fn last_input() -> Option<Instant> { LAST.with(Cell::get) }

/// Records `at` as the latest live input dispatch time for [`last_input`].
pub(crate) fn record_last(at: Instant) { LAST.with(|c| c.set(Some(at))); }

/// A scope for live host input delivered outside a winit `WindowEvent`
/// (native file drag-and-drop steps, Wayland layer-shell input, browser DOM input), stamped now
/// and recorded for [`last_input`].
pub(crate) fn arrived_now() -> Scope {
    let now = crate::time::turn_now();
    record_last(now);
    scope(Some(now))
}

/// Whether a browser `dom_event` `kind` is live user input that stamps `Tx::input_time` and
/// [`last_input`]. (`"touch_hold"` is stamped separately only when it fires a hold.)
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn is_web_dom_input(kind: &str) -> bool {
    matches!(
        kind,
        "edit" | "preedit" | "selection" | "ime" | "secure" | "secure_replace" | "autofill"
            | "key" | "tab_enter" | "paste" | "a11y_press" | "a11y_link" | "a11y_custom" | "a11y_value" | "leave" | "wheel_page" | "hover" | "pointer_motion"
            | "file_drag_over" | "file_drag_leave" | "file_drop"
    )
}

/// The arrival time of the input being dispatched on this thread, if any.
pub(crate) fn current() -> Option<Instant> { CURRENT.with(Cell::get) }

/// Holds an arrival time until dropped, then restores the one before it.
#[must_use]
pub(crate) struct Scope(Option<Instant>);

/// Dispatch with `at` as the input's arrival time (`None` for work no input caused).
pub(crate) fn scope(at: Option<Instant>) -> Scope { Scope(CURRENT.with(|c| c.replace(at))) }

impl Drop for Scope {
    fn drop(&mut self) { CURRENT.with(|c| c.set(self.0)); }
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
/// timestamp of the `NSEvent` AppKit is dispatching, when it is that kind of event; else now.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn arrived(event: &winit::event::WindowEvent) -> Option<Scope> {
    let kind = Kind::of(event)?;
    if let Some(given) = person_input(event) {
        crate::marks::first_input(given);
    }
    let now = crate::time::turn_now();
    LAST.with(|c| c.set(Some(now)));
    Some(scope(Some(native(kind).unwrap_or(now))))
}

/// The kind of input a person gave, for the startup spans' `startup.input.first`: a key or button
/// pressed, a wheel turned, a touch begun, a gesture or a file dropped. A window that shows under
/// the pointer gets moves, and modifier syncs as it takes focus, without anyone acting: those
/// don't count, nor do synthetic key presses or a file dragged over.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn person_input(event: &winit::event::WindowEvent) -> Option<&'static str> {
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
fn native(kind: Kind) -> Option<Instant> {
    use rune_objc::app_kit::{NSApplication, NSEventType as T};
    use rune_objc::autoreleasepool;
    use rune_objc::foundation::{NSProcessInfo, NSThread};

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

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
fn native(_: Kind) -> Option<Instant> { None }

/// The `Instant` of an `NSEvent` timestamp, in seconds since boot like `uptime`, the system
/// uptime read at `now`. Both count `mach_absolute_time`, as `Instant` does on macOS. An
/// event stamped after `uptime` (or unreadable) arrived `now`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn since_boot(now: Instant, uptime: f64, timestamp: f64) -> Instant {
    let age = uptime - timestamp;
    if !age.is_finite() || age <= 0.0 { return now; }
    now.checked_sub(std::time::Duration::from_secs_f64(age)).unwrap_or(now)
}

#[cfg(test)]
#[path = "time_tests.rs"]
mod tests;
