//! Pure Android `MotionEvent` action-to-phase mapping, W3C Pointer Events Level 3 stylus/touch
//! telemetry conversion, and coordinate/timing conversion helpers.
//!
//! Compiled on every target so host unit tests verify Android touch and stylus translation
//! without a device.

use crate::el::{PointerKind, PointerMetrics, PointerTelemetry};
use crate::TouchPhase;

/// Bitmask extracting the action code from a raw `MotionEvent.getAction()` integer.
pub(crate) const ACTION_MASK: i32 = 0xff;
/// Primary pointer touched the screen (`MotionEvent.ACTION_DOWN`).
pub(crate) const ACTION_DOWN: i32 = 0;
/// Last pointer lifted from the screen (`MotionEvent.ACTION_UP`).
pub(crate) const ACTION_UP: i32 = 1;
/// Active pointer(s) moved (`MotionEvent.ACTION_MOVE`).
pub(crate) const ACTION_MOVE: i32 = 2;
/// Gesture cancelled by Android (`MotionEvent.ACTION_CANCEL`).
pub(crate) const ACTION_CANCEL: i32 = 3;
/// Movement outside the window bounds (`MotionEvent.ACTION_OUTSIDE`); ignored as touch.
#[cfg(test)]
pub(crate) const ACTION_OUTSIDE: i32 = 4;
/// Non-primary pointer touched the screen (`MotionEvent.ACTION_POINTER_DOWN`).
pub(crate) const ACTION_POINTER_DOWN: i32 = 5;
/// Non-primary pointer lifted from the screen (`MotionEvent.ACTION_POINTER_UP`).
pub(crate) const ACTION_POINTER_UP: i32 = 6;
/// Hover move without contact (`MotionEvent.ACTION_HOVER_MOVE`).
pub(crate) const ACTION_HOVER_MOVE: i32 = 7;
/// Non-touch scroll (`MotionEvent.ACTION_SCROLL`); ignored as touch.
#[cfg(test)]
pub(crate) const ACTION_SCROLL: i32 = 8;
/// Hover enter (`MotionEvent.ACTION_HOVER_ENTER`).
pub(crate) const ACTION_HOVER_ENTER: i32 = 9;
/// Hover exit (`MotionEvent.ACTION_HOVER_EXIT`).
pub(crate) const ACTION_HOVER_EXIT: i32 = 10;

/// Android API 33+ `MotionEvent.FLAG_CANCELED` (`0x20`): indicates an `ACTION_UP` or
/// `ACTION_POINTER_UP` ends a gesture cancelled by the system (for example palm rejection or a
/// system gesture), so it must not fire a tap.
pub(crate) const FLAG_CANCELED: i32 = 0x20;

/// `MotionEvent.TOOL_TYPE_UNKNOWN` (0).
#[cfg(test)]
pub(crate) const TOOL_TYPE_UNKNOWN: i32 = 0;
/// `MotionEvent.TOOL_TYPE_FINGER` (1).
pub(crate) const TOOL_TYPE_FINGER: i32 = 1;
/// `MotionEvent.TOOL_TYPE_STYLUS` (2).
pub(crate) const TOOL_TYPE_STYLUS: i32 = 2;
/// `MotionEvent.TOOL_TYPE_MOUSE` (3).
pub(crate) const TOOL_TYPE_MOUSE: i32 = 3;
/// `MotionEvent.TOOL_TYPE_ERASER` (4) — inverted eraser end of a stylus.
pub(crate) const TOOL_TYPE_ERASER: i32 = 4;

/// `MotionEvent.BUTTON_PRIMARY` (`1 << 0` = 1) — primary (left) mouse button.
pub(crate) const BUTTON_PRIMARY: i32 = 1 << 0;
/// `MotionEvent.BUTTON_SECONDARY` (`1 << 1` = 2) — secondary (right) mouse button.
pub(crate) const BUTTON_SECONDARY: i32 = 1 << 1;
/// `MotionEvent.BUTTON_TERTIARY` (`1 << 2` = 4) — tertiary (middle) mouse button.
pub(crate) const BUTTON_TERTIARY: i32 = 1 << 2;
/// `MotionEvent.BUTTON_BACK` (`1 << 3` = 8) — mouse back button.
pub(crate) const BUTTON_BACK: i32 = 1 << 3;
/// `MotionEvent.BUTTON_FORWARD` (`1 << 4` = 16) — mouse forward button.
pub(crate) const BUTTON_FORWARD: i32 = 1 << 4;
/// `MotionEvent.BUTTON_STYLUS_PRIMARY` (`1 << 5` = 32) — primary stylus barrel button.
pub(crate) const BUTTON_STYLUS_PRIMARY: i32 = 1 << 5;

/// Bitmask of all Android mouse buttons mapped to Rune [`crate::PointerButton`]s.
pub(crate) const MOUSE_BUTTON_MASK: i32 =
    BUTTON_PRIMARY | BUTTON_SECONDARY | BUTTON_TERTIARY | BUTTON_BACK | BUTTON_FORWARD;

/// Deterministic mapping table from Android `MotionEvent.BUTTON_*` bits to [`crate::PointerButton`].
const MOUSE_BUTTONS: [(i32, crate::PointerButton); 5] = [
    (BUTTON_PRIMARY, crate::PointerButton::Primary),
    (BUTTON_SECONDARY, crate::PointerButton::Secondary),
    (BUTTON_TERTIARY, crate::PointerButton::Middle),
    (BUTTON_BACK, crate::PointerButton::Back),
    (BUTTON_FORWARD, crate::PointerButton::Forward),
];

/// Fallback scroll step in logical dp per unit `AXIS_VSCROLL` / `AXIS_HSCROLL` when
/// `ViewConfiguration.getScaledVerticalScrollFactor()` / `getScaledHorizontalScrollFactor()`
/// is unavailable (API < 26 or non-positive), matching Android's 64 dp default.
pub(crate) const DEFAULT_SCROLL_FACTOR_DP: f32 = 64.0;

// Android API 24+ `android.view.PointerIcon.TYPE_*` constants.
pub(crate) const POINTER_ICON_NULL: i32 = 0;
pub(crate) const POINTER_ICON_ARROW: i32 = 1000;
pub(crate) const POINTER_ICON_HAND: i32 = 1002;
pub(crate) const POINTER_ICON_HELP: i32 = 1003;
pub(crate) const POINTER_ICON_WAIT: i32 = 1004;
pub(crate) const POINTER_ICON_CELL: i32 = 1006;
pub(crate) const POINTER_ICON_CROSSHAIR: i32 = 1007;
pub(crate) const POINTER_ICON_TEXT: i32 = 1008;
pub(crate) const POINTER_ICON_ALIAS: i32 = 1010;
pub(crate) const POINTER_ICON_COPY: i32 = 1011;
pub(crate) const POINTER_ICON_NO_DROP: i32 = 1012;
pub(crate) const POINTER_ICON_ALL_SCROLL: i32 = 1013;
pub(crate) const POINTER_ICON_HORIZONTAL_DOUBLE_ARROW: i32 = 1014;
pub(crate) const POINTER_ICON_VERTICAL_DOUBLE_ARROW: i32 = 1015;
pub(crate) const POINTER_ICON_TOP_RIGHT_DIAGONAL_DOUBLE_ARROW: i32 = 1016;
pub(crate) const POINTER_ICON_TOP_LEFT_DIAGONAL_DOUBLE_ARROW: i32 = 1017;
pub(crate) const POINTER_ICON_ZOOM_IN: i32 = 1018;
pub(crate) const POINTER_ICON_ZOOM_OUT: i32 = 1019;
pub(crate) const POINTER_ICON_GRAB: i32 = 1020;
pub(crate) const POINTER_ICON_GRABBING: i32 = 1021;

/// Raw hover action decoded from an Android `MotionEvent`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HoverAction {
    /// `ACTION_HOVER_ENTER` or `ACTION_HOVER_MOVE`.
    Move,
    /// `ACTION_HOVER_EXIT`.
    Exit,
}

/// Raw Android `MotionEvent` touch/hover sample forwarded over JNI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RawAndroidTouch {
    pub action: i32,
    pub flags: i32,
    pub pointer_id: i32,
    pub x_px: f32,
    pub y_px: f32,
    pub time_ms: i64,
    /// `MotionEvent` event timestamp in `CLOCK_MONOTONIC` nanoseconds (`getEventTimeNanos` on
    /// API 34+, else `time_ms * 1_000_000` when in range, or `-1` when unavailable).
    pub time_ns: i64,
    pub telemetry: RawAndroidTouchTelemetry,
}

/// Decoded Android finger/stylus touch sample in logical dp and seconds, plus raw event-time ns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DecodedAndroidTouch {
    pub id: u64,
    pub phase: TouchPhase,
    pub x: f32,
    pub y: f32,
    pub time_secs: f64,
    /// Raw `CLOCK_MONOTONIC` event timestamp in nanoseconds (`<= 0` when unavailable).
    pub time_ns: i64,
    pub telemetry: PointerTelemetry,
}

/// Raw stylus/touch telemetry forwarded per Android `MotionEvent` sample over JNI.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RawAndroidTouchTelemetry {
    /// `MotionEvent.getToolType(pointerIndex)`.
    pub tool_type: i32,
    /// `MotionEvent.getButtonState()`.
    pub button_state: i32,
    /// `MotionEvent.getPressure` (`< 0.0` or non-finite means unreported).
    pub pressure: f32,
    /// `MotionEvent.AXIS_TILT` in radians (`0` perpendicular, `π/2` flat).
    pub tilt_rad: f32,
    /// `MotionEvent.getOrientation` in radians (`0` pointing up `-Y`, `+π/2` right `+X`).
    pub orientation_rad: f32,
    /// `MotionEvent.getTouchMajor` in physical pixels (`<= 0.0` means unreported).
    pub touch_major_px: f32,
    /// `MotionEvent.getTouchMinor` in physical pixels (`<= 0.0` means unreported).
    pub touch_minor_px: f32,
}

impl Default for RawAndroidTouchTelemetry {
    #[inline]
    fn default() -> Self {
        Self {
            tool_type: TOOL_TYPE_FINGER,
            button_state: 0,
            pressure: -1.0,
            tilt_rad: 0.0,
            orientation_rad: 0.0,
            touch_major_px: 0.0,
            touch_minor_px: 0.0,
        }
    }
}

/// Maps an Android `MotionEvent.TOOL_TYPE_*` integer to `(PointerKind, eraser)`.
#[inline]
pub(crate) fn tool_type_to_kind(tool_type: i32) -> (PointerKind, bool) {
    match tool_type {
        TOOL_TYPE_STYLUS => (PointerKind::Pen, false),
        TOOL_TYPE_ERASER => (PointerKind::Pen, true),
        TOOL_TYPE_MOUSE => (PointerKind::Mouse, false),
        _ => (PointerKind::Touch, false),
    }
}

/// Converts raw Android `MotionEvent` telemetry into sanitized [`PointerTelemetry`], scaling
/// `touchMajor` / `touchMinor` ellipse axes from physical pixels into logical dp via `scale`.
pub(crate) fn raw_telemetry_to_pointer(
    id: u64,
    raw: RawAndroidTouchTelemetry,
    scale: f32,
) -> PointerTelemetry {
    let (kind, eraser) = tool_type_to_kind(raw.tool_type);
    if kind == PointerKind::Mouse {
        return PointerTelemetry::mouse_with_id(id);
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let mut metrics = PointerMetrics::new()
        .with_eraser(eraser)
        .with_barrel(kind == PointerKind::Pen && (raw.button_state & BUTTON_STYLUS_PRIMARY) != 0);
    if raw.pressure.is_finite() && raw.pressure >= 0.0 {
        metrics = metrics.with_pressure(raw.pressure);
    }
    if kind == PointerKind::Pen {
        let (tx, ty) =
            crate::el::android_tilt_orientation_to_tilt(raw.tilt_rad, raw.orientation_rad);
        metrics = metrics.with_tilt(tx, ty);
    }
    if raw.touch_major_px.is_finite() && raw.touch_major_px > 0.0 {
        let major = raw.touch_major_px / s;
        let minor = if raw.touch_minor_px.is_finite() && raw.touch_minor_px > 0.0 {
            raw.touch_minor_px / s
        } else {
            major
        };
        let (w, h) = if raw.orientation_rad.is_finite() {
            let (sin_o, cos_o) = raw.orientation_rad.sin_cos();
            ((major * sin_o).hypot(minor * cos_o), (major * cos_o).hypot(minor * sin_o))
        } else {
            (minor, major)
        };
        metrics = metrics.with_contact_size(w, h);
    }
    let opt = if kind == PointerKind::Pen || !metrics.is_empty() {
        Some(metrics)
    } else {
        None
    };
    PointerTelemetry { kind, id, metrics: opt }.sanitized()
}

/// Maps an Android `MotionEvent` action (masked or unmasked with pointer index bits) and event
/// flags to a Rune [`TouchPhase`]. Returns `None` for non-touch actions.
#[inline]
pub(crate) fn action_to_phase(action: i32, flags: i32) -> Option<TouchPhase> {
    match action & ACTION_MASK {
        ACTION_DOWN | ACTION_POINTER_DOWN => Some(TouchPhase::Started),
        ACTION_MOVE => Some(TouchPhase::Moved),
        ACTION_UP | ACTION_POINTER_UP => {
            if (flags & FLAG_CANCELED) != 0 {
                Some(TouchPhase::Cancelled)
            } else {
                Some(TouchPhase::Ended)
            }
        }
        ACTION_CANCEL => Some(TouchPhase::Cancelled),
        _ => None,
    }
}

/// Maps an Android hover action (`ACTION_HOVER_ENTER`, `ACTION_HOVER_MOVE`, `ACTION_HOVER_EXIT`)
/// to a [`HoverAction`]. Returns `None` for non-hover actions.
#[inline]
pub(crate) fn action_to_hover(action: i32) -> Option<HoverAction> {
    match action & ACTION_MASK {
        ACTION_HOVER_ENTER | ACTION_HOVER_MOVE => Some(HoverAction::Move),
        ACTION_HOVER_EXIT => Some(HoverAction::Exit),
        _ => None,
    }
}

/// Converts an Android `MotionEvent.getPointerId()` integer into a collision-free `u64`.
#[inline]
pub(crate) fn pointer_id_to_u64(pointer_id: i32) -> u64 {
    u64::from(pointer_id as u32)
}

/// Converts Android's `MotionEvent` millisecond timestamp (`SystemClock.uptimeMillis`) to seconds.
#[inline]
pub(crate) fn event_time_ms_to_secs(time_ms: i64) -> f64 {
    (time_ms as f64) * 1e-3
}

/// Converts `ViewConfiguration.getLongPressTimeout()` milliseconds into seconds.
/// Non-positive values return `None` so Rune keeps its default delay.
#[inline]
pub(crate) fn long_press_ms_to_secs(timeout_ms: i32) -> Option<f64> {
    (timeout_ms > 0).then(|| f64::from(timeout_ms) * 1e-3)
}

/// Minimum Android API level providing `View.requestPointerCapture()` (Android 8.0 Oreo).
pub(crate) const POINTER_CAPTURE_MIN_API: i32 = 26;

/// Returns whether Android's `View.requestPointerCapture()` API is available at `api_level`.
#[inline]
pub(crate) const fn pointer_lock_supported_for_api(api_level: i32) -> bool {
    api_level >= POINTER_CAPTURE_MIN_API
}

/// Converts a physical pixel coordinate `(x_px, y_px)` into logical dp using `scale`.
/// Returns `None` if either coordinate is non-finite.
#[inline]
pub(crate) fn px_to_dp_point(x_px: f32, y_px: f32, scale: f32) -> Option<(f32, f32)> {
    if !x_px.is_finite() || !y_px.is_finite() {
        return None;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    Some((x_px / s, y_px / s))
}

/// Converts a raw captured relative pointer delta `(dx_px, dy_px)` from
/// `RuneView.onCapturedPointerEvent` into logical dp using display density `scale`
/// (independent of `Cx::zoom`). Returns `None` if non-finite or zero.
#[inline]
pub(crate) fn decode_android_pointer_motion(
    dx_px: f32,
    dy_px: f32,
    scale: f32,
) -> Option<(f32, f32)> {
    let (dx, dy) = px_to_dp_point(dx_px, dy_px, scale)?;
    let (dx, dy) = (clean_zero(dx), clean_zero(dy));
    if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
        return None;
    }
    Some((dx, dy))
}

/// Raw `MotionEvent.ACTION_SCROLL` sample forwarded from `RuneView.onGenericMotionEvent`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RawAndroidScroll {
    /// Pointer X in physical view pixels (`MotionEvent.getX(0)`).
    pub x_px: f32,
    /// Pointer Y in physical view pixels (`MotionEvent.getY(0)`).
    pub y_px: f32,
    /// `MotionEvent.getAxisValue(MotionEvent.AXIS_HSCROLL)` (`-1.0` left .. `+1.0` right).
    pub h_scroll: f32,
    /// `MotionEvent.getAxisValue(MotionEvent.AXIS_VSCROLL)` (`-1.0` down .. `+1.0` up).
    pub v_scroll: f32,
    /// `ViewConfiguration.getScaledHorizontalScrollFactor()` in physical pixels (`<= 0` falls back).
    pub h_factor_px: f32,
    /// `ViewConfiguration.getScaledVerticalScrollFactor()` in physical pixels (`<= 0` falls back).
    pub v_factor_px: f32,
    /// `MotionEvent.getMetaState()`.
    pub meta_state: i32,
}

/// Decoded Android mouse-wheel or touchpad scroll in logical dp.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AndroidWheel {
    pub x: f32,
    pub y: f32,
    /// Horizontal content delta in logical dp (positive moves content right, matching `WheelEvent::dx`).
    pub dx: f32,
    /// Vertical content delta in logical dp (positive moves content down, matching `WheelEvent::dy`).
    pub dy: f32,
    /// Raw horizontal axis units in Rune sign convention (`-AXIS_HSCROLL`), preserved in `WheelEvent::ticks_x`.
    pub raw_h_ticks: f32,
    /// Raw vertical axis units in Rune sign convention (`+AXIS_VSCROLL`), preserved in `WheelEvent::ticks`.
    pub raw_v_ticks: f32,
    /// Pre-shift vertical delta in logical dp when Shift routed a vertical wheel into `dx`.
    pub unrouted_dy: Option<f32>,
    pub mods: crate::Mods,
    pub notch: bool,
}

/// Raw `MotionEvent.ACTION_BUTTON_PRESS` / `ACTION_BUTTON_RELEASE` mouse button event.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct RawAndroidMouseButton {
    pub pressed: bool,
    pub pointer_id: i32,
    /// `MotionEvent.getActionButton()` bit (`BUTTON_PRIMARY`, `BUTTON_SECONDARY`, etc.).
    pub button_bit: i32,
    pub x_px: f32,
    pub y_px: f32,
}

#[inline]
fn clean_zero(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

/// Maps one Android `MotionEvent.BUTTON_*` bit (from `getActionButton()`) to a Rune
/// [`crate::PointerButton`]. Returns `None` for non-mouse buttons (such as stylus barrel bits).
#[inline]
pub(crate) fn android_button_to_pointer(button_bit: i32) -> Option<crate::PointerButton> {
    match button_bit {
        BUTTON_PRIMARY => Some(crate::PointerButton::Primary),
        BUTTON_SECONDARY => Some(crate::PointerButton::Secondary),
        BUTTON_TERTIARY => Some(crate::PointerButton::Middle),
        BUTTON_BACK => Some(crate::PointerButton::Back),
        BUTTON_FORWARD => Some(crate::PointerButton::Forward),
        _ => None,
    }
}

/// Maps a Rune [`crate::el::Cursor`] to an Android API 24+ `PointerIcon.TYPE_*` constant.
#[inline]
pub(crate) const fn cursor_to_android_pointer_icon(cursor: crate::el::Cursor) -> i32 {
    use crate::el::Cursor;
    match cursor {
        Cursor::Default | Cursor::Image(_) => POINTER_ICON_ARROW,
        Cursor::Pointer => POINTER_ICON_HAND,
        Cursor::Text => POINTER_ICON_TEXT,
        Cursor::Grab => POINTER_ICON_GRAB,
        Cursor::Grabbing => POINTER_ICON_GRABBING,
        Cursor::NotAllowed => POINTER_ICON_NO_DROP,
        Cursor::Move | Cursor::AllScroll => POINTER_ICON_ALL_SCROLL,
        Cursor::ResizeColumn | Cursor::ResizeEw | Cursor::ResizeE | Cursor::ResizeW => {
            POINTER_ICON_HORIZONTAL_DOUBLE_ARROW
        }
        Cursor::ResizeRow | Cursor::ResizeNs | Cursor::ResizeN | Cursor::ResizeS => {
            POINTER_ICON_VERTICAL_DOUBLE_ARROW
        }
        Cursor::ResizeNwse => POINTER_ICON_TOP_LEFT_DIAGONAL_DOUBLE_ARROW,
        Cursor::ResizeNesw => POINTER_ICON_TOP_RIGHT_DIAGONAL_DOUBLE_ARROW,
        Cursor::Alias => POINTER_ICON_ALIAS,
        Cursor::Copy => POINTER_ICON_COPY,
        Cursor::Crosshair => POINTER_ICON_CROSSHAIR,
        Cursor::Cell => POINTER_ICON_CELL,
        Cursor::ZoomIn => POINTER_ICON_ZOOM_IN,
        Cursor::ZoomOut => POINTER_ICON_ZOOM_OUT,
        Cursor::Help => POINTER_ICON_HELP,
        Cursor::Progress | Cursor::Wait => POINTER_ICON_WAIT,
        Cursor::Hidden => POINTER_ICON_NULL,
        _ => POINTER_ICON_ARROW,
    }
}

/// Decodes a raw Android `MotionEvent.ACTION_SCROLL` sample into logical dp [`AndroidWheel`].
///
/// Android's `AXIS_VSCROLL` is positive upward (scroll viewport up / move content down, matching
/// Rune's `+dy`), while `AXIS_HSCROLL` is positive rightward (scroll viewport right / move content
/// left, opposite Rune's `+dx`). Holding Shift without Ctrl turns a purely vertical wheel into
/// horizontal scroll while preserving `raw_v_ticks` and `unrouted_dy`, matching desktop hosts.
pub(crate) fn decode_android_scroll(raw: RawAndroidScroll, scale: f32) -> Option<AndroidWheel> {
    let (x, y) = px_to_dp_point(raw.x_px, raw.y_px, scale)?;
    if !raw.h_scroll.is_finite() || !raw.v_scroll.is_finite() {
        return None;
    }
    if raw.h_scroll == 0.0 && raw.v_scroll == 0.0 {
        return None;
    }
    let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let v_step = if raw.v_factor_px.is_finite() && raw.v_factor_px > 0.0 {
        raw.v_factor_px / s
    } else {
        DEFAULT_SCROLL_FACTOR_DP
    };
    let h_step = if raw.h_factor_px.is_finite() && raw.h_factor_px > 0.0 {
        raw.h_factor_px / s
    } else {
        v_step
    };
    let raw_h_ticks = clean_zero(-raw.h_scroll);
    let raw_v_ticks = clean_zero(raw.v_scroll);
    let raw_dx = clean_zero(raw_h_ticks * h_step);
    let raw_dy = clean_zero(raw_v_ticks * v_step);
    if !raw_dx.is_finite() || !raw_dy.is_finite() {
        return None;
    }
    let mods = super::input::map_mods(raw.meta_state);
    let shift_turn = mods.shift && !mods.ctrl && raw_dx == 0.0 && raw_dy != 0.0;
    let (dx, dy, unrouted_dy) = if shift_turn {
        (raw_dy, 0.0, Some(raw_dy))
    } else {
        (raw_dx, raw_dy, None)
    };
    let notch = raw.h_scroll.fract() == 0.0 && raw.v_scroll.fract() == 0.0;
    Some(AndroidWheel { x, y, dx, dy, raw_h_ticks, raw_v_ticks, unrouted_dy, mods, notch })
}

#[inline]
fn safe_zoom(core: &crate::runtime::RuntimeCore) -> f32 {
    let zoom = core.zoom();
    if zoom.is_finite() && zoom > 0.0 { zoom } else { 1.0 }
}

/// Applies a decoded [`AndroidWheel`] to `core`, mapping window dp coordinates through the
/// installed pointer map (or `core.zoom()`), dividing scroll deltas by `core.zoom()`, and
/// honoring `RuntimeCore::wheel_line()` overrides, desktop-matching `Ctrl+wheel` pinch-to-zoom,
/// and pointer position sync.
pub(crate) fn apply_android_wheel(
    core: &mut crate::runtime::RuntimeCore,
    app: &dyn crate::runtime::ViewDriver,
    wheel: AndroidWheel,
) {
    let locked = core.pointer_locked();
    let (vx, vy) = if locked {
        core.pointer().unwrap_or((0.0, 0.0))
    } else {
        let Some(pt) = core.map_window_point(app, wheel.x, wheel.y) else {
            return;
        };
        pt
    };
    let zoom = safe_zoom(core);
    if !locked && core.pointer() != Some((vx, vy)) {
        core.with_pointer_telemetry(PointerTelemetry::mouse(), |rt| rt.pointer_move(app, vx, vy));
    }
    let (dx, dy, unrouted_dy) = if let Some(line) = core.wheel_line() {
        let raw_dx = clean_zero(wheel.raw_h_ticks * line);
        let raw_dy = clean_zero(wheel.raw_v_ticks * line);
        if wheel.mods.shift && !wheel.mods.ctrl && raw_dx == 0.0 && raw_dy != 0.0 {
            (raw_dy, 0.0, Some(raw_dy))
        } else {
            (raw_dx, raw_dy, None)
        }
    } else {
        (wheel.dx, wheel.dy, wheel.unrouted_dy)
    };
    if wheel.mods.ctrl && !wheel.mods.alt && core.pinch_wheel(vx, vy, dy, Some(wheel.raw_v_ticks)) {
        return;
    }
    core.wheel_event(
        crate::WheelEvent::new(dx / zoom, dy / zoom)
            .at(vx, vy)
            .mods(wheel.mods)
            .phase(crate::GesturePhase::Moved)
            .precise(false)
            .notch(wheel.notch)
            .ticks(Some(wheel.raw_v_ticks))
            .ticks_x(Some(wheel.raw_h_ticks))
            .unrouted_dy(unrouted_dy.map(|d| d / zoom)),
    );
}

/// Applies a decoded Android hover move in window dp to `core`, mapping into logical view points
/// through the installed pointer map (or `core.zoom()`).
pub(crate) fn apply_android_hover(
    core: &mut crate::runtime::RuntimeCore,
    app: &dyn crate::runtime::ViewDriver,
    x: f32,
    y: f32,
    telemetry: PointerTelemetry,
) {
    let _ = core.dispatch_window_hover(app, x, y, telemetry);
}

/// Applies a decoded Android mouse drag move in window dp to `core`, mapping into logical view
/// points through the installed pointer map (or `core.zoom()`), and leaving hover when mapped
/// off-plane (`None`).
pub(crate) fn apply_android_pointer_move(
    core: &mut crate::runtime::RuntimeCore,
    app: &dyn crate::runtime::ViewDriver,
    x: f32,
    y: f32,
    telemetry: PointerTelemetry,
) {
    let mapped = core.map_window_point(app, x, y);
    core.with_pointer_telemetry(telemetry, |rt| match mapped {
        Some((vx, vy)) => rt.pointer_move(app, vx, vy),
        None => {
            let _ = rt.observe_pointer_leave();
        }
    });
}

/// Applies a decoded Android mouse button press or release in window dp to `core`, mapping into
/// logical view points through the installed pointer map (or `core.zoom()`), syncing pointer
/// position before delivering `RuntimeCore::button_down` / `button_up`, and releasing any active
/// capture cleanly when mapped off-plane (`None`).
pub(crate) fn apply_android_mouse_button(
    core: &mut crate::runtime::RuntimeCore,
    app: &mut dyn crate::runtime::AppDriver,
    x: f32,
    y: f32,
    button: crate::PointerButton,
    pressed: bool,
    telemetry: PointerTelemetry,
) {
    let locked = core.pointer_locked();
    let mapped = if locked {
        Some(core.pointer().unwrap_or((0.0, 0.0)))
    } else {
        core.map_window_point(app, x, y)
    };
    core.with_pointer_telemetry(telemetry, |rt| match mapped {
        Some((vx, vy)) => {
            if !locked && rt.pointer() != Some((vx, vy)) {
                rt.pointer_move(app, vx, vy);
            }
            if pressed {
                rt.button_down(app, vx, vy, button);
            } else {
                rt.button_up(app, vx, vy, button);
            }
        }
        None if pressed => rt.pointer_leave(),
        None => {
            let _ = rt.release_off_plane(app, button);
        }
    });
}

/// Cancels an active Android mouse pointer stream. While declarative pointer lock is pending or
/// active, Android synthesizes `ACTION_CANCEL` on the uncaptured `SOURCE_MOUSE` stream during
/// handoff to `SOURCE_MOUSE_RELATIVE`, so drop active gestures and held buttons without releasing
/// the lock or clearing the frozen press point; real capture loss arrives via
/// `onPointerCaptureChange(false)` or `window_focus(false)`.
pub(crate) fn apply_android_pointer_cancel(core: &mut crate::runtime::RuntimeCore) {
    if core.pointer_locked() || core.pointer.pointer_lock.is_pending() {
        core.cancel_pointer_gestures();
        core.pointer.clear_buttons_down();
    } else {
        core.cancel_pointer();
    }
}

/// Applies an Android `ACTION_HOVER_EXIT`, keeping the press point intact while a pointer-capture
/// request is still pending (`RuntimeCore::pointer_leave` already ignores exits once locked).
pub(crate) fn apply_android_pointer_leave(core: &mut crate::runtime::RuntimeCore) {
    if !core.pointer.pointer_lock.is_pending() {
        core.pointer_leave();
    }
}

/// Decodes one `Event::Touch` sample for `machine::step`, routing hover, mouse buttons/moves,
/// and finger/stylus touch cleanly while deduplicating mouse button state against
/// `ACTION_BUTTON_PRESS` / `ACTION_BUTTON_RELEASE`. Returns `true` when a frame should be scheduled.
pub(crate) fn step_touch(
    mouse_buttons: &mut i32,
    scale: f32,
    sample: RawAndroidTouch,
    effects: &mut crate::machine::Effects<super::machine::Effect>,
) -> bool {
    use super::machine::Effect;
    let RawAndroidTouch {
        action,
        flags,
        pointer_id,
        x_px,
        y_px,
        time_ms,
        time_ns,
        telemetry: raw,
    } = sample;
    let id = pointer_id_to_u64(pointer_id);
    let telemetry = raw_telemetry_to_pointer(id, raw, scale);
    if let Some(hover) = action_to_hover(action) {
        if telemetry.kind == PointerKind::Touch {
            return false;
        }
        match hover {
            HoverAction::Move => {
                let Some((x, y)) = px_to_dp_point(x_px, y_px, scale) else {
                    return false;
                };
                effects.push(Effect::PointerHover { x, y, telemetry });
            }
            HoverAction::Exit => effects.push(Effect::PointerLeave),
        }
        return true;
    }
    let Some(phase) = action_to_phase(action, flags) else {
        return false;
    };
    if telemetry.kind == PointerKind::Mouse {
        return match phase {
            TouchPhase::Cancelled => {
                *mouse_buttons = 0;
                effects.push(Effect::PointerCancel);
                true
            }
            TouchPhase::Moved => {
                let Some((x, y)) = px_to_dp_point(x_px, y_px, scale) else {
                    return false;
                };
                effects.push(Effect::PointerMove { x, y, telemetry });
                true
            }
            TouchPhase::Started => {
                let Some((x, y)) = px_to_dp_point(x_px, y_px, scale) else {
                    return false;
                };
                let pressed_bits = raw.button_state & MOUSE_BUTTON_MASK;
                let mut changed = false;
                for (bit, button) in MOUSE_BUTTONS {
                    if (pressed_bits & bit) != 0 && (*mouse_buttons & bit) == 0 {
                        *mouse_buttons |= bit;
                        effects.push(Effect::PointerButton { x, y, button, pressed: true, telemetry });
                        changed = true;
                    }
                }
                changed
            }
            TouchPhase::Ended => {
                let Some((x, y)) = px_to_dp_point(x_px, y_px, scale) else {
                    return false;
                };
                let still_held = raw.button_state & MOUSE_BUTTON_MASK;
                let mut changed = false;
                for (bit, button) in MOUSE_BUTTONS {
                    if (*mouse_buttons & bit) != 0 && (still_held & bit) == 0 {
                        *mouse_buttons &= !bit;
                        effects.push(Effect::PointerButton { x, y, button, pressed: false, telemetry });
                        changed = true;
                    }
                }
                changed
            }
        };
    }
    let Some((x, y)) = px_to_dp_point(x_px, y_px, scale) else {
        return false;
    };
    effects.push(Effect::Touch(DecodedAndroidTouch {
        id,
        phase,
        x,
        y,
        time_secs: event_time_ms_to_secs(time_ms),
        time_ns,
        telemetry,
    }));
    true
}

/// Decodes one `Event::Scroll` sample for `machine::step`. Returns `true` when a frame should be scheduled.
pub(crate) fn step_scroll(
    scale: f32,
    raw: RawAndroidScroll,
    effects: &mut crate::machine::Effects<super::machine::Effect>,
) -> bool {
    let Some(wheel) = decode_android_scroll(raw, scale) else {
        return false;
    };
    effects.push(super::machine::Effect::Wheel(wheel));
    true
}

/// Decodes one `Event::MouseButton` (`ACTION_BUTTON_PRESS` / `ACTION_BUTTON_RELEASE`) sample for
/// `machine::step`, deduplicating against `mouse_buttons` tracked across `ACTION_DOWN` / `ACTION_UP`.
/// Returns `true` when a frame should be scheduled.
pub(crate) fn step_mouse_button(
    mouse_buttons: &mut i32,
    scale: f32,
    raw: RawAndroidMouseButton,
    effects: &mut crate::machine::Effects<super::machine::Effect>,
) -> bool {
    let Some(button) = android_button_to_pointer(raw.button_bit) else {
        return false;
    };
    let Some((x, y)) = px_to_dp_point(raw.x_px, raw.y_px, scale) else {
        return false;
    };
    let already_held = (*mouse_buttons & raw.button_bit) != 0;
    if raw.pressed == already_held {
        return false;
    }
    if raw.pressed {
        *mouse_buttons |= raw.button_bit;
    } else {
        *mouse_buttons &= !raw.button_bit;
    }
    let telemetry = PointerTelemetry::mouse_with_id(pointer_id_to_u64(raw.pointer_id));
    effects.push(super::machine::Effect::PointerButton {
        x,
        y,
        button,
        pressed: raw.pressed,
        telemetry,
    });
    true
}
