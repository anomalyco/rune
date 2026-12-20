//! Horizontal scrolling for `El::scroll_x` and `El::scroll_xy` viewports: the axis a wheel or
//! trackpad gesture locks to, Shift with a mouse wheel, momentum, `Tx::scroll_into_view` and
//! `Tx::scroll_to_x` on x.
//!
//! A gesture moves one axis, picked after opening diagonal motion clears a small slop, as
//! AppKit's predominant-axis scrolling does: mostly horizontal goes to the innermost horizontal viewport under the pointer, else to
//! the innermost vertical one, and a diagonal never moves both. The gesture keeps that axis
//! wherever the pointer ends up, as AppKit latches a gesture to the view it began on: one that
//! began outside any horizontal viewport stays vertical when the content scrolls one under the
//! pointer. Without phases (a mouse wheel), only a pause or a delta wholly on the other axis
//! ends the lock, so Shift + wheel and then the plain wheel each scroll at once.
#[doc(hidden)] pub mod lock;
#[doc(hidden)] pub mod overflow;

use super::*;
use crate::machine::Attempt;

#[cfg(any(test, feature = "test-helpers"))]
use lock::{GestureKind, MOMENTUM_GAP, PHASED_IDLE, WHEEL_IDLE, WheelPhase, WheelRun};
#[doc(hidden)] pub use lock::{WheelLock, WheelOwner};

/// Host-neutral wheel or trackpad scroll delta in lines or physical pixels.
#[cfg(any(not(any(target_os = "ios", target_os = "android")), any(test, feature = "test-helpers")))]
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum WheelScrollDelta {
    Line(f32, f32),
    Pixel(f64, f64),
}

/// A wheel event's routed `(dx, dy, unrouted_dy)` in points, positive moving content right and
/// down. With Shift, a delta with no horizontal part turns horizontal (returning the pre-shift
/// vertical delta when non-zero), as browsers and Windows and Linux apps do for a mouse wheel.
/// macOS turns it itself (`shift` is false there), and a delta that already has a horizontal part
/// was turned by the system or comes from a trackpad.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub fn wheel_delta_routed(
    delta: WheelScrollDelta,
    scale: f32,
    shift: bool,
    line_points: f32,
) -> (f32, f32, Option<f32>) {
    let (dx, dy) = match delta {
        WheelScrollDelta::Pixel(x, y) => (x as f32 / scale, y as f32 / scale),
        WheelScrollDelta::Line(x, y) => (x * line_points, y * line_points),
    };
    if shift && dx == 0.0 {
        (dy, 0.0, (dy != 0.0).then_some(dy))
    } else {
        (dx, dy, None)
    }
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn wheel_delta(
    delta: WheelScrollDelta,
    scale: f32,
    shift: bool,
    line_points: f32,
) -> (f32, f32) {
    let (dx, dy, _) = wheel_delta_routed(delta, scale, shift, line_points);
    (dx, dy)
}

// Chromium 152: ui/events/event.cc (kWheelDelta on Linux), ui/events/x/events_x_utils.cc
// (XI2 scroll increments), ui/events/cocoa/cocoa_event_utils.h (kScrollbarPixelsPerCocoaTick),
// and a default 16 px `line-height: normal` (~19-20 CSS px) fallback on web for `DOM_DELTA_LINE`
// (e.g. Firefox `deltaY = 3` per notch -> ~60 CSS px instead of Chromium's 40 px/line = 120 px).
#[cfg(any(not(target_os = "windows"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub const LINE_POINTS: f32 = if cfg!(target_os = "linux") {
    120.0
} else if cfg!(target_arch = "wasm32") {
    20.0
} else {
    40.0
};

/// Process-wide cache for Windows `SPI_GETWHEELSCROLLLINES` and `SPI_GETWHEELSCROLLCHARS` so
/// wheel notches avoid synchronous Win32 `SystemParametersInfoW` syscalls. Packs `(gen << 32) | val`
/// per axis with `UNSET = u32::MAX - 1` so `u32::MAX` (`WHEEL_PAGESCROLL`) remains a distinct
/// cached value, failed queries never poison the cache, and `WM_SETTINGCHANGE` invalidates
/// immediately and race-freely via [`invalidate_windows_wheel_spi_cache`].
#[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
#[doc(hidden)] pub struct WindowsWheelSpiCache {
    lines: std::sync::atomic::AtomicU64,
    chars: std::sync::atomic::AtomicU64,
    epoch: std::sync::atomic::AtomicU32,
}

#[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
impl WindowsWheelSpiCache {
    const UNSET: u32 = u32::MAX - 1;

    #[doc(hidden)] pub const fn new() -> Self {
        Self {
            lines: std::sync::atomic::AtomicU64::new(Self::UNSET as u64),
            chars: std::sync::atomic::AtomicU64::new(Self::UNSET as u64),
            epoch: std::sync::atomic::AtomicU32::new(0),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    #[doc(hidden)] pub fn get_or_query(
        &self,
        horizontal: bool,
        default: u32,
        query: impl FnOnce() -> Option<u32>,
    ) -> u32 {
        use std::sync::atomic::Ordering;
        let slot = if horizontal { &self.chars } else { &self.lines };
        let epoch_before = self.epoch.load(Ordering::Acquire);
        let packed = slot.load(Ordering::Acquire);
        if (packed >> 32) as u32 == epoch_before {
            let cached = packed as u32;
            if cached != Self::UNSET {
                return cached;
            }
        }
        let Some(count) = query() else {
            return default;
        };
        if count != Self::UNSET && self.epoch.load(Ordering::Acquire) == epoch_before {
            slot.store((u64::from(epoch_before) << 32) | u64::from(count), Ordering::Release);
        }
        count
    }
}

#[cfg(target_os = "windows")]
static WINDOWS_WHEEL_SPI_CACHE: WindowsWheelSpiCache = WindowsWheelSpiCache::new();

/// Invalidates cached Windows `SPI_GETWHEELSCROLLLINES` / `SPI_GETWHEELSCROLLCHARS` values on
/// `WM_SETTINGCHANGE` so the next wheel notch re-queries `SystemParametersInfoW`.
#[cfg(target_os = "windows")]
#[doc(hidden)] pub fn invalidate_windows_wheel_spi_cache() {
    WINDOWS_WHEEL_SPI_CACHE.invalidate();
}

#[cfg(any(target_os = "windows", any(test, feature = "test-helpers")))]
impl RuntimeCore {
    /// Resolves Windows `LineDelta` points per notch from an `SPI_GETWHEELSCROLLLINES` /
    /// `SPI_GETWHEELSCROLLCHARS` `count`: `(routed_points, vertical_points, page)`.
    #[doc(hidden)] pub fn resolve_windows_wheel_points(
        &self,
        delta: WheelScrollDelta,
        count: u32,
        shift: bool,
    ) -> (f32, f32, bool) {
        let WheelScrollDelta::Line(x, y) = delta else {
            return (0.0, 0.0, false);
        };
        let horizontal = x != 0.0;
        // Chromium 152: ui/events/blink/web_input_event_builders_win.cc, WebMouseWheelEventBuilder.
        const POINTS_PER_SCROLL_LINE: f32 = 100.0 / 3.0;
        if !horizontal && count == u32::MAX {
            // WHEEL_PAGESCROLL: cc/input/input_handler.cc, ResolveScrollGranularityToPixels,
            // uses the smaller of the scroller and the window. Clamp after applying the ticks.
            let page_for = |horiz: bool| {
                const PAGE_FRACTION: f32 = 0.875;
                let viewport = self
                    .pointer()
                    .and_then(|(px, py)| self.scroll_at_axis(px, py, horiz))
                    .and_then(|id| self.tree.node_index.get(&id))
                    .map(|&i| self.node_local(i));
                let (window, scroller) = if horiz {
                    (self.viewport.0, viewport.map(|r| r.w))
                } else {
                    (self.viewport.1, viewport.map(|r| r.h))
                };
                let page = scroller.unwrap_or(window).min(window) * self.zoom() * PAGE_FRACTION;
                if y == 0.0 {
                    0.0
                } else {
                    page.max(1.0 / y.abs())
                }
            };
            let v_points = page_for(false);
            (
                if shift { page_for(true) } else { v_points },
                v_points,
                true,
            )
        } else {
            let pts = count as f32 * POINTS_PER_SCROLL_LINE;
            (pts, pts, false)
        }
    }
}

#[cfg(target_os = "windows")]
impl RuntimeCore {
    #[doc(hidden)] pub fn windows_wheel_points(
        &self,
        delta: WheelScrollDelta,
        shift: bool,
    ) -> (f32, f32, bool) {
        let WheelScrollDelta::Line(x, _) = delta else {
            return (0.0, 0.0, false);
        };
        let horizontal = x != 0.0;
        let default = if horizontal { 1u32 } else { 3u32 };
        let count = WINDOWS_WHEEL_SPI_CACHE.get_or_query(horizontal, default, || {
            crate::runtime::host_hooks::win32_wheel_scroll_chars(horizontal)
        });
        self.resolve_windows_wheel_points(delta, count, shift)
    }
}

/// Whether Shift turns the wheel on this platform (macOS does it before the app sees the event).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[doc(hidden)] pub const SHIFT_TURNS_WHEEL: bool = !cfg!(target_os = "macos");

/// Scroll delta after Chromium's Shift + vertical wheel horizontal turn
/// (`MouseWheelEventQueue::ProcessMouseWheelAck` / `GetPlatformSpecificDefaultEventAction`):
/// turns a purely-vertical Shift wheel (without Ctrl) horizontal when a host has not already
/// swapped `dx`. On macOS, a real Shift + trackpad (`precise == true`) stays vertical while a
/// Shift + mouse wheel (`!precise`) turns horizontal so headless/scripted calls match.
#[doc(hidden)] pub fn shift_scroll_delta(ev: crate::WheelEvent) -> (f32, f32) {
    if ev.mods.shift
        && !ev.mods.ctrl
        && ev.dx == 0.0
        && ev.dy != 0.0
        && (SHIFT_TURNS_WHEEL || !ev.precise)
    {
        (ev.dy, 0.0)
    } else {
        (ev.dx, ev.dy)
    }
}

impl ScrollState {
    /// The offset, velocity and limit on one axis.
    #[doc(hidden)] pub fn axis(&mut self, horizontal: bool) -> (&mut f64, f64) {
        if horizontal {
            (&mut self.x.offset, self.x.max)
        } else {
            (&mut self.offset, self.max)
        }
    }
}

impl requests::ScrollTables {
    /// A delta arrived: a gesture idle too long, or ended and not followed by its momentum,
    /// is over, and this delta starts the next. Without phases, a modifier change or a delta
    /// wholly on the other axis (Shift let go, a tilt, a second wheel) also starts a new gesture.
    #[inline]
    #[doc(hidden)] pub fn wheel_delta(
        &mut self,
        now: f64,
        dx: f32,
        dy: f32,
        mods: crate::Mods,
        pending: Option<Attempt>,
    ) -> bool {
        self.drop_holds();
        self.wheel_lock.delta(now, dx, dy, mods, pending)
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn web_wheel_delta(
        &mut self,
        now: f64,
        dx: f32,
        dy: f32,
        mods: crate::Mods,
        pending: Option<Attempt>,
        allow_flip: bool,
    ) -> bool {
        self.drop_holds();
        self.wheel_lock.delta_with_flip(now, dx, dy, mods, pending, allow_flip)
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_began_at(&mut self, now: f64, queued: bool, pending: Option<Attempt>) {
        let active = !matches!(self.wheel_lock.owner(), WheelOwner::Unpicked { .. });
        let os_momentum = !self.trackpad_momentum() || self.host_trackpad_momentum();
        self.wheel_lock
            .began(now, active, queued, pending, os_momentum);
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_ended_at(&mut self, now: f64, cancelled: bool) {
        self.wheel_lock.ended_at(now, cancelled);
    }

    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn restart_wheel_unphased(
        &mut self,
        now: f64,
        mods: crate::Mods,
        pending: Option<Attempt>,
    ) {
        self.wheel_lock.restart_unphased(now, mods, pending);
    }

    #[inline]
    #[doc(hidden)] pub fn wheel_lost(&mut self, pending: Option<Attempt>) {
        self.wheel_lock.lost(pending);
        self.clear_web_wheel_claim();
        for st in self.scrolls.values_mut() {
            st.hand.clear();
        }
    }

    /// Records the wheel actions remaining in a detached `run_action_queue_active` batch.
    #[inline]
    #[doc(hidden)] pub fn begin_wheel_drain<'a>(
        &mut self,
        actions: impl IntoIterator<Item = &'a Action>,
    ) {
        self.wheel_lock
            .begin_wheel_drain(actions.into_iter().filter_map(wheel_action_gesture));
    }

    /// Decrements the detached-batch count when a wheel action is popped for dispatch.
    #[inline]
    #[doc(hidden)] pub fn take_draining_wheel(&mut self, gesture: Attempt) {
        self.wheel_lock.take_draining_wheel(gesture);
    }

    /// Clears detached-batch wheel tracking when a drain pass exits.
    #[inline]
    #[doc(hidden)] pub fn clear_wheel_drain(&mut self) {
        self.wheel_lock.clear_wheel_drain();
    }
}

/// Returns the gesture carried by a queued wheel or wheel-repost action.
#[inline]
#[doc(hidden)] pub fn wheel_action_gesture(action: &Action) -> Option<Attempt> {
    match action {
        Action::Wheel(w) => Some(w.gesture),
        Action::WheelRepost(r) => Some(r.gesture),
        _ => None,
    }
}

impl RuntimeCore {
    /// A wheel or trackpad delta in points on both axes (positive moves content right and
    /// down). The gesture's first delta picks the axis and the rest of the gesture keeps it:
    /// mostly horizontal scrolls the innermost [`El::scroll_x`] or [`El::scroll_xy`] viewport
    /// under (x, y), anything else the innermost vertical one as [`Self::wheel`] does. Call
    /// [`Self::wheel_began`] and [`Self::wheel_ended`] where the platform reports phases;
    /// without them a pause of 0.1 s ends a gesture. An [`El::on_wheel`] handler under the
    /// pointer hears it first; [`Self::wheel_event`] also passes modifiers and phases.
    pub fn wheel_xy(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let dx = if dx.is_finite() { dx } else { 0.0 };
        let dy = if dy.is_finite() { dy } else { 0.0 };
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.wheel_event(crate::WheelEvent::new(dx, dy).at(x, y));
    }

    /// The gesture the oldest wheel delta still waiting for `on_wheel` handlers belongs to: the
    /// only owner a new gesture can hand over to, since the queue runs in order.
    #[doc(hidden)] pub fn wheel_pending(&self) -> Option<Attempt> {
        self.scroll
            .wheel_lock
            .draining_wheel_pending()
            .or_else(|| self.frame.queue.iter().find_map(wheel_action_gesture))
    }

    /// Whether a wheel delta waits in the queue or detached active drain batch for `on_wheel`
    /// handlers: one of gesture `of`, or of any gesture.
    #[doc(hidden)] pub fn wheel_queued(&self, of: Option<Attempt>) -> bool {
        self.scroll.wheel_lock.draining_wheel_queued(of)
            || self
                .frame
                .queue
                .iter()
                .any(|a| wheel_action_gesture(a).is_some_and(|g| of.is_none_or(|of| g == of)))
    }

    /// Scrolls by a delta no `on_wheel` handler took, on the axis the gesture locked to.
    /// `phased` is that delta's own gesture's policy, which a delta queued before a newer
    /// gesture began keeps.
    #[doc(hidden)] pub fn wheel_scroll_for(
        &mut self,
        gesture: Attempt,
        mut ev: crate::WheelEvent,
        phased: bool,
        start: crate::runtime::gesture_dispatch::WheelStart, sub_detent: bool,
    ) {
        let (x, y) = (ev.x, ev.y);
        if !ev.dx.is_finite() { ev.dx = 0.0; }
        if !ev.dy.is_finite() { ev.dy = 0.0; }
        let (dx, dy) = shift_scroll_delta(ev);
        let apply_delta = x.is_finite() && y.is_finite() && (dx != 0.0 || dy != 0.0);
        let deferred_end = (ev.phase != crate::GesturePhase::Ended
            && gesture == self.scroll.wheel_lock.gesture
            && !self.wheel_queued(Some(gesture)))
        .then(|| self.scroll.wheel_lock.ended_state())
        .flatten();
        let synth_trackpad = self.scroll.trackpad_momentum()
            && !self.scroll.host_trackpad_momentum()
            && phased
            && ev.precise
            && !ev.notch
            && !ev.momentum;
        if synth_trackpad {
            if ev.phase == crate::GesturePhase::Began && self.scroll.trackpad_state().is_pan_idle() {
                self.trackpad_began(self.now_clock());
            }
            if apply_delta {
                if self.reduced_motion || self.settled {
                    self.cancel_trackpad_pan_clamped();
                    self.wheel_scroll_axes(gesture, x, y, ev, phased, start, sub_detent);
                } else {
                    self.scroll.wheel_lock.sync_gesture(gesture);
                    if let Some((horizontal, dx, dy)) =
                        self.wheel_scroll_pick(gesture, ev, phased, true, start)
                    {
                        self.trackpad_pan_delta(gesture, x, y, dx, dy, ev.mods, horizontal, start);
                    }
                }
            }
            if ev.phase == crate::GesturePhase::Ended {
                if ev.cancelled { self.trackpad_lost(); } else { self.trackpad_ended(self.now_clock()); }
            } else if let Some((ended_at, cancelled)) = deferred_end {
                if cancelled { self.trackpad_lost(); } else { self.trackpad_ended(ended_at); }
            }
            return;
        }
        if apply_delta {
            self.wheel_scroll_axes(gesture, x, y, ev, phased, start, sub_detent);
        }
        if phased && self.uses_host_trackpad() {
            if ev.phase == crate::GesturePhase::Ended {
                self.host_trackpad_ended(self.input_clock(), ev.cancelled, ev.momentum);
            } else if let Some((_, cancelled)) = deferred_end {
                self.host_trackpad_ended(self.input_clock(), cancelled, ev.momentum);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn wheel_scroll_axes(
        &mut self,
        gesture: Attempt,
        x: f32,
        y: f32,
        ev: crate::WheelEvent,
        phased: bool,
        start: crate::runtime::gesture_dispatch::WheelStart, sub_detent: bool,
    ) {
        self.scroll.wheel_lock.sync_gesture(gesture);
        // Without phases, a delta wholly on the other axis is another wheel turning (Shift let
        // go, a tilt, a second device), so it picks afresh rather than being dropped.
        let host_rubber = self.uses_host_trackpad()
            && phased
            && ev.precise
            && !ev.notch
            && !self.reduced_motion
            && !self.settled;
        let Some((horizontal, dx, dy)) = self.wheel_scroll_pick(gesture, ev, phased, host_rubber, start)
        else {
            return;
        };
        if horizontal {
            if dx != 0.0 {
                self.wheel_x(gesture, x, y, dx, ev.notch, ev.momentum, phased, start, sub_detent.then(|| ev.ticks_x.filter(|&t| t != 0.0).or(ev.ticks)).flatten());
            }
        } else if dy != 0.0 {
            if ev.notch {
                self.wheel_notch_with(x, y, dy, ev.mods, phased, start, self.wheel_curve_for(gesture), if sub_detent { ev.ticks } else { None })
            } else {
                self.wheel_from(x, y, dy, ev.mods, phased, ev.momentum, start)
            }
        }
    }

    /// An undecided precision gesture retains its opening motion, keyed to its own attempt.
    /// Pure single-axis fractions need no slop. An outward horizontal push at an edge leaves
    /// it undecided and drops that push, so reversing can scroll without lifting the fingers,
    /// unless synthesized trackpad rubber-banding can pull past that edge with no vertical
    /// viewport in the chain to yield to.
    fn wheel_scroll_pick(
        &mut self,
        gesture: Attempt,
        ev: crate::WheelEvent,
        phased: bool,
        rubber_band: bool,
        start: crate::runtime::gesture_dispatch::WheelStart,
    ) -> Option<(bool, f32, f32)> {
        let (mut dx, mut dy) = shift_scroll_delta(ev);
        if !phased && let Some((target, mapped_dx)) = self.wheel_x_from_vertical(ev, start) {
            self.clear_blocked_wheel_snaps(ev.x, ev.y, true, start, Some(target), f64::from(ev.dy), true);
            self.clear_blocked_wheel_snaps(ev.x, ev.y, false, start, Some(target), f64::from(ev.dy), false);
            return Some((self.scroll.wheel_lock.repick(gesture, Some(target)), mapped_dx, 0.0));
        } else if !phased && !ev.precise && !ev.mods.ctrl && !ev.mods.shift && ev.dx == 0.0 && ev.dy != 0.0 { self.clear_blocked_wheel_snaps(ev.x, ev.y, true, start, None, f64::from(ev.dy), true); }
        if let Some(h) = self.scroll.wheel_lock.keeps_axis(gesture, dx, dy, phased) {
            return Some((h, dx, dy));
        }
        let precise = phased && ev.precise && !ev.notch;
        if precise
            && let Some(WheelOwner::Unpicked { dx: x, dy: y }) =
                self.scroll.wheel_lock.owner_of(gesture)
        {
            dx += x;
            dy += y;
            if (dx == 0.0 && dy == 0.0) || (dx != 0.0 && dy != 0.0 && dx.abs().max(dy.abs()) < 1.0)
            {
                self.scroll
                    .wheel_lock
                    .set_owner(gesture, WheelOwner::Unpicked { dx, dy });
                return None;
            }
        }
        let across = self.wheel_x_target(ev.x, ev.y, dx, dy, start);
        if dx.abs() > dy.abs() { self.clear_blocked_wheel_snaps(ev.x, ev.y, true, start, across, f64::from(dx), false); }
        if dx.abs() > dy.abs() && across.is_none() {
            if let Some(edge) = self.scroll_at_axis_from(ev.x, ev.y, true, start) {
                let behavior = self.viewport_overscroll(edge, true);
                if precise {
                    if rubber_band
                        && behavior.allows_rubber_band()
                        && (self.scroll_at_axis_from(ev.x, ev.y, false, start).is_none()
                            || behavior.stops_chaining())
                    {
                        return Some((self.scroll.wheel_lock.repick(gesture, Some(edge)), dx, dy));
                    }
                    self.scroll
                        .wheel_lock
                        .set_owner(gesture, WheelOwner::default());
                    return None;
                }
                if behavior.stops_chaining() {
                    return None;
                }
            } else if self.scroll_chain_contained(ev.x, ev.y, true, start) {
                if precise {
                    self.scroll
                        .wheel_lock
                        .set_owner(gesture, WheelOwner::default());
                }
                return None;
            }
        }
        Some((self.scroll.wheel_lock.repick(gesture, across), dx, dy))
    }

    /// The platform began a trackpad gesture (winit's `TouchPhase::Started` on a wheel event):
    /// its first delta picks the axis afresh, unless it is the momentum of one that just ended.
    pub fn wheel_began(&mut self) {
        let now = self.now_clock();
        let gesture = self.scroll.wheel_lock.gesture;
        // A delta queued for `on_wheel` handlers hasn't picked who has the gesture yet.
        let queued = self.wheel_queued(Some(gesture));
        let pending = self.wheel_pending();
        self.scroll.wheel_began_at(now, queued, pending);
        if self.scroll.trackpad_momentum() {
            self.trackpad_began(now);
        }
    }

    /// The platform ended a trackpad gesture normally (`TouchPhase::Ended`).
    pub fn wheel_ended(&mut self) {
        self.finish_wheel(false);
    }

    /// The platform cancelled a trackpad gesture (`TouchPhase::Cancelled`): ends without momentum.
    #[doc(hidden)] pub fn wheel_cancelled(&mut self) {
        self.finish_wheel(true);
    }

    fn finish_wheel(&mut self, cancelled: bool) {
        let now = self.now_clock();
        self.scroll.wheel_ended_at(now, cancelled);
        if self.paint.has_active_retained_layers() {
            self.finish_retained_pose_wheel_burst();
        }
        self.finish_phased_wheel_snaps();
        if self.scroll.trackpad_momentum() && !self.wheel_queued(None) {
            if cancelled {
                self.trackpad_lost();
            } else {
                self.trackpad_ended(now);
            }
        }
    }

    /// The window lost the pointer or focus: a gesture in progress won't report its end here.
    #[doc(hidden)] pub fn wheel_lost(&mut self) {
        let pending = self.wheel_pending();
        self.scroll.wheel_lost(pending);
        self.finish_phased_wheel_snaps();
        self.trackpad_lost();
    }

    /// Scrolls the horizontal viewport latched for `gesture` (or the innermost one at (x, y)) by
    /// `dx` points: 1:1, or for whole notches of a wheel eased there as the vertical axis does
    /// (`Self::wheel_notch`).
    #[allow(clippy::too_many_arguments)]
    fn wheel_x(
        &mut self,
        gesture: Attempt,
        x: f32,
        y: f32,
        dx: f32,
        notch: bool,
        momentum: bool,
        phased: bool,
        start: crate::runtime::gesture_dispatch::WheelStart, ticks: Option<f32>,
    ) {
        if phased
            && !notch
            && self.uses_host_trackpad()
            && self.host_trackpad_wheel_x(gesture, x, y, dx, momentum, start)
        {
            return;
        }
        let latched = match self.scroll.wheel_lock.owner_of(gesture) {
            Some(WheelOwner::Horizontal(id)) => Some(*id),
            _ => None,
        }
        .filter(|id| {
            self.tree
                .node_index
                .get(id)
                .is_some_and(|&i| self.is_scroll_viewport(i, true))
        });
        let Some(id) = latched.or_else(|| self.scroll_at_axis_from(x, y, true, start)) else {
            self.wheel_input_begins();
            return;
        };
        self.interrupt_scroll_coast(Some((id, true)));
        let (glides, curve_cfg, scale, now, track_hand) = (
            notch && self.wheel_glides(),
            self.wheel_curve_for(gesture),
            f64::from(self.env.scale),
            self.now_clock(),
            self.tracks_hand_scroll_hover(),
        );
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            self.wheel_input_begins();
            return;
        };
        let before = st.x.offset;
        let max = if st.x.max.is_finite() && st.x.max > 0.0 { st.x.max } else { 0.0 };
        if glides {
            let easing = matches!(st.x.motion, XMotion::Wheel(_));
            let mut curve = match st.x.motion {
                XMotion::Wheel(c) => c,
                _ => scroll_wheel::WheelEase::still(st.x.offset, curve_cfg),
            };
            curve.follow(st.x.offset);
            let (base, delta) = (curve.target(), st.x.toward(f64::from(dx)));
            let raw_to = if (base + delta).is_finite() { (base + delta).clamp(0.0, max) } else { base.clamp(0.0, max) };
            let to = self.tree.node_index.get(&id).copied().map_or(raw_to, |vi| {
                self.snap_wheel_notch_target(vi, id, true, base, delta, max, ticks, now)
            });
            let Some(st) = self.scroll.scrolls.get_mut(&id) else {
                self.wheel_input_begins();
                return;
            };
            let moved = curve.retarget_with(to, scale, curve_cfg);
            if moved {
                st.x.motion = XMotion::Wheel(curve);
                st.moved();
            } else if easing {
                st.x.motion = XMotion::Rest;
            }
            if moved && track_hand {
                self.note_hand_scroll_step(id, now);
            }
            self.wheel_input_begins();
            if moved {
                log_event!(self, "wheel-x-notch {dx:.1}");
                self.scroll_cancels_press(id);
            }
            if self.paint.has_active_retained_layers() {
                self.note_wheel_rejected_for_pose(crate::present::PoseRejectReason::UnsupportedSubtree);
            }
            return;
        }
        let raw_delta = st.x.toward(f64::from(dx));
        let (delta, snap_rem) = if notch {
            let Some(out) = self.consume_wheel_snap_delta(id, true, raw_delta, ticks, now) else { self.wheel_input_begins(); return; };
            out
        } else { (raw_delta, (0.0, 0.0, f64::NEG_INFINITY)) };
        let Some(st) = self.scroll.scrolls.get_mut(&id) else { self.wheel_input_begins(); return; };
        let next = st.x.offset + delta;
        st.x.offset = if next.is_finite() { next.clamp(0.0, max) } else if before.is_finite() { before.clamp(0.0, max) } else { 0.0 };
        let moved = st.x.offset != before;
        let interrupted_motion = !matches!(st.x.motion, XMotion::Rest);
        if moved || interrupted_motion {
            st.x.motion = XMotion::Rest;
        }
        if moved {
            st.moved();
            st.note_source(if momentum {
                crate::ScrollSource::Momentum
            } else {
                crate::ScrollSource::Direct
            });
            if track_hand {
                self.note_hand_scroll_step(id, now);
            }
        }
        if moved || interrupted_motion {
            self.note_wheel_direct_snap(id, true, before, delta, phased);
            self.restore_wheel_snap_accum(id, true, snap_rem);
        }
        if moved && notch {
            crate::runtime::hooks::paint::snap_rigid_x(&mut self.paint, id);
        }
        self.wheel_input_begins();
        let new_offset = self
            .scroll
            .scrolls
            .get(&id)
            .map_or(rune_motion::Vec2::ZERO, |s| {
                rune_motion::Vec2::new(s.x.offset as f32, s.offset as f32)
            });
        log_event!(self, "wheel-x {dx:.1}");
        if moved {
            self.scroll_cancels_press(id);
        }
        if self.paint.has_active_retained_layers() {
            let _ = self.route_wheel_to_retained_pose(
                id,
                new_offset,
                rune_motion::Vec2::new(delta as f32, 0.0),
                moved,
            );
        } else if moved && self.paint.has_presenter() {
            self.request_lazy_pose_arm_for_passthrough_wheel(id);
        }
    }

    /// Releases a scroll with velocity (vx, vy) in points per second (positive moves content
    /// right and down), which the runtime decays, on the axis [`Self::wheel_xy`] would pick
    /// for it. [`Self::fling`] is the vertical one.
    pub fn fling_xy(&mut self, x: f32, y: f32, vx: f32, vy: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let vx = scroll_fling::sanitize_fling_velocity(vx);
        let vy = scroll_fling::sanitize_fling_velocity(vy);
        if vx.abs() <= vy.abs() || self.scroll_at_axis(x, y, true).is_none() {
            self.fling(x, y, vy);
            return;
        }
        self.wheel_input_begins();
        let Some(id) = self.scroll_at_axis(x, y, true) else {
            return;
        };
        self.interrupt_scroll_coast(Some((id, true)));
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.clear_fling_axis(0);
        }
        if let Some(v) = self
            .scroll
            .scrolls
            .get(&id)
            .map(|st| st.x.toward(f64::from(vx)) as f32)
        {
            if !self.start_snap_fling(id, true, v)
                && let Some(st) = self.scroll.scrolls.get_mut(&id)
            {
                st.x.motion = XMotion::Momentum(v);
            }
            if vx != 0.0
                && let Some(bridge) = self.paint.present.as_deref_mut()
                && bridge
                    .pose_state()
                    .armed_or_pending()
                    .is_some_and(|armed| armed.root_node != id)
            {
                bridge.clear_lazy_pose_arm();
                let _ = bridge.invalidate_pose(
                    crate::present::PoseRejectReason::ScrollChainHandoff,
                    None,
                    rune_motion::Vec2::ZERO,
                );
            }
            if vx != 0.0 && self.tracks_hand_scroll_hover() {
                let now = self.now_clock();
                self.note_hand_scroll_step(id, now);
            }
            log_event!(self, "fling-x {vx:.0}");
            if vx != 0.0 {
                self.scroll_cancels_press(id);
            }
        }
    }
}
