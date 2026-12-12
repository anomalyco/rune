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

/// Matches an integer `|wheelDelta|` magnitude `ai` against Blink's zoom-truncated mouse-wheel
/// tick formula `trunc(120 * k / zoom)` for positive integer notch counts `k >= 1`.
///
/// Exact dyadic zooms (`(zoom * 64.0).fract() == 0.0`, e.g. `1.0`, `1.25`, `1.5`, `1.75`, `2.0`,
/// `0.75`, `0.5`) are checked at their exact value; non-dyadic zooms (`1.4`, `1.1`, `0.9`, `0.8`,
/// `4/3`, …) widen by `±2.5e-7` to cover `f32` ULP representation of `window.devicePixelRatio`.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
fn match_zoom_notch_count(ai: f64, zoom: f64) -> Option<i32> {
    if !zoom.is_finite() || !(0.2..=16.0).contains(&zoom) {
        return None;
    }
    let k_est = (((ai + 0.5) * zoom) / 120.0).round();
    if !k_est.is_finite() || k_est > 10_000.0 {
        return None;
    }
    let center = (k_est as i32).max(1);
    let (z_lo, z_hi) = if (zoom * 64.0).fract() == 0.0 {
        (zoom, zoom)
    } else {
        (zoom - 2.5e-7, zoom + 2.5e-7)
    };
    for k in [center - 1, center, center + 1] {
        if k < 1 {
            continue;
        }
        let lo = (120.0 * f64::from(k) / z_hi).trunc();
        let hi = (120.0 * f64::from(k) / z_lo).trunc();
        if (lo..=hi).contains(&ai) {
            return Some(k);
        }
    }
    None
}

/// Classifies whether a browser `MouseScrollDelta::PixelDelta` came from a discrete notched mouse
/// wheel (as Chromium and WebKit/Safari emit with `deltaMode === 0`) rather than a continuous
/// touchpad/trackpad or free-spinning wheel.
///
/// Requires single-axis motion (`delta_x == 0.0` XOR `delta_y == 0.0`) with opposite-sign integer
/// legacy `wheelDeltaX`/`wheelDeltaY` present on that axis matching `trunc(120 * k / zoom)` for a
/// positive integer notch count `k >= 1` across `zoom = 1.0`, `scale`, and common compound
/// `(os_scale, browser_zoom)` ratios (excluding Blink/WebKit's continuous
/// `wheelDelta = trunc(-3 * delta)` trackpad formula).
///
/// Returns `Some(ticks)` in Rune's vertical tick sign convention (positive = wheel up / content
/// down, matching `LineDelta`; `0.0` for horizontal-only notches) when discrete, or `None` to
/// keep the event pixel-precise.
#[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
pub(crate) fn web_pixel_delta_notch_ticks(
    delta: MouseScrollDelta,
    scale: f32,
    is_mac: bool,
    mods: crate::Mods,
    meta: Option<WebWheelMeta>,
) -> Option<f32> {
    let MouseScrollDelta::PixelDelta(_) = delta else {
        return None;
    };
    if is_pinch_wheel_mods(mods) {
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
    if ai < 1.0 || (a - ai).abs() >= 0.01 {
        return None;
    }
    // Reject Blink/WebKit's continuous trackpad formula (`static_cast<int>(-3.0 * delta)`,
    // whose truncation error is in `[0.0, 1.0)` — e.g. a fast 40 px swipe producing
    // `wheelDeltaY = -120`, or `-85` at 140% zoom).
    if (f64::from(wd) + 3.0 * f64::from(d)).abs() <= 1.25 {
        return None;
    }
    let s = f64::from(scale);
    // Evaluate candidate browser zoom divisors in deterministic priority order: `1.0` first so
    // unscaled `±120 * k` on Safari / 100%-zoom HiDPI always recovers exact `k`, then `scale`
    // and compound `(os_scale, browser_zoom)` ratios (`scale / os_scale`).
    let mac_hi = [1.0, s / 2.0, s, s / 3.0];
    let mac_lo = [1.0, s, s / 2.0];
    let win_linux = [
        1.0,
        s,
        s / 1.25,
        s / 1.5,
        s / 1.75,
        s / 2.0,
        s / 2.25,
        s / 2.5,
        s / 3.0,
    ];
    let candidates: &[f64] = if is_mac {
        if s >= 1.75 { &mac_hi } else { &mac_lo }
    } else {
        &win_linux
    };
    let k = candidates
        .iter()
        .find_map(|&zoom| match_zoom_notch_count(ai, zoom))?;
    if meta.delta_y != 0.0 {
        let sign = if wdy < 0.0 { -1.0 } else { 1.0 };
        Some(clean_zero(sign * (k as f32)))
    } else {
        Some(0.0)
    }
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
    if let Some(ticks) = web_pixel_delta_notch_ticks(delta, scale, is_mac, mods, meta) {
        input.precise = false;
        input.notch = true;
        input.ticks = Some(ticks);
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
