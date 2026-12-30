use super::*;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub mod notch;
#[cfg(any(test, feature = "test-hooks"))]
use notch::BROWSER_ZOOMS;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use notch::{WebNotch, WebWheelMeta, decode_web_wheel_meta, web_pixel_delta_notch};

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
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[inline]
#[doc(hidden)] pub const fn delta_pinch_enabled(is_macos: bool) -> bool {
    !is_macos
}

/// Translates a host-neutral wheel input (window points) into runtime pinch-wheel, `WheelEvent`,
/// or pointer-less phase begin/end notifications, scaled into view points.
#[doc(hidden)] pub fn wheel_core(rt: &mut RuntimeCore, input: WheelInput) -> WheelOutcome {
    wheel_core_with_inverted(rt, input, None)
}

/// Variant of [`wheel_core`] carrying optional OS direction-inversion metadata
/// ([`crate::WheelEvent::inverted`]) without growing [`WheelInput`].
#[doc(hidden)] pub fn wheel_core_with_inverted(
    rt: &mut RuntimeCore,
    input: WheelInput,
    inverted: Option<bool>,
) -> WheelOutcome {
    wheel_core_with_meta(rt, input, inverted, None)
}

/// Variant of [`wheel_core`] carrying optional OS direction-inversion and explicit momentum
/// metadata without growing [`WheelInput`].
#[doc(hidden)] pub fn wheel_core_with_meta(
    rt: &mut RuntimeCore,
    input: WheelInput,
    inverted: Option<bool>,
    momentum: Option<bool>,
) -> WheelOutcome {
    match rt.pointer() {
        // Off macOS a trackpad pinch is a Ctrl + wheel; exclude Alt/Option so Ctrl+Option+wheel
        // stays an ordinary scroll/pan.
        Some((x, y)) if input.pinch && is_pinch_wheel_mods(input.mods) && momentum != Some(true) && rt.pinch_wheel(x, y, input.dy, input.ticks.get()) => WheelOutcome::Pinched,
        Some((x, y)) => {
            let zoom = rt.zoom();
            let mut ev = crate::WheelEvent::new(input.dx / zoom, input.dy / zoom)
                .at(x, y)
                .mods(input.mods)
                .phase(input.phase)
                .cancelled(input.cancelled)
                .precise(input.precise)
                .notch(input.notch)
                .ticks(input.ticks.get())
                .ticks_x(input.ticks_x.get())
                .unrouted_dy(input.unrouted_dy.map(|dy| dy / zoom))
                .page(input.page)
                .inverted(inverted);
            if let Some(m) = momentum { ev = ev.momentum(m); }
            rt.wheel_event_with_source(ev, input.source.is_known(), input.source.is_sub_detent());
            WheelOutcome::Scrolled
        }
        None if input.phase == crate::GesturePhase::Began => {
            rt.wheel_began_with_momentum(momentum);
            WheelOutcome::Scrolled
        }
        None if input.phase == crate::GesturePhase::Ended => {
            if input.cancelled { rt.wheel_cancelled(); } else { rt.wheel_ended(); }
            WheelOutcome::Scrolled
        }
        None => WheelOutcome::Ignored,
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[inline]
fn clean_zero(v: f32) -> f32 { if v == 0.0 { 0.0 } else { v } }

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[derive(Clone, Copy)]
struct DeltaConfig {
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub mods: crate::Mods,
    #[doc(hidden)] pub shift: bool,
    points: f32,
    vertical_points: f32,
    #[doc(hidden)] pub page: bool,
    source: MouseScrollSource,
    source_kind: WheelSourceKind,
    is_macos: bool,
    is_win_or_linux: bool,
    #[doc(hidden)] pub pinch: bool,
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub fn to_wheel_scroll_delta(delta: MouseScrollDelta) -> crate::runtime::WheelScrollDelta {
    match delta {
        MouseScrollDelta::LineDelta(x, y) => crate::runtime::WheelScrollDelta::Line(x, y),
        MouseScrollDelta::PixelDelta(p) => crate::runtime::WheelScrollDelta::Pixel(p.x, p.y),
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn wheel_input_from_delta(delta: MouseScrollDelta, phase: crate::GesturePhase, cancelled: bool, cfg: DeltaConfig) -> WheelInput {
    let precise = matches!(delta, MouseScrollDelta::PixelDelta(_));
    let (dx, dy, shifted_dy) =
        crate::runtime::wheel_delta_routed(to_wheel_scroll_delta(delta), cfg.scale, cfg.shift, cfg.points);
    let unrouted_dy = shifted_dy.and_then(|d| {
        let v = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * cfg.vertical_points,
            MouseScrollDelta::PixelDelta(_) => d,
        };
        (v != 0.0).then_some(v)
    });
    let (ticks_x, ticks) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (CompactOptF32::some(clean_zero(x)), CompactOptF32::some(clean_zero(y))),
        MouseScrollDelta::PixelDelta(_) => (CompactOptF32::NONE, CompactOptF32::NONE),
    };
    let notch = line_delta_is_notch_for_source(delta, cfg.source, cfg.is_macos, cfg.is_win_or_linux);
    WheelInput {
        dx: clean_zero(dx),
        dy: clean_zero(dy),
        ticks,
        ticks_x,
        unrouted_dy,
        page: cfg.page,
        mods: cfg.mods,
        phase,
        cancelled,
        precise,
        notch,
        pinch: cfg.pinch,
        source: cfg.source_kind,
    }
}

/// Converts browser `WheelEvent.DOM_DELTA_PAGE` page counts (positive moving content right and
/// down) into window points, matching Chromium's 0.875 page fraction and Shift-axis turn.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn wheel_page_delta(rt: &RuntimeCore, dx_pages: f32, dy_pages: f32, shift: bool) -> (f32, f32) {
    const PAGE_FRACTION: f32 = 0.875;
    let (w, h) = rt.window_viewport();
    if shift && dx_pages == 0.0 {
        (dy_pages * w * PAGE_FRACTION, 0.0)
    } else {
        (dx_pages * w * PAGE_FRACTION, dy_pages * h * PAGE_FRACTION)
    }
}

/// Builds a page-granularity [`WheelInput`] from browser `WheelEvent.DOM_DELTA_PAGE` counts,
/// keeping raw vertical/horizontal page counts in `ticks`/`ticks_x`, marking `page = true`, and recording the
/// pre-shift vertical page delta (computed from viewport height) in `unrouted_dy` when Shift
/// turns the scroll horizontal.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn wheel_page_input(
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
        ticks: CompactOptF32::some(clean_zero(dy_pages)),
        ticks_x: CompactOptF32::some(clean_zero(dx_pages)),
        unrouted_dy,
        page: true,
        mods,
        phase: crate::GesturePhase::Moved,
        cancelled: false,
        precise: false,
        notch,
        pinch: false,
        source: WheelSourceKind::Unknown,
    }
}

/// Builds a browser [`WheelInput`] from a winit `MouseWheel` delta (`DOM_DELTA_LINE` or
/// `DOM_DELTA_PIXEL`). On macOS AppKit swaps Shift+mouse-wheel before the browser sees it while
/// leaving Shift+trackpad vertical; elsewhere browsers that keep `deltaX == 0` rely on
/// `wheel_delta_routed` to swap vertical into horizontal without double-swapping when `dx != 0`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn web_mouse_wheel_input(
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: crate::Mods,
    is_mac: bool,
    points: f32,
) -> WheelInput {
    web_mouse_wheel_input_with_cancel(delta, phase, false, scale, mods, is_mac, points)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn web_mouse_wheel_input_with_cancel(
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

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn web_mouse_wheel_input_with_meta(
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
            source: MouseScrollSource::Unknown,
            source_kind: WheelSourceKind::Unknown,
            is_macos: is_mac,
            is_win_or_linux: !is_mac,
            pinch: false,
        },
    );
    if let Some(notch) = web_pixel_delta_notch(delta, scale, is_mac, mods, meta) {
        input.precise = false;
        input.notch = true;
        input.ticks = CompactOptF32::from_option(notch.ticks);
        input.ticks_x = CompactOptF32::from_option(notch.ticks_x);
    }
    input
}

/// Whether a browser `gesturestart` (Safari/WebKit pinch or rotation) at view point `point`
/// (falling back to the current pointer when absent) is claimed by a Rune gesture handler.
/// Document mode and `fit_height` canvases always leave browser pinch-zoom alone.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn web_gesture_start(
    rt: &RuntimeCore,
    point: Option<(f32, f32)>,
    document: bool,
    fit_height: bool,
) -> bool {
    if document || fit_height { return false; }
    point.or_else(|| rt.pointer()).is_some_and(|(x, y)| rt.has_magnify_or_rotate(x, y))
}

/// Suppresses Safari's concurrent `Ctrl+wheel` pinch while a trackpad `GestureEvent` is active.
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn web_wheel_suppressed_by_gesture(mods: crate::Mods, gesture_active: bool) -> bool {
    gesture_active && is_pinch_wheel_mods(mods)
}

/// Forwards a Safari/WebKit `GestureEvent` (`Began` / `Moved` / `Ended`) at `point` (or `rt.pointer()`).
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn web_gesture(rt: &mut RuntimeCore, ev: crate::platform::target_hooks::WebGestureEvent) -> bool {
    let Some((x, y)) = ev.point.or_else(|| rt.pointer()) else { return false };
    let moved = ev.phase == crate::GesturePhase::Moved;
    let d = if ev.scale_delta.is_finite() { ev.scale_delta } else { 0.0 };
    let r = if ev.rotation_deg.is_finite() { ev.rotation_deg } else { 0.0 };
    let (send_m, send_r) = (!moved || d != 0.0, !moved || r != 0.0);
    if send_m { rt.magnify_event(crate::MagnifyEvent::new(d).at(x, y).phase(ev.phase).cancelled(ev.cancelled)); }
    if send_r { rt.rotate_event(crate::RotateEvent::new(r).at(x, y).phase(ev.phase).cancelled(ev.cancelled)); }
    send_m || send_r
}

/// Translates a browser wheel delta in window points through [`RuntimeCore::web_wheel_event`]
/// (or [`wheel_core`] for `fit_height`), applying browser policies: Ctrl+wheel only pinches
/// outside document mode (unclaimed Ctrl+wheel stays with browser zoom), `fit_height` canvases
/// leave vertical wheel to the page, and non-`fit_height` canvases report whether Rune claimed
/// the gesture so `bridge.js` leaves unclaimed sideways swipes and overscroll to the browser.
/// Returns `(redraw, sync_wheel_used)`.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn web_wheel(
    rt: &mut RuntimeCore,
    input: WheelInput,
    document: bool,
    fit_height: bool,
) -> (bool, Option<bool>) {
    web_wheel_with_inverted(rt, input, document, fit_height, None)
}

/// Variant of [`web_wheel`] carrying optional OS direction-inversion metadata
/// ([`crate::WheelEvent::inverted`]).
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn web_wheel_with_inverted(
    rt: &mut RuntimeCore,
    input: WheelInput,
    document: bool,
    fit_height: bool,
    inverted: Option<bool>,
) -> (bool, Option<bool>) {
    web_wheel_at(rt, input, document, fit_height, inverted, None)
}

/// Variant of [`web_wheel_with_inverted`] routing at an explicit view-space `point` sampled from
/// the browser `WheelEvent` (`clientX`/`clientY`), falling back to `rt.pointer()` when absent (and
/// keeping the locked pointer while pointer lock is active).
///
/// Browsers on macOS deliver `wheel` events to inactive windows without dispatching
/// `pointermove`/`pointerover`, so `rt.pointer()` can be `None` or stale across panes after blur.
/// Routing at `point` scrolls the viewport under the cursor without leaving persistent hover state
/// on an inactive window.
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn web_wheel_at(
    rt: &mut RuntimeCore,
    input: WheelInput,
    document: bool,
    fit_height: bool,
    inverted: Option<bool>,
    point: Option<(f32, f32)>,
) -> (bool, Option<bool>) {
    let point = point.filter(|(x, y)| x.is_finite() && y.is_finite());
    let target = if rt.pointer_locked() {
        rt.pointer().or(point)
    } else {
        point.or_else(|| rt.pointer())
    };
    let Some((x, y)) = target else {
        return (false, (!fit_height).then_some(false));
    };
    // A page's pinch is the browser's zoom; elsewhere unclaimed Ctrl+wheel (without Alt/Option)
    // stays with browser zoom instead of falling through to scroll.
    if is_pinch_wheel_mods(input.mods) {
        let used = !document && rt.pinch_wheel(x, y, input.dy, input.ticks.get());
        return (used, Some(used));
    }
    // On a content-sized embedded canvas, vertical wheel belongs to the page unless a
    // horizontal strip is being scrolled.
    if fit_height && input.dx.abs() <= input.dy.abs() {
        return (false, None);
    }
    let zoom = rt.zoom();
    let ev = crate::WheelEvent::new(input.dx / zoom, input.dy / zoom)
        .at(x, y)
        .mods(input.mods)
        .phase(input.phase)
        .cancelled(input.cancelled)
        .precise(input.precise)
        .notch(input.notch)
        .ticks(input.ticks.get())
        .ticks_x(input.ticks_x.get())
        .unrouted_dy(input.unrouted_dy.map(|dy| dy / zoom))
        .page(input.page)
        .inverted(inverted);
    if fit_height {
        rt.wheel_event_with_source(ev, input.source.is_known(), input.source.is_sub_detent());
        return (true, None);
    }
    let (redraw, claimed) = rt.web_wheel_event_with_source(
        ev,
        input.source.is_known(),
        input.source.is_sub_detent(),
    );
    (redraw, Some(claimed))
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
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn line_delta_is_notch(delta: MouseScrollDelta, is_macos: bool, is_win_or_linux: bool) -> bool {
    line_delta_is_notch_for_source(delta, MouseScrollSource::Unknown, is_macos, is_win_or_linux)
}

/// Maps a backend [`MouseScrollSource`] and platform flags to [`WheelSourceKind`].
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[inline]
#[doc(hidden)] pub const fn wheel_source_kind(
    source: MouseScrollSource,
    is_macos: bool,
    is_win_or_linux: bool,
) -> WheelSourceKind {
    if is_macos {
        WheelSourceKind::Known
    } else if is_win_or_linux && matches!(source, MouseScrollSource::Wheel) {
        WheelSourceKind::HiResWheel
    } else if !matches!(source, MouseScrollSource::Unknown) {
        WheelSourceKind::Known
    } else {
        WheelSourceKind::Unknown
    }
}

/// Variant of [`line_delta_is_notch`] using an explicit physical [`MouseScrollSource`].
///
/// On Windows and Linux, a known [`MouseScrollSource::Wheel`] eases fractional `LineDelta`
/// packets (high-resolution sub-detent wheels), a known [`MouseScrollSource::Touchpad`] stays
/// direct 1:1 even on whole lines, and [`MouseScrollSource::Unknown`] keeps the integrality
/// fallback (`x.fract() == 0.0 && y.fract() == 0.0`).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn line_delta_is_notch_for_source(
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    is_macos: bool,
    is_win_or_linux: bool,
) -> bool {
    match delta {
        MouseScrollDelta::LineDelta(_, _) if is_macos => true,
        MouseScrollDelta::LineDelta(_, _) if is_win_or_linux && source == MouseScrollSource::Wheel => true,
        MouseScrollDelta::LineDelta(_, _) if is_win_or_linux && source == MouseScrollSource::Touchpad => false,
        MouseScrollDelta::LineDelta(x, y) if is_win_or_linux => x.fract() == 0.0 && y.fract() == 0.0,
        _ => false,
    }
}

/// Translates a `MouseScrollDelta` with host-neutral `Mods` into runtime pinch-wheel,
/// `WheelEvent`, or pointer-less phase begin/end notifications, scaled into view points.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn wheel_from_delta(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    wheel_from_delta_with_cancel(rt, delta, phase, false, scale, mods)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn wheel_from_delta_with_cancel(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    wheel_from_delta_with_source(rt, delta, MouseScrollSource::Unknown, phase, cancelled, scale, mods)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn wheel_from_delta_with_source(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
) -> WheelOutcome {
    wheel_from_delta_with_inverted(rt, delta, source, phase, cancelled, scale, mods, None)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn wheel_from_delta_with_inverted(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
    inverted: Option<bool>,
) -> WheelOutcome {
    wheel_from_delta_with_meta(rt, delta, source, phase, cancelled, scale, mods, inverted, None)
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn wheel_from_delta_with_meta(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: crate::Mods,
    inverted: Option<bool>,
    momentum: Option<bool>,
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
        None => rt.windows_wheel_points(to_wheel_scroll_delta(delta), shift),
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
            source,
            source_kind: wheel_source_kind(
                source,
                cfg!(target_os = "macos"),
                cfg!(any(
                    target_os = "windows",
                    all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
                )),
            ),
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
    wheel_core_with_meta(rt, input, inverted, momentum)
}


#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn windows_wheel_from_delta_with_count(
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
        None => rt.resolve_windows_wheel_points(to_wheel_scroll_delta(delta), spi_count, shift),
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
            source: MouseScrollSource::Unknown,
            source_kind: WheelSourceKind::Unknown,
            is_macos: false,
            is_win_or_linux: true,
            pinch: true,
        },
    );
    wheel_core(rt, input)
}

/// Translates a winit `MouseWheel` event into runtime pinch-wheel, `WheelEvent`, or
/// pointer-less phase begin/end notifications, scaled into view points.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn wheel(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    scale: f32,
    mods: ModifiersState,
) {
    let _ = wheel_from_delta(rt, delta, phase, scale, map_mods(mods));
}

/// Translates a winit `MouseWheel` event preserving `cancelled` from `TouchPhase::Cancelled`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn wheel_step(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: ModifiersState,
) {
    wheel_step_with_source(rt, delta, MouseScrollSource::Unknown, phase, cancelled, scale, mods);
}

/// Translates a winit `MouseWheel` event with its physical [`MouseScrollSource`], preserving
/// `cancelled` from `TouchPhase::Cancelled`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub fn wheel_step_with_source(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: ModifiersState,
) {
    wheel_step_with_inverted(rt, delta, source, phase, cancelled, scale, mods, None);
}

/// Translates a winit `MouseWheel` event with its physical [`MouseScrollSource`], `cancelled`
/// flag, and optional OS direction-inversion metadata ([`crate::WheelEvent::inverted`]).
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn wheel_step_with_inverted(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: ModifiersState,
    inverted: Option<bool>,
) {
    wheel_step_with_meta(rt, delta, source, phase, cancelled, scale, mods, inverted, None);
}

/// Translates a winit `MouseWheel` event with its physical [`MouseScrollSource`], `cancelled`
/// flag, optional OS direction-inversion metadata, and optional explicit OS momentum flag.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn wheel_step_with_meta(
    rt: &mut RuntimeCore,
    delta: MouseScrollDelta,
    source: MouseScrollSource,
    phase: crate::GesturePhase,
    cancelled: bool,
    scale: f32,
    mods: ModifiersState,
    inverted: Option<bool>,
    momentum: Option<bool>,
) {
    let _ = wheel_from_delta_with_meta(rt, delta, source, phase, cancelled, scale, map_mods(mods), inverted, momentum);
}

/// Translates a phased, pixel-precise OS touchpad scroll delta (physical pixels) with an
/// explicit `momentum` flag (Windows `IDirectManipulation` inertia) into runtime pinch-wheel,
/// `WheelEvent`, or pointer-less phase begin/end notifications, scaled by `scale` and `rt.zoom()`.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(target_os = "windows", test, feature = "test-hooks")), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn wheel_precise_step(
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
            rt.wheel_began_with_momentum(Some(momentum));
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
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn magnify(rt: &mut RuntimeCore, delta: f64, phase: crate::GesturePhase, cancelled: bool) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.magnify_event(crate::MagnifyEvent::new(delta as f32).at(x, y).phase(phase).cancelled(cancelled));
    true
}

/// Translates a winit `RotationGesture` at the current pointer; returns true when delivered.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn rotate(rt: &mut RuntimeCore, delta: f32, phase: crate::GesturePhase, cancelled: bool) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.rotate_event(crate::RotateEvent::new(delta).at(x, y).phase(phase).cancelled(cancelled));
    true
}

/// Translates a winit `DoubleTapGesture` at the current pointer; returns true when delivered.
#[cfg_attr(any(target_arch = "wasm32", target_os = "ios", target_os = "android"), allow(dead_code))]
#[doc(hidden)] pub fn smart_magnify(rt: &mut RuntimeCore) -> bool {
    let Some((x, y)) = rt.pointer() else { return false };
    rt.smart_magnify(x, y);
    true
}
