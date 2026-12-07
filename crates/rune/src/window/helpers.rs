//! Small helpers a host shares: covered steps, Wayland detection, screen origin and scale,
//! pointer buttons, gesture phases and touches.

use super::*;

/// What a shown window that can't draw runs for an update, a wake, a due timer or a redraw:
/// covered (an occlusion event, or a drawable refused as occluded), minimised, or waiting out
/// a missed frame. `poll`, due timers and queued input run now, as for a hidden window
/// (`Runtime::hidden_wake`); the view and layout wait, dirty, for the frame that uncovers it,
/// even with an assistive client attached, except on an assistive action, stale first activation,
/// or a programmatic focus request (`Runtime::covered_wake`).
/// Uncovering settles first, so that frame builds once and paints motion where it would have
/// ended, as Core Animation's time-based motion has by the time a covered window shows again.
#[cfg(test)]
#[inline(always)]
pub(crate) fn covered_step<S: 'static>(rt: &mut Runtime<S>) { rt.covered_wake(); }

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_wayland(event_loop: &ActiveEventLoop) -> bool {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(event_loop);
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    {
        let _ = event_loop;
        false
    }
}

/// A window's content top-left in points from the primary display's top-left (see
/// `El::on_screen_layout`), the space an overlay's `OverlayPlacement::Rect` on
/// `DisplayTarget::Primary` is in. Elsewhere than macOS that's desktop pixels from the
/// primary's origin over the window's scale, as `overlay::position` converts the other way.
/// Wayland hides it.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn screen_origin(window: &Window) -> Option<(f32, f32)> {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::content_origin(window);
    #[cfg(not(target_os = "macos"))]
    {
        let p = window.inner_position().ok()?;
        let o = window.primary_monitor().map_or(winit::dpi::PhysicalPosition::new(0, 0), |m| m.position());
        let scale = window.scale_factor();
        Some(((f64::from(p.x - o.x) / scale) as f32, (f64::from(p.y - o.y) / scale) as f32))
    }
}

/// Tells `rt` where `window`'s content is on screen: in points for `El::on_screen_layout`
/// ([`screen_origin`]), and in desktop pixels for `Drag::screen_point`. True when that moved
/// an `El::on_screen_layout` element.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sync_screen_origin_core(rt: &mut RuntimeCore, window: &Window) -> bool {
    rt.set_window_pixels(window.inner_position().ok().map(|p| (p.x, p.y)));
    screen_origin(window).is_some_and(|o| rt.set_window_origin(o))
}

/// The scale an overlay draws at. On macOS, read from the panel AppKit shows, and before it's
/// ordered in from the display holding most of its frame, where it will appear.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn backing_scale(window: &Window) -> f32 {
    #[cfg(target_os = "macos")]
    if let Some(scale) = crate::platform::macos::backing_scale(window) { return scale; }
    window.scale_factor() as f32
}

pub(crate) fn pointer_button(button: MouseButton) -> crate::PointerButton {
    match button {
        MouseButton::Left => crate::PointerButton::Primary,
        MouseButton::Right => crate::PointerButton::Secondary,
        MouseButton::Middle => crate::PointerButton::Middle,
        MouseButton::Back => crate::PointerButton::Back,
        MouseButton::Forward => crate::PointerButton::Forward,
        MouseButton::Other(n) => crate::PointerButton::Other(n),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn gesture_phase(phase: TouchPhase) -> crate::GesturePhase {
    match phase {
        TouchPhase::Started => crate::GesturePhase::Began,
        TouchPhase::Moved => crate::GesturePhase::Moved,
        TouchPhase::Ended | TouchPhase::Cancelled => crate::GesturePhase::Ended,
    }
}

/// Hands a winit touch (a finger, or a pen where the system reports it as one) to the runtime
/// in the view's points at `time` (seconds on a steady clock; on Web, mapped onto the runtime
/// clock from `PointerEvent.timeStamp`).
pub(crate) fn touch_core_at(rt: &mut RuntimeCore, app: &mut dyn AppDriver, touch: &winit::event::Touch, time: f64) {
    let phase = match touch.phase {
        TouchPhase::Started => crate::TouchPhase::Started,
        TouchPhase::Moved => crate::TouchPhase::Moved,
        TouchPhase::Ended => crate::TouchPhase::Ended,
        TouchPhase::Cancelled => crate::TouchPhase::Cancelled,
    };
    #[cfg(target_os = "windows")]
    let pointer = crate::platform::win32::touch_input::current_primary_pointer();
    #[cfg(not(target_os = "windows"))]
    let pointer = crate::runtime::PrimaryPointer::Touch;
    let mapped = rt.map_physical_point(app, touch.location.x, touch.location.y);
    let _dispatched = rt.dispatch_mapped_touch(app, touch.id, phase, mapped, time, pointer);
}

/// Hands a winit touch to the runtime, timed on a clock that starts with the first touch.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn touch_core(rt: &mut RuntimeCore, app: &mut dyn AppDriver, touch: &winit::event::Touch) {
    static START: std::sync::OnceLock<crate::time::Instant> = std::sync::OnceLock::new();
    let time = START.get_or_init(crate::time::now).elapsed().as_secs_f64();
    touch_core_at(rt, app, touch, time);
}
