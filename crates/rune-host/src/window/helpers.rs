//! Small helpers a host shares: covered steps, Wayland detection, screen origin and scale,
//! pointer buttons, gesture phases and touches.

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use super::*;

/// What a shown window that can't draw runs for an update, a wake, a due timer or a redraw:
/// covered (an occlusion event, or a drawable refused as occluded), minimised, or waiting out
/// a missed frame. `poll`, due timers and queued input run now, as for a hidden window
/// (`Runtime::hidden_wake`); the view and layout wait, dirty, for the frame that uncovers it,
/// even with an assistive client attached, except on an assistive action, stale first activation,
/// or a programmatic focus request (`Runtime::covered_wake`).
/// Uncovering settles first, so that frame builds once and paints motion where it would have
/// ended, as Core Animation's time-based motion has by the time a covered window shows again.
#[cfg(any(test, feature = "test-hooks"))]
#[inline(always)]
#[doc(hidden)] pub fn covered_step<S: 'static>(rt: &mut Runtime<S>) { rt.covered_wake(); }

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn is_wayland(event_loop: &ActiveEventLoop) -> bool {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    return winit::platform::wayland::ActiveEventLoopExtWayland::is_wayland(event_loop);
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    {
        let _ = event_loop;
        false
    }
}

/// Converts a window's physical client top-left `inner` into logical points relative to the
/// primary display's physical origin `primary` at display `scale`.
#[cfg(any(test, feature = "test-hooks", not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios", target_os = "android"))))]
#[inline]
#[doc(hidden)] pub fn screen_origin_from_position(
    inner: (i32, i32),
    primary: (i32, i32),
    scale: f64,
) -> (f32, f32) {
    (
        ((f64::from(inner.0) - f64::from(primary.0)) / scale) as f32,
        ((f64::from(inner.1) - f64::from(primary.1)) / scale) as f32,
    )
}

#[cfg(not(any(target_arch = "wasm32", target_os = "macos", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn screen_origin_for(window: &Window, inner: (i32, i32)) -> (f32, f32) {
    // The primary monitor's top-left is always (0, 0) in Win32 virtual-screen coordinates; skip
    // `primary_monitor()` (`GetMonitorInfoW` / `GetDpiForMonitor` / `EnumDisplaySettingsExW`).
    #[cfg(target_os = "windows")]
    let primary = (0, 0);
    #[cfg(not(target_os = "windows"))]
    let primary = {
        let o = window
            .primary_monitor()
            .map_or(winit::dpi::PhysicalPosition::new(0, 0), |m| m.position());
        (o.x, o.y)
    };
    screen_origin_from_position(inner, primary, window.scale_factor())
}

/// A window's content top-left in points from the primary display's top-left (see
/// `El::on_screen_layout`), the space an overlay's `OverlayPlacement::Rect` on
/// `DisplayTarget::Primary` is in. Elsewhere than macOS that's desktop pixels from the
/// primary's origin over the window's scale, as `overlay::position` converts the other way.
/// Wayland hides it.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub fn screen_origin(window: &Window) -> Option<(f32, f32)> {
    #[cfg(target_os = "macos")]
    return crate::platform::macos::content_origin(window);
    #[cfg(not(target_os = "macos"))]
    {
        let p = window.inner_position().ok()?;
        Some(screen_origin_for(window, (p.x, p.y)))
    }
}

/// Tells `rt` where `window`'s content is on screen: in points for `El::on_screen_layout`
/// ([`screen_origin`]), and in desktop pixels for `Drag::screen_point`. True when that moved
/// an `El::on_screen_layout` element.
///
/// Queries `window.inner_position()` once on non-macOS hosts so X11 moves and resizes avoid a
/// duplicate synchronous `XTranslateCoordinates` round trip.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn sync_screen_origin_core(rt: &mut RuntimeCore, window: &Window) -> bool {
    #[cfg(target_os = "macos")]
    {
        rt.set_window_pixels(window.inner_position().ok().map(|p| (p.x, p.y)));
        screen_origin(window).is_some_and(|o| rt.set_window_origin(o))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let pos = window.inner_position().ok().map(|p| (p.x, p.y));
        rt.set_window_pixels(pos);
        pos.is_some_and(|p| rt.set_window_origin(screen_origin_for(window, p)))
    }
}

/// The scale an overlay draws at. On macOS, read from the panel AppKit shows, and before it's
/// ordered in from the display holding most of its frame, where it will appear.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn backing_scale(window: &Window) -> f32 {
    #[cfg(target_os = "macos")]
    if let Some(scale) = crate::platform::macos::backing_scale(window) { return scale; }
    window.scale_factor() as f32
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn pointer_button(button: MouseButton) -> crate::PointerButton {
    match button {
        MouseButton::Left => crate::PointerButton::Primary,
        MouseButton::Right => crate::PointerButton::Secondary,
        MouseButton::Middle => crate::PointerButton::Middle,
        MouseButton::Back => crate::PointerButton::Back,
        MouseButton::Forward => crate::PointerButton::Forward,
        MouseButton::Other(n) => crate::PointerButton::Other(n),
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn gesture_step(phase: TouchPhase) -> (crate::GesturePhase, bool) {
    crate::input::host_events::gesture_step(phase)
}

/// Extracts normalized pressure in `[0.0, 1.0]` from a `winit::event::Force`, returning `None`
/// for absent, non-finite, or uncalibrated zero-max readings.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn winit_force_to_pressure(force: Option<winit::event::Force>) -> Option<f32> {
    let raw = match force? {
        winit::event::Force::Normalized(v) => v as f32,
        winit::event::Force::Calibrated { force, max_possible_force, .. } => {
            if !force.is_finite() || !max_possible_force.is_finite() || max_possible_force <= 0.0 {
                return None;
            }
            (force / max_possible_force) as f32
        }
    };
    raw.is_finite().then(|| {
        let clamped = raw.clamp(0.0, 1.0);
        if clamped == 0.0 { 0.0 } else { clamped }
    })
}

/// Hands a winit touch (a finger, or a pen where the system reports it as one) to the runtime
/// in the view's points at `time` (seconds on a steady clock; on Web, mapped onto the runtime
/// clock from `PointerEvent.timeStamp`).
///
/// Stylus and non-touch pointer samples (`PointerKind::Pen` / `PointerKind::Mouse`, such as
/// Windows `WM_POINTER* PT_PEN`) unify on hover/pointer routing with `touch() == false`, while
/// direct finger touches keep `touch() == true` and scroll-panning.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn touch_core_at(rt: &mut RuntimeCore, app: &mut dyn AppDriver, touch: &winit::event::Touch, time: f64) {
    let phase = match touch.phase {
        TouchPhase::Started => crate::TouchPhase::Started,
        TouchPhase::Moved => crate::TouchPhase::Moved,
        TouchPhase::Ended => crate::TouchPhase::Ended,
        TouchPhase::Cancelled => crate::TouchPhase::Cancelled,
    };
    let fallback_pressure = winit_force_to_pressure(touch.force);
    #[cfg(target_os = "windows")]
    let (pointer, telemetry) = match rt.scoped_pointer_telemetry() {
        Some(scoped) => (
            if scoped.kind == crate::PointerKind::Touch {
                crate::runtime::PrimaryPointer::Touch
            } else {
                crate::runtime::PrimaryPointer::Hover
            },
            scoped,
        ),
        None => crate::platform::win32::touch_input::current_touch_telemetry(
            touch.id,
            phase,
            fallback_pressure,
            rt.input_scale(),
        ),
    };
    #[cfg(not(target_os = "windows"))]
    let (pointer, telemetry) = match rt.scoped_pointer_telemetry() {
        Some(scoped) => (
            if scoped.kind == crate::PointerKind::Touch {
                crate::runtime::PrimaryPointer::Touch
            } else {
                crate::runtime::PrimaryPointer::Hover
            },
            scoped,
        ),
        None => (
            crate::runtime::PrimaryPointer::Touch,
            crate::el::PointerTelemetry::touch(
                touch.id,
                fallback_pressure.map(|p| crate::PointerMetrics::new().with_pressure(p)),
            ),
        ),
    };
    let mapped = rt.map_physical_point(app, touch.location.x, touch.location.y);
    if telemetry.kind != crate::PointerKind::Touch {
        let _dispatched = rt.dispatch_mapped_phased_pointer(app, phase, mapped, telemetry);
    } else {
        let _dispatched = rt.with_pointer_telemetry(telemetry, |rt| {
            rt.dispatch_mapped_touch(app, touch.id, phase, mapped, time, pointer)
        });
    }
}

/// Hands a winit touch to the runtime, timed on a clock that starts with the first touch.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn touch_core(rt: &mut RuntimeCore, app: &mut dyn AppDriver, touch: &winit::event::Touch) {
    static START: std::sync::OnceLock<crate::time::Instant> = std::sync::OnceLock::new();
    let time = START.get_or_init(crate::time::now).elapsed().as_secs_f64();
    touch_core_at(rt, app, touch, time);
}

#[cfg(test)]
mod tests {
    use super::screen_origin_from_position;

    #[test]
    fn screen_origin_from_position_scales_offsets_without_i32_overflow() {
        assert_eq!(screen_origin_from_position((0, 0), (0, 0), 1.0), (0.0, 0.0));
        assert_eq!(screen_origin_from_position((2560, 120), (1920, 0), 2.0), (320.0, 60.0));
        assert_eq!(screen_origin_from_position((-960, -240), (0, 0), 1.5), (-640.0, -160.0));
        let extreme = screen_origin_from_position((i32::MAX, i32::MIN), (i32::MIN, i32::MAX), 1.0);
        assert!(extreme.0.is_finite() && extreme.0 > 0.0);
        assert!(extreme.1.is_finite() && extreme.1 < 0.0);
    }
}
