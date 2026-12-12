use super::*;

/// Whether wheel modifiers qualify for synthetic `pinch_wheel` magnification (`Ctrl` without
/// `Alt`/`Option`). Preserves `Ctrl+Option+wheel` chords as ordinary wheel scroll/pan while
/// leaving plain `Ctrl+wheel` and native trackpad `PinchGesture` events unaffected.
#[inline]
fn is_pinch_wheel_mods(mods: crate::Mods) -> bool {
    mods.ctrl && !mods.alt
}

/// Whether native host wheel deltas should attempt synthetic `Ctrl+wheel` `pinch_wheel`
/// magnification before scrolling. On macOS, trackpad pinches arrive as native `PinchGesture`
/// events, while `Control+scroll` / `Control+Option+scroll` belong to Accessibility Zoom,
/// global hotkeys, or ordinary scrolling.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) const fn delta_pinch_enabled(is_macos: bool) -> bool {
    !is_macos
}

/// Translates a host-neutral wheel input (window points) into runtime pinch-wheel, `WheelEvent`,
/// or pointer-less phase begin/end notifications, scaled into view points.
pub(crate) fn wheel_core(rt: &mut RuntimeCore, input: WheelInput) -> WheelOutcome {
    match rt.pointer() {
        // Off macOS a trackpad pinch is a Ctrl + wheel; exclude Alt/Option so Ctrl+Option+wheel
        // stays an ordinary scroll/pan.
        Some((x, y)) if input.pinch && is_pinch_wheel_mods(input.mods) && rt.pinch_wheel(x, y, input.dy, input.ticks) => WheelOutcome::Pinched,
        Some((x, y)) => {
            let zoom = rt.zoom();
            rt.wheel_event(
                crate::WheelEvent::new(input.dx / zoom, input.dy / zoom)
                    .at(x, y)
                    .mods(input.mods)
                    .phase(input.phase)
                    .cancelled(input.cancelled)
                    .precise(input.precise)
                    .notch(input.notch)
                    .ticks(input.ticks)
                    .unrouted_dy(input.unrouted_dy.map(|dy| dy / zoom))
                    .page(input.page),
            );
            WheelOutcome::Scrolled
        }
        None if input.phase == crate::GesturePhase::Began => {
            rt.wheel_began();
            WheelOutcome::Scrolled
        }
        None if input.phase == crate::GesturePhase::Ended => {
            if input.cancelled { rt.wheel_cancelled(); } else { rt.wheel_ended(); }
            WheelOutcome::Scrolled
        }
        None => WheelOutcome::Ignored,
    }
}

#[inline]
fn clean_zero(v: f32) -> f32 { if v == 0.0 { 0.0 } else { v } }

#[derive(Clone, Copy)]
struct DeltaConfig {
    scale: f32,
    mods: crate::Mods,
    shift: bool,
    points: f32,
    vertical_points: f32,
    page: bool,
    is_macos: bool,
    is_win_or_linux: bool,
    pinch: bool,
}

fn wheel_input_from_delta(delta: MouseScrollDelta, phase: crate::GesturePhase, cancelled: bool, cfg: DeltaConfig) -> WheelInput {
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    let (dx, dy, shifted_dy) = crate::runtime::wheel_delta_routed(delta, cfg.scale, cfg.shift, cfg.points);
    let unrouted_dy = shifted_dy.and_then(|d| {
        let v = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * cfg.vertical_points,
            MouseScrollDelta::PixelDelta(_) => d,
        };
        (v != 0.0).then_some(v)
    });
    let ticks = match delta {
        MouseScrollDelta::LineDelta(_, y) => Some(clean_zero(y)),
        MouseScrollDelta::PixelDelta(_) => None,
    };
    let notch = line_delta_is_notch(delta, cfg.is_macos, cfg.is_win_or_linux);
    WheelInput {
        dx: clean_zero(dx),
        dy: clean_zero(dy),
        ticks,
        unrouted_dy,
        page: cfg.page,
        mods: cfg.mods,
        phase,
        cancelled,
        precise,
        notch,
        pinch: cfg.pinch,
    }
}

/// Converts browser `WheelEvent.DOM_DELTA_PAGE` page counts (positive moving content right and
/// down) into window points, matching Chromium's 0.875 page fraction and Shift-axis turn.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn wheel_page_delta(rt: &RuntimeCore, dx_pages: f32, dy_pages: f32, shift: bool) -> (f32, f32) {
    const PAGE_FRACTION: f32 = 0.875;
    let (w, h) = rt.window_viewport();
    if shift && dx_pages == 0.0 {
        (dy_pages * w * PAGE_FRACTION, 0.0)
    } else {
        (dx_pages * w * PAGE_FRACTION, dy_pages * h * PAGE_FRACTION)
    }
}

/// Builds a page-granularity [`WheelInput`] from browser `WheelEvent.DOM_DELTA_PAGE` counts,
/// keeping raw vertical page counts in `ticks`, marking `page = true`, and recording the
/// pre-shift vertical page delta (computed from viewport height) in `unrouted_dy` when Shift
/// turns the scroll horizontal.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn wheel_page_input(
    rt: &RuntimeCore,
    dx_pages: f32,
    dy_pages: f32,
    mods: crate::Mods,
    shift: bool,
) -> WheelInput {
    let (dx, dy) = wheel_page_delta(rt, dx_pages, dy_pages, shift);
    let unrouted_dy = if shift && dx_pages == 0.0 && dy_pages != 0.0 {
        let (_, v_dy) = wheel_page_delta(rt, 0.0, dy_pages, false);
        (v_dy != 0.0).then_some(v_dy)
    } else {
        None
    };
    let notch = dx_pages.fract() == 0.0 && dy_pages.fract() == 0.0;
    WheelInput {
        dx: clean_zero(dx),
        dy: clean_zero(dy),
        ticks: Some(clean_zero(dy_pages)),
        unrouted_dy,
        page: true,
        mods,
        phase: crate::GesturePhase::Moved,
        cancelled: false,
        precise: false,
        notch,
        pinch: false,
    }
}

/// Builds a browser [`WheelInput`] from a winit `MouseWheel` delta (`DOM_DELTA_LINE` or
/// `DOM_DELTA_PIXEL`). On macOS AppKit swaps Shift+mouse-wheel before the browser sees it while
/// leaving Shift+trackpad vertical; elsewhere browsers that keep `deltaX == 0` rely on
/// `wheel_delta_routed` to swap vertical into horizontal without double-swapping when `dx != 0`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn web_mouse_wheel_input(
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: crate::Mods,
    is_mac: bool,
    points: f32,
) -> WheelInput {
    web_mouse_wheel_input_with_cancel(delta, phase, false, scale, mods, is_mac, points)
}

/// Raw browser `WheelEvent` metadata captured before winit maps `DOM_DELTA_PIXEL` into
/// `MouseScrollDelta::PixelDelta` and discards legacy `wheelDeltaX`/`wheelDeltaY` tick units.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) struct WebWheelMeta {
    /// `WheelEvent.deltaMode` (`0` = `DOM_DELTA_PIXEL`, `1` = `DOM_DELTA_LINE`, `2` = `DOM_DELTA_PAGE`).
    pub delta_mode: u8,
    /// Raw `WheelEvent.deltaX` in CSS pixels (or lines/pages per `delta_mode`).
    pub delta_x: f32,
    /// Raw `WheelEvent.deltaY` in CSS pixels (or lines/pages per `delta_mode`).
    pub delta_y: f32,
    /// Raw `WheelEvent.wheelDeltaX` when exposed by the browser.
    pub wheel_delta_x: Option<f32>,
    /// Raw `WheelEvent.wheelDeltaY` when exposed by the browser.
    pub wheel_delta_y: Option<f32>,
}

/// Decodes the 5-lane `[deltaMode, deltaX, deltaY, wheelDeltaX, wheelDeltaY]` buffer written by
/// `bridge.js`'s `takeWheelMeta` into a [`WebWheelMeta`].
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn decode_web_wheel_meta(buf: &[f64; 5]) -> Option<WebWheelMeta> {
    let [mode, dx, dy, wdx, wdy] = *buf;
    if !(0.0..=f64::from(u8::MAX)).contains(&mode) || !dx.is_finite() || !dy.is_finite() {
        return None;
    }
    Some(WebWheelMeta {
        delta_mode: mode as u8,
        delta_x: dx as f32,
        delta_y: dy as f32,
        wheel_delta_x: wdx.is_finite().then_some(wdx as f32),
        wheel_delta_y: wdy.is_finite().then_some(wdy as f32),
    })
}

/// Result of classifying a browser `DOM_DELTA_PIXEL` event as a discrete mouse-wheel notch.
///
/// `ticks` carries the signed integer vertical notch count (`0.0` for horizontal-only notches)
/// only when it is uniquely determined across all plausible `(os_scale, browser_zoom)`
/// factorizations of `window.devicePixelRatio`, and `None` when multiple integer notch counts
/// remain consistent (while still classifying the event as discrete for smooth `WheelEase`).
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) struct WebNotch {
    pub ticks: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
enum UniqueK {
    None,
    One(i32),
    Ambiguous,
}

impl UniqueK {
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    fn record(&mut self, k: i32) {
        *self = match *self {
            Self::None => Self::One(k),
            Self::One(prev) if prev == k => Self::One(k),
            Self::One(_) | Self::Ambiguous => Self::Ambiguous,
        };
    }
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
const BROWSER_ZOOMS: [f64; 26] = [
    0.25,
    0.30,
    0.33,
    1.0 / 3.0,
    0.50,
    0.67,
    2.0 / 3.0,
    0.75,
    0.80,
    0.90,
    1.00,
    1.10,
    1.20,
    1.25,
    1.33,
    4.0 / 3.0,
    1.40,
    1.50,
    1.60,
    1.75,
    2.00,
    2.25,
    2.50,
    3.00,
    4.00,
    5.00,
];

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
fn snap_browser_zoom(raw_zoom: f64) -> Option<f64> {
    BROWSER_ZOOMS
        .into_iter()
        .find(|&p| (raw_zoom - p).abs() <= p * 5e-5)
}

/// Records every positive integer notch count `k >= 1` whose Blink zoom-truncated tick magnitude
/// `trunc(120 * k / zoom)` equals `ai`, returning `true` if at least one `k` matched.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
fn record_zoom_notch_counts(ai: f64, zoom: f64, unique: &mut UniqueK) -> bool {
    if !zoom.is_finite() || !(0.25 - 1e-5..=5.0 + 1e-5).contains(&zoom) {
        return false;
    }
    let eps = if (zoom * 64.0).fract() == 0.0 {
        0.0
    } else {
        zoom * 5e-7
    };
    let z_lo = zoom - eps;
    let z_hi = zoom + eps;
    let k_min = ((ai * z_lo) / 120.0).floor().max(1.0) as i32;
    let k_max = (((ai + 1.0) * z_hi) / 120.0).ceil().min(10_000.0) as i32;
    let mut hit = false;
    for k in k_min..=k_max {
        let lo = (120.0 * f64::from(k) / z_hi).trunc();
        let hi = (120.0 * f64::from(k) / z_lo).trunc();
        if (lo..=hi).contains(&ai) {
            unique.record(k);
            hit = true;
        }
    }
    hit
}

/// Validates that the zoom-invariant scroll distance per 120-unit tick (`120 * |delta| / |wheelDelta|`,
/// bounded across `wheelDelta` truncation `[ai, ai + 1)`) is plausible for a discrete mouse wheel
/// rather than a tiny/fractional high-resolution wheel delta or a non-3× continuous touchpad ratio.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
fn is_plausible_discrete_step_dips(ad: f64, ai: f64, is_mac: bool) -> bool {
    let tol = 0.05_f64.max(ad * 1e-4);
    let d_lo = (ad - tol).max(0.0);
    let d_hi = ad + tol;
    let step_lo = (120.0 * d_lo) / (ai + 1.0);
    let step_hi = (120.0 * d_hi) / ai;
    if is_mac {
        return step_hi >= 4.0 && step_lo <= 4000.0;
    }
    if step_hi < 32.0 || step_lo > 4000.0 {
        return false;
    }
    const WIN_LINE_DIPS: f64 = 100.0 / 3.0;
    let l_min = (step_lo / WIN_LINE_DIPS).ceil().max(1.0) as i32;
    let l_max = (step_hi / WIN_LINE_DIPS).floor().min(120.0) as i32;
    if l_min <= l_max {
        true
    } else {
        (step_lo..=step_hi).contains(&120.0) || (step_hi >= 53.0 && step_lo <= 160.0 / 3.0)
    }
}

/// Classifies whether a browser `MouseScrollDelta::PixelDelta` came from a discrete notched mouse
/// wheel (as Chromium and WebKit/Safari emit with `deltaMode === 0`) rather than a continuous
/// touchpad/trackpad or high-resolution free-spinning wheel.
///
/// Requires single-axis motion (`delta_x == 0.0` XOR `delta_y == 0.0`), opposite-sign integer
/// legacy `wheelDeltaX`/`wheelDeltaY`, rejection of Blink/WebKit's `trunc(-3 * delta)` continuous
/// formula, a zoom-invariant plausible discrete step distance per tick, and at least one matching
/// `(os_scale, browser_zoom)` factorization of `scale`.
///
/// Returns `Some(WebNotch { ticks })` when discrete (`ticks = Some(±k)` when uniquely determined
/// across all plausible OS/zoom pairs, `Some(0.0)` for horizontal-only notches, or `None` when
/// multiple notch counts remain consistent), or `None` to keep the event pixel-precise.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn web_pixel_delta_notch(
    delta: MouseScrollDelta,
    scale: f32,
    is_mac: bool,
    mods: crate::Mods,
    meta: Option<WebWheelMeta>,
) -> Option<WebNotch> {
    let MouseScrollDelta::PixelDelta(_) = delta else {
        return None;
    };
    if is_pinch_wheel_mods(mods) || !scale.is_finite() || scale <= 0.0 {
        return None;
    }
    let meta = meta?;
    if meta.delta_mode != 0 || !meta.delta_x.is_finite() || !meta.delta_y.is_finite() {
        return None;
    }
    // Require strictly single-axis CSS pixel delta so dual-axis diagonal events such as
    // `(100, 100)` / `(-120, -120)` or sub-pixel diagonals never classify as a mouse notch.
    if (meta.delta_x == 0.0) == (meta.delta_y == 0.0) {
        return None;
    }
    // Require legacy `wheelDeltaX`/`wheelDeltaY` to be present (Chromium & WebKit/Safari expose
    // them on `DOM_DELTA_PIXEL`; Firefox uses `DOM_DELTA_LINE`).
    let (wdx, wdy) = match (meta.wheel_delta_x, meta.wheel_delta_y) {
        (Some(x), Some(y)) if x.is_finite() && y.is_finite() => (x, y),
        (Some(x), None) if x.is_finite() && meta.delta_y == 0.0 => (x, 0.0),
        (None, Some(y)) if y.is_finite() && meta.delta_x == 0.0 => (0.0, y),
        _ => return None,
    };
    // Require single-axis `wheelDelta` aligned with the active CSS delta axis.
    if (wdx == 0.0) == (wdy == 0.0) {
        return None;
    }
    if (meta.delta_x != 0.0 && wdx == 0.0) || (meta.delta_y != 0.0 && wdy == 0.0) {
        return None;
    }
    let (d, wd) = if meta.delta_y != 0.0 {
        (meta.delta_y, wdy)
    } else {
        (meta.delta_x, wdx)
    };
    // Browser `delta{X,Y}` and legacy `wheelDelta{X,Y}` always have opposite signs.
    if (d > 0.0) != (wd < 0.0) {
        return None;
    }
    // WebIDL `wheelDelta{X,Y}` are signed integers (`long`).
    let a = f64::from(wd.abs());
    let ai = a.round();
    if !(1.0..=120_000.0).contains(&ai) || (a - ai).abs() >= 0.01 {
        return None;
    }
    // Reject Blink/WebKit's continuous trackpad formula (`static_cast<int>(-3.0 * delta)`,
    // whose truncation error is in `[0.0, 1.0)` — e.g. a fast 40 px swipe producing
    // `wheelDeltaY = -120`, or `-85` at 140% zoom).
    if (f64::from(wd) + 3.0 * f64::from(d)).abs() <= 1.25 {
        return None;
    }
    // Reject implausible zoom-invariant scroll distances per 120-unit tick (`120 * |d| / |wd|`),
    // filtering tiny/fractional high-res deltas and non-3× continuous touchpad ratios.
    if !is_plausible_discrete_step_dips(f64::from(d.abs()), ai, is_mac) {
        return None;
    }
    let s = f64::from(scale);
    let mut unique = UniqueK::None;
    let mut matched = false;
    if is_mac || s >= 1.0 - 1e-6 {
        matched |= record_zoom_notch_counts(ai, 1.0, &mut unique);
    }
    // Note: without browser-exposed OS scale vs. page zoom, `(dy = 50, wd = -60, dpr = 2)` on
    // Windows/Linux (`1×` OS `200%` zoom full 3-line notch vs. `2×` HiDPI `100%` zoom half-notch)
    // and `(dy = 30, wd = -60, dpr = 2)` on macOS (AppKit discrete clicks span `[4..4000]` DIPs)
    // are bit-for-bit identical in the DOM; a high-res wheel's next non-matching delta latches
    // `WheelLock::DeltaKind::Precise` for the rest of the run.
    if is_mac {
        for os in [1.0, 2.0, 3.0] {
            let raw = s / os;
            if let Some(z) = snap_browser_zoom(raw) {
                matched |= record_zoom_notch_counts(ai, z, &mut unique);
            }
            // Keep un-snapped `raw` as an ambiguity detector only so arbitrary Retina/non-Retina
            // splits cannot manufacture false matches while still catching ambiguous `k`.
            let _ = record_zoom_notch_counts(ai, raw, &mut unique);
        }
    } else {
        // Support direct `1×`-OS custom zoom factors (e.g. `115%` -> `wd = -104`); discrete
        // Windows/Linux line-step geometry is already enforced by `is_plausible_discrete_step_dips`.
        matched |= record_zoom_notch_counts(ai, s, &mut unique);
        for n in 8..=40 {
            let os = f64::from(n) * 0.125;
            if let Some(z) = snap_browser_zoom(s / os) {
                matched |= record_zoom_notch_counts(ai, z, &mut unique);
            }
        }
    }
    if !matched {
        return None;
    }
    // O(1) closed-form continuous ambiguity guard on Windows/Linux: if arbitrary OS/zoom pairs
    // consistent with `scale` can produce more than one integer notch count `k`, keep
    // `notch = true` for smooth WheelEase while leaving `ticks = None`.
    if !is_mac && matches!(unique, UniqueK::One(_)) {
        let z_min = (s / 5.0).max(0.25) - 1e-5;
        let z_max = s.min(5.0) + 1e-5;
        if z_min <= z_max {
            let k_lo = ((ai * z_min) / 120.0).ceil().max(1.0) as i32;
            let k_hi = (((ai + 1.0) * z_max) / 120.0).ceil() as i32 - 1;
            if k_lo < k_hi {
                unique = UniqueK::Ambiguous;
            } else if k_lo == k_hi {
                unique.record(k_lo);
            }
        }
    }
    let ticks = if meta.delta_y == 0.0 {
        Some(0.0)
    } else if let UniqueK::One(k) = unique {
        let sign = if wdy < 0.0 { -1.0 } else { 1.0 };
        Some(clean_zero(sign * (k as f32)))
    } else {
        None
    };
    Some(WebNotch { ticks })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn web_mouse_wheel_input_with_cancel(
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
    is_mac: bool,
    points: f32,
) -> WheelInput {
    web_mouse_wheel_input_with_meta(delta, phase, cancelled, scale, mods, is_mac, points, None)
}

#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn web_mouse_wheel_input_with_meta(
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
    is_mac: bool,
    points: f32,
    meta: Option<WebWheelMeta>,
) -> WheelInput {
    let shift = !is_mac && mods.shift && !mods.ctrl;
    let mut input = wheel_input_from_delta(
        delta,
        phase,
        cancelled,
        DeltaConfig {
            scale,
            mods,
            shift,
            points,
            vertical_points: points,
            page: false,
            is_macos: is_mac,
            is_win_or_linux: !is_mac,
            pinch: false,
        },
    );
    if let Some(notch) = web_pixel_delta_notch(delta, scale, is_mac, mods, meta) {
        input.precise = false;
        input.notch = true;
        input.ticks = notch.ticks;
    }
    input
}

/// Whether a browser `gesturestart` (Safari/WebKit pinch or rotation) at view point `point`
/// (falling back to the current pointer when absent) is claimed by a Rune gesture handler.
/// Document mode and `fit_height` canvases always leave browser pinch-zoom alone.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn web_gesture_start(
    rt: &RuntimeCore,
    point: Option<(f32, f32)>,
    document: bool,
    fit_height: bool,
) -> bool {
    if document || fit_height { return false; }
    point.or_else(|| rt.pointer()).is_some_and(|(x, y)| rt.has_magnify_or_rotate(x, y))
}

/// Suppresses Safari's concurrent `Ctrl+wheel` pinch while a trackpad `GestureEvent` is active.
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn web_wheel_suppressed_by_gesture(mods: crate::Mods, gesture_active: bool) -> bool {
    gesture_active && is_pinch_wheel_mods(mods)
}

/// Forwards a Safari/WebKit `GestureEvent` (`Began` / `Moved` / `Ended`) at `point` (or `rt.pointer()`).
#[cfg(any(target_arch = "wasm32", test))]
pub(crate) fn web_gesture(rt: &mut RuntimeCore, ev: crate::platform::web_math::pointer_telemetry::WebGestureEvent) -> bool {
    let Some((x, y)) = ev.point.or_else(|| rt.pointer()) else { return false };
    let moved = ev.phase == crate::GesturePhase::Moved;
    let d = if ev.scale_delta.is_finite() { ev.scale_delta } else { 0.0 };
    let r = if ev.rotation_deg.is_finite() { ev.rotation_deg } else { 0.0 };
    let (send_m, send_r) = (!moved || d != 0.0, !moved || r != 0.0);
    if send_m { rt.magnify_event(crate::MagnifyEvent::new(d).at(x, y).phase(ev.phase).cancelled(ev.cancelled)); }
    if send_r { rt.rotate_event(crate::RotateEvent::new(r).at(x, y).phase(ev.phase).cancelled(ev.cancelled)); }
    send_m || send_r
}

/// Translates a browser wheel delta in window points through [`wheel_core`], applying browser
/// policies: Ctrl+wheel only pinches outside document mode (unclaimed Ctrl+wheel stays with
/// browser zoom), and `fit_height` canvases leave vertical wheel to the page.
/// Returns `(redraw, sync_wheel_used)`.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn web_wheel(
    rt: &mut RuntimeCore,
    input: WheelInput,
    document: bool,
    fit_height: bool,
) -> (bool, Option<bool>) {
    let Some((x, y)) = rt.pointer() else { return (false, None) };
    // A page's pinch is the browser's zoom; elsewhere unclaimed Ctrl+wheel (without Alt/Option)
    // stays with browser zoom instead of falling through to scroll.
    if is_pinch_wheel_mods(input.mods) {
        let used = !document && rt.pinch_wheel(x, y, input.dy, input.ticks);
        return (used, Some(used));
    }
    // On a content-sized embedded canvas, vertical wheel belongs to the page unless a
    // horizontal strip is being scrolled.
    if fit_height && input.dx.abs() <= input.dy.abs() {
        return (false, None);
    }
    let outcome = wheel_core(rt, WheelInput { pinch: false, ..input });
    (outcome != WheelOutcome::Ignored, None)
}

/// Returns whether a winit wheel delta comes from a discrete mouse-wheel notch on a platform
/// whose browsers ease notched wheels (including Firefox's `DOM_DELTA_LINE` on web).
///
/// On macOS, AppKit's `hasPreciseScrollingDeltas == false` (mapped by winit to `LineDelta`)
/// already isolates discrete physical mouse wheels from trackpads, Magic Mouse, Mighty Mouse,
/// and smooth-scroll utilities (`PixelDelta`), while OS scroll acceleration makes those line
/// deltas fractional; matching Chromium (`components/input/web_input_event_builders_mac.mm`
/// and `cc/input/input_handler.cc::ShouldAnimateScroll`), every macOS `LineDelta` is a notch.
/// On Windows and Linux, whole lines are a notched wheel while a free-spinning wheel or a
/// precision touchpad sends fractions (the run decides, `WheelLock::notched`).
pub(crate) fn line_delta_is_notch(delta: MouseScrollDelta, is_macos: bool, is_win_or_linux: bool) -> bool {
    match delta {
        MouseScrollDelta::LineDelta(_, _) if is_macos => true,
        MouseScrollDelta::LineDelta(x, y) if is_win_or_linux => x.fract() == 0.0 && y.fract() == 0.0,
        _ => false,
    }
}

/// Translates a `MouseScrollDelta` with host-neutral `Mods` into runtime pinch-wheel,
/// `WheelEvent`, or pointer-less phase begin/end notifications, scaled into view points.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn wheel_from_delta(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    wheel_from_delta_with_cancel(rt, delta, phase, false, scale, mods)
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn wheel_from_delta_with_cancel(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    // Shift turns mouse-wheel line deltas horizontal; pixel-precise touchpad deltas keep their
    // axes in `on_wheel` (matching macOS and Wayland layer-shell), while unhandled deltas still
    // go through `shift_scroll_delta` when scrolling.
    let shift = crate::runtime::SHIFT_TURNS_WHEEL && mods.shift && !mods.ctrl && !precise;
    // In window points: a wheel turns as far on screen at any zoom, as Chromium's does,
    // and a pinch is the same gesture whatever the zoom.
    #[cfg(target_os = "windows")]
    let (points, vertical_points, page) = match rt.wheel_line() {
        Some(line) => (line, line, false),
        None => rt.windows_wheel_points(delta, shift),
    };
    #[cfg(not(target_os = "windows"))]
    let (points, vertical_points, page) = {
        let p = rt.wheel_line().unwrap_or(crate::runtime::LINE_POINTS);
        (p, p, false)
    };
    let input = wheel_input_from_delta(
        delta,
        phase,
        cancelled,
        DeltaConfig {
            scale,
            mods,
            shift,
            points,
            vertical_points,
            page,
            is_macos: cfg!(target_os = "macos"),
            is_win_or_linux: cfg!(any(
                target_os = "windows",
                all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            )),
            // Off macOS, trackpad pinches arrive as Ctrl + wheel; on macOS, real trackpad pinches
            // arrive as native PinchGesture events while Control + scroll / Control + Option +
            // scroll must scroll normally instead of being swallowed by an ancestor on_magnify.
            pinch: delta_pinch_enabled(cfg!(target_os = "macos")),
        },
    );
    wheel_core(rt, input)
}


#[cfg(test)]
pub(crate) fn windows_wheel_from_delta_with_count(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: crate::Mods,
    spi_count: u32,
) -> WheelOutcome {
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    let shift = mods.shift && !mods.ctrl && !precise;
    let (points, vertical_points, page) = match rt.wheel_line() {
        Some(line) => (line, line, false),
        None => rt.resolve_windows_wheel_points(delta, spi_count, shift),
    };
    let input = wheel_input_from_delta(
        delta,
        phase,
        false,
        DeltaConfig {
            scale,
            mods,
            shift,
            points,
            vertical_points,
            page,
            is_macos: false,
            is_win_or_linux: true,
            pinch: true,
        },
    );
    wheel_core(rt, input)
}

/// Translates a winit `MouseWheel` event into runtime pinch-wheel, `WheelEvent`, or
/// pointer-less phase begin/end notifications, scaled into view points.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn wheel(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: ModifiersState,
) {
    let _ = wheel_from_delta(rt, delta, phase, scale, map_mods(mods));
}

/// Translates a winit `MouseWheel` event preserving `cancelled` from `TouchPhase::Cancelled`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn wheel_step(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: ModifiersState,
) {
    let _ = wheel_from_delta_with_cancel(rt, delta, phase, cancelled, scale, map_mods(mods));
}

/// Translates a phased, pixel-precise OS touchpad scroll delta (physical pixels) with an
/// explicit `momentum` flag (Windows `IDirectManipulation` inertia) into runtime pinch-wheel,
/// `WheelEvent`, or pointer-less phase begin/end notifications, scaled by `scale` and `rt.zoom()`.
#[cfg_attr(not(any(target_os = "windows", test)), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn wheel_precise_step(
    rt: &mut RuntimeCore,
    dx_px: f64,
    dy_px: f64,
    phase: crate::GesturePhase,
    momentum: bool,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    if !scale.is_finite() || scale <= 0.0 || !dx_px.is_finite() || !dy_px.is_finite() {
        return WheelOutcome::Ignored;
    }
    let dx = clean_zero((dx_px as f32) / scale);
    let dy = clean_zero((dy_px as f32) / scale);
    if !dx.is_finite() || !dy.is_finite() {
        return WheelOutcome::Ignored;
    }
    match rt.pointer() {
        Some((x, y)) if is_pinch_wheel_mods(mods) && !momentum && rt.pinch_wheel(x, y, dy, None) => WheelOutcome::Pinched,
        Some((x, y)) => {
            let zoom = rt.zoom();
            if !zoom.is_finite() || zoom <= 0.0 {
                return WheelOutcome::Ignored;
            }
            let zdx = clean_zero(dx / zoom);
            let zdy = clean_zero(dy / zoom);
            if !zdx.is_finite() || !zdy.is_finite() {
                return WheelOutcome::Ignored;
            }
            rt.wheel_event(
                crate::WheelEvent::new(zdx, zdy)
                    .at(x, y)
                    .mods(mods)
                    .phase(phase)
                    .momentum(momentum)
                    .cancelled(cancelled)
                    .precise(true)
                    .notch(false),
            );
            WheelOutcome::Scrolled
        }
        None if phase == crate::GesturePhase::Began => {
            rt.wheel_began();
            WheelOutcome::Scrolled
        }
        None if phase == crate::GesturePhase::Ended => {
            if cancelled { rt.wheel_cancelled(); } else { rt.wheel_ended(); }
            WheelOutcome::Scrolled
        }
        None => WheelOutcome::Ignored,
    }
}

/// Translates a winit `PinchGesture` at the current pointer; returns true when delivered.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn magnify(rt: &mut RuntimeCore, delta: f64, phase: crate::GesturePhase, cancelled: bool) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.magnify_event(crate::MagnifyEvent::new(delta as f32).at(x, y).phase(phase).cancelled(cancelled));
    true
}

/// Translates a winit `RotationGesture` at the current pointer; returns true when delivered.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn rotate(rt: &mut RuntimeCore, delta: f32, phase: crate::GesturePhase, cancelled: bool) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.rotate_event(crate::RotateEvent::new(delta).at(x, y).phase(phase).cancelled(cancelled));
    true
}

/// Translates a winit `DoubleTapGesture` at the current pointer; returns true when delivered.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(crate) fn smart_magnify(rt: &mut RuntimeCore) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.smart_magnify(x, y);
    true
}

#[cfg(test)]
#[path = "wheel_web_tests.rs"]
mod web_tests;
