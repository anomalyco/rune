//! Local pointer event types, W3C Pointer Events Level 3 telemetry, and accessors.

#[cfg(doc)]
use super::{Drag, El, Tx};

/// A press position in window points, suitable for a context-menu anchor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerPress {
    pub x: f32,
    pub y: f32,
}

/// Input device class that originated a [`PointerEvent`] or [`Drag`].
///
/// Stylus and pen input unifies on Rune's hover/pointer routing with `touch() == false` across
/// hosts, while direct finger contacts keep `touch() == true` and scroll-panning. Inverted eraser
/// ends report `PointerKind::Pen` with [`PointerMetrics::eraser`] set to `true`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PointerKind {
    /// A mouse, trackpad, or synthesized keyboard / accessibility pointer.
    #[default]
    Mouse,
    /// A direct finger touch contact.
    Touch,
    /// A stylus or pen (including its inverted eraser end).
    Pen,
}

/// W3C Pointer Events Level 3 telemetry for a [`PointerEvent`] or [`Drag`].
///
/// Reported via [`PointerEvent::metrics`] and [`Drag::metrics`] when the host provides real
/// hardware stylus or touch telemetry. Ordinary mouse input returns `None` so callers can tell
/// genuine hardware pressure and contact geometry apart from synthetic mouse defaults.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerMetrics {
    /// Normalized contact pressure in `[0.0, 1.0]`, or `None` when the hardware does not report
    /// pressure.
    pub pressure: Option<f32>,
    /// Plane angle in degrees in `[-90.0, 90.0]` between the Y–Z plane and the plane containing
    /// the stylus axis and the Y axis (positive tilts right, `+X`).
    pub tilt_x: f32,
    /// Plane angle in degrees in `[-90.0, 90.0]` between the X–Z plane and the plane containing
    /// the stylus axis and the X axis (positive tilts down, `+Y`).
    pub tilt_y: f32,
    /// Clockwise rotation in degrees in `[0.0, 360.0)` around the stylus's major axis.
    pub twist: f32,
    /// `[width, height]` of the contact geometry in logical view points (`>= 0.0`), or `None`
    /// when unreported.
    pub contact_size: Option<[f32; 2]>,
    /// Normalized barrel / airbrush wheel tangential pressure in `[-1.0, 1.0]`, or `None` when
    /// unreported.
    pub tangential_pressure: Option<f32>,
    /// Whether the inverted eraser end of the stylus is active.
    pub eraser: bool,
    /// Whether the primary stylus barrel / side button is held.
    pub barrel: bool,
}

#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Clamps a finite pressure value to `[0.0, 1.0]`; returns `None` for non-finite inputs.
#[inline]
#[doc(hidden)] pub fn sanitize_pressure(v: f32) -> Option<f32> {
    v.is_finite().then(|| clean_zero(v.clamp(0.0, 1.0)))
}

/// Clamps a finite tilt angle in degrees to `[-90.0, 90.0]`; returns `0.0` for non-finite inputs.
#[inline]
#[doc(hidden)] pub fn sanitize_tilt(v: f32) -> f32 {
    if v.is_finite() { clean_zero(v.clamp(-90.0, 90.0)) } else { 0.0 }
}

/// Wraps a finite twist angle in degrees into `[0.0, 360.0)`; returns `0.0` for non-finite inputs.
#[inline]
#[doc(hidden)] pub fn sanitize_twist(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let wrapped = v.rem_euclid(360.0);
    if !wrapped.is_finite() || wrapped >= 360.0 || wrapped == 0.0 { 0.0 } else { wrapped }
}

/// Clamps a finite tangential pressure value to `[-1.0, 1.0]`; returns `None` for non-finite inputs.
#[inline]
#[doc(hidden)] pub fn sanitize_tangential_pressure(v: f32) -> Option<f32> {
    v.is_finite().then(|| clean_zero(v.clamp(-1.0, 1.0)))
}

/// Clamps a finite `[width, height]` pair to non-negative logical points; returns `None` if either
/// axis is non-finite.
#[inline]
#[doc(hidden)] pub fn sanitize_contact_size(width: f32, height: f32) -> Option<[f32; 2]> {
    (width.is_finite() && height.is_finite())
        .then(|| [clean_zero(width.max(0.0)), clean_zero(height.max(0.0))])
}

/// Converts W3C / UIKit spherical stylus angles in radians (`altitude = 0` flat on the surface,
/// `π/2` perpendicular; `azimuth = 0` along `+X`, `π/2` along `+Y`) to `(tilt_x, tilt_y)` in
/// degrees `[-90.0, 90.0]`. Non-finite inputs yield `(0.0, 0.0)`.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "ios"))]
#[doc(hidden)] pub fn altitude_azimuth_to_tilt(altitude_rad: f32, azimuth_rad: f32) -> (f32, f32) {
    if !altitude_rad.is_finite() || !azimuth_rad.is_finite() {
        return (0.0, 0.0);
    }
    let alt = altitude_rad.clamp(0.0, std::f32::consts::FRAC_PI_2);
    let (sin_alt, cos_alt) = alt.sin_cos();
    let (sin_az, cos_az) = azimuth_rad.sin_cos();
    let tilt_x = (cos_az * cos_alt).atan2(sin_alt).to_degrees();
    let tilt_y = (sin_az * cos_alt).atan2(sin_alt).to_degrees();
    (sanitize_tilt(tilt_x), sanitize_tilt(tilt_y))
}

/// Converts Android `MotionEvent` stylus angles in radians (`tilt = 0` perpendicular, `π/2` flat;
/// `orientation = 0` pointing up `-Y`, `+π/2` pointing right `+X`, `±π` pointing down `+Y`) to
/// W3C `(tilt_x, tilt_y)` in degrees `[-90.0, 90.0]`. Non-finite inputs yield `(0.0, 0.0)`.
#[cfg(any(any(test, feature = "test-helpers"), target_os = "android"))]
#[doc(hidden)] pub fn android_tilt_orientation_to_tilt(tilt_rad: f32, orientation_rad: f32) -> (f32, f32) {
    if !tilt_rad.is_finite() || !orientation_rad.is_finite() {
        return (0.0, 0.0);
    }
    let tilt = tilt_rad.clamp(0.0, std::f32::consts::FRAC_PI_2);
    let (sin_t, cos_t) = tilt.sin_cos();
    let (sin_o, cos_o) = orientation_rad.sin_cos();
    let tilt_x = (sin_o * sin_t).atan2(cos_t).to_degrees();
    let tilt_y = (-cos_o * sin_t).atan2(cos_t).to_degrees();
    (sanitize_tilt(tilt_x), sanitize_tilt(tilt_y))
}

impl PointerMetrics {
    /// Creates an empty [`PointerMetrics`] with no pressure, zero tilt/twist, no contact size,
    /// no tangential pressure, and `eraser`/`barrel` clear.
    #[inline]
    pub const fn new() -> Self {
        Self {
            pressure: None,
            tilt_x: 0.0,
            tilt_y: 0.0,
            twist: 0.0,
            contact_size: None,
            tangential_pressure: None,
            eraser: false,
            barrel: false,
        }
    }

    /// Sets normalized contact pressure clamped to `[0.0, 1.0]` (`None` if non-finite).
    #[inline]
    pub fn with_pressure(mut self, pressure: f32) -> Self {
        self.pressure = sanitize_pressure(pressure);
        self
    }

    /// Sets `(tilt_x, tilt_y)` in degrees clamped to `[-90.0, 90.0]` (`0.0` if non-finite).
    #[inline]
    pub fn with_tilt(mut self, tilt_x: f32, tilt_y: f32) -> Self {
        self.tilt_x = sanitize_tilt(tilt_x);
        self.tilt_y = sanitize_tilt(tilt_y);
        self
    }

    /// Sets clockwise barrel rotation in degrees wrapped into `[0.0, 360.0)` (`0.0` if non-finite).
    #[inline]
    pub fn with_twist(mut self, twist: f32) -> Self {
        self.twist = sanitize_twist(twist);
        self
    }

    /// Sets contact geometry `[width, height]` in logical view points (`None` if non-finite).
    #[inline]
    pub fn with_contact_size(mut self, width: f32, height: f32) -> Self {
        self.contact_size = sanitize_contact_size(width, height);
        self
    }

    /// Sets normalized tangential pressure clamped to `[-1.0, 1.0]` (`None` if non-finite).
    #[inline]
    pub fn with_tangential_pressure(mut self, pressure: f32) -> Self {
        self.tangential_pressure = sanitize_tangential_pressure(pressure);
        self
    }

    /// Sets whether the inverted eraser end of the stylus is active.
    #[inline]
    pub const fn with_eraser(mut self, eraser: bool) -> Self {
        self.eraser = eraser;
        self
    }

    /// Sets whether the primary stylus barrel / side button is held.
    #[inline]
    pub const fn with_barrel(mut self, barrel: bool) -> Self {
        self.barrel = barrel;
        self
    }

    /// Returns a copy with all numeric fields finite, normalized, and clamped to W3C ranges.
    #[inline]
    pub fn sanitized(self) -> Self {
        Self {
            pressure: self.pressure.and_then(sanitize_pressure),
            tilt_x: sanitize_tilt(self.tilt_x),
            tilt_y: sanitize_tilt(self.tilt_y),
            twist: sanitize_twist(self.twist),
            contact_size: self.contact_size.and_then(|[w, h]| sanitize_contact_size(w, h)),
            tangential_pressure: self.tangential_pressure.and_then(sanitize_tangential_pressure),
            eraser: self.eraser,
            barrel: self.barrel,
        }
    }

    /// Returns `true` when no telemetry axis or stylus flag is populated.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.pressure.is_none()
            && self.tilt_x == 0.0
            && self.tilt_y == 0.0
            && self.twist == 0.0
            && self.contact_size.is_none()
            && self.tangential_pressure.is_none()
            && !self.eraser
            && !self.barrel
    }

    /// Divides `contact_size` by a positive finite scale divisor (e.g. DPI scale or `Cx::zoom`).
    #[inline]
    #[cfg_attr(not(any(test, target_os = "windows", target_arch = "wasm32")), allow(dead_code))]
    #[doc(hidden)] pub fn div_contact_size(mut self, divisor: f32) -> Self {
        if divisor.is_finite() && divisor > 0.0
            && let Some([w, h]) = self.contact_size
        {
            self.contact_size = sanitize_contact_size(w / divisor, h / divisor);
        }
        self
    }
}

/// Internal telemetry bundle shared by [`PointerEvent`], [`Drag`], and runtime pointer state.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct PointerTelemetry {
    pub kind: PointerKind,
    pub id: u64,
    pub metrics: Option<PointerMetrics>,
}

impl PointerTelemetry {
    #[inline]
    #[doc(hidden)] pub const fn mouse() -> Self {
        Self { kind: PointerKind::Mouse, id: 0, metrics: None }
    }

    #[inline]
    #[cfg_attr(not(any(test, target_os = "android", target_os = "ios", target_os = "windows", target_arch = "wasm32")), allow(dead_code))]
    #[doc(hidden)] pub const fn mouse_with_id(id: u64) -> Self {
        Self { kind: PointerKind::Mouse, id, metrics: None }
    }

    #[inline]
    #[doc(hidden)] pub const fn touch(id: u64, metrics: Option<PointerMetrics>) -> Self {
        Self { kind: PointerKind::Touch, id, metrics }
    }

    #[inline]
    #[cfg_attr(not(any(test, target_os = "windows")), allow(dead_code))]
    #[doc(hidden)] pub const fn pen(id: u64, metrics: Option<PointerMetrics>) -> Self {
        Self { kind: PointerKind::Pen, id, metrics }
    }

    #[inline]
    #[doc(hidden)] pub fn sanitized(self) -> Self {
        Self {
            kind: self.kind,
            id: self.id,
            metrics: match self.kind {
                PointerKind::Mouse => None,
                PointerKind::Touch | PointerKind::Pen => self.metrics.map(PointerMetrics::sanitized),
            },
        }
    }
}

/// Where the pointer is, for [`El::on_pointer_move_local`],
/// [`El::on_secondary_press_local`], [`El::on_any_press`], [`El::on_drop_move`],
/// [`Tx::press_point`] and [`Tx::drop_point`]: `x`, `y`, `w` and `h` in the element's own
/// layout points, as [`Drag`] gives them (`x` and `y` from its top-left as drawn, divided by
/// any scale it draws at, so they hold on a zoomed canvas, and `w` and `h` as its laid-out
/// size in the same units), the same point in window points for a context menu's anchor, and
/// whether any mouse button is currently held down.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointerEvent {
    pub x: f32,
    pub y: f32,
    /// The element's width in its own layout points (same units as `x`, matching [`Drag::w`]).
    pub w: f32,
    /// The element's height in its own layout points (same units as `y`, matching [`Drag::h`]).
    pub h: f32,
    pub window_x: f32,
    pub window_y: f32,
    /// Whether any mouse button is currently held down anywhere in the window (cleared on
    /// release and [`crate::Runtime::cancel_pointer`], including when the element under
    /// button-down was removed before release).
    pub pressing: bool,
    /// Pointer device class, identifier, and optional W3C Pointer Events Level 3 telemetry.
    #[doc(hidden)] pub telemetry: PointerTelemetry,
}

impl PointerEvent {
    /// The point in window points, as `on_pointer_move` and `on_secondary_press` give it: a
    /// popup or context menu's anchor.
    pub fn window(&self) -> PointerPress {
        PointerPress { x: self.window_x, y: self.window_y }
    }

    /// Whether this event originated from direct finger touch input (a finger tap, drag, or long
    /// press). Returns `false` for mouse moves and clicks, stylus/pen input
    /// ([`PointerKind::Pen`]), keyboard or accessibility context menus, and OS file drags.
    pub fn touch(&self) -> bool {
        self.telemetry.kind == PointerKind::Touch
    }

    /// The input device class that produced this event (`Mouse`, `Touch`, or `Pen`).
    #[inline]
    pub fn pointer_kind(&self) -> PointerKind {
        self.telemetry.kind
    }

    /// Stable host-assigned pointer identifier (`0` when unreported, such as synthetic or default
    /// mouse events).
    #[inline]
    pub fn pointer_id(&self) -> u64 {
        self.telemetry.id
    }

    /// Optional W3C Pointer Events Level 3 stylus/touch telemetry (`None` for mouse input and
    /// hosts that report no extra measurements).
    #[inline]
    pub fn metrics(&self) -> Option<PointerMetrics> {
        self.telemetry.metrics
    }

    /// Tags this event as touch (`true`) or non-touch (`false`), preserving [`PointerKind::Pen`]
    /// and its metrics when `touch == false`.
    #[inline]
    #[doc(hidden)] pub fn with_touch(mut self, touch: bool) -> Self {
        if touch {
            self.telemetry.kind = PointerKind::Touch;
        } else if self.telemetry.kind == PointerKind::Touch {
            self.telemetry = PointerTelemetry::mouse();
        }
        self
    }

    /// Resets telemetry to default [`PointerKind::Mouse`] for synthetic keyboard, accessibility,
    /// and OS file-drop events.
    #[inline]
    #[doc(hidden)] pub fn with_mouse(mut self) -> Self {
        self.telemetry = PointerTelemetry::mouse();
        self
    }
}

impl super::Drag {
    /// The input device class that originated this gesture (`Mouse`, `Touch`, or `Pen`).
    #[inline]
    pub fn pointer_kind(&self) -> PointerKind {
        self.telemetry.kind
    }

    /// Stable host-assigned pointer identifier (`0` when unreported).
    #[inline]
    pub fn pointer_id(&self) -> u64 {
        self.telemetry.id
    }

    /// Optional W3C Pointer Events Level 3 stylus/touch telemetry sampled for this drag phase
    /// (`None` for mouse drags and hosts that report no extra measurements).
    #[inline]
    pub fn metrics(&self) -> Option<PointerMetrics> {
        self.telemetry.metrics
    }
}
impl PointerEvent {
    #[doc(hidden)]
    pub const fn from_parts(x: f32, y: f32, w: f32, h: f32, window_x: f32, window_y: f32, pressing: bool, telemetry: PointerTelemetry) -> Self {
        Self { x, y, w, h, window_x, window_y, pressing, telemetry }
    }
}
